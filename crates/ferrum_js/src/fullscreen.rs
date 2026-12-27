//! Fullscreen state belongs to a document. The host owns window placement,
//! trusted input, revocation and the exit control above the page viewport.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::PromiseState,
    web_apis::{DomEventInit, dispatch_dom_event, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::{Namespace, NodeId};
use ferrum_net::Url;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AllowList {
    All,
    Origins {
        allow_self: bool,
        origins: Vec<String>,
    },
}

impl AllowList {
    fn allows(&self, doc_origin: &str, target_origin: &str) -> bool {
        match self {
            Self::All => true,
            Self::Origins {
                allow_self,
                origins,
            } => {
                target_origin != "null"
                    && ((*allow_self && target_origin == doc_origin)
                        || origins.iter().any(|o| o == target_origin))
            }
        }
    }

    fn allows_self(&self, doc_origin: &str) -> bool {
        match self {
            Self::All => true,
            Self::Origins {
                allow_self,
                origins,
            } => *allow_self || (doc_origin != "null" && origins.iter().any(|o| o == doc_origin)),
        }
    }
}

/// Document-level W3C Permissions Policy (RFC 8941 dictionary + container inheritance).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionsPolicy {
    /// Declared header directives for this document (lowercased feature -> conjunction of AllowLists).
    pub directives: HashMap<String, Vec<AllowList>>,
    /// Features explicitly denied by ancestor policies or container `allow` attributes.
    pub inherited_denied: HashSet<String>,
}

fn split_rfc8941_members(header: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = header.as_bytes();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut paren_depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b',' if paren_depth == 0 => {
                let part = header[start..i].trim();
                if !part.is_empty() {
                    out.push(part);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = header[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn strip_rfc8941_params(input: &str) -> &str {
    let bytes = input.as_bytes();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut paren_depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b';' if paren_depth == 0 => return input[..i].trim(),
            _ => {}
        }
    }
    input.trim()
}

fn split_inner_list_items(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let bytes = list.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut in_quotes = false;
        let mut escaped = false;
        while i < bytes.len() {
            let b = bytes[i];
            if in_quotes {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
                i += 1;
            } else if b == b'"' {
                in_quotes = true;
                i += 1;
            } else if b.is_ascii_whitespace() {
                break;
            } else {
                i += 1;
            }
        }
        let item = strip_rfc8941_params(&list[start..i]);
        if !item.is_empty() {
            items.push(item);
        }
    }
    items
}

fn unquote_rfc8941_string(token: &str) -> Option<String> {
    let inner = token.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(chars.next()?);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn normalize_origin_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let origin = Url::parse(trimmed).ok()?.web_origin();
    (origin != "null").then_some(origin)
}

fn parse_allowlist_value(raw: &str) -> Option<AllowList> {
    let val = strip_rfc8941_params(raw);
    if val == "*" {
        return Some(AllowList::All);
    }
    if val == "self" {
        return Some(AllowList::Origins {
            allow_self: true,
            origins: Vec::new(),
        });
    }
    if val == "?1" {
        // RFC 8941 boolean true -> allow default (self) rather than denying.
        return Some(AllowList::Origins {
            allow_self: true,
            origins: Vec::new(),
        });
    }
    if val == "?0" {
        return Some(AllowList::Origins {
            allow_self: false,
            origins: Vec::new(),
        });
    }
    if let Some(s) = unquote_rfc8941_string(val) {
        let origins = normalize_origin_token(&s).into_iter().collect();
        return Some(AllowList::Origins {
            allow_self: false,
            origins,
        });
    }
    if let Some(inner) = val.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        let mut allow_self = false;
        let mut origins = Vec::new();
        for item in split_inner_list_items(inner) {
            if item == "*" {
                return Some(AllowList::All);
            }
            if item == "self" {
                allow_self = true;
            } else if let Some(s) = unquote_rfc8941_string(item)
                && let Some(norm) = normalize_origin_token(&s)
            {
                if !origins.contains(&norm) {
                    origins.push(norm);
                }
            }
        }
        return Some(AllowList::Origins {
            allow_self,
            origins,
        });
    }
    None
}

