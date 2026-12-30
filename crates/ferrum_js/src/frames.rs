//! Messages crossing realms contain data only. Never share object identifiers,
//! runtime handles, callbacks, or a DOM tree across origins.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{JsFunction, ObjectKind, PropSlot},
    web_apis::{create_blank_html_subdoc, throw_dom_exception, wrap_dom_node, wrap_sub_document},
};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_net::Url;
use std::collections::{HashMap, HashSet, VecDeque};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
pub(crate) mod live;
pub use live::{link_child, refresh_child};

/// Fixed-depth path of `<iframe>` `NodeId`s from the top-level document down
/// to a nested remote browsing context (covers up to depth 4 without allocation).
#[derive(Clone, Copy, Hash, PartialEq, Eq, Debug)]
pub struct FramePath {
    pub nodes: [NodeId; 4],
    pub len: u8,
}

impl Default for FramePath {
    fn default() -> Self {
        Self {
            nodes: [NodeId(0); 4],
            len: 0,
        }
    }
}

impl FramePath {
    pub fn push_front(&mut self, id: NodeId) {
        let n = (self.len as usize).min(3);
        for i in (0..n).rev() {
            self.nodes[i + 1] = self.nodes[i];
        }
        self.nodes[0] = id;
        self.len = (n + 1) as u8;
    }

    pub fn push_back(&mut self, id: NodeId) {
        if (self.len as usize) < self.nodes.len() {
            self.nodes[self.len as usize] = id;
            self.len += 1;
        }
    }

    pub fn pop_front(&mut self) -> Option<NodeId> {
        if self.len == 0 {
            return None;
        }
        let head = self.nodes[0];
        let n = (self.len as usize).min(4);
        for i in 1..n {
            self.nodes[i - 1] = self.nodes[i];
        }
        self.nodes[n - 1] = NodeId(0);
        self.len -= 1;
        Some(head)
    }

    pub fn parent_prefix(self) -> Option<Self> {
        if self.len <= 1 {
            return None;
        }
        let mut p = self;
        p.len -= 1;
        p.nodes[p.len as usize] = NodeId(0);
        Some(p)
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq, Debug)]
pub enum Endpoint {
    Local,
    Parent,
    Top,
    Child(NodeId),
    Sibling(NodeId),
    TopChild(NodeId),
    RemotePath(FramePath),
}

/// Pure-data target of a child browsing context inside an ancestor window.
/// Never carries heap identifiers, DOM trees, URLs, or origins across frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildTarget {
    SelfWindow,
    ParentWindow,
    Sibling(NodeId),
    TopChild(NodeId),
    RemotePath(FramePath),
}

/// Pure-data entry describing one connected child `<iframe>` in an ancestor document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameEntry {
    pub node_id: NodeId,
    pub name: String,
    pub target: ChildTarget,
    pub children: Vec<FrameEntry>,
}

/// Remote browsing-context navigation request queued by a `WindowProxy` / `Location`
/// proxy (`location.href = ...`, `location.replace(...)`, `win.location = ...`).
#[derive(Clone, Debug)]
pub struct RemoteNav {
    pub to: Endpoint,
    pub url: Url,
    pub replace: bool,
    pub referrer_policy: Option<ferrum_net::ReferrerPolicy>,
    pub creator_base_url: Option<Url>,
    pub creator_origin: Option<String>,
    pub user_activation: bool,
}

/// Remote browsing-context focus/blur request queued by `WindowProxy.focus()` / `blur()`.
#[derive(Clone, Copy, Debug)]
pub struct RemoteFocus {
    pub to: Endpoint,
    pub focus: bool,
}

/// Host-facing navigation override for an `<iframe>` initiated by a child
/// realm's `Location` API or `<form>` submission without mutating the `src` attribute.
#[derive(Clone)]
pub enum FrameNav {
    Url(Url, Option<ferrum_net::ReferrerPolicy>),
    Form(ferrum_net::HttpRequest),
}

impl FrameNav {
    pub fn url(&self) -> &Url {
        match self {
            Self::Url(u, _) => u,
            Self::Form(req) => &req.url,
        }
    }
}

/// Host-applied `Location` operation queued for an existing child `Tab` when
/// the parent cannot directly invoke the child runtime (e.g. outside
/// `with_children` or for a scriptless `sandbox="allow-same-origin"` frame).
#[derive(Clone)]
pub enum ChildLocationOp {
    Fragment { url: Url, replace: bool },
    Reload,
}

#[derive(Default)]
pub struct FrameState {
    pub restricted: HashSet<NodeId>,
    pub(crate) proxies: HashMap<Endpoint, ObjId>,
    pub(crate) location_proxies: HashMap<Endpoint, ObjId>,
    pub outbox: VecDeque<Message>,
    pub nav_outbox: VecDeque<RemoteNav>,
    pub focus_outbox: VecDeque<RemoteFocus>,
    pub opaque: bool,
    /// Inherited web origin for an unsandboxed initial `about:blank` document
    /// created by an HTTP(S) opener (WHATWG HTML §7.5.1).
    pub inherited_origin: Option<String>,
    pub forms_disabled: bool,
    pub host_managed: bool,
    pub waiting: usize,
    pub depth: usize,
    pub self_path: FramePath,
    pub parent_path: FramePath,
    pub grandparent_path: FramePath,
    pub frame_name: String,
    pub parent_window_name: Option<String>,
    pub top_window_name: Option<String>,
    pub same_origin_parent: bool,
    pub parent_frames: Vec<FrameEntry>,
    pub top_frames: Vec<FrameEntry>,
    pub parent_frames_synced: bool,
    pub child_frame_entries: HashMap<NodeId, Vec<FrameEntry>>,
    pub child_frame_names: HashMap<NodeId, String>,
    pub name_updates: HashMap<NodeId, String>,
    pub(crate) parent_frame_node: Option<NodeId>,
    pub(crate) frame_element_proxy: Option<ObjId>,
    pub written_docs: HashMap<NodeId, (u64, String)>,
    pub write_seq: u64,
    pub nav_overrides: HashMap<NodeId, (u64, FrameNav)>,
    pub nav_seq: u64,
    pub pending_child_ops: VecDeque<(NodeId, ChildLocationOp)>,
    mirrors: HashMap<NodeId, live::Mirror>,
    functions: live::Functions,
    parent_methods: HashMap<u32, (ObjId, Rc<u32>)>,
    embedding: Option<(NodeId, NodeId)>,
    parent: Weak<RefCell<JsRuntime>>,
}

impl FrameState {
    fn pin_path(path: FramePath, out: &mut std::collections::HashSet<NodeId>) {
        for &node in path.nodes.iter().take(path.len as usize) {
            if node != NodeId::ROOT {
                out.insert(node);
            }
        }
    }

    fn pin_endpoint(endpoint: &Endpoint, out: &mut std::collections::HashSet<NodeId>) {
        match endpoint {
            Endpoint::Child(node) | Endpoint::Sibling(node) | Endpoint::TopChild(node) => {
                out.insert(*node);
            }
            Endpoint::RemotePath(path) => Self::pin_path(*path, out),
            Endpoint::Local | Endpoint::Parent | Endpoint::Top => {}
        }
    }

    pub(crate) fn pinned_nodes(
        &self,
        out: &mut std::collections::HashSet<NodeId>,
    ) {
        out.extend(self.restricted.iter().copied());
        Self::pin_path(self.self_path, out);
        Self::pin_path(self.parent_path, out);
        Self::pin_path(self.grandparent_path, out);
        out.extend(self.child_frame_entries.keys().copied());
        out.extend(self.child_frame_names.keys().copied());
        out.extend(self.name_updates.keys().copied());
        if let Some(node) = self.parent_frame_node {
            out.insert(node);
        }
        out.extend(self.written_docs.keys().copied());
        out.extend(self.nav_overrides.keys().copied());
        out.extend(self.pending_child_ops.iter().map(|(node, _)| *node));
        if let Some((frame, sub)) = self.embedding {
            out.insert(frame);
            out.insert(sub);
        }
        for endpoint in self.proxies.keys().chain(self.location_proxies.keys()) {
            Self::pin_endpoint(endpoint, out);
        }
        for message in &self.outbox {
            Self::pin_endpoint(&message.to, out);
            Self::pin_path(message.source_path, out);
        }
        for nav in &self.nav_outbox {
            Self::pin_endpoint(&nav.to, out);
        }
        out.extend(self.mirrors.keys().copied());
        for mirror in self.mirrors.values() {
            mirror.pinned_nodes(out);
        }
    }

    pub(crate) fn forget_nodes(&mut self, freed: &std::collections::HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.restricted.retain(|node| !freed.contains(node));
        self.child_frame_entries.retain(|node, _| !freed.contains(node));
        self.child_frame_names.retain(|node, _| !freed.contains(node));
        self.name_updates.retain(|node, _| !freed.contains(node));
        if self.parent_frame_node.is_some_and(|node| freed.contains(&node)) {
            self.parent_frame_node = None;
        }
        self.written_docs.retain(|node, _| !freed.contains(node));
        self.nav_overrides.retain(|node, _| !freed.contains(node));
        self.pending_child_ops.retain(|(node, _)| !freed.contains(node));
        self.mirrors.retain(|sub, mirror| {
            mirror.forget_nodes(freed);
            !freed.contains(sub)
        });
    }

    pub(crate) fn has_mirror(&self, sub: NodeId) -> bool {
        self.mirrors.contains_key(&sub)
    }

    pub(crate) fn mirror_realms(&self) -> Vec<u16> {
        self.mirrors
            .values()
            .filter_map(|m| m.realm)
            .collect()
    }

    pub(crate) fn is_live_mirror_realm(&self, rt: &JsRuntime, realm: u16) -> bool {
        realm != 0
            && self.mirrors.iter().any(|(&sub, m)| {
                m.realm == Some(realm)
                    && rt.iframe_docs.get(&m.frame) == Some(&sub)
                    && !self.restricted.contains(&m.frame)
                    && !crate::realms::is_restricted_iframe(rt, m.frame)
                    && crate::realms::connected_active_realm(rt, m.frame).is_some()
            })
    }
}

