//! Chrome 159 (159.0.8154.113) measurements for `<output>`, `<progress>` and
//! `<meter>`: IDL/forms, UA styles, intrinsic sizes, `:indeterminate` and
//! native painting. Probes live in
//! `target/agent-tools/chrome-compare/output-progress-meter/`.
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
        self.app.render_and_present(&mut self.window);
    }

    fn eval(&mut self, expression: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = js.eval_script(expression).unwrap();
        let result = js.val_to_string(&value);
        self.app.tick(&mut self.window);
        result
    }

    fn vp(&self) -> ferrum_layout::Rect {
        self.app.chrome_layout.webpage_viewport
    }

    fn elem_rect(&self, id: &str) -> ferrum_layout::Rect {
        let tab = self.app.cur_tab();
        let nid = tab.doc().unwrap().get_element_by_id(id).unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&nid]
    }

    fn pixel_rgb(&self, screen_x: f32, screen_y: f32) -> (u8, u8, u8) {
        let pw = self.app.painter.width as usize;
        let px = screen_x.round() as usize;
        let py = screen_y.round() as usize;
        let v = self.app.painter.pixels[py * pw + px];
        (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
    }
}

#[test]
fn output_progress_meter_idl_forms_labels_and_computed_styles() {
    let mut p = Page::new(
        r#"<!doctype html><html><head><style>
          progress:indeterminate { color: rgb(1, 2, 3); }
          progress { color: rgb(4, 5, 6); }
          #fs10 { font-size: 10px; }
          #mfs20 { font-size: 20px; }
        </style></head><body style="margin:0">
        <label id="outer" for="so">outer</label>
        <form id="f">
          <output id="o" name="out" for="a b">hello</output>
          <label id="lo" for="o">L</label>
          <progress id="pi"></progress>
          <label id="lp" for="pi">P</label>
          <meter id="m" value="0.5" low="0.25" high="0.75" optimum="0.5"></meter>
          <label id="lm" for="m">M</label>
          <input id="inp" name="inp" value="orig">
        </form>
        <progress id="pdef"></progress>
        <meter id="mdef"></meter>
        <progress id="fs10"></progress>
        <meter id="mfs20"></meter>
        <progress id="size" value="0.5" style="width:200px;height:20px"></progress>
        <meter id="msize" value="0.5" style="width:200px;height:20px"></meter>
        <progress id="hp" style="display:none"></progress>
        <meter id="hm" style="display:none"></meter>
        <div id="host"></div>
        </body></html>"#,
    );
    p.eval(r#"(function(){
window.results = {};
const f = document.getElementById('f'), o = document.getElementById('o');
const out = [];
out.push([o.value, o.defaultValue, o.type, o.form === f,
  o.htmlFor instanceof DOMTokenList, String(o.htmlFor), o.htmlFor.length,
  Array.from(o.labels).map(l => l.id).join('+')].join(','));
o.value = 'X';
out.push([o.value, o.defaultValue, o.textContent].join(','));
o.defaultValue = 'D';
out.push([o.value, o.defaultValue, o.textContent].join(','));
f.reset();
out.push([o.value, o.defaultValue, o.textContent].join(','));
o.appendChild(document.createTextNode('Y'));
out.push([o.value, o.defaultValue, o.textContent].join(','));
out.push(Array.from(new FormData(f).entries()).map(e => e.join('=')).join('&'));
o.htmlFor.add('c');
out.push([o.getAttribute('for'), String(o.htmlFor), o.htmlFor.contains('c')].join(','));
results.out = out.join('|');

const pg = [];
function mk(h) { const d = document.createElement('div'); d.innerHTML = h; document.body.appendChild(d); return d.firstElementChild; }
function pp(e) { return [e.value, e.max, e.position, e.matches(':indeterminate')].join(','); }
pg.push(pp(mk('<progress></progress>')));
pg.push(pp(mk('<progress value="-1"></progress>')));
pg.push(pp(mk('<progress value="5"></progress>')));
pg.push(pp(mk('<progress max="0" value="0.5"></progress>')));
pg.push(pp(mk('<progress max="10" value="5"></progress>')));
pg.push(pp(mk('<progress max="0.5" value="0.5"></progress>')));
const pv = mk('<progress></progress>');
pv.value = -1; pg.push([pv.value, pv.getAttribute('value'), pv.position].join(','));
pv.max = 0; pg.push([pv.max, String(pv.getAttribute('max'))].join(','));
pv.max = 5; pg.push([pv.max, pv.getAttribute('max')].join(','));
try { pv.value = NaN; pg.push('noerr'); } catch (e) { pg.push(e.name + ':' + e.message); }
results.progress = pg.join('|');

const mt = [];
function mmm(e) { return [e.value, e.min, e.max, e.low, e.high, e.optimum].join(','); }
const md = mk('<meter></meter>');
mt.push([md.value, md.min, md.max, md.low, md.high, md.optimum,
  'form' in md, 'position' in md].join(','));
mt.push(mmm(mk('<meter min="2" max="1" value="5"></meter>')));
mt.push(mmm(mk('<meter low="0.8" high="0.2" value="0.5"></meter>')));
mt.push(mmm(mk('<meter optimum="5" value="0.5"></meter>')));
const mv = mk('<meter></meter>');
mv.value = 0.8; mv.min = 0.2; mv.max = 0.6;
mt.push([mv.value, mv.min, mv.max, mv.getAttribute('value')].join(','));
try { mv.min = NaN; mt.push('noerr'); } catch (e) { mt.push(e.name + ':' + e.message); }
results.meter = mt.join('|');

// :indeterminate restyles when the value attribute changes.
const pi = document.getElementById('pi');
const ind = [];
ind.push(getComputedStyle(pi).color);
pi.setAttribute('value', '0.5');
ind.push(getComputedStyle(pi).color + '/' + pi.matches(':indeterminate'));
pi.removeAttribute('value');
ind.push(getComputedStyle(pi).color + '/' + pi.matches(':indeterminate'));
results.indeterminate = ind.join('|');

// Labels resolve inside the element's own tree only.
const sr = document.getElementById('host').attachShadow({ mode: 'open' });
sr.innerHTML = '<output id="so">x</output><label id="sl" for="so">s</label>' +
  '<progress id="sp"></progress><label id="spl" for="sp">p</label>';
results.shadowLabels = ['so', 'sp'].map(id =>
  Array.from(sr.getElementById(id).labels).map(l => l.id).join('+')).join(',') +
  '|' + (Array.from(sr.getElementById('so').labels)[0].id === 'sl');
results.lightLabels = Array.from(mk('<output>z</output>').labels).length;

const cs = id => {
  const e = document.getElementById(id), s = getComputedStyle(e), r = e.getBoundingClientRect();
  return [s.display, s.width, s.height, s.appearance, s.boxSizing,
    s.backgroundColor, r.width.toFixed(2), r.height.toFixed(2)].join(',');
};
results.csOutput = [getComputedStyle(o).display, getComputedStyle(o).appearance,
  getComputedStyle(o).boxSizing].join(',');
results.csPdef = cs('pdef');
results.csMdef = cs('mdef');
results.csFs10 = cs('fs10');
results.csMfs20 = cs('mfs20');
results.csSize = cs('size');
results.csMsize = cs('msize');
const csHidden = id => {
  const s = getComputedStyle(document.getElementById(id));
  return [s.width, s.height, s.display].join(',');
};
results.csHiddenP = csHidden('hp');
results.csHiddenM = csHidden('hm');
    })(); 0"#);

    assert_eq!(
        p.eval("results.out"),
        "hello,hello,output,true,true,a b,2,lo|X,hello,X|X,D,X|D,D,D|DY,DY,DY|inp=orig|a b c,a b c,true"
    );
    assert_eq!(
        p.eval("results.progress"),
        "0,1,-1,true|0,1,0,false|1,1,1,false|0.5,1,0.5,false|5,10,0.5,false|0.5,0.5,1,false|\
0,0,0|1,null|5,5|TypeError:Failed to set the 'value' property on 'HTMLProgressElement': The provided double value is non-finite."
    );
    assert_eq!(
        p.eval("results.meter"),
        "0,0,1,0,1,0.5,false,false|2,2,2,2,2,2|0.5,0,1,0.8,0.8,0.5|0.5,0,1,0,1,1|0.6,0.2,0.6,0.8|\
TypeError:Failed to set the 'min' property on 'HTMLMeterElement': The provided double value is non-finite."
    );
    assert_eq!(
        p.eval("results.indeterminate"),
        "rgb(1, 2, 3)|rgb(4, 5, 6)/false|rgb(1, 2, 3)/true"
    );
    assert_eq!(p.eval("results.shadowLabels"), "sl,spl|true");
    assert_eq!(p.eval("results.lightLabels"), "0");

    // Chrome 159 getComputedStyle/rect measurements (probe_styles.out.txt,
    // probe_extra.out.txt, probe_misc2.out.txt).
    assert_eq!(p.eval("results.csOutput"), "inline,none,content-box");
    assert_eq!(
        p.eval("results.csPdef"),
        "inline-block,160px,16px,auto,border-box,rgba(0, 0, 0, 0),160.00,16.00"
    );
    assert_eq!(
        p.eval("results.csMdef"),
        "inline-block,80px,16px,auto,border-box,rgba(0, 0, 0, 0),80.00,16.00"
    );
    assert_eq!(
        p.eval("results.csFs10"),
        "inline-block,100px,10px,auto,border-box,rgba(0, 0, 0, 0),100.00,10.00"
    );
    assert_eq!(
        p.eval("results.csMfs20"),
        "inline-block,100px,20px,auto,border-box,rgba(0, 0, 0, 0),100.00,20.00"
    );
    assert_eq!(
        p.eval("results.csSize"),
        "inline-block,200px,20px,auto,border-box,rgba(0, 0, 0, 0),200.00,20.00"
    );
    assert_eq!(
        p.eval("results.csMsize"),
        "inline-block,200px,20px,auto,border-box,rgba(0, 0, 0, 0),200.00,20.00"
    );
    // Chrome 159 (probe_misc2.out.txt): display:none keeps the em-based
    // intrinsic sizes (10em×1em and 5em×1em).
    assert_eq!(p.eval("results.csHiddenP"), "160px,16px,none");
    assert_eq!(p.eval("results.csHiddenM"), "80px,16px,none");
}

