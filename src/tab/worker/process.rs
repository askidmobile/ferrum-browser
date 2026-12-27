//! The Windows UI owns a restricted AppContainer process and an isolated
//! set of pipes for each desktop tab. Only opt in from a binary whose very
//! first step is dispatching the dedicated renderer entry point.
mod host;
mod session;
pub(in crate::tab) use session::History;
pub(super) use session::{Navigation, Seed};
mod permissions;
mod renderer;

use super::{wire::*, *};
use ferrum_platform::{
    ipc::{self, Packet, Peer, Service, Wire},
    sandbox,
};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);
pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}
pub(in crate::tab) fn enter() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(sandbox::SWITCH)) {
        // Do not touch the profile or initialize any GUI before this check.
        let result = sandbox::verify_worker().and_then(|_| renderer::serve());
        std::process::exit(if result.is_ok() { 0 } else { 71 });
    }
    ENABLED.store(true, Ordering::Release);
}
fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}
fn write_packet(out: &Mutex<impl Write>, packet: Packet) -> io::Result<()> {
    packet.send(&mut *lock(out))
}
#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    pipe: Arc<Pipe>,
    tab: u32,
    url: Url,
    http: HttpClient,
    store: BrowserStorage,
    view: View,
    popup: TabPopupInit,
    session_storage: ferrum_js::StorageNamespace,
) {
    let js_allowed = store.settings.js_enabled
        && popup.sandbox.is_none_or(|sb| sb.allow_scripts);
    let init = Init {
        tab,
        url,
        view,
        js: js_allowed,
        zoom: store.settings.default_zoom,
        seed: Seed::default(),
        search_template: store.settings.search_template.clone(),
        user_activated: false,
        popup,
        net_epoch_id: 0,
        net_clock_base_ms: 0,
        resource_cache_scope: store.resource_cache_scope(),
        // Filled by host::launch before every document process: each
        // document gets its own ephemeral base range from the host.
        ephemeral_scope_base: 0,
    };
    let result = host::launch(pipe.clone(), http, store, init, session_storage);
    if let Err(error) = result {
        let mut state = pipe.lock();
        if !state.closed {
            state.failed = true;
            state.closed = true;
        }
        drop(state);
        eprintln!("Renderer unavailable (tab={tab}): {error}");
    }
}

pub(in crate::tab) struct Begin {
    pub request: HttpRequest,
    pub push: bool,
    pub window_name: Option<String>,
    pub blank_creator: Option<crate::tab::BlankCreator>,
}
ferrum_platform::wire_fields!(Begin {
    request,
    push,
    window_name,
    blank_creator
});
