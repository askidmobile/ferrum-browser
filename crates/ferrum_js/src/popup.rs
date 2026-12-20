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

/// Allocates a non-zero monotonic popup identifier unique within this process
/// across document reloads and navigations.
pub(crate) fn alloc_popup_id() -> u64 {
    loop {
        let id = NEXT_POPUP_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Request from a page to open a new browser tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTabRequest {
    pub url: Url,
    pub initiator_url: Option<Url>,
    pub referrer_policy: Option<ReferrerPolicy>,
    /// Present when opened via `window.open()` without `noopener`, binding the
    /// opener's returned `Window` handle to the newly opened tab.
    pub popup_id: Option<u64>,
}

impl OpenTabRequest {
    /// Browser-initiated tab open with no page initiator.
    pub fn bare(url: Url) -> Self {
        Self {
            url,
            initiator_url: None,
            referrer_policy: None,
            popup_id: None,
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
    popup_id
});

/// Sender browsing-context identity carried with a host-routed popup `MessageEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupSource {
    /// Message originated from the opener tab `(opener_tab_id, opener_nav_gen, popup_id)`.
    Opener(u32, u64, u64),
    /// Reply originated from the popup tab associated with `popup_id` in this document.
    Popup(u64),
}

wire_enum!(PopupSource {
    0 => Opener(tab_id, nav_gen, popup_id),
    1 => Popup(popup_id),
});

/// Host-routed control operation issued against an opened popup window handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupOp {
    /// Navigate an existing opened popup tab (`popup_id, url, replace, initiator_url, referrer_policy`).
    Navigate(u64, Url, bool, Option<Url>, Option<ReferrerPolicy>),
    /// Close the opened popup tab (`popup_id`).
    Close(u64),
    /// Focus / activate the opened popup tab (`popup_id`).
    Focus(u64),
    /// Deliver a structured-clone `MessageEvent` (`popup_id, payload, source_origin, target_origin`).
    PostMessage(u64, Vec<u8>, String, String),
    /// Reply from a popup back to its opener (`opener_tab_id, opener_nav_gen, popup_id, payload, source_origin, target_origin`).
    ReplyMessage(u32, u64, u64, Vec<u8>, String, String),
}

wire_enum!(PopupOp {
    0 => Navigate(popup_id, url, replace, initiator_url, referrer_policy),
    1 => Close(popup_id),
    2 => Focus(popup_id),
    3 => PostMessage(popup_id, payload, source_origin, target_origin),
    4 => ReplyMessage(opener_tab_id, opener_nav_gen, popup_id, payload, source_origin, target_origin),
});
