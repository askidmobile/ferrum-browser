//! Origin-scoped live storage shared across browsing contexts and tab threads.
//! No JS heap object or callback crosses a realm boundary.
use crate::{JsRuntime, JsVal, ObjId, events, value::ObjectKind, web_apis::throw_dom_exception};
use crate::{
    value::{JsString, integer_bits},
    vm::symbols,
};
use ferrum_net::{SiteDataScope, Url};
use std::{
    collections::{HashMap, VecDeque},
    ops::Deref,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

mod broker;
pub use broker::StorageBroker;

const QUOTA: usize = 5 * 1024 * 1024;
const MAX_KEYS: usize = 65536;
const QUEUE_BYTES: usize = 3 * QUOTA;
const QUEUE_ITEMS: usize = 2048;
// Stored fields use the same reversible DOMString encoding as property
// keys. Rust UTF-8 strings alone would merge an unpaired surrogate with
// the replacement character. Ordinary text needs no extra encoding.
type Data = HashMap<String, String>;

fn field(value: JsString) -> String {
    symbols::encode_name(value).to_string()
}
fn text(field: &str) -> JsVal {
    // A value supplied by a profile or IPC is always a string.
    if field.starts_with('\0') {
        symbols::key(field)
    } else {
        JsVal::str(field)
    }
}
fn utf8(s: String) -> String {
    if !s.starts_with('\0') {
        return s;
    }
    match text(&s) {
        JsVal::Str(v) => v.to_string(),
        _ => s,
    }
}

#[derive(Clone, Default)]
pub struct StorageNamespace {
    pub(crate) databases: crate::indexed::broker::Profile,
    areas: Arc<Mutex<HashMap<String, Area>>>,
    writer: Arc<Mutex<()>>,
    dirty: Arc<AtomicBool>,
}

#[derive(Default)]
struct Bucket {
    values: Data,
    bytes: usize,
    peers: Vec<Weak<Mutex<Inbox>>>,
}
#[derive(Clone, Default)]
struct Area {
    bucket: Arc<Mutex<Bucket>>,
    dirty: Arc<AtomicBool>,
}
#[derive(Clone)]
struct Change {
    key: Option<String>,
    old: Option<String>,
    new: Option<String>,
    url: String,
    persistent: bool,
}
impl Change {
    fn size(&self) -> usize {
        [&self.key, &self.old, &self.new]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>()
            + self.url.len()
            + 128
    }
}
#[derive(Default)]
struct Inbox {
    overflow: bool,
    queue: VecDeque<Arc<Change>>,
    bytes: usize,
}
impl Inbox {
    fn push(&mut self, value: Arc<Change>) {
        let n = value.size();
        while self.queue.len() >= QUEUE_ITEMS || self.bytes + n > QUEUE_BYTES {
            self.overflow = true;
            if self.pop().is_none() {
                return;
            }
        }
        self.queue.push_back(value);
        self.bytes += n;
    }
    fn pop(&mut self) -> Option<Arc<Change>> {
        let change = self.queue.pop_front()?;
        self.bytes -= change.size();
        Some(change)
    }
}
impl StorageNamespace {
    pub fn with_indexed_db(mut self, directory: std::path::PathBuf) -> Self {
        self.databases = crate::indexed::broker::Profile::disk(directory);
        self
    }
    pub fn indexed_bytes(&self, scope: &SiteDataScope) -> usize {
        self.storage_bytes(scope).0
    }
    /// Logical IndexedDB, Cache API and OPFS payload sizes. All categories
    /// include named buckets, excluding the internal bucket directory.
    pub fn storage_bytes(&self, scope: &SiteDataScope) -> (usize, usize, usize) {
        self.databases.site_usage(scope)
    }
    pub fn initialized(map: HashMap<String, Data>) -> Self {
        Self::from_serialized(
            map.into_iter()
                .map(|(k, v)| (k, Self::encode_area(v)))
                .collect(),
        )
    }
    pub fn from_serialized(map: HashMap<String, Data>) -> Self {
        let namespace = Self::default();
        for (k, v) in map {
            namespace.replace_encoded(&k, v);
        }
        namespace.mark_saved();
        namespace
    }
    /// Creates an independent deep copy of every origin's key-value map in this
    /// namespace (used to snapshot opener `sessionStorage` into a newly opened
    /// same-origin popup without sharing subsequent mutations).
    pub fn deep_clone(&self) -> Self {
        let entries: Vec<(String, Area)> = {
            let areas = self.areas.lock().unwrap_or_else(|e| e.into_inner());
            areas.iter().map(|(k, a)| (k.clone(), a.clone())).collect()
        };
        let mut cloned = HashMap::with_capacity(entries.len());
        for (origin, area) in entries {
            let values = area
                .bucket
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values
                .clone();
            if !values.is_empty() {
                cloned.insert(origin, values);
            }
        }
        Self::from_serialized(cloned)
    }
    fn area(&self, origin: &str) -> Area {
        let mut areas = self.areas.lock().unwrap_or_else(|e| e.into_inner());
        areas
            .entry(origin.to_string())
            .or_insert_with(|| Area {
                dirty: self.dirty.clone(),
                ..Default::default()
            })
            .clone()
    }
    pub fn snapshot(&self, origin: &str) -> Data {
        self.areas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(origin)
            .map(|a| {
                a.bucket
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .values
                    .clone()
            })
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (utf8(k), utf8(v)))
            .collect()
    }
    pub fn encode_legacy_field(s: String) -> String {
        if s.starts_with('\0') || s.starts_with("@@") {
            format!("\0{s}")
        } else {
            s
        }
    }
    fn encode_area(values: Data) -> Data {
        values
            .into_iter()
            .map(|(k, v)| (Self::encode_legacy_field(k), Self::encode_legacy_field(v)))
            .collect()
    }
    pub fn replace(&self, origin: &str, values: Data) {
        self.replace_encoded(origin, Self::encode_area(values))
    }
    pub fn replace_encoded_entries(&self, origin: &str, entries: Vec<(String, String)>) {
        self.replace_encoded(origin, entries.into_iter().collect());
    }
    fn replace_encoded(&self, origin: &str, values: Data) {
        let area = self.area(origin);
        let mut store = area.bucket.lock().unwrap_or_else(|e| e.into_inner());
        store.bytes = values.iter().map(|(k, v)| k.len() + v.len()).sum();
        store.values = values;
        // A wholesale replacement (for example clearing data) has no
        // per-key change log. Refresh attached renderer snapshots too.
        for inbox in store.peers.iter().filter_map(Weak::upgrade) {
            inbox.lock().unwrap_or_else(|e| e.into_inner()).overflow = true;
        }
        self.dirty.store(true, Ordering::Release);
    }
    pub fn scope_bytes(&self, scope: &SiteDataScope) -> usize {
        let areas = self.areas.lock().unwrap_or_else(|e| e.into_inner());
        areas
            .iter()
            .filter(|(k, _)| scope.matches_storage(k))
            .map(|(_, a)| a.bucket.lock().unwrap_or_else(|e| e.into_inner()).bytes)
            .sum()
    }
    /// Keep live areas attached to their renderers. Drop queued persistent
    /// mutations, including their old values, before forcing a resnapshot.
    /// The per-tab sessionStorage namespace remains independent.
    pub fn clear_persistent_scope(&self, scope: &SiteDataScope) -> bool {
        let areas = self.areas.lock().unwrap_or_else(|e| e.into_inner());
        for (key, area) in areas.iter() {
            if !scope.matches_storage(key) {
                continue;
            }
            let mut store = area.bucket.lock().unwrap_or_else(|e| e.into_inner());
            store.values.clear();
            store.bytes = 0;
            for inbox in store.peers.iter().filter_map(Weak::upgrade) {
                let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                inbox.queue.retain(|event| !event.persistent);
                inbox.bytes = inbox.queue.iter().map(|event| event.size()).sum();
                inbox.overflow = true;
            }
            self.dirty.store(true, Ordering::Release);
        }
        drop(areas);
        self.databases.clear(scope)
    }
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }
    fn mark_saved(&self) {
        self.dirty.store(false, Ordering::Release);
    }
    /// Serialize writers without blocking readers during file I/O.
    /// Clearing the marker before the snapshot preserves concurrent writes.
    pub fn flush(&self, save: impl FnOnce(&Self) -> bool) -> bool {
        if !self.is_dirty() {
            return true;
        }
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if self.dirty.swap(false, Ordering::AcqRel) && !save(self) {
            self.dirty.store(true, Ordering::Release);
            return false;
        }
        true
    }
    /// Export the UTF-8 view used by Rust callers. Persistence must
    /// use for_each_serialized to preserve unmatched UTF-16 code units.
    pub fn for_each(&self, mut emit: impl FnMut(&str, &str, &str)) {
        self.for_each_serialized(|origin, k, v| {
            let plain = |s: &str| s.starts_with('\0').then(|| utf8(s.to_owned()));
            let key = plain(k);
            let value = plain(v);
            emit(
                origin,
                key.as_deref().unwrap_or(k),
                value.as_deref().unwrap_or(v),
            );
        })
    }
    pub fn for_each_serialized(&self, mut emit: impl FnMut(&str, &str, &str)) {
        let areas = self.areas.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (origin, area) in areas {
            let values = area
                .bucket
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values
                .clone();
            for (k, v) in values {
                emit(&origin, &k, &v);
            }
        }
    }
}

