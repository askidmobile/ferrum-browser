//! Integration tests for `@property` / `CSS.registerProperty`: validation,
//! initial values, inheritance, computed-value substitution, CSSOM rules and
//! interaction with CSS custom properties and Web Animations.
//!
//! Houdini paint worklets (`CSS.paintWorklet.addModule`) are not implemented;
//! see `docs/BROWSER_FEATURES.md` CSS-32 for the honest partial status.

use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn make_rt(html: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(html),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

fn eval_str(rt: &mut JsRuntime, script: &str) -> String {
    let v = rt
        .eval_script(script)
        .unwrap_or_else(|e| panic!("JS error: {e}"));
    rt.val_to_string(&v)
}

#[test]
fn register_property_validates_descriptors_and_overrides_at_property() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --at-len { syntax: "<length>"; inherits: false; initial-value: 12px; }
          @property --at-num { syntax: "<number>"; inherits: true; initial-value: 5; }
        </style></head><body><div id="box"></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const errs = [];
        for (const run of [
            () => CSS.registerProperty({}),
            () => CSS.registerProperty({name: '--r1', syntax: '<length>', inherits: false}),
            () => CSS.registerProperty({name: 'r2', syntax: '<length>', inherits: false, initialValue: '1px'}),
            () => CSS.registerProperty({name: '--r3', syntax: '<length>', inherits: false, initialValue: 'bogus'}),
            () => CSS.registerProperty({name: '--r4', syntax: '<bogus>', inherits: false, initialValue: '1px'}),
        ]) {
            try { run(); errs.push('ok'); } catch (e) { errs.push(e.name); }
        }
        CSS.registerProperty({name: '--star', syntax: '*', inherits: false});
        try {
            CSS.registerProperty({name: '--star', syntax: '*', inherits: true});
        } catch (e) { errs.push(e.name); }
        CSS.registerProperty({name: '--numreg', syntax: '<number>', inherits: false, initialValue: '2'});
        // Chrome allows CSS.registerProperty to override an @property registration.
        CSS.registerProperty({name: '--at-len', syntax: '<color>', inherits: false, initialValue: 'blue'});
        const box = document.getElementById('box');
        const cs = getComputedStyle(box);
        const out = [];
        out.push(errs.join(','));
        out.push(cs.getPropertyValue('--at-len'), cs.getPropertyValue('--at-num'),
            cs.getPropertyValue('--numreg'), cs.getPropertyValue('--star'));
        out.push(box.computedStyleMap().get('--star') === undefined,
            String(box.computedStyleMap().get('--at-len')),
            box.computedStyleMap().get('--at-len').constructor.name);
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "TypeError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,InvalidModificationError",
            "|rgb(0, 0, 255)|5|2|",
            "|true|rgb(0, 0, 255)|CSSStyleValue"
        )
    );
}

