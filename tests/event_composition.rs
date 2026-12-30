//! Event flags (`bubbles`/`composed`) and shadow-boundary propagation measured
//! against Chrome 159.
mod common;
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn new(html: &str) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(&url));
        let mut page = Self { app, window };
        page.load();
        page
    }

    fn load(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "navigation did not settle"
            );
            self.app.tick(&mut self.window);
            if self.app.needs_redraw {
                self.app.render_and_present(&mut self.window);
            }
            if !self.app.cur_tab().is_loading() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn eval(&mut self, expression: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = js.eval_script(expression).unwrap();
        js.val_to_string(&value)
    }

    /// Drains tasks queued by script (`select`/`toggle` turns).
    fn settle(&mut self) {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        for _ in 0..3 {
            js.tick_timers_and_raf();
        }
        self.app.tick(&mut self.window);
    }
}

#[test]
fn shadow_crossing_events_are_composed_and_retarget_to_host() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <input id="q" value="abc">
        <div id="host"></div>
        <script>
          window.log = [];
          const host = document.getElementById('host');
          const sr = host.attachShadow({mode: 'open'});
          sr.innerHTML = '<input id="sq" value="xyz"><button id="sb">B</button>';
          const sq = sr.getElementById('sq');
          const sb = sr.getElementById('sb');
          for (const ty of ['click', 'keydown', 'input', 'focusin', 'focusout']) {
            window.addEventListener(ty, e => log.push('win:' + ty + ':' + (e.target === host) + ':' + e.bubbles + ':' + e.composed + ':' + e.eventPhase), true);
            sr.addEventListener(ty, e => log.push('sr:' + ty + ':' + (e.target === sq || e.target === sb) + ':' + e.eventPhase), true);
          }
        </script></body>"#,
    );
    assert_eq!(
        p.eval(
            r#"
        sq.focus();
        sq.dispatchEvent(new InputEvent('input', {bubbles: true, composed: true, data: 'z'}));
        sq.dispatchEvent(new KeyboardEvent('keydown', {bubbles: true, composed: true, key: 'z'}));
        sb.dispatchEvent(new MouseEvent('click', {bubbles: true, composed: true}));
        sq.dispatchEvent(new FocusEvent('focusin', {bubbles: true, composed: true}));
        sq.dispatchEvent(new FocusEvent('focusout', {bubbles: true, composed: true}));
        log.join(' | ')
        "#
        ),
        // Chrome 159 on a focused page (ev_verify_probe.py, a2): `sq.focus()`
        // itself dispatches a composed `focusin` that reaches the window with
        // the host as target; an unfocused page fires no focus event for it
        // (a1). The headless app here is a focused page.
        concat!(
            "win:focusin:true:true:true:1 | sr:focusin:true:1 | ",
            "win:input:true:true:true:1 | sr:input:true:1 | ",
            "win:keydown:true:true:true:1 | sr:keydown:true:1 | ",
            "win:click:true:true:true:1 | sr:click:true:1 | ",
            "win:focusin:true:true:true:1 | sr:focusin:true:1 | ",
            "win:focusout:true:true:true:1 | sr:focusout:true:1"
        )
    );
}

#[test]
fn submit_reset_select_and_invalid_flags_match_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <form id="f"><input id="q" value="hello"></form>
        <input id="bad" required>
        <script>
          window.rec = [];
          const f = document.getElementById('f');
          const q = document.getElementById('q');
          const bad = document.getElementById('bad');
          const push = (e) => rec.push(e.type + ':' + e.bubbles + ':' + e.composed + ':' + e.cancelable + ':' + e.eventPhase);
          document.addEventListener('submit', e => { e.preventDefault(); push(e); }, true);
          document.addEventListener('reset', e => { e.preventDefault(); push(e); }, true);
          document.addEventListener('select', push, true);
          document.addEventListener('invalid', push, true);
          q.addEventListener('select', push, false);
          f.requestSubmit();
          f.reset();
          bad.checkValidity();
          q.setSelectionRange(1, 3);
        </script></body>"#,
    );
    p.settle();
    assert_eq!(
        p.eval("rec.join(' | ')"),
        concat!(
            "submit:true:false:true:1 | reset:true:false:true:1 ",
            "| invalid:false:false:true:1 ",
            "| select:true:false:false:1 | select:true:false:false:2"
        )
    );
}

