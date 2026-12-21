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

fn isolated_runtime() -> JsRuntime {
    let mut http = HttpClient::new();
    http.embedder_policy = ferrum_net::EmbedderPolicy::RequireCorp;
    JsRuntime::new_document(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        http,
        true,
    )
}

fn run(rt: &mut JsRuntime, src: &str) -> String {
    let v = rt.eval_script(src).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&v)
}

#[test]
fn test262_realms_share_values_but_not_intrinsics_or_global_bindings() {
    assert_eq!(run(&mut runtime(), "typeof $262"), "undefined");
    let mut rt = JsRuntime::new_conformance(
        parse_html("<body>"),
        Url::parse("https://test262.invalid/realms.js").unwrap(),
        HttpClient::new(),
    );
    rt.install_test262_host();
    assert_eq!(
        run(&mut rt, r#"
            const a = $262.createRealm(), b = a.createRealm();
            const evaluate = a.evalScript;
            const selfA = evaluate('let local = 6; var onlyInA = 7; globalThis');
            const descriptor = Object.getOwnPropertyDescriptor(a.global, '$262');
            [$262.global === globalThis, a === a.global.$262, b === b.global.$262,
             selfA === a.global, a.global !== b.global, a.global.Object !== Object,
             a.global.Array.prototype !== b.global.Array.prototype, a.global.onlyInA,
             typeof onlyInA, b.evalScript('typeof local'), descriptor.enumerable,
             descriptor.configurable, descriptor.writable].join()
        "#),
        "true,true,true,true,true,true,true,7,undefined,undefined,false,true,true"
    );
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, r#"
            function errorFrom(src, ctor) {
                try { evaluate(src) } catch(e) { return e.constructor === ctor; }
            }
            const buffer = new ArrayBuffer(8);
            b.detachArrayBuffer(buffer);
            [evaluate('local + onlyInA'), buffer.byteLength,
             errorFrom('let local;', a.global.SyntaxError),
             errorFrom('const =', a.global.SyntaxError),
             errorFrom('throw new TypeError()', a.global.TypeError),
             globalThis === $262.global].join()
        "#),
        "13,0,true,true,true,true"
    );
}

