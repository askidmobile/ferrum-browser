//! Host-connected auxiliary browsing contexts (`window.open`, `<a target="_blank">`).
//!
//! Carries navigation initiator / referrer-policy metadata across tab boundaries
//! and routes popup lifecycle operations (`location`, `close`, `focus`, `postMessage`)
//! to the real tab owned by the browser host.

use ferrum_net::{HttpRequest, ReferrerPolicy, Url};
use ferrum_platform::{wire_enum, wire_fields};
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum wire-encoded structured-clone payload accepted for cross-tab `postMessage`.
pub const MAX_POPUP_MESSAGE_BYTES: usize = 512 * 1024;

static NEXT_POPUP_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_POPUP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Allocates a non-zero monotonic popup identifier unique within this process
/// across document reloads and navigations.
pub fn alloc_popup_id() -> u64 {
    loop {
        let id = NEXT_POPUP_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Allocates a non-zero monotonic sequence number shared between `OpenTabRequest`
/// and `PopupOp` entries so the host preserves exact JS execution ordering across
/// queued open, close, navigate, and postMessage calls.
pub fn alloc_popup_seq() -> u64 {
    loop {
        let seq = NEXT_POPUP_SEQ.fetch_add(1, Ordering::Relaxed);
        if seq != 0 {
            return seq;
        }
    }
}

/// Inherited HTML iframe sandbox flags propagated to auxiliary browsing contexts
/// opened with `allow-popups` but without `allow-popups-to-escape-sandbox`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupSandbox {
    pub allow_scripts: bool,
    pub allow_same_origin: bool,
    pub allow_forms: bool,
    pub allow_popups: bool,
    pub allow_popups_to_escape_sandbox: bool,
}

impl PopupSandbox {
    /// Parses an HTML `sandbox` attribute token list.
    pub fn from_attr(attr: &str) -> Self {
        let mut s = Self {
            allow_scripts: false,
            allow_same_origin: false,
            allow_forms: false,
            allow_popups: false,
            allow_popups_to_escape_sandbox: false,
        };
        for tok in attr.split_ascii_whitespace() {
            if tok.eq_ignore_ascii_case("allow-scripts") {
                s.allow_scripts = true;
            } else if tok.eq_ignore_ascii_case("allow-same-origin") {
                s.allow_same_origin = true;
            } else if tok.eq_ignore_ascii_case("allow-forms") {
                s.allow_forms = true;
            } else if tok.eq_ignore_ascii_case("allow-popups") {
                s.allow_popups = true;
            } else if tok.eq_ignore_ascii_case("allow-popups-to-escape-sandbox") {
                s.allow_popups_to_escape_sandbox = true;
            }
        }
        s
    }

    /// Combines nested sandbox restrictions (intersection of permissions).
    pub fn intersect(self, other: Self) -> Self {
        Self {
            allow_scripts: self.allow_scripts && other.allow_scripts,
            allow_same_origin: self.allow_same_origin && other.allow_same_origin,
            allow_forms: self.allow_forms && other.allow_forms,
            allow_popups: self.allow_popups && other.allow_popups,
            allow_popups_to_escape_sandbox: self.allow_popups_to_escape_sandbox
                && other.allow_popups_to_escape_sandbox,
        }
    }

    /// Returns the sandbox flags a newly opened popup must inherit (`None` only
    /// when `allow-popups-to-escape-sandbox` is explicitly granted).
    pub fn inherited_for_popup(self) -> Option<Self> {
        (!self.allow_popups_to_escape_sandbox).then_some(self)
    }
}

wire_fields!(PopupSandbox {
    allow_scripts,
    allow_same_origin,
    allow_forms,
    allow_popups,
    allow_popups_to_escape_sandbox
});

/// Request from a page to open a new browser tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTabRequest {
    pub url: Url,
    pub initiator_url: Option<Url>,
    pub referrer_policy: Option<ReferrerPolicy>,
    /// Present when opened via `window.open()` without `noopener`, binding the
    /// opener's returned `Window` handle to the newly opened tab.
    pub popup_id: Option<u64>,
    /// Target browsing-context name (`window.name`) for non-`_blank`, non-`noopener` opens.
    pub window_name: Option<String>,
    /// Inherited sandbox restrictions when opened from a sandboxed context without
    /// `allow-popups-to-escape-sandbox`.
    pub sandbox: Option<PopupSandbox>,
    /// Whether the host may create a new tab when no live named target matches.
    /// `false` for non-activated lookups that may only reuse an existing named window.
    pub allow_create: bool,
    /// Whether reusing an existing named tab should navigate it to `url`.
    /// `false` for `window.open('', 'name')` which preserves the target's document.
    pub navigate_if_reused: bool,
    /// Creator document's effective base URL (including `<base href>` / `pushState`)
    /// inherited as the fallback base URL of an unsandboxed initial `about:blank` popup.
    pub creator_base_url: Option<Url>,
    /// Creator document's serialized effective web origin inherited by an unsandboxed
    /// `about:blank` popup (including when opened from another inherited-origin blank document).
    pub creator_origin: Option<String>,
    /// Independent snapshot of the calling origin's `sessionStorage` captured at
    /// `window.open()` call time (`(storage_origin, encoded_entries)`) for non-`noopener` popups.
    pub session_storage_snapshot: Option<(String, Vec<(String, String)>)>,
    /// Monotonic per-process sequence number shared with `PopupOp` to preserve exact
    /// JS call order when opens and closes/ops are drained in the same batch.
    pub seq: u64,
}

