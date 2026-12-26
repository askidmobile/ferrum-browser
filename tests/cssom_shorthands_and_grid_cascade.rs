//! Integration tests for CSSOM shorthand expansion & serialization, sizing/position
//! grammar validation, resolved `calc()` in `getComputedStyle`, `@layer` / `@import`
//! CSSOM & cascade rules, `all` reset exclusions, and CSS Grid anonymous text items.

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
fn get_computed_style_tracks_nested_where_blockification_inherit_and_rem() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          .card:where(.dark, .dark *) { background-color: rgb(10, 20, 30); }
          p:lang(ru) { color: rgb(200, 10, 20); }
          .box { display: block; }
          .row { display: flex; }
          .item { display: inline; }
          .fill { background-color: rgb(1, 2, 3); }
          .hot { background-color: rgb(9, 8, 7); }
          .child-inherit { background-color: inherit; }
          .fixed { font-size: 12px; }
          .rem { width: 2rem; }
          html.big { font-size: 20px; }
        </style></head><body>
          <div id="card" class="card">card</div>
          <div id="row" class="box"><span id="item" class="item">item</span></div>
          <div id="paint" class="fill"><span id="ci" class="child-inherit">child</span></div>
          <p id="p">text</p>
          <div class="fixed"><span id="rem" class="rem">rem</span></div>
        </body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const byId = id => document.getElementById(id);
        const cs = id => getComputedStyle(byId(id));
        const out = [];
        out.push(cs('item').display);
        byId('row').classList.add('row');
        out.push(cs('item').display);
        byId('paint').classList.add('hot');
        out.push(cs('ci').backgroundColor);
        document.documentElement.classList.add('big');
        out.push(cs('rem').width);
        document.documentElement.classList.add('dark');
        out.push(cs('card').backgroundColor);
        document.documentElement.lang = 'ru';
        // `:lang()` resolves from the nearest ancestor language, so this `p`
        // (no own `lang`) must follow `<html lang="ru">` through the delta.
        out.push(cs('p').color);
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "inline|block|rgb(9, 8, 7)|40px|rgb(10, 20, 30)|rgb(200, 10, 20)"
    );
}

#[test]
fn get_computed_style_uses_attribute_delta_and_live_flow_after_style_only_reads() {
    let mut html = String::from(
        r#"<!doctype html><html><head><style>
          body { margin: 0; }
          .card:where(.dark, .dark *) { background-color: rgb(10, 20, 30); }
          .card { color: rgb(1, 2, 3); }
          p:lang(ru) { color: rgb(200, 10, 20); }
          .box { display: block; }
          .row { display: flex; }
          .item { display: inline; }
          .fill { background-color: rgb(1, 2, 3); }
          .hot { background-color: rgb(9, 8, 7); }
          .child-inherit { background-color: inherit; }
          .fixed { font-size: 12px; }
          .rem { width: 2rem; }
          html.big { font-size: 20px; }
          #go { width: 50px; height: 20px; }
          #go.tall { height: 45px; }
          #next { height: 10px; }
        </style></head><body>
          <div id="card" class="card">card</div>
          <div id="row" class="box"><span id="item" class="item">item</span></div>
          <div id="paint" class="fill"><span id="ci" class="child-inherit">child</span></div>
          <p id="p">text</p>
          <div class="fixed"><span id="rem" class="rem">rem</span></div>
          <div id="go"></div><div id="next"></div>
        "#,
    );
    for i in 0..400 {
        html.push_str(&format!("<div class='filler' id='f{i}'>f</div>"));
    }
    html.push_str("</body></html>");
    let mut rt = make_rt(&html);
    // Prime the cascade and retained layout tree.
    let _ = eval_str(&mut rt, "document.body.getBoundingClientRect().height");
    let result = eval_str(
        &mut rt,
        r#"
        const byId = id => document.getElementById(id);
        const cs = id => getComputedStyle(byId(id));
        const out = [];
        byId('row').classList.add('row');
        out.push(cs('item').display);
        byId('paint').classList.add('hot');
        out.push(cs('ci').backgroundColor);
        document.documentElement.classList.add('big');
        out.push(cs('rem').width);
        document.documentElement.classList.add('dark');
        out.push(cs('card').backgroundColor);
        document.documentElement.lang = 'ru';
        // `:lang()` follows the nearest ancestor language; #p has no own lang.
        out.push(cs('p').color);
        // Switching the language back off must restyle it again (not stale).
        document.documentElement.lang = 'fr';
        out.push(cs('p').color);
        // The style-only height change must move the following flow sibling.
        // Avoid absolute viewport coordinates (preceding blocks contribute
        // their own heights/margins): compare against `#go`'s own bottom edge
        // and require an exact +25px shift after `height: 20px -> 45px`.
        const go = byId('go'), next = byId('next');
        const box = el => el.getBoundingClientRect();
        const flushed = () => Math.round(box(go).height);
        const contiguous = () => Math.abs(box(next).top - box(go).bottom) < 0.5;
        const nextTop = () => box(next).top;
        out.push(flushed(), contiguous());
        const topBefore = nextTop();
        byId('go').classList.add('tall');
        cs('go').color;
        out.push(flushed(), contiguous(), Math.round(nextTop() - topBefore));
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "block|rgb(9, 8, 7)|40px|rgb(10, 20, 30)|rgb(200, 10, 20)|rgb(0, 0, 0)|20|true|45|true|25"
    );

    // A leaf class toggle on the long list must still use the localized delta
    // rather than recomputing (or falling back to) the whole document.
    let delta = eval_str(
        &mut rt,
        r#"
        const target = document.getElementById('f200');
        target.classList.add('hot');
        getComputedStyle(target).backgroundColor
        "#,
    );
    assert_eq!(delta, "rgb(9, 8, 7)");
    assert!(
        rt.view.cascade.last_recomputed() < rt.view.styles.len() / 2,
        "style read should use the attribute delta (recomputed {}, total {})",
        rt.view.cascade.last_recomputed(),
        rt.view.styles.len()
    );
}