impl Area {
    fn edit(
        &self,
        sender: &Arc<Mutex<Inbox>>,
        url: &Url,
        persistent: bool,
        key: Option<String>,
        new: Option<String>,
    ) -> Result<(), ()> {
        self.edit_with_url(sender, &url.to_string(), persistent, key, new)
            .map(|_| ())
    }
    fn edit_with_url(
        &self,
        sender: &Arc<Mutex<Inbox>>,
        url: &str,
        persistent: bool,
        key: Option<String>,
        new: Option<String>,
    ) -> Result<Option<Change>, ()> {
        let mut store = self.bucket.lock().unwrap_or_else(|e| e.into_inner());
        let old = match (&key, &new) {
            (Some(key), Some(value)) => {
                if store.values.get(key) == Some(value) {
                    return Ok(None);
                }
                let previous = store.values.get(key).map_or(0, |v| v.len() + key.len());
                let size = store.bytes - previous + key.len() + value.len();
                if size > QUOTA || store.values.len() >= MAX_KEYS && !store.values.contains_key(key)
                {
                    return Err(());
                }
                store.bytes = size;
                store.values.insert(key.clone(), value.clone())
            }
            (Some(k), None) => {
                let Some(old) = store.values.remove(k) else {
                    return Ok(None);
                };
                store.bytes -= old.len() + k.len();
                Some(old)
            }
            (None, None) => {
                if store.values.is_empty() {
                    return Ok(None);
                }
                store.values.clear();
                store.bytes = 0;
                None
            }
            (None, Some(_)) => return Err(()),
        };
        let change = Change {
            key,
            old,
            new,
            url: url.to_owned(),
            persistent,
        };
        self.notify(&mut store, sender, change.clone());
        Ok(Some(change))
    }
    fn subscribe(&self, inbox: &Arc<Mutex<Inbox>>) {
        let mut bucket = self.bucket.lock().unwrap_or_else(|e| e.into_inner());
        bucket.peers.retain(|p| p.strong_count() > 0);
        bucket.peers.push(Arc::downgrade(inbox));
    }
    fn notify(&self, store: &mut Bucket, sender: &Arc<Mutex<Inbox>>, change: Change) {
        self.dirty.store(true, Ordering::Release);
        let message = Arc::new(change);
        store.peers.retain(|peer| {
            let Some(inbox) = peer.upgrade() else {
                return false;
            };
            if !Arc::ptr_eq(sender, &inbox) {
                inbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(message.clone());
            }
            true
        });
    }
}