#[test]
fn progress_and_meter_paint_light_dark_rtl_and_meter_regions() {
    let p = Page::new(
        r#"<!doctype html><html><head><style>
        #ppseudo::-webkit-progress-bar { background: rgb(11, 12, 13); }
        #ppseudo::-webkit-progress-value { background: rgb(14, 15, 16); }
        #pauto::-webkit-progress-bar { background: rgb(1, 2, 3); }
        #pauto::-webkit-progress-value { background: rgb(4, 5, 6); }
        #mps::-webkit-meter-bar { background: rgb(7, 8, 9); }
        #mps::-webkit-meter-optimum-value { background: rgb(10, 11, 12); }
        </style></head><body style="margin:0;background:#ffffff">
        <progress id="p50" value="0.5" style="position:absolute;left:20px;top:20px;width:200px;height:20px"></progress>
        <progress id="prtl" value="0.25" style="position:absolute;left:20px;top:60px;width:200px;height:16px;direction:rtl"></progress>
        <progress id="pind" style="position:absolute;left:20px;top:100px;width:200px;height:20px"></progress>
        <progress id="pacc" value="0.5" style="position:absolute;left:20px;top:140px;width:200px;height:20px;accent-color:rgb(255,0,0)"></progress>
        <progress id="pnone" value="0.5" style="position:absolute;left:300px;top:120px;width:200px;height:20px;appearance:none"></progress>
        <progress id="ppseudo" value="0.5" style="position:absolute;left:300px;top:160px;width:200px;height:20px;appearance:none"></progress>
        <progress id="pauto" value="0.5" style="position:absolute;left:300px;top:200px;width:200px;height:20px"></progress>
        <meter id="m50" min="0" max="1" low="0.25" high="0.75" optimum="0.5" value="0.5"
               style="position:absolute;left:20px;top:180px;width:200px;height:20px"></meter>
        <meter id="myel" min="0" max="1" low="0.25" high="0.75" optimum="0.5" value="0.2"
               style="position:absolute;left:20px;top:220px;width:200px;height:20px"></meter>
        <meter id="mred" min="0" max="1" low="0.25" high="0.75" optimum="0.9" value="0.2"
               style="position:absolute;left:20px;top:260px;width:200px;height:20px"></meter>
        <meter id="mgreen" min="0" max="1" low="0.25" high="0.75" optimum="0.9" value="0.9"
               style="position:absolute;left:20px;top:300px;width:200px;height:20px"></meter>
        <meter id="mrtl" value="0.25" style="position:absolute;left:20px;top:340px;width:200px;height:16px;direction:rtl"></meter>
        <meter id="macc" value="0.5" style="position:absolute;left:20px;top:380px;width:200px;height:20px;accent-color:rgb(255,0,0)"></meter>
        <meter id="mnone" min="0" max="1" low="0.25" high="0.75" optimum="0.5" value="0.5"
               style="position:absolute;left:20px;top:420px;width:200px;height:20px;appearance:none"></meter>
        <meter id="mps" min="0" max="1" low="0.25" high="0.75" optimum="0.5" value="0.5"
               style="position:absolute;left:20px;top:460px;width:200px;height:20px"></meter>
        <div style="color-scheme:dark">
          <progress id="dp50" value="0.5" style="position:absolute;left:300px;top:20px;width:200px;height:20px"></progress>
          <meter id="dm50" min="0" max="1" low="0.25" high="0.75" optimum="0.5" value="0.5"
                 style="position:absolute;left:300px;top:60px;width:200px;height:20px"></meter>
        </div>
        </body></html>"#,
    );

    let at = |p: &Page, id: &str, dx: f32, dy: f32| -> (u8, u8, u8) {
        let vp = p.vp();
        let r = p.elem_rect(id);
        p.pixel_rgb(vp.x + r.x + dx, vp.y + r.y + dy)
    };

    // Light progress 200x20, 50%: Chrome 159 measured #0075ff fill and
    // #efefef track inside a 10px-high centered pill (probe_render.out.txt).
    assert_eq!(at(&p, "p50", 50.0, 10.0), (0, 117, 255));
    assert_eq!(at(&p, "p50", 150.0, 10.0), (239, 239, 239));
    assert_eq!(at(&p, "p50", 50.0, 8.0), (0, 117, 255), "fill inside centered bar");
    assert_eq!(at(&p, "p50", 50.0, 2.0), (255, 255, 255), "outside centered half-height bar");

    // RTL anchors the fill on the right (probe_render.out.txt light-prtl).
    assert_eq!(at(&p, "prtl", 175.0, 8.0), (0, 117, 255));
    assert_eq!(at(&p, "prtl", 100.0, 8.0), (239, 239, 239));

    // Indeterminate: Chrome 159 sweeps a 20%-wide capsule between the pill
    // edges (probe_extra.out.txt frames: 32px inside a 160px track). The
    // wall-clock phase varies, so measure the segment width/track around it.
    {
        let vp = p.vp();
        let r = p.elem_rect("pind");
        let cy = vp.y + r.y + r.height * 0.5;
        let mut blue = 0usize;
        let mut track = 0usize;
        for dx in 0..r.width.round() as i32 {
            match p.pixel_rgb(vp.x + r.x + dx as f32, cy) {
                (0, 117, 255) => blue += 1,
                (239, 239, 239) => track += 1,
                _ => {}
            }
        }
        assert!(
            (34..=46).contains(&blue),
            "expected ~20% indeterminate capsule, got {blue} blue pixels"
        );
        assert!(
            track >= 140,
            "track must surround the moving segment, got {track} track pixels"
        );
    }

    // accent-color overrides only the progress fill.
    assert_eq!(at(&p, "pacc", 50.0, 10.0), (255, 0, 0));
    assert_eq!(at(&p, "pacc", 150.0, 10.0), (239, 239, 239));

    // Chrome 159 fallback and ::-webkit-progress-* (probe_render.out.txt):
    // appearance:none paints square green/gray full-height bars and applies
    // pseudo backgrounds; appearance:auto ignores progress pseudo rules.
    assert_eq!(at(&p, "pnone", 50.0, 2.0), (0, 128, 0));
    assert_eq!(at(&p, "pnone", 150.0, 10.0), (128, 128, 128));
    assert_eq!(at(&p, "pnone", 50.0, 17.0), (0, 128, 0));
    assert_eq!(at(&p, "ppseudo", 50.0, 10.0), (14, 15, 16));
    assert_eq!(at(&p, "ppseudo", 150.0, 10.0), (11, 12, 13));
    assert_eq!(at(&p, "pauto", 50.0, 10.0), (0, 117, 255));
    assert_eq!(at(&p, "pauto", 150.0, 10.0), (239, 239, 239));

    // Meter palette and regions (probe_render.out.txt / probe_misc.py).
    assert_eq!(at(&p, "m50", 50.0, 10.0), (16, 124, 16));
    assert_eq!(at(&p, "m50", 150.0, 10.0), (239, 239, 239));
    assert_eq!(at(&p, "myel", 20.0, 10.0), (255, 185, 0));
    assert_eq!(at(&p, "mred", 20.0, 10.0), (216, 59, 1));
    assert_eq!(at(&p, "mgreen", 20.0, 10.0), (16, 124, 16));
    // RTL meter fill starts from the right edge.
    assert_eq!(at(&p, "mrtl", 175.0, 8.0), (16, 124, 16));
    assert_eq!(at(&p, "mrtl", 100.0, 8.0), (239, 239, 239));
    // accent-color does not affect meter.
    assert_eq!(at(&p, "macc", 50.0, 10.0), (16, 124, 16));
    // Meter appearance:none fallback: square half-height gradients sampled
    // from probe_render.out.txt (top/middle/bottom rows; track rows).
    assert_eq!(at(&p, "mnone", 10.0, 5.0), (179, 225, 132));
    assert_eq!(at(&p, "mnone", 10.0, 10.0), (119, 170, 51));
    assert_eq!(at(&p, "mnone", 10.0, 14.0), (164, 215, 111));
    assert_eq!(at(&p, "mnone", 150.0, 5.0), (225, 225, 225));
    assert_eq!(at(&p, "mnone", 150.0, 10.0), (204, 204, 204));
    // Meter ::-webkit-meter-* backgrounds apply even with appearance:auto.
    assert_eq!(at(&p, "mps", 50.0, 10.0), (10, 11, 12));
    assert_eq!(at(&p, "mps", 150.0, 10.0), (7, 8, 9));

    // Dark color-scheme palette: progress #99c8ff/#3b3b3b, meter #74b374/#3b3b3b.
    assert_eq!(at(&p, "dp50", 50.0, 10.0), (153, 200, 255));
    assert_eq!(at(&p, "dp50", 150.0, 10.0), (59, 59, 59));
    assert_eq!(at(&p, "dm50", 50.0, 10.0), (116, 179, 116));
    assert_eq!(at(&p, "dm50", 150.0, 10.0), (59, 59, 59));
}