#[test]
fn at_property_initial_inheritance_and_computed_value_validation() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --reg-len { syntax: "<length>"; inherits: false; initial-value: 12px; }
          @property --reg-num { syntax: "<number>"; inherits: true; initial-value: 5; }
          @property --reg-color { syntax: "<color>"; inherits: false; initial-value: red; }
          @property --reg-pct { syntax: "<percentage>"; inherits: false; initial-value: 10%; }
          @property --reg-lp { syntax: "<length-percentage>"; inherits: true; initial-value: 10%; }
          #parent {
            --reg-len: 3em;
            --reg-num: 7;
            --reg-color: blue;
            --reg-pct: 25%;
            --reg-lp: 5px;
          }
          #bad {
            --reg-len: bogus;
            --reg-num: bogus;
            --reg-color: bogus;
            --reg-pct: 2;
            --reg-lp: bogus;
          }
          #usevar { width: var(--reg-len); }
        </style></head><body>
          <div id="parent"><span id="child"></span></div>
          <div id="bad"></div>
          <div id="usevar"></div>
        </body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const cs = id => getComputedStyle(document.getElementById(id));
        const v = (id, prop) => cs(id).getPropertyValue(prop);
        const out = [];
        out.push(v('parent', '--reg-len'), v('child', '--reg-len'),
            v('parent', '--reg-num'), v('child', '--reg-num'),
            v('parent', '--reg-color'), v('child', '--reg-color'),
            v('parent', '--reg-pct'), v('child', '--reg-pct'),
            v('parent', '--reg-lp'), v('child', '--reg-lp'));
        out.push(v('bad', '--reg-len'), v('bad', '--reg-num'), v('bad', '--reg-color'),
            v('bad', '--reg-pct'), v('bad', '--reg-lp'));
        out.push(cs('usevar').width);
        const pm = document.getElementById('parent').computedStyleMap();
        const lv = pm.get('--reg-len');
        const nv = pm.get('--reg-num');
        out.push(lv.constructor.name, lv.value, lv.unit, String(lv));
        out.push(nv.constructor.name, nv.value, nv.unit, String(nv));
        const cv = pm.get('--reg-lp');
        out.push(cv.constructor.name, cv.value, cv.unit, String(cv));
        out.push(String(pm.get('--reg-color')), pm.get('--reg-color').constructor.name);
        const childMap = document.getElementById('child').computedStyleMap();
        out.push(String(childMap.get('--reg-len')), String(childMap.get('--reg-lp')));
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "48px|12px|7|7|rgb(0, 0, 255)|rgb(255, 0, 0)|25%|10%|5px|5px",
            "|12px|5|rgb(255, 0, 0)|10%|10%",
            "|12px",
            "|CSSUnitValue|48|px|48px",
            "|CSSUnitValue|7|number|7",
            "|CSSUnitValue|5|px|5px",
            "|rgb(0, 0, 255)|CSSStyleValue",
            "|12px|5px"
        )
    );
}

#[test]
fn register_property_at_runtime_invalidates_cascade_and_inheritance() {
    let mut rt = make_rt(
        r#"<!doctype html><body>
          <div id="late" style="--late: bad"></div>
          <div id="varuse" style="width: var(--late)"></div>
          <div id="parent3" style="--ri-false: 10px; --ri-true: 11px">
            <span id="child3"></span>
          </div>
        </body>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const late = document.getElementById('late');
        const out = [];
        out.push(getComputedStyle(late).getPropertyValue('--late'));
        CSS.registerProperty({name: '--late', syntax: '<length>', inherits: false, initialValue: '7px'});
        out.push(getComputedStyle(late).getPropertyValue('--late'));
        late.style.setProperty('--late', '9px');
        out.push(getComputedStyle(late).getPropertyValue('--late'));
        const lv = late.computedStyleMap().get('--late');
        out.push(lv.constructor.name, lv.value, lv.unit, String(lv));
        late.style.setProperty('--late', 'bogus');
        out.push(getComputedStyle(late).getPropertyValue('--late'));
        out.push(getComputedStyle(document.getElementById('varuse')).width);
        CSS.registerProperty({name: '--ri-false', syntax: '<length>', inherits: false, initialValue: '4px'});
        CSS.registerProperty({name: '--ri-true', syntax: '<length>', inherits: true, initialValue: '5px'});
        const p = document.getElementById('parent3');
        const c = document.getElementById('child3');
        out.push(getComputedStyle(p).getPropertyValue('--ri-false'),
            getComputedStyle(c).getPropertyValue('--ri-false'),
            getComputedStyle(p).getPropertyValue('--ri-true'),
            getComputedStyle(c).getPropertyValue('--ri-true'));
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "bad|7px|9px|CSSUnitValue|9|px|9px|7px|7px|10px|4px|11px|11px"
    );
}