#[derive(Default)]
pub(crate) struct State {
    remote: Option<broker::Replica>,
    local: Area,
    session: Area,
    inbox: Arc<Mutex<Inbox>>,
    /// In-heap storage change events `(sender_realm, change)` to be delivered
    /// to every other active same-origin realm inside this runtime.
    local_queue: VecDeque<(u16, Change)>,
    objects: Option<[ObjId; 2]>,
}
impl State {
    pub(crate) fn has_pending_or_remote(&self) -> bool {
        self.remote.is_some() || self.busy()
    }
    pub(crate) fn swap_realm_handles(&mut self, objects: &mut Option<[ObjId; 2]>) {
        std::mem::swap(&mut self.objects, objects);
    }
    pub(crate) fn busy(&self) -> bool {
        !self.local_queue.is_empty()
            || !self
                .inbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .queue
                .is_empty()
    }
    pub(crate) fn usage(&self) -> usize {
        self.local
            .bucket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bytes
    }
    pub(crate) fn session_bytes(&self) -> usize {
        self.session
            .bucket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bytes
    }
    pub(crate) fn snapshot_entries(&self, persistent: bool, limit: usize) -> Vec<(String, String)> {
        let store = self.area(persistent).bucket.lock().unwrap_or_else(|e| e.into_inner());
        store
            .values
            .iter()
            .take(limit)
            .map(|(k, v)| (utf8(k.clone()), utf8(v.clone())))
            .collect()
    }
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.objects.into_iter().flatten()
    }
    fn area(&self, persistent: bool) -> &Area {
        if persistent {
            &self.local
        } else {
            &self.session
        }
    }
    fn get(&self, persistent: bool) -> JsVal {
        JsVal::Object(self.objects.unwrap()[persistent as usize])
    }
}

