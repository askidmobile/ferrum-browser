//! JavaScript RegExp and String integration.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}
fn run(rt: &mut JsRuntime, src: &str) -> String {
    let v = rt.eval_script(src).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&v)
}

#[test]
fn test_updates_legacy_statics_with_and_without_captures() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            /(b)/.test("abc");
            const prev = RegExp.$1;
            const re = /z/gu;
            const ok = re.test("🚲z!");
            const end = re.lastIndex;
            const miss = re.test("🚲z!");
            [prev, ok, end, miss, re.lastIndex, RegExp.lastMatch,
             RegExp.$1, RegExp.leftContext, RegExp.rightContext].join("|")
        "#),
        "b|true|3|false|0|z||🚲|!"
    );
}

#[test]
fn test_reports_utf16_endpoints_and_reuses_no_captures_across_attempts() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const text = '🚲 Ω--42ABC', re = /(?:abc|[0-9]+|Ω)/giu;
        const indices = [];
        for (let k=0; k<4; ++k) indices.push(re.test(text),re.lastIndex);
        const sticky=/foo|bar/iy;
        indices.push(sticky.test('xBAR'),sticky.lastIndex);
        sticky.lastIndex=1;
        indices.push(sticky.test('xBAR'),sticky.lastIndex);
        const repeated=/([0-9])\1/g;
        indices.push(repeated.test('....233'),repeated.lastIndex);
        const groups=/(?:(x)(a)|y(b))/dg;
        const first=groups.exec('xa..yb'), next=groups.exec('xa..yb');
        [indices.join(), first[1],first[2], next[1]===undefined,next[2]===undefined,
         next[3], next.indices[3].join(), /[a-z]/.test('\ud800z')].join('|')
    "#,
        ),
        "true,4,true,8,true,11,false,0,false,0,true,4,true,7|x|a|true|true|b|5,6|true"
    );
}

#[test]
fn test_respects_custom_exec_index_coercion_and_read_only_last_index() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const trace=[], p=/a|b/g;
        p.lastIndex={valueOf(){trace.push('index');return 1}};
        trace.push(p.test({toString(){trace.push('input');return 'aab'}}),p.lastIndex);
        p.exec=function(s){trace.push(this===p,s);return null};
        trace.push(p.test('b'),p.lastIndex);
        p.exec=()=>23;
        try {p.test('a')} catch(e){trace.push(e.name)}
        for(const str of ['aaaa','zzzz']) {
            const frozen=Object.freeze(/a|b/g);
            try { frozen.test(str) } catch(e){trace.push(e.name)}
        }
        trace.join()
    "#,
        ),
        "input,index,true,2,true,b,false,2,TypeError,TypeError,TypeError"
    );
}

#[test]
fn string_methods_observe_coercions_and_javascript_whitespace() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const p = String.prototype, seen = [];
        const wrapped = {[Symbol.toPrimitive](hint) { seen.push(hint); return '\ufeff ё \ufeff' }};
        const boom = {toString() { throw 'stop' }};
        let caught = 0;
        for (const fn of [p.trim, p.trimStart, p.trimEnd, p.toLowerCase, p.toUpperCase, p.normalize]) {
          for (const value of [null, undefined, Symbol(), boom]) {
            try { fn.call(value) } catch (e) {
              if (value === boom ? e === 'stop' : e instanceof TypeError) caught++;
            }
          }
        }
        try { 'text'.normalize(boom) } catch (e) { if (e === 'stop') caught++ }
        [p.trim.call(wrapped), seen.join(), caught,
         '\u0085'.trim().length, '\u200B'.trim().length, '\ufeff \u2028'.trimEnd().length,
         p.trimLeft === p.trimStart, p.trimRight === p.trimEnd, p[Symbol.iterator].name].join('|')
    "#
        ),
        "ё|string|25|1|1|0|true|true|[Symbol.iterator]"
    );
}

#[test]
fn string_transformations_preserve_unpaired_utf16_units() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const hi = '\ud800', lo = '\udfff';
        const sample = hi + 'e\u0301' + lo;
        [sample.normalize() === hi + 'é' + lo,
         ('  ' + sample + '  ').trim() === sample,
         (hi + 'ΟΣ' + lo).toLowerCase() === hi + 'ος' + lo,
         (lo + 'ß' + hi).toUpperCase() === lo + 'SS' + hi,
         String.raw({raw:[hi,lo]}, 'x') === hi + 'x' + lo,
         String.raw({raw:[hi,lo]}).isWellFormed(),
         String.raw({raw:[hi,lo]}).codePointAt(0)].join('|')
    "#
        ),
        "true|true|true|true|true|true|66559"
    );
}

