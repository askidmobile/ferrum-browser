//! Offline integration tests for trusted inputs on a page with an enforcing CSP.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{CspPolicy, HttpClient, Url};

const REQUIRE: &str = "require-trusted-types-for 'script'";
fn page(csp: &str) -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><body><div id=target>original</div><div id=host></div>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    if !csp.is_empty() {
        rt.csp = Some(CspPolicy::parse(csp));
    }
    run(
        &mut rt,
        r#"
        const tt=trustedTypes, el=document.getElementById('target');
        function result(fn) {try { fn(); return 'ok' } catch(e) { return e.name }}
        function check(fn) {return result(fn)==='TypeError'}
    "#,
    );
    rt
}
fn run(rt: &mut JsRuntime, code: &str) -> String {
    let result = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("{e}\n{code}"));
    rt.val_to_string(&result)
}
#[test]
fn brands_and_callbacks_are_private_realm_state() {
    let mut rt = page(REQUIRE);
    assert_eq!(
        run(
            &mut rt,
            r#"
        const options={createHTML(x,suffix){return '<b>'+x+suffix+'</b>'},createScript:x=>x,createScriptURL:x=>x};
        const policy=tt.createPolicy('view',options);
        options.createHTML=()=>'<i>bad</i>';
        const trusted=policy.createHTML('hello','!');
        const forged=Object.create(TrustedHTML.prototype);
        [policy.name, policy instanceof TrustedTypePolicy,tt.isHTML(trusted),tt.isScript(trusted),
         tt.isHTML(forged),tt.isHTML(new Proxy(trusted,{})),String(trusted),JSON.stringify(trusted),
         result(()=>structuredClone(trusted)),check(()=>new TrustedHTML()),check(()=>{el.innerHTML=forged}),
         tt.emptyHTML===tt.emptyHTML,tt.isScript(tt.emptyScript),tt.defaultPolicy===null].join('|')
    "#
        ),
        r#"view|true|true|false|false|false|<b>hello!</b>|"<b>hello!</b>"|DataCloneError|true|true|true|true|true"#
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        trusted.toString=()=>'<i>bad</i>';
        el.innerHTML=trusted;
        [el.innerHTML,String(policy.createHTML('held','!'))].join('|')
    "#
        ),
        "<b>hello!</b>|<b>held!</b>"
    );
}
#[test]
fn intersection_of_policy_names_respects_case_and_duplicates() {
    let mut rt =
        page("trusted-types View default 'allow-duplicates'; trusted-types nope, trusted-types *");
    assert_eq!(
        run(
            &mut rt,
            r#"
        ['view','View','View','nope','default','default'].map(name=>result(()=>tt.createPolicy(name,{}))).join()
    "#
        ),
        "TypeError,ok,TypeError,TypeError,ok,TypeError"
    );
    rt.collect_garbage();
    assert_eq!(run(&mut rt, "check(()=>tt.createPolicy('View'))"), "true");
    let mut rt = page("default-src 'none'; trusted-types 'none' foo 'allow-duplicates'");
    assert_eq!(
        run(
            &mut rt,
            "[tt.createPolicy('foo').name,tt.createPolicy('foo').name,result(()=>tt.createPolicy('other'))].join()"
        ),
        "foo,foo,TypeError"
    );
    let mut rt = page("trusted-types 'none'");
    assert_eq!(
        run(&mut rt, "result(()=>tt.createPolicy('default'))"),
        "TypeError"
    );
    let mut rt = page("default-src 'none'");
    assert_eq!(
        run(
            &mut rt,
            "[tt.createPolicy('a').name,tt.createPolicy('a').name].join()"
        ),
        "a,a"
    );
}
#[test]
fn attribute_and_property_lookup_follow_their_own_case_rules() {
    let mut rt = page("");
    assert_eq!(
        run(
            &mut rt,
            r#"
      const svg='http://www.w3.org/2000/svg',xlink='http://www.w3.org/1999/xlink';
      [tt.getAttributeType('ScRiPt','Src'),tt.getAttributeType('div','onClick'),
       tt.getAttributeType('script','href',svg,xlink),tt.getAttributeType('script','href',svg,'other'),
       tt.getPropertyType('SCRIPT','src'),tt.getPropertyType('SCRIPT','SRC'),
       tt.getAttributeType('div','only'),tt.getPropertyType('div','textContent'),
       tt.getPropertyType('div','outerHTML'),tt.getPropertyType('iframe','srcdoc'),
       tt.getPropertyType('script','textContent')].join('|')
    "#
        ),
        "TrustedScriptURL|TrustedScript|TrustedScriptURL||TrustedScriptURL||||TrustedHTML|TrustedHTML|TrustedScript"
    );
}
#[test]
fn dom_writes_reject_plain_strings_before_mutation() {
    let mut rt = page(REQUIRE);
    assert_eq!(
        run(
            &mut rt,
            r#"
        const t='unsafe',s=document.createElement('script'),f=document.createElement('iframe');
        const a=document.createAttribute('onclick');a.value=t;
        const shadow=document.querySelector('#host').attachShadow({mode:'open'});
        const forbidden=[
         ()=>el.innerHTML=t,()=>el.outerHTML=t,()=>el.insertAdjacentHTML('afterend',t),()=>el.setHTMLUnsafe(t),
         ()=>shadow.innerHTML=t,()=>shadow.setHTMLUnsafe(t),()=>document.write(t),()=>document.writeln(t),
         ()=>document.createRange().createContextualFragment(t),()=>new DOMParser().parseFromString(t,'text/html'),
         ()=>el.setAttribute('ONCLICK',t),()=>el.setAttributeNS(null,'onerror',t),()=>el.setAttributeNode(a),
         ()=>el.attributes.setNamedItem(a),()=>s.text=t,()=>s.innerText=t,()=>s.textContent=t,
         ()=>s.src=t,()=>s.setAttribute('SRC',t),()=>s.setAttributeNS(null,'src',t),
         ()=>f.srcdoc=t,()=>f.setAttribute('srcdoc',t),()=>new Worker(t),
         ()=>Object.getOwnPropertyDescriptor(Node.prototype,'textContent').set.call(s,t)
        ];
        [forbidden.map(result).filter(x=>x!=='TypeError').join(';'),el.innerHTML,shadow.innerHTML,
         s.src,s.textContent,el.hasAttribute('onclick'),a.ownerElement===null].join('|')
    "#
        ),
        "|original||||false|true"
    );
}
#[test]
fn default_policy_receives_the_type_and_sink_and_can_refuse() {
    let mut rt = page(REQUIRE);
    assert_eq!(
        run(
            &mut rt,
            r#"
        const seen=[];
        const policy=tt.createPolicy('default',{createHTML(x,t,s){
            seen.push(t+'@'+s);
            if(x==='stop')return null;
            if(x==='err')throw new RangeError('invalid');
            return '<b>'+x+'</b>'
        }});
        el.innerHTML='alpha';
        el.firstChild.outerHTML='beta';
        el.insertAdjacentHTML('beforeend','gamma');
        const err1=result(()=>el.innerHTML='stop'),err2=result(()=>el.outerHTML='err');
        [el.innerHTML,err1,err2,seen.join(','),tt.defaultPolicy===policy].join('|')
    "#
        ),
        "<b>beta</b><b>gamma</b>|TypeError|RangeError|TrustedHTML@Element innerHTML,TrustedHTML@Element outerHTML,TrustedHTML@Element insertAdjacentHTML,TrustedHTML@Element innerHTML,TrustedHTML@Element outerHTML|true"
    );
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, "el.innerHTML='again';el.innerHTML"),
        "<b>again</b>"
    );
}