pub(crate) fn storage_origin_url(rt: &JsRuntime) -> Option<Url> {
    if rt.frames.opaque {
        return None;
    }
    if matches!(rt.base_url.scheme.as_str(), "http" | "https") {
        return Some(rt.base_url.clone());
    }
    if rt.base_url.scheme == "about"
        && rt.base_url.opaque.as_deref() == Some("blank")
        && let Some(ref origin) = rt.frames.inherited_origin
        && let Ok(url) = Url::parse(origin)
        && matches!(url.scheme.as_str(), "http" | "https")
    {
        return Some(url);
    }
    None
}

fn storage_global(rt: &mut JsRuntime, persistent: bool) -> Result<JsVal, JsVal> {
    if storage_origin_url(rt).is_none() {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    }
    Ok(rt.web_storage.get(persistent))
}

fn dispatch_storage_event(rt: &mut JsRuntime, target_realm: u16, m: &Change) {
    if !rt.realms.is_active(target_realm) {
        return;
    }
    rt.with_realm(target_realm, |rt| {
        if rt.web_storage.objects.is_none() {
            return;
        }
        let ev = events::create_as(rt, "StorageEvent", "storage", true);
        let value = |s: &Option<String>| s.as_deref().map(text).unwrap_or(JsVal::Null);
        rt.events.storage.insert(
            ev,
            events::web_storage::Details {
                key: value(&m.key),
                old: value(&m.old),
                new: value(&m.new),
                url: JsVal::str(&m.url),
                area: rt.web_storage.get(m.persistent),
            },
        );
        rt.step_budget = rt.task_budget();
        let target = rt.global_obj;
        events::dispatch(rt, target, ev);
        rt.drain_microtasks();
    });
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let deadline = rt.now_ms() + 16.0;
    tick_inner(rt, deadline, 128, false)
}

pub(crate) fn tick_budgeted(rt: &mut JsRuntime, deadline: f64, max_events: usize) -> bool {
    tick_inner(rt, deadline, max_events.max(1), true)
}