fn find_unquoted_eq(member: &str) -> Option<usize> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, b) in member.bytes().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b'=' => return Some(i),
            b';' | b'(' => return None,
            _ => {}
        }
    }
    None
}

impl PermissionsPolicy {
    /// Explicitly deny `feature` in this policy (used when an intermediate
    /// in-heap iframe container restricts a feature before embedding a child Tab).
    pub fn deny_feature(&mut self, feature: &str) {
        self.inherited_denied.insert(feature.to_ascii_lowercase());
    }

    /// Parse one HTTP `Permissions-Policy` header field value per RFC 8941.
    pub fn from_header(header: &str) -> Self {
        let mut policy = Self::default();
        policy.apply_header(header);
        policy
    }

    /// Apply an HTTP `Permissions-Policy` header value. Intersects multiple
    /// headers conservatively so a second header cannot widen a prior denial.
    pub fn apply_header(&mut self, header: &str) {
        let mut parsed: HashMap<String, AllowList> = HashMap::new();
        for member in split_rfc8941_members(header) {
            if let Some(eq) = find_unquoted_eq(member) {
                let key = member[..eq].trim().to_ascii_lowercase();
                if key.is_empty() {
                    continue;
                }
                if let Some(list) = parse_allowlist_value(&member[eq + 1..]) {
                    parsed.insert(key, list);
                } else {
                    // Malformed value for a declared feature conservatively denies.
                    parsed.insert(
                        key,
                        AllowList::Origins {
                            allow_self: false,
                            origins: Vec::new(),
                        },
                    );
                }
            } else {
                // RFC 8941 §4.2.2: bare key with omitted value represents boolean true (`?1`).
                let key = strip_rfc8941_params(member).to_ascii_lowercase();
                if !key.is_empty() {
                    parsed.insert(
                        key,
                        AllowList::Origins {
                            allow_self: true,
                            origins: Vec::new(),
                        },
                    );
                }
            }
        }
        for (k, list) in parsed {
            self.directives.entry(k).or_default().push(list);
        }
    }

    /// Returns whether `feature` is enabled for the document itself (including
    /// top-level `data:` / `file:` / `about:` documents whose `web_origin()` is `"null"`).
    pub fn allows_self(&self, feature: &str, doc_origin: &str) -> bool {
        let key = feature.to_ascii_lowercase();
        if self.inherited_denied.contains(&key) {
            return false;
        }
        match self.directives.get(&key) {
            Some(lists) => lists.iter().all(|l| l.allows_self(doc_origin)),
            None => true,
        }
    }

    /// Returns whether `feature` is enabled for `target_origin` in a document
    /// whose own origin is `doc_origin`.
    pub fn allows_feature(&self, feature: &str, doc_origin: &str, target_origin: &str) -> bool {
        let key = feature.to_ascii_lowercase();
        if self.inherited_denied.contains(&key) {
            return false;
        }
        match self.directives.get(&key) {
            Some(lists) => lists.iter().all(|l| l.allows(doc_origin, target_origin)),
            None => target_origin != "null" && target_origin == doc_origin,
        }
    }

