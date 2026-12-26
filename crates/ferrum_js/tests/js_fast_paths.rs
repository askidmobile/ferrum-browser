//! Regression coverage for the T-015 fast paths: intrinsic RegExp hooks,
//! dense Array.prototype.push, Function.prototype.call forwarding and the
//! numeric-call argument gate.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><body></body>"),
        Url::parse("https://fast-path.example/").unwrap(),
        HttpClient::new(),
    );
    rt.connect_initial_blank_iframes();
    rt
}

fn run(source: &str) -> String {
    let mut rt = runtime();
    let value = rt
        .eval_script(source)
        .unwrap_or_else(|error| panic!("JS error: {error}\n{source}"));
    rt.val_to_string(&value)
}

#[test]
fn regexp_flags_guards_respect_instance_properties() {
    assert_eq!(
        run(r#"
            var re = /a/g;
            Object.defineProperty(re, 'global', { value: false });
            var m = 'aa'.match(re);
            ['flags=' + re.flags, 'len=' + m.length, 'index=' + m.index, 'zero=' + m[0]].join('|')
        "#),
        "flags=|len=1|index=0|zero=a"
    );
    assert_eq!(
        run(r#"
            var a = /a/g;
            Object.defineProperty(a, 'flags', { value: 'i', configurable: true });
            var b = /a/;
            Object.defineProperty(b, 'flags', { value: 'i', configurable: true });
            var c = /a/;
            Object.defineProperty(c, 'flags', { value: 'i', configurable: true });
            var matched = 'aa'.match(b);
            var tested = c.test('a');
            var allErr = 'none';
            try { 'aa'.matchAll(a); } catch (e) { allErr = e.name; }
            ['own=' + a.flags, 'str=' + a.toString(), 'mlen=' + matched.length,
             'test=' + tested, 'all=' + allErr].join('|')
        "#),
        "own=i|str=/a/i|mlen=1|test=true|all=TypeError"
    );
    assert_eq!(
        run(r#"
            var re = /a/g;
            Object.defineProperty(re, 'ignoreCase', { value: true, configurable: true });
            ['flags=' + re.flags, 'str=' + re.toString()].join('|')
        "#),
        "flags=gi|str=/a/gi"
    );
    assert_eq!(
        run(r#"
            var flagsGetter = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get;
            var re = /a/g;
            Object.defineProperty(re, 'flags', { value: 'i', configurable: true });
            flagsGetter.call(re)
        "#),
        "g"
    );
}

#[test]
fn regexp_flags_guards_respect_prototype_getters() {
    assert_eq!(
        run(r#"
            var out = [];
            var savedGlobal = Object.getOwnPropertyDescriptor(RegExp.prototype, 'global');
            Object.defineProperty(RegExp.prototype, 'global', {
                get: function() { return false; }, configurable: true
            });
            var a = /a/g, b = /a/g;
            var flagsGlobal = a.flags;
            var repGlobal = 'aa'.replace(b, 'x');
            Object.defineProperty(RegExp.prototype, 'global', savedGlobal);

            var savedFlags = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags');
            Object.defineProperty(RegExp.prototype, 'flags', {
                get: function() { return 'custom'; }, configurable: true
            });
            var c = /a/g, d = /a/g, e = /a/g;
            var flagsCustom = c.flags;
            var strCustom = d.toString();
            var repCustom = 'a'.replace(e, 'z');
            Object.defineProperty(RegExp.prototype, 'flags', savedFlags);

            var savedIgnore = Object.getOwnPropertyDescriptor(RegExp.prototype, 'ignoreCase');
            Object.defineProperty(RegExp.prototype, 'ignoreCase', {
                get: function() { return true; }, configurable: true
            });
            var f = /a/g;
            var flagsIgnore = f.flags;
            Object.defineProperty(RegExp.prototype, 'ignoreCase', savedIgnore);

            ['g=' + flagsGlobal, 'gr=' + repGlobal, 'f=' + flagsCustom,
             'fs=' + strCustom, 'fr=' + repCustom, 'i=' + flagsIgnore].join('|')
        "#),
        "g=|gr=xa|f=custom|fs=/a/custom|fr=z|i=gi"
    );
}

#[test]
fn regexp_exec_and_symbol_hooks_fall_back_when_replaced() {
    assert_eq!(
        run(r#"
            var out = [];
            var re = /a/;
            var calls = 0;
            re.exec = function(s) {
                calls++;
                var r = {};
                r[0] = 'CUSTOM';
                r.index = 0;
                r.input = s;
                r.length = 1;
                return r;
            };
            out.push('test=' + re.test('zzz'));
            out.push('match=' + 'zzz'.match(re)[0]);
            out.push('calls=' + calls);

            var nullExec = /a/g;
            nullExec.exec = function() { return null; };
            var nt = nullExec.test('a');
            var nm = 'a'.match(nullExec);
            out.push('null=' + nt + ':' + (nm === null));

            var origExec = RegExp.prototype.exec;
            RegExp.prototype.exec = function() { return null; };
            var p1 = /a/;
            var pt = p1.test('a');
            var pm = 'a'.match(p1);
            RegExp.prototype.exec = origExec;
            out.push('proto=' + pt + ':' + (pm === null));

            var hook = /a/;
            hook[Symbol.match] = function(s) { return 'OWNMATCH:' + s; };
            out.push('matchHook=' + 'abc'.match(hook));

            var origMatch = RegExp.prototype[Symbol.match];
            RegExp.prototype[Symbol.match] = function(s) { return 'PROTOMATCH:' + s; };
            var p2 = /a/;
            out.push('protoMatch=' + 'xyz'.match(p2));
            RegExp.prototype[Symbol.match] = origMatch;

            var nullMatch = /a/;
            nullMatch[Symbol.match] = null;
            out.push('replaceAll=' + 'aa'.replaceAll(nullMatch, 'x'));

            var truthyMatch = /a/;
            truthyMatch[Symbol.match] = function() { return false; };
            var truthyErr = 'none';
            try { 'aa'.replaceAll(truthyMatch, 'x'); } catch (e) { truthyErr = e.name; }
            out.push('replaceAllTruthy=' + truthyErr);

            var ma = /a/g;
            ma[Symbol.matchAll] = function() { return 'MA'; };
            out.push('ma=' + 'a'.matchAll(ma));

            var sp = /a/;
            sp[Symbol.split] = function() { return ['SP']; };
            out.push('split=' + 'a'.split(sp)[0]);
            out.join('|')
        "#),
        "test=true|match=CUSTOM|calls=2|null=false:true|proto=false:true|matchHook=OWNMATCH:abc|protoMatch=PROTOMATCH:xyz|replaceAll=xa|replaceAllTruthy=TypeError|ma=MA|split=SP"
    );
}

#[test]
fn regexp_last_index_coercions_through_fast_and_generic_paths() {
    assert_eq!(
        run(r#"
            var out = [];

            var str = /a/g;
            str.lastIndex = '5';
            var m1 = str.exec('xxxxxa');
            out.push('str=' + m1.index + ':' + str.lastIndex);

            var obj = /a/g;
            var conversions = 0;
            obj.lastIndex = { valueOf: function() { conversions++; return 2; } };
            var m2 = obj.exec('xxa');
            out.push('obj=' + m2.index + ':' + obj.lastIndex + ':' + conversions);

            var nan = /a/g;
            nan.lastIndex = NaN;
            var m3 = nan.exec('a');
            out.push('nan=' + m3.index + ':' + nan.lastIndex);

            var nz = /a/g;
            nz.lastIndex = -0;
            var m4 = nz.exec('a');
            out.push('nz=' + m4.index + ':' + nz.lastIndex + ':' + Object.is(nz.lastIndex, 1));

            var miss = /a/g;
            miss.lastIndex = -0;
            var missNull = miss.exec('b') === null;
            out.push('nzMiss=' + missNull + ':' + Object.is(miss.lastIndex, 0));

            var big = /a/g;
            big.lastIndex = 2 ** 33 + 1;
            var bigNull = big.exec('a') === null;
            out.push('big=' + bigNull + ':' + big.lastIndex);

            var inf = /a/g;
            inf.lastIndex = Infinity;
            var infNull = inf.exec('a') === null;
            out.push('inf=' + infNull + ':' + inf.lastIndex);

            out.join('|')
        "#),
        "str=5:6|obj=2:3:1|nan=0:1|nz=0:1:true|nzMiss=true:true|big=true:0|inf=true:0"
    );
}

#[test]
fn regexp_last_index_integrity_and_accessor_attempts() {
    assert_eq!(
        run(r#"
            var out = [];

            var locked = /a/g;
            Object.defineProperty(locked, 'lastIndex', { writable: false });
            var lockedErr = 'none';
            try { locked.exec('a'); } catch (e) { lockedErr = e.name; }
            out.push('locked=' + lockedErr + ':' + locked.lastIndex);

            var sealed = Object.seal(/a/g);
            var sealedMatch = sealed.exec('a');
            out.push('sealed=' + (sealedMatch !== null) + ':' + sealed.lastIndex);

            var frozen = Object.freeze(/a/g);
            var frozenErr = 'none';
            try { frozen.exec('a'); } catch (e) { frozenErr = e.name; }
            out.push('frozen=' + frozenErr + ':' + frozen.lastIndex);

            var frozenPlain = Object.freeze(/a/);
            out.push('frozenPlain=' + frozenPlain.test('a') + ':' + frozenPlain.lastIndex);

            var acc = /a/;
            var accErr = 'none';
            try {
                Object.defineProperty(acc, 'lastIndex', {
                    get: function() { return 1; }, set: function(v) {}
                });
            } catch (e) { accErr = e.name; }
            var desc = Object.getOwnPropertyDescriptor(acc, 'lastIndex');
            out.push('accessor=' + accErr + ':' + desc.writable + ':' + desc.configurable);

            out.join('|')
        "#),
        "locked=TypeError:0|sealed=true:1|frozen=TypeError:0|frozenPlain=true:0|accessor=TypeError:true:false"
    );
    assert_eq!(
        run(r#"
            var trace = [];
            var fake = {
                get lastIndex() { trace.push('get'); return 1; },
                set lastIndex(v) { trace.push('set:' + v); },
                exec: function(s) {
                    trace.push('exec:' + s);
                    var r = {};
                    r[0] = 'm';
                    r.index = 0;
                    r.input = s;
                    r.length = 1;
                    return r;
                }
            };
            var result = RegExp.prototype[Symbol.search].call(fake, 'xa');
            [trace.join(','), result].join('|')
        "#),
        "get,set:0,exec:xa,get|0"
    );
}

#[test]
fn regexp_subclass_and_cross_realm_keep_generic_paths() {
    assert_eq!(
        run(r#"
            var frame = document.createElement('iframe');
            document.body.appendChild(frame);
            var w = frame.contentWindow;
            var childRe = w.eval('/a/g');
            var flagsGetter = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get;

            var out = [];
            out.push('childFlags=' + childRe.flags);
            out.push('childString=' + String(childRe));
            out.push('childProto=' + flagsGetter.call(childRe));
            out.push('childReplace=' + 'aa'.replace(childRe, 'b'));
            out.push('childIs=' + (childRe instanceof w.RegExp) + ':' + (childRe instanceof RegExp));

            class SubRe extends RegExp {}
            var sub = new SubRe('a', 'g');
            var subMatch = sub.exec('ba');
            out.push('subFlags=' + sub.flags);
            out.push('subExec=' + subMatch.index + ':' + subMatch[0]);
            out.push('subIs=' + (sub instanceof SubRe) + ':' + (sub instanceof RegExp));
            out.push('subMatch=' + 'aa'.match(sub).join(','));

            class OwnExec extends RegExp {}
            OwnExec.prototype.exec = function() { return null; };
            var own = new OwnExec('a', 'g');
            out.push('ownExec=' + own.test('a') + ':' + ('aa'.match(own) === null));
            out.join('|')
        "#),
        "childFlags=g|childString=/a/g|childProto=g|childReplace=bb|childIs=true:false|subFlags=g|subExec=1:a|subIs=true:true|subMatch=a,a|ownExec=false:true"
    );
}

#[test]
fn array_push_honors_inherited_accessors_and_non_writable_indices() {
    assert_eq!(
        run(r#"
            var log = '';
            Object.defineProperty(Object.prototype, '0', {
                get: function() { log += 'get;'; return 5; },
                set: function(v) { log += 'set:' + v + ';'; },
                configurable: true
            });
            var a = [];
            var ret = a.push(7);
            var zero = a[0];
            delete Object.prototype[0];
            [a.length, ret, Object.prototype.hasOwnProperty.call(a, '0'), zero, log].join('|')
        "#),
        "1|1|false|5|set:7;get;"
    );
    assert_eq!(
        run(r#"
            Object.defineProperty(Object.prototype, '0', {
                value: 99, writable: false, configurable: true
            });
            var a = [];
            var err = 'none';
            try { a.push(7); } catch (e) { err = e.name; }
            delete Object.prototype[0];
            [err, a.length, Object.prototype.hasOwnProperty.call(a, '0')].join('|')
        "#),
        "TypeError|0|false"
    );
    assert_eq!(
        run(r#"
            Object.defineProperty(Object.prototype, '0', {
                value: 1, writable: true, configurable: true
            });
            var a = [];
            var ret = a.push(7);
            delete Object.prototype[0];
            [ret, a.length, a[0], Object.prototype.hasOwnProperty.call(a, '0')].join('|')
        "#),
        "1|1|7|true"
    );
    assert_eq!(
        run(r#"
            Object.defineProperty(Object.prototype, '2', {
                value: 0, writable: false, configurable: true
            });
            var a = [1];
            var err = 'none';
            try { a.push(8, 9); } catch (e) { err = e.name; }
            delete Object.prototype[2];
            [err, a.length, a[1], Object.prototype.hasOwnProperty.call(a, '2')].join('|')
        "#),
        "TypeError|2|8|false"
    );
}

#[test]
fn array_push_exotic_receivers_and_dense_edge_cases() {
    assert_eq!(
        run(r#"
            var out = [];
            class Sub extends Array {}
            var sub = new Sub();
            var sr = sub.push(1, 2);
            out.push('sub=' + sr + ':' + sub.length + ':' + sub[0] + ':' + sub[1] + ':' +
                     (sub instanceof Sub) + ':' + Array.isArray(sub));

            var multi = [];
            var r1 = multi.push(-0);
            var r2 = multi.push(3, 4, 5);
            out.push('multi=' + r1 + ':' + r2 + ':' + multi.length + ':' +
                     Object.is(multi[0], -0) + ':' + multi.slice(1).join(','));

            var empty = [1, 2];
            out.push('empty=' + empty.push() + ':' + empty.length);

            var holes = [1, , 3];
            var hr = holes.push(4);
            out.push('holes=' + hr + ':' + holes.length + ':' + (1 in holes) + ':' + holes[3]);

            var sparse = [];
            sparse[10] = 1;
            var spr = sparse.push(2);
            out.push('sparse=' + spr + ':' + sparse.length + ':' + (0 in sparse) + ':' +
                     sparse[10] + ':' + sparse[11]);

            var sized = new Array(3);
            var szr = sized.push(9);
            out.push('sized=' + szr + ':' + sized.length + ':' + (0 in sized) + ':' +
                     (2 in sized) + ':' + (3 in sized) + ':' + sized[3]);

            var fixed = [1];
            Object.defineProperty(fixed, 'length', { writable: false });
            var ferr = 'none';
            try { fixed.push(2); } catch (e) { ferr = e.name; }
            out.push('fixed=' + ferr + ':' + fixed.length + ':' +
                     Object.prototype.hasOwnProperty.call(fixed, '1'));
            out.join('|')
        "#),
        "sub=2:2:1:2:true:true|multi=1:4:4:true:3,4,5|empty=2:2|holes=4:4:false:4|sparse=12:12:false:1:2|sized=4:4:false:false:true:9|fixed=TypeError:1:false"
    );
    assert_eq!(
        run(r#"
            var log = [];
            var target = [];
            var proxy = new Proxy(target, {
                get: function(t, k) { return k === 'length' ? t.length : t[k]; },
                set: function(t, k, v) { log.push(k); t[k] = v; return true; }
            });
            var ret = proxy.push(4, 5);
            [ret, target.length, target[0], target[1], log.join(',')].join('|')
        "#),
        "2|2|4|5|0,1,length"
    );
}

#[test]
fn function_call_forwarding_arguments_and_receivers() {
    assert_eq!(
        run(r#"
            function show(a, b) {
                'use strict';
                var t = this === undefined ? 'undef' :
                    this === null ? 'null' : typeof this + ':' + this;
                return t + '/' + arguments.length + '/' +
                    (a === undefined ? 'u' : a) + '/' + (b === undefined ? 'u' : b);
            }
            var out = [];
            out.push(show.call());
            out.push(show.call(undefined, 1));
            out.push(show.call(undefined, 1, 2));
            out.push(show.call(null, 'a', 'b'));
            out.push(show.call(5, 'x', 'y'));
            out.push(show.call(null, 1, 2, 3, 4, 5, 6, 7));
            out.push(show.call.call(show, null, 'a', 'b'));
            function getThis() { 'use strict'; return this; }
            var marker = {};
            out.push(getThis.call.call(getThis, marker) === marker);
            out.join('|')
        "#),
        "undef/0/u/u|undef/1/1/u|undef/2/1/2|null/2/a/b|number:5/2/x/y|null/7/1/2|null/2/a/b|true"
    );
}

#[test]
fn function_call_forwarding_errors_and_special_targets() {
    assert_eq!(
        run(r#"
            var errors = [];
            function expectTypeError(fn) {
                try { fn(); errors.push('none'); } catch (e) { errors.push(e.name); }
            }
            expectTypeError(function() { Function.prototype.call.call(3); });
            expectTypeError(function() { Function.prototype.call.call({}); });
            expectTypeError(function() { ({ call: Function.prototype.call }).call(1); });
            expectTypeError(function() { var c = Function.prototype.call; c(1); });
            expectTypeError(function() { Function.prototype.call.call(null); });
            errors.join('|')
        "#),
        "TypeError|TypeError|TypeError|TypeError|TypeError"
    );
    assert_eq!(
        run(r#"
            var out = [];
            var proxy = new Proxy(function() { return 0; }, {
                apply: function(t, thisArg, args) { return 'apply:' + args.join('+'); }
            });
            out.push('proxy=' + proxy.call(null, 1, 2));

            class Box { constructor(v) { this.v = v; } }
            var classErr = 'none';
            try { Box.call(null, 5); } catch (e) { classErr = e.name; }
            out.push('class=' + classErr);

            class Holder {
                constructor() { this.v = 5; }
                get() { 'use strict'; return this.v; }
            }
            out.push('method=' + new Holder().get.call({ v: 9 }));

            var box = {
                v: 7,
                fn: function() { return ((x) => this.v + x).call({ v: 99 }, 3); }
            };
            out.push('arrow=' + box.fn());

            function base(a, b) { 'use strict'; return this.v + a + b; }
            var bound = base.bind({ v: 10 }, 1);
            out.push('bound=' + bound.call({ v: 100 }, 2));

            out.push('builtin=' + Array.prototype.push.call([], 7, 8));
            out.push('max=' + Math.max.call(null, 2, 9, 4));
            out.push('char=' + String.prototype.charAt.call('abc', 1));
            out.push('has=' + Object.prototype.hasOwnProperty.call({ a: 1 }, 'a'));
            out.join('|')
        "#),
        "proxy=apply:1+2|class=TypeError|method=9|arrow=10|bound=13|builtin=2|max=9|char=b|has=true"
    );
    assert_eq!(
        run(r#"
            var frame = document.createElement('iframe');
            document.body.appendChild(frame);
            var w = frame.contentWindow;
            var childFn = new w.Function(
                'a', '"use strict"; return (this === undefined ? "u" : typeof this) + ":" + a');
            var parentFn = function(a) { 'use strict'; return 'p:' + a; };
            var out = [];
            out.push('child=' + childFn.call(undefined, 1));
            out.push('parentCall=' + Function.prototype.call.call(childFn, null, 2));
            out.push('double=' + parentFn.call.call(childFn, undefined, 3));
            out.push('childCall=' + childFn.call.call(parentFn, null, 4));
            out.join('|')
        "#),
        "child=u:1|parentCall=object:2|double=u:3|childCall=p:4"
    );
}