fn tick_inner(rt: &mut JsRuntime, deadline: f64, max_events: usize, respect_yield: bool) -> bool {
    if let Some(link) = &rt.web_storage.remote {
        link.poll(&rt.web_storage);
    }
    let ext_count = rt
        .web_storage
        .inbox
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .queue
        .len()
        .min(max_events);
    let local_count = rt.web_storage.local_queue.len().min(max_events);
    if ext_count == 0 && local_count == 0 {
        return false;
    }
    let mut ran = false;
    let mut dispatched = 0usize;
    for _ in 0..ext_count {
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (ran
                && ((respect_yield && crate::interrupt::yield_requested())
                    || rt.now_ms() >= deadline
                    || dispatched >= max_events))
        {
            return ran;
        }
        let Some(m) = rt
            .web_storage
            .inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
        else {
            break;
        };
        ran = true;
        dispatched += 1;
        let targets = rt.realms.active_realm_ids();
        for realm in targets {
            dispatch_storage_event(rt, realm, &m);
        }
    }
    for _ in 0..local_count {
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (ran
                && ((respect_yield && crate::interrupt::yield_requested())
                    || rt.now_ms() >= deadline
                    || dispatched >= max_events))
        {
            break;
        }
        let Some((sender_realm, m)) = rt.web_storage.local_queue.pop_front() else {
            break;
        };
        ran = true;
        dispatched += 1;
        let targets = rt.realms.active_realm_ids();
        for realm in targets {
            if realm != sender_realm {
                dispatch_storage_event(rt, realm, &m);
            }
        }
    }
    ran
}
pub(crate) fn partition_key(top: &Url, url: &Url) -> String {
    if top.is_same_site(url) {
        url.origin()
    } else {
        format!(
            "{}://{}|{}",
            top.scheme,
            top.registrable_domain(),
            url.origin()
        )
    }
}

impl JsRuntime {
    /// The caller supplies a per-profile namespace for localStorage and a
    /// per-tab namespace for sessionStorage. Sandboxed opaque origins never
    /// connect, and cross-site embeds are partitioned by the top-level site.
    pub fn connect_storage(
        &mut self,
        profile: &StorageNamespace,
        tab: &StorageNamespace,
        top: &Url,
    ) {
        let Some(effective_url) = storage_origin_url(self) else {
            return;
        };
        let effective_top = if matches!(top.scheme.as_str(), "http" | "https") {
            top.clone()
        } else if self.frames.depth == 0 {
            effective_url.clone()
        } else {
            return;
        };
        let key = partition_key(&effective_top, &effective_url);
        self.indexed.profile = profile.databases.clone();
        self.indexed.partition = Some(key.clone());
        let state = &mut self.web_storage;
        state.inbox = Arc::default();
        if let Some(remote) = &self.http_client.renderer {
            state.local = Area::default();
            state.session = Area::default();
            state.remote = broker::Replica::open(remote, &effective_url, state);
            return;
        }
        state.remote = None;
        state.local = profile.area(&key);
        state.session = tab.area(&key);
        state.local.subscribe(&state.inbox);
        state.session.subscribe(&state.inbox);
    }

