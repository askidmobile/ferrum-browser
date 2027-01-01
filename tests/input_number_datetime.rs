//! Value model, IDL and keyboard parity for `<input type=number>` and
//! date/time inputs. Expected values are verbatim Chrome 159 measurements
//! from `target/agent-tools/chrome-compare/input-number-datetime/` probes:
//! `probe_values.py` (chrome_values.txt), `probe_keyboard.py` (chrome_keyboard.txt),
//! `probe_edge.py` (chrome_edge.txt), `probe_segments.py` (chrome_segments.txt),
//! `probe_misc.py` (chrome_misc.txt) and `probe_step_mismatch.py`
//! (chrome_step_mismatch.txt).
mod common;
use common::{response, server};
use ferrum_browser::app::BrowserApp;
use ferrum_net::HttpClient;
use ferrum_platform::ipc::{Peer, Service, Wire};
use ferrum_platform::{Key, Modifiers, PlatformWindow, WindowConfig, WindowEvent};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn new(html: &str) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        Self::open(&url)
    }

    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 800,
            height: 600,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(800, 600, Some(url));
        let mut page = Self { app, window };
        page.load();
        page
    }

    fn settle(&mut self) {
        for _ in 0..6 {
            self.app.tick(&mut self.window);
            self.app.render_and_present(&mut self.window);
            std::thread::sleep(Duration::from_millis(2));
        }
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
        self.app.render_and_present(&mut self.window);
    }

    fn eval(&mut self, expression: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = js.eval_script(expression).unwrap();
        let result = js.val_to_string(&value);
        self.app.tick(&mut self.window);
        result
    }

    fn key(&mut self, key: Key, key_code: u32, modifiers: Modifiers, ch: Option<char>) {
        let code = match key {
            Key::Char(c) => format!("Key{}", c.to_ascii_uppercase()),
            _ => format!("{key:?}"),
        };
        self.app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: code.clone(),
                key_code,
                modifiers,
                repeat: false,
            },
            &mut self.window,
        );
        if let Some(c) = ch {
            self.app
                .handle_event(WindowEvent::CharInput(c), &mut self.window);
        }
        self.app.handle_event(
            WindowEvent::KeyUp {
                key,
                code,
                key_code,
                modifiers,
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }

    fn press(&mut self, key: Key, key_code: u32) {
        self.key(key, key_code, Modifiers::default(), None);
    }

    fn type_char(&mut self, ch: char) {
        self.key(
            Key::Char(ch),
            ch.to_ascii_uppercase() as u32,
            Modifiers::default(),
            Some(ch),
        );
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.type_char(ch);
        }
    }
}

const MK: &str = r#"
function mk(type, attrs, init) {
    const i = document.createElement('input');
    i.type = type;
    if (attrs) for (const k of Object.keys(attrs)) i.setAttribute(k, attrs[k]);
    document.body.appendChild(i);
    if (init !== undefined) i.value = init;
    return i;
}
window.mk = mk;
"#;

fn install_clipboard_peer(page: &mut Page) -> Arc<Mutex<Vec<Option<String>>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    let mut client = HttpClient::for_renderer(Peer::new(move |kind, bytes| {
        assert!(matches!(kind, Service::Clipboard));
        let (document, text) = <(u64, Option<String>)>::decode(&bytes)?;
        assert_eq!(document, 71);
        log2.lock().unwrap().push(text.clone());
        let answer = match text {
            Some(_) => Some(String::new()),
            None => None,
        };
        answer.encode()
    }));
    client.renderer.as_mut().unwrap().document = 71;
    let renderer = client.renderer.take().unwrap();
    let tab = page.app.cur_tab_mut();
    tab.http.renderer = Some(renderer.clone());
    tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    log
}

#[test]
fn number_value_sanitizer_value_as_number_and_setters() {
    let mut p = Page::new("<!doctype html><body></body>");
    // Chrome 159 chrome_values.txt / chrome_edge.txt number sanitizer strings.
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            for (const s of ['5',' 5','+5','5.','5.e1','1e3','-0','1e999','1e-999','.5','0x10','Infinity','1,000']) {{
                const i = mk('number');
                i.value = s;
                out.push(JSON.stringify(s) + ':' + i.value + ':' + String(i.valueAsNumber));
            }}
            const z = mk('number'); z.value = '-0';
            out.push('negzero=' + Object.is(z.valueAsNumber, -0));
            for (const s of ['5.e1','1e-999','-0']) {{
                const i = mk('number', {{ value: s }});
                out.push('Attr' + JSON.stringify(s) + '=' + i.value + ':' + String(i.valueAsNumber));
            }}
            return out.join('|');
        }})()"#
    ));
    assert_eq!(
        got,
        "\"5\":5:5|\" 5\"::NaN|\"+5\"::NaN|\"5.\"::NaN|\"5.e1\":5.e1:50|\"1e3\":1e3:1000|\"-0\":-0:0|\"1e999\"::NaN|\"1e-999\":1e-999:0|\".5\":.5:0.5|\"0x10\"::NaN|\"Infinity\"::NaN|\"1,000\"::NaN|negzero=false|Attr\"5.e1\"=5.e1:50|Attr\"1e-999\"=1e-999:0|Attr\"-0\"=-0:0"
    );

    // valueAsNumber setter: ECMAScript number serialization, NaN clears,
    // Infinity throws TypeError, non-numeric types throw InvalidStateError.
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            for (const [t, n] of [['number', 1e21], ['number', 1e-7], ['number', 0.000001], ['number', -0], ['number', NaN], ['number', 5], ['number', '5'], ['number', 'abc'], ['number', null], ['date', 0], ['time', 0], ['datetime-local', 0], ['month', 0], ['week', 0]]) {{
                const i = mk(t);
                i.valueAsNumber = n;
                out.push(t + ':' + String(n) + '=' + i.value);
            }}
            const inf = mk('number', {{ value: '7' }});
            try {{ inf.valueAsNumber = Infinity; out.push('inf=no-throw'); }}
            catch (e) {{ out.push('inf=' + e.name + ':' + (e.message.includes('The value provided is infinite')) + ':' + inf.value); }}
            const txt = mk('text');
            try {{ txt.valueAsNumber = NaN; out.push('text=no-throw'); }}
            catch (e) {{ out.push('text=' + e.name + ':' + (e.message.includes('does not support Number values'))); }}
            return out.join('|');
        }})()"#
    ));
    assert_eq!(
        got,
        "number:1e+21=1e+21|number:1e-7=1e-7|number:0.000001=0.000001|number:0=0|number:NaN=|number:5=5|number:5=5|number:abc=|number:null=0|date:0=1970-01-01|time:0=00:00|datetime-local:0=1970-01-01T00:00|month:0=1970-01|week:0=1970-W01|inf=TypeError:true:7|text=InvalidStateError:true"
    );
}

#[test]
fn number_step_up_down_matches_chrome_and_rejects_non_steppable() {
    let mut p = Page::new("<!doctype html><body></body>");
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            const run = (attrs, init, m, args) => {{
                const i = mk('number', attrs, init);
                try {{ i[m](...(args || [])); return i.value; }}
                catch (e) {{ return e.name; }}
            }};
            const checks = [
                [{{}}, '5', 'stepUp', []], [{{}}, '5', 'stepUp', [2]], [{{}}, '5', 'stepDown', []],
                [{{}}, '5', 'stepUp', [0]], [{{}}, '5', 'stepUp', [0.5]], [{{}}, '5', 'stepUp', [1.9]],
                [{{}}, '5', 'stepUp', [null]], [{{}}, '5', 'stepUp', [NaN]], [{{}}, '5', 'stepUp', [Infinity]],
                [{{}}, '5', 'stepUp', [-1]], [{{}}, '5', 'stepUp', ['2']],
                [{{}}, '', 'stepUp', []], [{{}}, '', 'stepDown', []],
                [{{ min: '3' }}, '', 'stepUp', []],
                [{{ min: '1.5', step: '0.5' }}, '', 'stepUp', []],
                [{{ max: '4' }}, '', 'stepUp', []],
                [{{ min: '-4' }}, '', 'stepDown', []],
                [{{ min: '0', max: '10', step: '2' }}, '5', 'stepUp', []],
                [{{ min: '0', max: '10', step: '2' }}, '5', 'stepDown', []],
                [{{ min: '0', max: '10', step: '2' }}, '1', 'stepDown', []],
                [{{ min: '0', max: '10', step: '2' }}, '9', 'stepUp', []],
                [{{ min: '0', max: '10', step: '2' }}, '10', 'stepUp', []],
                [{{ min: '0', max: '10', step: '2' }}, '10', 'stepDown', []],
                [{{ min: '0', max: '10', step: '2' }}, '0', 'stepDown', []],
                [{{ min: '0', max: '10', step: '3' }}, '10', 'stepUp', []],
                [{{ min: '0', max: '10', step: '3' }}, '10', 'stepUp', [2]],
                [{{ min: '0', max: '10', step: '3' }}, '10', 'stepDown', [2]],
                [{{ min: '0', max: '10', step: '3' }}, '9', 'stepUp', [2]],
                [{{ min: '0', max: '10', step: '3' }}, '8', 'stepUp', []],
                [{{ min: '0', max: '10', step: '3' }}, '8', 'stepDown', []],
                [{{ min: '0', max: '10', step: '4' }}, '9', 'stepUp', []],
                [{{ min: '0', max: '10', step: '4' }}, '9', 'stepUp', [2]],
                [{{ min: '0', max: '10', step: '4' }}, '10', 'stepUp', []],
                [{{ min: '1', max: '10', step: '3' }}, '2', 'stepUp', []],
                [{{ min: '1', max: '10', step: '3' }}, '2', 'stepDown', []],
                [{{ min: '1', max: '10', step: '3' }}, '0', 'stepDown', []],
                [{{ min: '1', max: '10', step: '3' }}, '11', 'stepUp', []],
                [{{ min: '1', max: '10', step: '3' }}, '1', 'stepUp', []],
                [{{ max: '10' }}, '100', 'stepUp', []],
                [{{ max: '10' }}, '100', 'stepDown', []],
                [{{ min: '0' }}, '-100', 'stepUp', []],
                [{{ min: '0' }}, '-100', 'stepDown', []],
                [{{ min: '5', max: '3' }}, '4', 'stepUp', []],
                [{{ min: '5', max: '3' }}, '4', 'stepDown', []],
                [{{ step: '0.1' }}, '0.2', 'stepUp', []],
                [{{ step: '0.1' }}, '0.2', 'stepDown', []],
                [{{ step: '0.01' }}, '0.07', 'stepUp', []],
                [{{ step: '0.3' }}, '0.6', 'stepUp', []],
                [{{ step: '0.1' }}, '0.30000000000000004', 'stepUp', []],
                [{{ step: '0.001' }}, '0', 'stepUp', []],
                [{{ step: '0.0000001' }}, '0', 'stepUp', []],
                [{{}}, '1e21', 'stepUp', []],
                [{{ step: '2' }}, '5', 'stepUp', []],
                [{{ step: '2' }}, '5', 'stepDown', []],
                [{{ step: 'any' }}, '5', 'stepUp', []],
                [{{ step: '0' }}, '5', 'stepUp', []],
            ];
            for (const c of checks) out.push(run(c[0], c[1], c[2], c[3]));
            const base = mk('number', {{ value: '5', step: '2' }});
            base.value = '6';
            base.stepUp(); out.push('baseUp=' + base.value);
            base.value = '6'; base.stepDown(); out.push('baseDown=' + base.value);
            return out.join('|');
        }})()"#
    ));
    assert_eq!(
        got,
        "6|7|4|5|5|6|5|5|5|4|7|1|-1|3|1.5|1|-1|6|4|0|10|10|8|0|9|10|6|9|9|6|8|9|8|4|1|1|10|4|100|10|0|-100|4|4|0.3|0.1|0.08|0.9|0.4|0.001|1e-7|1e+21|6|4|InvalidStateError|6|baseUp=7|baseDown=5"
    );

    // Non-steppable types, step=any, prototype placement and receiver checks.
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            for (const t of ['text','password','search','tel','url','email','number','range','color','checkbox','radio','file','submit','reset','button','image','hidden','date','time','datetime-local','month','week']) {{
                const i = mk(t);
                if (t === 'range') i.value = '50';
                try {{ i.stepUp(); out.push(t + '=ok'); }}
                catch (e) {{ out.push(t + '=' + e.name); }}
            }}
            const div = document.createElement('div');
            out.push('inInput=' + ('stepUp' in document.createElement('input')) + ',inDiv=' + ('stepUp' in div));
            out.push('inInputDate=' + ('valueAsDate' in document.createElement('input')) + ',inDivDate=' + ('valueAsDate' in div));
            out.push('inInputNum=' + ('valueAsNumber' in document.createElement('input')) + ',inDivNum=' + ('valueAsNumber' in div));
            try {{ HTMLInputElement.prototype.stepUp.call(div); out.push('div=ok'); }}
            catch (e) {{ out.push('div=' + e.name + ':' + e.message); }}
            try {{ HTMLInputElement.prototype.stepUp.call({{}}); out.push('obj=ok'); }}
            catch (e) {{ out.push('obj=' + e.name); }}
            const r = document.createElement('input'); r.type = 'range'; r.min = '0'; r.max = '100'; r.step = '2'; r.value = '50';
            r.stepUp(); out.push('rangeUp=' + r.value);
            r.stepDown(); out.push('rangeDown=' + r.value);
            const ra = document.createElement('input'); ra.type = 'range'; ra.step = 'any'; ra.value = '50';
            try {{ ra.stepUp(); out.push('rangeAny=ok'); }} catch (e) {{ out.push('rangeAny=' + e.name + ':' + (e.message.includes('does not have an allowed value step'))); }}
            return out.join('|');
        }})()"#
    ));
    assert_eq!(
        got,
        "text=InvalidStateError|password=InvalidStateError|search=InvalidStateError|tel=InvalidStateError|url=InvalidStateError|email=InvalidStateError|number=ok|range=ok|color=InvalidStateError|checkbox=InvalidStateError|radio=InvalidStateError|file=InvalidStateError|submit=InvalidStateError|reset=InvalidStateError|button=InvalidStateError|image=InvalidStateError|hidden=InvalidStateError|date=ok|time=ok|datetime-local=ok|month=ok|week=ok|inInput=true,inDiv=false|inInputDate=true,inDivDate=false|inInputNum=true,inDivNum=false|div=TypeError:Illegal invocation|obj=TypeError|rangeUp=52|rangeDown=50|rangeAny=InvalidStateError:true"
    );
}

