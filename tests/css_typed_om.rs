//! Integration tests for CSS Typed OM Level 1: value classes, numeric math,
//! transform components, `attributeStyleMap` / `computedStyleMap()`, and the
//! real inline/computed style and layout effects they produce.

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
fn css_style_value_constructors_parsing_and_unparsed_values() {
    let mut rt = make_rt("<!doctype html><body><div id='box'></div>");
    let result = eval_str(
        &mut rt,
        r#"
        const out = [];
        out.push(typeof CSSStyleValue, typeof CSSUnitValue, typeof CSSMathSum, typeof CSSTransformValue);
        const px = CSS.px(5);
        out.push(px.constructor.name, px.value, px.unit, String(px), Object.prototype.toString.call(px));
        const pct = CSS.percent(50);
        out.push(pct.value, pct.unit, String(pct));
        const num = CSS.number(2.5);
        out.push(num.value, num.unit, String(num));
        const fromString = new CSSUnitValue('5', 'PX');
        out.push(fromString.value, fromString.unit, String(fromString));
        const kw = new CSSKeywordValue('block');
        out.push(kw.value, String(kw));
        out.push(String(new CSSKeywordValue('two words')));
        kw.value = 'flex';
        out.push(kw.value, String(kw));
        const w = CSSStyleValue.parse('width', '25px');
        out.push(w instanceof CSSUnitValue, w instanceof CSSNumericValue, w instanceof CSSStyleValue,
            w.value, w.unit, String(w));
        const display = CSSStyleValue.parse('display', 'block');
        out.push(display.constructor.name, String(display));
        const color = CSSStyleValue.parse('color', 'red');
        out.push(color.constructor.name, String(color));
        const custom = CSSStyleValue.parse('--x', '5px');
        out.push(custom.constructor.name, String(custom));
        const image = CSSStyleValue.parse('background-image', 'url(a.png)');
        out.push(image.constructor.name, String(image), image instanceof CSSImageValue);
        const transform = CSSStyleValue.parse('transform', 'translate(5px, 6px) rotate(45deg)');
        out.push(transform.constructor.name, transform.length, transform.is2D, String(transform));
        const all = CSSStyleValue.parseAll('width', '25px');
        out.push(Array.isArray(all), all.length, String(all[0]));
        const u = new CSSUnparsedValue(['a', 'b']);
        out.push(u.length, u[0], u[1], String(u), [...u].join(','));
        u[0] = 'x';
        out.push(u[0], u.length);
        const v = new CSSVariableReferenceValue('--x', new CSSUnparsedValue(['2px']));
        out.push(v.variable, String(v.fallback), String(v), Object.prototype.toString.call(v),
            v instanceof CSSStyleValue, new CSSVariableReferenceValue('--x').fallback === null);
        const u2 = new CSSUnparsedValue(['1px', v, ' solid']);
        out.push(String(u2), u2[1].constructor.name);
        const pos = new CSSPositionValue(CSS.px(10), CSS.px(20));
        out.push(pos.constructor.name, String(pos.x), String(pos.y), String(pos));
        const errs = [];
        for (const run of [
            () => new CSSUnitValue(5, 'bogus'),
            () => new CSSUnitValue(5),
            () => new CSSUnitValue(NaN, 'px'),
            () => new CSSKeywordValue(''),
            () => new CSSUnitValue(5, ''),
            () => CSSUnitValue(5, 'px'),
            () => CSSStyleValue.parse('width', 'bogus'),
            () => CSSStyleValue.parse('display', 'bogus'),
            () => CSSStyleValue.parse('transform', 'translate('),
            () => CSSStyleValue.parseAll('width', 'bogus'),
            () => new CSSVariableReferenceValue('x'),
            () => new CSSUnparsedValue(),
            () => new CSSPositionValue('10px', '20px'),
            () => new CSSStyleValue(),
        ]) {
            try { run(); errs.push('ok'); } catch (e) { errs.push(e.name); }
        }
        out.push(errs.join(','));
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "function|function|function|function",
            "|CSSUnitValue|5|px|5px|[object CSSUnitValue]",
            "|50|percent|50%",
            "|2.5|number|2.5",
            "|5|px|5px",
            "|block|block",
            "|two\\ words",
            "|flex|flex",
            "|true|true|true|25|px|25px",
            "|CSSKeywordValue|block",
            "|CSSStyleValue|red",
            "|CSSUnparsedValue|5px",
            "|CSSImageValue|url(\"a.png\")|true",
            "|CSSTransformValue|2|true|translate(5px, 6px) rotate(45deg)",
            "|true|1|25px",
            "|2|a|b|a/**/b|a,b",
            "|x|2",
            "|--x|2px|[object CSSVariableReferenceValue]|[object CSSVariableReferenceValue]|false|true",
            "|1px/**/var(--x,2px) solid|CSSVariableReferenceValue",
            "|CSSPositionValue|10px|20px|10px 20px",
            "|TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
        )
    );
}