#[test]
fn computed_outline_color_resolves_alpha_currentcolor_inherit_and_initial() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          #parent { color: rgba(10, 20, 30, 0.5); outline-color: currentColor; }
          #parent2 { color: rgb(1, 2, 3); outline-color: rgba(200, 100, 50, 0.25); }
          #child { color: rgb(9, 8, 7); outline-color: inherit; }
          #child2 { color: rgb(9, 8, 7); outline-color: inherit; }
          #initial { color: rgb(4, 5, 6); outline-color: initial; }
          #cc { color: rgb(7, 8, 9); outline-color: currentColor; }
        </style></head><body>
          <div id="parent"><span id="child"></span></div>
          <div id="parent2"><span id="child2"></span><span id="child3" style="outline: inherit"></span></div>
          <span id="initial"></span><span id="cc"></span>
        </body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const cs = id => getComputedStyle(document.getElementById(id)).outlineColor;
        [cs('parent'), cs('child'), cs('child2'), cs('child3'), cs('initial'), cs('cc')].join('|')
        "#,
    );
    assert_eq!(
        result,
        // `outline-color: inherit` from a parent `currentColor` keeps the
        // `currentcolor` keyword and resolves against each child's own color.
        // `outline: inherit` from an explicit parent color copies that color.
        "rgba(10, 20, 30, 0.502)|rgb(9, 8, 7)|rgba(200, 100, 50, 0.251)|rgba(200, 100, 50, 0.251)|rgb(4, 5, 6)|rgb(7, 8, 9)"
    );
}