#[test]
fn number_validation_and_keyboard_arrows_bad_input() {
    let mut p = Page::new(&format!(
        r#"<!doctype html><body>
        <input id="n" type="number" value="5">
        <input id="b" type="number" min="0" max="3" value="3">
        <input id="a" type="number" step="any" value="5">
        <input id="r" type="number" readonly value="5">
        <script>window.log = [];
        for (const id of ['n','b','a','r']) {{
            const i = document.getElementById(id);
            i.addEventListener('input', () => log.push(id + ':input:' + i.value));
            i.addEventListener('change', () => log.push(id + ':change:' + i.value));
        }}
        </script></body>"#
    ));
    // Validity flags from probe_values.txt / probe_edge.txt / re-probe.
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const flags = (t, attrs, init) => {{
                const i = mk(t, attrs, init);
                const v = i.validity;
                return [i.value, v.valueMissing, v.typeMismatch, v.rangeUnderflow, v.rangeOverflow, v.stepMismatch, v.badInput, v.valid].join(',');
            }};
            const out = [];
            out.push(flags('number', {{}}, ''));
            out.push(flags('number', {{ required: '' }}, ''));
            out.push(flags('number', {{ min: '3' }}, '2'));
            out.push(flags('number', {{ min: '3' }}, '3'));
            out.push(flags('number', {{ min: '3', max: '10', step: '2' }}, '4'));
            out.push(flags('number', {{ min: '3', max: '10', step: '2' }}, '5'));
            out.push(flags('number', {{ min: '3', max: '10', step: '2' }}, '2'));
            out.push(flags('number', {{ min: '3', max: '10', step: '2' }}, '11'));
            out.push(flags('number', {{ step: '2' }}, '5'));
            out.push(flags('number', {{ step: '2' }}, '6'));
            out.push(flags('number', {{ step: '0.1' }}, '0.35'));
            out.push(flags('number', {{ step: '0.1' }}, '0.30000000000000004'));
            out.push(flags('number', {{ min: '5', max: '3' }}, '4'));
            out.push(flags('number', {{ step: 'any' }}, '5'));
            out.push(flags('number', {{ step: '0' }}, '5.5'));
            return out.join('|');
        }})()"#
    ));
    assert_eq!(
        got,
        ",false,false,false,false,false,false,true|,true,false,false,false,false,false,false|2,false,false,true,false,false,false,false|3,false,false,false,false,false,false,true|4,false,false,false,false,true,false,false|5,false,false,false,false,false,false,true|2,false,false,true,false,true,false,false|11,false,false,false,true,false,false,false|5,false,false,false,false,true,false,false|6,false,false,false,false,false,false,true|0.35,false,false,false,false,true,false,false|0.30000000000000004,false,false,false,false,false,false,true|4,false,false,true,true,false,false,false|5,false,false,false,false,false,false,true|5.5,false,false,false,false,true,false,false"
    );

    // Number keyboard: letters ignored, partial buffers set badInput while value stays "".
    p.eval("document.getElementById('b').focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("document.getElementById('b').value"), "3");
    assert_eq!(p.eval("log.join(',')"), "");
    p.eval("log.length = 0; document.getElementById('n').focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("document.getElementById('n').value"), "6");
    assert_eq!(
        p.eval("log.join(',')"),
        "n:input:6,n:change:6"
    );
    p.press(Key::Down, 40);
    assert_eq!(p.eval("document.getElementById('n').value"), "5");
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    p.key(Key::Up, 38, shift, None);
    assert_eq!(p.eval("document.getElementById('n').value"), "6");
    // readonly arrow produces no change and no events.
    p.eval("log.length = 0; document.getElementById('r').focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("document.getElementById('r').value"), "5");
    assert_eq!(p.eval("log.join(',')"), "");
    // step="any" arrows still use the default step.
    p.eval("document.getElementById('a').focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("document.getElementById('a').value"), "6");

    // Typing state machine on a fresh number input.
    p.eval(&format!("{MK} window.cur = mk('number'); cur.value = ''; window.tlog = []; cur.addEventListener('input', () => tlog.push('input:' + cur.value)); cur.addEventListener('change', () => tlog.push('change:' + cur.value)); cur.focus()"));
    p.type_text("abc");
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid, tlog.join(',')])"),
        "[\"\",false,true,\"\"]"
    );
    p.type_char('-');
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid, tlog.join(',')])"),
        "[\"\",true,false,\"input:\"]"
    );
    p.type_char('5');
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid])"),
        "[\"-5\",false,true]"
    );
    p.press(Key::Backspace, 8);
    // Chrome probe_keyboard.txt: typing "-" has IDL value "" with badInput=true;
    // the UI buffer keeps "-" so a following digit forms "-5".
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid])"),
        "[\"\",true,false]"
    );
    p.type_char('5');
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid])"),
        "[\"-5\",false,true]"
    );
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid])"),
        "[\"\",true,false]"
    );
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid])"),
        "[\"\",false,true]"
    );
    // 1e3 becomes valid only after the exponent digit.
    p.eval("cur.value = ''; cur.focus()");
    p.type_text("1e3");
    assert_eq!(p.eval("cur.value"), "1e3");
    assert_eq!(p.eval("cur.validity.badInput"), "false");
    // Overflow buffer stays badInput; arrow resets to default step base.
    p.eval("cur.value = ''; cur.focus()");
    p.type_text("5e999");
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid])"),
        "[\"\",true,false]"
    );
    p.press(Key::Up, 38);
    assert_eq!(
        p.eval("JSON.stringify([cur.value, cur.validity.badInput, cur.validity.valid])"),
        "[\"1\",false,true]"
    );
    // Required + partial buffer: valueMissing and badInput are both true.
    p.eval("window.req = document.createElement('input'); req.type = 'number'; req.setAttribute('required', ''); document.body.appendChild(req); req.focus()");
    p.type_char('-');
    assert_eq!(
        p.eval("JSON.stringify([req.value, req.validity.badInput, req.validity.valueMissing])"),
        "[\"\",true,true]"
    );
}

#[test]
fn temporal_sanitizers_value_as_date_number_and_setters() {
    let mut p = Page::new("<!doctype html><body></body>");
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            const sanitize = (t, list) => {{
                for (const s of list) {{
                    const i = mk(t);
                    i.value = s;
                    out.push(t + '(' + JSON.stringify(s) + ')=' + JSON.stringify(i.value));
                }}
            }};
            sanitize('date', ['2024-01-15','2024-1-5','2024-02-30','2024-02-29','2023-02-29','0000-01-01','0001-01-01','12024-01-15','275760-09-13','275760-09-14','2024-01-15 ']);
            sanitize('time', ['10:00','10:00:00.5','10:00:00.1234','1:00','24:00','23:59:59.999','10:00:00.000']);
            sanitize('datetime-local', ['2024-01-15T10:00:00','2024-01-15 10:00','2024-01-15T10:00:00.500','2024-01-15T10:00:00.1234','275760-09-13T00:00','275760-09-13T00:00:00.001','2024-01-15T1:00']);
            sanitize('month', ['2024-01','2024-1','2024-13','0001-01','275760-09','275760-10']);
            sanitize('week', ['2024-W01','2024-W1','2024-W53','2020-W53','2021-W53','2024-W00','275760-W37','275760-W38','1969-W52']);
            return out.join(';');
        }})()"#
    ));
    assert_eq!(
        got,
        "date(\"2024-01-15\")=\"2024-01-15\";date(\"2024-1-5\")=\"\";date(\"2024-02-30\")=\"\";date(\"2024-02-29\")=\"2024-02-29\";date(\"2023-02-29\")=\"\";date(\"0000-01-01\")=\"\";date(\"0001-01-01\")=\"0001-01-01\";date(\"12024-01-15\")=\"12024-01-15\";date(\"275760-09-13\")=\"275760-09-13\";date(\"275760-09-14\")=\"\";date(\"2024-01-15 \")=\"\";time(\"10:00\")=\"10:00\";time(\"10:00:00.5\")=\"10:00:00.5\";time(\"10:00:00.1234\")=\"\";time(\"1:00\")=\"\";time(\"24:00\")=\"\";time(\"23:59:59.999\")=\"23:59:59.999\";time(\"10:00:00.000\")=\"10:00:00.000\";datetime-local(\"2024-01-15T10:00:00\")=\"2024-01-15T10:00\";datetime-local(\"2024-01-15 10:00\")=\"2024-01-15T10:00\";datetime-local(\"2024-01-15T10:00:00.500\")=\"2024-01-15T10:00:00.5\";datetime-local(\"2024-01-15T10:00:00.1234\")=\"\";datetime-local(\"275760-09-13T00:00\")=\"275760-09-13T00:00\";datetime-local(\"275760-09-13T00:00:00.001\")=\"\";datetime-local(\"2024-01-15T1:00\")=\"\";month(\"2024-01\")=\"2024-01\";month(\"2024-1\")=\"\";month(\"2024-13\")=\"\";month(\"0001-01\")=\"0001-01\";month(\"275760-09\")=\"275760-09\";month(\"275760-10\")=\"\";week(\"2024-W01\")=\"2024-W01\";week(\"2024-W1\")=\"\";week(\"2024-W53\")=\"\";week(\"2020-W53\")=\"2020-W53\";week(\"2021-W53\")=\"\";week(\"2024-W00\")=\"\";week(\"275760-W37\")=\"275760-W37\";week(\"275760-W38\")=\"\";week(\"1969-W52\")=\"1969-W52\""
    );

    // valueAsNumber/valueAsDate getters, setters and applicability errors.
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            for (const [t, v] of [['date','2024-01-15'],['date',''],['time','10:00'],['time','10:00:30.500'],['datetime-local','2024-01-15T10:00'],['month','2024-01'],['month','1969-12'],['week','2024-W01'],['week','1970-W01']]) {{
                const i = mk(t, null, v);
                const d = i.valueAsDate;
                out.push('G' + t + ':' + v + '=' + i.valueAsNumber + ',' + (d === null ? 'null' : d.toISOString()));
            }}
            const setN = (t, n, init) => {{
                const i = mk(t, null, init);
                try {{ i.valueAsNumber = n; return i.value; }} catch (e) {{ return e.name; }}
            }};
            out.push('Ndate=' + setN('date', 0, '') + ',' + setN('date', 1705276800123, '') + ',' + setN('date', -86400001, '') + ',' + setN('date', 8640000000000001, '') + ',' + setN('date', Infinity, '') + ',' + setN('date', NaN, ''));
            out.push('Ntime=' + setN('time', 36030500, '') + ',' + setN('time', 1.5, '') + ',' + setN('time', 0.5, '') + ',' + setN('time', -0.5, '') + ',' + setN('time', 86400001, ''));
            out.push('Ndt=' + setN('datetime-local', 1705276800123.9, '') + ',' + setN('datetime-local', -1, '') + ',' + setN('datetime-local', 8640000000000000, '') + ',' + setN('datetime-local', 8640000000000001, ''));
            out.push('Nmonth=' + setN('month', 0, '') + ',' + setN('month', 0.5, '') + ',' + setN('month', 1.5, '') + ',' + setN('month', -1, '') + ',' + setN('month', -648, '') + ',' + setN('month', 3285488, '') + ',' + setN('month', 3285489, ''));
            out.push('Nweek=' + setN('week', 0, '') + ',' + setN('week', -604800000, '') + ',' + setN('week', 8640000000000001, '') + ',' + setN('week', 1e20, ''));
            const setD = (t, d, init) => {{
                const i = mk(t, null, init);
                try {{ i.valueAsDate = d; return i.value; }} catch (e) {{ return e.name; }}
            }};
            const d0 = new Date(Date.UTC(2024,0,15,10,30,45,500));
            const dn = new Date(NaN);
            out.push('Ddate=' + setD('date', d0, '2024-01-15') + ',' + setD('date', dn, '2024-01-15') + ',' + setD('date', null, '2024-01-15'));
            out.push('Dtime=' + setD('time', d0, '10:00') + ',' + setD('time', null, '10:00') + ',' + setD('time', new Date(Date.UTC(2024,0,15,23,59,59)), '10:00'));
            out.push('Dmonth=' + setD('month', new Date(Date.UTC(1969,11,31)), '2024-01') + ',' + setD('month', null, '2024-01'));
            out.push('Dweek=' + setD('week', d0, '2024-W03') + ',' + setD('week', new Date(Date.UTC(1969,11,31)), '2024-W03') + ',' + setD('week', new Date(Date.UTC(2021,0,3)), '2024-W03') + ',' + setD('week', new Date(Date.UTC(2021,0,4)), '2024-W03'));
            out.push('Ddt=' + setD('datetime-local', d0, '2024-01-15T10:00') + ',' + setD('datetime-local', null, '2024-01-15T10:00'));
            out.push('Dtext=' + setD('text', d0, 'x') + ',' + setD('text', 123, 'x') + ',' + setD('text', null, 'x'));
            return out.join(';');
        }})()"#
    ));
    assert_eq!(
        got,
        "Gdate:2024-01-15=1705276800000,2024-01-15T00:00:00.000Z;Gdate:=NaN,null;Gtime:10:00=36000000,1970-01-01T10:00:00.000Z;Gtime:10:00:30.500=36030500,1970-01-01T10:00:30.500Z;Gdatetime-local:2024-01-15T10:00=1705312800000,null;Gmonth:2024-01=648,2024-01-01T00:00:00.000Z;Gmonth:1969-12=-1,1969-12-01T00:00:00.000Z;Gweek:2024-W01=1704067200000,2024-01-01T00:00:00.000Z;Gweek:1970-W01=-259200000,1969-12-29T00:00:00.000Z;Ndate=1970-01-01,2024-01-15,1969-12-30,,TypeError,;Ntime=10:00:30.500,00:00:00.001,00:00,23:59:59.999,00:00:00.001;Ndt=2024-01-15T00:00:00.124,1969-12-31T23:59:59.999,275760-09-13T00:00,;Nmonth=1970-01,1970-02,1970-03,1969-12,1916-01,275760-09,;Nweek=1970-W01,1969-W52,275760-W37,;Ddate=2024-01-15,,;Dtime=10:30:45.500,,23:59:59;Dmonth=1969-12,;Dweek=2024-W03,1970-W01,2020-W53,2021-W01;Ddt=InvalidStateError,InvalidStateError;Dtext=InvalidStateError,TypeError,InvalidStateError"
    );

    // invalid valueAsDate primitive message and getter receiver checks.
    assert_eq!(
        p.eval(r#"(() => { try { const i = document.createElement('input'); i.type='date'; i.valueAsDate = 123; return 'ok'; } catch(e) { return e.name + '|' + e.message; } })()"#),
        "TypeError|Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'."
    );
}