#[test]
fn script_text_must_match_at_preparation_and_obey_csp() {
    let mut rt = page(REQUIRE);
    assert_eq!(
        run(
            &mut rt,
            r#"
      const policy=tt.createPolicy('code',{createScript:x=>x,createScriptURL:x=>x});
      const good=policy.createScript('window.times+=1');
      good.toString=()=> 'window.times+=2';
      window.times=0;
      const plain=document.createElement('script');
      plain.append('window.times+=4');document.body.append(plain);
      const changed=document.createElement('script');changed.text=good;
      changed.firstChild.nodeValue='window.times+=8';document.body.append(changed);
      const s=document.createElement('script');s.textContent=good;
      document.body.append(s);document.body.append(s);
      el.setAttribute('onclick',good);el.click();
      const a=el.getAttributeNode('onclick');
      const u=policy.createScriptURL('/allowed.js');u.toString=()=>'/other.js';
      const external=document.createElement('script');external.src=u;
      [times,check(()=>a.value='bad'),a.value,external.src,check(()=>s.src=good)].join('|')
    "#
        ),
        "2|true|window.times+=1|https://example.test/allowed.js|true"
    );
    let mut rt = page("require-trusted-types-for 'script'; script-src 'none'");
    assert_eq!(
        run(
            &mut rt,
            r#"
        window.times=0;
        const src=tt.createPolicy('demo',{createScript:x=>x}).createScript('times++');
        const s=document.createElement('script');s.text=src;document.body.append(s);
        el.setAttribute('onclick',src);el.click();[times,result(()=>eval(src))].join()
    "#
        ),
        "0,EvalError"
    );
}
#[test]
fn string_compilation_preserves_trusted_script_and_fails_on_rewrite() {
    let mut rt = page("require-trusted-types-for 'script'; script-src 'trusted-types-eval'");
    assert_eq!(
        run(
            &mut rt,
            r#"
        const p=tt.createPolicy('code',{createScript:x=>x}), value=p.createScript('6*7');
        value.toString=()=> '9';
        [eval(value),(0,eval)(value),Function(p.createScript('x'),p.createScript('return x+1'))(6),
         result(()=>eval('4')),result(()=>Function('return 1')),result(()=>Function('a',value)),
         result(()=>setTimeout('4')),result(()=>setInterval('4')),typeof setTimeout(()=>{},0),
         result(()=>setTimeout(value,0)),eval(el)===el].join('|')
    "#
        ),
        "42|42|7|EvalError|EvalError|EvalError|TypeError|TypeError|number|ok|true"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        const sinks=[];
        tt.createPolicy('default',{createScript:(s,t,sink)=>{sinks.push(sink);return s==='4'?'2':s}});
        [result(()=>eval('4')),eval('5'),new Function('return 6')(),sinks.join()].join('|')
    "#
        ),
        "EvalError|5|6|eval,eval,Function"
    );
    let mut rt = page("script-src 'trusted-types-eval'");
    assert_eq!(run(&mut rt, "result(()=>eval('1'))"), "EvalError");
}
#[test]
fn javascript_navigations_pass_through_a_policy() {
    let mut rt = page(REQUIRE);
    run(&mut rt, "window.count=0");
    rt.eval_javascript_url("count=3");
    assert_eq!(run(&mut rt, "count"), "0");
    run(
        &mut rt,
        "tt.createPolicy('default',{createScript:(x,t,s)=>s==='Location href'?'count%3D5':null})",
    );
    rt.eval_javascript_url("count=7");
    assert_eq!(run(&mut rt, "count"), "5");
}