#[test]
fn string_and_number_wrappers_coerce_before_reading_constructor_prototype() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const trace = [], symbol = Symbol('id');
        const proto = new Proxy(function(){}, {
          get(t, k) { if (k === 'prototype') trace.push('proto'); return null }
        });
        const x = { [Symbol.toPrimitive](hint) { trace.push(hint); return 21 } };
        try { Reflect.construct(String, [symbol], proto) } catch(e) { trace.push(e.name) }
        const a = Reflect.construct(String, [x], proto);
        const b = Reflect.construct(Number, [x], proto);
        [String(symbol), trace.join(), Object.getPrototypeOf(a) === String.prototype,
         Object.getPrototypeOf(b) === Number.prototype, a.valueOf() === '21', b.valueOf() === 21].join('|')
    "#
        ),
        "Symbol(id)|TypeError,string,proto,number,proto|true|true|true|true"
    );
}

#[test]
fn capture_indices_names_and_js_positions() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var rx=/(?<=^🦀)(?<имя>\p{sc=Cyrl}+)-(?<num>\p{Nd}+)(x)?/gidmu;
        var result=rx.exec('🦀Руст-٧٨');
        [rx.flags,result.groups.имя,result.groups.num,result.index,result.indices[0],
        result.indices.groups.имя,result.indices.groups.num,result.indices.groups.num===result.indices[2],
        result.indices[3]===undefined,Object.getPrototypeOf(result.groups)===null,rx.lastIndex,
        rx.test('🦀Руст-٧٨'),rx.lastIndex].join('|')
    "#
        ),
        "dgimu|Руст|٧٨|2|2,9|2,6|7,9|true|true|true|9|false|0"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        var dates='1999-12 05-2025';
        var pattern=/(?:(?<year>\d{4})-(?<month>\d{2})|(?<month>\d{2})-(?<year>\d{4}))/g;
        dates.replace(pattern,'$<month>/$<year>')
    "#
        ),
        "12/1999 05/2025"
    );
}
#[test]
fn string_hooks_substitution_and_lazy_match_all() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var words='a.b,c'.split(/([.,])/);
        var regex=/(?<c>.)/gu;
        regex.lastIndex=2;
        var list='🦀яб'.matchAll(regex), one=list.next().value;
        var out=[];
        var special={[Symbol.match](s){return s+'!'},[Symbol.split](s,n){return n+':'+s}};
        ['test'.match(special),'ok'.split(special,3),words,one.index,one.groups.c,list.next().value[0],
          list.next().done,regex.lastIndex,
          'aa'.replaceAll('a','$$$&'),
          '🦀ab'.replace(/(?<x>[ab])/g,(all,a,i,x,groups)=>i+groups.x),
          'ab'.replace(/(a)(z)?/,'$01($2)$10$3'),
          'ab'.split(/(?:)/).join('-')].join('|')
    "#
        ),
        "test!|3:ok|a,.,b,,,c|2|я|б|true|2|$a$a|🦀2a3b|a()a0$3b|a-b"
    );
}
#[test]
fn flags_escaping_state_and_invalid_syntax() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        function literal(){return /b/g}
        const a=literal(),b=literal(),t=[];
        a.test('ab');
        const bad=[()=>new RegExp('\\p{NoSuchProperty}','u'),
         ()=>new RegExp('(?<a>x)(?<a>y)'),()=>new RegExp('[a-\\s]','v'),
         ()=>'x'.matchAll(/x/),()=>'x'.replaceAll(/x/,'z'),
         ()=>Object.freeze(/x/g).test('x'),()=>RegExp.escape(8)];
        for(let check of bad){try{check();t.push('no')}catch(e){t.push(e.name)}}
        [a!==b, RegExp(a)===a,new RegExp(a)!==a,a.lastIndex,b.lastIndex,Object.keys(a).length,
         new RegExp('a/b\n').source,RegExp.escape('a + 3-é.'),RegExp.prototype.source,t].join('|')
    "#
        ),
        r"true|true|true|2|0|0|a\/b\n|\x61\x20\+\x203\x2dé\.|(?:)|SyntaxError,SyntaxError,SyntaxError,TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn unicode_sets_include_intersection_subtraction_and_whole_strings() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
      var invalid=['[a-b&&c]','[a&&b--c]','[[]--]','[[a]-z]','[a|b]',
        '[^\\q{xy}]','[\\P{Basic_Emoji}]','[a&&&b]','[##]','[[a-z]--[b-d]f]'];
      let n=0;
      for (var value of invalid){try{new RegExp(value,'v')}catch(e){if(e instanceof SyntaxError)n++}}
      [/^[\p{Script=Cyrillic}&&\p{L}]+$/v.test('рус'),
       /^[[a-z]--[aeiou]]+$/iv.test('Б'),
       /^[[a-z]--[aeiou]]+$/iv.test('Rust'),
       /^[[a-z]--[aeiou]]+$/iv.test('Rst'),
       /[\q{a|abc|ab}]/v.exec('abcd')[0],
       /[\q{ab|abc}]c/v.exec('abc')[0],
       /[\q{аБ|аБВ}&&\q{АбВ|Г}]/iv.exec('абв')[0],
       /(?<=[\q{foo|bar}])x/v.test('foox'),
       /\p{RGI_Emoji}/v.exec('x👩‍💻y')[0],
       '🇯🇵🇩🇪'.match(/\p{RGI_Emoji_Flag_Sequence}/gv).length,
       /^\p{Emoji_Keycap_Sequence}$/v.test('1️⃣'),n].join('|')
    "#
        ),
        "true|false|false|true|abc|abc|абв|true|👩‍💻|2|true|10"
    );
}