#[test]
fn temporal_step_up_down_and_validation() {
    let mut p = Page::new("<!doctype html><body></body>");
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            const run = (t, attrs, init, m, args) => {{
                const i = mk(t, attrs, init);
                try {{ i[m](...(args || [])); return i.value; }}
                catch (e) {{ return e.name; }}
            }};
            const checks = [
                ['date', {{}}, '2024-01-15', 'stepUp', []],
                ['date', {{}}, '2024-01-15', 'stepDown', []],
                ['date', {{}}, '', 'stepUp', []],
                ['date', {{}}, '', 'stepDown', []],
                ['date', {{ min: '2024-01-10' }}, '', 'stepUp', []],
                ['date', {{ min: '2024-01-10' }}, '', 'stepDown', []],
                ['date', {{ min: '2024-01-10', max: '2024-01-12' }}, '2024-01-12', 'stepUp', []],
                ['date', {{ min: '2024-01-10', max: '2024-01-12' }}, '2024-01-10', 'stepDown', []],
                ['date', {{ min: '2024-01-10', max: '2024-01-12' }}, '2024-01-10', 'stepDown', [-2]],
                ['date', {{ step: '2' }}, '2024-01-16', 'stepUp', []],
                ['date', {{ step: '2' }}, '2024-01-15', 'stepUp', []],
                ['date', {{ min: '2024-01-15', step: '2' }}, '2024-01-16', 'stepUp', []],
                ['date', {{ min: '2024-01-15', step: '2' }}, '2024-01-17', 'stepDown', []],
                ['date', {{ step: 'any' }}, '2024-01-15', 'stepUp', []],
                ['date', {{}}, '2024-01-31', 'stepUp', []],
                ['date', {{}}, '2024-02-28', 'stepUp', []],
                ['date', {{}}, '2023-02-28', 'stepUp', []],
                ['date', {{}}, '2024-12-31', 'stepUp', []],
                ['date', {{ step: '86400' }}, '2024-01-15', 'stepUp', []],
                ['date', {{ step: '0.5' }}, '2024-01-15', 'stepUp', []],
                ['date', {{ value: '5' }}, '2024-01-15', 'stepUp', []],
                ['date', {{}}, '0001-01-01', 'stepDown', []],
                ['date', {{}}, '275760-09-13', 'stepUp', []],
                ['time', {{}}, '10:00', 'stepUp', []],
                ['time', {{}}, '10:00', 'stepDown', []],
                ['time', {{}}, '10:00:30', 'stepUp', []],
                ['time', {{}}, '10:00:30', 'stepDown', []],
                ['time', {{}}, '', 'stepUp', []],
                ['time', {{ min: '10:00' }}, '', 'stepUp', []],
                ['time', {{ step: '1' }}, '10:00:30', 'stepUp', []],
                ['time', {{ step: '1' }}, '10:00:30', 'stepDown', []],
                ['time', {{ step: '1' }}, '23:59:58', 'stepUp', [5]],
                ['time', {{}}, '23:59', 'stepUp', []],
                ['time', {{}}, '00:00', 'stepDown', []],
                ['time', {{ step: '0.5' }}, '10:00:00.5', 'stepUp', []],
                ['time', {{ step: '0.001' }}, '10:00:00.999', 'stepUp', []],
                ['time', {{ step: '0.1' }}, '10:00:00', 'stepUp', []],
                ['time', {{ step: '0.001' }}, '10:00:00', 'stepUp', [2]],
                ['time', {{ step: '2' }}, '10:00:00', 'stepUp', []],
                ['time', {{ step: '3600' }}, '10:00', 'stepUp', []],
                ['time', {{ step: 'any' }}, '10:00', 'stepUp', []],
                ['datetime-local', {{}}, '2024-01-15T10:00', 'stepUp', []],
                ['datetime-local', {{}}, '2024-01-15T10:00', 'stepDown', []],
                ['datetime-local', {{}}, '2024-01-15T23:59', 'stepUp', []],
                ['datetime-local', {{}}, '2024-01-16T00:00', 'stepDown', []],
                ['datetime-local', {{ step: '0.5' }}, '2024-01-15T10:00', 'stepUp', []],
                ['datetime-local', {{ step: '0.5' }}, '2024-01-15T10:00:00.5', 'stepUp', []],
                ['datetime-local', {{ step: '0.001' }}, '2024-01-15T10:00:00.999', 'stepUp', []],
                ['datetime-local', {{}}, '', 'stepUp', []],
                ['datetime-local', {{ step: 'any' }}, '2024-01-15T10:00', 'stepUp', []],
                ['datetime-local', {{}}, '275760-09-13T00:00', 'stepUp', []],
                ['month', {{}}, '2024-01', 'stepUp', []],
                ['month', {{}}, '2024-01', 'stepDown', []],
                ['month', {{}}, '2024-12', 'stepUp', []],
                ['month', {{}}, '2024-01', 'stepDown', []],
                ['month', {{}}, '', 'stepUp', []],
                ['month', {{ min: '2024-03' }}, '', 'stepUp', []],
                ['month', {{ step: '2' }}, '2024-01', 'stepUp', []],
                ['month', {{ step: '2' }}, '2024-02', 'stepUp', []],
                ['month', {{ step: '2' }}, '2024-02', 'stepDown', []],
                ['month', {{ min: '2024-02', step: '2' }}, '2024-02', 'stepUp', []],
                ['month', {{ max: '2024-02' }}, '2024-02', 'stepUp', []],
                ['month', {{ step: 'any' }}, '2024-01', 'stepUp', []],
                ['month', {{}}, '0001-01', 'stepDown', []],
                ['month', {{}}, '275760-09', 'stepUp', []],
                ['week', {{}}, '2024-W01', 'stepUp', []],
                ['week', {{}}, '2024-W01', 'stepDown', []],
                ['week', {{}}, '2024-W52', 'stepUp', []],
                ['week', {{}}, '2023-W52', 'stepUp', []],
                ['week', {{}}, '2021-W01', 'stepDown', []],
                ['week', {{}}, '', 'stepUp', []],
                ['week', {{ min: '2020-W01' }}, '', 'stepUp', []],
                ['week', {{ step: '2' }}, '2024-W01', 'stepUp', []],
                ['week', {{ step: '2' }}, '2024-W02', 'stepUp', []],
                ['week', {{ step: '2' }}, '2024-W02', 'stepDown', []],
                ['week', {{ min: '2024-W02', step: '2' }}, '2024-W02', 'stepUp', []],
                ['week', {{ max: '2024-W02' }}, '2024-W02', 'stepUp', []],
                ['week', {{ step: 'any' }}, '2024-W01', 'stepUp', []],
                ['week', {{}}, '1969-W52', 'stepDown', []],
                ['week', {{}}, '1970-W01', 'stepUp', []],
                ['week', {{}}, '1970-W01', 'stepDown', []],
                ['week', {{}}, '0001-W01', 'stepDown', []],
                ['week', {{}}, '275760-W37', 'stepUp', []],
            ];
            for (const c of checks) out.push(run(c[0], c[1], c[2], c[3], c[4]));
            return out.join('|');
        }})()"#
    ));
    assert_eq!(
        got,
        "2024-01-16|2024-01-14|1970-01-02|1969-12-31|2024-01-10|2024-01-10|2024-01-12|2024-01-10|2024-01-12|2024-01-18|2024-01-16|2024-01-17|2024-01-15|InvalidStateError|2024-02-01|2024-02-29|2023-03-01|2025-01-01|2206-07-23|2024-01-16|2024-01-16|0001-01-01|275760-09-13|10:01|09:59|10:01|10:00|00:01|10:00|10:00:31|10:00:29|23:59:59|23:59|00:00|10:00:01.000|10:00:01.000|10:00:00.100|10:00:00.002|10:00:02|11:00|InvalidStateError|2024-01-15T10:01|2024-01-15T09:59|2024-01-16T00:00|2024-01-15T23:59|2024-01-15T10:00:00.5|2024-01-15T10:00:01|2024-01-15T10:00:01|1970-01-01T00:01|InvalidStateError|275760-09-13T00:00|2024-02|2023-12|2025-01|2023-12|1970-02|2024-03|2024-03|2024-03|2024-01|2024-04|2024-02|InvalidStateError|0001-01|275760-09|2024-W02|2023-W52|2025-W01|2024-W01|2020-W53|1970-W02|2020-W01|2024-W03|2024-W03|2024-W01|2024-W04|2024-W02|InvalidStateError|1969-W51|1970-W02|1969-W52|0001-W01|275760-W37"
    );

    // Validity for temporal types (probe_values.txt dtval/dtstep/mmdt).
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const flags = (t, attrs, init) => {{
                const i = mk(t, attrs, init);
                const v = i.validity;
                return [i.value, v.valueMissing, v.typeMismatch, v.rangeUnderflow, v.rangeOverflow, v.stepMismatch, v.valid, i.willValidate].join(',');
            }};
            const out = [];
            out.push(flags('date', {{}}, ''));
            out.push(flags('date', {{ required: '' }}, ''));
            out.push(flags('date', {{ min: '2024-01-10' }}, '2024-01-09'));
            out.push(flags('date', {{ max: '2024-01-10' }}, '2024-01-11'));
            out.push(flags('date', {{ min: '2024-1-10' }}, '2024-01-09'));
            out.push(flags('date', {{ step: '2' }}, '2024-01-15'));
            out.push(flags('date', {{ step: '2' }}, '2024-01-16'));
            out.push(flags('date', {{ min: '2024-01-15', step: '2' }}, '2024-01-16'));
            out.push(flags('date', {{ min: '2024-01-15', step: '2' }}, '2024-01-17'));
            out.push(flags('date', {{ step: 'any' }}, '2024-01-15'));
            out.push(flags('date', {{ min: '2024-01-20', max: '2024-01-10' }}, '2024-01-15'));
            out.push(flags('time', {{}}, ''));
            out.push(flags('time', {{ required: '' }}, ''));
            out.push(flags('time', {{ min: '10:00' }}, '09:59'));
            out.push(flags('time', {{ max: '10:00' }}, '10:01'));
            out.push(flags('time', {{}}, '10:01:30'));
            out.push(flags('time', {{}}, '10:01:00'));
            out.push(flags('time', {{ step: '30' }}, '10:01:30'));
            out.push(flags('time', {{ step: '31' }}, '10:01:30'));
            out.push(flags('datetime-local', {{ required: '' }}, ''));
            out.push(flags('datetime-local', {{ min: '2024-01-15T10:00' }}, '2024-01-15T09:59'));
            out.push(flags('datetime-local', {{ max: '2024-01-15T10:00' }}, '2024-01-15T10:01'));
            out.push(flags('datetime-local', {{ step: '2' }}, '2024-01-15T10:00:00'));
            out.push(flags('datetime-local', {{ step: '2' }}, '2024-01-15T10:00:01'));
            out.push(flags('month', {{ required: '' }}, ''));
            out.push(flags('month', {{ min: '2024-02' }}, '2024-01'));
            out.push(flags('month', {{ max: '2024-02' }}, '2024-03'));
            out.push(flags('month', {{ step: '2' }}, '2024-02'));
            out.push(flags('month', {{ step: '2' }}, '2024-03'));
            out.push(flags('month', {{ min: '2024-01', step: '2' }}, '2024-02'));
            out.push(flags('month', {{ min: '2024-01', step: '2' }}, '2024-03'));
            out.push(flags('week', {{ required: '' }}, ''));
            out.push(flags('week', {{ min: '2024-W02' }}, '2024-W01'));
            out.push(flags('week', {{ max: '2024-W02' }}, '2024-W03'));
            out.push(flags('week', {{ step: '2' }}, '2024-W01'));
            out.push(flags('week', {{ step: '2' }}, '2024-W02'));
            out.push(flags('week', {{ step: '2' }}, '2024-W03'));
            out.push(flags('week', {{ min: '2024-W01', step: '2' }}, '2024-W02'));
            out.push(flags('week', {{ min: '2024-W01', step: '2' }}, '2024-W03'));
            return out.join('|');
        }})()"#
    ));
    assert_eq!(
        got,
        ",false,false,false,false,false,true,true|,true,false,false,false,false,false,true|2024-01-09,false,false,true,false,false,false,true|2024-01-11,false,false,false,true,false,false,true|2024-01-09,false,false,false,false,false,true,true|2024-01-15,false,false,false,false,true,false,true|2024-01-16,false,false,false,false,false,true,true|2024-01-16,false,false,false,false,true,false,true|2024-01-17,false,false,false,false,false,true,true|2024-01-15,false,false,false,false,false,true,true|2024-01-15,false,false,true,true,false,false,true|,false,false,false,false,false,true,true|,true,false,false,false,false,false,true|09:59,false,false,true,false,false,false,true|10:01,false,false,false,true,false,false,true|10:01:30,false,false,false,false,true,false,true|10:01:00,false,false,false,false,false,true,true|10:01:30,false,false,false,false,false,true,true|10:01:30,false,false,false,false,true,false,true|,true,false,false,false,false,false,true|2024-01-15T09:59,false,false,true,false,false,false,true|2024-01-15T10:01,false,false,false,true,false,false,true|2024-01-15T10:00,false,false,false,false,false,true,true|2024-01-15T10:00:01,false,false,false,false,true,false,true|,true,false,false,false,false,false,true|2024-01,false,false,true,false,false,false,true|2024-03,false,false,false,true,false,false,true|2024-02,false,false,false,false,true,false,true|2024-03,false,false,false,false,false,true,true|2024-02,false,false,false,false,true,false,true|2024-03,false,false,false,false,false,true,true|,true,false,false,false,false,false,true|2024-W01,false,false,true,false,false,false,true|2024-W03,false,false,false,true,false,false,true|2024-W01,false,false,false,false,false,true,true|2024-W02,false,false,false,false,true,false,true|2024-W03,false,false,false,false,false,true,true|2024-W02,false,false,false,false,true,false,true|2024-W03,false,false,false,false,false,true,true"
    );
}