#[test]
fn codex_p2_hidden_pseudos_meter_defaults_and_width_intrinsics_match_chrome_159() {
    // Chrome 159 (probe_codex7.py, probe_codex7.out.txt): explicitly hidden
    // ::-webkit-progress-*/meter-* pseudos suppress the default part, a
    // missing/invalid meter value defaults to 0 before clamping, and a
    // width-only override keeps the 1em height.
    let p = Page::new(
        r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#fff;}
        #pvalop::-webkit-progress-value{opacity:0}
        #pvaldn::-webkit-progress-value{display:none}
        #pvalvis::-webkit-progress-value{visibility:hidden}
        #pbarop::-webkit-progress-bar{opacity:0}
        #pbardn::-webkit-progress-bar{display:none}
        #mvalop::-webkit-meter-optimum-value{opacity:0}
        #mvaldn::-webkit-meter-optimum-value{display:none}
        #mvalvis::-webkit-meter-optimum-value{visibility:hidden}
        #mbarop::-webkit-meter-bar{opacity:0}
        #mbardn::-webkit-meter-bar{display:none}
        #mauto_valop::-webkit-meter-optimum-value{opacity:0}
        #mauto_valdn::-webkit-meter-optimum-value{display:none}
        #mauto_barop::-webkit-meter-bar{opacity:0}
        #mauto_bardn::-webkit-meter-bar{display:none}
        </style></head><body>
        <progress id="pvalop" value="0.5" style="position:absolute;left:20px;top:20px;width:200px;height:20px;appearance:none"></progress>
        <progress id="pvaldn" value="0.5" style="position:absolute;left:240px;top:20px;width:200px;height:20px;appearance:none"></progress>
        <progress id="pvalvis" value="0.5" style="position:absolute;left:460px;top:20px;width:200px;height:20px;appearance:none"></progress>
        <progress id="pbarop" value="0.5" style="position:absolute;left:680px;top:20px;width:200px;height:20px;appearance:none"></progress>
        <progress id="pbardn" value="0.5" style="position:absolute;left:20px;top:50px;width:200px;height:20px;appearance:none"></progress>
        <meter id="mvalop" value="0.5" style="position:absolute;left:240px;top:50px;width:200px;height:20px;appearance:none"></meter>
        <meter id="mvaldn" value="0.5" style="position:absolute;left:460px;top:50px;width:200px;height:20px;appearance:none"></meter>
        <meter id="mvalvis" value="0.5" style="position:absolute;left:680px;top:50px;width:200px;height:20px;appearance:none"></meter>
        <meter id="mbarop" value="0.5" style="position:absolute;left:20px;top:80px;width:200px;height:20px;appearance:none"></meter>
        <meter id="mbardn" value="0.5" style="position:absolute;left:240px;top:80px;width:200px;height:20px;appearance:none"></meter>
        <meter id="mauto_valop" value="0.5" style="position:absolute;left:460px;top:80px;width:200px;height:20px"></meter>
        <meter id="mauto_valdn" value="0.5" style="position:absolute;left:680px;top:80px;width:200px;height:20px"></meter>
        <meter id="mauto_barop" value="0.5" style="position:absolute;left:20px;top:110px;width:200px;height:20px"></meter>
        <meter id="mauto_bardn" value="0.5" style="position:absolute;left:240px;top:110px;width:200px;height:20px"></meter>
        <meter id="mv1" min="-1" max="1" style="position:absolute;left:460px;top:110px;width:200px;height:20px"></meter>
        <meter id="mv2" min="-1" max="1" value="invalid" style="position:absolute;left:680px;top:110px;width:200px;height:20px"></meter>
        <meter id="mv3" min="0.5" max="2" style="position:absolute;left:20px;top:140px;width:200px;height:20px"></meter>
        <meter id="mv4" min="0.5" max="2" value="abc" style="position:absolute;left:240px;top:140px;width:200px;height:20px"></meter>
        <progress id="pwwidth" style="position:absolute;left:20px;top:180px;font-size:10px;width:200px"></progress>
        <meter id="mwwidth" style="position:absolute;left:240px;top:180px;font-size:10px;width:200px"></meter>
        <progress id="pwborder" style="position:absolute;left:20px;top:210px;font-size:10px;width:200px;padding:4px;border:2px solid red"></progress>
        <meter id="mwborder" style="position:absolute;left:240px;top:210px;font-size:10px;width:200px;padding:4px;border:2px solid red"></meter>
        </body></html>"#,
    );
    let at = |p: &Page, id: &str, dx: f32, dy: f32| -> (u8, u8, u8) {
        let vp = p.vp();
        let r = p.elem_rect(id);
        p.pixel_rgb(vp.x + r.x + dx, vp.y + r.y + dy)
    };

    for id in ["pvalop", "pvaldn", "pvalvis"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (128, 128, 128), "{id} hides value fill");
        assert_eq!(at(&p, id, 150.0, 10.0), (128, 128, 128), "{id} keeps bar");
    }
    for id in ["pbarop", "pbardn"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (255, 255, 255), "{id} hides bar and value");
        assert_eq!(at(&p, id, 150.0, 10.0), (255, 255, 255), "{id} hides track");
    }
    for id in ["mvalop", "mvaldn", "mvalvis"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (204, 204, 204), "{id} hides value fill");
        assert_eq!(at(&p, id, 150.0, 10.0), (204, 204, 204), "{id} keeps track");
    }
    for id in ["mbarop", "mbardn"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (255, 255, 255), "{id} hides bar and value");
        assert_eq!(at(&p, id, 150.0, 10.0), (255, 255, 255), "{id} hides track");
    }
    for id in ["mauto_valop", "mauto_valdn"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (239, 239, 239), "{id} hides native fill");
        assert_eq!(at(&p, id, 150.0, 10.0), (239, 239, 239), "{id} keeps native track");
    }
    for id in ["mauto_barop", "mauto_bardn"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (255, 255, 255), "{id} hides native bar and value");
        assert_eq!(at(&p, id, 150.0, 10.0), (255, 255, 255), "{id} hides native track");
    }
    for id in ["mv1", "mv2"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (16, 124, 16), "{id} defaults to 0 -> half-filled");
        assert_eq!(at(&p, id, 150.0, 10.0), (239, 239, 239), "{id} half track");
    }
    for id in ["mv3", "mv4"] {
        assert_eq!(at(&p, id, 50.0, 10.0), (239, 239, 239), "{id} clamped to min -> empty");
        assert_eq!(at(&p, id, 150.0, 10.0), (239, 239, 239), "{id} track");
    }

    let pw = p.elem_rect("pwwidth");
    assert_eq!((pw.width, pw.height), (200.0, 10.0));
    let mw = p.elem_rect("mwwidth");
    assert_eq!((mw.width, mw.height), (200.0, 10.0));
    let pwb = p.elem_rect("pwborder");
    assert_eq!((pwb.width, pwb.height), (200.0, 12.0));
    let mwb = p.elem_rect("mwborder");
    assert_eq!((mwb.width, mwb.height), (200.0, 12.0));
}