#[test]
fn at_property_rules_appear_in_cssom_and_apply_dynamically() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          #x { color: red; }
          @property --ok { syntax: "<length>"; inherits: false; initial-value: 4px; }
          @property --bad { syntax: "<length>"; inherits: false; }
        </style></head><body><div id="x"></div><div id="dyn"></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const sheet = document.styleSheets[0];
        const rules = [];
        for (let i = 0; i < sheet.cssRules.length; i++) rules.push(sheet.cssRules[i]);
        const out = [];
        out.push(rules.length, rules[0].constructor.name, rules[1].constructor.name,
            rules[1] instanceof CSSPropertyRule);
        out.push(rules[1].name, rules[1].syntax, rules[1].inherits, rules[1].initialValue, rules[1].type);
        out.push(rules[1].cssText);
        const s = new CSSStyleSheet();
        s.replaceSync('@property --a { syntax: "<number>"; inherits: true; initial-value: 3; } @property --b { syntax: "<length>"; inherits: false; }');
        const cr = [];
        for (let i = 0; i < s.cssRules.length; i++) cr.push(s.cssRules[i]);
        out.push(cr.length, cr[0].constructor.name, cr[0].name, cr[0].syntax,
            cr[0].inherits, cr[0].initialValue, cr[0].cssText);
        const idx = s.insertRule('@property --c { syntax: "<percentage>"; inherits: false; initial-value: 5%; }', 0);
        out.push(idx, s.cssRules.length, s.cssRules[0].constructor.name, s.cssRules[0].name);
        let bad = '';
        s.deleteRule(0);
        try { s.insertRule('@property --d { syntax: "<length>"; inherits: false; }', 0); }
        catch (e) { bad = e.name; }
        out.push(bad, s.cssRules.length);
        const style = document.createElement('style');
        style.textContent = '@property --dyn { syntax: "<number>"; inherits: true; initial-value: 9; } #dyn { --dyn: 11; }';
        document.head.appendChild(style);
        out.push(style.sheet.cssRules[0].constructor.name,
            getComputedStyle(document.getElementById('dyn')).getPropertyValue('--dyn'));
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "2|CSSStyleRule|CSSPropertyRule|true",
            "|--ok|<length>|false|4px|0",
            "|@property --ok { syntax: \"<length>\"; inherits: false; initial-value: 4px; }",
            "|1|CSSPropertyRule|--a|<number>|true|3|@property --a { syntax: \"<number>\"; inherits: true; initial-value: 3; }",
            "|0|2|CSSPropertyRule|--c",
            "|SyntaxError|1",
            "|CSSPropertyRule|11"
        )
    );
}

#[test]
fn registered_custom_properties_animate_and_keep_existing_custom_properties() {
    let mut rt = make_rt(
        r#"<!doctype html><body>
          <div id="anim"></div>
          <div id="plain" style="--plain: 3px"></div>
        </body>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        CSS.registerProperty({name: '--anim', syntax: '<length>', inherits: false, initialValue: '2px'});
        const el = document.getElementById('anim');
        const out = [];
        out.push(getComputedStyle(el).getPropertyValue('--anim'));
        const anim = el.animate([{'--anim': '0px'}, {'--anim': '10px'}], {duration: 1000, fill: 'both'});
        anim.pause();
        anim.currentTime = 500;
        out.push(getComputedStyle(el).getPropertyValue('--anim'));
        anim.currentTime = 1000;
        out.push(getComputedStyle(el).getPropertyValue('--anim'));
        anim.cancel();
        out.push(getComputedStyle(el).getPropertyValue('--anim'));
        const plain = document.getElementById('plain');
        out.push(getComputedStyle(plain).getPropertyValue('--plain'));
        plain.style.setProperty('--plain', '4px');
        out.push(getComputedStyle(plain).getPropertyValue('--plain'),
            String(plain.computedStyleMap().get('--plain')),
            plain.computedStyleMap().get('--plain').constructor.name);
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "2px|5px|10px|2px|3px|4px|4px|CSSUnparsedValue"
    );
}