    /// Derive the inherited `PermissionsPolicy` for an embedded `<iframe>`
    /// combining parent policy, `allow`, and `allowfullscreen` (W3C Permissions Policy §6.3).
    pub fn inherit_for_iframe(
        parent: &Self,
        parent_origin: &str,
        allow_attr: Option<&str>,
        allow_fullscreen: bool,
        src_origin: Option<&str>,
        child_origin: &str,
        opaque: bool,
    ) -> Self {
        let container_directives = allow_attr.map(parse_allow_attr).unwrap_or_default();
        let mut features: HashSet<String> = HashSet::new();
        features.insert(String::from("fullscreen"));
        features.insert(String::from("cross-origin-isolated"));
        // Clipboard features participate in policy inheritance only so an
        // ancestor denial propagates as defense in depth. They never delegate
        // clipboard access into a frame: the page-visible clipboard API is
        // top-level-only (`web_apis/clipboard.rs`), so iframe calls fail closed
        // even when their computed policy allows the feature.
        features.insert(String::from("clipboard-read"));
        features.insert(String::from("clipboard-write"));
        for k in parent.directives.keys() {
            features.insert(k.clone());
        }
        for k in &parent.inherited_denied {
            features.insert(k.clone());
        }
        for k in container_directives.keys() {
            features.insert(k.clone());
        }

        let effective_child = if opaque { "null" } else { child_origin };
        let mut inherited_denied = HashSet::new();
        for feat in features {
            // 1. Parent itself must be allowed to use this feature.
            if !parent.allows_self(&feat, parent_origin) {
                inherited_denied.insert(feat);
                continue;
            }
            // 2. If parent explicitly declared header directive(s) for this feature,
            //    the child origin must satisfy every declared header allowlist.
            if let Some(declared) = parent.directives.get(&feat)
                && !declared.iter().all(|l| l.allows(parent_origin, effective_child))
            {
                inherited_denied.insert(feat);
                continue;
            }
            // 3. Evaluate container policy (`allow` attribute, then `allowfullscreen`).
            let allowed = if let Some(tokens) = container_directives.get(&feat) {
                allow_tokens_match(tokens, parent_origin, src_origin, effective_child)
            } else if feat == "fullscreen" && allow_fullscreen {
                true
            } else {
                // Default allowlist (`self`): allowed for non-opaque same-origin child only.
                !opaque && child_origin == parent_origin
            };
            if !allowed {
                inherited_denied.insert(feat);
            }
        }
        Self {
            directives: HashMap::new(),
            inherited_denied,
        }
    }
}

pub fn parse_allow_attr(allow_attr: &str) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for directive in allow_attr.split(';') {
        let mut parts = directive.split_ascii_whitespace();
        let Some(feat) = parts.next() else {
            continue;
        };
        let key = feat.to_ascii_lowercase();
        let tokens: Vec<String> = parts.map(str::to_owned).collect();
        // Per W3C Permissions Policy §5.2, the first directive for a given feature wins.
        map.entry(key).or_insert(tokens);
    }
    map
}

fn allow_tokens_match(
    tokens: &[String],
    parent_origin: &str,
    src_origin: Option<&str>,
    target_origin: &str,
) -> bool {
    let src_ref = src_origin.unwrap_or(parent_origin);
    if tokens.is_empty() {
        // Bare feature name in `allow="fullscreen"` defaults to `'src'`.
        return target_origin != "null" && target_origin == src_ref;
    }
    if tokens.iter().any(|t| t.eq_ignore_ascii_case("'none'")) {
        return false;
    }
    tokens.iter().any(|t| {
        if t == "*" {
            return true;
        }
        if target_origin == "null" {
            return false;
        }
        if t.eq_ignore_ascii_case("'self'") {
            return target_origin == parent_origin;
        }
        if t.eq_ignore_ascii_case("'src'") {
            return target_origin == src_ref;
        }
        let cleaned = t.trim_matches(|c| c == '"' || c == '\'');
        normalize_origin_token(cleaned).as_deref() == Some(target_origin)
    })
}

/// Evaluates whether an `iframe`'s `allow` attribute permits `feature` for a
/// same-origin child document at `self_origin`. The in-heap iframe chain only
/// evaluates `allow`; `allowfullscreen` is handled by `inherit_for_iframe`
/// when embedding a host-managed child `Tab`.
pub(crate) fn iframe_attr_allows_same_origin(
    allow_attr: Option<&str>,
    feature: &str,
    self_origin: &str,
) -> bool {
    if let Some(attr) = allow_attr {
        let directives = parse_allow_attr(attr);
        if let Some(tokens) = directives.get(&feature.to_ascii_lowercase()) {
            return allow_tokens_match(tokens, self_origin, Some(self_origin), self_origin);
        }
    }
    true
}

type ResultVal = Result<JsVal, JsVal>;