#[test]
fn codex_p2_idl_labels_clone_and_coercion_match_chrome_159() {
    // Chrome 159 (probe_codex7.py, probe_codex7.out.txt).
    let mut p = Page::new(
        r#"<!doctype html><body>
        <label id="l1"><input id="i1"><output id="o1">x</output></label>
        <label id="l2"><input id="i2"><output id="o2">x</output><input id="i3"></label>
        <label id="l3"><output id="o3">x</output><input id="i4"></label>
        <label id="l4" for="dup">d</label><output id="dup" class="dup1"></output><output id="dup" class="dup2"></output>
        <label id="l5" for="notlab">n</label><div id="notlab"></div><output id="notlab" class="nl2"></output>
        <label id="l6" for="o1">explicit</label>
        <label id="l7"><span><output id="o7"></output></span></label>
        <label id="l8"><span><meter id="m8"></meter></span><progress id="p8"></progress></label>
        <label id="l9" FOR="o1">upper</label>
        <label id="l10" for=""><output id="o10"></output></label>
        <label id="l11"><input id="i11" type="hidden"><output id="o11">y</output></label>
        </body>"#,
    );
    assert_eq!(
        p.eval(
            r#"(function(){
              var r=[];
              function ids(e){return Array.from(e.labels).map(function(l){return l.id}).join('+');}
              var q=function(s){return document.querySelectorAll(s)[0];};
              r.push([ids(document.getElementById('o1')),ids(document.getElementById('o2')),
                ids(document.getElementById('o3')),ids(q('.dup1')),ids(q('.dup2')),
                ids(q('.nl2')),ids(document.getElementById('o7')),
                ids(document.getElementById('o11')),ids(document.getElementById('o10')),
                ids(document.getElementById('p8')),ids(document.getElementById('m8'))].join(','));
              function mkOut(){var d=document.createElement('output');document.body.appendChild(d);return d;}
              function st(e){return [e.value,e.defaultValue,e.textContent].join('/');}
              var a=mkOut(); a.textContent='A'; a.value='B';
              r.push(st(a)+';'+st(a.cloneNode(true))+';'+st(a.cloneNode(false)));
              var b=mkOut(); b.textContent='A'; b.value='B'; b.defaultValue='D';
              r.push(st(b)+';'+st(b.cloneNode(true))+';'+st(b.cloneNode(false)));
              var pg=document.createElement('progress'), m=document.createElement('meter');
              document.body.appendChild(pg); document.body.appendChild(m);
              function set(o,k,v){try{o[k]=v;return 'ok:'+o[k];}catch(e){return e.name+':'+e.message;}}
              r.push([set(pg,'value',new Number(0.5)),
                set(pg,'value',{valueOf:function(){return 0.25;}}),
                set(pg,'value',{toString:function(){return '0.3';}}),
                set(pg,'value',{valueOf:function(){throw new RangeError('boom');}}),
                set(m,'value',new Number(0.5)),
                set(m,'low',{valueOf:function(){return 0.2;}})].join(','));
              function mkM(h){var d=document.createElement('div');d.innerHTML=h;document.body.appendChild(d);return d.firstElementChild;}
              function mv(e){return [e.value,e.min,e.max,e.low,e.high,e.optimum].join(',');}
              r.push([mv(mkM('<meter min="-1" max="1"></meter>')),
                mv(mkM('<meter min="-1" max="1" value="invalid"></meter>')),
                mv(mkM('<meter min="0.5" max="2"></meter>'))].join(';'));
              return r.join('|');
            })()"#
        ),
        "l6+l9,,l3,l4,,,l7,l11,,,l8|B/A/B;B/B/B;//|B/D/B;B/B/B;//|\
ok:0.5,ok:0.25,ok:0.3,RangeError:boom,ok:0.5,ok:0.2|\
0,-1,1,-1,1,0;0,-1,1,-1,1,0;0.5,0.5,2,0.5,2,1.25"
    );
}