#[test]
fn slotchange_and_details_toggle_do_not_bubble_or_cross_shadow() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <div id="host"></div>
        <script>
          window.log = [];
          const host = document.getElementById('host');
          const sr = host.attachShadow({mode: 'open'});
          sr.innerHTML = '<slot></slot><details id="det"><summary>S</summary></details>';
          const slot = sr.querySelector('slot');
          for (const ty of ['slotchange', 'toggle']) {
            slot.addEventListener(ty, e => log.push(ty + ':' + e.bubbles + ':' + e.composed + ':' + e.cancelable));
            sr.getElementById('det').addEventListener(ty, e => log.push(ty + ':' + e.bubbles + ':' + e.composed + ':' + e.cancelable));
            window.addEventListener(ty, e => log.push('win:' + ty), true);
          }
          host.appendChild(document.createElement('b'));
        </script></body>"#,
    );
    p.settle();
    p.eval("sr.getElementById('det').open = true");
    p.settle();
    assert_eq!(
        p.eval("log.join(' | ')"),
        "slotchange:true:false:false | toggle:false:false:false"
    );
}

#[test]
fn details_toggle_is_async_and_coalesces_like_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <details id="d"><summary>S</summary>B</details>
        <details id="e"><summary id="s">S</summary>B</details>
        <script>
          window.log = [];
          const d = document.getElementById('d');
          const e = document.getElementById('e');
          d.addEventListener('toggle', ev => log.push('d:' + ev.oldState + '>' + ev.newState + ':' + (ev instanceof ToggleEvent) + ':' + ev.bubbles + ':' + ev.composed));
          e.addEventListener('toggle', ev => log.push('e:' + ev.oldState + '>' + ev.newState));
        </script></body>"#,
    );
    // Property assignment changes the attribute synchronously but queues toggle.
    assert_eq!(
        p.eval(
            r#"
        d.open = true; log.push('after-open-prop'); log.join(' | ')
        "#
        ),
        "after-open-prop"
    );
    p.settle();
    assert_eq!(
        p.eval("log.join(' | ')"),
        "after-open-prop | d:closed>open:true:false:false"
    );
    // Same-task oscillation coalesces into one event: closed>closed.
    p.eval(
        r#"
        log.length = 0;
        d.open = true; d.open = false; log.push('sync');
        "#
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "sync | d:open>closed:true:false:false");
    // setAttribute/removeAttribute/toggleAttribute also schedule toggle.
    p.eval(
        r#"
        log.length = 0;
        d.setAttribute('open', ''); log.push('set');
        "#
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "set | d:closed>open:true:false:false");
    p.eval(
        r#"
        log.length = 0;
        d.toggleAttribute('open'); log.push('toggleAttr');
        "#
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "toggleAttr | d:open>closed:true:false:false");
    p.eval(
        r#"
        log.length = 0;
        d.setAttribute('open', ''); d.removeAttribute('open'); d.setAttribute('open', '');
        "#
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "d:closed>open:true:false:false");
    // Summary click changes state synchronously and delivers toggle later.
    assert_eq!(
        p.eval(
            r#"
        log.length = 0;
        document.getElementById('s').click(); log.push('after-click:' + e.open); e.open
        "#
        ),
        "true"
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "after-click:true | e:closed>open");
}

/// The queued `toggle` (DOM manipulation task source) and `close` (dialog
/// task source) events of a dialog have no fixed relative order in Chrome
/// 159: measured `close | toggle` (ev_verify_probe2.py) and `toggle | close`
/// on another run. The synchronous part must match exactly; the two queued
/// events may follow in either order.
fn assert_queued_toggle_and_close(log: &str, sync_part: &str, toggle: &str, close: &str) {
    let Some(tail) = log.strip_prefix(sync_part) else {
        panic!("unexpected synchronous part: {log}");
    };
    assert!(
        tail == format!(" | {toggle} | {close}") || tail == format!(" | {close} | {toggle}"),
        "unexpected queued events: {tail}"
    );
}