#[test]
fn datetime_local_step_uses_integer_milliseconds_even_far_from_the_base() {
    let mut p = Page::new("<!doctype html><body>");
    let got = p.eval(&format!(
        r#"(() => {{
            {MK}
            const out = [];
            for (const value of [
                '2024-01-15T10:00:01', '1970-01-01T10:00:01', '1960-01-01T10:00:01',
                '275760-09-12T10:00:01', '2024-01-15T10:00:00.001', '2024-01-15T10:00:02',
            ]) {{
                for (const attrs of [{{}}, {{value}}, {{min:'1950-01-01T10:00:00'}}]) {{
                    const i = mk('datetime-local', {{step:'2', ...attrs}}, value);
                    const mismatch = i.validity.stepMismatch;
                    i.stepUp();
                    out.push(mismatch + ':' + i.value);
                }}
            }}
            return out.join('|');
        }})()"#
    ));
    let mut expected = Vec::new();
    for date in ["2024-01-15", "1970-01-01", "1960-01-01", "275760-09-12"] {
        expected.push(format!("true:{date}T10:00:02"));
        expected.push(format!("false:{date}T10:00:03"));
        expected.push(format!("true:{date}T10:00:02"));
    }
    expected.extend([
        "true:2024-01-15T10:00:02".to_owned(),
        "false:2024-01-15T10:00:02.001".to_owned(),
        "true:2024-01-15T10:00:02".to_owned(),
    ]);
    expected.extend(vec!["false:2024-01-15T10:00:04".to_owned(); 3]);
    assert_eq!(got, expected.join("|"));
}

#[test]
fn temporal_keyboard_segments_match_chrome_ru_locale_order() {
    let mut p = Page::new(&format!(
        "<!doctype html><body><script>{MK}window.watch = function(i) {{ window.ev = []; i.addEventListener('input', () => ev.push('i:' + i.value)); i.addEventListener('change', () => ev.push('c:' + i.value)); }};</script></body>"
    ));

    // Date: day -> month -> year (Chrome ru-RU display order, probe_keyboard/probe_segments).
    p.eval("(() => { const i = mk('date', null, '2024-01-15'); i.id='d'; watch(i); i.focus(); })()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("document.getElementById('d').value"), "2024-01-16");
    assert_eq!(p.eval("ev.join(',')"), "i:2024-01-16,c:2024-01-16");
    p.press(Key::Down, 40);
    p.press(Key::Down, 40);
    assert_eq!(p.eval("document.getElementById('d').value"), "2024-01-14");
    p.eval("window.d = document.getElementById('d'); d.value = '2024-01-15'; ev.length = 0");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("d.value"), "2024-02-15");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("d.value"), "2025-02-15");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("d.value"), "2026-02-15");
    p.press(Key::Left, 37);
    p.press(Key::Down, 40);
    assert_eq!(p.eval("d.value"), "2026-01-15");

    // Typing digits into the active segment (day).
    p.eval("d.value = '2024-01-15'; d.blur(); d.focus(); ev.length = 0");
    p.type_char('3');
    assert_eq!(p.eval("d.value"), "2024-01-03");
    p.type_char('1');
    assert_eq!(p.eval("d.value"), "2024-01-31");
    p.eval("d.value = '2024-01-15'; d.blur(); d.focus()");
    p.type_char('9');
    assert_eq!(p.eval("d.value"), "2024-01-09");
    p.type_char('9');
    assert_eq!(p.eval("d.value"), "2024-09-09");

    // Day / month / year wrapping and invalid intermediate dates.
    p.eval("d.value = '2024-01-31'; d.blur(); d.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("d.value"), "2024-01-01");
    p.eval("d.value = '2024-04-30'; d.blur(); d.focus()");
    p.press(Key::Up, 38);
    assert_eq!(
        p.eval("JSON.stringify([d.value, d.validity.badInput, d.validity.valid])"),
        "[\"\",true,false]"
    );
    p.eval("d.value = '2024-01-01'; d.blur(); d.focus()");
    p.press(Key::Down, 40);
    assert_eq!(p.eval("d.value"), "2024-01-31");
    p.eval("d.value = '2024-12-31'; d.blur(); d.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("d.value"), "2024-01-31");
    p.eval("d.value = '275760-09-13'; d.blur(); d.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("d.value"), "0001-09-13");
    p.eval("d.value = '0001-01-01'; d.blur(); d.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.press(Key::Down, 40);
    assert_eq!(p.eval("d.value"), "275760-01-01");

    // Clearing a segment and typing a complete date from empty.
    p.eval("d.value = '2024-01-15'; d.blur(); d.focus(); ev.length = 0");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([d.value, d.validity.badInput, ev.join(',')])"),
        "[\"\",true,\"i:,c:\"]"
    );
    p.eval("window.e2 = mk('date'); e2.focus()");
    p.type_text("15012024");
    assert_eq!(
        p.eval("JSON.stringify([e2.value, e2.validity.badInput, e2.validity.valid])"),
        "[\"2024-01-15\",false,true]"
    );

    // Time segments: hour, minute, second (seconds present because step=1).
    p.eval("(() => { const i = mk('time', { step: '1' }, '10:20:30'); i.id='t'; watch(i); i.focus(); })()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("document.getElementById('t').value"), "11:20:30");
    p.eval("window.t = document.getElementById('t'); t.blur(); t.value = '10:20:30'; t.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t.value"), "10:21:30");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t.value"), "10:21:31");
    p.press(Key::Down, 40);
    assert_eq!(p.eval("t.value"), "10:21:30");
    p.eval("t.blur(); t.value = '10:20:30'; t.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.type_char('4');
    assert_eq!(p.eval("t.value"), "10:20:04");
    p.type_char('5');
    assert_eq!(p.eval("t.value"), "10:20:45");

    p.eval("window.t2 = mk('time', null, '10:00'); t2.id='t2'; t2.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t2.value"), "10:01");
    p.eval("t2.value = '23:59'; t2.blur(); t2.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t2.value"), "00:59");
    p.eval("t2.value = '00:00'; t2.blur(); t2.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Down, 40);
    assert_eq!(p.eval("t2.value"), "00:59");
    p.eval("window.t3 = mk('time'); t3.focus()");
    p.type_text("1030");
    assert_eq!(p.eval("t3.value"), "10:30");

    // datetime-local segments: day, month, year, hour, minute.
    p.eval("window.dt = mk('datetime-local', null, '2024-01-15T10:00'); dt.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("dt.value"), "2024-01-16T10:00");
    p.eval("dt.value = '2024-01-15T10:00'; dt.blur(); dt.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("dt.value"), "2024-02-15T10:00");
    p.eval("dt.value = '2024-01-15T10:00'; dt.blur(); dt.focus()");
    for _ in 0..4 {
        p.press(Key::Right, 39);
    }
    p.press(Key::Up, 38);
    assert_eq!(p.eval("dt.value"), "2024-01-15T10:01");

    // Month: month, year.
    p.eval("window.m = mk('month', null, '2024-01'); watch(m); m.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("m.value"), "2024-02");
    p.eval("m.value = '2024-01'; m.blur(); m.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("m.value"), "2025-01");
    p.eval("m.value = '2024-01'; m.blur(); m.focus(); ev.length = 0");
    p.type_char('1');
    assert_eq!(p.eval("m.value"), "2024-01");
    assert_eq!(p.eval("ev.join(',')"), "");
    p.type_char('2');
    assert_eq!(p.eval("m.value"), "2024-12");
    assert_eq!(p.eval("ev.join(',')"), "i:2024-12,c:2024-12");

    // Week: week, year.
    p.eval("window.w = mk('week', null, '2024-W01'); w.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("w.value"), "2024-W02");
    p.eval("w.value = '2024-W01'; w.blur(); w.focus()");
    p.press(Key::Down, 40);
    assert_eq!(p.eval("JSON.stringify([w.value, w.validity.badInput])"), "[\"\",true]");
    p.eval("w.value = '2020-W53'; w.blur(); w.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("w.value"), "2020-W01");
    p.eval("w.value = '2024-W52'; w.blur(); w.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("JSON.stringify([w.value, w.validity.badInput])"), "[\"\",true]");
    p.eval("w.value = '2024-W01'; w.blur(); w.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("w.value"), "2025-W01");
    p.eval("w.value = '2024-W01'; w.blur(); w.focus()");
    p.type_char('5');
    assert_eq!(p.eval("w.value"), "2024-W05");
    p.eval("w.value = '2024-W01'; w.blur(); w.focus()");
    p.type_char('5');
    p.type_char('3');
    assert_eq!(p.eval("JSON.stringify([w.value, w.validity.badInput])"), "[\"\",true]");
}

#[test]
fn number_decimal_separator_follows_ui_language() {
    let mut p = Page::new("<!doctype html><body></body>");
    p.eval("window.n = document.createElement('input'); n.type = 'number'; document.body.appendChild(n); window.log = []; n.addEventListener('input', () => log.push(n.value)); n.focus()");

    // Default UI language is English: '.' is the decimal separator, ',' is ignored.
    p.type_char('1');
    p.type_char(',');
    assert_eq!(p.eval("n.value"), "1");
    p.type_char('5');
    assert_eq!(p.eval("n.value"), "15");
    p.eval("n.value = ''; n.focus(); log.length = 0");
    p.type_char('1');
    p.type_char('.');
    assert_eq!(p.eval("n.value"), "1");
    assert_eq!(p.eval("log.join(',')"), "1,1");
    p.type_char('5');
    assert_eq!(p.eval("n.value"), "1.5");

    // Russian locale: ',' is accepted and normalized to '.', '.' is ignored
    // (Chrome 159 ru-RU probe_keyboard.txt: "1,5" -> 1.5, "1.2.3" -> 123).
    p.app
        .set_language(ferrum_browser::i18n::Language::Ru, &mut p.window);
    p.eval("n.value = ''; n.focus(); log.length = 0");
    p.type_char('1');
    p.type_char(',');
    assert_eq!(p.eval("n.value"), "1");
    p.type_char('5');
    assert_eq!(p.eval("n.value"), "1.5");
    assert_eq!(p.eval("log.join(',')"), "1,1,1.5");

    p.eval("n.value = ''; n.focus()");
    p.type_char('1');
    p.type_char('.');
    assert_eq!(p.eval("n.value"), "1");
    p.type_char('2');
    assert_eq!(p.eval("n.value"), "12");
}

#[test]
fn number_large_step_uses_decimal_serialization() {
    let mut p = Page::new("<!doctype html><body></body>");
    // Chrome 159 probe_edge.txt: stepUp on 1e20 yields "1e+20" through Blink
    // Decimal serialization, while valueAsNumber keeps ECMAScript toString.
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('step', '1e20'); document.body.appendChild(i); i.value = '0'; i.stepUp(); return i.value; })()"),
        "1e+20"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; document.body.appendChild(i); i.value = '1e20'; i.stepUp(); return i.value; })()"),
        "1e+20"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; document.body.appendChild(i); i.valueAsNumber = 1e20; return i.value; })()"),
        "100000000000000000000"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('step', '1e308'); document.body.appendChild(i); i.value = '1e308'; i.stepUp(); return i.value; })()"),
        "1e+308"
    );
    // Chrome 159 form-step-base-159-r1.out: value content attribute is the
    // step base, so the base-minus-step guard keeps large raw strings intact;
    // IDL assignment uses step base 0 and preserves 18-digit Decimal precision.
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('value', '1e20'); document.body.appendChild(i); i.stepUp(); return i.value; })()"),
        "1e20"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('min', '0'); i.setAttribute('value', '1e20'); document.body.appendChild(i); i.stepUp(); return i.value; })()"),
        "1e+20"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('max', '1e20'); i.setAttribute('value', '1e20'); document.body.appendChild(i); i.stepUp(); return i.value; })()"),
        "1e20"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('value', '1e17'); document.body.appendChild(i); i.stepUp(); return i.value; })()"),
        "100000000000000001"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('max', '1e17'); i.setAttribute('value', '1e17'); document.body.appendChild(i); i.stepUp(); return i.value; })()"),
        "1e+17"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; document.body.appendChild(i); i.value = '1e18'; i.stepUp(); return i.value; })()"),
        "1e+18"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('min', '0'); i.setAttribute('value', '1e18'); document.body.appendChild(i); i.stepUp(); return i.value; })()"),
        "1e+18"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; document.body.appendChild(i); i.value = '-1e20'; i.stepUp(); return i.value; })()"),
        "-1e+20"
    );
    assert_eq!(
        p.eval("(() => { const i = document.createElement('input'); i.type = 'number'; i.setAttribute('min', '0'); i.setAttribute('value', '-1e20'); document.body.appendChild(i); i.stepUp(); return i.value; })()"),
        "0"
    );
}