#[test]
fn codex_r2_pseudo_image_resource_and_appearance_match_chrome_159() {
    // Chrome 159 (probe_codex8_159.py): authored appearance values survive for
    // existing form controls (default auto, inline none), and a pseudo-element
    // background-image URL is discovered/loaded by resource collection.
    let html = r#"<!doctype html><html><head><style>
      #pimg { position:absolute; left:20px; top:20px; width:200px; height:20px; appearance:none; }
      #pimg::-webkit-progress-bar { background: rgb(10, 20, 30); }
      #pimg::-webkit-progress-value { background-image: url('data:image/png;base64,PNGB64'); background-repeat: no-repeat; background-size: 100% 100%; }
    </style></head><body style="margin:0;background:#ffffff">
    <div id="plain"></div><input id="in_def"><input id="in_none" style="appearance:none">
    <button id="bt_def">x</button><button id="bt_none" style="appearance:none">x</button>
    <select id="se_def"><option>x</option></select><textarea id="ta_def"></textarea>
    <progress id="pr_def" value="0.5"></progress>
    <progress id="pr_none" value="0.5" style="appearance:none"></progress>
    <meter id="me_def" value="0.5"></meter>
    <meter id="me_none" value="0.5" style="appearance:none"></meter>
    <output id="ou_def">x</output>
    <progress id="pimg" value="0.5"></progress>
    </body></html>"#.replace(
        "PNGB64",
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgOMEAAAGUAMlBGJ3rAAAAAElFTkSuQmCC",
    );
    let mut p = Page::new(&html);
    assert_eq!(
        p.eval(
            r#"(function(){
              var r=[];
              for (var id of ['plain','in_def','in_none','bt_def','bt_none','se_def','ta_def','pr_def','pr_none','me_def','me_none','ou_def'])
                r.push(getComputedStyle(document.getElementById(id)).appearance);
              return r.join(',');
            })()"#
        ),
        "none,auto,none,auto,none,auto,auto,auto,none,auto,none,none"
    );
    // Chrome 159 paints the authored pseudo background-image inside the fill;
    // the solid 1x1 green PNG must be discovered and loaded by tab resources.
    p.load();
    let at = |p: &Page, id: &str, dx: f32, dy: f32| -> (u8, u8, u8) {
        let vp = p.vp();
        let r = p.elem_rect(id);
        p.pixel_rgb(vp.x + r.x + dx, vp.y + r.y + dy)
    };
    assert_eq!(at(&p, "pimg", 20.0, 10.0), (0, 200, 0));
    assert_eq!(at(&p, "pimg", 150.0, 10.0), (10, 20, 30));
}