#[test]
fn css_numeric_math_conversion_and_parse() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const out = [];
        const addSame = CSS.px(10).add(CSS.px(5));
        out.push(addSame.constructor.name, String(addSame), addSame.value, addSame.unit);
        const add = CSS.px(10).add(CSS.em(2));
        out.push(add.constructor.name, add.operator, add.values.length, String(add.values[0]),
            String(add.values[1]), String(add));
        out.push(String(CSS.px(10).sub(CSS.px(3))));
        const subMixed = CSS.px(10).sub(CSS.em(2));
        out.push(subMixed.constructor.name, String(subMixed));
        out.push(String(CSS.px(10).mul(CSS.number(2))));
        out.push(CSS.px(10).mul(CSS.px(2)).constructor.name, String(CSS.px(10).mul(CSS.px(2))));
        out.push(String(CSS.px(10).div(CSS.number(2))));
        out.push(CSS.px(10).div(CSS.px(2)).constructor.name, String(CSS.px(10).div(CSS.px(2))));
        const sum = new CSSMathSum(CSS.px(1), CSS.px(2));
        out.push(sum.constructor.name, sum.operator, sum.values.length, String(sum));
        const product = new CSSMathProduct(CSS.px(2), CSS.number(3));
        out.push(product.constructor.name, product.operator, String(product));
        const min = new CSSMathMin(CSS.px(1), CSS.px(2));
        out.push(min.constructor.name, min.operator, String(min));
        const max = new CSSMathMax(CSS.px(1), CSS.em(2));
        out.push(max.constructor.name, max.operator, String(max));
        const neg = new CSSMathNegate(CSS.px(5));
        const inv = new CSSMathInvert(CSS.number(2));
        out.push(String(neg), neg.operator, String(neg.value), String(inv), inv.operator, String(inv.value));
        const nested = new CSSMathSum(CSS.px(1), new CSSMathProduct(CSS.number(2), CSS.px(3)));
        out.push(String(nested));
        const errs = [];
        for (const run of [
            () => new CSSMathSum(),
            () => new CSSMathSum('bogus'),
            () => new CSSMathNegate(),
        ]) {
            try { run(); errs.push('ok'); } catch (e) { errs.push(e.name); }
        }
        out.push(errs.join(','));
        const p1 = CSSNumericValue.parse('10px');
        out.push(p1.constructor.name, p1.value, p1.unit, String(p1));
        out.push(CSSNumericValue.parse('50%').unit, String(CSSNumericValue.parse('50%')));
        const p3 = CSSNumericValue.parse('calc(10px + 20px)');
        out.push(p3.constructor.name, String(p3));
        const p4 = CSSNumericValue.parse('calc(10px + 2em)');
        out.push(p4.constructor.name, p4.operator, String(p4));
        out.push(CSSNumericValue.parse('min(10px, 20px)').constructor.name, String(CSSNumericValue.parse('min(10px, 20px)')));
        const p6 = CSSNumericValue.parse('max(10px, 2em)');
        out.push(p6.constructor.name, p6.operator, String(p6));
        out.push(CSSNumericValue.parse('clamp(1px, 2px, 3px)').constructor.name, String(CSSNumericValue.parse('clamp(1px, 2px, 3px)')));
        const parseErrs = [];
        for (const s of ['foo', 'translate(1px)', '10px + 20px']) {
            try { CSSNumericValue.parse(s); parseErrs.push('ok'); } catch (e) { parseErrs.push(e.name); }
        }
        out.push(parseErrs.join(','));
        out.push(String(CSS.px(96).to('in')), String(CSS.s(1).to('ms')), String(CSS.deg(180).to('turn')),
            String(CSS.turn(1).to('grad')));
        out.push(Math.round(CSS.deg(90).to('rad').value * 1000) / 1000);
        let toErr = '';
        try { CSS.px(1).to('em'); } catch (e) { toErr = e.name; }
        out.push(toErr);
        out.push(CSS.px(10).equals(CSS.px(10)), CSS.px(10).equals(CSS.px(11)),
            CSS.px(96).equals(CSS.in(1)), CSS.px(10).add(CSS.px(5)).equals(CSS.px(15)));
        const toSum = CSS.px(10).add(CSS.em(2)).toSum('px', 'em');
        out.push(toSum.constructor.name, String(toSum));
        out.push(String(CSS.px(96).toSum('in')));
        const minMethod = CSS.px(1).min(CSS.px(2));
        out.push(minMethod.constructor.name, String(minMethod));
        const maxMethod = CSS.px(1).max(CSS.em(2));
        out.push(maxMethod.constructor.name, String(maxMethod));
        const type = CSS.px(10).add(CSS.em(2)).type();
        out.push(type.length, typeof type);
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "CSSUnitValue|15px|15|px",
            "|CSSMathSum|sum|2|10px|2em|calc(10px + 2em)",
            "|7px",
            "|CSSMathSum|calc(10px - 2em)",
            "|20px",
            "|CSSMathProduct|calc(10px * 2px)",
            "|5px",
            "|CSSMathProduct|calc(10px / 2px)",
            "|CSSMathSum|sum|2|calc(1px + 2px)",
            "|CSSMathProduct|product|calc(2px * 3)",
            "|CSSMathMin|min|min(1px, 2px)",
            "|CSSMathMax|max|max(1px, 2em)",
            "|calc(-5px)|negate|5px|calc(1 / 2)|invert|2",
            "|calc(1px + (2 * 3px))",
            "|SyntaxError,TypeError,TypeError",
            "|CSSUnitValue|10|px|10px",
            "|percent|50%",
            "|CSSMathSum|calc(30px)",
            "|CSSMathSum|sum|calc(10px + 2em)",
            "|CSSUnitValue|10px",
            "|CSSMathMax|max|max(10px, 2em)",
            "|CSSUnitValue|2px",
            "|SyntaxError,SyntaxError,SyntaxError",
            "|1in|1000ms|0.5turn|400grad",
            "|1.571",
            "|TypeError",
            "|true|false|true|true",
            "|CSSMathSum|calc(10px + 2em)",
            "|calc(1in)",
            "|CSSUnitValue|1px",
            "|CSSMathMax|max(1px, 2em)",
            "|1|object"
        )
    );
}