#[test]
fn time_seconds_arrow_uses_chrome_default_and_explicit_step() {
    let mut p = Page::new(&format!(
        "<!doctype html><body><script>{MK}</script></body>"
    ));
    // Chrome 159 probe_segments.txt: default 60s step snaps the seconds field
    // to 0; step=1 increments by one, step=0.5 formats milliseconds.
    p.eval("window.t1 = mk('time', null, '10:20:30'); t1.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t1.value"), "10:20:00");

    p.eval("window.t2 = mk('time', { step: '1' }, '10:20:30'); t2.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t2.value"), "10:20:31");
    p.press(Key::Down, 40);
    assert_eq!(p.eval("t2.value"), "10:20:30");

    p.eval("window.t3 = mk('time', { step: '0.5' }, '10:00'); t3.focus()");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t3.value"), "10:00:01.000");
}

#[test]
fn number_selection_caret_delete_and_beforeinput_match_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <script>
        window.log = [];
        window.fmt = value => value === null ? 'null' : JSON.stringify(value);
        window.watch = function (i) {
          i.addEventListener('beforeinput', e => log.push('b:' + e.inputType + ':' + fmt(e.data) + ':' + e.cancelable));
          i.addEventListener('input', e => log.push('i:' + e.inputType + ':' + fmt(e.data)));
          i.addEventListener('change', () => log.push('c:' + i.value));
        };
        </script>
        <input id="n" type="number" value="123">
        </body>"#,
    );
    p.eval("window.n = document.getElementById('n'); watch(n); n.focus()");
    // Chrome 159 codex199_159 / codex199b_159: JS focus on a parsed value puts
    // the caret at the start; typing inserts there.
    p.type_char('4');
    assert_eq!(p.eval("n.value"), "4123");
    assert_eq!(
        p.eval("log.join('|')"),
        r#"b:insertText:"4":true|i:insertText:"4""#
    );

    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.key(Key::Char('a'), 65, ctrl, None);
    p.type_char('4');
    assert_eq!(p.eval("n.value"), "4");
    assert_eq!(
        p.eval("log.join('|')"),
        r#"b:insertText:"4":true|i:insertText:"4""#
    );

    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.key(Key::Char('a'), 65, ctrl, None);
    p.press(Key::Backspace, 8);
    assert_eq!(p.eval("n.value"), "");
    assert_eq!(
        p.eval("log.join('|')"),
        "b:deleteContentBackward:null:true|i:deleteContentBackward:null"
    );

    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.key(Key::Char('a'), 65, ctrl, None);
    p.press(Key::Delete, 46);
    assert_eq!(p.eval("n.value"), "");
    assert_eq!(
        p.eval("log.join('|')"),
        "b:deleteContentForward:null:true|i:deleteContentForward:null"
    );

    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.press(Key::Home, 36);
    p.press(Key::Right, 39);
    p.type_char('4');
    p.type_char('5');
    assert_eq!(p.eval("n.value"), "14523");

    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.press(Key::Home, 36);
    p.press(Key::Right, 39);
    p.press(Key::Backspace, 8);
    assert_eq!(p.eval("n.value"), "23");
    p.type_char('4');
    assert_eq!(p.eval("n.value"), "423");

    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.press(Key::Home, 36);
    p.press(Key::Right, 39);
    p.press(Key::Delete, 46);
    assert_eq!(p.eval("n.value"), "13");
    assert_eq!(
        p.eval("log.join('|')"),
        "b:deleteContentForward:null:true|i:deleteContentForward:null"
    );
    p.type_char('4');
    assert_eq!(p.eval("n.value"), "143");

    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.press(Key::End, 35);
    p.eval("log.length = 0");
    p.press(Key::Delete, 46);
    assert_eq!(p.eval("n.value"), "123");
    assert_eq!(p.eval("log.join('|')"), "b:deleteContentForward:null:true");

    p.eval("n.value = '123'; n.focus(); log.length = 0");
    p.press(Key::Home, 36);
    p.eval("log.length = 0");
    p.press(Key::Backspace, 8);
    assert_eq!(p.eval("n.value"), "123");
    assert_eq!(
        p.eval("log.join('|')"),
        "b:deleteContentBackward:null:true"
    );

    // Canceling beforeinput rejects typing, deletion, selection replacement
    // and arrow stepping without firing input/change events.
    p.eval(
        "window.cancelBI = e => { log.push('cancel'); e.preventDefault(); }; n.addEventListener('beforeinput', cancelBI); n.value = '123'; n.focus(); log.length = 0",
    );
    p.type_char('4');
    assert_eq!(p.eval("n.value"), "123");
    assert_eq!(
        p.eval("log.join('|')"),
        r#"b:insertText:"4":true|cancel"#
    );
    p.eval("log.length = 0");
    p.press(Key::Backspace, 8);
    assert_eq!(p.eval("n.value"), "123");
    assert_eq!(
        p.eval("log.join('|')"),
        "b:deleteContentBackward:null:true|cancel"
    );
    p.eval("log.length = 0; n.value = '123'; n.focus();");
    p.press(Key::Home, 36);
    p.eval("log.length = 0");
    p.press(Key::Delete, 46);
    assert_eq!(p.eval("n.value"), "123");
    assert_eq!(
        p.eval("log.join('|')"),
        "b:deleteContentForward:null:true|cancel"
    );
    p.eval("log.length = 0; n.value = '123'; n.focus();");
    p.key(Key::Char('a'), 65, ctrl, None);
    p.type_char('4');
    assert_eq!(p.eval("n.value"), "123");
    assert_eq!(
        p.eval("log.join('|')"),
        r#"b:insertText:"4":true|cancel"#
    );
    p.eval("log.length = 0; n.value = '123'; n.focus();");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("n.value"), "123");
    assert_eq!(
        p.eval("log.join('|')"),
        r#"b:insertText:"124":true|cancel"#
    );

    p.eval("n.removeEventListener('beforeinput', cancelBI); n.value = '123'; n.focus(); log.length = 0");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("n.value"), "124");
    assert_eq!(p.eval("log[0]"), r#"b:insertText:"124":true"#);
}