#[test]
fn codex_r2_live_iframe_control_writes_forward_to_child() {
    // A parent writing output/progress/meter properties through the live
    // document mirror must update the owning child runtime.
    let mut rt = ferrum_js::JsRuntime::new(
        ferrum_html::parse_html("<!doctype html><iframe id='f'></iframe>"),
        ferrum_net::Url::parse("https://example.test/page.html").unwrap(),
        ferrum_net::HttpClient::new(),
    );
    rt.connect_initial_blank_iframes();
    let value = rt
        .eval_script(
            r#"(function(){
              var f=document.getElementById('f'), d=f.contentDocument;
              d.open();
              d.write('<!doctype html><body><output id="o">A</output><progress id="p" value="0.2"></progress><meter id="m" value="0.2"></meter></body>');
              d.close();
              var o=d.getElementById('o'), pr=d.getElementById('p'), me=d.getElementById('m');
              o.value='B'; o.defaultValue='C';
              pr.value=0.7; pr.max=2; me.value=0.73; me.min=0.1; me.low=0.2;
              return [o.value,o.defaultValue,o.textContent,pr.value,pr.max,me.value,me.min,me.low].join(',');
            })()"#,
        )
        .unwrap();
    assert_eq!(
        rt.val_to_string(&value),
        "B,C,B,0.7,2,0.73,0.1,0.2"
    );
}

