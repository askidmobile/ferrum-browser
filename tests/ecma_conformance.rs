//! ECMAScript conformance regressions found by the Test262 audit.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

fn run(rt: &mut JsRuntime, src: &str) -> String {
    let v = rt.eval_script(src).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&v)
}

#[test]
fn annexb_string_html_methods_and_attributes() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        [
            "x".anchor('a"b'), "x".big(), "x".blink(), "x".bold(),
            "x".fixed(), "x".fontcolor("red"), "x".fontsize(7),
            "x".italics(), "x".link('u"v'), "x".small(), "x".strike(),
            "x".sub(), "x".sup(),
            String.prototype.anchor.length, String.prototype.link.name
        ].join("|")
    "#
        ),
        concat!(
            "<a name=\"a&quot;b\">x</a>|<big>x</big>|<blink>x</blink>|<b>x</b>|",
            "<tt>x</tt>|<font color=\"red\">x</font>|<font size=\"7\">x</font>|",
            "<i>x</i>|<a href=\"u&quot;v\">x</a>|<small>x</small>|<strike>x</strike>|",
            "<sub>x</sub>|<sup>x</sup>|1|link"
        )
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        let name = "";
        try { String.prototype.anchor.call(null); } catch (e) { name = e.name; }
        name
    "#
        ),
        "TypeError"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        String.prototype.trimLeft === String.prototype.trimStart &&
            String.prototype.trimRight === String.prototype.trimEnd &&
            String.prototype.trimLeft.name === "trimStart" &&
            String.prototype.trimRight.name === "trimEnd"
    "#
        ),
        "true"
    );
}

#[test]
fn weakref_and_finalization_registry_descriptors() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        [
            WeakRef.length,
            WeakRef.prototype.deref.length,
            FinalizationRegistry.length,
            FinalizationRegistry.prototype.register.length,
            FinalizationRegistry.prototype.unregister.length,
            Object.getOwnPropertyDescriptor(WeakRef, "prototype").writable,
            Object.getOwnPropertyDescriptor(WeakRef, "prototype").configurable,
            Object.getOwnPropertyDescriptor(WeakRef.prototype, Symbol.toStringTag).writable,
            Object.getOwnPropertyDescriptor(
                FinalizationRegistry.prototype, Symbol.toStringTag
            ).writable
        ].join("|")
    "#
        ),
        "1|0|1|2|1|false|false|false|false"
    );
}

#[test]
fn parser_hashbang_and_early_errors() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r##"
        [
            String(eval("#!\n1")),
            String(eval("#!")),
            String(eval("#! comment\r2")),
            String(eval("#!x\u20283")),
            String(eval("#!\u20291")),
            String((0, eval)("#!\n4")),
            String((0, eval)("2n / { valueOf() { return 2n; } }"))
        ].join("|")
    "##
        ),
        "1|undefined|2|3|1|4|1"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        let errors = [];
        for (let source of [
            "tru\\u{65}",
            "f\\u{61}lse",
            "n\\u0075ll",
            "true: ;",
            "false: ;",
            "null: ;",
            "-2 ** 2",
            "!2 ** 2",
            "typeof 2 ** 2",
            "n\\u0065w.target",
            "\"use strict\"; \"\\1\";",
            "function f() { \"\\1\"; \"use strict\"; }"
        ]) {
            try { (0, eval)(source); errors.push("ok"); }
            catch (e) { errors.push(e.name); }
        }
        errors.join(",")
    "#
        ),
        "SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,\
SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError"
    );
}

#[test]
fn annexb_regexp_legacy_accessors_and_compile() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        RegExp.input = "abc";
        let same = RegExp.input === "abc" && RegExp.$_ === "abc";
        let desc = Object.getOwnPropertyDescriptor(RegExp, "$1");
        /foo(bar)/.test("xxfoobarzz");
        [
            same, desc.enumerable, desc.configurable,
            typeof desc.get, desc.set === undefined,
            RegExp.lastMatch, RegExp["$&"], RegExp.lastParen, RegExp["$+"],
            RegExp.leftContext, RegExp["$`"], RegExp.rightContext, RegExp["$'"],
            RegExp.$1, typeof RegExp.$9
        ].join("|")
    "#
        ),
        "true|false|true|function|true|foobar|foobar|bar|bar|xx|xx|zz|zz|bar|string"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        class Sub extends RegExp {}
        let errors = [];
        try { new Sub("").compile(); errors.push("ok"); }
        catch (e) { errors.push(e.name); }
        try { RegExp.prototype.compile.call(new Sub("")); errors.push("ok"); }
        catch (e) { errors.push(e.name); }
        errors.join(",")
    "#
        ),
        "TypeError,TypeError"
    );
}

#[test]
fn eval_deletes_dynamic_binding_and_annexb_block_functions() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        (function () {
            var initial, postDeletion;
            eval("initial = f; delete f; postDeletion = function () { f; }; function f() { return 33; }");
            let threw = false;
            try { postDeletion(); } catch (e) { threw = e.name === "ReferenceError"; }
            return typeof initial + ":" + initial() + ":" + threw;
        })()
    "#
        ),
        "function:33:true"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        (function () {
            let seen = [];
            seen.push(typeof f);
            {
                seen.push(typeof f);
                function f() {}
                seen.push(typeof f);
            }
            seen.push(typeof f);
            return seen.join(",");
        })()
    "#
        ),
        "undefined,function,function,function"
    );
}

#[test]
fn private_field_nonextensible_and_primitive_base_write() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        class Base { constructor(o) { return o; } }
        class Child extends Base { #field = 1; }
        let error = "none";
        try { new Child(Object.preventExtensions({})); }
        catch (e) { error = e.name; }
        let count = 0;
        let spy = new Proxy({}, { set() { count += 1; return true; } });
        Object.setPrototypeOf(Number.prototype, spy);
        0..test262 = null;
        error + ":" + count
    "#
        ),
        "TypeError:1"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        "use strict";
        let seen = "none";
        try { undeclared = (globalThis.undeclared = 5); }
        catch (e) { seen = e.name + ":" + globalThis.undeclared; }
        seen
    "#
        ),
        "ReferenceError:5"
    );
}