enum Data {
    Null,
    Undefined,
    Number(f64),
    BigInt(crate::value::BigInt),
    Bool(bool),
    Text(String),
    Array(Vec<Data>),
    Fields(Vec<(String, Data)>),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TargetOrigin {
    Any,
    SameAsSender(String),
    Exact(String),
    OpaqueNeverMatch,
}

impl TargetOrigin {
    pub(crate) fn matches(&self, actual_origin: &str, same_browsing_context: bool) -> bool {
        match self {
            Self::Any => true,
            Self::OpaqueNeverMatch => false,
            Self::SameAsSender(expected) => {
                expected == actual_origin && (actual_origin != "null" || same_browsing_context)
            }
            Self::Exact(expected) => actual_origin != "null" && expected == actual_origin,
        }
    }
}

pub struct Message {
    pub to: Endpoint,
    pub from_realm: u16,
    pub source_path: FramePath,
    data: crate::structured::Snapshot,
    ports: Vec<crate::channels::TransferredPort>,
    origin: String,
    destination: TargetOrigin,
}

fn copy_data(
    rt: &JsRuntime,
    val: &JsVal,
    depth: usize,
    remaining: &mut usize,
    seen: &mut HashSet<ObjId>,
) -> Option<Data> {
    if depth > 48 || ferrum_platform::stack_is_low() {
        return None;
    }
    *remaining = remaining.checked_sub(32)?;
    Some(match val {
        JsVal::Null => Data::Null,
        JsVal::Undefined => Data::Undefined,
        JsVal::Bool(v) => Data::Bool(*v),
        JsVal::Number(n) => Data::Number(*n),
        JsVal::BigInt(n) => {
            *remaining = remaining.checked_sub(n.bits().div_ceil(8))?;
            Data::BigInt(n.clone())
        }
        JsVal::Str(s) => {
            *remaining = remaining.checked_sub(s.len())?;
            Data::Text(s.to_string())
        }
        JsVal::Symbol(_) => return None,
        JsVal::Object(o) => {
            if !seen.insert(*o) {
                return None;
            }
            let obj = &rt.heap[o.0];
            let out = match &obj.kind {
                ObjectKind::Array(a) => {
                    let mut vals = Vec::new();
                    for item in a.iter() {
                        vals.push(copy_data(rt, &item, depth + 1, remaining, seen)?);
                    }
                    Data::Array(vals)
                }
                ObjectKind::Ordinary if *o != rt.global_obj => {
                    let mut fields = Vec::new();
                    for (key, slot) in &obj.props {
                        *remaining = remaining.checked_sub(key.len())?;
                        fields.push((
                            key.as_ref().to_owned(),
                            copy_data(rt, &slot.value, depth + 1, remaining, seen)?,
                        ));
                    }
                    Data::Fields(fields)
                }
                _ => return None,
            };
            seen.remove(o);
            out
        }
    })
}
fn restore(rt: &mut JsRuntime, data: Data) -> JsVal {
    match data {
        Data::Null => JsVal::Null,
        Data::Undefined => JsVal::Undefined,
        Data::Number(n) => JsVal::Number(n),
        Data::BigInt(n) => JsVal::BigInt(n),
        Data::Bool(b) => JsVal::Bool(b),
        Data::Text(s) => JsVal::str(s),
        Data::Array(a) => {
            let items = a.into_iter().map(|v| restore(rt, v)).collect();
            JsVal::Object(rt.alloc_array(items))
        }
        Data::Fields(f) => {
            let o = rt.alloc_plain_obj();
            for (k, v) in f {
                let value = restore(rt, v);
                rt.set_prop_raw(o, &k, value);
            }
            JsVal::Object(o)
        }
    }
}
fn origin(rt: &JsRuntime) -> String {
    if rt.frames.opaque {
        "null".into()
    } else if matches!(rt.base_url.scheme.as_str(), "http" | "https") {
        rt.base_url.origin()
    } else if rt.base_url.scheme == "about"
        && rt.base_url.opaque.as_deref() == Some("blank")
        && let Some(ref inherited) = rt.frames.inherited_origin
    {
        inherited.clone()
    } else {
        "null".into()
    }
}
pub(crate) fn origin_string(rt: &JsRuntime) -> String {
    origin(rt)
}
fn trap_key(rt: &mut JsRuntime, val: Option<&JsVal>) -> String {
    match val {
        Some(JsVal::Symbol(s)) => s.to_string(),
        Some(v) => rt.val_to_string(v),
        None => String::new(),
    }
}

fn is_cross_origin_fallback_key(key: &str) -> bool {
    matches!(
        key,
        "then" | "@@toStringTag" | "@@hasInstance" | "@@isConcatSpreadable"
    )
}

fn security_error(rt: &mut JsRuntime) -> JsVal {
    throw_dom_exception(rt, 18, "SecurityError")
}

fn post(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    if args.is_empty() {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    }
    let target_realm = match this {
        JsVal::Object(o) => rt.realms.realm_for_global(o),
        JsVal::Undefined | JsVal::Null => Some(rt.realms.current),
        _ => None,
    };
    let sender = origin(rt);
    // WebIDL overloads:
    // 1. postMessage(message, targetOrigin, optional sequence<object> transfer = [])
    // 2. postMessage(message, optional WindowPostMessageOptions options = {})
    let has_third = args.get(2).is_some_and(|v| !matches!(v, JsVal::Undefined));
    let (target, transfer_arg, transfer_is_seq) =
        if !has_third
            && matches!(
                args.get(1),
                None | Some(JsVal::Undefined | JsVal::Null | JsVal::Object(_))
            )
        {
            if let Some(opts @ JsVal::Object(_)) = args.get(1) {
                let target = match rt.get_prop(opts, "targetOrigin")? {
                    JsVal::Undefined => "/".into(),
                    v => rt.val_to_string(&v),
                };
                (target, Some(opts), false)
            } else {
                ("/".into(), None, false)
            }
        } else {
            let target = rt.val_to_string(&args[1]);
            let t_arg = match args.get(2) {
                None | Some(JsVal::Undefined) => None,
                Some(v @ JsVal::Object(_)) => {
                    if matches!(
                        rt.get_prop(v, "@@iterator")?,
                        JsVal::Null | JsVal::Undefined
                    ) {
                        return Err(rt.throw_str("TypeError: expected transfer sequence"));
                    }
                    Some(v)
                }
                Some(_) => return Err(rt.throw_str("TypeError: expected transfer sequence")),
            };
            (target, t_arg, true)
        };
    let destination = match target.as_str() {
        "*" => TargetOrigin::Any,
        "/" => TargetOrigin::SameAsSender(sender.clone()),
        _ => {
            let parsed = Url::parse(&target)
                .map_err(|_| throw_dom_exception(rt, 12, "SyntaxError"))?;
            let wo = parsed.web_origin();
            if wo == "null" {
                TargetOrigin::OpaqueNeverMatch
            } else {
                TargetOrigin::Exact(wo)
            }
        }
    };
    let value = args.first().unwrap_or(&JsVal::Undefined);
    let (data, transfers) =
        crate::structured::prepare(rt, value, transfer_arg, transfer_is_seq, 512 * 1024)?;
    if let Some(to_realm) = target_realm
        && (to_realm != 0 || rt.realms.caller != 0)
    {
        if !rt.realms.is_active(to_realm) {
            let _ = crate::structured::commit_transfer(rt, transfers);
            return Ok(JsVal::Undefined);
        }
        if !rt.realms.can_enqueue_message() {
            return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
        }
        let ports = crate::structured::commit_transfer(rt, transfers);
        let msg = crate::realms::InHeapMessage {
            from_realm: rt.realms.caller,
            to_realm,
            data,
            ports,
            origin: sender,
            destination,
        };
        if !rt.realms.enqueue_message(msg) {
            return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
        }
        return Ok(JsVal::Undefined);
    }
    let to = if target_realm == Some(0) {
        Endpoint::Local
    } else {
        match this {
            JsVal::Object(o) => rt
                .frames
                .proxies
                .iter()
                .find_map(|(&target, &id)| (id == o).then_some(target))
                .ok_or_else(|| rt.throw_str("TypeError: invalid window receiver"))?,
            _ => Endpoint::Local,
        }
    };
    if rt.frames.outbox.len() >= 128 {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let ports = crate::structured::commit_transfer(rt, transfers);
    rt.frames.outbox.push_back(Message {
        to,
        from_realm: rt.realms.caller,
        source_path: FramePath::default(),
        data,
        ports,
        origin: sender,
        destination,
    });
    Ok(JsVal::Undefined)
}

/// WHATWG HTML §7.2.2: `window.close()` only closes script-closable top-level
/// auxiliary browsing contexts; nested iframe/ancestor WindowProxies are never
/// script-closable and therefore ignore `close()`.
fn window_close_embedded(_: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    Ok(JsVal::Undefined)
}

fn window_endpoint_for_this(rt: &JsRuntime, this: &JsVal) -> Option<Endpoint> {
    let JsVal::Object(obj) = this else {
        return None;
    };
    if *obj == rt.realms.main_global_obj() {
        return Some(Endpoint::Local);
    }
    rt.frames
        .proxies
        .iter()
        .find_map(|(&ep, &id)| (id == *obj).then_some(ep))
}

fn schedule_window_focus(rt: &mut JsRuntime, this: JsVal, focus: bool) -> Result<JsVal, JsVal> {
    if let JsVal::Object(obj) = this
        && let Some(realm) = rt.realms.realm_for_global(obj)
        && realm != 0
        && let Some(frame) = rt
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .and_then(|m| m.frame_node)
    {
        if focus {
            if crate::realms::connected_active_realm(rt, frame).is_some() {
                crate::web_apis::focus_dom_node(rt, frame);
            }
        } else {
            crate::web_apis::blur_dom_node(rt, frame);
        }
        return Ok(JsVal::Undefined);
    }
    let Some(ep) = window_endpoint_for_this(rt, &this) else {
        return Ok(JsVal::Undefined);
    };
    match ep {
        Endpoint::Local => {
            if !focus && let Some(cur) = rt.focused_node {
                crate::web_apis::blur_dom_node(rt, cur);
            }
            if rt.frames.depth > 0 && rt.frames.focus_outbox.len() < 64 {
                rt.frames
                    .focus_outbox
                    .push_back(RemoteFocus { to: ep, focus });
            }
        }
        Endpoint::Child(frame) => {
            if focus {
                if crate::realms::connected_active_realm(rt, frame).is_none() {
                    return Ok(JsVal::Undefined);
                }
                crate::web_apis::focus_dom_node(rt, frame);
                if rt.focused_node == Some(frame) && rt.frames.focus_outbox.len() < 64 {
                    rt.frames
                        .focus_outbox
                        .push_back(RemoteFocus { to: ep, focus: true });
                }
            } else {
                if rt.focused_node == Some(frame) {
                    crate::web_apis::blur_dom_node(rt, frame);
                }
                if rt.frames.focus_outbox.len() < 64 {
                    rt.frames
                        .focus_outbox
                        .push_back(RemoteFocus { to: ep, focus: false });
                }
            }
        }
        Endpoint::Parent
        | Endpoint::Top
        | Endpoint::Sibling(_)
        | Endpoint::TopChild(_)
        | Endpoint::RemotePath(_) => {
            if rt.frames.focus_outbox.len() < 64 {
                rt.frames
                    .focus_outbox
                    .push_back(RemoteFocus { to: ep, focus });
            }
        }
    }
    Ok(JsVal::Undefined)
}

fn window_focus_proxy(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    schedule_window_focus(rt, this, true)
}

fn window_blur_proxy(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    schedule_window_focus(rt, this, false)
}

fn cached_method(
    rt: &mut JsRuntime,
    handler: ObjId,
    slot: &str,
    name: &'static str,
    f: crate::value::NativeFn,
) -> Result<JsVal, JsVal> {
    if let JsVal::Object(id) = rt.get_prop(&JsVal::Object(handler), slot)? {
        return Ok(JsVal::Object(id));
    }
    let owner_realm = rt.heap[handler.0].realm;
    let id = rt.with_realm(owner_realm, |rt| {
        let id = rt.alloc_native_fn(name, f);
        rt.heap[id.0].constructible = false;
        id
    });
    rt.set_hidden(handler, slot, JsVal::Object(id));
    Ok(JsVal::Object(id))
}

fn jsval_same_proto(cur: &JsVal, next: Option<&JsVal>) -> bool {
    match (cur, next) {
        (JsVal::Null, Some(JsVal::Null)) => true,
        (JsVal::Object(a), Some(JsVal::Object(b))) => a == b,
        _ => false,
    }
}

fn make_descriptor(
    rt: &mut JsRuntime,
    value: JsVal,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> JsVal {
    let d = rt.alloc_plain_obj();
    rt.set_prop_raw(d, "value", value);
    rt.set_prop_raw(d, "writable", JsVal::Bool(writable));
    rt.set_prop_raw(d, "enumerable", JsVal::Bool(enumerable));
    rt.set_prop_raw(d, "configurable", JsVal::Bool(configurable));
    JsVal::Object(d)
}

fn encode_endpoint(rt: &mut JsRuntime, handler: ObjId, ep: Endpoint) {
    let (kind, id) = match ep {
        Endpoint::Local => (0.0, 0.0),
        Endpoint::Parent => (1.0, 0.0),
        Endpoint::Top => (2.0, 0.0),
        Endpoint::Child(n) => (3.0, n.0 as f64),
        Endpoint::Sibling(n) => (4.0, n.0 as f64),
        Endpoint::TopChild(n) => (5.0, n.0 as f64),
        Endpoint::RemotePath(path) => {
            rt.set_hidden(handler, "__ep_kind", JsVal::Number(6.0));
            rt.set_hidden(handler, "__ep_id", JsVal::Number(path.len as f64));
            for (i, key) in ["__ep_p0", "__ep_p1", "__ep_p2", "__ep_p3"].iter().enumerate() {
                rt.set_hidden(handler, key, JsVal::Number(path.nodes[i].0 as f64));
            }
            return;
        }
    };
    rt.set_hidden(handler, "__ep_kind", JsVal::Number(kind));
    rt.set_hidden(handler, "__ep_id", JsVal::Number(id));
}

fn decode_endpoint(rt: &JsRuntime, handler: ObjId) -> Option<Endpoint> {
    let JsVal::Number(kind) = rt.heap[handler.0].props.get("__ep_kind")?.value else {
        return None;
    };
    let id = match rt.heap[handler.0].props.get("__ep_id").map(|s| &s.value) {
        Some(JsVal::Number(n)) => NodeId(*n as usize),
        _ => NodeId(0),
    };
    Some(match kind as u8 {
        0 => Endpoint::Local,
        1 => Endpoint::Parent,
        2 => Endpoint::Top,
        3 => Endpoint::Child(id),
        4 => Endpoint::Sibling(id),
        5 => Endpoint::TopChild(id),
        6 => {
            let mut nodes = [NodeId(0); 4];
            for (i, key) in ["__ep_p0", "__ep_p1", "__ep_p2", "__ep_p3"].iter().enumerate() {
                if let Some(JsVal::Number(n)) = rt.heap[handler.0].props.get(*key).map(|s| &s.value) {
                    nodes[i] = NodeId(*n as usize);
                }
            }
            Endpoint::RemotePath(FramePath {
                nodes,
                len: (id.0 as u8).min(4),
            })
        }
        _ => return None,
    })
}

/// Returns the normalized `about:blank` URL for an empty (already trimmed)
/// or `about:blank` URL optionally followed by `?query` or `#fragment`. All
/// such URLs load the same blank document as in Chrome; the query/fragment is
/// kept in the resulting URL string.
pub fn normalize_about_blank_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Some(String::from("about:blank"));
    }
    if trimmed.len() > 11
        && trimmed.as_bytes()[..11].eq_ignore_ascii_case(b"about:blank")
        && matches!(trimmed.as_bytes()[11], b'?' | b'#')
    {
        return Some(format!("about:blank{}", &trimmed[11..]));
    }
    None
}

pub fn schedule_child_nav(rt: &mut JsRuntime, frame: NodeId, url: Url) {
    schedule_child_nav_with_referrer(rt, frame, url, None);
}

pub fn schedule_child_nav_with_referrer(
    rt: &mut JsRuntime,
    frame: NodeId,
    url: Url,
    referrer_policy: Option<ferrum_net::ReferrerPolicy>,
) {
    crate::realms::detach_frame_realm(rt, frame);
    rt.frames.nav_seq = rt.frames.nav_seq.wrapping_add(1).max(1);
    let seq = rt.frames.nav_seq;
    let restricted = rt.frames.opaque
        || !crate::realms::sandbox_allows(&rt.doc, frame, "allow-same-origin")
        || !matches!(url.scheme.as_str(), "http" | "https")
        || !rt.base_url.same_origin(&url);
    rt.frames.pending_child_ops.retain(|(id, _)| *id != frame);
    rt.frames
        .nav_overrides
        .insert(frame, (seq, FrameNav::Url(url, referrer_policy)));
    // Never lift `restricted` early before the new document commits.
    if restricted {
        rt.frames.restricted.insert(frame);
    }
    rt.doc.mark_dirty();
}

fn schedule_remote_navigation(
    rt: &mut JsRuntime,
    ep: Endpoint,
    raw_url: &str,
    replace: bool,
) -> Result<(), JsVal> {
    let trimmed = raw_url.trim();
    if trimmed
        .as_bytes()
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
    {
        return Err(security_error(rt));
    }
    let resolved = Url::parse_web(trimmed, Some(&rt.document_base_url))
        .map_err(|_| throw_dom_exception(rt, 12, "SyntaxError"))?;
    if resolved.scheme.eq_ignore_ascii_case("javascript") {
        return Err(security_error(rt));
    }
    match ep {
        Endpoint::Local => {
            let is_blank = resolved.scheme == "about" && resolved.opaque.as_deref() == Some("blank");
            let opaque = crate::realms::effective_popup_sandbox(rt, rt.realms.caller)
                .is_some_and(|sb| !sb.allow_same_origin);
            let (creator_base, creator_origin) = if is_blank && !opaque {
                let caller_base = rt
                    .realms
                    .document_base_url_for(rt.realms.caller, &rt.document_base_url)
                    .clone();
                let origin = rt.with_realm(rt.realms.caller, |rt| origin_string(rt));
                (
                    matches!(caller_base.scheme.as_str(), "http" | "https").then_some(caller_base),
                    (!origin.is_empty() && origin != "null").then_some(origin),
                )
            } else {
                (None, None)
            };
            rt.pending_navigation = Some(resolved.to_string());
            rt.pending_navigation_referrer_policy = None;
            rt.pending_navigation_creator_base = creator_base;
            rt.pending_navigation_creator_origin = creator_origin;
            rt.pending_navigation_explicit_blank = is_blank;
            rt.replace_navigation = replace;
        }
        Endpoint::Child(frame) => {
            schedule_child_nav(rt, frame, resolved);
        }
        Endpoint::Parent
        | Endpoint::Top
        | Endpoint::Sibling(_)
        | Endpoint::TopChild(_)
        | Endpoint::RemotePath(_) => {
            if rt.frames.nav_outbox.len() < 64 {
                let is_blank =
                    resolved.scheme == "about" && resolved.opaque.as_deref() == Some("blank");
                let opaque = crate::realms::effective_popup_sandbox(rt, rt.realms.caller)
                    .is_some_and(|sb| !sb.allow_same_origin);
                let (creator_base_url, creator_origin) = if is_blank && !opaque {
                    let caller_base = rt
                        .realms
                        .document_base_url_for(rt.realms.caller, &rt.document_base_url)
                        .clone();
                    let origin = rt.with_realm(rt.realms.caller, |rt| origin_string(rt));
                    (
                        matches!(caller_base.scheme.as_str(), "http" | "https")
                            .then_some(caller_base),
                        (!origin.is_empty() && origin != "null").then_some(origin),
                    )
                } else {
                    (None, None)
                };
                rt.frames.nav_outbox.push_back(RemoteNav {
                    to: ep,
                    url: resolved,
                    replace,
                    referrer_policy: None,
                    creator_base_url,
                    creator_origin,
                    user_activation: rt.fullscreen.transient(),
                });
            }
        }
    }
    Ok(())
}

fn location_endpoint_for_this(rt: &JsRuntime, this: &JsVal) -> Option<Endpoint> {
    let JsVal::Object(obj) = this else {
        return None;
    };
    rt.frames
        .location_proxies
        .iter()
        .find_map(|(&ep, &id)| (id == *obj).then_some(ep))
}

fn remote_location_replace(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let ep = location_endpoint_for_this(rt, &this)
        .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
    let Some(val) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let raw = rt.val_to_string(val);
    schedule_remote_navigation(rt, ep, &raw, true)?;
    Ok(JsVal::Undefined)
}

fn remote_location_assign(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let ep = location_endpoint_for_this(rt, &this)
        .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
    if ep != Endpoint::Parent || same_origin_parent(rt).is_none() {
        return Err(security_error(rt));
    }
    let Some(val) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let raw = rt.val_to_string(val);
    schedule_remote_navigation(rt, ep, &raw, false)?;
    Ok(JsVal::Undefined)
}

fn remote_location_reload(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let ep = location_endpoint_for_this(rt, &this)
        .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
    if ep == Endpoint::Parent
        && let Some(p) = same_origin_parent(rt)
        && let Ok(mut outer) = p.try_borrow_mut()
    {
        outer.pending_reload = true;
        return Ok(JsVal::Undefined);
    }
    Err(security_error(rt))
}

fn remote_location_set_href(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let ep = location_endpoint_for_this(rt, &this)
        .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
    let raw = rt.val_to_string(args.first().unwrap_or(&JsVal::Undefined));
    schedule_remote_navigation(rt, ep, &raw, false)?;
    Ok(JsVal::Undefined)
}

fn location_proxy(rt: &mut JsRuntime, ep: Endpoint) -> JsVal {
    let ep = if ep == Endpoint::Top && rt.frames.depth <= 1 {
        Endpoint::Parent
    } else {
        ep
    };
    if let Some(&id) = rt.frames.location_proxies.get(&ep) {
        return JsVal::Object(id);
    }
    let owner_realm = match ep {
        Endpoint::Child(frame) => crate::realms::connected_active_realm(rt, frame).unwrap_or(0),
        _ => 0,
    };
    let loc = rt.with_realm(owner_realm, |rt| {
        let target = rt.alloc_plain_obj();
        let handler = rt.alloc_plain_obj();
        encode_endpoint(rt, handler, ep);
        rt.set_native_method(handler, "get", remote_location_get);
        rt.set_native_method(handler, "set", remote_location_set);
        rt.set_native_method(handler, "has", remote_location_has);
        rt.set_native_method(handler, "ownKeys", remote_location_own_keys);
        rt.set_native_method(handler, "getOwnPropertyDescriptor", remote_location_gopd);
        rt.set_native_method(handler, "getPrototypeOf", |_, _, _| Ok(JsVal::Null));
        rt.set_native_method(handler, "setPrototypeOf", |_, _, args| {
            Ok(JsVal::Bool(matches!(args.get(1), Some(JsVal::Null))))
        });
        rt.set_native_method(handler, "preventExtensions", |_, _, _| Ok(JsVal::Bool(false)));
        rt.set_native_method(handler, "defineProperty", |rt, _, _| Err(security_error(rt)));
        rt.set_native_method(handler, "deleteProperty", |rt, _, _| Err(security_error(rt)));
        rt.alloc_obj(
            Some(rt.object_proto),
            ObjectKind::Proxy { target, handler },
        )
    });
    rt.frames.location_proxies.insert(ep, loc);
    JsVal::Object(loc)
}

fn remote_location_to_string(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if let JsVal::Object(o) = this
        && rt.frames.location_proxies.get(&Endpoint::Parent) == Some(&o)
        && let Some(p) = same_origin_parent(rt)
        && let Ok(outer) = p.try_borrow()
    {
        return Ok(crate::url_api::field(&outer.base_url, "href"));
    }
    Err(security_error(rt))
}

fn remote_location_get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let key = trap_key(rt, args.get(1));
    if ep == Endpoint::Parent
        && let Some(p) = same_origin_parent(rt)
        && let Ok(outer) = p.try_borrow()
    {
        if crate::url_api::supported(&key) {
            return Ok(crate::url_api::field(&outer.base_url, &key));
        }
        drop(outer);
        match key.as_str() {
            "toString" => {
                return cached_method(rt, handler, "__toString", "toString", remote_location_to_string);
            }
            "replace" => {
                return cached_method(rt, handler, "__replace", "replace", remote_location_replace);
            }
            "assign" => {
                return cached_method(rt, handler, "__assign", "assign", remote_location_assign);
            }
            "reload" => {
                return cached_method(rt, handler, "__reload", "reload", remote_location_reload);
            }
            _ => return Ok(JsVal::Undefined),
        }
    }
    if key == "replace" {
        return cached_method(rt, handler, "__replace", "replace", remote_location_replace);
    }
    if is_cross_origin_fallback_key(&key) {
        return Ok(JsVal::Undefined);
    }
    Err(security_error(rt))
}