pub(crate) struct State {
    allowed: bool,
    activated: bool,
    gesture: Option<Instant>,
    /// Monotonic counter bumped every time transient activation is granted or
    /// consumed. A clipboard write captures it before dispatch and requires it
    /// to stay unchanged afterwards, so any handler that spends activation
    /// (fullscreen, popup, navigation) invalidates the captured grant.
    activation_serial: u64,
    pub(crate) active_stack: Vec<NodeId>,
    pub(crate) completions: Vec<(ObjId, Option<NodeId>)>,
    pending: Vec<(&'static str, NodeId)>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            allowed: true,
            activated: false,
            gesture: None,
            activation_serial: 0,
            active_stack: Vec::new(),
            completions: Vec::new(),
            pending: Vec::new(),
        }
    }
}
impl State {
    pub(crate) fn pinned_nodes(&self, out: &mut HashSet<NodeId>) {
        out.extend(self.active_stack.iter().copied());
        out.extend(self.completions.iter().filter_map(|(_, node)| *node));
        out.extend(self.pending.iter().map(|(_, node)| *node));
    }
    pub(crate) fn forget_nodes(&mut self, freed: &HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.active_stack.retain(|node| !freed.contains(node));
        self.completions
            .retain(|(_, node)| node.is_none_or(|id| !freed.contains(&id)));
        self.pending.retain(|(_, node)| !freed.contains(node));
    }
    pub(crate) fn with_initial(initial: &[NodeId]) -> Self {
        Self {
            active_stack: initial.to_vec(),
            ..Default::default()
        }
    }
    pub(crate) fn note(&mut self) {
        self.activated = true;
        self.gesture = Some(Instant::now());
        self.activation_serial = self.activation_serial.wrapping_add(1);
    }
    pub(crate) fn transient(&self) -> bool {
        self.gesture
            .is_some_and(|then| then.elapsed() < Duration::from_secs(5))
    }
    pub(crate) fn consume_transient(&mut self) {
        if self.gesture.is_some() {
            self.activation_serial = self.activation_serial.wrapping_add(1);
        }
        self.gesture = None;
    }
    /// Version of the current transient activation. `None` when activation is
    /// absent or exhausted.
    pub(crate) fn activation_version(&self) -> Option<u64> {
        self.transient().then_some(self.activation_serial)
    }
    fn event(&mut self, name: &'static str, node: NodeId) {
        if self.pending.len() < 512 {
            self.pending.push((name, node))
        }
    }
}

// Intersect multiple headers rather than widening a denial.
pub fn allowed_by_header(header: &str, url: &Url) -> bool {
    feature_allowed(header, url, "fullscreen")
}

pub fn feature_allowed(header: &str, url: &Url, feature: &str) -> bool {
    let origin = url.web_origin();
    PermissionsPolicy::from_header(header).allows_self(feature, &origin)
}

fn active_node_doc_root(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    let root = rt.doc.composed_root(node);
    if root == rt.doc.root() || rt.realms.active_realm_for_doc(root).is_some() {
        Some(root)
    } else {
        None
    }
}

fn ancestor_chain_nodes(rt: &JsRuntime, node: NodeId) -> Vec<NodeId> {
    let mut chain = vec![node];
    let mut cur = node;
    for _ in 0..=16 {
        let Some(owner) = rt.doc.nodes.get(cur.0).map(|n| n.owner_doc) else {
            break;
        };
        if owner == rt.doc.root() {
            break;
        }
        let Some(realm) = rt.realms.active_realm_for_doc(owner) else {
            break;
        };
        let Some(frame) = rt.realms.meta(realm).and_then(|m| m.frame_node) else {
            break;
        };
        chain.push(frame);
        cur = frame;
    }
    chain
}

pub(crate) fn project_node_to_root(
    rt: &JsRuntime,
    mut cur: NodeId,
    target_root: NodeId,
) -> Option<NodeId> {
    for _ in 0..=16 {
        if let Some(retargeted) = rt.doc.retarget(cur, Some(target_root))
            && rt.doc.tree_root(retargeted) == target_root
        {
            return Some(retargeted);
        }
        let owner = rt.doc.nodes.get(cur.0)?.owner_doc;
        if owner == rt.doc.root() {
            return None;
        }
        let realm = rt.realms.active_realm_for_doc(owner)?;
        cur = rt.realms.meta(realm)?.frame_node?;
    }
    None
}