#[test]
fn registered_lengths_resolve_against_element_font_size() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --size { syntax: "<length>"; inherits: false; initial-value: 10px; }
          @property --fs { syntax: "<length>"; inherits: false; initial-value: 16px; }
          #el { font-size: 32px; --size: 2em; width: var(--size); }
          #viafs { font-size: var(--fs); --fs: 2em; --size: 2em; width: var(--size); }
        </style></head><body><div id="el"></div><div id="viafs"></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const el = getComputedStyle(document.getElementById('el'));
        const via = getComputedStyle(document.getElementById('viafs'));
        [
            el.getPropertyValue('--size'), el.width,
            via.getPropertyValue('--fs'), via.getPropertyValue('--size'), via.width
        ].join('|')
        "#,
    );
    assert_eq!(result, "64px|64px|32px|64px|64px");
}

#[test]
fn animated_registered_custom_property_updates_dependents_and_resolves_keyframes() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --size { syntax: "<length>"; inherits: true; initial-value: 0px; }
          #parent { font-size: 32px; width: var(--size); }
          #child { width: var(--size); }
          #bad { width: var(--size); --size: 12px; }
        </style></head><body><div id="parent"><div id="child"></div></div><div id="bad"></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const parent = document.getElementById('parent');
        const child = document.getElementById('child');
        const a = parent.animate([{'--size': '0px'}, {'--size': '2em'}], {duration: 1000, fill: 'both'});
        a.pause();
        a.currentTime = 500;
        const p = getComputedStyle(parent);
        const c = getComputedStyle(child);
        const bad = document.getElementById('bad');
        const b = bad.animate([{'--size': 'bogus'}, {'--size': '20px'}], {duration: 1000, fill: 'both'});
        b.pause();
        b.currentTime = 0;
        const bs = getComputedStyle(bad);
        [p.getPropertyValue('--size'), p.width, c.width, bs.getPropertyValue('--size')].join('|')
        "#,
    );
    assert_eq!(result, "32px|32px|32px|12px");
}

#[test]
fn media_scoped_and_duplicate_property_rules() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @media print {
            @property --pw { syntax: "<length>"; inherits: false; initial-value: 10px; }
          }
          @property --dup { syntax: "<length>"; inherits: false; initial-value: 10px; }
          @property --dup { syntax: "<length>"; inherits: false; initial-value: 20px; }
          #print { width: var(--pw, 100px); }
          #dup { width: var(--dup); }
        </style></head><body><div id="print"></div><div id="dup"></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const p = getComputedStyle(document.getElementById('print'));
        const d = getComputedStyle(document.getElementById('dup'));
        [p.width, d.width].join('|')
        "#,
    );
    assert_eq!(result, "100px|20px");
}

#[test]
fn rejects_dependent_initial_values_and_keeps_unregistered_discrete() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --dep { syntax: '<length>'; inherits: false; initial-value: 2em; }
          @property --calcdep { syntax: '<length>'; inherits: false; initial-value: calc(10px + 1vw); }
          @property --okstr { syntax: '<string>'; inherits: false; initial-value: "10em"; }
          @property --star { syntax: '*'; inherits: false; initial-value: 2em; }
          @property --typed { syntax: '<length>'; inherits: false; initial-value: 0px; }
          #a { width: var(--dep, 100px); }
          #b { width: var(--calcdep, 80px); }
        </style></head><body><div id="a"></div><div id="b"></div><div id="anim"></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const regErr = (name, init) => {
            try {
                CSS.registerProperty({ name, syntax: '<length>', inherits: false, initialValue: init });
                return 'ok';
            } catch (e) {
                return e.name;
            }
        };
        const el = document.getElementById('anim');
        const au = el.animate([{'--u': '0px'}, {'--u': '100px'}], {duration: 1000, fill: 'both'});
        const as = el.animate([{'--star': '0px'}, {'--star': '100px'}], {duration: 1000, fill: 'both'});
        const at = el.animate([{'--typed': '0px'}, {'--typed': '100px'}], {duration: 1000, fill: 'both'});
        au.pause(); as.pause(); at.pause();
        au.currentTime = 250; as.currentTime = 250; at.currentTime = 250;
        const cs = id => getComputedStyle(document.getElementById(id));
        const q25 = [
            cs('anim').getPropertyValue('--u').trim(),
            cs('anim').getPropertyValue('--star').trim(),
            cs('anim').getPropertyValue('--typed').trim(),
        ];
        au.currentTime = 750; as.currentTime = 750; at.currentTime = 750;
        const q75 = [
            cs('anim').getPropertyValue('--u').trim(),
            cs('anim').getPropertyValue('--star').trim(),
            cs('anim').getPropertyValue('--typed').trim(),
        ];
        [
            cs('a').width,
            cs('b').width,
            cs('a').getPropertyValue('--okstr').trim(),
            regErr('--r1', '2em'),
            regErr('--r2', '1rem'),
            regErr('--r3', 'var(--x)'),
            regErr('--r4', '10px'),
            ...q25,
            ...q75,
        ].join('|')
        "#,
    );
    assert_eq!(
        result,
        "100px|80px|\"10em\"|SyntaxError|SyntaxError|SyntaxError|ok|0px|0px|25px|100px|100px|75px"
    );
}