fn remote_location_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let key = trap_key(rt, args.get(1));
    if key == "href" {
        let raw = rt.val_to_string(args.get(2).unwrap_or(&JsVal::Undefined));
        schedule_remote_navigation(rt, ep, &raw, false)?;
        return Ok(JsVal::Bool(true));
    }
    Err(security_error(rt))
}

fn remote_location_has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let key = trap_key(rt, args.get(1));
    if ep == Endpoint::Parent && same_origin_parent(rt).is_some() {
        return Ok(JsVal::Bool(
            crate::url_api::supported(&key)
                || matches!(key.as_str(), "replace" | "assign" | "reload" | "toString"),
        ));
    }
    if matches!(key.as_str(), "href" | "replace") {
        return Ok(JsVal::Bool(true));
    }
    if is_cross_origin_fallback_key(&key) {
        return Ok(JsVal::Bool(false));
    }
    Err(security_error(rt))
}

fn remote_location_own_keys(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let keys = vec![
        JsVal::str("href"),
        JsVal::str("replace"),
        JsVal::str("then"),
        JsVal::Symbol(Rc::from("@@toStringTag")),
        JsVal::Symbol(Rc::from("@@hasInstance")),
        JsVal::Symbol(Rc::from("@@isConcatSpreadable")),
    ];
    Ok(JsVal::Object(rt.alloc_array(keys)))
}

fn remote_location_gopd(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let key = trap_key(rt, args.get(1));
    if is_cross_origin_fallback_key(&key) {
        return Ok(JsVal::Undefined);
    }
    if key == "replace" {
        let val = remote_location_get(rt, this, args)?;
        return Ok(make_descriptor(rt, val, false, false, true));
    }
    if key == "href" {
        let d = rt.alloc_plain_obj();
        let setter = rt.alloc_native_fn("set href", remote_location_set_href);
        rt.set_prop_raw(d, "get", JsVal::Undefined);
        rt.set_prop_raw(d, "set", JsVal::Object(setter));
        rt.set_prop_raw(d, "enumerable", JsVal::Bool(false));
        rt.set_prop_raw(d, "configurable", JsVal::Bool(true));
        return Ok(JsVal::Object(d));
    }
    Err(security_error(rt))
}

fn resolve_child_target(rt: &mut JsRuntime, target: &ChildTarget) -> JsVal {
    match *target {
        ChildTarget::SelfWindow => JsVal::Object(rt.global_obj),
        ChildTarget::ParentWindow => proxy(rt, Endpoint::Parent),
        ChildTarget::Sibling(nid) => proxy(rt, Endpoint::Sibling(nid)),
        ChildTarget::TopChild(nid) => proxy(rt, Endpoint::TopChild(nid)),
        ChildTarget::RemotePath(path) => {
            if rt.frames.depth > 0 && path == rt.frames.self_path {
                JsVal::Object(rt.global_obj)
            } else if rt.frames.depth > 1 && path == rt.frames.parent_path {
                proxy(rt, Endpoint::Parent)
            } else if rt.frames.depth == 0 && path.len == 1 {
                proxy(rt, Endpoint::Child(path.nodes[0]))
            } else if rt.frames.depth == 1 && path.len == 1 {
                proxy(rt, Endpoint::Sibling(path.nodes[0]))
            } else if path.len == 1 {
                proxy(rt, Endpoint::TopChild(path.nodes[0]))
            } else {
                proxy(rt, Endpoint::RemotePath(path))
            }
        }
    }
}

fn find_entry_by_path(mut list: &[FrameEntry], path: FramePath) -> Option<&FrameEntry> {
    let mut found: Option<&FrameEntry> = None;
    for i in 0..usize::from(path.len) {
        let nid = path.nodes[i];
        let entry = list.iter().find(|e| e.node_id == nid)?;
        found = Some(entry);
        list = &entry.children;
    }
    found
}

fn ancestor_frame_list(rt: &JsRuntime, ep: Endpoint) -> Option<&[FrameEntry]> {
    match ep {
        Endpoint::Parent => Some(&rt.frames.parent_frames),
        Endpoint::Top => {
            if rt.frames.depth <= 1 {
                Some(&rt.frames.parent_frames)
            } else {
                Some(&rt.frames.top_frames)
            }
        }
        Endpoint::Sibling(nid) => rt
            .frames
            .parent_frames
            .iter()
            .find(|e| matches!(e.target, ChildTarget::Sibling(n) if n == nid))
            .map(|e| e.children.as_slice()),
        Endpoint::TopChild(nid) => {
            let list = if rt.frames.depth <= 1 {
                &rt.frames.parent_frames
            } else {
                &rt.frames.top_frames
            };
            list.iter()
                .find(|e| e.node_id == nid)
                .map(|e| e.children.as_slice())
        }
        Endpoint::RemotePath(path) => {
            if rt.frames.depth == 0 {
                if path.len == 0 {
                    return None;
                }
                let first = rt.frames.child_frame_entries.get(&path.nodes[0])?;
                if path.len == 1 {
                    return Some(first.as_slice());
                }
                let mut rest = path;
                rest.pop_front();
                find_entry_by_path(first, rest).map(|e| e.children.as_slice())
            } else {
                let root_list = if rt.frames.depth <= 1 {
                    &rt.frames.parent_frames
                } else {
                    &rt.frames.top_frames
                };
                find_entry_by_path(root_list, path).map(|e| e.children.as_slice())
            }
        }
        _ => None,
    }
}

fn remote_window_get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(rt.throw_str("TypeError: invalid WindowProxy receiver"));
    };
    let ep = decode_endpoint(rt, handler)
        .ok_or_else(|| rt.throw_str("TypeError: invalid WindowProxy receiver"))?;
    let key = trap_key(rt, args.get(1));
    let proxy_val = proxy(rt, ep);
    // Cross-origin safelisted WindowProxy properties (WHATWG HTML §7.2.3.1).
    match key.as_str() {
        "window" | "self" | "frames" => return Ok(proxy_val),
        "closed" => {
            let is_closed = match ep {
                Endpoint::Sibling(nid) => {
                    rt.frames.parent_frames_synced
                        && !rt
                            .frames
                            .parent_frames
                            .iter()
                            .any(|e| matches!(e.target, ChildTarget::Sibling(n) if n == nid))
                }
                Endpoint::TopChild(nid) => {
                    rt.frames.parent_frames_synced
                        && !rt
                            .frames
                            .top_frames
                            .iter()
                            .any(|e| matches!(e.target, ChildTarget::TopChild(n) if n == nid))
                }
                Endpoint::RemotePath(path) => {
                    if rt.frames.depth == 0 {
                        if path.len == 0 {
                            false
                        } else if let Some(first) = rt.frames.child_frame_entries.get(&path.nodes[0]) {
                            if path.len == 1 {
                                false
                            } else {
                                let mut rest = path;
                                rest.pop_front();
                                find_entry_by_path(first, rest).is_none()
                            }
                        } else {
                            false
                        }
                    } else {
                        let root_list = if rt.frames.depth <= 1 {
                            &rt.frames.parent_frames
                        } else {
                            &rt.frames.top_frames
                        };
                        rt.frames.parent_frames_synced && find_entry_by_path(root_list, path).is_none()
                    }
                }
                _ => false,
            };
            return Ok(JsVal::Bool(is_closed));
        }
        "postMessage" => return cached_method(rt, handler, "__post", "postMessage", post),
        "close" => return cached_method(rt, handler, "__close", "close", window_close_embedded),
        "focus" => return cached_method(rt, handler, "__focus", "focus", window_focus_proxy),
        "blur" => return cached_method(rt, handler, "__blur", "blur", window_blur_proxy),
        "opener" => return Ok(JsVal::Null),
        "location" => return Ok(location_proxy(rt, ep)),
        "top" => {
            let top_ep = if rt.frames.depth == 0 {
                Endpoint::Local
            } else if rt.frames.depth == 1 {
                Endpoint::Parent
            } else {
                Endpoint::Top
            };
            return Ok(proxy(rt, top_ep));
        }
        "parent" => {
            let top_ep = if rt.frames.depth == 0 {
                Endpoint::Local
            } else if rt.frames.depth == 1 {
                Endpoint::Parent
            } else {
                Endpoint::Top
            };
            return Ok(match ep {
                Endpoint::Top => proxy_val,
                Endpoint::Parent => {
                    if rt.frames.depth <= 1 {
                        proxy_val
                    } else if rt.frames.grandparent_path.is_empty() {
                        proxy(rt, Endpoint::Top)
                    } else if rt.frames.grandparent_path.len == 1 {
                        proxy(rt, Endpoint::TopChild(rt.frames.grandparent_path.nodes[0]))
                    } else {
                        proxy(rt, Endpoint::RemotePath(rt.frames.grandparent_path))
                    }
                }
                Endpoint::Sibling(_) => proxy(rt, Endpoint::Parent),
                Endpoint::TopChild(_) => proxy(rt, top_ep),
                Endpoint::RemotePath(path) => {
                    if path.len <= 1 {
                        proxy(rt, top_ep)
                    } else {
                        let parent_path = path.parent_prefix().unwrap();
                        if rt.frames.depth == 0 && parent_path.len == 1 {
                            proxy(rt, Endpoint::Child(parent_path.nodes[0]))
                        } else if rt.frames.depth > 0 && parent_path == rt.frames.self_path {
                            JsVal::Object(rt.global_obj)
                        } else if rt.frames.depth == 1 && parent_path.len == 1 {
                            proxy(rt, Endpoint::Sibling(parent_path.nodes[0]))
                        } else if rt.frames.depth > 1 && parent_path == rt.frames.parent_path {
                            proxy(rt, Endpoint::Parent)
                        } else if parent_path.len == 1 {
                            proxy(rt, Endpoint::TopChild(parent_path.nodes[0]))
                        } else {
                            proxy(rt, Endpoint::RemotePath(parent_path))
                        }
                    }
                }
                _ => proxy_val,
            });
        }
        "length" => {
            let len = ancestor_frame_list(rt, ep).map_or(0, |l| l.len());
            return Ok(JsVal::Number(len as f64));
        }
        _ => {}
    }

    // Indexed child browsing context lookup (WHATWG HTML §7.2.2.2 step 2).
    if let Some(idx) = crate::vm::array::index(&key)
        && let Some(list) = ancestor_frame_list(rt, ep)
    {
        if let Some(target) = list.get(idx).map(|e| e.target.clone()) {
            return Ok(resolve_child_target(rt, &target));
        }
        if ep == Endpoint::Parent && same_origin_parent(rt).is_some() {
            // Fall through to same-origin parent lookup below.
        } else {
            return Err(security_error(rt));
        }
    }

    // Same-origin Parent access: own properties/functions/accessors on parent's global,
    // then named child browsing context fallback, then undefined.
    if ep == Endpoint::Parent && same_origin_parent(rt).is_some() {
        if let Some(val) = same_origin_parent_get(rt, handler, &proxy_val, &key)? {
            if let Some(JsVal::Object(target)) = args.first()
                && let Some(slot) = rt.heap[target.0].props.get_mut(key.as_str())
                && !slot.configurable
                && !slot.accessor
                && !slot.writable
            {
                // Keep mirrored non-configurable, non-writable target slot aligned
                // with fresh cross-runtime clones so Proxy.[[Get]] invariants hold.
                slot.value = val.clone();
            }
            return Ok(val);
        }
        if !key.is_empty()
            && !key.starts_with("@@")
            && let Some(target) = rt
                .frames
                .parent_frames
                .iter()
                .find(|e| e.name == key)
                .map(|e| e.target.clone())
        {
            return Ok(resolve_child_target(rt, &target));
        }
        return Ok(JsVal::Undefined);
    }

    // CrossOriginPropertyFallback (WHATWG HTML §7.2.3.1) takes precedence over
    // cross-origin named child lookup so `<iframe name="then">` cannot turn a
    // cross-origin WindowProxy into a thenable and get/has/gopd remain consistent.
    if is_cross_origin_fallback_key(&key) {
        return Ok(JsVal::Undefined);
    }

    // Cross-origin named child browsing context lookup (WHATWG HTML §7.2.2.2 step 6).
    if !key.is_empty()
        && !key.starts_with("@@")
        && let Some(list) = ancestor_frame_list(rt, ep)
        && let Some(target) = list.iter().find(|e| e.name == key).map(|e| e.target.clone())
    {
        return Ok(resolve_child_target(rt, &target));
    }

    Err(security_error(rt))
}

fn remote_window_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let key = trap_key(rt, args.get(1));
    let val = args.get(2).cloned().unwrap_or(JsVal::Undefined);
    if key == "location" {
        let raw = rt.val_to_string(&val);
        schedule_remote_navigation(rt, ep, &raw, false)?;
        return Ok(JsVal::Bool(true));
    }
    if ep == Endpoint::Parent
        && let Some(p) = same_origin_parent(rt)
    {
        if crate::vm::array::index(&key).is_some()
            || matches!(
                key.as_str(),
                "window" | "self" | "frames" | "top" | "parent" | "closed" | "document"
            )
        {
            return Ok(JsVal::Bool(false));
        }
        let proxy_val = rt
            .frames
            .proxies
            .get(&ep)
            .map(|&id| JsVal::Object(id))
            .unwrap_or_else(|| args.get(3).cloned().unwrap_or(JsVal::Undefined));
        enum ExistingProp {
            ChildSetter(ObjId),
            ReadOnly,
            ParentAccessor,
            WritableOrMissing,
        }
        let existing = {
            let outer = p
                .try_borrow()
                .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
            match outer.own_slot(outer.global_obj, &key) {
                Some(slot) if slot.accessor => match slot.setter() {
                    None => ExistingProp::ReadOnly,
                    Some(setter) => {
                        if let Some(orig_fn) = unwrap_child_func_from_parent(rt, &outer, setter) {
                            ExistingProp::ChildSetter(orig_fn)
                        } else {
                            ExistingProp::ParentAccessor
                        }
                    }
                },
                Some(slot) if !slot.writable => ExistingProp::ReadOnly,
                _ => ExistingProp::WritableOrMissing,
            }
        };
        match existing {
            ExistingProp::ChildSetter(orig_fn) => {
                rt.call_function(orig_fn, proxy_val, &[val])?;
                return Ok(JsVal::Bool(true));
            }
            ExistingProp::ReadOnly => return Ok(JsVal::Bool(false)),
            ExistingProp::ParentAccessor | ExistingProp::WritableOrMissing => {}
        }
        let mut limit = 1_048_576;
        let captured = capture_for_parent(rt, &val, &mut limit)?;
        let mut outer = p
            .try_borrow_mut()
            .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
        let restored = materialize_in_parent(rt, &mut outer, captured)?;
        let global = JsVal::Object(outer.global_obj);
        if matches!(existing, ExistingProp::ParentAccessor) {
            outer.begin_task();
        }
        outer
            .set_prop(&global, &key, restored)
            .map_err(|e| rt.throw_str(outer.format_console_val(&e, 0)))?;
        if matches!(existing, ExistingProp::ParentAccessor) {
            outer.mark_pending_microtasks();
        }
        return Ok(JsVal::Bool(true));
    }
    Err(security_error(rt))
}