#[test]
fn test262_private_names_and_promise_prototypes_follow_the_defining_realm() {
    let mut rt = runtime();
    rt.install_test262_host();
    assert_eq!(
        run(&mut rt, r#"
            const a = $262.createRealm().global, b = $262.createRealm().global;
            const source = '(class { #value = 42; read(o){ return o.#value; } })';
            const A = a.eval(source), B = b.Function('return ' + source)();
            const x = new A(), y = new B();
            let correctError = false;
            try { x.read(y); } catch(e) {
                correctError = e.constructor === a.TypeError && !(e instanceof b.TypeError);
            }
            const target = new b.Function();
            target.prototype = null;
            const p = Reflect.construct(Promise, [() => {}], target);
            [x.read(x), y.read(y), correctError, Object.getPrototypeOf(p) === b.Promise.prototype].join()
        "#),
        "42,42,true,true"
    );
}

#[test]
fn script_functions_replace_configurable_global_descriptors_before_execution() {
    let mut rt = runtime();
    run(&mut rt, r#"
        Object.defineProperty(globalThis, 'fn', {configurable: true, value: 0});
        Object.defineProperty(globalThis, 'other', {
            configurable: true, get(){ throw new Error('accessor must not run'); }
        });
        Object.defineProperty(globalThis, 'fixed', {value: 1});
        Object.preventExtensions(globalThis);
    "#);
    assert!(rt.eval_script("function fixed(){}").is_err());
    assert_eq!(
        run(&mut rt, r#"
            function fn(){ return 2 }
            function other(){ return 3 }
            ['fn','other'].map(name => {
                const d = Object.getOwnPropertyDescriptor(globalThis, name);
                return [d.value(), d.enumerable, d.writable, d.configurable].join()
            }).join('|')
        "#),
        "2,true,true,false|3,true,true,false"
    );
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

#[test]
fn parser_oom_guard_and_large_empty_blocks() {
    let mut rt = runtime();
    // 2**21 consecutive empty blocks (regress-610026) must succeed without OOM
    // in both sloppy and strict mode while preserving completion values and
    // directive prologues.
    // Scripts exceeding the old 2M-token cap (e.g. >2.6M tokens like YouTube's
    // desktop_polymer.js) must parse and execute cleanly under the streaming
    // lexer, while inputs exceeding the 256 MiB AST memory budget must throw a
    // clean `RangeError` without a double `SyntaxError: RangeError:` prefix.
    assert_eq!(
        run(
            &mut rt,
            r#"
        let s = "{}";
        for (let i = 0; i < 21; i++) s += s;
        eval(s);
        eval("'use strict';" + s);
        let completion = eval("42;" + "{}".repeat(4096));
        let nonStrict = eval("{} 'use strict'; (function () { return this; })() === globalThis");
        let badClass = "";
        try { Function("class C { {} {} }"); } catch (e) { badClass = e.name; }
        let largeOk = eval("[" + "1,".repeat(1_300_000) + "]").length;
        let tooLarge = "";
        let doublePrefixed = false;
        try {
            eval("a;".repeat(2_500_000));
        } catch (e) {
            tooLarge = e.name;
            doublePrefixed = String(e.message || "").indexOf("RangeError:") !== -1
                || String(e).indexOf("SyntaxError:") !== -1;
        }
        [completion, nonStrict, badClass, largeOk, tooLarge, doublePrefixed].join("|")
    "#
        ),
        "42|true|SyntaxError|1300000|RangeError|false"
    );
}

#[test]
fn temporal_june_2024_removed_methods() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let pd = new Temporal.PlainDate(2025, 3, 15);
        [
            "toPlainMonthDay" in Temporal.PlainDateTime.prototype,
            "toPlainYearMonth" in Temporal.PlainDateTime.prototype,
            "toPlainMonthDay" in Temporal.ZonedDateTime.prototype,
            "toPlainYearMonth" in Temporal.ZonedDateTime.prototype,
            pd.toPlainMonthDay().toString(),
            pd.toPlainYearMonth().toString()
        ].join("|")
    "#
        ),
        "false|false|false|false|03-15|2025-03"
    );
}

#[test]
fn lexer_parser_conformance_and_annexb_fixes() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var x = 0, y = 2, g = 4;
        eval("y: while (x) break\n/y/g.exec('y')");
        let m1 = RegExp.lastMatch;
        eval("y: while (x) continue\n/y/g.exec('y')");
        let m2 = RegExp.lastMatch;
        let obj = { break: 16 };
        let div = eval("obj.break\n/y/g");

        // `await/r/g` in non-async arrow defaults vs async arrow / async outer context
        let f = Function("return (a = await/r/g) => a;");
        let AsyncFunction = async function () {}.constructor;
        let errs = [];
        for (let fn of [
            () => AsyncFunction("(a = await/r/g) => {}"),
            () => Function("async(a = await/r/g) => {}"),
            () => AsyncFunction("(...await) => {}"),
            () => Function("async(...await) => {}"),
            () => Function("[{a = 0}.x] = [];"),
            () => Function("[...{a = 0}.x] = [];"),
            () => Function("({a: {b = 0}.x} = {});"),
            () => Function("({...{b = 0}.x} = {});"),
            () => Function("var a, b; ({ a: ({ b: b }) } = { a: { b: 42 } });"),
            () => Function("var a; [(a = 5)] = [1];"),
            () => Function("var a; [(obj.x = 1)] = [1];"),
            () => Function("var {''};"),
            () => Function("var {'bad'};"),
            () => Function("function h({'bad'}) {}"),
            () => Function("for (var x = 3 in {}; ; ) break;"),
            () => Function("for (let x = 3 in {}; ; ) break;"),
            () => Function("for (const x = 3 in {}; ; ) break;"),
            () => Function("'use strict'; for (var a = 0 in {}) {}"),
            () => Function("'use strict'; l\\u0065t: 42;"),
            () => Function("'use strict'\n st\\u0061tic: 42;"),
            () => Function("'use strict'; for (f() in [1]) {}"),
            () => Function("'use strict'; for (f() of [1]) {}")
        ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
        }
        // Valid counterparts
        Function("l\\u0065t: 42; st\\u0061tic: 42;");
        Function("'use strict'; [{eval}.x] = []; ({a: {arguments}.x} = {});")();
        Function("var a, b; [(a) = 5, b] = [1, 2]; ({ a: (a) = 5, b } = { a: 1, b: 2 });")();
        // `no_in` resets inside class computed keys, class initializers, and dynamic import()
        Function("for (var C = class { ['a' in {}]() {} static ['b' in {}] = ('c' in {}); }; false; ) {}")();
        Function("for (let p = import('x' in {}, { with: ('y' in {}) }); false; ) {}");

        // Annex B.3.5 non-strict for-in initializer (including chained labels and name inference)
        let effects = 0, stored, iters = 0;
        for (var k = (++effects, -1) in stored = k, { a: 1, b: 2 }) { iters++; }
        let labeledOk = false;
        Function("outer: inner: for (var j = 0 in { a: 1, b: 2 }) { if (j === 'a') continue outer; }")();
        labeledOk = true;
        for (var fnInit = () => {} in {}) {}
        let fnInitName = fnInit.name;

        // Annex B CallExpression in for-in / for-of LHS
        let calls = 0, valOf = 0;
        function target() { calls++; return { valueOf() { valOf++; return 1; } }; }
        function async() { calls++; return 1; }
        let refs = [];
        for (let runLoop of [
            () => { for (target() in [1]) {} },
            () => { for (target() of [1]) {} },
            () => { for (async() in [1]) {} },
            () => { for (async() of [1]) {} }
        ]) {
            try { runLoop(); refs.push("ok"); } catch (e) { refs.push(e.name); }
        }

        [
            m1, m2, div, typeof f,
            errs.every(e => e === "SyntaxError"),
            effects, stored, iters, labeledOk, fnInitName,
            calls, valOf,
            refs.join(",")
        ].join("|")
    "#
        ),
        "y|y|2|function|true|1|-1|2|true|fnInit|4|0|ReferenceError,ReferenceError,ReferenceError,ReferenceError"
    );
}