#[test]
fn number_dirty_edit_buffers_and_type_changes_match_chrome_159() {
    let mut p = Page::new("<!doctype html><body></body>");
    p.eval(
        r#"window.mk = function (type, attrs) {
            const i = document.createElement('input');
            i.type = type;
            if (attrs) for (const k of Object.keys(attrs)) i.setAttribute(k, attrs[k]);
            document.body.appendChild(i);
            return i;
        }"#,
    );

    // chrome199_159 / chrome199b_159: unfinished `1e` buffer survives
    // defaultValue and value attribute synchronization while dirty.
    p.eval("window.i = mk('number'); i.focus()");
    p.type_char('1');
    p.type_char('e');
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.defaultValue, i.getAttribute('value')])"),
        r#"["",true,"",null]"#
    );
    p.eval("i.defaultValue = '42'");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.getAttribute('value'), i.defaultValue])"),
        r#"["",true,"42","42"]"#
    );
    p.eval("i.setAttribute('value', '7')");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.getAttribute('value'), i.defaultValue])"),
        r#"["",true,"7","7"]"#
    );
    p.type_char('3');
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput])"),
        r#"["1e3",false]"#
    );
    p.eval("i.removeAttribute('value')");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.getAttribute('value'), i.validity.badInput])"),
        r#"["1e3",null,false]"#
    );

    // Valid dirty value and a trailing decimal separator are preserved too.
    p.eval("window.i = mk('number'); i.focus()");
    p.type_char('5');
    p.type_char('.');
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput])"),
        r#"["5",false]"#
    );
    p.eval("i.defaultValue = '42'");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.getAttribute('value')])"),
        r#"["5",false,"42"]"#
    );
    p.type_char('3');
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput])"),
        r#"["5.3",false]"#
    );

    // Chrome 159 type changes expose the current IDL value to the new type.
    p.eval("window.i = mk('number'); i.focus()");
    p.type_char('5');
    p.type_char('e');
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput])"),
        r#"["",true]"#
    );
    p.eval("i.setAttribute('type', 'text')");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.type])"),
        r#"["",false,"text"]"#
    );

    p.eval("window.i = mk('number'); i.focus()");
    p.type_char('5');
    p.eval("i.setAttribute('type', 'text')");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.type])"),
        r#"["5",false,"text"]"#
    );

    p.eval("window.i = mk('number'); i.focus()");
    p.type_char('5');
    p.eval("i.setAttribute('type', 'date')");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.type])"),
        r#"["",false,"date"]"#
    );

    p.eval("window.i = mk('text', { value: 'abc' }); i.setAttribute('type', 'number')");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.type])"),
        r#"["",false,"number"]"#
    );
    p.eval("window.i = mk('text', { value: '5' }); i.setAttribute('type', 'number')");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.type])"),
        r#"["5",false,"number"]"#
    );
    p.eval("window.i = mk('number', { value: '1e' })");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput, i.getAttribute('value')])"),
        r#"["",false,"1e"]"#
    );
    p.eval("window.i = mk('number'); i.focus()");
    p.type_char('1');
    p.type_char('e');
    p.eval("i.value = '42'");
    assert_eq!(
        p.eval("JSON.stringify([i.value, i.validity.badInput])"),
        r#"["42",false]"#
    );
}

#[test]
fn time_wrapped_range_validity_matches_chrome_159() {
    let mut p = Page::new("<!doctype html><body></body>");
    let got = p.eval(
        r#"(() => {
            const f = (attrs, val) => {
                const i = document.createElement('input');
                i.type = 'time';
                for (const k of Object.keys(attrs)) i.setAttribute(k, attrs[k]);
                document.body.appendChild(i);
                i.value = val;
                const v = i.validity;
                const out = [i.value, v.valid, v.rangeUnderflow, v.rangeOverflow, v.stepMismatch, i.checkValidity()].join(',');
                i.remove();
                return out;
            };
            const out = [];
            for (const val of ['23:00', '23:30', '00:00', '00:30', '01:00']) out.push(f({ min: '23:00', max: '01:00' }, val));
            for (const val of ['01:01', '22:59', '12:00']) out.push(f({ min: '23:00', max: '01:00' }, val));
            out.push(f({ min: '23:00', max: '01:00' }, ''));
            out.push(f({ min: '23:00', max: '01:00', step: '1800' }, '23:30'));
            out.push(f({ min: '23:00', max: '01:00', step: '1800' }, '00:30'));
            out.push(f({ min: '23:00', max: '01:00', step: '1800' }, '00:15'));
            out.push(f({ min: '01:00', max: '23:00' }, '00:30'));
            out.push(f({ min: '01:00', max: '23:00' }, '23:30'));
            out.push(f({ min: '10:00', max: '09:00' }, '09:30'));
            out.push(f({ min: '10:00', max: '09:00' }, '10:30'));
            return out.join('|');
        })()"#,
    );
    let expected = [
        "23:00,true,false,false,false,true",
        "23:30,true,false,false,false,true",
        "00:00,true,false,false,false,true",
        "00:30,true,false,false,false,true",
        "01:00,true,false,false,false,true",
        "01:01,false,true,true,false,false",
        "22:59,false,true,true,false,false",
        "12:00,false,true,true,false,false",
        ",true,false,false,false,true",
        "23:30,true,false,false,false,true",
        "00:30,true,false,false,false,true",
        "00:15,false,false,false,true,false",
        "00:30,false,true,false,false,false",
        "23:30,false,false,true,false,false",
        "09:30,false,true,true,false,false",
        "10:30,true,false,false,false,true",
    ];
    assert_eq!(got, expected.join("|"));
    let form = p.eval(
        r#"(() => {
            const f = document.createElement('form');
            const i = document.createElement('input');
            i.type = 'time';
            i.setAttribute('min', '23:00');
            i.setAttribute('max', '01:00');
            i.value = '23:30';
            f.appendChild(i);
            document.body.appendChild(f);
            return JSON.stringify([i.validity.valid, i.checkValidity(), f.checkValidity()]);
        })()"#,
    );
    assert_eq!(form, "[true,true,true]");
}

#[test]
fn temporal_clearing_all_segments_clears_bad_input() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <input id="d" type="date" value="2024-01-15">
        <input id="t" type="time" value="12:30">
        <input id="e" type="date">
        </body>"#,
    );
    p.eval(
        r#"window.log = [];
        window.watch = function (i) {
          i.addEventListener('input', () => log.push('i:' + i.value));
          i.addEventListener('change', () => log.push('c:' + i.value));
        };
        window.d = document.getElementById('d');
        window.t = document.getElementById('t');
        window.e = document.getElementById('e');
        watch(d); watch(t); watch(e);"#,
    );

    // Chrome 159 codex199_159: deleting every date segment clears badInput
    // only after the last populated segment is removed.
    p.eval("log.length = 0; d.focus()");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([d.value, d.validity.badInput, d.validity.valid, log.join(',')])"),
        r#"["",true,false,"i:,c:"]"#
    );
    p.press(Key::Right, 39);
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([d.value, d.validity.badInput, d.validity.valid, log.join(',')])"),
        r#"["",true,false,"i:,c:"]"#
    );
    p.press(Key::Right, 39);
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([d.value, d.validity.badInput, d.validity.valid, log.join(',')])"),
        r#"["",false,true,"i:,c:"]"#
    );

    p.eval("log.length = 0; t.focus()");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([t.value, t.validity.badInput, t.validity.valid, log.join(',')])"),
        r#"["",true,false,"i:,c:"]"#
    );
    p.press(Key::Right, 39);
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([t.value, t.validity.badInput, t.validity.valid, log.join(',')])"),
        r#"["",false,true,"i:,c:"]"#
    );

    p.eval("log.length = 0; e.focus()");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([e.value, e.validity.badInput, e.validity.valid, log.join(',')])"),
        r#"["",false,true,""]"#
    );
    p.press(Key::Delete, 46);
    assert_eq!(
        p.eval("JSON.stringify([e.value, e.validity.badInput, e.validity.valid, log.join(',')])"),
        r#"["",false,true,""]"#
    );
    // Chrome 159 codex199d_159: empty ArrowUp sets badInput, a following
    // clear (Backspace/Delete) clears it again without firing events.
    p.press(Key::Up, 38);
    assert_eq!(
        p.eval("JSON.stringify([e.value, e.validity.badInput, e.validity.valid, log.join(',')])"),
        r#"["",true,false,""]"#
    );
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([e.value, e.validity.badInput, e.validity.valid, log.join(',')])"),
        r#"["",false,true,""]"#
    );

    p.eval(
        "window.q = document.createElement('input'); q.type = 'date'; document.body.appendChild(q); log.length = 0; q.focus()",
    );
    p.type_char('1');
    assert_eq!(
        p.eval("JSON.stringify([q.value, q.validity.badInput, log.join(',')])"),
        r#"["",true,""]"#
    );
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([q.value, q.validity.badInput, log.join(',')])"),
        r#"["",false,""]"#
    );
}

#[test]
fn temporal_partial_segments_paint_and_active_segment_moves() {
    let mut p = Page::new(
        r#"<!doctype html><style>
        html,body{margin:0;background:#fff}
        input{display:block;box-sizing:border-box;width:280px;height:32px;border:0;
          outline:0;padding:4px;background:#fff;color:#000;font:16px/24px monospace}
        </style><body>
        <input id="v" type="date" value="2024-01-15">
        <input id="e" type="date">
        </body>"#,
    );
    p.settle();
    let rect_v = {
        let tab = p.app.cur_tab();
        let doc = tab.doc().unwrap();
        let id = doc.get_element_by_id("v").unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&id]
    };
    let rect_e = {
        let tab = p.app.cur_tab();
        let doc = tab.doc().unwrap();
        let id = doc.get_element_by_id("e").unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&id]
    };
    let snapshot = |p: &Page, rect: ferrum_layout::Rect| -> Vec<u32> {
        let vp = p.app.chrome_layout.webpage_viewport;
        let width = p.app.painter.width as usize;
        let mut out = Vec::with_capacity(rect.width as usize * rect.height as usize);
        for y in 0..rect.height as usize {
            let row = ((rect.y + vp.y) as usize + y) * width;
            for x in 0..rect.width as usize {
                let col = (rect.x + vp.x) as usize + x;
                out.push(p.app.painter.pixels[row + col] & 0x00ff_ffff);
            }
        }
        out
    };
    let ink = |pixels: &[u32]| pixels.iter().filter(|&&pixel| pixel != 0x00ff_ffff).count();

    // Chrome 159 paints the date mask/segments even while IDL value is empty.
    p.eval("v.focus()");
    p.app.render_and_present(&mut p.window);
    let valid = snapshot(&p, rect_v);
    assert!(ink(&valid) > 100, "focused date value must paint: {}", ink(&valid));

    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([v.value, v.validity.badInput])"),
        r#"["",true]"#
    );
    p.app.render_and_present(&mut p.window);
    let partial = snapshot(&p, rect_v);
    assert!(
        ink(&partial) > 100,
        "deleting one segment must keep the remaining date painted: {}",
        ink(&partial)
    );

    p.eval("e.focus()");
    p.app.render_and_present(&mut p.window);
    let empty_focused = snapshot(&p, rect_e);
    assert!(
        ink(&empty_focused) > 100,
        "focused empty date must show the mask and active segment: {}",
        ink(&empty_focused)
    );
    p.type_char('1');
    assert_eq!(
        p.eval("JSON.stringify([e.value, e.validity.badInput])"),
        r#"["",true]"#
    );
    p.app.render_and_present(&mut p.window);
    let typed = snapshot(&p, rect_e);
    assert!(
        ink(&typed) > 100,
        "partially typed date must paint retained segments: {}",
        ink(&typed)
    );
    p.press(Key::Right, 39);
    p.app.render_and_present(&mut p.window);
    let moved = snapshot(&p, rect_e);
    let moved_pixels = typed
        .iter()
        .zip(&moved)
        .filter(|(left, right)| left != right)
        .count();
    assert!(
        moved_pixels > 20,
        "active segment highlight must move with ArrowRight: {moved_pixels}"
    );
}

#[test]
fn temporal_partial_default_sync_and_number_clone_match_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <input id="a" type="date">
        <input id="b" type="date" value="2024-01-15">
        <input id="c" type="date">
        <input id="n" type="number">
        <input id="dot" type="number">
        </body>"#,
    );

    // Chrome 159 codex510_159: typing only `1` into an empty date leaves
    // valueDirty false, so defaultValue replaces it; deleting a segment of a
    // complete value sets valueDirty and survives defaultValue.
    p.eval("a.focus()");
    p.type_char('1');
    assert_eq!(
        p.eval("JSON.stringify([a.value, a.validity.badInput])"),
        r#"["",true]"#
    );
    p.eval("a.defaultValue = '2024-01-15'");
    assert_eq!(
        p.eval("JSON.stringify([a.value, a.validity.badInput, a.getAttribute('value')])"),
        r#"["2024-01-15",false,"2024-01-15"]"#
    );

    p.eval("b.focus()");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("JSON.stringify([b.value, b.validity.badInput])"),
        r#"["",true]"#
    );
    p.eval("b.defaultValue = '2025-02-16'");
    assert_eq!(
        p.eval("JSON.stringify([b.value, b.validity.badInput, b.getAttribute('value')])"),
        r#"["",true,"2025-02-16"]"#
    );

    p.eval("c.focus()");
    p.type_text("15012024");
    assert_eq!(
        p.eval("JSON.stringify([c.value, c.validity.badInput])"),
        r#"["2024-01-15",false]"#
    );
    p.eval("c.defaultValue = '2025-02-16'");
    assert_eq!(
        p.eval("JSON.stringify([c.value, c.validity.badInput, c.getAttribute('value')])"),
        r#"["2024-01-15",false,"2025-02-16"]"#
    );

    // Chrome 159 cloneNode copies the exposed value, not the raw edit buffer.
    p.eval("n.focus()");
    p.type_char('1');
    p.type_char('e');
    assert_eq!(
        p.eval("JSON.stringify([n.value, n.validity.badInput])"),
        r#"["",true]"#
    );
    assert_eq!(
        p.eval(
            "(() => { const c = n.cloneNode(false); document.body.appendChild(c); return JSON.stringify([c.value, c.validity.badInput, c.defaultValue]); })()"
        ),
        r#"["",false,""]"#
    );
    p.eval("dot.focus()");
    p.type_char('5');
    p.type_char('.');
    assert_eq!(
        p.eval("JSON.stringify([dot.value, dot.validity.badInput])"),
        r#"["5",false]"#
    );
    assert_eq!(
        p.eval(
            "(() => { const c = dot.cloneNode(false); document.body.appendChild(c); return JSON.stringify([c.value, c.validity.badInput]); })()"
        ),
        r#"["5",false]"#
    );
}