#[test]
fn codex_r3_pseudo_opacity_output_coercion_and_html_float_match_chrome_159() {
    let html = r#"<!doctype html><html><head><style>
      #p2 { position:absolute; left:10px; top:10px; width:100px; height:20px; appearance:none; }
      #p2::-webkit-progress-value { opacity: 0.5; }
      #p3 { position:absolute; left:10px; top:40px; width:100px; height:20px; appearance:none; }
      #p3::-webkit-progress-bar { opacity: 0.5; }
      #m1 { position:absolute; left:10px; top:70px; width:100px; height:20px; }
      #m1::-webkit-meter-optimum-value { opacity: 0.5; }
      #pf { position:absolute; left:10px; top:100px; width:100px; height:20px; appearance:none; }
    </style></head><body style="margin:0;background:#ffffff">
    <progress id="p2" value="0.5"></progress>
    <progress id="p3" value="0.5"></progress>
    <meter id="m1" value="0.5"></meter>
    <progress id="pf" value="0.5foo" max="2bar"></progress>
    <meter id="mf" value="0.5foo" min="-1bar" max="2baz" low="0.2x" high="1.5y" optimum="1z"></meter>
    <output id="o">init</output>
    </body></html>"#;
    let mut p = Page::new(html);
    assert_eq!(
        p.eval(
            r#"(function(){
              var o=document.getElementById('o'), res=[];
              try { o.value={toString:function(){throw new Error('boom1');}}; res.push('NO_THROW'); }
              catch(e){ res.push('THROW:'+e.message+'|'+o.value+'|'+o.defaultValue); }
              try { o.defaultValue={toString:function(){throw new Error('boom2');}}; res.push('NO_THROW'); }
              catch(e){ res.push('THROW:'+e.message+'|'+o.value+'|'+o.defaultValue); }
              try { o.value=Symbol('x'); res.push('NO_THROW'); }
              catch(e){ res.push('THROW:'+e.name+'|'+o.value); }
              try { o.htmlFor={toString:function(){throw new Error('boom3');}}; res.push('NO_THROW'); }
              catch(e){ res.push('THROW:'+e.message); }
              var pf=document.getElementById('pf'), mf=document.getElementById('mf');
              res.push([pf.value,pf.max,pf.position,mf.value,mf.min,mf.max,mf.low,mf.high,mf.optimum].join(','));
              return res.join(';');
            })()"#
        ),
        "THROW:boom1|init|init;THROW:boom2|init|init;THROW:TypeError|init;THROW:boom3;0.5,2,0.25,0.5,-1,2,0.2,1.5,1"
    );
    let at = |p: &Page, id: &str, dx: f32, dy: f32| -> (u8, u8, u8) {
        let vp = p.vp();
        let r = p.elem_rect(id);
        p.pixel_rgb(vp.x + r.x + dx, vp.y + r.y + dy)
    };
    let assert_near = |got: (u8, u8, u8), want: (u8, u8, u8), label: &str| {
        assert!(
            got.0.abs_diff(want.0) <= 1
                && got.1.abs_diff(want.1) <= 1
                && got.2.abs_diff(want.2) <= 1,
            "{label}: got {got:?}, want {want:?} (±1 for u8 alpha 128/255 rounding)"
        );
    };
    assert_near(at(&p, "p2", 25.0, 10.0), (64, 128, 64), "p2 fill");
    assert_eq!(at(&p, "p2", 75.0, 10.0), (128, 128, 128));
    assert_near(at(&p, "p3", 75.0, 10.0), (192, 192, 192), "p3 track");
    assert_near(at(&p, "m1", 25.0, 10.0), (128, 182, 128), "m1 fill");
    assert_eq!(at(&p, "m1", 75.0, 10.0), (239, 239, 239));
    // `<progress value="0.5foo" max="2bar">` paints a non-empty green fill at 10% (position 0.25).
    assert_eq!(at(&p, "pf", 10.0, 10.0), (0, 128, 0));
    assert_eq!(at(&p, "pf", 75.0, 10.0), (128, 128, 128));
}

#[test]
fn codex_r4_transparent_pseudo_backgrounds_match_chrome_159() {
    let html = r#"<!doctype html><html><head><style>
      progress, meter { position:absolute; left:10px; width:100px; height:20px; }
      #pt_val { top:10px; appearance:none; }
      #pt_val::-webkit-progress-value { background:transparent; }
      #pt_bar { top:40px; appearance:none; }
      #pt_bar::-webkit-progress-bar { background:transparent; }
      #mt_val_auto { top:70px; }
      #mt_val_auto::-webkit-meter-optimum-value { background:transparent; }
      #mt_bar_auto { top:100px; }
      #mt_bar_auto::-webkit-meter-bar { background:transparent; }
      #mt_val_none { top:130px; appearance:none; }
      #mt_val_none::-webkit-meter-optimum-value { background:transparent; }
      #mt_bar_none { top:160px; appearance:none; }
      #mt_bar_none::-webkit-meter-bar { background:transparent; }
    </style></head><body style="margin:0;background:#ff00ff">
    <progress id="pt_val" value="0.5"></progress>
    <progress id="pt_bar" value="0.5"></progress>
    <meter id="mt_val_auto" value="0.5"></meter>
    <meter id="mt_bar_auto" value="0.5"></meter>
    <meter id="mt_val_none" value="0.5"></meter>
    <meter id="mt_bar_none" value="0.5"></meter>
    </body></html>"#;
    let p = Page::new(html);
    let at = |id: &str, dx: f32, dy: f32| -> (u8, u8, u8) {
        let vp = p.vp();
        let r = p.elem_rect(id);
        p.pixel_rgb(vp.x + r.x + dx, vp.y + r.y + dy)
    };
    assert_eq!(at("pt_val", 25.0, 10.0), (128, 128, 128));
    assert_eq!(at("pt_val", 75.0, 10.0), (128, 128, 128));
    assert_eq!(at("pt_bar", 25.0, 10.0), (0, 128, 0));
    assert_eq!(at("pt_bar", 75.0, 10.0), (255, 0, 255));
    assert_eq!(at("mt_val_auto", 25.0, 10.0), (239, 239, 239));
    assert_eq!(at("mt_val_auto", 75.0, 10.0), (239, 239, 239));
    assert_eq!(at("mt_bar_auto", 25.0, 10.0), (16, 124, 16));
    assert_eq!(at("mt_bar_auto", 75.0, 10.0), (255, 0, 255));
    assert_eq!(at("mt_val_none", 25.0, 10.0), at("mt_val_none", 75.0, 10.0));
    assert_ne!(at("mt_val_none", 25.0, 10.0), (255, 0, 255));
    assert_eq!(at("mt_bar_none", 75.0, 10.0), (255, 0, 255));
    assert_ne!(at("mt_bar_none", 25.0, 10.0), (255, 0, 255));
}