#[test]
fn registered_currentcolor_and_container_queries_survive_custom_prop_animation() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --c { syntax: '<color>'; inherits: false; initial-value: rgb(0, 0, 0); }
          @property --c2 { syntax: '<color>'; inherits: false; initial-value: currentColor; }
          @property --shift { syntax: '<length>'; inherits: false; initial-value: 0px; }
          #a { color: rgb(255, 0, 0); --c: currentColor; background-color: var(--c); }
          #b { color: rgb(0, 128, 0); background-color: var(--c2); }
          #wrap { width: 400px; container-type: inline-size; }
          #card { width: var(--shift); height: 20px; }
          @container (min-width: 300px) {
            #card { height: 77px; }
          }
        </style></head><body><div id="a"></div><div id="b"></div><div id="wrap"><div id="card"></div></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const card = document.getElementById('card');
        const anim = card.animate([{ '--shift': '10px' }, { '--shift': '50px' }], { duration: 1000, fill: 'both' });
        anim.pause();
        anim.currentTime = 500;
        const a = getComputedStyle(document.getElementById('a'));
        const b = getComputedStyle(document.getElementById('b'));
        const c = getComputedStyle(card);
        [a.getPropertyValue('--c').trim(), a.backgroundColor, b.backgroundColor, c.width, c.height].join('|')
        "#,
    );
    assert_eq!(result, "currentcolor|rgb(255, 0, 0)|rgb(0, 128, 0)|30px|77px");
}

#[test]
fn custom_property_css_transition_recomputes_dependent_declarations() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --w { syntax: '<length>'; inherits: false; initial-value: 10px; }
          #box { --w: 10px; width: var(--w); transition: --w 1000ms linear; }
        </style></head><body><div id="box"></div></body></html>"#,
    );
    let initial = eval_str(&mut rt, "getComputedStyle(document.getElementById('box')).width");
    assert_eq!(initial, "10px");
    let mid = eval_str(
        &mut rt,
        r#"
        const box = document.getElementById('box');
        box.style.setProperty('--w', '110px');
        const cs0 = parseFloat(getComputedStyle(box).width);
        const anim = box.getAnimations()[0];
        anim.pause();
        anim.currentTime = 500;
        [cs0 >= 10 && cs0 < 15, getComputedStyle(box).getPropertyValue('--w').trim(), getComputedStyle(box).width].join('|')
        "#,
    );
    assert_eq!(mid, "true|60px|60px");
}