#[test]
fn css_transform_typed_om_components_and_matrices() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const out = [];
        const tr = new CSSTranslate(CSS.px(10), CSS.px(20));
        out.push(tr.constructor.name, tr.x.value, tr.y.value, tr.z.value, tr.is2D, String(tr));
        const m = tr.toMatrix();
        out.push(m.constructor.name, m.e, m.f, m.is2D);
        tr.x = CSS.px(9);
        tr.y = CSS.px(8);
        out.push(String(tr), tr.x.value);
        const tr3 = new CSSTranslate(CSS.px(10), CSS.px(20), CSS.px(30));
        out.push(tr3.is2D, String(tr3), tr3.toMatrix().is2D);
        const r = new CSSRotate(CSS.deg(45));
        out.push(r.x.value, r.y.value, r.z.value, r.angle.unit, r.is2D, String(r));
        const r3 = new CSSRotate(CSS.number(1), CSS.number(0), CSS.number(0), CSS.deg(45));
        out.push(r3.is2D, String(r3));
        const rm = r3.toMatrix();
        out.push(Math.round(rm.d * 1000) / 1000);
        const sc = new CSSScale(2, 3);
        out.push(sc.x.value, sc.y.value, sc.z.value, sc.is2D, String(sc));
        const sc3 = new CSSScale(CSS.number(2), CSS.number(3), CSS.number(4));
        out.push(sc3.is2D, String(sc3), sc3.toMatrix().is2D);
        const sk = new CSSSkew(CSS.deg(10), CSS.deg(20));
        out.push(sk.is2D, String(sk));
        const pe = new CSSPerspective(CSS.px(100));
        out.push(pe.length.value, pe.is2D, String(pe));
        const mtx = new CSSMatrixComponent(new DOMMatrix([1, 0, 0, 1, 10, 20]));
        out.push(mtx.matrix.e, mtx.is2D, String(mtx));
        const list = new CSSTransformValue([new CSSTranslate(CSS.px(5), CSS.px(6)), new CSSRotate(CSS.deg(45))]);
        out.push(list.length, list instanceof CSSStyleValue, list.is2D, String(list));
        const lm = list.toMatrix();
        out.push(lm.constructor.name, Math.round(lm.a * 1000) / 1000, Math.round(lm.b * 1000) / 1000,
            lm.e, lm.f, lm.is2D);
        const entries = [];
        for (const [i, component] of list.entries()) entries.push(i + ':' + component.constructor.name);
        out.push(entries.join(','));
        list[0] = new CSSScale(2, 3);
        out.push(String(list[0]), String(list));
        const parsed = CSSStyleValue.parse('transform',
            'translate3d(1px, 2px, 3px) rotate3d(1, 0, 0, 45deg) scale3d(1, 2, 3)');
        out.push(parsed.length, parsed.is2D, String(parsed));
        out.push(CSSStyleValue.parse('transform', 'none').constructor.name,
            String(CSSStyleValue.parse('transform', 'none')));
        const errs = [];
        for (const run of [
            () => new CSSTransformValue([]),
            () => new CSSTransformValue([CSS.px(1)]),
            () => new CSSPerspective('10px'),
            () => new CSSMatrixComponent([1, 0, 0, 1, 0, 0]),
            () => new CSSRotate(45),
        ]) {
            try { run(); errs.push('ok'); } catch (e) { errs.push(e.name); }
        }
        out.push(errs.join(','));
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "CSSTranslate|10|20|0|true|translate(10px, 20px)",
            "|DOMMatrix|10|20|true",
            "|translate(9px, 8px)|9",
            "|false|translate3d(10px, 20px, 30px)|false",
            "|0|0|1|deg|true|rotate(45deg)",
            "|false|rotate3d(1, 0, 0, 45deg)",
            "|0.707",
            "|2|3|1|true|scale(2, 3)",
            "|false|scale3d(2, 3, 4)|false",
            "|true|skew(10deg, 20deg)",
            "|100|false|perspective(100px)",
            "|10|true|matrix(1, 0, 0, 1, 10, 20)",
            "|2|true|true|translate(5px, 6px) rotate(45deg)",
            "|DOMMatrix|0.707|0.707|5|6|true",
            "|0:CSSTranslate,1:CSSRotate",
            "|scale(2, 3)|scale(2, 3) rotate(45deg)",
            "|3|false|translate3d(1px, 2px, 3px) rotate3d(1, 0, 0, 45deg) scale3d(1, 2, 3)",
            "|CSSKeywordValue|none",
            "|TypeError,TypeError,TypeError,TypeError,TypeError"
        )
    );
}