pub(crate) fn fullscreen_node_for_root(rt: &JsRuntime, target_root: NodeId) -> Option<NodeId> {
    let top = rt.fullscreen.active_stack.last().copied()?;
    project_node_to_root(rt, top, target_root)
}

fn sync_main_doc_fullscreen(rt: &mut JsRuntime) {
    let main_root = rt.doc.root();
    let mut out = Vec::new();
    let mut main_nodes = Vec::new();
    for &node in &rt.fullscreen.active_stack {
        for anc in ancestor_chain_nodes(rt, node) {
            if rt.doc.composed_root(anc) == main_root {
                main_nodes.retain(|&n| n != anc);
                main_nodes.push(anc);
            } else if !out.contains(&anc) {
                out.push(anc);
            }
        }
    }
    out.extend(main_nodes);
    rt.doc.fullscreen = out;
}

pub(crate) fn on_realm_detached(rt: &mut JsRuntime, doc_root: NodeId) {
    if rt.fullscreen.active_stack.is_empty() {
        return;
    }
    let removed: Vec<NodeId> = rt
        .fullscreen
        .active_stack
        .iter()
        .copied()
        .filter(|&n| rt.doc.nodes.get(n.0).is_some_and(|nd| nd.owner_doc == doc_root))
        .collect();
    if removed.is_empty() {
        return;
    }
    rt.fullscreen
        .active_stack
        .retain(|n| !removed.contains(n));
    sync_main_doc_fullscreen(rt);
    rt.doc.mark_dirty();
    rt.dom_mutated = true;
    for node in removed {
        for anc in ancestor_chain_nodes(rt, node).into_iter().skip(1) {
            rt.doc.mark_tree_mutated(anc);
            rt.fullscreen.event("fullscreenchange", anc);
        }
    }
}

impl JsRuntime {
    pub fn restrict_fullscreen(&mut self, allowed: bool) {
        self.fullscreen.allowed &= allowed;
        if !self.fullscreen.allowed {
            self.leave_fullscreen();
        }
    }
    pub fn fullscreen_element(&self) -> Option<NodeId> {
        self.doc
            .fullscreen
            .last()
            .copied()
            .filter(|&id| self.doc.composed_root(id) == self.doc.root())
    }
    /// True while the document has an active fullscreen element/stack or
    /// pending fullscreen lifecycle work. Page-cache admission rejects it.
    pub fn has_active_fullscreen(&self) -> bool {
        self.fullscreen_element().is_some()
            || !self.fullscreen.active_stack.is_empty()
            || !self.doc.fullscreen.is_empty()
            || !self.fullscreen.pending.is_empty()
            || !self.fullscreen.completions.is_empty()
    }
    /// Clears fullscreen state and transient user activation when a document
    /// is parked or restored from the page cache. A cached page must never
    /// re-enter fullscreen without a fresh host-delivered gesture.
    pub fn clear_fullscreen_state(&mut self) {
        self.fullscreen.consume_transient();
        if !self.fullscreen.active_stack.is_empty() || self.fullscreen_element().is_some() {
            self.leave_fullscreen();
        }
        self.doc.fullscreen.clear();
        self.fullscreen.pending.clear();
        self.fullscreen.completions.clear();
        self.consume_user_activation();
    }
    pub fn consume_user_activation(&mut self) {
        self.fullscreen.consume_transient();
    }
    pub fn leave_fullscreen(&mut self) {
        self.fullscreen.consume_transient();
        if let Some(node) = self.fullscreen.active_stack.last().copied() {
            let chain = ancestor_chain_nodes(self, node);
            self.fullscreen.active_stack.clear();
            self.doc.fullscreen.clear();
            self.fullscreen_changed_chain(&chain);
        } else if let Some(&node) = self.doc.fullscreen.last() {
            self.doc.fullscreen.clear();
            self.fullscreen_changed(node);
        }
    }
    fn fullscreen_changed(&mut self, node: NodeId) {
        self.doc.mark_tree_mutated(node);
        self.doc.mark_dirty();
        self.dom_mutated = true;
        self.fullscreen.event("fullscreenchange", node);
    }
    fn fullscreen_changed_chain(&mut self, chain: &[NodeId]) {
        for &n in chain {
            self.doc.mark_tree_mutated(n);
            self.fullscreen.event("fullscreenchange", n);
        }
        self.doc.mark_dirty();
        self.dom_mutated = true;
    }
}