#[test]
fn inheriting_animation_stops_at_explicit_override_and_rounds_integer() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --inh { syntax: '<length>'; inherits: true; initial-value: 0px; }
          @property --num { syntax: '<integer>'; inherits: false; initial-value: 0; }
          #anc { --inh: 0px; }
          #mid { --inh: 0px; }
          #gc { width: var(--inh); }
        </style></head><body><div id="anc"><div id="mid"><div id="gc"></div></div></div><div id="intbox"></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const anc = document.getElementById('anc');
        const a1 = anc.animate([{ '--inh': '0px' }, { '--inh': '100px' }], { duration: 1000, fill: 'both' });
        a1.pause();
        a1.currentTime = 500;
        const ib = document.getElementById('intbox');
        const a2 = ib.animate([{ '--num': '0' }, { '--num': '3' }], { duration: 1000, fill: 'both' });
        a2.pause();
        a2.currentTime = 500;
        [
            getComputedStyle(anc).getPropertyValue('--inh').trim(),
            getComputedStyle(document.getElementById('mid')).getPropertyValue('--inh').trim(),
            getComputedStyle(document.getElementById('gc')).width,
            getComputedStyle(ib).getPropertyValue('--num').trim(),
        ].join('|')
        "#,
    );
    assert_eq!(result, "50px|0px|0px|2");
}

#[test]
fn rejects_signed_relative_dimensions_and_scopes_registry_per_document() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          @property --bad-neg-em { syntax: '<length>'; inherits: false; initial-value: -1em; }
          @property --bad-pos-em { syntax: '<length>'; inherits: false; initial-value: +1em; }
          @property --bad-calc { syntax: '<length>'; inherits: false; initial-value: calc(10px - 1em); }
          @property --ok-neg-px { syntax: '<length>'; inherits: false; initial-value: -10px; }
          #el { width: var(--bad-neg-em, 40px); }
        </style></head><body><div id="el"></div><iframe id="f"></iframe></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const reg = (name, syntax, init) => {
            try {
                CSS.registerProperty({ name, syntax, inherits: false, initialValue: init });
                return 'ok';
            } catch (e) {
                return e.name;
            }
        };
        const signed = [
            reg('--sn1', '<length>', '-1em'),
            reg('--sn2', '<length>', '+1em'),
            reg('--sn3', '<length>', '-1rem'),
            reg('--sn4', '<length>', '-1ch'),
            reg('--sn5', '<length>', '1cqw'),
            reg('--sn6', '<length>', 'calc(10px - 1em)'),
            reg('--sn7', '<length>', '-10px'),
            getComputedStyle(document.getElementById('el')).getPropertyValue('--bad-neg-em').trim(),
            getComputedStyle(document.getElementById('el')).getPropertyValue('--ok-neg-px').trim(),
        ];
        CSS.registerProperty({ name: '--shared-p', syntax: '<color>', inherits: false, initialValue: 'rgb(10, 20, 30)' });
        const cw = document.getElementById('f').contentWindow;
        const cdoc = cw.document;
        const beforeInIframe = cw.getComputedStyle(cdoc.documentElement).getPropertyValue('--shared-p').trim();
        let iframeFirst = 'ok';
        try {
            cw.CSS.registerProperty({ name: '--shared-p', syntax: '<color>', inherits: false, initialValue: 'rgb(40, 50, 60)' });
        } catch (e) {
            iframeFirst = e.name;
        }
        let iframeDup = 'ok';
        try {
            cw.CSS.registerProperty({ name: '--shared-p', syntax: '<color>', inherits: false, initialValue: 'rgb(70, 80, 90)' });
        } catch (e) {
            iframeDup = e.name;
        }
        const afterInIframe = cw.getComputedStyle(cdoc.documentElement).getPropertyValue('--shared-p').trim();
        const parentVal = getComputedStyle(document.documentElement).getPropertyValue('--shared-p').trim();
        signed.concat([beforeInIframe, iframeFirst, iframeDup, afterInIframe, parentVal]).join('|')
        "#,
    );
    assert_eq!(
        result,
        "SyntaxError|SyntaxError|SyntaxError|SyntaxError|SyntaxError|SyntaxError|ok||-10px||ok|InvalidModificationError|rgb(40, 50, 60)|rgb(10, 20, 30)"
    );
}