fn remote_window_has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let key = trap_key(rt, args.get(1));
    if matches!(
        key.as_str(),
        "window"
            | "self"
            | "frames"
            | "parent"
            | "top"
            | "closed"
            | "length"
            | "location"
            | "opener"
            | "postMessage"
            | "close"
            | "focus"
            | "blur"
    ) {
        return Ok(JsVal::Bool(true));
    }
    if let Some(list) = ancestor_frame_list(rt, ep)
        && let Some(idx) = crate::vm::array::index(&key)
        && idx < list.len()
    {
        return Ok(JsVal::Bool(true));
    }
    if ep == Endpoint::Parent
        && let Some(p) = same_origin_parent(rt)
        && let Ok(mut outer) = p.try_borrow_mut()
    {
        let g = outer.global_obj;
        if outer.has_property(g, &key).unwrap_or(false) {
            return Ok(JsVal::Bool(true));
        }
        drop(outer);
        if !key.is_empty()
            && !key.starts_with("@@")
            && rt.frames.parent_frames.iter().any(|e| e.name == key)
        {
            return Ok(JsVal::Bool(true));
        }
        return Ok(JsVal::Bool(false));
    }
    if is_cross_origin_fallback_key(&key) {
        return Ok(JsVal::Bool(false));
    }
    if !key.is_empty()
        && !key.starts_with("@@")
        && let Some(list) = ancestor_frame_list(rt, ep)
        && list.iter().any(|e| e.name == key)
    {
        return Ok(JsVal::Bool(true));
    }
    Err(security_error(rt))
}

fn remote_window_own_keys(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    let mut push_key = |s: &str, keys: &mut Vec<JsVal>| {
        if seen.insert(s.to_owned()) {
            if s.starts_with("@@") {
                keys.push(JsVal::Symbol(Rc::from(s)));
            } else {
                keys.push(JsVal::str(s));
            }
        }
    };
    if let Some(list) = ancestor_frame_list(rt, ep) {
        for i in 0..list.len() {
            let idx = i.to_string();
            push_key(&idx, &mut keys);
        }
    }
    for k in [
        "window",
        "self",
        "location",
        "close",
        "closed",
        "focus",
        "blur",
        "frames",
        "length",
        "top",
        "opener",
        "parent",
        "postMessage",
    ] {
        push_key(k, &mut keys);
    }
    let is_same_origin_parent = ep == Endpoint::Parent && same_origin_parent(rt).is_some();
    if is_same_origin_parent
        && let Some(p) = same_origin_parent(rt)
        && let Ok(outer) = p.try_borrow()
    {
        let parent_keys: Vec<String> = outer.heap[outer.global_obj.0]
            .props
            .keys()
            .map(|k| k.as_ref().to_owned())
            .collect();
        drop(outer);
        for k in parent_keys {
            push_key(&k, &mut keys);
        }
    }
    if let Some(list) = ancestor_frame_list(rt, ep) {
        let names: Vec<String> = list
            .iter()
            .filter(|e| !e.name.is_empty())
            .map(|e| e.name.clone())
            .collect();
        for name in names {
            push_key(&name, &mut keys);
        }
    }
    if !is_same_origin_parent {
        push_key("then", &mut keys);
        keys.push(JsVal::Symbol(Rc::from("@@toStringTag")));
        keys.push(JsVal::Symbol(Rc::from("@@hasInstance")));
        keys.push(JsVal::Symbol(Rc::from("@@isConcatSpreadable")));
    }
    Ok(JsVal::Object(rt.alloc_array(keys)))
}

fn is_remote_window_builtin_key(key: &str) -> bool {
    matches!(
        key,
        "window"
            | "self"
            | "frames"
            | "parent"
            | "top"
            | "closed"
            | "length"
            | "location"
            | "opener"
            | "postMessage"
            | "close"
            | "focus"
            | "blur"
    )
}

fn remote_window_gopd(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let key = trap_key(rt, args.get(1));
    if let JsVal::Object(handler) = this
        && decode_endpoint(rt, handler) == Some(Endpoint::Parent)
        && let Some(p) = same_origin_parent(rt)
    {
        if !is_remote_window_builtin_key(&key) && crate::vm::array::index(&key).is_none() {
            let slot = {
                let outer = p
                    .try_borrow()
                    .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
                outer.own_slot(outer.global_obj, &key)
            };
            if let Some(slot) = slot {
                let target = match args.first() {
                    Some(JsVal::Object(t)) => Some(*t),
                    _ => None,
                };
                return same_origin_parent_slot_descriptor(rt, handler, target, &p, &key, slot);
            }
            if !key.is_empty()
                && !key.starts_with("@@")
                && let Some(child_target) = rt
                    .frames
                    .parent_frames
                    .iter()
                    .find(|e| e.name == key)
                    .map(|e| e.target.clone())
            {
                let val = resolve_child_target(rt, &child_target);
                return Ok(make_descriptor(rt, val, false, false, true));
            }
            return Ok(JsVal::Undefined);
        }
    } else if is_cross_origin_fallback_key(&key) {
        return Ok(JsVal::Undefined);
    }
    let val = remote_window_get(rt, this, args)?;
    let enumerable = crate::vm::array::index(&key).is_some();
    Ok(make_descriptor(rt, val, false, enumerable, true))
}

fn remote_window_get_proto(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if let JsVal::Object(handler) = this
        && decode_endpoint(rt, handler) == Some(Endpoint::Parent)
        && same_origin_parent(rt).is_some()
    {
        return Ok(JsVal::Object(rt.object_proto));
    }
    Ok(JsVal::Null)
}

fn remote_window_set_proto(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let cur = remote_window_get_proto(rt, this, args)?;
    Ok(JsVal::Bool(jsval_same_proto(&cur, args.get(1))))
}

fn remote_window_define_property(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let Some(p) = (ep == Endpoint::Parent)
        .then(|| same_origin_parent(rt))
        .flatten()
    else {
        return Err(security_error(rt));
    };
    let key = trap_key(rt, args.get(1));
    let Some(JsVal::Object(desc_obj)) = args.get(2) else {
        return Err(rt.throw_str("TypeError: Property description must be an object"));
    };
    if crate::vm::array::index(&key).is_some()
        || matches!(
            key.as_str(),
            "window" | "self" | "frames" | "top" | "parent" | "closed" | "location" | "document"
        )
    {
        return Ok(JsVal::Bool(false));
    }
    let read_field = |rt: &mut JsRuntime, field: &str| -> Result<Option<JsVal>, JsVal> {
        if !rt.has_property(*desc_obj, field)? {
            return Ok(None);
        }
        rt.get_prop(&JsVal::Object(*desc_obj), field).map(Some)
    };
    let read_accessor =
        |rt: &mut JsRuntime, field: &str| -> Result<Option<Option<ObjId>>, JsVal> {
            match read_field(rt, field)? {
                None => Ok(None),
                Some(JsVal::Undefined) => Ok(Some(None)),
                Some(JsVal::Object(f)) if rt.is_callable(f) => Ok(Some(Some(f))),
                _ => Err(rt.throw_str("TypeError: invalid getter or setter")),
            }
        };
    let enumerable = read_field(rt, "enumerable")?.map(|v| v.to_bool());
    let configurable = read_field(rt, "configurable")?.map(|v| v.to_bool());
    let local_value = read_field(rt, "value")?;
    let writable = read_field(rt, "writable")?.map(|v| v.to_bool());
    let local_get = read_accessor(rt, "get")?;
    let local_set = read_accessor(rt, "set")?;
    let is_accessor = local_get.is_some() || local_set.is_some();
    let is_data = local_value.is_some() || writable.is_some();
    if is_accessor && is_data {
        return Err(rt.throw_str("TypeError: cannot mix accessors and data properties"));
    }
    let mut limit = 1_048_576;
    let captured_value = match &local_value {
        Some(v) => Some(capture_for_parent(rt, v, &mut limit)?),
        None => None,
    };
    let captured_get = match local_get {
        None => None,
        Some(None) => Some(None),
        Some(Some(f)) => Some(Some(capture_func_for_parent(rt, f)?)),
    };
    let captured_set = match local_set {
        None => None,
        Some(None) => Some(None),
        Some(Some(f)) => Some(Some(capture_func_for_parent(rt, f)?)),
    };
    let mut outer = p
        .try_borrow_mut()
        .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
    let parent_desc = outer.alloc_plain_obj();
    if let Some(b) = enumerable {
        outer.set_prop_raw(parent_desc, "enumerable", JsVal::Bool(b));
    }
    if let Some(b) = configurable {
        outer.set_prop_raw(parent_desc, "configurable", JsVal::Bool(b));
    }
    if let Some(b) = writable {
        outer.set_prop_raw(parent_desc, "writable", JsVal::Bool(b));
    }
    if let Some(v) = captured_value {
        let materialized = materialize_in_parent(rt, &mut outer, v)?;
        outer.set_prop_raw(parent_desc, "value", materialized);
    }
    if let Some(g) = captured_get {
        let materialized = match g {
            None => JsVal::Undefined,
            Some(ticket) => materialize_func_in_parent(rt, &mut outer, ticket)?,
        };
        outer.set_prop_raw(parent_desc, "get", materialized);
    }
    if let Some(s) = captured_set {
        let materialized = match s {
            None => JsVal::Undefined,
            Some(ticket) => materialize_func_in_parent(rt, &mut outer, ticket)?,
        };
        outer.set_prop_raw(parent_desc, "set", materialized);
    }
    let parent_global = outer.global_obj;
    let ok = outer
        .ordinary_define_from_desc(parent_global, &key, parent_desc)
        .map_err(|e| rt.throw_str(outer.format_console_val(&e, 0)))?;
    let resulting_slot = ok
        .then(|| outer.own_slot(parent_global, &key))
        .flatten();
    drop(outer);
    if ok
        && let Some(slot) = resulting_slot
        && !slot.configurable
        && let Some(JsVal::Object(target)) = args.first()
    {
        // Keep the proxy target synchronized for non-configurable properties so
        // Proxy.[[DefineOwnProperty]] and subsequent getOwnPropertyDescriptor
        // invariant checks stay consistent with the live parent global.
        let mut mirror = rt.own_slot(*target, &key).unwrap_or_else(|| PropSlot {
            enumerable: false,
            writable: false,
            configurable: false,
            ..PropSlot::data(JsVal::Undefined)
        });
        mirror.enumerable = slot.enumerable;
        mirror.configurable = false;
        mirror.accessor = slot.accessor;
        if slot.accessor {
            mirror.value = JsVal::Undefined;
            mirror.writable = false;
            if let Some(g) = local_get {
                mirror.set_getter(g);
            }
            if let Some(s) = local_set {
                mirror.set_setter(s);
            }
        } else {
            mirror.functions = None;
            mirror.writable = slot.writable;
            if let Some(v) = local_value {
                mirror.value = v;
            } else if let Ok(outer) = p.try_borrow()
                && let Some(v) = value_from_parent(rt, handler, &outer, &key, &slot.value)
            {
                mirror.value = v;
            }
        }
        rt.heap[target.0].put(&key, mirror);
    }
    Ok(JsVal::Bool(ok))
}

fn remote_window_delete_property(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let ep = decode_endpoint(rt, handler).ok_or_else(|| security_error(rt))?;
    let Some(p) = (ep == Endpoint::Parent)
        .then(|| same_origin_parent(rt))
        .flatten()
    else {
        return Err(security_error(rt));
    };
    let key = trap_key(rt, args.get(1));
    if crate::vm::array::index(&key).is_some()
        || matches!(
            key.as_str(),
            "window" | "self" | "frames" | "top" | "parent" | "closed" | "location" | "document"
        )
    {
        return Ok(JsVal::Bool(false));
    }
    let mut outer = p
        .try_borrow_mut()
        .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
    let parent_global = outer.global_obj;
    let deleted = outer.delete_property(parent_global, &key);
    drop(outer);
    if deleted
        && let Ok(JsVal::Object(funcs)) = rt.get_prop(&JsVal::Object(handler), "__funcs")
    {
        rt.heap[funcs.0].props.remove(key.as_str());
    }
    Ok(JsVal::Bool(deleted))
}

fn remote_window_proxy(rt: &mut JsRuntime, ep: Endpoint) -> JsVal {
    let win = rt.with_realm(0, |rt| {
        let target = rt.alloc_plain_obj();
        let handler = rt.alloc_plain_obj();
        let funcs = rt.alloc_plain_obj();
        encode_endpoint(rt, handler, ep);
        rt.set_hidden(handler, "__funcs", JsVal::Object(funcs));
        rt.set_native_method(handler, "get", remote_window_get);
        rt.set_native_method(handler, "set", remote_window_set);
        rt.set_native_method(handler, "has", remote_window_has);
        rt.set_native_method(handler, "ownKeys", remote_window_own_keys);
        rt.set_native_method(handler, "getOwnPropertyDescriptor", remote_window_gopd);
        rt.set_native_method(handler, "getPrototypeOf", remote_window_get_proto);
        rt.set_native_method(handler, "setPrototypeOf", remote_window_set_proto);
        rt.set_native_method(handler, "preventExtensions", |_, _, _| Ok(JsVal::Bool(false)));
        rt.set_native_method(handler, "defineProperty", remote_window_define_property);
        rt.set_native_method(handler, "deleteProperty", remote_window_delete_property);
        rt.alloc_obj(
            Some(rt.object_proto),
            ObjectKind::Proxy { target, handler },
        )
    });
    rt.frames.proxies.insert(ep, win);
    JsVal::Object(win)
}

pub(crate) fn install(rt: &mut JsRuntime) {
    rt.set_global_fn("postMessage", post);
    rt.set_global_fn("focus", window_focus_proxy);
    rt.set_global_fn("blur", window_blur_proxy);
    rt.set_global("frameElement", JsVal::Null);
    rt.set_global("origin", JsVal::str(origin(rt)));
}
pub(crate) fn proxy(rt: &mut JsRuntime, target: Endpoint) -> JsVal {
    if target == Endpoint::Local {
        return JsVal::Object(rt.global_obj);
    }
    let target = if target == Endpoint::Top && rt.frames.depth == 1 {
        Endpoint::Parent
    } else {
        target
    };
    if let Some(&id) = rt.frames.proxies.get(&target) {
        return JsVal::Object(id);
    }
    if let Endpoint::Child(frame) = target {
        // An initially restricted window may later commit a same-origin
        // document. Check access in every trap, including retained references.
        return child_window_proxy(rt, frame);
    }
    remote_window_proxy(rt, target)
}

fn current_frame(rt: &JsRuntime, handler: ObjId) -> Option<NodeId> {
    let JsVal::Number(n) = rt.heap[handler.0].props.get("__frame")?.value else {
        return None;
    };
    let frame = NodeId(n as usize);
    let proxy = rt.frames.proxies.get(&Endpoint::Child(frame))?;
    matches!(rt.heap[proxy.0].kind, ObjectKind::Proxy { handler: current, .. } if current == handler)
        .then_some(frame)
}