fn user_activation_brand(rt: &JsRuntime, this: &JsVal) -> bool {
    let JsVal::Object(id) = *this else {
        return false;
    };
    let Some(obj) = rt.heap.get(id.0) else {
        return false;
    };
    rt.dom_interface_in_realm(obj.realm, "@nav.userActivation") == Some(id)
}

pub(crate) fn activation(rt: &mut JsRuntime, nav_proto: ObjId) {
    let (_, ua_proto) = crate::channels::interface(
        rt,
        "UserActivation",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    rt.native_getter(ua_proto, "hasBeenActive", "get hasBeenActive", |rt, this, _| {
        if !user_activation_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::Bool(rt.fullscreen.activated))
    });
    rt.native_getter(ua_proto, "isActive", "get isActive", |rt, this, _| {
        if !user_activation_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::Bool(rt.fullscreen.transient()))
    });
    crate::web_apis::idl::finish(rt, "UserActivation", None, 0, "", "");
    let obj = rt.alloc_obj(Some(ua_proto), crate::value::ObjectKind::Ordinary);
    rt.dom_interfaces.insert("@nav.userActivation", obj);
    let getter = rt.alloc_native_fn("get userActivation", |rt, this, _| {
        let Some(recv_realm) = crate::web_apis::navigator_realm(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        match rt.dom_interface_in_realm(recv_realm, "@nav.userActivation") {
            Some(id) => Ok(JsVal::Object(id)),
            None => Err(rt.throw_str("TypeError: Illegal invocation")),
        }
    });
    rt.heap[getter.0].constructible = false;
    rt.heap[nav_proto.0].accessor("userActivation", getter, true, true);
}

fn exposed(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(root) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Invalid fullscreen getter"));
    };
    let target = fullscreen_node_for_root(rt, root);
    Ok(target.map_or(JsVal::Null, |id| wrap_dom_node(rt, id)))
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let doc = rt.dom_interfaces["Document"];
    let element = rt.dom_interfaces["Element"];
    let shadow = rt.dom_interfaces["ShadowRoot"];
    for proto in [doc, shadow] {
        rt.native_getter(proto, "fullscreenElement", "get fullscreenElement", exposed);
    }
    rt.native_getter(
        doc,
        "fullscreenEnabled",
        "get fullscreenEnabled",
        |rt, this, _| {
            let allowed = unwrap_dom_node(rt, &this)
                .is_some_and(|d| rt.fullscreen.allowed && crate::realms::document_allows_fullscreen(rt, d));
            Ok(JsVal::Bool(allowed))
        },
    );
    rt.native_getter(doc, "fullscreen", "get fullscreen", |rt, this, _| {
        let active = unwrap_dom_node(rt, &this)
            .is_some_and(|d| fullscreen_node_for_root(rt, d).is_some());
        Ok(JsVal::Bool(active))
    });
    rt.set_native_method(element, "requestFullscreen", request);
    rt.set_native_method(doc, "exitFullscreen", exit);
    for proto in [doc, element] {
        for property in ["onfullscreenchange", "onfullscreenerror"] {
            rt.set_prop_raw(proto, property, JsVal::Null);
        }
    }
}

fn denied(rt: &mut JsRuntime) -> ResultVal {
    let error = rt.throw_str("TypeError: Fullscreen request denied");
    Ok(JsVal::Object(
        rt.create_promise(PromiseState::Rejected(error)),
    ))
}

// Resolve only once the host has had a chance to resize the viewport.
// A click handler's microtask checkpoint can precede that resize.
fn completion(rt: &mut JsRuntime, node: Option<NodeId>) -> ResultVal {
    let p = rt.create_promise(PromiseState::Pending);
    rt.fullscreen.completions.push((p, node));
    Ok(JsVal::Object(p))
}