#[test]
fn attribute_and_computed_style_maps_change_real_styles_and_layout() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          #box { width: 20px; height: 10px; color: rgb(1, 2, 3); opacity: 0.5; z-index: 3;
                 transform: translate(5px, 6px) rotate(45deg); --custom: 7px; }
        </style></head><body>
          <div id="box"></div>
          <div id="grow" style="height:10px"></div>
          <div id="after"></div>
          <svg id="svg" width="10" height="10"><rect id="rect" width="5" height="5"/></svg>
          <math id="math"></math>
        </body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const box = document.getElementById('box');
        const map = box.attributeStyleMap;
        const out = [];
        out.push(map === box.attributeStyleMap, map instanceof StylePropertyMap,
            map instanceof StylePropertyMapReadOnly);
        out.push(map.get('width') === undefined, map.has('width'), map.size,
            Array.from(map.keys()).length);
        map.set('margin-left', '12px');
        out.push(box.style.marginLeft, String(map.get('margin-left')), map.has('margin-left'));
        map.set('width', CSS.px(33));
        const w = map.get('width');
        out.push(box.style.width, getComputedStyle(box).width, w.constructor.name,
            w.value, w.unit, String(w));
        map.set('opacity', CSS.number(0.25));
        out.push(box.style.opacity, getComputedStyle(box).opacity, String(map.get('opacity')));
        map.set('transform', CSSStyleValue.parse('transform', 'translate(1px, 2px)'));
        out.push(box.style.transform, String(map.get('transform')),
            map.get('transform').constructor.name);
        map.set('margin', '1px 2px');
        out.push(box.style.margin, box.style.marginTop, String(map.get('margin')),
            String(map.get('margin-top')));
        map.set('--foo', '5px');
        out.push(box.style.getPropertyValue('--foo'), map.get('--foo').constructor.name,
            String(map.get('--foo')));
        map.set('background-image', 'url(a.png)');
        map.append('background-image', CSSStyleValue.parse('background-image', 'url(b.png)'));
        out.push(box.style.backgroundImage, map.getAll('background-image').length,
            map.getAll('background-image').map(String).join(';'));
        map.set('animation-name', 'fade');
        map.append('animation-name', 'slide');
        map.set('filter', 'blur(1px)');
        map.append('filter', 'brightness(2)');
        out.push(box.style.animationName, box.style.filter);
        map.delete('margin-left');
        out.push(map.has('margin-left'), box.style.marginLeft);
        map.set('z-index', '9');
        map.clear();
        out.push(map.size, box.style.cssText);
        // Layout effect: a style map height changes the flow.
        const grow = document.getElementById('grow');
        const after = document.getElementById('after');
        const g0 = grow.getBoundingClientRect();
        const a0 = after.getBoundingClientRect();
        grow.attributeStyleMap.set('height', CSS.px(30));
        const g1 = grow.getBoundingClientRect();
        const a1 = after.getBoundingClientRect();
        out.push(Math.round(g1.height - g0.height), Math.round(a1.top - a0.top));
        // Computed map is read-only and returns typed computed values.
        const c = box.computedStyleMap();
        out.push(c instanceof StylePropertyMapReadOnly, c instanceof StylePropertyMap,
            c === box.computedStyleMap());
        out.push(c.get('width').constructor.name, String(c.get('width')),
            c.get('display').constructor.name, String(c.get('display')),
            c.get('color').constructor.name, String(c.get('color')),
            c.get('opacity').constructor.name, String(c.get('opacity')));
        const ct = c.get('transform');
        out.push(ct.constructor.name, ct.length, String(ct).startsWith('matrix('));
        const cu = c.get('--custom');
        out.push(cu.constructor.name, String(cu), c.get('--nope') === undefined,
            c.has('width'), c.has('--nope'));
        const entries = Array.from(c.entries());
        const widthEntry = entries.find(e => e[0] === 'width');
        out.push(Array.isArray(widthEntry[1]), widthEntry[1].length,
            String(widthEntry[1][0]), widthEntry[1][0].constructor.name);
        out.push(c.size === Array.from(c.keys()).length, Array.from(c.keys()).includes('width'));
        out.push(c.getAll('width').map(String).join(','), c.getAll('width')[0].constructor.name);
        let setErr = '';
        try { c.set('width', '1px'); } catch (e) { setErr = e instanceof TypeError ? 'TypeError' : e.name; }
        out.push(setErr);
        // Invalid style-map operations throw TypeError and leave the style intact.
        const errs = [];
        for (const run of [
            () => map.set('width', 'bogus'),
            () => map.set('marginLeft', '5px'),
            () => map.set('margin-left', CSS.number(1)),
            () => map.set('not-a-prop', '1px'),
            () => map.get('marginLeft'),
            () => map.append('width', '5px'),
        ]) {
            try { run(); errs.push('ok'); } catch (e) { errs.push(e.name); }
        }
        out.push(errs.join(','));
        // SVG and MathML elements expose element style maps too.
        const rect = document.getElementById('rect');
        const math = document.getElementById('math');
        out.push(typeof rect.attributeStyleMap, typeof rect.computedStyleMap,
            typeof math.attributeStyleMap, typeof math.computedStyleMap);
        rect.attributeStyleMap.set('opacity', '0.5');
        out.push(rect.style.opacity, String(rect.computedStyleMap().get('opacity')));
        math.attributeStyleMap.set('color', 'red');
        out.push(math.style.color, math.attributeStyleMap.get('color').constructor.name,
            String(math.attributeStyleMap.get('color')));
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "true|true|true",
            "|true|false|0|0",
            "|12px|12px|true",
            "|33px|33px|CSSUnitValue|33|px|33px",
            "|0.25|0.25|0.25",
            "|translate(1px, 2px)|translate(1px, 2px)|CSSTransformValue",
            "|1px 2px|1px|1px 2px|1px",
            "|5px|CSSUnparsedValue|5px",
            "|url(\"a.png\"), url(\"b.png\")|2|url(\"a.png\");url(\"b.png\")",
            "|fade, slide|blur(1px) brightness(2)",
            "|false|",
            "|0|",
            "|20|20",
            "|true|false|true",
            "|CSSUnitValue|20px|CSSKeywordValue|block|CSSStyleValue|rgb(1, 2, 3)|CSSUnitValue|0.5",
            "|CSSTransformValue|1|true",
            "|CSSUnparsedValue|7px|true|true|false",
            "|true|1|20px|CSSUnitValue",
            "|true|true",
            "|20px|CSSUnitValue",
            "|TypeError",
            "|TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
            "|object|function|object|function",
            "|0.5|0.5",
            "|red|CSSStyleValue|red"
        )
    );
}