fn frame_window_get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let handler = match this {
        JsVal::Object(id) => id,
        _ => return Err(rt.throw_str("TypeError: invalid frame window receiver")),
    };
    let target = match args.first() {
        Some(JsVal::Object(id)) => *id,
        _ => return Ok(JsVal::Undefined),
    };
    let key = trap_key(rt, args.get(1));
    let Some(frame) = current_frame(rt, handler) else {
        return Ok(if key == "closed" { JsVal::Bool(true) } else { JsVal::Undefined });
    };
    let proxy_val = rt
        .frames
        .proxies
        .get(&Endpoint::Child(frame))
        .map(|&id| JsVal::Object(id))
        .unwrap_or_else(|| args.get(2).cloned().unwrap_or(JsVal::Undefined));
    let restricted =
        rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame);
    match key.as_str() {
        "window" | "self" | "frames" => return Ok(proxy_val),
        "parent" => {
            let parent_obj = crate::realms::connected_active_realm(rt, frame)
                .and_then(|r| rt.realms.meta(r))
                .map_or(rt.global_obj, |m| m.global_obj);
            return Ok(JsVal::Object(parent_obj));
        }
        "top" => {
            let top_val = rt.with_realm(0, |rt| {
                rt.get_prop(&JsVal::Object(rt.global_obj), "top")
                    .unwrap_or(JsVal::Object(rt.global_obj))
            });
            return Ok(top_val);
        }
        "closed" => return Ok(JsVal::Bool(false)),
        "opener" => return Ok(JsVal::Null),
        "postMessage" => return cached_method(rt, handler, "__post", "postMessage", post),
        "close" => return cached_method(rt, handler, "__close", "close", window_close_embedded),
        "focus" => return cached_method(rt, handler, "__focus", "focus", window_focus_proxy),
        "blur" => return cached_method(rt, handler, "__blur", "blur", window_blur_proxy),
        "length" => {
            let len = rt
                .frames
                .child_frame_entries
                .get(&frame)
                .map_or(0, Vec::len);
            return Ok(JsVal::Number(len as f64));
        }
        "location" => return child_location_proxy(rt, frame, handler),
        _ => {}
    }
    if let Some(idx) = crate::vm::array::index(&key)
        && let Some(target) = rt
            .frames
            .child_frame_entries
            .get(&frame)
            .and_then(|list| list.get(idx))
            .map(|e| e.target.clone())
    {
        return Ok(resolve_child_target(rt, &target));
    }
    if restricted {
        if is_cross_origin_fallback_key(&key) {
            return Ok(JsVal::Undefined);
        }
        if !key.is_empty()
            && !key.starts_with("@@")
            && let Some(target) = rt
                .frames
                .child_frame_entries
                .get(&frame)
                .and_then(|list| list.iter().find(|e| e.name == key))
                .map(|e| e.target.clone())
        {
            return Ok(resolve_child_target(rt, &target));
        }
        return Err(security_error(rt));
    }
    if key == "document" {
        let sub = if let Some(&doc) = rt.iframe_docs.get(&frame) {
            doc
        } else {
            let doc = create_blank_html_subdoc(rt, "");
            rt.iframe_docs.insert(frame, doc);
            doc
        };
        return Ok(wrap_sub_document(rt, sub));
    }
    if let Some(slot) = rt.heap[target.0].props.get(key.as_str()).cloned() {
        if slot.accessor || slot.configurable {
            return rt.get_prop(&JsVal::Object(target), &key);
        }
        // Non-configurable data slot mirrored on `target`: prefer the live child
        // value when the property exists on the linked child so writes on either
        // side stay visible, while keeping target slots aligned for Proxy.[[Get]].
        if live::window_slot_flags(rt, frame, &key).flatten().is_some()
            && let Some(res) = live::window_get(rt, frame, &key)
        {
            if let Ok(ref val) = res
                && let Some(t_slot) = rt.heap[target.0].props.get_mut(key.as_str())
                && !t_slot.accessor
            {
                t_slot.value = val.clone();
            }
            return res;
        }
        return rt.get_prop(&JsVal::Object(target), &key);
    }
    if let Some(result) = live::window_get(rt, frame, &key) {
        let val = result?;
        if !matches!(val, JsVal::Undefined) {
            return Ok(val);
        }
        if !key.is_empty()
            && !key.starts_with("@@")
            && let Some(target) = rt
                .frames
                .child_frame_entries
                .get(&frame)
                .and_then(|list| list.iter().find(|e| e.name == key))
                .map(|e| e.target.clone())
        {
            return Ok(resolve_child_target(rt, &target));
        }
        return Ok(val);
    }
    if !key.is_empty()
        && !key.starts_with("@@")
        && let Some(target) = rt
            .frames
            .child_frame_entries
            .get(&frame)
            .and_then(|list| list.iter().find(|e| e.name == key))
            .map(|e| e.target.clone())
    {
        return Ok(resolve_child_target(rt, &target));
    }
    if let Some(mirror_realm) = rt
        .iframe_docs
        .get(&frame)
        .and_then(|&sub| rt.frames.mirrors.get(&sub))
        .and_then(|m| m.realm)
    {
        return rt.with_realm(mirror_realm, |rt| {
            let g = rt.global_obj;
            rt.get_prop(&JsVal::Object(g), &key)
        });
    }
    let global = rt.global_obj;
    let val = rt.get_prop(&JsVal::Object(global), &key)?;
    if let JsVal::Object(fid) = val {
        if rt.is_callable(fid) {
            let wrappers = match rt.get_prop(&JsVal::Object(handler), "__wrappers")? {
                JsVal::Object(id) => id,
                _ => return Ok(JsVal::Object(fid)),
            };
            let existing = rt.get_prop(&JsVal::Object(wrappers), &key)?;
            if let JsVal::Object(id) = existing {
                return Ok(JsVal::Object(id));
            }
            let wrapper = frame_function_wrapper(rt, fid);
            rt.set_prop_raw(wrappers, &key, JsVal::Object(wrapper));
            return Ok(JsVal::Object(wrapper));
        }
    }
    Ok(val)
}

fn frame_function_wrapper(rt: &mut JsRuntime, target: ObjId) -> ObjId {
    let wrapper = rt.alloc_obj(
        Some(rt.function_proto),
        ObjectKind::Function(JsFunction::bound(target, JsVal::Undefined, Vec::new())),
    );
    rt.heap[wrapper.0].constructible = rt.heap[target.0].constructible;
    for prop in ["name", "length", "prototype"] {
        if let Ok(val) = rt.get_prop(&JsVal::Object(target), prop)
            && !matches!(val, JsVal::Undefined)
        {
            rt.set_prop_raw(wrapper, prop, val);
        }
    }
    wrapper
}

fn frame_window_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else { return Ok(JsVal::Bool(false)) };
    let Some(frame) = current_frame(rt, handler) else { return Ok(JsVal::Bool(false)) };
    let key = trap_key(rt, args.get(1));
    let val = args.get(2).cloned().unwrap_or(JsVal::Undefined);
    let restricted =
        rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame);
    // Per HTML §7.2.2 (`[PutForwards=href]`) and §7.7.4 (`CrossOriginProperties`),
    // assigning `contentWindow.location = url` is permitted even cross-origin.
    if key == "location" {
        if crate::realms::connected_active_realm(rt, frame).is_some() {
            let raw = rt.checked_text(&val)?.to_string();
            live::location_navigate(rt, frame, raw, false, restricted)?;
        }
        return Ok(JsVal::Bool(true));
    }
    if restricted {
        return Err(security_error(rt));
    }
    let Some(JsVal::Object(target)) = args.first() else {
        return Ok(JsVal::Bool(true));
    };
    if matches!(
        key.as_str(),
        "window" | "self" | "frames" | "top" | "parent" | "closed" | "postMessage" | "document"
    ) {
        return Ok(JsVal::Bool(true));
    }
    if let Some(slot) = rt.own_slot(*target, &key) {
        if slot.accessor {
            if let Some(setter) = slot.setter() {
                let receiver = rt
                    .frames
                    .proxies
                    .get(&Endpoint::Child(frame))
                    .map(|&id| JsVal::Object(id))
                    .unwrap_or_else(|| args.get(3).cloned().unwrap_or(JsVal::Undefined));
                rt.call_function(setter, receiver, &[val])?;
                return Ok(JsVal::Bool(true));
            }
            return Ok(JsVal::Bool(false));
        }
        if !slot.writable {
            return Ok(JsVal::Bool(false));
        }
    }
    if let Some(result) = live::window_set(rt, frame, &key, &val) {
        let accepted = result?;
        if accepted.to_bool() {
            let remove_configurable = rt
                .heap[target.0]
                .props
                .get(key.as_str())
                .is_some_and(|s| s.configurable && !s.accessor);
            if remove_configurable {
                rt.heap[target.0].props.remove(key.as_str());
            } else if let Some(t_slot) = rt.heap[target.0].props.get_mut(key.as_str())
                && !t_slot.accessor
                && t_slot.writable
            {
                t_slot.value = val;
            }
        }
        return Ok(accepted);
    }
    rt.set_prop_raw(*target, &key, val);
    Ok(JsVal::Bool(true))
}

fn frame_window_has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let key = trap_key(rt, args.get(1));
    let JsVal::Object(handler) = this else { return Ok(JsVal::Bool(false)) };
    let Some(frame) = current_frame(rt, handler) else { return Ok(JsVal::Bool(key == "closed")) };
    if let Some(idx) = crate::vm::array::index(&key)
        && rt
            .frames
            .child_frame_entries
            .get(&frame)
            .is_some_and(|list| idx < list.len())
    {
        return Ok(JsVal::Bool(true));
    }
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        if matches!(
            key.as_str(),
            "window"
                | "self"
                | "frames"
                | "top"
                | "parent"
                | "closed"
                | "length"
                | "location"
                | "opener"
                | "postMessage"
                | "close"
                | "focus"
                | "blur"
        ) {
            return Ok(JsVal::Bool(true));
        }
        if is_cross_origin_fallback_key(&key) {
            return Ok(JsVal::Bool(false));
        }
        if !key.is_empty()
            && !key.starts_with("@@")
            && rt
                .frames
                .child_frame_entries
                .get(&frame)
                .is_some_and(|list| list.iter().any(|e| e.name == key))
        {
            return Ok(JsVal::Bool(true));
        }
        return Err(security_error(rt));
    }
    if matches!(
        key.as_str(),
        "window"
            | "self"
            | "frames"
            | "top"
            | "parent"
            | "closed"
            | "length"
            | "opener"
            | "postMessage"
            | "close"
            | "focus"
            | "blur"
            | "document"
            | "location"
    ) {
        return Ok(JsVal::Bool(true));
    }
    if let Some(JsVal::Object(target)) = args.first()
        && rt.heap[target.0].props.contains_key(key.as_str())
    {
        return Ok(JsVal::Bool(true));
    }
    if let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some(found) = live::invoke(rt, sub, |child, _| {
            child.has_property(child.global_obj, &key).unwrap_or(false)
        })
    {
        return Ok(JsVal::Bool(found));
    }
    if !key.is_empty()
        && !key.starts_with("@@")
        && rt
            .frames
            .child_frame_entries
            .get(&frame)
            .is_some_and(|list| list.iter().any(|e| e.name == key))
    {
        return Ok(JsVal::Bool(true));
    }
    if rt.has_property(rt.global_obj, &key)? {
        return Ok(JsVal::Bool(true));
    }
    Ok(JsVal::Bool(false))
}

fn child_window_own_keys(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let Some(frame) = current_frame(rt, handler) else {
        return Ok(JsVal::Object(rt.alloc_array(vec![JsVal::str("closed")])));
    };
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    let mut push_key = |k: &str, keys: &mut Vec<JsVal>| {
        if seen.insert(k.to_owned()) {
            if k.starts_with("@@") {
                keys.push(JsVal::Symbol(Rc::from(k)));
            } else {
                keys.push(JsVal::str(k));
            }
        }
    };
    if let Some(entries) = rt.frames.child_frame_entries.get(&frame) {
        let count = entries.len();
        for i in 0..count {
            let idx = i.to_string();
            push_key(&idx, &mut keys);
        }
    }
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        for k in [
            "window",
            "self",
            "location",
            "close",
            "closed",
            "focus",
            "blur",
            "frames",
            "length",
            "top",
            "opener",
            "parent",
            "postMessage",
        ] {
            push_key(k, &mut keys);
        }
        if let Some(entries) = rt.frames.child_frame_entries.get(&frame) {
            let names: Vec<String> = entries
                .iter()
                .filter(|e| !e.name.is_empty())
                .map(|e| e.name.clone())
                .collect();
            for name in names {
                push_key(&name, &mut keys);
            }
        }
        for k in [
            "then",
            "@@toStringTag",
            "@@hasInstance",
            "@@isConcatSpreadable",
        ] {
            push_key(k, &mut keys);
        }
        return Ok(JsVal::Object(rt.alloc_array(keys)));
    }
    for k in [
        "window",
        "self",
        "frames",
        "top",
        "parent",
        "closed",
        "length",
        "opener",
        "postMessage",
        "close",
        "focus",
        "blur",
        "document",
        "location",
    ] {
        push_key(k, &mut keys);
    }
    if let Some(JsVal::Object(target)) = args.first() {
        let target_keys: Vec<String> = rt.heap[target.0]
            .props
            .keys()
            .map(|k| k.as_ref().to_owned())
            .collect();
        for k in target_keys {
            push_key(&k, &mut keys);
        }
    }
    if let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some(child_keys) = live::invoke(rt, sub, |child, _| {
            child.heap[child.global_obj.0]
                .props
                .keys()
                .map(|k| k.as_ref().to_owned())
                .collect::<Vec<_>>()
        })
    {
        for k in child_keys {
            push_key(&k, &mut keys);
        }
    }
    Ok(JsVal::Object(rt.alloc_array(keys)))
}

fn child_window_gopd(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let key = trap_key(rt, args.get(1));
    let Some(frame) = current_frame(rt, handler) else {
        if key == "closed" {
            return Ok(make_descriptor(rt, JsVal::Bool(true), false, false, true));
        }
        return Ok(JsVal::Undefined);
    };
    let proxy_val = rt
        .frames
        .proxies
        .get(&Endpoint::Child(frame))
        .map(|&id| JsVal::Object(id))
        .unwrap_or(JsVal::Undefined);
    let get_args = [
        args.first().cloned().unwrap_or(JsVal::Undefined),
        args.get(1).cloned().unwrap_or(JsVal::Undefined),
        proxy_val,
    ];
    if let Some(idx) = crate::vm::array::index(&key)
        && let Some(target) = rt
            .frames
            .child_frame_entries
            .get(&frame)
            .and_then(|list| list.get(idx))
            .map(|e| e.target.clone())
    {
        let val = resolve_child_target(rt, &target);
        return Ok(make_descriptor(rt, val, false, true, true));
    }
    let restricted =
        rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame);
    if restricted {
        if is_cross_origin_fallback_key(&key) {
            return Ok(JsVal::Undefined);
        }
        if matches!(
            key.as_str(),
            "window"
                | "self"
                | "frames"
                | "top"
                | "parent"
                | "closed"
                | "length"
                | "location"
                | "opener"
                | "postMessage"
                | "close"
                | "focus"
                | "blur"
        ) {
            let val = frame_window_get(rt, this, &get_args)?;
            return Ok(make_descriptor(rt, val, false, false, true));
        }
        if !key.is_empty()
            && !key.starts_with("@@")
            && let Some(target) = rt
                .frames
                .child_frame_entries
                .get(&frame)
                .and_then(|list| list.iter().find(|e| e.name == key))
                .map(|e| e.target.clone())
        {
            let val = resolve_child_target(rt, &target);
            return Ok(make_descriptor(rt, val, false, false, true));
        }
        return Err(security_error(rt));
    }
    let is_std = matches!(
        key.as_str(),
        "window"
            | "self"
            | "frames"
            | "top"
            | "parent"
            | "closed"
            | "length"
            | "opener"
            | "postMessage"
            | "close"
            | "focus"
            | "blur"
            | "document"
            | "location"
    );
    let target_id = match args.first() {
        Some(JsVal::Object(t)) => Some(*t),
        _ => None,
    };
    if let Some(target) = target_id
        && let Some(slot) = rt.own_slot(target, &key)
        && (slot.accessor || slot.configurable)
    {
        return Ok(rt
            .own_property_descriptor_obj(target, &key)
            .unwrap_or(JsVal::Undefined));
    }
    let child_flags = if !is_std {
        live::window_slot_flags(rt, frame, &key).flatten()
    } else {
        None
    };
    if let Some((writable, enumerable, configurable)) = child_flags {
        let val = frame_window_get(rt, this, &get_args)?;
        if !configurable
            && let Some(target) = target_id
        {
            rt.heap[target.0].put(
                &key,
                PropSlot {
                    writable,
                    enumerable,
                    configurable: false,
                    ..PropSlot::data(val.clone())
                },
            );
        }
        return Ok(make_descriptor(rt, val, writable, enumerable, configurable));
    }
    if let Some(target) = target_id
        && rt.heap[target.0].props.contains_key(key.as_str())
    {
        return Ok(rt
            .own_property_descriptor_obj(target, &key)
            .unwrap_or(JsVal::Undefined));
    }
    if !is_std {
        if !key.is_empty()
            && !key.starts_with("@@")
            && let Some(target) = rt
                .frames
                .child_frame_entries
                .get(&frame)
                .and_then(|list| list.iter().find(|e| e.name == key))
                .map(|e| e.target.clone())
        {
            let val = resolve_child_target(rt, &target);
            return Ok(make_descriptor(rt, val, false, false, true));
        }
        return Ok(JsVal::Undefined);
    }
    let val = frame_window_get(rt, this, &get_args)?;
    Ok(make_descriptor(rt, val, true, false, true))
}