#[test]
fn dialog_lifecycle_events_match_chrome_159_order() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <dialog id="d"></dialog>
        <dialog id="d2"></dialog>
        <dialog id="d3"></dialog>
        <dialog id="d4"></dialog>
        <dialog id="d5"></dialog>
        <script>
          window.log = [];
          const mk = (id) => {
            const d = document.getElementById(id);
            for (const ty of ['beforetoggle', 'toggle', 'close', 'cancel']) {
              d.addEventListener(ty, e => log.push(id + ':' + ty + '(k=' + e.cancelable + ',old=' + e.oldState + ',new=' + e.newState + ',b=' + e.bubbles + ',c=' + e.composed + ',t=' + (e instanceof ToggleEvent) + ')'));
            }
            return d;
          };
          window.d = mk('d'); window.d2 = mk('d2'); window.d3 = mk('d3'); window.d4 = mk('d4'); window.d5 = mk('d5');
          window.show1 = () => { d.show(); log.push('after-show'); };
          window.close1 = () => { d.close(); log.push('after-close'); };
          window.showClose = () => { d2.show(); log.push('s'); d2.close(); log.push('c'); };
          window.rc = () => { d3.show(); log.push('s3'); d3.requestClose('rv'); log.push('after-rc'); };
          window.rcPrevent = () => {
            const e = document.getElementById('d4');
            e.addEventListener('cancel', (ev) => { ev.preventDefault(); log.push('prevented'); });
            e.show(); log.push('s4'); e.requestClose(); log.push('after-rc4');
          };
          window.preventShow = () => {
            const e = document.getElementById('d5');
            e.addEventListener('beforetoggle', (ev) => { if (ev.cancelable) { ev.preventDefault(); log.push('bt-prevented'); } });
            e.show(); log.push('s5-open=' + e.open);
          };
          window.show2 = () => { d2.show(); log.push('s2'); };
          window.close2 = () => { d2.close(); log.push('c2'); };
        </script></body>"#,
    );
    // show(): beforetoggle(cancelable) synchronously, toggle as a task.
    assert_eq!(
        p.eval("show1(); log.join(' | ')"),
        "d:beforetoggle(k=true,old=closed,new=open,b=false,c=false,t=true) | after-show"
    );
    p.settle();
    assert_eq!(
        p.eval("log.join(' | ')"),
        "d:beforetoggle(k=true,old=closed,new=open,b=false,c=false,t=true) | after-show | d:toggle(k=false,old=closed,new=open,b=false,c=false,t=true)"
    );
    // close(): beforetoggle(not cancelable) sync, then close and toggle queued.
    p.eval("log.length = 0; close1(); log.push('sync')");
    p.settle();
    assert_queued_toggle_and_close(
        &p.eval("log.join(' | ')"),
        "d:beforetoggle(k=false,old=open,new=closed,b=false,c=false,t=true) | after-close | sync",
        "d:toggle(k=false,old=open,new=closed,b=false,c=false,t=true)",
        "d:close(k=false,old=undefined,new=undefined,b=false,c=false,t=false)",
    );
    // show(); close() same task: beforetoggle(open), then beforetoggle(closed),
    // then toggle (closed>closed: the state before and after the task) and close.
    p.eval("log.length = 0; showClose(); log.push('sync')");
    p.settle();
    assert_queued_toggle_and_close(
        &p.eval("log.join(' | ')"),
        concat!(
            "d2:beforetoggle(k=true,old=closed,new=open,b=false,c=false,t=true) | s ",
            "| d2:beforetoggle(k=false,old=open,new=closed,b=false,c=false,t=true) | c | sync"
        ),
        "d2:toggle(k=false,old=closed,new=closed,b=false,c=false,t=true)",
        "d2:close(k=false,old=undefined,new=undefined,b=false,c=false,t=false)",
    );
    // requestClose(): cancel(cancelable) sync, beforetoggle(not cancelable)
    // sync, toggle+close tasks; show() and the close in one task coalesce the
    // toggle into closed>closed like show(); close().
    p.eval("log.length = 0; rc(); log.push('sync')");
    p.settle();
    assert_queued_toggle_and_close(
        &p.eval("log.join(' | ')"),
        concat!(
            "d3:beforetoggle(k=true,old=closed,new=open,b=false,c=false,t=true) | s3 ",
            "| d3:cancel(k=true,old=undefined,new=undefined,b=false,c=false,t=false) ",
            "| d3:beforetoggle(k=false,old=open,new=closed,b=false,c=false,t=true) | after-rc | sync"
        ),
        "d3:toggle(k=false,old=closed,new=closed,b=false,c=false,t=true)",
        "d3:close(k=false,old=undefined,new=undefined,b=false,c=false,t=false)",
    );
    assert_eq!(p.eval("d3.open + ':' + d3.returnValue"), "false:rv");
    // requestClose() prevented on cancel: dialog stays open, no beforetoggle
    // or close; the toggle queued by show() still fires (closed>open).
    p.eval("log.length = 0; rcPrevent(); log.push('sync')");
    p.settle();
    assert_eq!(
        p.eval("log.join(' | ')"),
        concat!(
            "d4:beforetoggle(k=true,old=closed,new=open,b=false,c=false,t=true) | s4 ",
            "| d4:cancel(k=true,old=undefined,new=undefined,b=false,c=false,t=false) | prevented ",
            "| after-rc4 | sync",
            " | d4:toggle(k=false,old=closed,new=open,b=false,c=false,t=true)"
        )
    );
    assert_eq!(p.eval("d4.open"), "true");
    // A prevented requestClose() on the already open dialog: cancel only,
    // returnValue unchanged, no toggle (ev_verify_probe3.py).
    p.eval("log.length = 0; d4.requestClose('rv'); log.push('after-rc4b')");
    p.settle();
    assert_eq!(
        p.eval("log.join(' | ')"),
        "d4:cancel(k=true,old=undefined,new=undefined,b=false,c=false,t=false) | prevented | after-rc4b"
    );
    assert_eq!(p.eval("d4.open + ':' + d4.returnValue"), "true:");
    // beforetoggle preventDefault on show(): dialog stays closed, no toggle.
    p.eval("log.length = 0; preventShow(); log.push('sync')");
    p.settle();
    assert_eq!(
        p.eval("log.join(' | ')"),
        "d5:beforetoggle(k=true,old=closed,new=open,b=false,c=false,t=true) | bt-prevented | s5-open=false | sync"
    );
}