impl OpenTabRequest {
    /// Browser-initiated tab open with no page initiator.
    pub fn bare(url: Url) -> Self {
        Self {
            url,
            initiator_url: None,
            referrer_policy: None,
            popup_id: None,
            window_name: None,
            sandbox: None,
            allow_create: true,
            navigate_if_reused: true,
            creator_base_url: None,
            creator_origin: None,
            session_storage_snapshot: None,
            seq: 0,
        }
    }

    /// Converts this request into the initial top-level `HttpRequest` for the new tab.
    pub fn into_http_request(self) -> HttpRequest {
        let mut req = HttpRequest::get(self.url);
        req.initiator_url = self.initiator_url;
        req.referrer_policy = self.referrer_policy;
        req
    }
}

wire_fields!(OpenTabRequest {
    url,
    initiator_url,
    referrer_policy,
    popup_id,
    window_name,
    sandbox,
    allow_create,
    navigate_if_reused,
    creator_base_url,
    creator_origin,
    session_storage_snapshot,
    seq
});

/// Sender browsing-context identity carried with a host-routed popup `MessageEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupSource {
    /// Message originated from `(opener_tab_id, opener_nav_gen, popup_id, sender_realm)`.
    /// `sender_realm` is `None` when sent by the original opening realm (matching `window.opener`),
    /// or `Some((realm, generation))` when another same-origin realm posted through a shared handle.
    Opener(u32, u64, u64, Option<(u16, u64)>),
    /// Reply originated from the popup tab associated with `popup_id` in this document,
    /// optionally targeting the specific `(realm, generation)` that sent the triggering message.
    Popup(u64, Option<(u16, u64)>),
    /// Reply from an opened popup delivered to a replacement document after the
    /// opener tab navigated; rebinds a handle for `popup_id` in the top-level realm.
    ReboundPopup(u64),
}

wire_enum!(PopupSource {
    0 => Opener(tab_id, nav_gen, popup_id, sender_realm),
    1 => Popup(popup_id, reply_realm),
    2 => ReboundPopup(popup_id),
});