fn child_window_get_proto(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Null);
    };
    let Some(frame) = current_frame(rt, handler) else {
        return Ok(JsVal::Null);
    };
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        return Ok(JsVal::Null);
    }
    Ok(JsVal::Object(rt.object_proto))
}

fn child_window_set_proto(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let cur = child_window_get_proto(rt, this, args)?;
    Ok(JsVal::Bool(jsval_same_proto(&cur, args.get(1))))
}

fn child_window_define_property(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    let Some(frame) = current_frame(rt, handler) else {
        return Ok(JsVal::Bool(false));
    };
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        return Err(security_error(rt));
    }
    let Some(JsVal::Object(target)) = args.first() else {
        return Ok(JsVal::Bool(false));
    };
    let key = trap_key(rt, args.get(1));
    let Some(JsVal::Object(desc_obj)) = args.get(2) else {
        return Err(rt.throw_str("TypeError: Property description must be an object"));
    };
    let read_field = |rt: &mut JsRuntime, field: &str| -> Result<Option<JsVal>, JsVal> {
        if !rt.has_property(*desc_obj, field)? {
            return Ok(None);
        }
        rt.get_prop(&JsVal::Object(*desc_obj), field).map(Some)
    };
    let read_accessor =
        |rt: &mut JsRuntime, field: &str| -> Result<Option<Option<ObjId>>, JsVal> {
            match read_field(rt, field)? {
                None => Ok(None),
                Some(JsVal::Undefined) => Ok(Some(None)),
                Some(JsVal::Object(f)) if rt.is_callable(f) => Ok(Some(Some(f))),
                _ => Err(rt.throw_str("TypeError: invalid getter or setter")),
            }
        };
    let enumerable = read_field(rt, "enumerable")?.map(|v| v.to_bool());
    let configurable = read_field(rt, "configurable")?.map(|v| v.to_bool());
    let local_value = read_field(rt, "value")?;
    let writable = read_field(rt, "writable")?.map(|v| v.to_bool());
    let local_get = read_accessor(rt, "get")?;
    let local_set = read_accessor(rt, "set")?;
    let is_accessor = local_get.is_some() || local_set.is_some();
    let is_data = local_value.is_some() || writable.is_some();
    if is_accessor && is_data {
        return Err(rt.throw_str("TypeError: cannot mix accessors and data properties"));
    }
    // For data descriptors on a live same-origin child, define directly on the
    // child's global so configurable properties never shadow live reads/writes
    // on `target`, while non-configurable ones stay mirrored on `target` for
    // Proxy invariant checks.
    if !is_accessor
        && let Some(result) = live::window_define_data(
            rt,
            frame,
            &key,
            enumerable,
            configurable,
            writable,
            local_value.as_ref(),
        )
    {
        let (ok, flags) = result?;
        if ok {
            if let Some((slot_w, slot_e, slot_c)) = flags {
                if slot_c {
                    rt.heap[target.0].props.remove(key.as_str());
                } else {
                    let mirror_val = match local_value {
                        Some(v) => v,
                        None => live::window_get(rt, frame, &key)
                            .transpose()?
                            .unwrap_or(JsVal::Undefined),
                    };
                    rt.heap[target.0].put(
                        &key,
                        PropSlot {
                            writable: slot_w,
                            enumerable: slot_e,
                            configurable: false,
                            ..PropSlot::data(mirror_val)
                        },
                    );
                }
            }
        }
        return Ok(JsVal::Bool(ok));
    }
    let local_desc = rt.alloc_plain_obj();
    if let Some(b) = enumerable {
        rt.set_prop_raw(local_desc, "enumerable", JsVal::Bool(b));
    }
    if let Some(b) = configurable {
        rt.set_prop_raw(local_desc, "configurable", JsVal::Bool(b));
    }
    if let Some(b) = writable {
        rt.set_prop_raw(local_desc, "writable", JsVal::Bool(b));
    }
    if let Some(v) = local_value {
        rt.set_prop_raw(local_desc, "value", v);
    }
    if let Some(g) = local_get {
        rt.set_prop_raw(local_desc, "get", g.map_or(JsVal::Undefined, JsVal::Object));
    }
    if let Some(s) = local_set {
        rt.set_prop_raw(local_desc, "set", s.map_or(JsVal::Undefined, JsVal::Object));
    }
    let ok = rt.ordinary_define_from_desc(*target, &key, local_desc)?;
    Ok(JsVal::Bool(ok))
}

fn child_window_delete_property(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    let Some(frame) = current_frame(rt, handler) else {
        return Ok(JsVal::Bool(false));
    };
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        return Err(security_error(rt));
    }
    let Some(JsVal::Object(target)) = args.first() else {
        return Ok(JsVal::Bool(false));
    };
    let key = trap_key(rt, args.get(1));
    if !rt.delete_property(*target, &key) {
        return Ok(JsVal::Bool(false));
    }
    if let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some(child_ok) = live::invoke(rt, sub, |child, _| {
            child.delete_property(child.global_obj, &key)
        })
    {
        return Ok(JsVal::Bool(child_ok));
    }
    Ok(JsVal::Bool(true))
}

fn child_window_proxy(rt: &mut JsRuntime, frame: NodeId) -> JsVal {
    let owner_realm = crate::realms::connected_active_realm(rt, frame).unwrap_or(0);
    let win = rt.with_realm(owner_realm, |rt| {
        let target = rt.alloc_plain_obj();
        let handler = rt.alloc_plain_obj();
        let wrappers = rt.alloc_plain_obj();
        rt.set_hidden(handler, "__frame", JsVal::Number(frame.0 as f64));
        rt.set_hidden(handler, "__wrappers", JsVal::Object(wrappers));
        rt.set_native_method(handler, "get", frame_window_get);
        rt.set_native_method(handler, "set", frame_window_set);
        rt.set_native_method(handler, "has", frame_window_has);
        rt.set_native_method(handler, "ownKeys", child_window_own_keys);
        rt.set_native_method(handler, "getOwnPropertyDescriptor", child_window_gopd);
        rt.set_native_method(handler, "getPrototypeOf", child_window_get_proto);
        rt.set_native_method(handler, "setPrototypeOf", child_window_set_proto);
        rt.set_native_method(handler, "preventExtensions", |_, _, _| Ok(JsVal::Bool(false)));
        rt.set_native_method(handler, "defineProperty", child_window_define_property);
        rt.set_native_method(handler, "deleteProperty", child_window_delete_property);
        rt.alloc_obj(
            Some(rt.object_proto),
            ObjectKind::Proxy { target, handler },
        )
    });
    rt.frames.proxies.insert(Endpoint::Child(frame), win);
    JsVal::Object(win)
}

fn frame_element_call_parent_method(
    rt: &mut JsRuntime,
    name: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(frame_id) = rt.frames.parent_frame_node else {
        return Err(security_error(rt));
    };
    let Some(p) = same_origin_parent(rt) else {
        return Err(security_error(rt));
    };
    let JsVal::Str(method) = name else {
        return Err(rt.throw_str("TypeError: Invalid frameElement method"));
    };
    let mut parent = p
        .try_borrow_mut()
        .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
    let el_val = wrap_dom_node(&mut parent, frame_id);
    let func_val = parent
        .get_prop(&el_val, method.as_ref())
        .map_err(|err| rt.throw_str(parent.format_console_val(&err, 0)))?;
    let JsVal::Object(func_id) = func_val else {
        return Err(rt.throw_str("TypeError: frameElement method unavailable"));
    };
    let mut limit = 1_048_576;
    let mut params = Vec::with_capacity(args.len());
    for v in args {
        let data = copy_data(rt, v, 0, &mut limit, &mut HashSet::new())
            .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
        params.push(restore(&mut parent, data));
    }
    let result = parent
        .call_function(func_id, el_val, &params)
        .map_err(|err| rt.throw_str(parent.format_console_val(&err, 0)))?;
    let data = copy_data(&parent, &result, 0, &mut limit, &mut HashSet::new())
        .unwrap_or(Data::Undefined);
    Ok(restore(rt, data))
}

fn frame_element_bound_method(
    rt: &mut JsRuntime,
    handler: ObjId,
    method: &str,
) -> Result<JsVal, JsVal> {
    if let Ok(JsVal::Object(methods)) = rt.get_prop(&JsVal::Object(handler), "__methods")
        && let Some(slot) = rt.heap[methods.0].props.get(method)
    {
        return Ok(slot.value.clone());
    }
    let bound = rt.with_realm(0, |rt| {
        let target = rt.alloc_native_fn("HTMLIFrameElement", frame_element_call_parent_method);
        rt.alloc_obj(
            Some(rt.function_proto),
            ObjectKind::Function(JsFunction::bound(target, JsVal::str(method), Vec::new())),
        )
    });
    if let Ok(JsVal::Object(methods)) = rt.get_prop(&JsVal::Object(handler), "__methods") {
        rt.set_prop_raw(methods, method, JsVal::Object(bound));
    }
    Ok(JsVal::Object(bound))
}

fn is_frame_element_method(key: &str) -> bool {
    matches!(
        key,
        "getAttribute"
            | "setAttribute"
            | "removeAttribute"
            | "hasAttribute"
            | "toggleAttribute"
            | "getAttributeNames"
            | "remove"
            | "matches"
            | "getBoundingClientRect"
            | "focus"
            | "blur"
    )
}

fn is_frame_element_bridged_prop(key: &str) -> bool {
    matches!(
        key,
        "tagName"
            | "nodeName"
            | "localName"
            | "nodeType"
            | "namespaceURI"
            | "id"
            | "name"
            | "src"
            | "srcdoc"
            | "allow"
            | "allowFullscreen"
            | "className"
            | "title"
            | "width"
            | "height"
            | "tabIndex"
            | "isConnected"
            | "referrerPolicy"
            | "loading"
            | "scrolling"
            | "frameBorder"
            | "innerHTML"
            | "outerHTML"
            | "textContent"
            | "clientWidth"
            | "clientHeight"
            | "offsetWidth"
            | "offsetHeight"
            | "scrollWidth"
            | "scrollHeight"
    )
}

fn frame_element_get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(security_error(rt));
    };
    let key = trap_key(rt, args.get(1));
    match key.as_str() {
        "contentWindow" => return Ok(JsVal::Object(rt.global_obj)),
        "contentDocument" => return Ok(JsVal::Object(rt.realms.main_doc_obj())),
        _ => {}
    }
    if is_frame_element_method(&key) {
        return frame_element_bound_method(rt, handler, &key);
    }
    if is_frame_element_bridged_prop(&key)
        && let Some(frame_id) = rt.frames.parent_frame_node
        && let Some(p) = same_origin_parent(rt)
        && let Ok(mut parent) = p.try_borrow_mut()
    {
        let el_val = wrap_dom_node(&mut parent, frame_id);
        let val = parent
            .get_prop(&el_val, &key)
            .map_err(|err| rt.throw_str(parent.format_console_val(&err, 0)))?;
        let mut limit = 1_048_576;
        if let Some(data) = copy_data(&parent, &val, 0, &mut limit, &mut HashSet::new()) {
            drop(parent);
            return Ok(restore(rt, data));
        }
        return Ok(JsVal::Undefined);
    }
    if let Some(JsVal::Object(target)) = args.first() {
        return rt.get_prop(&JsVal::Object(*target), &key);
    }
    Ok(JsVal::Undefined)
}

fn frame_element_set(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let key = trap_key(rt, args.get(1));
    let val = args.get(2).cloned().unwrap_or(JsVal::Undefined);
    if is_frame_element_bridged_prop(&key) {
        let Some(frame_id) = rt.frames.parent_frame_node else {
            return Err(security_error(rt));
        };
        let Some(p) = same_origin_parent(rt) else {
            return Err(security_error(rt));
        };
        let mut parent = p
            .try_borrow_mut()
            .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
        let mut limit = 1_048_576;
        let data = copy_data(rt, &val, 0, &mut limit, &mut HashSet::new())
            .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
        let restored = restore(&mut parent, data);
        let el_val = wrap_dom_node(&mut parent, frame_id);
        parent
            .set_prop(&el_val, &key, restored)
            .map_err(|err| rt.throw_str(parent.format_console_val(&err, 0)))?;
        return Ok(JsVal::Bool(true));
    }
    if let Some(JsVal::Object(target)) = args.first() {
        rt.set_prop_raw(*target, &key, val);
    }
    Ok(JsVal::Bool(true))
}

fn frame_element_has(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let key = trap_key(rt, args.get(1));
    if matches!(key.as_str(), "contentWindow" | "contentDocument")
        || is_frame_element_method(&key)
        || is_frame_element_bridged_prop(&key)
    {
        return Ok(JsVal::Bool(true));
    }
    if let Some(JsVal::Object(target)) = args.first() {
        return rt.has_property(*target, &key).map(JsVal::Bool);
    }
    Ok(JsVal::Bool(false))
}

fn get_frame_element(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if rt.frames.opaque || !rt.frames.same_origin_parent || rt.frames.parent_frame_node.is_none() {
        return Ok(JsVal::Null);
    }
    if let Some(id) = rt.frames.frame_element_proxy {
        return Ok(JsVal::Object(id));
    }
    let obj = rt.with_realm(0, |rt| {
        let proto = rt
            .dom_interfaces
            .get("HTMLIFrameElement")
            .copied()
            .unwrap_or(rt.dom_proto);
        let target = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
        let handler = rt.alloc_plain_obj();
        let methods = rt.alloc_plain_obj();
        rt.set_hidden(handler, "__methods", JsVal::Object(methods));
        rt.set_native_method(handler, "get", frame_element_get);
        rt.set_native_method(handler, "set", frame_element_set);
        rt.set_native_method(handler, "has", frame_element_has);
        rt.set_native_method(handler, "getPrototypeOf", |rt, _, _| {
            let p = rt
                .dom_interfaces
                .get("HTMLIFrameElement")
                .copied()
                .unwrap_or(rt.dom_proto);
            Ok(JsVal::Object(p))
        });
        rt.alloc_obj(Some(proto), ObjectKind::Proxy { target, handler })
    });
    rt.frames.frame_element_proxy = Some(obj);
    Ok(JsVal::Object(obj))
}

const CHILD_LOCATION_KEYS: &[&str] = &[
    "href", "origin", "protocol", "host", "hostname", "port", "pathname", "search", "hash",
    "username", "password", "assign", "replace", "reload", "toString",
];

enum LocationAccess {
    Active(NodeId),
    Restricted(NodeId),
    Detached,
}

fn location_access(rt: &JsRuntime, loc_handler: ObjId) -> LocationAccess {
    let Some(JsVal::Object(win_handler)) = rt.heap[loc_handler.0]
        .props
        .get("__win_handler")
        .map(|slot| &slot.value)
    else {
        return LocationAccess::Detached;
    };
    let Some(JsVal::Number(n)) = rt.heap[win_handler.0]
        .props
        .get("__frame")
        .map(|slot| &slot.value)
    else {
        return LocationAccess::Detached;
    };
    let frame = NodeId(*n as usize);
    if crate::realms::connected_active_realm(rt, frame).is_none() {
        return LocationAccess::Detached;
    }
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        return LocationAccess::Restricted(frame);
    }
    if current_frame(rt, *win_handler).is_some() {
        LocationAccess::Active(frame)
    } else {
        LocationAccess::Detached
    }
}

