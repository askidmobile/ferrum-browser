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
        concat!(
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
        <form id="f"><input id="q" value="hello" required></form>
        <script>
          window.rec = [];
          const f = document.getElementById('f');
          const q = document.getElementById('q');
          const push = (e) => rec.push(e.type + ':' + e.bubbles + ':' + e.composed + ':' + e.cancelable + ':' + e.eventPhase);
          document.addEventListener('submit', e => { e.preventDefault(); push(e); }, true);
          document.addEventListener('reset', e => { e.preventDefault(); push(e); }, true);
          document.addEventListener('select', push, true);
          document.addEventListener('invalid', push, true);
          q.addEventListener('select', push, false);
          f.requestSubmit();
          f.reset();
          q.checkValidity();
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
    assert_eq!(p.eval("log.join(' | ')"), "sync | d:open>closed");
    // setAttribute/removeAttribute/toggleAttribute also schedule toggle.
    p.eval(
        r#"
        log.length = 0;
        d.setAttribute('open', ''); log.push('set');
        "#
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "set | d:closed>open");
    p.eval(
        r#"
        log.length = 0;
        d.toggleAttribute('open'); log.push('toggleAttr');
        "#
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "toggleAttr | d:open>closed");
    p.eval(
        r#"
        log.length = 0;
        d.setAttribute('open', ''); d.removeAttribute('open'); d.setAttribute('open', '');
        "#
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "d:closed>open");
    // Summary click changes state synchronously and delivers toggle later.
    assert_eq!(
        p.eval(
            r#"
        log.length = 0;
        document.getElementById('s').click(); log.push('after-click:' + e.open);
        "#
        ),
        ""
    );
    assert_eq!(
        p.eval(
            r#"
        e.open
        "#
        ),
        "true"
    );
    p.settle();
    assert_eq!(p.eval("log.join(' | ')"), "after-click:true | e:closed>open");
}