    pub(crate) fn snapshot_session_entries(&self) -> Vec<(String, String)> {
        if let Some(replica) = &self.web_storage.remote {
            replica.poll(&self.web_storage);
        }
        let store = self
            .web_storage
            .session
            .bucket
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        store
            .values
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub(crate) fn storage(&self, persistent: bool) -> impl Deref<Target = Data> + '_ {
        struct Values<'a>(MutexGuard<'a, Bucket>);
        impl Deref for Values<'_> {
            type Target = Data;
            fn deref(&self) -> &Data {
                &self.0.values
            }
        }
        if let Some(replica) = &self.web_storage.remote {
            replica.refresh_if_needed(&self.web_storage);
        }
        Values(
            self.web_storage
                .area(persistent)
                .bucket
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }
    // Storage has named properties without [LegacyOverrideBuiltIns].
    // Registered prototype members hide data of the same name only for
    // property reads. Never run a getter just to test its presence.
    pub(crate) fn storage_visible(&self, id: ObjId, key: &str) -> bool {
        if key.starts_with("@@") {
            return false;
        }
        let mut current = self.heap[id.0].proto();
        for _ in 0..256 {
            let Some(parent) = current else { return true };
            let obj = &self.heap[parent.0];
            if obj.props.contains_key(key)
                || (!matches!(obj.kind, ObjectKind::Storage { .. } | ObjectKind::Ordinary)
                    && self.own_slot(parent, key).is_some())
            {
                return false;
            }
            current = obj.proto();
        }
        false
    }
    pub(crate) fn named_storage_item(
        &self,
        id: ObjId,
        persistent: bool,
        key: &str,
    ) -> Option<JsVal> {
        if !self.storage_visible(id, key) {
            return None;
        }
        self.storage(persistent).get(key).map(|s| text(s))
    }
    pub(crate) fn write_storage_item(
        &mut self,
        obj_id: ObjId,
        persistent: bool,
        key: &str,
        value: &JsVal,
    ) -> Result<(), JsVal> {
        let sender_realm = self.heap[obj_id.0].realm;
        let value = field(self.checked_text(value)?);
        self.store_item(sender_realm, persistent, key.to_owned(), value)
    }
    pub(crate) fn storage_keys(&self, persistent: bool) -> Vec<String> {
        let mut keys = self.storage(persistent).keys().cloned().collect::<Vec<_>>();
        keys.sort_unstable();
        keys
    }
    fn store_item(
        &mut self,
        sender_realm: u16,
        persistent: bool,
        key: String,
        value: String,
    ) -> Result<(), JsVal> {
        if self
            .edit_item(sender_realm, persistent, Some(key), Some(value))
            .is_err()
        {
            return Err(throw_dom_exception(self, 22, "QuotaExceededError"));
        }
        Ok(())
    }
    fn edit_item(
        &mut self,
        sender_realm: u16,
        persistent: bool,
        key: Option<String>,
        value: Option<String>,
    ) -> Result<(), ()> {
        let doc_url = self
            .realms
            .doc_url_for(sender_realm)
            .map(str::to_owned)
            .unwrap_or_else(|| self.base_url.to_string());
        let storage_url = storage_origin_url(self);
        let state = &self.web_storage;
        if let Some(link) = &state.remote {
            let effective = storage_url.as_ref().unwrap_or(&self.base_url);
            link.edit(
                state,
                effective,
                persistent,
                key.as_ref(),
                value.as_ref(),
            )?;
        } else if self.http_client.renderer.is_some() && storage_url.is_some() {
            return Err(());
        }
        let change = state.area(persistent).edit_with_url(
            &state.inbox,
            &doc_url,
            persistent,
            key,
            value,
        )?;
        if let Some(change) = change
            && self.realms.has_children()
            && self.web_storage.local_queue.len() < QUEUE_ITEMS
        {
            self.web_storage.local_queue.push_back((sender_realm, change));
        }
        Ok(())
    }
    fn remove_item(&mut self, sender_realm: u16, persistent: bool, key: Option<&str>) {
        let _ = self.edit_item(sender_realm, persistent, key.map(str::to_owned), None);
    }
    pub(crate) fn delete_property(&mut self, id: ObjId, key: &str) -> bool {
        if self.heap[id.0].dom_proto {
            self.dom_version = self.dom_version.wrapping_add(1);
        }
        if self
            .own_slot(id, key)
            .is_some_and(|slot| !slot.configurable)
        {
            return false;
        }
        if self
            .typed_info(id)
            .is_some_and(|v| crate::vm::array::index(key).is_some_and(|i| i < v.3))
        {
            return false;
        }
        if let ObjectKind::Dataset(n) = self.heap[id.0].kind
            && !key.starts_with("@@")
        {
            crate::element_maps::delete(self, n, key);
            return true;
        }
        crate::vm::array::delete(self, id, key);
        if let ObjectKind::Storage { persistent } = self.heap[id.0].kind
            && !key.starts_with("@@")
        {
            if self.storage_visible(id, key) {
                let sender_realm = self.heap[id.0].realm;
                self.remove_item(sender_realm, persistent, Some(key));
            }
        } else {
            if let Some(index) = self.heap[id.0].deferred_key(key) {
                self.heap[id.0].deferred_keys &= !(1 << index);
            }
            self.update_mapping(id, key, None, true);
            self.heap[id.0].props.remove(key);
            if let Some(target_env) = self.realms.global_env_for_obj(id)
                && self.envs[target_env.0]
                    .bindings
                    .get(key)
                    .is_some_and(|b| !b.lexical)
            {
                self.envs[target_env.0].bindings.remove(key);
            }
        }
        true
    }
}
fn receiver(rt: &mut JsRuntime, this: JsVal) -> Result<(ObjId, bool), JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::Storage { persistent } = rt.heap[id.0].kind
    {
        return Ok((id, persistent));
    }
    Err(rt.throw_str("TypeError: invalid Storage receiver"))
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let (_, proto) = crate::channels::interface(
        rt,
        "Storage",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    rt.native_getter(proto, "length", "get length", |rt, this, _| {
        let (_, persistent) = receiver(rt, this)?;
        Ok(JsVal::Number(rt.storage(persistent).len() as f64))
    });
    rt.set_native_method(proto, "getItem", |rt, this, args| {
        let (_, persistent) = receiver(rt, this)?;
        let Some(arg) = args.first() else {
            return Err(rt.throw_str("TypeError: Storage key required"));
        };
        let key = field(rt.checked_text(arg)?);
        Ok(rt
            .storage(persistent)
            .get(&key)
            .map(|v| text(v))
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(proto, "setItem", |rt, this, args| {
        let (obj_id, persistent) = receiver(rt, this)?;
        let [key, value, ..] = args else {
            return Err(rt.throw_str("TypeError: setItem requires two arguments"));
        };
        let key = field(rt.checked_text(key)?);
        rt.write_storage_item(obj_id, persistent, &key, value)?;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "removeItem", |rt, this, args| {
        let (obj_id, persistent) = receiver(rt, this)?;
        let Some(arg) = args.first() else {
            return Err(rt.throw_str("TypeError: Storage key required"));
        };
        let key = field(rt.checked_text(arg)?);
        let sender_realm = rt.heap[obj_id.0].realm;
        rt.remove_item(sender_realm, persistent, Some(&key));
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "clear", |rt, this, _| {
        let (obj_id, persistent) = receiver(rt, this)?;
        let sender_realm = rt.heap[obj_id.0].realm;
        rt.remove_item(sender_realm, persistent, None);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "key", |rt, this, args| {
        let (_, persistent) = receiver(rt, this)?;
        let Some(index) = args.first() else {
            return Err(rt.throw_str("TypeError: Storage index required"));
        };
        let n = integer_bits(rt.number_checked(index)?) as usize;
        Ok(rt
            .storage_keys(persistent)
            .get(n)
            .map(|v| text(v))
            .unwrap_or(JsVal::Null))
    });
    crate::web_apis::idl::finish(rt, "Storage", None, 0, "getItem key removeItem", "setItem");
    let mut objects = [proto; 2];
    for (name, persistent) in [("sessionStorage", false), ("localStorage", true)] {
        objects[persistent as usize] =
            rt.alloc_obj(Some(proto), ObjectKind::Storage { persistent });
        let getter = if persistent {
            rt.alloc_native_fn("get localStorage", |rt, _, _| storage_global(rt, true))
        } else {
            rt.alloc_native_fn("get sessionStorage", |rt, _, _| storage_global(rt, false))
        };
        rt.heap[rt.global_obj.0].accessor(name, getter, true, true);
    }
    rt.web_storage.objects = Some(objects);
}