fn request(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(node) = unwrap_dom_node(rt, &this) else {
        return denied(rt);
    };
    let valid = rt.doc.as_element(node).is_some_and(|e| {
        (e.namespace == Namespace::Html && e.tag_name != "dialog")
            || (e.namespace == Namespace::Svg && e.tag_name == "svg")
    });
    let doc_root = active_node_doc_root(rt, node);
    if !valid
        || !rt.fullscreen.allowed
        || !rt.fullscreen.transient()
        || !doc_root.is_some_and(|d| crate::realms::document_allows_fullscreen(rt, d))
    {
        rt.fullscreen.event("fullscreenerror", node);
        return denied(rt);
    }
    rt.fullscreen.consume_transient();
    if rt.fullscreen.active_stack.last().copied() != Some(node) {
        rt.fullscreen.active_stack.retain(|&n| n != node);
        rt.fullscreen.active_stack.push(node);
        sync_main_doc_fullscreen(rt);
        let chain = ancestor_chain_nodes(rt, node);
        rt.fullscreen_changed_chain(&chain);
    }
    completion(rt, Some(node))
}

fn exit(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(doc_nid) = unwrap_dom_node(rt, &this) else {
        return denied(rt);
    };
    if !(doc_nid == rt.doc.root() || rt.realms.active_realm_for_doc(doc_nid).is_some()) {
        return denied(rt);
    }
    if fullscreen_node_for_root(rt, doc_nid).is_none() {
        return denied(rt);
    }
    let Some(node) = rt.fullscreen.active_stack.pop() else {
        return denied(rt);
    };
    let chain = ancestor_chain_nodes(rt, node);
    sync_main_doc_fullscreen(rt);
    rt.fullscreen_changed_chain(&chain);
    completion(rt, None)
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if !rt.fullscreen.active_stack.is_empty() {
        let previous = rt.fullscreen.active_stack.last().copied();
        let mut stack = std::mem::take(&mut rt.fullscreen.active_stack);
        stack.retain(|&node| crate::realms::is_connected_in_active_doc(rt, node));
        rt.fullscreen.active_stack = stack;
        sync_main_doc_fullscreen(rt);
        if let Some(node) = previous
            && Some(node) != rt.fullscreen.active_stack.last().copied()
        {
            let chain = ancestor_chain_nodes(rt, node);
            rt.fullscreen_changed_chain(&chain);
        }
    } else if !rt.doc.fullscreen.is_empty() {
        rt.doc.fullscreen.clear();
        rt.doc.mark_dirty();
    }
    if rt.fullscreen.pending.is_empty() && rt.fullscreen.completions.is_empty() {
        return false;
    }
    let events = std::mem::take(&mut rt.fullscreen.pending);
    for (promise, requested) in std::mem::take(&mut rt.fullscreen.completions) {
        let p_realm = rt.heap.get(promise.0).map_or(0, |o| o.realm);
        if p_realm != 0 && !rt.realms.is_active(p_realm) {
            continue;
        }
        rt.with_realm(p_realm, |rt| {
            if requested.is_some_and(|id| !rt.fullscreen.active_stack.contains(&id)) {
                let e = rt.throw_str("TypeError: Fullscreen transition cancelled");
                rt.settle_promise(promise, e, true);
            } else {
                rt.settle_promise(promise, JsVal::Undefined, false);
            }
        });
    }
    rt.drain_microtasks();
    for (name, target) in events {
        let owner_doc = rt
            .doc
            .nodes
            .get(target.0)
            .map_or_else(|| rt.doc.root(), |n| n.owner_doc);
        let target_realm = if owner_doc == rt.doc.root() {
            0
        } else if let Some(r) = rt.realms.active_realm_for_doc(owner_doc) {
            r
        } else {
            continue;
        };
        let id = if rt.doc.composed_root(target) == owner_doc {
            target
        } else {
            owner_doc
        };
        rt.with_realm(target_realm, |rt| {
            dispatch_dom_event(
                rt,
                Some(id),
                DomEventInit {
                    event_type: name.into(),
                    bubbles: true,
                    ..Default::default()
                },
            );
        });
    }
    true
}
