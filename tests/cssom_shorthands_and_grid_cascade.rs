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