#[test]
fn to_matrix_rejects_unresolved_percentages() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const check = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        const tr = new CSSTranslate(CSS.percent(50), CSS.px(0));
        const try_ = new CSSTranslate(CSS.px(0), CSS.percent(50));
        const list = new CSSTransformValue([tr]);
        [check(() => tr.toMatrix()), check(() => try_.toMatrix()), check(() => list.toMatrix())].join('|')
        "#,
    );
    assert_eq!(result, "TypeError|TypeError|TypeError");
}

#[test]
fn css_math_negate_preserves_type_and_invert_negates() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const neg = new CSSMathNegate(CSS.px(5));
        const inv = new CSSMathInvert(CSS.px(5));
        const sum = neg.add(CSS.px(10));
        [neg.type().length, inv.type().length, sum.constructor.name].join('|')
        "#,
    );
    assert_eq!(result, "1|-1|CSSMathSum");
}

#[test]
fn numeric_arithmetic_accepts_variadic_operands() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const check = fn => { try { return String(fn()); } catch (e) { return e.name; } };
        [
            check(() => CSS.px(1).add()),
            check(() => CSS.px(1).add(CSS.px(2), CSS.px(3))),
            check(() => CSS.px(10).sub(CSS.px(2), CSS.px(3))),
            check(() => CSS.px(2).mul(3, 4)),
            check(() => CSS.px(24).div(2, 3)),
            check(() => CSS.px(1).add(CSS.px(2), CSS.deg(3))),
        ].join('|')
        "#,
    );
    assert_eq!(result, "1px|6px|5px|24px|4px|TypeError");
}

