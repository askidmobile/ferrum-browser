//! The browser forwards only typed inputs. A renderer cannot supply Rust
//! code, closures or pointers back to the UI process.
use super::*;
pub(in crate::tab) enum Command {
    Navigate(Box<HttpRequest>, bool, Option<crate::tab::BlankCreator>),
    Back,
    Forward,
    Stop,
    CancelDrag,
    ClearSelection,
    Copy,
    Zoom(f32),
    ScrollBy(f32, f32),
    Find(String),
    Step(bool),
    ResetFind,
    Inspect(u64, Option<usize>),
    Reflow(Option<(f32, f32)>, f32, f32),
    MouseDown(Rect, MouseButton, f32, f32, Modifiers),
    MouseUp(Rect, MouseButton, f32, f32, Modifiers, Option<u64>),
    Console(String),
    ClearConsole,
    ClearNetLog,
    ClearPerfLog,
    KeyUp(Key, String, u32, Modifiers),
    KeyDown(Key, String, u32, Modifiers, bool),
    Char(char),
    PopupClosed(u64, u64),
    PopupRenamed(u64, u64, String),
    PopupNavigated(u64, u64, String, String),
    PopupClosable(u64, u64, bool),
    SyncNamedWindows(Vec<(String, bool)>),
    OpenerClosed(u32, u64, u64),
    DeliverPopupMessage(ferrum_js::PopupSource, Vec<u8>, String, String),
    SetAudioMuted(bool),
    DebugToggleBreakpoint(String, u32),
    DebugCommand(u8),
}
impl Command {
    pub(super) fn run(
        self,
        tab: &mut Tab,
        store: &mut BrowserStorage,
        fonts: &mut FontSystem,
    ) -> TabAction {
        match self {
            Self::Navigate(req, push, blank_creator) => {
                tab.send_request_with_blank_creator(*req, push, blank_creator, store)
            }
            Self::Back => tab.go_back(store),
            Self::Forward => tab.go_forward(store),
            Self::Stop => tab.stop_loading(),
            Self::CancelDrag => tab.cancel_pointer_drag(),
            Self::ClearSelection => tab.clear_selection(),
            Self::Copy => {
                tab.copy_selected_text();
            }
            Self::Zoom(value) => tab.set_zoom(value),
            Self::ScrollBy(x, y) => tab.scroll_by(x, y),
            Self::Find(query) => tab.update_find_query(&query),
            Self::Step(forward) => tab.step_find_match(forward),
            Self::ResetFind => tab.reset_find(),
            Self::Inspect(version, node) => {
                if version == tab.nav_generation {
                    tab.inspect(node.map(NodeId));
                }
            }
            Self::Reflow(restore, x, y) => {
                tab.restore_scroll = restore;
                (tab.scroll_x, tab.scroll_y) = (x, y);
                tab.fullscreen_layout();
            }
            Self::MouseDown(vp, button, x, y, m) => {
                tab.handle_mouse_down(vp, button, x, y, m, fonts);
            }
            Self::MouseUp(vp, button, x, y, m, menu) => {
                return tab.release_mouse(vp, button, x, y, m, store, menu);
            }
            Self::Console(code) => tab.eval_console_repl(&code),
            Self::ClearConsole => tab.clear_console(),
            Self::ClearNetLog => tab.clear_net_log(),
            Self::ClearPerfLog => tab.clear_perf_log(),
            Self::KeyUp(key, code, n, m) => tab.handle_key_up(key, &code, n, m),
            Self::KeyDown(key, code, n, m, repeat) => {
                tab.handle_key_down(key, &code, n, m, repeat, store);
            }
            Self::Char(c) => {
                tab.handle_char_input(c);
            }
            Self::PopupClosed(expected_gen, popup_id) => {
                tab.notify_popup_closed(expected_gen, popup_id);
            }
            Self::PopupRenamed(expected_gen, popup_id, new_name) => {
                tab.notify_popup_renamed(expected_gen, popup_id, &new_name);
            }
            Self::PopupNavigated(expected_gen, popup_id, url, origin) => {
                tab.notify_popup_navigated(expected_gen, popup_id, &url, &origin);
            }
            Self::PopupClosable(expected_gen, popup_id, closable) => {
                tab.notify_popup_closable(expected_gen, popup_id, closable);
            }
            Self::SyncNamedWindows(names) => {
                tab.notify_host_named_windows(names);
            }
            Self::OpenerClosed(tab_id, nav_gen, popup_id) => {
                tab.notify_opener_closed(tab_id, nav_gen, popup_id);
            }
            Self::DeliverPopupMessage(source, payload, source_origin, target_origin) => {
                tab.deliver_popup_message(source, payload, source_origin, target_origin);
            }
            Self::SetAudioMuted(muted) => {
                tab.set_audio_muted(muted);
            }
            Self::DebugToggleBreakpoint(url, line) => {
                tab.debug_toggle_breakpoint(&url, line);
            }
            Self::DebugCommand(cmd) => {
                tab.debug_command(cmd);
            }
        }
        TabAction::None
    }
}
ferrum_platform::wire_enum!(Command{
    0=>Navigate(req,push,blank_creator),1=>Back,2=>Forward,3=>Stop,4=>CancelDrag,5=>ClearSelection,
    6=>Copy,7=>Zoom(zoom),8=>ScrollBy(dx,dy),9=>Find(query),10=>Step(forward),
    11=>ResetFind,12=>Inspect(version,node),13=>Reflow(restore,x,y),
    14=>MouseDown(vp,b,x,y,m),15=>MouseUp(vp,b,x,y,m,menu),16=>Console(code),
    17=>KeyUp(k,code,n,m),18=>KeyDown(k,code,n,m,repeat),19=>Char(c),20=>ClearConsole,
    21=>ClearNetLog,22=>ClearPerfLog,23=>PopupClosed(expected_gen,id),
    24=>DeliverPopupMessage(source,payload,source_origin,target_origin),
    25=>OpenerClosed(tab_id,nav_gen,popup_id),
    26=>PopupRenamed(expected_gen,id,name),
    27=>SyncNamedWindows(names),
    28=>PopupNavigated(expected_gen,id,url,origin),
    29=>PopupClosable(expected_gen,id,closable),
    30=>SetAudioMuted(muted),
    31=>DebugToggleBreakpoint(url,line),
    32=>DebugCommand(cmd)
});