#[test]
fn typedarray_integrity_level_and_variable_length_seal() {
    let mut rt = isolated_runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let empty = new Int32Array(0);
        Object.seal(empty);
        let emptyState = [Object.isExtensible(empty), Object.isSealed(empty), Object.isFrozen(empty)].join(",");

        let ta = new Int32Array(4);
        let sealErr = "";
        try { Object.seal(ta); } catch (e) { sealErr = e.name; }
        let taAfterSeal = [Object.isExtensible(ta), Object.isSealed(ta), Object.isFrozen(ta)].join(",");

        let ta2 = new Int32Array(4);
        Object.preventExtensions(ta2);
        let ta2State = [Object.isExtensible(ta2), Object.isSealed(ta2), Object.isFrozen(ta2)].join(",");

        let rab = new ArrayBuffer(16, { maxByteLength: 32 });
        let gsab = new SharedArrayBuffer(16, { maxByteLength: 32 });
        let rabZeroErr = "", gsabFixedNonEmptyErr = "", gsabTrackErr = "";
        try { Object.seal(new Int32Array(rab, 0, 0)); } catch (e) { rabZeroErr = e.name; }
        try { Object.seal(new Int32Array(gsab, 0, 2)); } catch (e) { gsabFixedNonEmptyErr = e.name; }
        try { Object.seal(new Int32Array(gsab)); } catch (e) { gsabTrackErr = e.name; }
        let gsabZero = new Int32Array(gsab, 0, 0);
        Object.seal(gsabZero);

        [
            emptyState, sealErr, taAfterSeal, ta2State,
            rabZeroErr, gsabFixedNonEmptyErr, gsabTrackErr, Object.isSealed(gsabZero)
        ].join("|")
    "#
        ),
        "false,true,true|TypeError|false,false,false|false,false,false|TypeError|TypeError|TypeError|true"
    );
}

#[test]
fn regexp_compile_reentrancy_and_constructor_step_ordering() {
    let mut rt = isolated_runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        // RegExp constructor reads [[OriginalSource]] before newTarget.prototype
        let re = /a/;
        let newRe = Reflect.construct(RegExp, [re], Object.defineProperty(function () {}.bind(null), "prototype", {
            get() { re.compile("b"); return RegExp.prototype; }
        }));

        // RegExpBuiltinExec re-reads pattern and flags after ToLength(lastIndex) recompilation
        let r1 = new RegExp("a", "y");
        r1.lastIndex = { valueOf() { r1.compile("b"); return 0; } };
        let m = r1[Symbol.match]("b");
        let r2 = new RegExp("a", "");
        r2.lastIndex = { valueOf() { r2.compile("a", "g"); return 0; } };
        r2[Symbol.replace]("a", "");
        let r3 = new RegExp("a", "y");
        r3.lastIndex = { valueOf() { r3.compile("b", ""); r3.lastIndex = 9001; return 10000; } };
        r3[Symbol.replace]("a", "");

        // CreateDynamicFunction parses before reading newTarget.prototype
        let protoCalls = 0;
        let nt = Object.defineProperty(function () {}.bind(), "prototype", {
            get() { protoCalls++; return null; }
        });
        let dynErrs = [];
        for (let ctor of [
            Function,
            function* () {}.constructor,
            async function () {}.constructor,
            async function* () {}.constructor
        ]) {
            try { Reflect.construct(ctor, ["@error"], nt); dynErrs.push("ok"); }
            catch (e) { dynErrs.push(e.name); }
        }

        // GetFunctionRealm throws TypeError when newTarget proxy is revoked in prototype getter
        let revokedOk = true;
        for (let { ctor, args } of [
            { ctor: Object, args: [] },
            { ctor: Function, args: [] },
            { ctor: RegExp, args: [] },
            { ctor: Promise, args: [function () {}] },
            { ctor: Map, args: [] },
            { ctor: Set, args: [] },
            { ctor: WeakMap, args: [] },
            { ctor: WeakSet, args: [] },
            { ctor: ArrayBuffer, args: [] },
            { ctor: SharedArrayBuffer, args: [] },
            { ctor: DataView, args: [new ArrayBuffer(0)] },
            { ctor: function* () {}.constructor, args: [] },
            { ctor: async function () {}.constructor, args: [] },
            { ctor: async function* () {}.constructor, args: [] }
        ]) {
            let { proxy, revoke } = Proxy.revocable(function () {}, {
                get(t, pk, r) {
                    if (pk === "prototype") { revoke(); return undefined; }
                    return Reflect.get(t, pk, r);
                }
            });
            try {
                Reflect.construct(ctor, args, proxy);
                revokedOk = false;
            } catch (e) {
                if (e.name !== "TypeError") revokedOk = false;
            }
        }

        [
            newRe.source, m !== null, r2.lastIndex, r3.lastIndex,
            protoCalls, dynErrs.every(e => e === "SyntaxError"), revokedOk
        ].join("|")
    "#
        ),
        "a|true|1|9001|0|true|true"
    );
}