#[test]
fn clamp_numeric_parse_preserves_minimum_precedence() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        [
            String(CSSNumericValue.parse('clamp(100px, 50px, 10px)')),
            String(CSSNumericValue.parse('clamp(10px, 50px, 100px)')),
            String(CSSNumericValue.parse('clamp(10px, 200px, 100px)')),
            String(CSSNumericValue.parse('clamp(10px, 5px, 100px)')),
        ].join('|')
        "#,
    );
    assert_eq!(result, "100px|50px|100px|10px");
}

#[test]
fn transform_value_preserves_live_component_references() {
    let mut rt = make_rt("<!doctype html><body><div id='box'></div></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const el = document.getElementById('box');
        const orig = new CSSTranslate(CSS.px(10), CSS.px(0));
        const tv = new CSSTransformValue([orig]);
        const sameRef = tv[0] === orig;
        const sameIter = [...tv][0] === orig;
        tv[0].x = CSS.px(20);
        const afterMut = tv.toMatrix().e;
        orig.x = CSS.px(35);
        const afterOrigMut = tv.toMatrix().e;
        el.attributeStyleMap.set('transform', tv);
        const mapped = el.attributeStyleMap.get('transform').toMatrix().e;
        const other = new CSSTranslate(CSS.px(50), CSS.px(0));
        tv[0] = other;
        const replacedRef = tv[0] === other;
        other.x = CSS.px(60);
        const afterOtherMut = tv.toMatrix().e;
        [sameRef, sameIter, afterMut, afterOrigMut, mapped, replacedRef, afterOtherMut].join('|')
        "#,
    );
    assert_eq!(result, "true|true|20|35|35|true|60");
}