#[test]
fn utf16_units_survive_operations_even_between_surrogate_halves() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let s='a🦀b',a='\ud83e',b='\udd80';
        let raw=String.fromCharCode(0xd83e,65,0xdd80);
        let data=JSON.stringify(raw);
        [s.length,s[1]===a,s[2]===b,s.substring(1,2)===a,s.at(-2)===b,
            a+b==='🦀',a.concat(b)==='🦀',a.isWellFormed(),s.isWellFormed(),
            structuredClone(raw)===raw,Array.from(raw)[2]===b,raw.toWellFormed(),
            RegExp.escape(raw),s.indexOf(b),s.includes(a),s.startsWith(a,1),
            a!==b,a!=='�',data,JSON.parse(data)===raw,raw.charCodeAt(0)].join('|')
    "#
        ),
        r#"4|true|true|true|true|true|true|false|true|true|true|�A�|\ud83eA\udd80|2|true|true|true|true|"\ud83eA\udd80"|true|55358"#
    );
}

#[test]
fn codepoint_and_codeunit_regexp_paths_disagree_only_as_required() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
    var s='🦀', a=s[0], b=s[1], groups=s.match(/./g), w=/./gd;
    var first=w.exec(s),second=w.exec(s);
    [groups.length,groups[0]===a,groups[1]===b,s.match(/./gu).length,
        first.indices[0],second.indices[0],first[0]===a,second[0]===b,
        /^\ud83e\udd80$/.test(s),/^\ud83e\udd80$/u.test(s),
        /^[\ud800-\udbff][\udc00-\udfff]$/.test(s),/^\p{Cs}$/u.test(a),
        /\uD800/.test('\ud7ff'),s.split('')[1]===b,s.split(/(?:)/)[0]===a,
        s.replace(/./,b)===b+b,s.replaceAll('','|')==='|'+a+'|'+b+'|',
        s.replaceAll(/(?:)/gu,'|'),s.replace(a,'!')==='!'+b,s.replace(/./g,'$&')===s].join('|')
 "#
        ),
        "2|true|true|1|0,1|1,2|true|true|true|true|true|true|false|true|true|true|true||🦀||true|true"
    );
}