fn location_receiver_access(rt: &mut JsRuntime, this: &JsVal) -> Result<LocationAccess, JsVal> {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let ObjectKind::Proxy { handler, .. } = rt.heap[id.0].kind else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if !rt.heap[handler.0].props.contains_key("__win_handler") {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    Ok(location_access(rt, handler))
}

fn child_location_assign(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let frame = match location_receiver_access(rt, &this)? {
        LocationAccess::Active(frame) => frame,
        LocationAccess::Restricted(_) => return Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Detached => return Ok(JsVal::Undefined),
    };
    if let Some(arg) = args.first() {
        let raw = rt.checked_text(arg)?.to_string();
        live::location_navigate(rt, frame, raw, false, false)?;
    }
    Ok(JsVal::Undefined)
}

fn child_location_replace(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (frame, restricted) = match location_receiver_access(rt, &this)? {
        LocationAccess::Active(frame) => (frame, false),
        LocationAccess::Restricted(frame) => (frame, true),
        LocationAccess::Detached => return Ok(JsVal::Undefined),
    };
    if let Some(arg) = args.first() {
        let raw = rt.checked_text(arg)?.to_string();
        live::location_navigate(rt, frame, raw, true, restricted)?;
    }
    Ok(JsVal::Undefined)
}

fn child_location_reload(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let frame = match location_receiver_access(rt, &this)? {
        LocationAccess::Active(frame) => frame,
        LocationAccess::Restricted(_) => return Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Detached => return Ok(JsVal::Undefined),
    };
    live::location_reload(rt, frame)?;
    Ok(JsVal::Undefined)
}

fn child_location_to_string(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match location_receiver_access(rt, &this)? {
        LocationAccess::Active(_) | LocationAccess::Detached => rt.get_prop(&this, "href"),
        LocationAccess::Restricted(_) => Err(throw_dom_exception(rt, 18, "SecurityError")),
    }
}

fn cached_loc_method(
    rt: &mut JsRuntime,
    handler: ObjId,
    slot: &str,
    name: &'static str,
    func: crate::value::NativeFn,
) -> Result<JsVal, JsVal> {
    if let JsVal::Object(id) = rt.get_prop(&JsVal::Object(handler), slot)? {
        return Ok(JsVal::Object(id));
    }
    let id = rt.alloc_native_fn(name, func);
    rt.heap[id.0].constructible = false;
    rt.set_hidden(handler, slot, JsVal::Object(id));
    Ok(JsVal::Object(id))
}

fn frame_location_read_active(
    rt: &mut JsRuntime,
    handler: ObjId,
    frame: NodeId,
    key: &str,
) -> Result<Option<JsVal>, JsVal> {
    match key {
        "@@toStringTag" => Ok(Some(JsVal::str("Location"))),
        "toString" => cached_loc_method(rt, handler, "__toString", "toString", child_location_to_string).map(Some),
        "assign" => cached_loc_method(rt, handler, "__assign", "assign", child_location_assign).map(Some),
        "replace" => cached_loc_method(rt, handler, "__replace", "replace", child_location_replace).map(Some),
        "reload" => cached_loc_method(rt, handler, "__reload", "reload", child_location_reload).map(Some),
        _ if crate::url_api::supported(key) => {
            if let Some(val) = live::location_get(rt, frame, key) {
                Ok(Some(val))
            } else {
                let blank = Url::parse("about:blank").unwrap();
                Ok(Some(crate::url_api::field(&blank, key)))
            }
        }
        _ => Ok(None),
    }
}

fn frame_location_get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Err(rt.throw_str("TypeError: invalid frame location receiver"));
    };
    let target = match args.first() {
        Some(JsVal::Object(id)) => *id,
        _ => return Ok(JsVal::Undefined),
    };
    let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
    let frame = match location_access(rt, handler) {
        LocationAccess::Active(frame) => frame,
        LocationAccess::Restricted(_) => {
            // Per HTML §7.7.4 (`CrossOriginProperties(Location)`), reading `.replace`
            // is permitted cross-origin; all other reads throw `SecurityError`.
            if key == "replace" {
                return cached_loc_method(rt, handler, "__replace", "replace", child_location_replace);
            }
            return Err(throw_dom_exception(rt, 18, "SecurityError"));
        }
        LocationAccess::Detached => {
            return match key.as_str() {
                "@@toStringTag" => Ok(JsVal::str("Location")),
                "toString" => {
                    cached_loc_method(rt, handler, "__toString", "toString", child_location_to_string)
                }
                "assign" => {
                    cached_loc_method(rt, handler, "__assign", "assign", child_location_assign)
                }
                "replace" => {
                    cached_loc_method(rt, handler, "__replace", "replace", child_location_replace)
                }
                "reload" => {
                    cached_loc_method(rt, handler, "__reload", "reload", child_location_reload)
                }
                _ if crate::url_api::supported(&key) => Ok(JsVal::str("")),
                _ => Ok(JsVal::Undefined),
            };
        }
    };
    if let Some(val) = frame_location_read_active(rt, handler, frame, &key)? {
        Ok(val)
    } else {
        rt.get_prop(&JsVal::Object(target), &key)
    }
}

fn frame_location_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
    let val = args.get(2).cloned().unwrap_or(JsVal::Undefined);
    let frame = match location_access(rt, handler) {
        LocationAccess::Active(frame) => frame,
        LocationAccess::Restricted(frame) => {
            // Per HTML §7.7.4 (`CrossOriginProperties(Location)`), assigning `.href`
            // is permitted cross-origin; all other writes throw `SecurityError`.
            if key == "href" {
                let raw = rt.checked_text(&val)?.to_string();
                live::location_navigate(rt, frame, raw, false, true)?;
                return Ok(JsVal::Bool(true));
            }
            return Err(throw_dom_exception(rt, 18, "SecurityError"));
        }
        LocationAccess::Detached => return Ok(JsVal::Bool(false)),
    };
    let handled = live::location_set(rt, frame, &key, &val)?;
    Ok(JsVal::Bool(handled))
}

fn frame_location_has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    match location_access(rt, handler) {
        LocationAccess::Active(_) => {}
        LocationAccess::Restricted(_) => return Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Detached => return Ok(JsVal::Bool(false)),
    }
    let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
    Ok(JsVal::Bool(
        crate::url_api::supported(&key)
            || matches!(key.as_str(), "assign" | "replace" | "reload" | "toString" | "valueOf"),
    ))
}

fn frame_location_own_keys(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
    };
    match location_access(rt, handler) {
        LocationAccess::Active(_) => {
            let keys = CHILD_LOCATION_KEYS.iter().map(|&k| JsVal::str(k)).collect();
            Ok(JsVal::Object(rt.alloc_array(keys)))
        }
        LocationAccess::Restricted(_) => Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Detached => Ok(JsVal::Object(rt.alloc_array(Vec::new()))),
    }
}

fn frame_location_get_own_property_descriptor(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Undefined);
    };
    let frame = match location_access(rt, handler) {
        LocationAccess::Active(frame) => frame,
        LocationAccess::Restricted(_) => return Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Detached => return Ok(JsVal::Undefined),
    };
    let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
    if !CHILD_LOCATION_KEYS.contains(&key.as_str()) {
        return Ok(JsVal::Undefined);
    }
    let Some(value) = frame_location_read_active(rt, handler, frame, &key)? else {
        return Ok(JsVal::Undefined);
    };
    let desc = rt.alloc_plain_obj();
    rt.set_prop_raw(desc, "value", value);
    rt.set_prop_raw(
        desc,
        "writable",
        JsVal::Bool(crate::url_api::supported(&key) && key != "origin"),
    );
    rt.set_prop_raw(desc, "enumerable", JsVal::Bool(true));
    // Report `configurable: true` to satisfy Proxy invariants against the empty target.
    rt.set_prop_raw(desc, "configurable", JsVal::Bool(true));
    Ok(JsVal::Object(desc))
}

fn frame_location_define_property(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    match location_access(rt, handler) {
        LocationAccess::Restricted(_) => Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Active(_) | LocationAccess::Detached => Ok(JsVal::Bool(false)),
    }
}

fn frame_location_delete_property(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    match location_access(rt, handler) {
        LocationAccess::Restricted(_) => Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Active(_) | LocationAccess::Detached => Ok(JsVal::Bool(false)),
    }
}

fn frame_location_get_prototype_of(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Null);
    };
    match location_access(rt, handler) {
        LocationAccess::Restricted(_) => Ok(JsVal::Null),
        LocationAccess::Active(_) | LocationAccess::Detached => Ok(JsVal::Object(rt.object_proto)),
    }
}

fn frame_location_set_prototype_of(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    match location_access(rt, handler) {
        LocationAccess::Restricted(_) => Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Active(_) | LocationAccess::Detached => {
            let same = matches!(args.get(1), Some(JsVal::Object(p)) if *p == rt.object_proto);
            Ok(JsVal::Bool(same))
        }
    }
}

fn frame_location_prevent_extensions(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else {
        return Ok(JsVal::Bool(false));
    };
    match location_access(rt, handler) {
        LocationAccess::Restricted(_) => Err(throw_dom_exception(rt, 18, "SecurityError")),
        LocationAccess::Active(_) | LocationAccess::Detached => Ok(JsVal::Bool(false)),
    }
}

fn child_location_proxy(
    rt: &mut JsRuntime,
    _frame: NodeId,
    win_handler: ObjId,
) -> Result<JsVal, JsVal> {
    if let JsVal::Object(id) = rt.get_prop(&JsVal::Object(win_handler), "__location")? {
        return Ok(JsVal::Object(id));
    }
    let target = rt.alloc_plain_obj();
    let handler = rt.alloc_plain_obj();
    rt.set_hidden(handler, "__win_handler", JsVal::Object(win_handler));
    rt.set_native_method(handler, "get", frame_location_get);
    rt.set_native_method(handler, "set", frame_location_set);
    rt.set_native_method(handler, "has", frame_location_has);
    rt.set_native_method(handler, "ownKeys", frame_location_own_keys);
    rt.set_native_method(
        handler,
        "getOwnPropertyDescriptor",
        frame_location_get_own_property_descriptor,
    );
    rt.set_native_method(handler, "defineProperty", frame_location_define_property);
    rt.set_native_method(handler, "deleteProperty", frame_location_delete_property);
    rt.set_native_method(handler, "getPrototypeOf", frame_location_get_prototype_of);
    rt.set_native_method(handler, "setPrototypeOf", frame_location_set_prototype_of);
    rt.set_native_method(
        handler,
        "preventExtensions",
        frame_location_prevent_extensions,
    );
    let loc = rt.alloc_obj(
        Some(rt.object_proto),
        ObjectKind::Proxy { target, handler },
    );
    rt.set_hidden(win_handler, "__location", JsVal::Object(loc));
    Ok(JsVal::Object(loc))
}

pub(crate) fn location_proxy_for_doc(rt: &mut JsRuntime, sub: NodeId) -> Option<JsVal> {
    let frame = live::mirror_frame(rt, sub)?;
    if crate::realms::connected_active_realm(rt, frame).is_none()
        || rt.frames.restricted.contains(&frame)
        || crate::realms::is_restricted_iframe(rt, frame)
    {
        return None;
    }
    let JsVal::Object(win) = proxy(rt, Endpoint::Child(frame)) else {
        return None;
    };
    let ObjectKind::Proxy { handler, .. } = rt.heap[win.0].kind else {
        return None;
    };
    child_location_proxy(rt, frame, handler).ok()
}

pub(crate) fn navigate_mirrored_doc(
    rt: &mut JsRuntime,
    sub: NodeId,
    raw: String,
) -> Option<Result<(), JsVal>> {
    let frame = live::mirror_frame(rt, sub)?;
    if crate::realms::connected_active_realm(rt, frame).is_none() {
        return Some(Ok(()));
    }
    let restricted =
        rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame);
    Some(live::location_navigate(rt, frame, raw, false, restricted))
}

pub fn embedded(
    rt: &mut JsRuntime,
    depth: usize,
    opaque: bool,
    disable_forms: bool,
    frame_name: &str,
    parent_frame_node: NodeId,
) {
    rt.frames.depth = depth;
    rt.frames.opaque = opaque;
    rt.frames.forms_disabled = disable_forms;
    rt.frames.frame_name = frame_name.to_owned();
    rt.frames.parent_frame_node = Some(parent_frame_node);
    rt.realms.set_main_depth(depth.min(u8::MAX as usize) as u8);
    let parent = proxy(rt, Endpoint::Parent);
    let top = if depth <= 1 {
        parent.clone()
    } else {
        proxy(rt, Endpoint::Top)
    };
    rt.set_global("name", JsVal::str(frame_name));
    rt.set_global("parent", parent);
    rt.set_global("top", top);
    rt.set_global("origin", JsVal::str(origin(rt)));
    let g = rt.global_obj;
    rt.native_getter(g, "frameElement", "get frameElement", get_frame_element);
}

pub fn set_ancestor_paths(
    rt: &mut JsRuntime,
    self_path: FramePath,
    parent_path: FramePath,
    grandparent_path: FramePath,
) {
    rt.frames.self_path = self_path;
    rt.frames.parent_path = parent_path;
    rt.frames.grandparent_path = grandparent_path;
}

pub fn sync_remote_state(
    rt: &mut JsRuntime,
    parent_frames: Vec<FrameEntry>,
    top_frames: Vec<FrameEntry>,
    same_origin_parent: bool,
    parent_window_name: Option<String>,
    top_window_name: Option<String>,
) {
    rt.frames.parent_frames = parent_frames;
    rt.frames.top_frames = top_frames;
    rt.frames.parent_frames_synced = true;
    rt.frames.same_origin_parent = same_origin_parent && !rt.frames.opaque;
    rt.frames.parent_window_name = if rt.frames.same_origin_parent {
        parent_window_name.filter(|n| !n.is_empty())
    } else {
        None
    };
    rt.frames.top_window_name = if !rt.frames.opaque {
        top_window_name.filter(|n| !n.is_empty())
    } else {
        None
    };
    if !rt.frames.same_origin_parent {
        rt.frames.frame_element_proxy = None;
    }
}

pub fn set_child_frame_entries(rt: &mut JsRuntime, frame: NodeId, entries: Vec<FrameEntry>) {
    rt.frames.child_frame_entries.insert(frame, entries);
}

pub fn navigate_in_heap_frame(
    rt: &mut JsRuntime,
    frame: NodeId,
    url: Url,
    replace: bool,
    referrer_policy: Option<ferrum_net::ReferrerPolicy>,
) -> bool {
    let Some(realm) = active_realm_for_frame(rt, frame) else {
        return false;
    };
    let _ = crate::realms::navigate_location_with_referrer(
        rt,
        realm,
        url.to_string(),
        replace,
        false,
        referrer_policy,
    );
    true
}

pub fn set_child_frame_name(rt: &mut JsRuntime, frame: NodeId, name: Option<String>) {
    match name {
        Some(n) => {
            rt.frames.child_frame_names.insert(frame, n);
        }
        None => {
            rt.frames.child_frame_names.remove(&frame);
        }
    }
}

pub fn connected_iframes_in_realm(rt: &JsRuntime, realm: u16) -> Vec<NodeId> {
    let doc_root = if realm == 0 {
        rt.doc.root()
    } else if let Some(meta) = rt.realms.meta(realm).filter(|m| m.active) {
        meta.document_root
    } else {
        return Vec::new();
    };
    crate::realms::connected_iframes_in(&rt.doc, doc_root)
}

pub fn active_realm_for_frame(rt: &JsRuntime, frame: NodeId) -> Option<u16> {
    rt.realms
        .realm_for_frame(frame)
        .filter(|&r| rt.realms.is_active(r))
}

pub fn frame_for_realm(rt: &JsRuntime, realm: u16) -> Option<(NodeId, u16)> {
    let meta = rt.realms.meta(realm).filter(|m| m.active)?;
    Some((meta.frame_node?, meta.parent_realm.unwrap_or(0)))
}

pub fn window_name(rt: &JsRuntime) -> String {
    match rt.heap[rt.global_obj.0].props.get("name").map(|s| &s.value) {
        Some(JsVal::Str(s)) => s.to_string(),
        _ => rt.frames.frame_name.clone(),
    }
}

pub fn set_window_name(rt: &mut JsRuntime, name: &str) {
    rt.frames.frame_name = name.to_owned();
    rt.set_global("name", JsVal::str(name));
}

pub fn window_name_for_realm(rt: &JsRuntime, realm: u16) -> Option<String> {
    let g = if realm == 0 {
        rt.realms.main_global_obj()
    } else {
        rt.realms.meta(realm).filter(|m| m.active)?.global_obj
    };
    match rt.heap[g.0].props.get("name").map(|s| &s.value) {
        Some(JsVal::Str(s)) => Some(s.to_string()),
        _ => None,
    }
}