#[test]
fn style_property_map_set_and_append_are_variadic() {
    let mut rt = make_rt("<!doctype html><body><div id='box'></div></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const el = document.getElementById('box');
        const map = el.attributeStyleMap;
        const errName = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        map.set('animation-name', 'fade', 'slide');
        const afterSet = el.style.animationName;
        const getFirst = String(map.get('animation-name'));
        map.append('animation-name', 'a', 'b');
        const afterAppend = el.style.animationName;
        const getAll = map.getAll('animation-name').map(String).join(',');
        const badMulti = errName(() => map.set('width', '10px', '20px'));
        const badArg = errName(() => map.set('animation-name', 'one', 42));
        const unchanged = el.style.animationName;
        [afterSet, getFirst, afterAppend, getAll, badMulti, badArg, unchanged, el.style.width].join('|')
        "#,
    );
    assert_eq!(
        result,
        "fade, slide|fade|fade, slide, a, b|fade,slide,a,b|TypeError|TypeError|fade, slide, a, b|"
    );
}

#[test]
fn numeric_to_reduces_convertible_math_expressions() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const errName = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        const sumPx = new CSSMathSum(CSS.px(1), CSS.px(2)).to('px').value;
        const addCm = CSS.px(1).add(CSS.cm(1)).to('px').value;
        const negPx = new CSSMathNegate(CSS.px(5)).to('px').value;
        const prodPx = CSS.px(5).mul(2).to('px').value;
        const badMix = errName(() => new CSSMathSum(CSS.px(1), CSS.percent(50)).to('px'));
        const badDim = errName(() => CSS.px(5).mul(CSS.px(2)).to('px'));
        [
            sumPx,
            Math.abs(addCm - (1 + 96 / 2.54)) < 1e-6,
            negPx,
            prodPx,
            badMix,
            badDim,
        ].join('|')
        "#,
    );
    assert_eq!(result, "3|true|-5|10|TypeError|TypeError");
}

#[test]
fn math_sum_to_sum_converts_and_rejects_incompatible() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const errName = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        const s = new CSSMathSum(CSS.cm(1), CSS.px(1)).toSum('px');
        const bad = errName(() => new CSSMathSum(CSS.cm(1), CSS.px(1)).toSum('s'));
        const mixed = new CSSMathSum(CSS.px(1), CSS.px(2), CSS.percent(50)).toSum('px', 'percent');
        [
            s.values.length,
            s.values[0].unit,
            Math.abs(s.values[0].value - (1 + 96 / 2.54)) < 1e-6,
            bad,
            mixed.values.length,
            mixed.values[0].value,
            mixed.values[1].value,
        ].join('|')
        "#,
    );
    assert_eq!(result, "1|px|true|TypeError|2|3|50");
}