#[test]
fn a8_a9_a10_regexp_boundaries_backrefs_flags_and_legacy_statics() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const out = [];
        // 1. A8 start filter across 15/16, 31/32, 63/64 block boundaries + legacy statics
        for (const n of [0, 15, 16, 17, 31, 32, 33, 63, 64, 65, 96]) {
            const pad = '.'.repeat(n);
            const s = pad + 'needle_42';
            const r1 = /needle/;
            const ok = r1.test(s);
            if (!ok || RegExp.lastMatch !== 'needle' || RegExp.leftContext !== pad || RegExp.rightContext !== '_42') {
                throw new Error('A8 byte fail at ' + n);
            }
            const r2 = /NEEDLE/i;
            const m2 = r2.exec(s);
            if (!m2 || m2.index !== n || m2[0] !== 'needle') throw new Error('A8 fold fail at ' + n);
            const r3 = /[0-9]+/;
            const m3 = r3.exec(s);
            if (!m3 || m3.index !== n + 7 || m3[0] !== '42') throw new Error('A8 range fail at ' + n);
            const r4 = /needle/y;
            r4.lastIndex = n;
            if (!r4.test(s) || r4.lastIndex !== n + 6) throw new Error('A8 sticky fail at ' + n);
            // Non-ASCII boundary >= 128 on Input::Mapped
            const ms = pad + 'ſ' + 'needle';
            if (!/s/iu.test(ms) || RegExp.lastMatch !== 'ſ') throw new Error('A8 mapped fold fail at ' + n);
        }
        out.push('A8_OK');

        // 2. A9 greedy Op::Scan: classes, dot/dotAll, backtracking, /iu folding, /v sets, lookbehind
        const scanChecks = [
            /^(\w+)_(\d+)$/.exec('alpha_0123456789abcdef_9876543210').slice(1).join(':'),
            /^([^"]+)"$/.exec('0123456789abcdef0123456789abcdef"')[1].length,
            /^.*!$/.test('0123456789abcdef\n0123456789abcdef!'),
            /^.*!$/s.test('0123456789abcdef\n0123456789abcdef!'),
            /^([a-z]+)([a-z]{3})z$/.exec('abcdefghijklmnopqrstuvwxyzabcdefz').slice(1).join(':'),
            /^ſ+$/iu.test('sssSSSsssSSSsssSSS'),
            /^K+$/iu.test('kkkKKKkkkKKKkkkKKK'),
            /^[[a-z]--[aeiou]]+$/v.test('bcdfghjklmnpqrstvwxyz'),
            /(?<=[a-z]+)!/.test('0123456789abcdefghijklmnop!'),
            '   \t\n\r   abc'.match(/\s+/)[0].length,
            'deadBEEF0123456789cafeBABE!'.match(/[0-9a-fA-F]+/)[0].length,
        ];
        out.push(scanChecks.join(','));

        // 3. A10 backreferences: \1, \k<name>, duplicate names, lookbehind, direction switches,
        // empty/undefined captures, /i /u /v /y, scoped modifiers, Mapped, long prefix failing at end
        const p200 = 'abcdefghij'.repeat(20);
        const p200Mixed = p200.replace(/[acegi]/g, c => c.toUpperCase());
        const p200FailEnd = p200.slice(0, -1) + 'z';
        const backrefChecks = [
            /^([a-z]+)-\1$/.test(p200 + '-' + p200),
            /^([a-z]+)-\1$/.test(p200 + '-' + p200FailEnd),
            /^([a-z]+)-\1$/i.test(p200 + '-' + p200Mixed),
            /^([a-z]+)-\1$/i.test(p200 + '-' + p200FailEnd),
            /^(?<id>\w+)-\k<id>$/.exec('foo_123-foo_123').groups.id,
            /^(?:(?<a>one)|(?<a>two))-\k<a>$/.test('two-two'),
            /^(a)?\1b$/.test('b'),
            /^(a*)\1$/.test(''),
            /(?<=\1-(\w+)!)/.test(p200 + '-' + p200 + '!'),
            /(?<=\1-(\w+)!)/i.test(p200 + '-' + p200Mixed + '!'),
            /(?<=\1-(\w+)!)/.test(p200 + '-' + p200FailEnd + '!'),
            /(?<=(?=(\w+))\1)x/.test('ax'),
            /^([a-z]+)-(?i:\1)$/.test('abc-ABC'),
            /^(?i:([a-z]+))-(?-i:\1)$/.test('ABC-abc'),
            /^([а-яё]+)-\1$/i.test('ёжик-ЁЖИК'),
            /^(.+)-\1$/u.test('🦀🔥-🦀🔥'),
            /^(\w+)-\1$/iu.test('ſK-SK'),
            /^(\w+)-\1$/iv.test('ſK-sk'),
        ];
        out.push(backrefChecks.join(','));

        // 4. Legacy RegExp.$1 / lastMatch / contexts preserved across test() & exec()
        const capRe = /([a-z]+)-\1/g;
        const ok1 = capRe.test('..abc-abc..def-def..');
        const snap1 = [ok1, capRe.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.leftContext, RegExp.rightContext].join('/');
        const ex2 = capRe.exec('..abc-abc..def-def..');
        const snap2 = [ex2[0], ex2[1], capRe.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.rightContext].join('/');
        const noCap = /needle/g;
        const ok3 = noCap.test('0123456789abcdefneedle!');
        const snap3 = [ok3, noCap.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.leftContext, RegExp.rightContext].join('/');
        out.push(snap1, snap2, snap3);

        out.join('|')
    "#
        ),
        "A8_OK|alpha_0123456789abcdef:9876543210,32,false,true,abcdefghijklmnopqrstuvwxyzabc:def,true,true,true,true,9,26|true,false,true,false,foo_123,true,true,true,true,true,false,true,true,false,true,true,true,true|true/9/abc-abc/abc/../..def-def..|def-def/def/18/def-def/def/..|true/22/needle//0123456789abcdef/!"
    );
}