#[test]
fn dialog_open_property_does_not_fire_events_like_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <dialog id="d"></dialog>
        <script>
          window.log = [];
          const d = document.getElementById('d');
          for (const ty of ['beforetoggle', 'toggle', 'close', 'cancel'])
            d.addEventListener(ty, e => log.push(ty));
          d.open = true; log.push('t:' + d.open + ':' + d.hasAttribute('open'));
          d.open = false; log.push('f:' + d.open + ':' + d.hasAttribute('open'));
          window.after = () => log.join(' | ');
        </script></body>"#,
    );
    p.settle();
    assert_eq!(
        p.eval("after()"),
        "t:true:true | f:false:false"
    );
}

#[test]
fn slotchange_runs_after_mutation_observer_callbacks_before_their_promises() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <div id="host"></div>
        <script>
          window.log = [];
          const host = document.getElementById('host');
          const sr = host.attachShadow({mode: 'open'});
          sr.innerHTML = '<slot></slot>';
          const slot = sr.querySelector('slot');
          const mo = new MutationObserver(() => {
            log.push('mo');
            Promise.resolve().then(() => log.push('mo-promise'));
          });
          mo.observe(host, {childList: true, subtree: true});
          slot.addEventListener('slotchange', (e) => {
            log.push('slotchange:' + e.bubbles + ':' + e.composed + ':' + (e.target === slot));
            Promise.resolve().then(() => log.push('sc-promise'));
          });
          Promise.resolve().then(() => log.push('outer-promise'));
          window.run = () => { host.appendChild(document.createElement('b')); log.push('after-append'); };
        </script></body>"#,
    );
    p.eval("run()");
    p.settle();
    // Chrome 159 (ev_verify_probe.py, b1): the promise queued by the inline
    // script runs when that script ends, before `run()` is evaluated in a
    // later task; MutationObserver callbacks and `slotchange` run in the
    // checkpoint after `run()`, before the promises they queue.
    assert_eq!(
        p.eval("log.join(' | ')"),
        "outer-promise | after-append | mo | slotchange:true:false:true | mo-promise | sc-promise"
    );
}

#[test]
fn pending_toggles_coalesce_across_elements_like_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body><details id="a"></details><details id="b"></details>
        <script>
          window.log = [];
          const a = document.getElementById('a');
          const b = document.getElementById('b');
          a.addEventListener('toggle', e => {
            log.push('a:' + e.oldState + '>' + e.newState);
            b.open = false;
          });
          b.addEventListener('toggle', e => log.push('b:' + e.oldState + '>' + e.newState));
        </script></body>"#,
    );
    p.eval("a.open = true; b.open = true; 'ok'");
    p.settle();
    assert_eq!(p.eval("log.join('|')"), "a:closed>open|b:closed>closed");
}

#[test]
fn nested_dialog_close_from_beforetoggle_is_guarded_like_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body><dialog id="d">hi</dialog>
        <script>
          window.log = [];
          const d = document.getElementById('d');
          d.addEventListener('beforetoggle', e => {
            log.push(e.type + ':' + e.oldState + '>' + e.newState);
            if (e.newState === 'closed') d.close();
          });
        </script></body>"#,
    );
    assert_eq!(p.eval("d.showModal(); log.join('|')"), "beforetoggle:closed>open");
    assert_eq!(
        p.eval("d.close(); log.join('|') + '|' + d.open"),
        "beforetoggle:closed>open|beforetoggle:open>closed|false"
    );
    p.settle();
    assert_eq!(p.eval("log.join('|')"), "beforetoggle:closed>open|beforetoggle:open>closed");
}

#[test]
fn selection_initialization_does_not_fire_select_like_chrome_159() {
    let mut p = Page::new(r#"<!doctype html><body><input id="i" value="abc">"#);
    p.eval(
        "var n = 0; i.addEventListener('select', () => n++); \
         i.setSelectionRange(0, 0); i.selectionStart = 0; i.selectionEnd = 0; 'ok'",
    );
    p.settle();
    assert_eq!(p.eval("n"), "0");
    p.eval("i.setSelectionRange(1, 2); 'ok'");
    p.settle();
    assert_eq!(p.eval("n"), "1");
}