#[test]
fn css_color_supports_matches_computed_styles_and_keeps_valid_fallbacks() {
    let mut rt = make_rt(
        r#"<!doctype html>
        <style>
          body { color: rgb(1,2,3); --hue:120; }
          #mix { color:red; color:color-mix(in srgb,red,blue); }
          #bad { color:blue; color:oklch(.5 .2 bogus); }
          @supports (color:oklch(0.5 0.2 120)) {
            #lch { color:oklch(50% .2 var(--hue)); }
          }
          @supports not (color:color-mix(in xyz,red,blue)) {
            #fallback { color:lime; }
          }
        </style>
        <body><div id="mix"></div><div id="lch"></div><div id="bad"></div><div id="fallback"></div>"#,
    );
    let result = eval_str(&mut rt, r#"
        const computed = id => getComputedStyle(document.getElementById(id)).color;
        const style = document.createElement('div').style;
        style.color = 'red';
        style.color = 'color-mix(in srgb, blue 0%, white 0%)';
        [
          CSS.supports('color','color-mix(in srgb,red,blue)'),
          CSS.supports('(color: oklch(0.5 0.2 120))'),
          CSS.supports('color','oklch(.5 .2 120px)'),
          CSS.supports('background-color','color-mix(in xyz,red,blue)'),
          CSS.supports('border-color','color-mix(in srgb,red,blue) #333'),
          computed('mix'), computed('lch'), computed('bad'), computed('fallback'), style.color
        ].join('|')
    "#);
    assert_eq!(result, "true|true|false|false|true|rgb(128, 0, 128)|rgb(87, 112, 0)|rgb(0, 0, 255)|rgb(0, 255, 0)|red");
}

#[test]
fn text_wrap_balance_validates_modes_and_persists_across_inheritance() {
    let mut rt = make_rt(r#"<!doctype html>
        <style>body { text-wrap: balance } #off { text-wrap-mode:nowrap }
        #plain { text-wrap: wrap } #balanced { text-wrap:unknown }</style>
        <body><div id="balanced"></div><div id="off"></div><div id="plain"></div>"#);
    let result = eval_str(&mut rt, r#"
        const wrap = id => getComputedStyle(document.getElementById(id));
        [
          CSS.supports('text-wrap','balance'), CSS.supports('text-wrap','unknown'),
          CSS.supports('text-wrap-mode','balance'), CSS.supports('text-wrap','wrap nowrap'),
          wrap('balanced').textWrap,wrap('off').textWrapMode,
          wrap('off').textWrapStyle,wrap('plain').textWrapStyle
        ].join('|')
    "#);
    assert_eq!(result, "true|false|false|false|balance|nowrap|balance|auto");
}

#[test]
fn text_wrap_cssom_setter_replaces_both_longhands_and_tracks_priority() {
    let mut rt = make_rt("<!doctype html><body><div id='box'></div></body>");
    let result = eval_str(&mut rt, r#"
        const box = document.getElementById('box'), s = box.style;
        s.cssText = 'text-wrap:balance;text-wrap-style:auto';
        const result = [getComputedStyle(box).textWrapStyle];
        s.textWrap = 'balance';
        result.push(s.textWrapMode, s.textWrapStyle, s.length, s.cssText,
                    getComputedStyle(box).textWrapStyle);
        s.setProperty('text-wrap', 'balance nowrap', 'important');
        result.push(s.textWrap, s.getPropertyPriority('text-wrap-mode'),
                    s.getPropertyPriority('text-wrap-style'));
        s.textWrapMode = 'wrap';
        result.push(s.textWrap, s.getPropertyPriority('text-wrap-style'));
        s.removeProperty('text-wrap');
        result.push(s.length);
        s.cssText = 'text-wrap:wrap;white-space:nowrap';
        s.textWrap = 'balance';
        result.push(getComputedStyle(box).textWrap);
        result.join('|')
    "#);
    assert_eq!(result, "auto|wrap|balance|2|text-wrap: balance;|balance|nowrap balance|important|important||important|0|balance");
}

#[test]
fn subgrid_computed_templates_follow_the_parent_after_resize() {
    let mut rt = make_rt(r#"<!doctype html><style>
      #parent { display:grid; width:300px; grid-template-columns:80px 1fr; }
      #sub { display:grid; grid-column:1 / 3; grid-template-columns:subgrid; }
      #sub > div {height:20px}
    </style>
    <body><div id="parent"><div id="sub"><div id="left"></div><div id="right"></div></div></div>"#);
    let result = eval_str(&mut rt, r#"
        const byId = id => document.getElementById(id);
        const widths = () => [byId('left').offsetWidth, byId('right').offsetWidth].join('/');
        const results = [CSS.supports('grid-template-columns','subgrid'),
           getComputedStyle(byId('sub')).gridTemplateColumns, widths()];
        byId('parent').style.width = '360px';
        results.push(widths());
        results.join('|')
    "#);
    assert_eq!(result, "true|subgrid|80/220|80/280");
}

#[test]
fn cssom_shorthand_expansion_serialization_priority_and_removal() {
    let mut rt = make_rt("<!doctype html><body><div id='box'></div></body>");
    let res = eval_str(
        &mut rt,
        r#"
        const s = document.getElementById('box').style;
        const out = [];

        s.flex = '1';
        out.push(s.length, s.flexGrow, s.flexShrink, s.flexBasis, s.flex, s.cssText);

        s.flex = 'auto';
        out.push(s.flex, s.flexBasis);
        s.flex = 'none';
        out.push(s.flex);
        s.flex = '0';
        out.push(s.flex);
        s.flex = '10px';
        out.push(s.flex);
        s.flexBasis = 'fit-content(25%)';
        out.push(s.flex);

        s.cssText = '';
        s.flexFlow = 'column wrap-reverse';
        out.push(s.length, s.flexDirection, s.flexWrap, s.flexFlow);

        s.cssText = '';
        s.gridArea = 'header / main / header / main';
        out.push(s.length, s.gridRowStart, s.gridColumnStart, s.gridRowEnd, s.gridColumnEnd, s.gridRow, s.gridColumn, s.gridArea);

        s.cssText = '';
        s.setProperty('inset', '10px 20px', 'important');
        out.push(s.length, s.top, s.right, s.bottom, s.left, s.inset, s.getPropertyPriority('inset'), s.getPropertyPriority('top'));
        // Overriding one longhand without `!important` breaks shorthand priority uniformity.
        s.setProperty('top', '10px', '');
        out.push(s.inset, s.getPropertyPriority('inset'));

        s.cssText = '';
        s.gap = '8px 16px';
        s.placeItems = 'center';
        s.placeContent = 'space-between stretch';
        s.placeSelf = 'start end';
        s.overflow = 'hidden clip';
        s.insetBlock = '4px 8px';
        s.insetInline = '12px';
        out.push(s.rowGap, s.columnGap, s.gridGap, s.alignItems, s.justifyItems, s.placeContent, s.placeSelf, s.overflow, s.insetBlockStart, s.insetInlineEnd);

        const removed = s.removeProperty('overflow');
        out.push(removed, s.overflowX, s.overflowY);

        // `var(...)` on a shorthand preserves shorthand readback while constituent longhands stay empty;
        // `var(...)` set on individual longhands refuses shorthand collapsing.
        s.cssText = '';
        s.margin = 'var(--m)';
        out.push(s.margin, s.marginTop);
        s.cssText = '';
        s.rowGap = 'var(--g)';
        s.columnGap = 'var(--g)';
        out.push(s.length, s.gap, s.rowGap);

        out.join('|')
        "#,
    );
    assert_eq!(
        res,
        [
            "3",
            "1",
            "1",
            "0%",
            "1 1 0%",
            "flex: 1 1 0%;",
            "1 1 auto",
            "auto",
            "0 0 auto",
            "0 1 0%",
            "1 1 10px",
            "1 1 fit-content(25%)",
            "2",
            "column",
            "wrap-reverse",
            "column wrap-reverse",
            "4",
            "header",
            "main",
            "header",
            "main",
            "header",
            "main",
            "header / main",
            "4",
            "10px",
            "20px",
            "10px",
            "20px",
            "10px 20px",
            "important",
            "important",
            "",
            "",
            "8px",
            "16px",
            "8px 16px",
            "center",
            "center",
            "space-between stretch",
            "start end",
            "hidden clip",
            "4px",
            "12px",
            "hidden clip",
            "",
            "",
            "var(--m)",
            "",
            "2",
            "",
            "var(--g)",
        ]
        .join("|")
    );
}

#[test]
fn cssom_grammar_validation_for_sizing_positioning_grid_lines_and_all() {
    let mut rt = make_rt("<!doctype html><body><div id='t'></div></body>");
    let res = eval_str(
        &mut rt,
        r#"
        const s = document.getElementById('t').style;
        const out = [];

        s.top = '0';
        s.top = '0deg';
        s.top = 'none';
        out.push(s.top);

        s.inset = '0 5px';
        s.inset = 'none';
        out.push(s.inset);

        s.width = '100px';
        s.width = '-10px';
        s.width = 'none';
        s.width = 'min-content max-content';
        out.push(s.width);

        s.minBlockSize = 'fit-content(20px)';
        s.minBlockSize = '-5px';
        out.push(s.minBlockSize);

        s.maxWidth = 'min-content';
        s.maxWidth = 'auto';
        s.maxWidth = '-1px';
        out.push(s.maxWidth);

        s.gridColumnStart = '\\31st';
        s.gridColumnStart = 'first span 1';
        out.push(s.gridColumnStart);

        s.all = 'revert-layer';
        s.all = 'none';
        s.all = 'auto';
        out.push(s.all);

        out.join('|')
        "#,
    );
    assert_eq!(
        res,
        r"0px|0px 5px|100px|fit-content(20px)|min-content|\31 st|revert-layer"
    );
}

#[test]
fn get_computed_style_resolves_calc_preserves_intrinsic_max_and_evaluates_sibling_index() {
    let mut rt = make_rt(
        r#"<!doctype html>
        <style>
          #parent { font-size: 20px; width: 400px; display: none; }
          #c1 {
            font-size: 20px;
            top: calc(2em + 5px);
            left: calc(50% - 1em);
            width: calc(10px - 2em);
            max-width: min-content;
            max-height: fit-content(calc(10% + 1em));
            flex-basis: fit-content(calc(25% + 0.5em));
            grid-template-columns: calc(1em + 4px) fit-content(calc(20% + 1em));
          }
          .sib { grid-column-start: calc(sibling-index() + 1); }
        </style>
        <body>
          <div id="parent">
            <div id="c1" class="sib"></div>
            <div id="c2" class="sib"></div>
            <div id="c3" class="sib"></div>
          </div>
        </body>"#,
    );
    let res = eval_str(
        &mut rt,
        r#"
        const cs = getComputedStyle(document.getElementById('c1'));
        const s1 = getComputedStyle(document.getElementById('c1')).gridColumnStart;
        const s2 = getComputedStyle(document.getElementById('c2')).gridColumnStart;
        const s3 = getComputedStyle(document.getElementById('c3')).gridColumnStart;
        [
          cs.top,
          cs.left,
          cs.width,
          cs.maxWidth,
          cs.maxHeight,
          cs.flexBasis,
          cs.gridTemplateColumns,
          s1,
          s2,
          s3,
        ].join('|')
        "#,
    );
    assert_eq!(
        res,
        "45px|calc(50% - 20px)|0px|min-content|fit-content(calc(10% + 20px))|fit-content(calc(25% + 10px))|24px fit-content(calc(20% + 20px))|2|3|4"
    );
}

#[test]
fn insert_rule_validates_layer_import_rules_all_reset_and_anonymous_grid_text_height() {
    let mut rt = make_rt(
        r#"<!doctype html>
        <style id="s">
          @import url("theme.css") layer(base.ui) supports(display: grid) screen and (min-width: 100px);
          #bidi { --custom: keep; color: rgb(255, 0, 0); all: initial; }
          #grid { display: grid; width: 160px; font-size: 20px; line-height: 24px; }
        </style>
        <body>
          <bdo id="bidi" dir="rtl">ABC</bdo>
          <div id="grid">Anonymous Grid Item</div>
        </body>"#,
    );
    let res = eval_str(
        &mut rt,
        r#"
        const sheet = document.getElementById('s').sheet;
        const imp = sheet.cssRules[0];
        const badRules = ['@layer;', '@layer a, b {}', '@layer initial;'];
        const codes = badRules.map(rule => {
          try {
            sheet.insertRule(rule, sheet.cssRules.length);
            return 'ok';
          } catch (e) {
            return `${e.name}:${e.code}`;
          }
        });
        sheet.insertRule('@layer utilities.spacing;', sheet.cssRules.length);

        const bs = getComputedStyle(document.getElementById('bidi'));
        const gh = Math.round(document.getElementById('grid').getBoundingClientRect().height);
        [
          imp.href,
          imp.layerName,
          imp.supportsText,
          codes.join(','),
          bs.direction,
          bs.unicodeBidi,
          bs.getPropertyValue('--custom').trim(),
          gh >= 20,
        ].join('|')
        "#,
    );
    assert_eq!(
        res,
        "theme.css|base.ui|display: grid|SyntaxError:12,SyntaxError:12,SyntaxError:12|rtl|bidi-override|keep|true"
    );
}

#[test]
fn review_regressions_important_all_var_shorthand_computed_spacing_oof_grid_and_at_rules() {
    let mut rt = make_rt(
        r#"<!doctype html>
        <style id="s">
          @layer pre;
          @import url(data:text/css;base64,ZGl2e30=) supports(display: grid);
          .rule-before { color: green; }
          @import "ignored-after-style.css";
          @media screen { @import "ignored-nested.css"; }
          #rtl_parent { direction: rtl; }
          #unset_dir { direction: ltr; direction: unset; }
          #wk {
            display: flex;
            -webkit-flex-direction: column;
            -webkit-align-items: center;
            -webkit-justify-content: flex-end;
            -webkit-order: 7;
            gap: 24px;
            row-gap: normal;
          }
          #wk2 { gap: normal 14px; -webkit-flex-direction: inherit; }
          #prec {
            display: none;
            font-size: 16px;
            top: calc(0.2em + 0.1em);
            grid-template-columns: calc(0.2em + 0.1em);
          }
          @layer foo\.bar {
            #escaped_layer { width: 123px; }
          }
          #pending_rm { display: grid; row-gap: 6px; column-gap: 8px; }
        </style>
        <style id="comment_imp">/* license banner */ @import "a.css";</style>
        <body>
          <div id="imp_attr" style="margin-top: 10px !important; margin: 5px"></div>
          <div id="all_box"></div>
          <div id="var_partial" style="--x: 8px; margin: var(--x); margin-top: 10px"></div>
          <div id="sp" style="direction: rtl; margin: 4px 8px 12px 16px; padding: 2px 6px"></div>
          <div id="max_box"></div>
          <div id="g_one" style="display:grid;width:200px;font-size:20px;line-height:24px">Oneline</div>
          <div id="g_oof" style="display:grid;width:200px;font-size:20px;line-height:24px">Two <span style="position:absolute"></span>lines</div>
          <div id="rtl_parent"><div id="unset_dir"></div></div>
          <div id="wk"><div id="wk2"></div></div>
          <div id="prec"></div>
          <svg id="bad_vb" viewBox="0 0 0 0"></svg>
          <div id="interleaved" style="margin-top: 1px; margin-inline-start: 20px; margin-right: 1px; margin-bottom: 1px; margin-left: 1px"></div>
          <div id="mapped_override" style="margin: 1px; margin-inline-start: 20px; margin-left: 3px"></div>
          <div id="escaped_layer" style="display: none"></div>
          <div id="no_all" style="width: 100px; color: rgb(255, 0, 0)"></div>
          <div id="all_override" style="all: initial; color: rgb(0, 128, 0)"></div>
          <div id="pending_rm" style="--g: 10px 24px; gap: var(--g)"></div>
          <div id="max_fc" style="width: 400px; max-width: fit-content(100px); font-size: 16px">aa bb cc dd ee ff gg hh ii jj kk ll mm nn</div>
        </body>"#,
    );
    let res = eval_str(
        &mut rt,
        r#"
        const out = [];

        // P1-1: Declaration-block `!important` preserved across shorthand & unrelated CSSOM writes,
        // while imperative `setProperty` overwrites it.
        const ia = document.getElementById('imp_attr');
        out.push(
          ia.style.marginTop,
          ia.style.getPropertyPriority('margin-top'),
          ia.style.marginRight,
          ia.style.margin
        );
        ia.style.color = 'rgb(1, 2, 3)';
        out.push(getComputedStyle(ia).marginTop, getComputedStyle(ia).marginRight);
        ia.style.setProperty('margin', '5px');
        out.push(ia.style.marginTop, ia.style.getPropertyPriority('margin-top'), ia.style.margin);

        // P1-2: `el.style.all = "initial"` clears prior non-excluded props and subsequent overrides win.
        const ab = document.getElementById('all_box');
        ab.style.color = 'rgb(255, 0, 0)';
        ab.style.direction = 'rtl';
        ab.style.unicodeBidi = 'bidi-override';
        ab.style.setProperty('--tok', '99');
        ab.style.all = 'initial';
        out.push(ab.style.color, ab.style.direction, ab.style.unicodeBidi, ab.style.getPropertyValue('--tok'), ab.style.all);
        ab.style.color = 'rgb(0, 0, 255)';
        out.push(ab.style.all, getComputedStyle(ab).color);

        // P1-3: Partial override after `var()` shorthand preserves `var(--x)` in cascade on remaining longhands
        // and enumerates constituent longhand names via `length` / `item(i)`.
        const vp = document.getElementById('var_partial');
        vp.style.color = 'rgb(10, 20, 30)';
        const vps = getComputedStyle(vp);
        out.push(
          vp.style.margin,
          vp.style.marginTop,
          vp.style.marginRight,
          vps.marginTop,
          vps.marginRight,
          vps.marginBottom,
          vps.marginLeft
        );
        const vi = document.createElement('div');
        vi.style.margin = 'var(--m)';
        out.push(vi.style.length, vi.style.item(0), vi.style.item(3));

        // P1-4: `getComputedStyle` on `margin*` / `padding*` shorthands & logical longhands + no `max-size` collapsing in `cssText`.
        const sp = getComputedStyle(document.getElementById('sp'));
        out.push(sp.margin, sp.padding, sp.marginBlock, sp.marginInline, sp.paddingInlineStart);
        const mb = document.getElementById('max_box');
        mb.style.maxWidth = '100px';
        mb.style.maxHeight = '200px';
        out.push(mb.style.cssText, mb.style.getPropertyValue('max-size'));

        // P1-5: Out-of-flow child splits surrounding text into 2 anonymous grid rows.
        const h1 = Math.round(document.getElementById('g_one').getBoundingClientRect().height);
        const h2 = Math.round(document.getElementById('g_oof').getBoundingClientRect().height);
        out.push(h2 >= h1 * 2 - 2);

        // P1-6: `direction: unset` inherits RTL from parent.
        out.push(getComputedStyle(document.getElementById('unset_dir')).direction);

        // P2-7: Unquoted `url(data:...;base64,...)` `@import`, ignored post-rule `@import`, and `HierarchyRequestError` (code 3).
        const sheet = document.getElementById('s').sheet;
        out.push(sheet.cssRules[1].href.startsWith('data:text/css;base64,'));
        let lateImportErr = 'ok';
        try {
          sheet.insertRule('@import "late.css";', 3);
        } catch (e) {
          lateImportErr = `${e.name}:${e.code}`;
        }
        sheet.insertRule('@import "after-layer.css";', 1);
        out.push(lateImportErr, sheet.cssRules[1].href);

        // P2-8 & P2-9: `row-gap: normal`, `gap: normal 14px`, and `-webkit-flex-*` / `-webkit-order` aliases.
        const wks = getComputedStyle(document.getElementById('wk'));
        const wk2s = getComputedStyle(document.getElementById('wk2'));
        out.push(wks.flexDirection, wks.alignItems, wks.justifyContent, wks.order, wks.rowGap, wks.columnGap, wk2s.rowGap, wk2s.columnGap, wk2s.flexDirection);

        // P2-10: `f32` rounding in `LengthVal::css_text` / `GridTrack::css_text` & zero `viewBox` fallback safety.
        const ps = getComputedStyle(document.getElementById('prec'));
        const svgr = document.getElementById('bad_vb').getBoundingClientRect();
        out.push(ps.top, ps.gridTemplateColumns, svgr.width > 0 && Number.isFinite(svgr.width));

        // Codex P2 regressions: interleaved logical/physical cascade order, partial override after
        // logical property, escaped `@layer` names, & `max-width: fit-content(100px)` own argument.
        const il = document.getElementById('interleaved');
        il.style.color = 'rgb(4, 5, 6)';
        out.push(getComputedStyle(il).marginLeft);
        const mo = document.getElementById('mapped_override');
        mo.style.color = 'rgb(7, 8, 9)';
        out.push(getComputedStyle(mo).marginLeft);
        out.push(getComputedStyle(document.getElementById('escaped_layer')).width);
        let escapedLayerRuleOk = false;
        try {
          sheet.insertRule('@layer \\31 st, foo\\.bar;', sheet.cssRules.length);
          escapedLayerRuleOk = true;
        } catch (_) {}
        out.push(escapedLayerRuleOk);
        const mfcW = Math.round(document.getElementById('max_fc').getBoundingClientRect().width);
        out.push(mfcW === 100);

        // Round-3 Codex P2s: removing `all` without wiping unrelated declarations & removing one
        // longhand of a pending `var()` shorthand without wiping remaining pending longhands.
        const na = document.getElementById('no_all');
        const naRemoved = na.style.removeProperty('all');
        out.push(naRemoved, na.style.width, na.style.color);
        const ao = document.getElementById('all_override');
        ao.style.all = '';
        out.push(ao.style.color, getComputedStyle(ao).color);
        const pr = document.getElementById('pending_rm');
        pr.style.removeProperty('row-gap');
        const prs = getComputedStyle(pr);
        out.push(pr.style.length, prs.rowGap, prs.columnGap);

        // Round-4 Codex P2: leading CSS comment before `@import` must not block subsequent `@import` in `insertRule`.
        const csheet = document.getElementById('comment_imp').sheet;
        csheet.insertRule('@import "b.css";', 1);
        out.push(csheet.cssRules[1].href);

        // Round-5 Codex P2: `!important` ownership preserved across overlapping pending `var()` shorthands.
        const ov1 = document.createElement('div');
        ov1.style.cssText = '--a: 1 / 2 / 3 / 4; --r: 5 / 6; grid-area: var(--a) !important; grid-row: var(--r)';
        document.body.appendChild(ov1);
        const ov1s = getComputedStyle(ov1);
        out.push(ov1s.gridRowStart, ov1s.gridRowEnd, ov1s.gridColumnStart, ov1s.gridColumnEnd);
        const ov2 = document.createElement('div');
        ov2.style.cssText = '--a: 1 / 2 / 3 / 4; --r: 5 / 6; grid-row: var(--r) !important; grid-area: var(--a)';
        document.body.appendChild(ov2);
        const ov2s = getComputedStyle(ov2);
        out.push(ov2s.gridRowStart, ov2s.gridRowEnd, ov2s.gridColumnStart, ov2s.gridColumnEnd);

        out.join('|')
        "#,
    );
    assert_eq!(
        res,
        [
            // P1-1
            "10px",
            "important",
            "5px",
            "",
            "10px",
            "5px",
            "5px",
            "",
            "5px",
            // P1-2
            "initial",
            "rtl",
            "bidi-override",
            "99",
            "initial",
            "",
            "rgb(0, 0, 255)",
            // P1-3
            "",
            "10px",
            "",
            "10px",
            "8px",
            "8px",
            "8px",
            "4",
            "margin-top",
            "margin-left",
            // P1-4
            "4px 8px 12px 16px",
            "2px 6px",
            "4px 12px",
            "8px 16px",
            "6px",
            "max-width: 100px; max-height: 200px;",
            "100px 200px",
            // P1-5
            "true",
            // P1-6
            "rtl",
            // P2-7
            "true",
            "HierarchyRequestError:3",
            "after-layer.css",
            // P2-8 & P2-9
            "column",
            "center",
            "flex-end",
            "7",
            "normal",
            "24px",
            "normal",
            "14px",
            "column",
            // P2-10
            "4.8px",
            "4.8px",
            "true",
            // Codex P2s
            "1px",
            "3px",
            "123px",
            "true",
            "true",
            "",
            "100px",
            "rgb(255, 0, 0)",
            "rgb(0, 128, 0)",
            "rgb(0, 128, 0)",
            "2",
            "6px",
            "24px",
            "b.css",
            "1",
            "3",
            "2",
            "4",
            "5",
            "6",
            "2",
            "4",
        ]
        .join("|")
    );
}

#[test]
fn incremental_style_delta_updates_computed_styles_for_vars_attributes_and_siblings() {
    let mut rt = make_rt(
        r#"<!doctype html><style>
          :root { --ink: rgb(1, 2, 3); --bg: rgb(250, 250, 250); }
          body.flip { --ink: rgb(9, 8, 7); }
          .item { color: var(--ink); background: var(--bg); }
          .item .link { color: var(--ink); }
          #box.hot .child { font-weight: 700; }
          [data-state='on'] .child { padding-left: 7px; }
          .x + .b { width: 33px; }
          .x ~ .b .leaf { height: 21px; }
          input:checked + label { color: rgb(5, 6, 7); }
        </style>
        <body>
          <div id="box" class="item"><span class="child">c</span><span class="link">l</span></div>
          <div id="a" class="a">a</div>
          <div id="b" class="b">b<span class="leaf">x</span></div>
          <input id="cb" type="checkbox"><label id="lb">L</label>
        </body>"#,
    );
    let res = eval_str(
        &mut rt,
        r#"
        const byId = id => document.getElementById(id);
        const cs = id => getComputedStyle(byId(id));
        const out = [];
        out.push(cs('box').color, cs('box').backgroundColor);
        document.body.classList.add('flip');
        out.push(cs('box').color, cs('box').backgroundColor);
        document.documentElement.style.setProperty('--ink', 'rgb(4, 5, 6)');
        out.push(cs('box').color);
        document.body.classList.remove('flip');
        out.push(cs('box').color);
        byId('box').classList.add('hot');
        out.push(getComputedStyle(byId('box').firstElementChild).fontWeight);
        byId('box').dataset.state = 'on';
        out.push(getComputedStyle(byId('box').firstElementChild).paddingLeft);
        byId('a').className = 'x';
        out.push(cs('b').width, getComputedStyle(byId('b').firstElementChild).height);
        byId('cb').checked = true;
        out.push(cs('lb').color);
        out.join('|')
        "#,
    );
    assert_eq!(
        res,
        "rgb(1, 2, 3)|rgb(250, 250, 250)|rgb(9, 8, 7)|rgb(250, 250, 250)|rgb(9, 8, 7)|rgb(4, 5, 6)|700|7px|33px|21px|rgb(5, 6, 7)"
    );
}