/// Host-routed control operation issued against an opened popup window handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupOp {
    /// Navigate an existing opened popup tab (`popup_id, url, replace, initiator_url, referrer_policy, creator_base_url, creator_origin`).
    Navigate(
        u64,
        Url,
        bool,
        Option<Url>,
        Option<ReferrerPolicy>,
        Option<Url>,
        Option<String>,
    ),
    /// Close the opened popup tab (`popup_id`).
    Close(u64),
    /// Focus / activate the opened popup tab (`popup_id`).
    Focus(u64),
    /// Deliver a structured-clone `MessageEvent` (`popup_id, sender_realm, payload, source_origin, target_origin`).
    PostMessage(u64, Option<(u16, u64)>, Vec<u8>, String, String),
    /// Reply from a popup back to its opener (`opener_tab_id, opener_nav_gen, popup_id, reply_realm, payload, source_origin, target_origin`).
    ReplyMessage(u32, u64, u64, Option<(u16, u64)>, Vec<u8>, String, String),
}

wire_enum!(PopupOp {
    0 => Navigate(popup_id, url, replace, initiator_url, referrer_policy, creator_base_url, creator_origin),
    1 => Close(popup_id),
    2 => Focus(popup_id),
    3 => PostMessage(popup_id, sender_realm, payload, source_origin, target_origin),
    4 => ReplyMessage(opener_tab_id, opener_nav_gen, popup_id, reply_realm, payload, source_origin, target_origin),
});

impl PopupOp {
    /// Returns the target popup handle ID for opener-to-popup operations.
    pub fn popup_id(&self) -> Option<u64> {
        match self {
            Self::Navigate(id, ..)
            | Self::Close(id)
            | Self::Focus(id)
            | Self::PostMessage(id, ..) => Some(*id),
            Self::ReplyMessage(..) => None,
        }
    }
}

/// Enqueues a `(seq, PopupOp)` pair into a bounded queue, ensuring `Close`
/// operations are never dropped behind queued non-`Close` operations.
/// Returns `true` when the operation is retained in `queue`.
pub fn enqueue_popup_op(
    queue: &mut std::collections::VecDeque<(u64, PopupOp)>,
    seq: u64,
    op: PopupOp,
    cap: usize,
) -> bool {
    if let PopupOp::Close(popup_id) = op {
        if queue
            .iter()
            .any(|(_, existing)| matches!(existing, PopupOp::Close(id) if *id == popup_id))
        {
            return true;
        }
        if queue.len() >= cap {
            let victim = queue
                .iter()
                .rposition(|(_, existing)| {
                    !matches!(existing, PopupOp::Close(_)) && existing.popup_id() == Some(popup_id)
                })
                .or_else(|| {
                    queue
                        .iter()
                        .rposition(|(_, existing)| !matches!(existing, PopupOp::Close(_)))
                });
            let Some(pos) = victim else {
                return false;
            };
            queue.remove(pos);
        }
        queue.push_back((seq, PopupOp::Close(popup_id)));
        return true;
    }
    if queue.len() < cap {
        queue.push_back((seq, op));
        true
    } else {
        false
    }
}

/// Enqueues a `(nav_generation, seq, PopupOp)` tuple into a bounded queue, preserving
/// `Close` operations ahead of queued non-`Close` operations.
pub fn enqueue_tagged_popup_op(
    queue: &mut std::collections::VecDeque<(u64, u64, PopupOp)>,
    nav_gen: u64,
    seq: u64,
    op: PopupOp,
    cap: usize,
) -> bool {
    if let PopupOp::Close(popup_id) = op {
        if queue.iter().any(|(g, _, existing)| {
            *g == nav_gen && matches!(existing, PopupOp::Close(id) if *id == popup_id)
        }) {
            return true;
        }
        if queue.len() >= cap {
            let victim = queue
                .iter()
                .rposition(|(g, _, existing)| {
                    *g == nav_gen
                        && !matches!(existing, PopupOp::Close(_))
                        && existing.popup_id() == Some(popup_id)
                })
                .or_else(|| {
                    queue
                        .iter()
                        .rposition(|(_, _, existing)| !matches!(existing, PopupOp::Close(_)))
                });
            let Some(pos) = victim else {
                return false;
            };
            queue.remove(pos);
        }
        queue.push_back((nav_gen, seq, PopupOp::Close(popup_id)));
        return true;
    }
    if queue.len() < cap {
        queue.push_back((nav_gen, seq, op));
        true
    } else {
        false
    }
}