#[test]
fn number_clipboard_cut_recomputes_bad_input() {
    let mut p = Page::new("<!doctype html><body></body>");
    let _writes = install_clipboard_peer(&mut p);
    p.eval(
        r#"window.n = document.createElement('input');
        n.type = 'number';
        document.body.appendChild(n);
        window.log = [];
        n.addEventListener('cut', () => log.push('cut'));
        n.addEventListener('beforeinput', e => log.push('b:' + e.inputType));
        n.addEventListener('input', e => log.push('i:' + e.inputType));
        n.focus();"#,
    );
    p.type_char('1');
    p.type_char('e');
    assert_eq!(
        p.eval("JSON.stringify([n.value, n.validity.badInput])"),
        r#"["",true]"#
    );
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    p.eval("log.length = 0");
    p.key(Key::Char('a'), 65, ctrl, None);
    p.key(Key::Char('x'), 88, ctrl, None);
    // Chrome 159 codex510_159: Ctrl+A Ctrl+X on `1e` leaves empty valid input.
    assert_eq!(
        p.eval("JSON.stringify([n.value, n.validity.badInput, n.validity.valid, log.join(',')])"),
        r#"["",false,true,"cut,b:deleteByCut,i:deleteByCut"]"#
    );
}

#[test]
fn in_heap_iframe_keyboard_matches_main_document_model() {
    let (base, srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        // Keep the iframe parser-inserted and blank so connect_initial_blank_iframes
        // creates an in-heap realm; assigning srcdoc from script then navigates that
        // realm instead of falling back to a host-managed child Tab.
        let html = r#"<!doctype html><body style="margin:0">
        <iframe id="f" style="display:block;width:420px;height:220px;border:0"></iframe>
        <script>
          document.getElementById('f').srcdoc = `<!doctype html><body>
          <input id=n type=number value=5>
          <input id=d type=date value=2024-01-15>
          <input id=t type=time value=10:20:30>
          <script>
            window.log=[];
            window.bi=[];
            window.cancelBI=false;
            for (const id of ['n','d','t']) {
              const i=document.getElementById(id);
              i.addEventListener('input',()=>log.push(id+':i:'+i.value));
              i.addEventListener('change',()=>log.push(id+':c:'+i.value));
            }
            document.getElementById('n').addEventListener('beforeinput', e => {
              bi.push(e.inputType);
              if (cancelBI) e.preventDefault();
            });
          <\/script></body>`;
        </script>
        </body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });
    let mut p = Page::open(&base);
    p.settle();
    srv.join().unwrap();
    p.settle();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline
        && p.eval("!!(document.getElementById('f').contentDocument && document.getElementById('f').contentDocument.getElementById('n') && document.getElementById('f').contentWindow && document.getElementById('f').contentWindow.log)")
            != "true"
    {
        p.app.tick(&mut p.window);
        std::thread::sleep(Duration::from_millis(2));
    }

    // number: arrows change value and fire input+change through the mirror path.
    p.eval("document.getElementById('f').contentDocument.getElementById('n').focus()");
    p.press(Key::Up, 38);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "6"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.log.join(',')"),
        "n:i:6,n:c:6"
    );
    p.press(Key::Down, 40);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "5"
    );
    // number typing and Backspace go through the shared char model.
    p.eval("(() => { const n = document.getElementById('f').contentDocument.getElementById('n'); n.value = ''; n.focus(); })()");
    p.type_text("1e3");
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "1e3"
    );
    p.eval("(() => { const n = document.getElementById('f').contentDocument.getElementById('n'); n.value = ''; n.focus(); })()");
    p.type_text("12");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "1"
    );

    // date: segment arrows and typing inside the in-heap iframe.
    p.eval("document.getElementById('f').contentDocument.getElementById('d').focus()");
    p.press(Key::Up, 38);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('d').value"),
        "2024-01-16"
    );
    p.type_char('3');
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('d').value"),
        "2024-01-03"
    );

    // time: default step seconds field arrow (same as main document).
    p.eval("document.getElementById('f').contentDocument.getElementById('t').focus()");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.press(Key::Up, 38);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('t').value"),
        "10:20:00"
    );

    // Mirrored number path preserves cancelable beforeinput and forward Delete.
    p.eval("(() => { const d=document.getElementById('f').contentDocument; const w=document.getElementById('f').contentWindow; const n=d.getElementById('n'); w.bi.length=0; w.log.length=0; w.cancelBI=true; n.value=''; n.focus(); })()");
    p.type_char('4');
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        ""
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.bi.join(',')"),
        "insertText"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.log.join(',')"),
        ""
    );
    p.eval("document.getElementById('f').contentWindow.cancelBI = false");
    p.type_char('4');
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "4"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.log.join(',')"),
        "n:i:4"
    );
    p.eval("(() => { const d=document.getElementById('f').contentDocument; const w=document.getElementById('f').contentWindow; const n=d.getElementById('n'); w.bi.length=0; w.log.length=0; w.cancelBI=true; n.value='12'; n.focus(); })()");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "12"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.bi.join(',')"),
        "deleteContentBackward"
    );
    p.eval("document.getElementById('f').contentWindow.cancelBI = false");
    p.press(Key::Backspace, 8);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "1"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.log.join(',')"),
        "n:i:1"
    );
    p.eval("(() => { const d=document.getElementById('f').contentDocument; const w=document.getElementById('f').contentWindow; const n=d.getElementById('n'); w.bi.length=0; w.log.length=0; n.value='12'; n.focus(); })()");
    p.press(Key::Home, 36);
    p.press(Key::Right, 39);
    p.press(Key::Delete, 46);
    assert_eq!(
        p.eval("document.getElementById('f').contentDocument.getElementById('n').value"),
        "1"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.log.join(',')"),
        "n:i:1"
    );
    assert_eq!(
        p.eval("document.getElementById('f').contentWindow.bi.join(',')"),
        "deleteContentForward"
    );
}

#[test]
fn temporal_partial_second_digit_repaints_and_pointer_click_selects_segment() {
    let mut p = Page::new(
        r#"<!doctype html><style>
        html,body{margin:0;background:#fff}
        input{display:block;box-sizing:border-box;width:280px;height:32px;border:0;
          outline:0;padding:4px;background:#fff;color:#000;font:16px/24px monospace}
        </style><body>
        <input id="e" type="date">
        <input id="d" type="date" value="2024-01-15">
        </body>"#,
    );
    p.settle();

    let rect_e = {
        let tab = p.app.cur_tab();
        let doc = tab.doc().unwrap();
        let id = doc.get_element_by_id("e").unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&id]
    };
    let rect_d = {
        let tab = p.app.cur_tab();
        let doc = tab.doc().unwrap();
        let id = doc.get_element_by_id("d").unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&id]
    };
    let snapshot = |p: &Page, rect: ferrum_layout::Rect| -> Vec<u32> {
        let vp = p.app.chrome_layout.webpage_viewport;
        let width = p.app.painter.width as usize;
        let mut out = Vec::with_capacity(rect.width as usize * rect.height as usize);
        for y in 0..rect.height as usize {
            let row = ((rect.y + vp.y) as usize + y) * width;
            for x in 0..rect.width as usize {
                let col = (rect.x + vp.x) as usize + x;
                out.push(p.app.painter.pixels[row + col] & 0x00ff_ffff);
            }
        }
        out
    };

    // Typing '1' then '2' into empty date input must visibly repaint the second digit.
    p.eval("document.getElementById('e').focus()");
    p.type_char('1');
    p.settle();
    let after_first = snapshot(&p, rect_e);
    p.type_char('2');
    p.settle();
    let after_second = snapshot(&p, rect_e);
    assert_ne!(after_first, after_second, "second digit must repaint date display");
    assert_eq!(p.eval("document.getElementById('e').value"), "");
    assert_eq!(p.eval("document.getElementById('e').validity.badInput"), "true");

    // Clicking the year part ("2024") of "2024-01-15" and pressing Up increments the year.
    let vp = p.app.chrome_layout.webpage_viewport;
    let x = vp.x + rect_d.x + 12.0;
    let y = vp.y + rect_d.y + rect_d.height * 0.5;
    let modifiers = Modifiers::default();
    let button = ferrum_platform::MouseButton::Left;
    for ev in [
        WindowEvent::MouseMove { x, y, modifiers },
        WindowEvent::MouseDown { x, y, button, modifiers },
        WindowEvent::MouseUp { x, y, button, modifiers },
    ] {
        p.app.handle_event(ev, &mut p.window);
    }
    p.app.tick(&mut p.window);
    p.press(Key::Up, 38);
    assert_eq!(p.eval("document.getElementById('d').value"), "2025-01-15");
}