#[test]
#[ignore]
fn bench_js_regexp_a8_a9_a10() {
    use std::hint::black_box;
    use std::time::Instant;

    let mut rt = runtime();
    let setup = r#"
        const pad4k = 'a'.repeat(4096);
        const sByteLate = pad4k + 'needle';
        const sByteMiss = pad4k + 'aaaa';
        const sScanWord = 'w'.repeat(4096) + '!';
        const sScanHex = 'F'.repeat(4096) + '!';
        const half2k = 'abcdefghij'.repeat(205);
        const half2kMixed = half2k.replace(/[acegi]/g, c => c.toUpperCase());
        const sBackrefEq = half2k + '-' + half2k;
        const sBackrefI = half2k + '-' + half2kMixed;

        const reByte = /needle/;
        const reWord = /^\w+!$/;
        const reHex = /^[0-9a-fA-F]+!$/;
        const reBackEq = /^([a-z]+)-\1$/;
        const reBackI = /^([a-z]+)-\1$/i;

        function benchCompile() {
            let n = 0;
            for (let i = 0; i < 200; i++) {
                n += new RegExp('^[a-z0-9._%+-]+@\\w+\\.\\w+$', 'i').source.length;
            }
            return n;
        }
        function benchA8Late() { let c = 0; for (let i = 0; i < 500; i++) if (reByte.test(sByteLate)) c++; return c; }
        function benchA8Miss() { let c = 0; for (let i = 0; i < 500; i++) if (reByte.test(sByteMiss)) c++; return c; }
        function benchA9Word() { let c = 0; for (let i = 0; i < 500; i++) if (reWord.test(sScanWord)) c++; return c; }
        function benchA9Hex()  { let c = 0; for (let i = 0; i < 500; i++) if (reHex.test(sScanHex)) c++; return c; }
        function benchA10Eq()  { let c = 0; for (let i = 0; i < 500; i++) if (reBackEq.test(sBackrefEq)) c++; return c; }
        function benchA10I()   { let c = 0; for (let i = 0; i < 500; i++) if (reBackI.test(sBackrefI)) c++; return c; }
        [benchCompile(), benchA8Late(), benchA8Miss(), benchA9Word(), benchA9Hex(), benchA10Eq(), benchA10I()].join(',')
    "#;
    assert_eq!(run(&mut rt, setup), "5000,500,0,500,500,500,500");

    for (label, call, expected) in [
        ("JS compile (200x)", "benchCompile()", "5000"),
        ("JS A8 Byte late 4KB (500x)", "benchA8Late()", "500"),
        ("JS A8 Byte miss 4KB (500x)", "benchA8Miss()", "0"),
        ("JS A9 Word scan 4KB (500x)", "benchA9Word()", "500"),
        ("JS A9 Hex mask 4KB (500x)", "benchA9Hex()", "500"),
        ("JS A10 BackRef eq 2KBx2 (500x)", "benchA10Eq()", "500"),
        ("JS A10 BackRef /i 2KBx2 (500x)", "benchA10I()", "500"),
    ] {
        // Warmup
        assert_eq!(run(&mut rt, call), expected);
        let mut samples = Vec::with_capacity(9);
        for _ in 0..9 {
            let t0 = Instant::now();
            let got = black_box(run(&mut rt, call));
            let us = t0.elapsed().as_secs_f64() * 1e6;
            assert_eq!(got, expected);
            samples.push(us);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let med = samples[samples.len() / 2];
        let iqr = samples[(3 * samples.len()) / 4] - samples[samples.len() / 4];
        println!("{label:<34} median={med:9.1}us (IQR {iqr:6.1}us)");
    }
}