#[test]
fn to_sum_without_arguments_combines_compatible_units() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const errName = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        const ser = v => v.toSum().values.map(String).join(',');
        const cmPx = new CSSMathSum(CSS.cm(1), CSS.px(1)).toSum().values;
        [
            ser(CSS.px(10)),
            ser(new CSSMathSum(CSS.px(1), CSS.px(2))),
            cmPx.length,
            cmPx[0].unit,
            Math.abs(cmPx[0].value - (96 / 2.54 + 1)) < 1e-6,
            ser(new CSSMathSum(CSS.px(10), CSS.percent(5))),
            ser(new CSSMathSum(CSS.px(10), CSS.percent(5), CSS.px(2))),
            ser(CSS.px(5).mul(2)),
            errName(() => CSS.px(5).mul(CSS.px(2)).toSum()),
            errName(() => new CSSMathMin(CSS.px(1), CSS.px(2)).toSum()),
        ].join('|')
        "#,
    );
    assert_eq!(
        result,
        "10px|3px|1|px|true|10px,5%|12px,5%|10px|TypeError|TypeError"
    );
}

#[test]
fn to_matrix_rejects_relative_and_contextual_units() {
    let mut rt = make_rt("<!doctype html><body></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const check = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };
        [
            check(() => new CSSTranslate(CSS.em(1), CSS.px(0)).toMatrix()),
            check(() => new CSSTranslate(CSS.rem(1), CSS.px(0)).toMatrix()),
            check(() => new CSSTranslate(CSS.vw(10), CSS.px(0)).toMatrix()),
            check(() => new CSSTranslate(CSS.px(0), CSS.vh(10)).toMatrix()),
            check(() => new CSSTranslate(CSS.cqw(10), CSS.px(0)).toMatrix()),
            check(() => new CSSPerspective(CSS.em(10)).toMatrix()),
            check(() => new CSSTranslate(CSS.percent(50), CSS.px(0)).toMatrix()),
        ].join('|')
        "#,
    );
    assert_eq!(
        result,
        "TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError"
    );
}

#[test]
fn transform_components_preserve_live_numeric_references() {
    let mut rt = make_rt("<!doctype html><body><div id='box'></div></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const el = document.getElementById('box');
        const tx = CSS.px(10);
        const t = new CSSTranslate(tx, CSS.px(0));
        const sameX = t.x === tx;
        const tv = new CSSTransformValue([t]);
        t.x.value = 50;
        const strAfter = tv.toString();
        const m41 = tv.toMatrix().m41;
        el.attributeStyleMap.set('transform', tv);
        const attrStyle = el.style.transform;
        const sx = CSS.number(2);
        const sc = new CSSScale(sx);
        const sameSx = sc.x === sx;
        const diffSy = sc.y !== sx;
        sc.x.value = 3;
        const scStr = sc.toString();
        const ang = CSS.deg(45);
        const rot = new CSSRotate(ang);
        const sameAng = rot.angle === ang;
        rot.angle.value = 90;
        const rotStr = rot.toString();
        const ax = CSS.deg(10);
        const sk = new CSSSkew(ax, CSS.deg(5));
        const sameAx = sk.ax === ax;
        ax.value = 20;
        const pLen = CSS.px(100);
        const persp = new CSSPerspective(pLen);
        const sameP = persp.length === pLen;
        pLen.value = 200;
        [sameX, strAfter, m41, attrStyle, sameSx, diffSy, scStr, sameAng, rotStr, sameAx, sk.toString(), sameP, persp.toString()].join('|')
        "#,
    );
    assert_eq!(
        result,
        "true|translate(50px, 0px)|50|translate(50px, 0px)|true|true|scale(3, 2)|true|rotate(90deg)|true|skew(20deg, 5deg)|true|perspective(200px)"
    );
}

#[test]
fn comma_separated_list_properties_preserve_internal_whitespace() {
    let mut rt = make_rt("<!doctype html><body><div id='box'></div></body>");
    let result = eval_str(
        &mut rt,
        r#"
        const el = document.getElementById('box');
        el.style.backgroundSize = '10px 20px';
        el.style.boxShadow = '1px 2px 3px red';
        el.style.fontFamily = 'Times New Roman';
        el.style.animationName = 'a, b';
        const map = el.attributeStyleMap;
        [
            map.getAll('background-size').length,
            String(map.get('background-size')),
            map.getAll('box-shadow').length,
            map.getAll('font-family').length,
            String(map.get('font-family')),
            map.getAll('animation-name').length,
        ].join('|')
        "#,
    );
    assert_eq!(result, "1|10px 20px|1|1|Times New Roman|2");
}