#[test]
fn number_step_mismatch_above_2p24_and_temporal_milliseconds_match_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><body>
        <form id="f"><input id="n" type="number" min="0" value="16777216.5"></form>
        <input id="n_ok" type="number" min="0" value="16777216">
        <input id="n_52" type="number" min="0" value="4503599627370496.5">
        <input id="t1" type="time" step="0.001" value="12:34:56.123">
        <input id="t2" type="time" step="0.1" value="12:34:56.123">
        <input id="dt" type="datetime-local" step="0.001" value="2024-01-15T12:34:56.123">
        </body>"#,
    );
    assert_eq!(
        p.eval("JSON.stringify([n.validity.stepMismatch, n.matches(':invalid'), f.matches(':invalid'), n.checkValidity(), n_ok.validity.stepMismatch, n_52.validity.stepMismatch])"),
        "[true,true,true,false,false,true]"
    );

    p.eval("t1.focus()");
    for _ in 0..3 {
        p.press(Key::Right, 39);
    }
    p.press(Key::Up, 38);
    assert_eq!(p.eval("JSON.stringify([t1.value, t1.validity.badInput])"), r#"["12:34:56.124",false]"#);
    p.press(Key::Backspace, 8);
    assert_eq!(p.eval("JSON.stringify([t1.value, t1.validity.badInput])"), r#"["12:34:56",false]"#);
    p.type_text("456");
    assert_eq!(p.eval("JSON.stringify([t1.value, t1.validity.badInput])"), r#"["12:34:56.456",false]"#);

    p.eval("t2.focus()");
    for _ in 0..3 {
        p.press(Key::Right, 39);
    }
    p.press(Key::Up, 38);
    assert_eq!(p.eval("t2.value"), "12:34:56.223");
    p.press(Key::Down, 40);
    assert_eq!(p.eval("t2.value"), "12:34:56.123");

    p.eval("dt.focus()");
    for _ in 0..6 {
        p.press(Key::Right, 39);
    }
    p.press(Key::Up, 38);
    assert_eq!(p.eval("dt.value"), "2024-01-15T12:34:56.124");
    p.press(Key::Backspace, 8);
    assert_eq!(p.eval("dt.value"), "2024-01-15T12:34:56");
    p.type_text("007");
    assert_eq!(p.eval("dt.value"), "2024-01-15T12:34:56.007");
}

#[test]
fn codex_r4_number_decimal_alignment_temporal_precision_large_steps_and_cut_match_chrome_159() {
    let mut p = Page::new(
        r#"<!doctype html><style>
        html,body{margin:0;background:#fff}
        input{display:block;box-sizing:border-box;width:280px;height:32px;border:0;
          outline:0;padding:4px;background:#fff;color:#000;font:16px/24px monospace}
        </style><body>
        <input id="n" type="number" value="12e3">
        <input id="a1" type="number" min="0" step="1.000000000000000000" value="1">
        <input id="a2" type="number" min="0" step="1e18" value="1000000000000000000">
        <input id="a3" type="number" min="0" step="1000000000000000000" value="1e18">
        <input id="a4" type="number" min="0" step="1.00000000000000000" value="100000000000000000">
        <input id="l1" type="datetime-local" step="10000000000">
        <input id="l2" type="datetime-local" step="10000000000">
        <input id="l3" type="datetime-local" step="8640000000000">
        <input id="l4" type="datetime-local" step="1e20">
        <input id="tp" type="time" step="0.001" value="12:34">
        <input id="dc" type="date" value="2024-01-15">
        </body>"#,
    );
    let _writes = install_clipboard_peer(&mut p);
    p.settle();

    // 1. Inserting '.' before an existing exponent succeeds; after 'e' fails.
    p.eval("n.focus()");
    p.press(Key::Home, 36);
    p.press(Key::Right, 39);
    p.type_char('.');
    assert_eq!(
        p.eval("JSON.stringify([n.value, n.validity.badInput])"),
        r#"["1.2e3",false]"#
    );
    p.press(Key::End, 35);
    p.type_char('.');
    assert_eq!(
        p.eval("JSON.stringify([n.value, n.validity.badInput])"),
        r#"["1.2e3",false]"#
    );

    // 2. Decimal operand alignment preserves units even when exponents differ by 18.
    let aligned = p.eval(
        r#"(() => {
          const run = el => {
            el.stepUp(); const up = el.value;
            el.stepDown(); const down = el.value;
            return [up, down];
          };
          return JSON.stringify([run(a1), run(a2), run(a3), run(a4)]);
        })()"#,
    );
    assert_eq!(
        aligned,
        r#"[["2","1"],["2e+18","1e+18"],["2e+18","1e+18"],["100000000000000001","100000000000000000"]]"#
    );

    // 3. Large representable datetime-local steps are preserved; oversized steps snap to base.
    let large = p.eval(
        r#"(() => {
          const out = [];
          l1.value = '1970-01-01T00:00'; l1.stepUp(); out.push(l1.value);
          l1.value = '1970-01-01T00:00'; l1.stepDown(); out.push(l1.value);
          l2.value = '2000-01-01T00:00';
          out.push(l2.validity.stepMismatch, l2.matches(':invalid'));
          l2.stepUp(); out.push(l2.value);
          l2.value = '2000-01-01T00:00'; l2.stepDown(); out.push(l2.value);
          l3.value = '1970-01-01T00:00'; l3.stepUp(); out.push(l3.value);
          l4.value = '1970-01-01T00:00'; l4.stepUp(); out.push(l4.value);
          return JSON.stringify(out);
        })()"#,
    );
    assert_eq!(
        large,
        r#"["2286-11-20T17:46:40","1653-02-10T06:13:20",true,true,"2286-11-20T17:46:40","1970-01-01T00:00","275760-09-13T00:00","1970-01-01T00:00"]"#
    );

    let snapshot = |p: &Page, id_name: &str| -> Vec<u32> {
        let rect = {
            let tab = p.app.cur_tab();
            let doc = tab.doc().unwrap();
            let id = doc.get_element_by_id(id_name).unwrap();
            tab.layout.as_ref().unwrap().node_bounds[&id]
        };
        let vp = p.app.chrome_layout.webpage_viewport;
        let width = p.app.painter.width as usize;
        let mut out = Vec::with_capacity(rect.width as usize * rect.height as usize);
        for y in 0..rect.height as usize {
            let row = ((rect.y + vp.y) as usize + y) * width;
            for x in 0..rect.width as usize {
                let col = (rect.x + vp.x) as usize + x;
                out.push(p.app.painter.pixels[row + col] & 0x00ff_ffff);
            }
        }
        out
    };

    // 4. Absent precision segments render and highlight when navigated.
    p.eval("tp.focus()");
    p.settle();
    let after_hour = snapshot(&p, "tp");
    p.press(Key::Right, 39);
    p.press(Key::Right, 39);
    p.settle();
    let after_sec = snapshot(&p, "tp");
    assert_ne!(after_hour, after_sec, "seconds segment must highlight");
    p.press(Key::Right, 39);
    p.settle();
    let after_ms = snapshot(&p, "tp");
    assert_ne!(after_sec, after_ms, "milliseconds segment must highlight");
    p.type_char('5');
    assert_eq!(
        p.eval("JSON.stringify([tp.value, tp.validity.badInput])"),
        r#"["12:34:00.005",false]"#
    );

    // 5. Native Ctrl+A / Ctrl+X clears temporal segment state so Up does not resurrect it.
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    p.eval("dc.focus()");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("dc.value"), "2024-01-16");
    p.settle();
    let before_cut = snapshot(&p, "dc");
    p.key(Key::Char('a'), 65, ctrl, None);
    p.key(Key::Char('x'), 88, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([dc.value, dc.validity.badInput])"),
        r#"["",false]"#
    );
    p.settle();
    let after_cut = snapshot(&p, "dc");
    assert_ne!(before_cut, after_cut, "cut date must repaint");
    p.press(Key::Up, 38);
    assert_eq!(p.eval("dc.value"), "");
}

#[test]
fn codex_r6_number_word_delete_and_temporal_min_precision_match_chrome_159() {
    let (base, srv) = server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        let html = r#"<!doctype html><body>
        <input id="n" type="number" value="123">
        <input id="t_s" type="time" min="00:00:30">
        <input id="t_ms" type="time" min="00:00:00.500">
        <input id="t_any" type="time" min="00:00:30" step="any">
        <input id="t_def" type="time" value="12:34:30">
        <input id="dt_s" type="datetime-local" min="2020-01-01T00:00:30">
        <input id="dt_ms" type="datetime-local" min="2020-01-01T00:00:00.500">
        <iframe id="f" style="display:block;width:420px;height:120px;border:0"></iframe>
        <script>
          window.log = [];
          window.bi = [];
          window.cancelBI = false;
          n.addEventListener('beforeinput', e => {
            bi.push([e.inputType, e.cancelable]);
            if (cancelBI) e.preventDefault();
          });
          n.addEventListener('input', e => log.push([e.inputType, n.value]));
          document.getElementById('f').srcdoc = `<!doctype html><body>
          <input id="n" type="number" value="123">
          <script>
            window.log=[];
            window.bi=[];
            window.cancelBI=false;
            const el = document.getElementById('n');
            el.addEventListener('beforeinput', e => {
              window.bi.push(e.inputType);
              if (window.cancelBI) e.preventDefault();
            });
            el.addEventListener('input', e => window.log.push([e.inputType, el.value]));
          <\/script></body>`;
        </script>
        </body>"#;
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html)
    });
    let mut p = Page::open(&base);
    p.settle();
    srv.join().unwrap();
    p.settle();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline
        && p.eval("!!(document.getElementById('f').contentDocument && document.getElementById('f').contentDocument.getElementById('n') && document.getElementById('f').contentWindow && document.getElementById('f').contentWindow.log)")
            != "true"
    {
        p.app.tick(&mut p.window);
        std::thread::sleep(Duration::from_millis(2));
    }
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };

    // 1. Main document number input: Ctrl+Backspace / Ctrl+Delete delete words and report word inputType.
    p.eval("n.focus()");
    p.press(Key::End, 35);
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([n.value, n.validity.badInput, bi, log])"),
        r#"["",false,[["deleteWordBackward",true]],[["deleteWordBackward",""]]]"#
    );

    p.eval("bi.length=0; log.length=0; n.value='12.34'; n.focus();");
    p.press(Key::End, 35);
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([n.value, bi, log])"),
        r#"["",[["deleteWordBackward",true]],[["deleteWordBackward",""]]]"#
    );

    p.eval("bi.length=0; log.length=0; n.value='12.34'; n.focus();");
    p.press(Key::End, 35);
    p.press(Key::Left, 37);
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(p.eval("n.value"), "4");

    p.eval("bi.length=0; log.length=0; n.value='12.34'; n.focus();");
    p.press(Key::Home, 36);
    p.press(Key::Right, 39);
    p.key(Key::Delete, 46, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([n.value, bi, log])"),
        r#"["1",[["deleteWordForward",true]],[["deleteWordForward","1"]]]"#
    );

    p.eval("bi.length=0; log.length=0; n.value='12345'; n.focus();");
    p.press(Key::Home, 36);
    p.key(Key::Delete, 46, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([n.value, bi, log])"),
        r#"["",[["deleteWordForward",true]],[["deleteWordForward",""]]]"#
    );

    p.eval("bi.length=0; log.length=0; n.value='-123e4'; n.focus();");
    p.press(Key::Home, 36);
    p.key(Key::Delete, 46, ctrl, None);
    assert_eq!(p.eval("n.value"), "123e4");

    p.eval("bi.length=0; log.length=0; n.value='-123e4'; n.focus();");
    p.press(Key::End, 35);
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([n.value, n.validity.badInput])"),
        r#"["",true]"#
    );

    // Non-empty selection is removed directly even with Ctrl held.
    p.eval("bi.length=0; log.length=0; n.value='123'; n.focus();");
    p.press(Key::End, 35);
    p.key(Key::Left, 37, shift, None);
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(p.eval("n.value"), "12");

    // Cancelable beforeinput prevents word deletion.
    p.eval("bi.length=0; log.length=0; cancelBI=true; n.value='123'; n.focus();");
    p.press(Key::End, 35);
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([n.value, bi, log])"),
        r#"["123",[["deleteWordBackward",true]],[]]"#
    );

    // 2. Mirrored iframe number input preserves word-wise deletion and cancelable beforeinput.
    p.eval("(() => { const w=f.contentWindow, d=f.contentDocument; w.bi.length=0; w.log.length=0; w.cancelBI=true; d.getElementById('n').value='123'; d.getElementById('n').focus(); })()");
    p.press(Key::End, 35);
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([f.contentDocument.getElementById('n').value, f.contentWindow.bi])"),
        r#"["123",["deleteWordBackward"]]"#
    );
    p.eval("f.contentWindow.cancelBI=false");
    p.key(Key::Backspace, 8, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([f.contentDocument.getElementById('n').value, f.contentWindow.log])"),
        r#"["",[["deleteWordBackward",""]]]"#
    );
    p.eval("(() => { const w=f.contentWindow, d=f.contentDocument; w.bi.length=0; w.log.length=0; d.getElementById('n').value='12345'; d.getElementById('n').focus(); })()");
    p.press(Key::Home, 36);
    p.key(Key::Delete, 46, ctrl, None);
    assert_eq!(
        p.eval("JSON.stringify([f.contentDocument.getElementById('n').value, f.contentWindow.bi, f.contentWindow.log])"),
        r#"["",["deleteWordForward"],[["deleteWordForward",""]]]"#
    );

    // 3. Temporal `min` precision enables seconds / milliseconds segments on empty inputs.
    p.eval("t_s.focus()");
    p.type_text("123430");
    assert_eq!(
        p.eval("JSON.stringify([t_s.value, t_s.validity.stepMismatch, t_s.validity.badInput])"),
        r#"["12:34:30",false,false]"#
    );

    p.eval("t_ms.focus()");
    p.type_text("123400500");
    assert_eq!(
        p.eval("JSON.stringify([t_ms.value, t_ms.validity.stepMismatch, t_ms.validity.badInput])"),
        r#"["12:34:00.500",false,false]"#
    );

    p.eval("t_any.focus()");
    p.type_text("123430");
    assert_eq!(
        p.eval("JSON.stringify([t_any.value, t_any.validity.stepMismatch])"),
        r#"["12:34:30",false]"#
    );

    // Cleared value attribute does not enable seconds (matches Chrome 159 width 74px),
    // while stepMismatch still checks against the value attribute step base.
    p.eval("t_def.value=''; t_def.focus()");
    p.type_text("1234");
    p.press(Key::Right, 39);
    p.type_text("30");
    assert_eq!(
        p.eval("JSON.stringify([t_def.value, t_def.validity.stepMismatch])"),
        r#"["12:30",true]"#
    );

    p.eval("dt_s.focus()");
    p.type_text("01022020");
    p.press(Key::Right, 39);
    p.type_text("123430");
    assert_eq!(
        p.eval("JSON.stringify([dt_s.value, dt_s.validity.stepMismatch, dt_s.validity.badInput])"),
        r#"["2020-02-01T12:34:30",false,false]"#
    );

    p.eval("dt_ms.focus()");
    p.type_text("01022020");
    p.press(Key::Right, 39);
    p.type_text("123400500");
    assert_eq!(
        p.eval("JSON.stringify([dt_ms.value, dt_ms.validity.stepMismatch, dt_ms.validity.badInput])"),
        r#"["2020-02-01T12:34:00.5",false,false]"#
    );
}