#[test]
fn codex_r5_pseudo_background_clip_and_origin_preserve_box_edges_match_chrome_159() {
    let html = r#"<!doctype html><html><head><style>
      #p { position:absolute; left:10px; top:10px; width:120px; height:30px; appearance:none; }
      #p::-webkit-progress-bar { border: 6px solid transparent; background: rgb(255, 0, 0); background-clip: padding-box; }
      #p::-webkit-progress-value { background: transparent; }
      #m { position:absolute; left:10px; top:60px; width:120px; height:40px; appearance:none; }
      #m::-webkit-meter-bar { border: 5px solid transparent; background: rgb(0, 0, 255); background-clip: padding-box; }
      #m::-webkit-meter-optimum-value { background: transparent; }
      #pc { position:absolute; left:10px; top:120px; width:120px; height:30px; appearance:none; }
      #pc::-webkit-progress-bar { border: 4px solid transparent; padding: 6px; background: rgb(0, 180, 0); background-clip: content-box; }
      #pc::-webkit-progress-value { background: transparent; }
    </style></head><body style="margin:0;background:#ffffff">
    <progress id="p" value="0.5"></progress>
    <meter id="m" value="0.5"></meter>
    <progress id="pc" value="0.5"></progress>
    </body></html>"#;
    let p = Page::new(html);
    let at = |id: &str, dx: f32, dy: f32| -> (u8, u8, u8) {
        let vp = p.vp();
        let r = p.elem_rect(id);
        p.pixel_rgb(vp.x + r.x + dx, vp.y + r.y + dy)
    };
    assert_eq!(at("p", 20.0, 2.0), (255, 255, 255));
    assert_eq!(at("p", 20.0, 15.0), (255, 0, 0));
    assert_eq!(at("m", 20.0, 12.0), (255, 255, 255));
    assert_eq!(at("m", 20.0, 20.0), (0, 0, 255));
    assert_eq!(at("pc", 20.0, 7.0), (255, 255, 255));
    assert_eq!(at("pc", 20.0, 15.0), (0, 180, 0));
}

#[test]
fn codex_r6_pseudo_bar_inheritance_and_output_live_ranges_match_chrome_159() {
    let paint_html = r#"<!doctype html><html><head><style>
      progress, meter { position:absolute; left:10px; width:100px; height:20px; }
      #p1 { top:10px; appearance:none; }
      #p1::-webkit-progress-bar { --fill: rgb(255, 0, 0); }
      #p1::-webkit-progress-value { background: var(--fill, blue); }
      #p2 { top:40px; appearance:none; }
      #p2::-webkit-progress-bar { color: rgb(0, 200, 0); }
      #p2::-webkit-progress-value { background: currentColor; }
      #m1 { top:70px; appearance:none; }
      #m1::-webkit-meter-bar { --fill: rgb(200, 100, 0); }
      #m1::-webkit-meter-optimum-value { background: var(--fill, blue); }
      #m2 { top:100px; appearance:auto; }
      #m2::-webkit-meter-bar { --fill: rgb(200, 100, 0); }
      #m2::-webkit-meter-optimum-value { background: var(--fill, blue); }
    </style></head><body style="margin:0;background:#ffffff">
    <progress id="p1" value="0.5"></progress>
    <progress id="p2" value="0.5"></progress>
    <meter id="m1" value="0.5"></meter>
    <meter id="m2" value="0.5"></meter>
    </body></html>"#;
    let p = Page::new(paint_html);
    let at = |id: &str, dx: f32, dy: f32| -> (u8, u8, u8) {
        let vp = p.vp();
        let r = p.elem_rect(id);
        p.pixel_rgb(vp.x + r.x + dx, vp.y + r.y + dy)
    };
    assert_eq!(at("p1", 25.0, 10.0), (255, 0, 0));
    assert_eq!(at("p2", 25.0, 10.0), (0, 200, 0));
    assert_eq!(at("m1", 25.0, 10.0), (200, 100, 0));
    assert_eq!(at("m2", 25.0, 10.0), (200, 100, 0));

    let dom_html = r#"<!doctype html><html><body>
    <form id="f"><output id="o">hello</output></form>
    <output id="o2"><span>ab</span><span>cd</span></output>
    </body></html>"#;
    let mut dp = Page::new(dom_html);
    assert_eq!(
        dp.eval(
            r#"(function(){
              var f=document.getElementById('f');
              var o=document.getElementById('o');
              var o2=document.getElementById('o2');
              var mo=new MutationObserver(function(){});
              mo.observe(o,{childList:true});
              var mo2=new MutationObserver(function(){});
              mo2.observe(o2,{childList:true});
              function rec(m){
                return m.takeRecords().map(function(x){
                  return x.type+':'+x.removedNodes.length+':'+x.addedNodes.length;
                }).join(',');
              }
              var r1=document.createRange();
              r1.setStart(o.firstChild,1);
              r1.setEnd(o.firstChild,4);
              var before1=r1.toString();
              o.value='world';
              var s1=[before1,r1.startContainer===o,r1.startOffset,r1.endContainer===o,r1.endOffset,r1.collapsed,r1.toString(),o.childNodes.length,rec(mo)].join(',');
              var r2=document.createRange();
              r2.setStart(o.firstChild,0);
              r2.setEnd(o.firstChild,3);
              var before2=r2.toString();
              f.reset();
              var s2=[before2,r2.startContainer===o,r2.startOffset,r2.endContainer===o,r2.endOffset,r2.collapsed,r2.toString(),o.value,rec(mo)].join(',');
              var r3=document.createRange();
              r3.setStart(o2.lastChild.firstChild,0);
              r3.setEnd(o2.lastChild.firstChild,2);
              var r4=document.createRange();
              r4.setStart(o2,2);
              r4.setEnd(o2,2);
              o2.defaultValue='';
              var s3=[r3.startContainer===o2,r3.startOffset,r3.endContainer===o2,r3.endOffset,r3.collapsed,r4.startContainer===o2,r4.startOffset,r4.endContainer===o2,r4.endOffset,r4.collapsed,o2.childNodes.length,rec(mo2)].join(',');
              return s1+'|'+s2+'|'+s3;
            })()"#
        ),
        "ell,true,0,true,0,true,,1,childList:1:1|\
wor,true,0,true,0,true,,hello,childList:1:1|\
true,0,true,0,true,true,0,true,0,true,0,childList:2:0"
    );
}