pub fn deliver(rt: &mut JsRuntime, source: Endpoint, msg: Message) {
    if !msg.destination.matches(&origin(rt), source == Endpoint::Local) {
        return;
    }
    let from = proxy(rt, source);
    let (kind, data, adopted) = if msg.data.allowed(rt) {
        let adopted: Vec<ObjId> = msg
            .ports
            .into_iter()
            .map(|tp| crate::channels::adopt_port(rt, tp))
            .collect();
        let data = msg.data.restore_with_ports(rt, &adopted);
        ("message", data, adopted)
    } else {
        ("messageerror", JsVal::Null, Vec::new())
    };
    let ev = crate::events::create(rt, kind, true);
    rt.set_prop_raw(ev, "source", from);
    rt.set_prop_raw(ev, "origin", JsVal::str(msg.origin));
    rt.set_prop_raw(ev, "data", data);
    let ports_arr = rt.alloc_frozen_array(adopted.into_iter().map(JsVal::Object).collect());
    rt.set_prop_raw(ev, "ports", JsVal::Object(ports_arr));
    rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(true));
    rt.step_budget = rt.task_budget();
    crate::events::dispatch_dom(rt, None, ev);
}

fn clear_child_proxy_target(rt: &mut JsRuntime, win: ObjId) {
    if let ObjectKind::Proxy { target, .. } = rt.heap[win.0].kind {
        rt.heap[target.0].props.clear();
    }
}

pub fn detach(rt: &mut JsRuntime, id: NodeId) {
    if let Some(win) = rt.frames.proxies.remove(&Endpoint::Child(id)) {
        clear_child_proxy_target(rt, win);
    }
    rt.frames.location_proxies.remove(&Endpoint::Child(id));
    rt.frames.child_frame_entries.remove(&id);
    rt.frames.child_frame_names.remove(&id);
    rt.frames.name_updates.remove(&id);
    if let Some(sub) = rt.iframe_docs.remove(&id)
        && let Some(old_mirror) = rt.frames.mirrors.remove(&sub)
    {
        if let Some(mirror_realm) = old_mirror.realm {
            rt.discard_realm_tasks(mirror_realm);
        }
        crate::selection::discard_document(rt, sub);
    }
    rt.frames.pending_child_ops.retain(|(n, _)| *n != id);
    rt.frames.restricted.remove(&id);
}

pub fn sync_mirror_url(rt: &mut JsRuntime, id: NodeId, url: &Url) {
    if let Some(&sub) = rt.iframe_docs.get(&id)
        && let Some(link) = rt.frames.mirrors.get_mut(&sub)
    {
        link.url = url.clone();
    }
}

pub fn set_document(rt: &mut JsRuntime, id: NodeId, doc: Option<(&Document, &Url)>) {
    set_document_with_base(rt, id, doc.map(|(d, u)| (d, u, u)));
}

pub fn set_document_with_base(
    rt: &mut JsRuntime,
    id: NodeId,
    doc: Option<(&Document, &Url, &Url)>,
) {
    if let Some(sub) = rt.iframe_docs.remove(&id)
        && let Some(old_mirror) = rt.frames.mirrors.remove(&sub)
    {
        if let Some(mirror_realm) = old_mirror.realm {
            rt.discard_realm_tasks(mirror_realm);
        }
        crate::selection::discard_document(rt, sub);
    }
    if let Some(&win) = rt.frames.proxies.get(&Endpoint::Child(id)) {
        clear_child_proxy_target(rt, win);
    }
    let Some((doc, url, base_url)) = doc else {
        rt.frames.pending_child_ops.retain(|(n, _)| *n != id);
        rt.frames.restricted.insert(id);
        return;
    };
    rt.frames.restricted.remove(&id);
    let sub = rt.doc.alloc_node(NodeKind::Document);
    live::install(rt, id, sub, doc, url, base_url);
    rt.iframe_docs.insert(id, sub);
}

/// Available only for the duration of a nested event-loop turn. The parent
/// is suspended while a child runs. Never keep it alive across navigation.
pub type Parent = Weak<RefCell<JsRuntime>>;

pub fn link_parent(rt: &mut JsRuntime, parent: &Parent) {
    rt.frames.parent = Weak::new();
    let child_origin = origin_string(rt);
    if !rt.frames.opaque
        && child_origin != "null"
        && parent.upgrade().is_some_and(|p| {
            p.try_borrow().is_ok_and(|outer| {
                !outer.frames.opaque && origin_string(&outer) == child_origin
            })
        })
    {
        rt.frames.parent = parent.clone();
    }
}

fn same_origin_parent(rt: &JsRuntime) -> Option<Rc<RefCell<JsRuntime>>> {
    let p = rt.frames.parent.upgrade()?;
    let child_origin = origin_string(rt);
    let valid = !rt.frames.opaque
        && child_origin != "null"
        && p.try_borrow()
            .ok()
            .is_some_and(|outer| !outer.frames.opaque && origin_string(&outer) == child_origin);
    valid.then_some(p)
}

pub(crate) fn parent_microtasks_pending(rt: &JsRuntime) -> bool {
    same_origin_parent(rt).is_some_and(|p| {
        p.try_borrow()
            .is_ok_and(|parent| parent.is_checkpoint_idle() && parent.has_pending_microtasks())
    })
}

fn callable(rt: &JsRuntime, id: ObjId) -> bool {
    matches!(
        rt.heap[id.0].kind,
        ObjectKind::Function(JsFunction::User { .. } | JsFunction::Bound(_))
    )
}

/// Support synchronous calls to functions defined by the embedding page.
/// Transfer plain values, never heap handles, and recheck after navigation.
fn call_parent(rt: &mut JsRuntime, name: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(p) = same_origin_parent(rt) else {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    };
    let JsVal::Str(name) = name else {
        return Err(rt.throw_str("TypeError: Invalid parent function"));
    };
    let mut parent = p
        .try_borrow_mut()
        .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
    let global = parent.global_obj;
    let Some(JsVal::Object(target)) = parent.heap[global.0]
        .props
        .get(name.as_ref())
        .map(|p| p.value.clone())
    else {
        return Err(rt.throw_str("TypeError: Parent function has been removed"));
    };
    if !callable(&parent, target) {
        return Err(rt.throw_str("TypeError: Not a page function"));
    }
    let mut limit = 1_048_576;
    let mut params = Vec::new();
    for v in args {
        let data = copy_data(rt, v, 0, &mut limit, &mut HashSet::new())
            .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
        params.push(restore(&mut parent, data));
    }
    parent.begin_task();
    let result = parent
        .call_function(target, JsVal::Object(global), &params)
        .map_err(|err| rt.throw_str(parent.format_console_val(&err, 0)))?;
    let data = copy_data(&parent, &result, 0, &mut limit, &mut HashSet::new())
        .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
    // Defer parent microtasks to a host checkpoint with all same-origin
    // children linked so retained child callbacks never fail with SecurityError.
    parent.mark_pending_microtasks();
    Ok(restore(rt, data))
}

enum ParentValue {
    Data(Data),
    ChildFunc(Rc<u32>),
}

fn capture_func_for_parent(rt: &mut JsRuntime, func: ObjId) -> Result<Rc<u32>, JsVal> {
    if !callable(rt, func) || rt.frames.parent_frame_node.is_none() {
        return Err(throw_dom_exception(rt, 25, "DataCloneError"));
    }
    rt.frames
        .functions
        .capture(func)
        .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))
}

fn capture_for_parent(
    rt: &mut JsRuntime,
    val: &JsVal,
    limit: &mut usize,
) -> Result<ParentValue, JsVal> {
    if let JsVal::Object(func) = val
        && callable(rt, *func)
        && rt.frames.parent_frame_node.is_some()
        && let Some(ticket) = rt.frames.functions.capture(*func)
    {
        return Ok(ParentValue::ChildFunc(ticket));
    }
    copy_data(rt, val, 0, limit, &mut HashSet::new())
        .map(ParentValue::Data)
        .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))
}

fn materialize_func_in_parent(
    rt: &mut JsRuntime,
    outer: &mut JsRuntime,
    ticket: Rc<u32>,
) -> Result<JsVal, JsVal> {
    rt.frames
        .parent_frame_node
        .and_then(|frame_id| live::wrap_child_function_in_parent(outer, frame_id, ticket))
        .map(JsVal::Object)
        .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))
}

fn materialize_in_parent(
    rt: &mut JsRuntime,
    outer: &mut JsRuntime,
    val: ParentValue,
) -> Result<JsVal, JsVal> {
    match val {
        ParentValue::Data(data) => Ok(restore(outer, data)),
        ParentValue::ChildFunc(ticket) => materialize_func_in_parent(rt, outer, ticket),
    }
}

fn unwrap_child_func_from_parent(
    rt: &JsRuntime,
    outer: &JsRuntime,
    parent_func: ObjId,
) -> Option<ObjId> {
    let frame_id = rt.frames.parent_frame_node?;
    let ticket = live::unwrap_child_function_ticket(outer, frame_id, parent_func)?;
    let &(orig_func, ref weak) = rt.frames.functions.targets.get(&*ticket)?;
    weak.ptr_eq(&Rc::downgrade(&ticket)).then_some(orig_func)
}

fn value_from_parent(
    rt: &mut JsRuntime,
    handler: ObjId,
    outer: &JsRuntime,
    key: &str,
    val: &JsVal,
) -> Option<JsVal> {
    if let JsVal::Object(func) = val
        && callable(outer, *func)
    {
        if let Some(orig_func) = unwrap_child_func_from_parent(rt, outer, *func) {
            return Some(JsVal::Object(orig_func));
        }
        if let Ok(JsVal::Object(funcs)) = rt.get_prop(&JsVal::Object(handler), "__funcs")
            && let Some(slot) = rt.heap[funcs.0].props.get(key)
        {
            return Some(slot.value.clone());
        }
        let target = rt.alloc_native_fn("Window", call_parent);
        let bound = rt.alloc_obj(
            Some(rt.function_proto),
            ObjectKind::Function(JsFunction::bound(target, JsVal::str(key), Vec::new())),
        );
        if let Ok(JsVal::Object(funcs)) = rt.get_prop(&JsVal::Object(handler), "__funcs") {
            rt.set_prop_raw(funcs, key, JsVal::Object(bound));
        }
        return Some(JsVal::Object(bound));
    }
    let data = copy_data(outer, val, 0, &mut 1_048_576, &mut HashSet::new())?;
    Some(restore(rt, data))
}

fn call_parent_accessor(
    rt: &mut JsRuntime,
    spec: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(p) = same_origin_parent(rt) else {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    };
    let JsVal::Str(spec) = spec else {
        return Err(rt.throw_str("TypeError: Invalid parent accessor"));
    };
    let Some((kind, name)) = spec.split_once(':') else {
        return Err(rt.throw_str("TypeError: Invalid parent accessor"));
    };
    let mut limit = 1_048_576;
    let mut arg_data = Vec::new();
    if kind == "set" {
        let arg = args.first().cloned().unwrap_or(JsVal::Undefined);
        arg_data.push(capture_for_parent(rt, &arg, &mut limit)?);
    }
    let mut outer = p
        .try_borrow_mut()
        .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
    let global = outer.global_obj;
    let slot = outer.own_slot(global, name);
    let target = match (kind, slot) {
        ("get", Some(s)) if s.accessor => s.getter(),
        ("set", Some(s)) if s.accessor => s.setter(),
        _ => None,
    };
    let Some(target) = target else {
        return Ok(JsVal::Undefined);
    };
    let mut params = Vec::with_capacity(arg_data.len());
    for v in arg_data {
        params.push(materialize_in_parent(rt, &mut outer, v)?);
    }
    outer.begin_task();
    let result = outer
        .call_function(target, JsVal::Object(global), &params)
        .map_err(|err| rt.throw_str(outer.format_console_val(&err, 0)))?;
    outer.mark_pending_microtasks();
    if let JsVal::Object(func) = result
        && let Some(orig) = unwrap_child_func_from_parent(rt, &outer, func)
    {
        return Ok(JsVal::Object(orig));
    }
    let data = copy_data(&outer, &result, 0, &mut limit, &mut HashSet::new())
        .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
    Ok(restore(rt, data))
}

fn wrap_parent_accessor_fn(
    rt: &mut JsRuntime,
    outer: &JsRuntime,
    key: &str,
    kind: &str,
    func: Option<ObjId>,
) -> Option<ObjId> {
    let f = func?;
    if let Some(orig) = unwrap_child_func_from_parent(rt, outer, f) {
        return Some(orig);
    }
    let target = rt.alloc_native_fn("Window", call_parent_accessor);
    let bound = rt.alloc_obj(
        Some(rt.function_proto),
        ObjectKind::Function(JsFunction::bound(
            target,
            JsVal::str(format!("{kind}:{key}")),
            Vec::new(),
        )),
    );
    Some(bound)
}

fn same_origin_parent_slot_descriptor(
    rt: &mut JsRuntime,
    handler: ObjId,
    target: Option<ObjId>,
    p: &Rc<RefCell<JsRuntime>>,
    key: &str,
    slot: PropSlot,
) -> Result<JsVal, JsVal> {
    let outer = p
        .try_borrow()
        .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
    let desc = rt.alloc_plain_obj();
    let mut mirror = PropSlot {
        enumerable: slot.enumerable,
        configurable: slot.configurable,
        writable: slot.writable,
        accessor: slot.accessor,
        ..PropSlot::data(JsVal::Undefined)
    };
    if slot.accessor {
        let g = wrap_parent_accessor_fn(rt, &outer, key, "get", slot.getter());
        let s = wrap_parent_accessor_fn(rt, &outer, key, "set", slot.setter());
        drop(outer);
        mirror.set_getter(g);
        mirror.set_setter(s);
        rt.set_prop_raw(desc, "get", g.map_or(JsVal::Undefined, JsVal::Object));
        rt.set_prop_raw(desc, "set", s.map_or(JsVal::Undefined, JsVal::Object));
    } else {
        let val = value_from_parent(rt, handler, &outer, key, &slot.value)
            .unwrap_or(JsVal::Undefined);
        drop(outer);
        mirror.value = val.clone();
        rt.set_prop_raw(desc, "value", val);
        rt.set_prop_raw(desc, "writable", JsVal::Bool(slot.writable));
    }
    rt.set_prop_raw(desc, "enumerable", JsVal::Bool(slot.enumerable));
    rt.set_prop_raw(desc, "configurable", JsVal::Bool(slot.configurable));
    if !slot.configurable
        && let Some(target_id) = target
    {
        rt.heap[target_id.0].put(key, mirror);
    }
    Ok(JsVal::Object(desc))
}

fn same_origin_parent_get(
    rt: &mut JsRuntime,
    handler: ObjId,
    proxy_val: &JsVal,
    key: &str,
) -> Result<Option<JsVal>, JsVal> {
    let Some(p) = same_origin_parent(rt) else {
        return Ok(None);
    };
    enum Lookup {
        Missing,
        Value(JsVal),
        ChildGetter(ObjId),
        ParentGetter(ObjId),
    }
    let lookup = {
        let Ok(outer) = p.try_borrow() else {
            return Ok(None);
        };
        match outer.own_slot(outer.global_obj, key) {
            None => Lookup::Missing,
            Some(slot) if slot.accessor => match slot.getter() {
                None => Lookup::Value(JsVal::Undefined),
                Some(getter) => {
                    if let Some(orig) = unwrap_child_func_from_parent(rt, &outer, getter) {
                        Lookup::ChildGetter(orig)
                    } else {
                        Lookup::ParentGetter(getter)
                    }
                }
            },
            Some(slot) => match value_from_parent(rt, handler, &outer, key, &slot.value) {
                Some(v) => Lookup::Value(v),
                None => Lookup::Missing,
            },
        }
    };
    match lookup {
        Lookup::Missing => Ok(None),
        Lookup::Value(v) => Ok(Some(v)),
        Lookup::ChildGetter(orig) => rt.call_function(orig, proxy_val.clone(), &[]).map(Some),
        Lookup::ParentGetter(getter) => {
            let mut outer = p
                .try_borrow_mut()
                .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
            let global = JsVal::Object(outer.global_obj);
            outer.begin_task();
            let result = outer
                .call_function(getter, global, &[])
                .map_err(|err| rt.throw_str(outer.format_console_val(&err, 0)))?;
            outer.mark_pending_microtasks();
            let v = value_from_parent(rt, handler, &outer, key, &result)
                .unwrap_or(JsVal::Undefined);
            Ok(Some(v))
        }
    }
}
