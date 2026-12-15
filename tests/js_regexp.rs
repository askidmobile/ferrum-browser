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
