use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
fn runtime() -> JsRuntime {
    let doc = parse_html(
        r#"<!doctype html><html><body><form action="/search"><textarea name="q"></textarea><button>Search</button></form><a href="next">Next</a></body></html>"#,
    );
    JsRuntime::new(
        doc,
        Url::parse("https://example.test/base/page.html").unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, expr: &str) -> String {
    let v = rt.eval_script(expr).unwrap();
    rt.val_to_string(&v)
}
#[test]
fn attribute_methods_belong_to_elements_when_collecting_custom_element_slots() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            const attrs = ['setAttribute', 'getAttribute', 'hasAttribute', 'removeAttribute',
                'setAttributeNS', 'getAttributeNS', 'hasAttributeNS', 'removeAttributeNS',
                'toggleAttribute'];
            const text = document.createTextNode(' ');
            const others = [Node.prototype, text, document.createComment(''),
                document.createDocumentFragment(), document, document.createAttribute('slot')];
            const elements = [document.body, document.createElementNS('http://www.w3.org/2000/svg', 'svg')];
            const exposed = attrs.every(name => Object.hasOwn(Element.prototype, name)
                && elements.every(el => typeof el[name] === 'function')
                && others.every(node => !(name in node)));
            let rejected = false;
            try { Element.prototype.getAttribute.call(text, 'slot'); }
            catch (e) { rejected = e instanceof TypeError; }
            class SlotList extends HTMLElement {
                connectedCallback() {
                    this.slots = Array.from(this.childNodes, node => node.getAttribute?.('slot') || '-');
                }
            }
            customElements.define('slot-list', SlotList);
            const host = document.createElement('slot-list');
            host.innerHTML = ' <span slot="title"></span><!-- end -->';
            document.body.appendChild(host);
            [exposed, rejected, host.slots.join('|')].join()
            "#,
        ),
        "true,true,-|title|-"
    );
}

#[test]
fn windows_binary_uses_graphical_subsystem() {
    if cfg!(windows) {
        let file = std::fs::read(env!("CARGO_BIN_EXE_ferrum-browser")).unwrap();
        assert_eq!(&file[..2], b"MZ");
        let pe = u32::from_le_bytes(file[60..64].try_into().unwrap()) as usize;
        assert_eq!(&file[pe..pe + 4], b"PE\0\0");
        assert_eq!(
            u16::from_le_bytes(file[pe + 92..pe + 94].try_into().unwrap()),
            2,
            "console subsystem would open a terminal on launch"
        );
    }
}
#[test]
fn generator_lazy_iteration_and_resumption_across_gc() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        var events='';
        function* values(n) {
            events+='A';
            try {
                const v=yield n;
                for(let i=0;i<2;i++){ yield v+i; }
                yield* [8,9];
                return 11;
            } finally {
                events+='B';
            }
        }
        var g=values(3);
    "#,
    )
    .unwrap();
    assert_eq!(eval(&mut rt, "events"), "");
    assert_eq!(eval(&mut rt, "g.next().value"), "3");
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "g.next(5).value"), "5");
    assert_eq!(eval(&mut rt, "g.next().value"), "6");
    assert_eq!(eval(&mut rt, "g.next().value"), "8");
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "g.next().value"), "9");
    assert_eq!(eval(&mut rt, "g.next().value"), "11");
    assert_eq!(eval(&mut rt, "g.next().done"), "true");
    assert_eq!(eval(&mut rt, "events"), "AB");
}
#[test]
fn generator_nested_calls_throw_and_finally() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        var events='';
        function first(){events+='first/';return 'x';}
        function use(a,b){events+=a+b+'/';}
        function* it() {
            try{use(first(),yield 1);yield 2;}
            catch(e){events+=e+'/';}
            finally{yield 3;events+='end';}
        }
        var g=it();
    "#,
    )
    .unwrap();
    assert_eq!(eval(&mut rt, "g.next().value"), "1");
    assert_eq!(eval(&mut rt, "events"), "first/");
    assert_eq!(eval(&mut rt, "g.next('y').value"), "2");
    assert_eq!(eval(&mut rt, "g.throw('error').value"), "3");
    assert_eq!(eval(&mut rt, "g.next().done"), "true");
    assert_eq!(eval(&mut rt, "events"), "first/xy/error/end");
    assert_eq!(eval(&mut rt, "g=it();g.next();g.return(23).value"), "3");
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "g.next().value"), "23");
}
#[test]
fn async_control_flow_rejection_and_order() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        var events='';
        async function f(){
            const val=await Promise.resolve(2);
            events+=val;
            let out=[];
            for(const x of [1,2,3]){
                if(x===2)continue;
                out.push(await Promise.resolve(x));
            }
            try{await Promise.reject('caught');}catch(e){events+=e;}
            return out.join(',');
        }
        f().then(v=>{events+='/'+v;});
        events+='sync';
    "#,
    )
    .unwrap();
    assert_eq!(eval(&mut rt, "events"), "sync2caught/1,3");
}
#[test]
fn dom_interfaces_and_relative_links() {
    let mut rt = runtime();
    let checks = [
        "document instanceof Document",
        "document instanceof Node",
        "document instanceof EventTarget",
        "!(document instanceof HTMLElement)",
        "document.body instanceof HTMLBodyElement",
        "document.querySelector('textarea') instanceof HTMLTextAreaElement",
        "!(document.querySelector('textarea') instanceof HTMLInputElement)",
        "document.querySelector('a').href==='https://example.test/base/next'",
        "document.querySelector('form').action==='https://example.test/search'",
        "new Text('Hi') instanceof CharacterData",
        "new DocumentFragment() instanceof Node",
        "window instanceof Window",
        "document.getElementsByName('q').length===1",
        "(document.body.compareDocumentPosition(document.querySelector('textarea')) & Node.DOCUMENT_POSITION_CONTAINED_BY)!==0",
    ];
    for expr in checks {
        assert_eq!(eval(&mut rt, expr), "true", "{expr}");
    }
    rt.eval_script("var t=new EventTarget();var count=0;function listener(ev){if(ev.target===t)count++;}t.addEventListener('go',listener);").unwrap();
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            "t.dispatchEvent(new Event('go'));t.removeEventListener('go',listener);t.dispatchEvent(new Event('go'));count"
        ),
        "1"
    );
}
#[test]
fn date_rollover_location_and_array_predicates() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            "var d=new Date('2024-02-29T23:59:59.500Z');d.setSeconds(d.getSeconds()+2);d.toISOString()"
        ),
        "2024-03-01T00:00:01.500Z"
    );
    assert_eq!(
        eval(&mut rt, "d.setUTCMonth(-1);d.toUTCString()"),
        "Fri, 01 Dec 2023 00:00:01 GMT"
    );
    assert_eq!(
        eval(&mut rt, "new Date(Date.UTC(2024,1,29)).toISOString()"),
        "2024-02-29T00:00:00.000Z"
    );
    assert_eq!(eval(&mut rt, "[10,5,11].findIndex(n=>n<6)"), "1");
    assert_eq!(eval(&mut rt, "[10,5,11].findLastIndex(n=>n>9)"), "2");
    assert_eq!(
        eval(&mut rt, "location.href===document.location.href"),
        "true"
    );
    rt.eval_script("location.replace('/results?q=rust')")
        .unwrap();
    assert_eq!(rt.pending_navigation.as_deref(), Some("/results?q=rust"));
    assert!(rt.replace_navigation);
}

#[test]
fn custom_object_keys_do_not_collide_and_arrays_can_contain_cycles() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        class Key {constructor(name) {this.name=name;} toString(){return this.name;}}
        const a=new Key('first'), b=new Key('second'), index={};
        index[a]=12;index[b]=34;
        const cycle=['start']; cycle.push(cycle,'end');
    "#,
    )
    .unwrap();
    assert_eq!(eval(&mut rt, "index[a] + index[b]"), "46");
    assert_eq!(eval(&mut rt, "String(cycle)"), "start,,end");
    assert_eq!(eval(&mut rt, "({valueOf(){return 42;}})+1"), "43");
    assert_eq!(
        eval(
            &mut rt,
            "String({[Symbol.toPrimitive](hint){return hint;}})"
        ),
        "string"
    );
}

#[test]
fn optional_chains_preserve_receiver_and_stop_at_parentheses() {
    let mut rt = runtime();
    rt.eval_script("var a=null, b={v:7,read(){return this.v;}}, hits=0;")
        .unwrap();
    assert_eq!(eval(&mut rt, "a?.get(++hits).read().x || 1"), "1");
    assert_eq!(eval(&mut rt, "a?.[hits++].call()"), "undefined");
    assert_eq!(eval(&mut rt, "hits"), "0");
    assert_eq!(eval(&mut rt, "b.read?.()"), "7");
    assert_eq!(eval(&mut rt, "(b?.read)()"), "7");
    assert!(rt.eval_script("(a?.get).x").is_err());
    assert!(rt.eval_script("b?.missing.x").is_err());
    assert_eq!(eval(&mut rt, "delete b?.v;b.v"), "undefined");
}

#[test]
fn storage_enumeration_and_property_access_share_the_same_values() {
    let mut rt = runtime();
    rt.eval_script("localStorage.foo='a';localStorage.setItem('bar',2);sessionStorage.foo='b';")
        .unwrap();
    assert_eq!(eval(&mut rt, "localStorage.length"), "2");
    assert_eq!(eval(&mut rt, "localStorage.key(2)"), "null");
    assert_eq!(
        eval(
            &mut rt,
            "localStorage.getItem('foo')+localStorage.bar+sessionStorage.foo"
        ),
        "a2b"
    );
    assert_eq!(eval(&mut rt, "Object.keys(localStorage).length"), "2");
    assert_eq!(
        eval(&mut rt, "delete localStorage.foo;localStorage.length"),
        "1"
    );
    assert_eq!(
        eval(
            &mut rt,
            "localStorage.removeItem('bar');localStorage.length"
        ),
        "0"
    );
}

#[test]
fn locale_case_and_whitespace_in_search_queries() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"'  RUST   ПоИСК'.replace(/[\s\xa0]+/g,' ').trim().toLocaleLowerCase('ru-RU')"#
        ),
        "rust поиск"
    );
    assert_eq!(
        eval(&mut rt, "'Ёж Rust'.toLocaleUpperCase('en')"),
        "ЁЖ RUST"
    );
    assert_eq!(eval(&mut rt, "'Iİ'.toLocaleLowerCase('tr')"), "ıi");
}

#[test]
fn microtasks_thenables_and_finally_preserve_order() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        var events=[], finalResult='';
        let custom={then(resolve,reject){events.push('thenable');resolve('yes');reject('no');}};
        Promise.resolve('first').then(x=>events.push(x));
        Promise.all([custom, 2]).then(r=>events.push(r.join(',')));
        Promise.reject('reason').finally(()=>Promise.resolve('cleanup')).catch(e=>{finalResult=e;});
        events.push('sync');
    "#,
    )
    .unwrap();
    assert_eq!(
        eval(&mut rt, "events.join('|')"),
        "sync|first|thenable|yes,2"
    );
    assert_eq!(eval(&mut rt, "finalResult"), "reason");
}

fn form_page() -> JsRuntime {
    let doc = parse_html(
        r#"<!doctype html><form id="search" action="/old?replace=1">
      <input id="q" name="q" required><input name="bad" value="bad" disabled>
      <label id="label" for="check">Include</label><input type="checkbox" id="check" name="include">
      <input type="radio" name="r" value="x" checked><input type="radio" name="r" id="y" value="y">
      <select id="sel" name="lang"><option value="en" selected>English</option><option value="ru">Русский</option></select>
      <button id="submitter" name="button" value="go" formaction="/submit" formmethod="post">Search</button>
      <button name="skip" value="wrong">Other</button>
      </form><input form="search" name="external" value="1">"#,
    );
    let mut rt = JsRuntime::new(
        doc,
        Url::parse("https://example.test/path").unwrap(),
        HttpClient::new(),
    );
    rt.eval_script("var f=document.querySelector('form'), q=document.getElementById('q'), btn=document.getElementById('submitter');").unwrap();
    rt
}
#[test]
fn request_submit_successful_controls_validation_and_labels() {
    let mut rt = form_page();
    rt.eval_script(
        r#"
        var seen=[], ck=document.getElementById('check');
        f.onsubmit=function(e){seen.push(e.submitter.id);};
        q.oninvalid=()=>seen.push('invalid');
        ck.onchange=()=>seen.push('change');
        f.requestSubmit(btn);
    "#,
    )
    .unwrap();
    assert!(rt.pending_form.is_none());
    assert_eq!(eval(&mut rt, "seen.join(',')"), "invalid");
    assert_eq!(
        eval(
            &mut rt,
            "q.form===f && f.q===q && f.elements.external.value==='1'"
        ),
        "true"
    );
    rt.eval_script(
        r#"
        q.value='я & x';
        document.getElementById('label').click();
        document.getElementById('y').click();
        f.elements.lang.value='ru';
        f.requestSubmit(btn);
    "#,
    )
    .unwrap();
    let req = rt.pending_form.take().unwrap();
    assert_eq!(req.method, "POST");
    assert_eq!(req.url.to_string(), "https://example.test/submit");
    assert_eq!(
        String::from_utf8(req.body.unwrap()).unwrap(),
        "q=%D1%8F+%26+x&include=on&r=y&lang=ru&button=go&external=1"
    );
    assert_eq!(eval(&mut rt, "seen.join(',')"), "invalid,change,submitter");
    assert_eq!(
        eval(&mut rt, "f.reset();q.value+':'+ck.checked+':'+f.lang.value"),
        ":false:en"
    );
}
#[test]
fn submit_bypasses_handler_but_honors_csp_and_cancelled_click_rolls_back() {
    let mut rt = form_page();
    rt.eval_script(
        r#"
        var called=0;
        var ck=document.getElementById('check');
        ck.onclick=function(){return false;}; ck.click();
        f.onsubmit=function(){called++;return false;};
        q.value='rust lang';
        btn.click();
    "#,
    )
    .unwrap();
    assert!(rt.pending_form.is_none());
    assert_eq!(eval(&mut rt, "called+':'+ck.checked"), "1:false");
    rt.eval_script("f.submit()").unwrap();
    let req = rt.pending_form.take().unwrap();
    assert_eq!(req.method, "GET");
    assert_eq!(
        req.url.to_string(),
        "https://example.test/old?q=rust+lang&r=x&lang=en&external=1"
    );
    assert_eq!(eval(&mut rt, "called"), "1");
    rt.csp = Some(ferrum_net::CspPolicy::parse("form-action 'self'"));
    rt.eval_script("f.action='https://other.test/';f.submit()")
        .unwrap();
    assert!(rt.pending_form.is_none());
}

#[test]
fn number_conversion_for_module_ids_and_nondecimal_fractions() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            "[0,35,36,1314,4485,4294967295].map(n=>n.toString(36)).join(',')"
        ),
        "0,z,10,10i,3gl,1z141z3"
    );
    assert_eq!(
        eval(
            &mut rt,
            "(-255.5).toString(16)+' '+(0.125).toString(2)+' '+(64).toString(8)"
        ),
        "-ff.8 0.001 100"
    );
    assert_eq!(eval(&mut rt, "(2**80).toString(2).length"), "81");
    assert!(rt.eval_script("(42).toString(1)").is_err());
    assert!(rt.eval_script("(42).toString(37)").is_err());
}

#[test]
fn contextual_fragments_and_live_style_sheet() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        let rng=document.createRange();rng.selectNode(document.body);
        let frag=rng.createContextualFragment('rust <b>lang</b> &amp; css');
        let el=document.createElement('li');
        let before=frag.childNodes.length;
        el.appendChild(frag);document.body.appendChild(el);
        let st=document.createElement('style');
        let detached=st.sheet;
        document.head.appendChild(st);
        let sheet=st.sheet;
        sheet.insertRule('li { color: red; }',0);
    "#,
    )
    .unwrap();
    assert_eq!(
        eval(
            &mut rt,
            "before+':'+el.textContent+':'+frag.childNodes.length"
        ),
        "3:rust lang & css:0"
    );
    assert_eq!(
        eval(
            &mut rt,
            "detached===null && sheet===st.sheet && document.styleSheets[0]===sheet && sheet.cssRules.length===1"
        ),
        "true"
    );
    assert_eq!(
        eval(&mut rt, "sheet.deleteRule(0);st.sheet.cssRules.length"),
        "0"
    );
}

#[test]
fn attributes_and_fragment_updates_are_live() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        let doc=document.implementation.createHTMLDocument("");
        let range=doc.createRange();range.selectNode(doc.body);
        let fragment=range.createContextualFragment('<b class="hit" title="book">lang</b>');
        let bold=fragment.firstChild;
        let attrs=bold.attributes;
        let info=[];
        for (let {name,value} of attrs) { info.push(name+'='+value); }
        doc.body.replaceChildren("rust ",fragment);
        let st=doc.createElement('style');doc.head.append(st);
        st.sheet.insertRule('b { color: red; }',0);
        let attr=bold.getAttributeNode('title');
        attr.value='current';
    "#,
    )
    .unwrap();
    assert_eq!(eval(&mut rt, "info.join(',')"), "class=hit,title=book");
    assert_eq!(
        eval(
            &mut rt,
            "doc.body.textContent+':'+fragment.childNodes.length"
        ),
        "rust lang:0"
    );
    assert_eq!(
        eval(
            &mut rt,
            "(st.sheet.cssRules[0] instanceof CSSStyleRule) && st.sheet.cssRules[0].selectorText==='b'"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut rt,
            "attrs.item(1)===attr && attrs.getNamedItem('title')===attr && bold.getAttribute('title')==='current'"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut rt,
            "bold.removeAttribute('title');attr.value+':'+attr.ownerElement+':'+attrs.length"
        ),
        "current:null:1"
    );
    rt.eval_script("bold.before('(');bold.after(')');bold.replaceWith('test');")
        .unwrap();
    assert_eq!(eval(&mut rt, "doc.body.textContent"), "rust (test)");
    assert!(
        rt.eval_script("doc.body.replaceChildren(doc.body)")
            .is_err()
    );
    assert_eq!(eval(&mut rt, "doc.body.textContent"), "rust (test)");
}

#[test]
fn live_collections_refresh_and_selectors_keep_snapshots() {
    let mut rt = form_page();
    rt.eval_script(
        r#"
        let els=f.elements, kids=f.children, nodes=f.childNodes, radios=els.namedItem('r');
        let live=document.getElementsByClassName('news'), frozen=document.querySelectorAll('.news');
        let before=kids.length;
        let extra=document.createElement('input');
        extra.name='added';extra.className='news';
        f.append(extra);
        radios.value='y';
        let seen=[];
        document.querySelectorAll('option').forEach(e=>seen.push(e.value));
    "#,
    )
    .unwrap();
    assert_eq!(
        eval(
            &mut rt,
            "kids===f.children && nodes===f.childNodes && kids.length===before+1 && live.item(0)===extra && live.item(1)===null && frozen.length===0"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut rt,
            "kids instanceof HTMLCollection && nodes instanceof NodeList && frozen instanceof NodeList && !Array.isArray(frozen)"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut rt,
            "els.added===extra && radios.value==='y' && radios instanceof RadioNodeList && els instanceof HTMLFormControlsCollection"
        ),
        "true"
    );
    assert_eq!(
        eval(&mut rt, "seen.join(',')+':'+[...document.forms].length"),
        "en,ru:1"
    );
    assert_eq!(
        eval(
            &mut rt,
            "extra.remove(); live.length+':'+(els.namedItem('added')===null)"
        ),
        "0:true"
    );
}

#[test]
fn web_crypto_enforces_sizes_and_fills_only_the_requested_view() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let u=new Uint8Array(38); u[1]=9; u[37]=7;
        let v=new Uint8Array(u.buffer,2,32);
        let result=crypto.getRandomValues(v);
        result===v && u[1]===9 && u[37]===7 && Array.from(v).some(n=>n!==0)
    "#
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut rt,
            "try {crypto.getRandomValues(new Uint32Array(16385))} catch(e){e.name}"
        ),
        "QuotaExceededError"
    );
    assert_eq!(
        eval(
            &mut rt,
            "try {crypto.getRandomValues(new Float32Array(3))} catch(e){e.name}"
        ),
        "TypeMismatchError"
    );
    let uuid = eval(&mut rt, "crypto.randomUUID()");
    assert_eq!(uuid.len(), 36);
    assert_eq!(&uuid[14..15], "4");
    assert!("89ab".contains(&uuid[19..20]));
}

#[test]
fn array_callbacks_use_receiver_and_observe_deletions_but_snapshot_length() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        const ctx={list:[],add(v){this.list.push(v);}};
        const input=[1,2,3,4];
        input.forEach(function(v,i,arr){
            if(i===0){delete arr[1];arr[2]=8;arr.push(9);}
            this.add(v);
        },ctx);
        const selected=ctx.list.filter(function(v){return v>this.min},{min:3});
        const sparse=new Array(4); sparse.fill(7,1,3);
        const mapped=sparse.map(function(v){return v*this.multiple;},{multiple:2});
        [ctx.list.join(','),selected.join(','),mapped.join(','),0 in mapped,2 in mapped,
          ctx.list.some(function(v,i,a){return a===ctx.list&&v===this.n},{n:8}),
          selected.every(function(v,i,a){return a===selected&&v>=this.min},{min:4})
        ].join('|')
    "#
        ),
        "1,8,4|8,4|,14,14,|false|true|true|true"
    );
}

#[test]
fn template_substitutions_handle_nested_literals_comments_and_regex() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        debugger;
        let v='}';
        `field ${ /[}]/.test(v) ? `nested ${ /* } */ ({a:42}).a }` : "bad" } end`
    "#
        ),
        "field nested 42 end"
    );
    let error = rt.eval_script("var valid=1;\nlet a=2 junk;").unwrap_err();
    assert!(error.contains("at 2:"), "{error}");
}

#[test]
fn geometry_aliases_inverse_and_coordinates_are_live() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let m=new DOMMatrix('translate(20px, 10px) scale(2)');
        let p=new DOMPoint(3,5).matrixTransform(m);
        let original=m.inverse().transformPoint(p);
        m.e=18; m.m42=8;
        [m instanceof DOMMatrixReadOnly,m.m41,m.f,m.is2D,p.x,p.y,original.x,original.y,
        m.toFloat64Array()[12],m.toString()].join('|')
    "#
        ),
        "true|18|8|true|26|20|3|5|18|matrix(2, 0, 0, 2, 18, 8)"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let rect=DOMRect.fromRect({x:10,y:20,width:-8,height:-5});
        rect.width=-4;
        let read=new DOMMatrixReadOnly([1,0,0,1,4,0]);read.m41=8;
        [rect.left,rect.top,rect.right,rect.bottom,read.e,read.isIdentity,
         new DOMMatrix().translateSelf(0,0,3).is2D,new DOMMatrix().isIdentity,
         Number.isNaN(new DOMMatrix().scale(0).inverse().a)].join('|')
    "#
        ),
        "6|15|10|20|4|false|false|true|true"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let rotated=new DOMMatrix('rotate(0.25turn)').transformPoint({x:4});
        let errors=0;
        try{DOMMatrix.fromMatrix({m12:2,b:3});}catch(e){errors++;}
        try{new DOMMatrix('garbage');}catch(e){if(e.name==='SyntaxError')errors++;}
        [Math.round(rotated.x),Math.round(rotated.y),errors].join('|')
    "#
        ),
        "0|4|2"
    );
}

#[test]
fn json_reviver_stringifier_and_invalid_input() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var calls = [];
        var data = JSON.parse('{"id":22,"map":[["a",1],["b",2]],"arr":[0,1,2],"omit":0}',function(k,v){
          calls.push(k);
          if(k==="map")return new Map(v);
          if(k==="omit" || (k==="1" && this.length===3))return undefined;
          return v;
        });
        [data.map.get("b"), data.id, 1 in data.arr, Object.hasOwn(data,"omit"),calls.join("|")].join(",")
    "#
        ),
        "2,22,false,false,id|0|1|0|0|1|1|map|0|1|2|arr|omit|"
    );
    assert_eq!(
        eval(&mut rt, r#"JSON.stringify(data,["arr","id","id"])"#),
        r#"{"arr":[0,null,2],"id":22}"#
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"JSON.stringify({date:new Date(0), x:{toJSON(k){return k}}, a:[Infinity,undefined]})"#
        ),
        r#"{"date":"1970-01-01T00:00:00.000Z","x":"x","a":[null,null]}"#
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"JSON.stringify({a:1,b:2},(k,v)=>k==='b'?undefined:v,2)"#
        ),
        "{\n  \"a\": 1\n}"
    );
    assert_eq!(
        eval(&mut rt, r#"JSON.parse('"\\uD83D\\uDE80"')"#),
        "\u{1f680}"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"var o=JSON.parse('{"__proto__":{"x":1}}');[o.__proto__.x,o.x===undefined,Object.getPrototypeOf(o)===Object.prototype].join()"#
        ),
        "1,true,true"
    );
    for text in [
        "01",
        "1.",
        "-",
        "1e+",
        "[1,]",
        "true junk",
        "{\"a\":1,}",
        "\"\\u0\u{1F680}\"",
        "\"a\nb\"",
        "\"\\x41\"",
    ] {
        let s = text.replace('\\', "\\\\").replace('\n', "\\n");
        assert!(
            rt.eval_script(&format!("JSON.parse('{s}')")).is_err(),
            "{text}"
        );
    }
    assert!(
        rt.eval_script("var cycle={};cycle.ref=cycle;JSON.stringify(cycle)")
            .is_err()
    );
    assert!(
        rt.eval_script("JSON.parse('[]',function(){throw 7})")
            .is_err()
    );
}

#[test]
fn enumeration_respects_attributes_symbols_indices_order_and_accessors() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var sym=Symbol("k"), seen=0;
        var o={z:5,10:"a",2:"b","01":3,a:9,get value(){seen++;return 11;},[sym]:7};
        Object.defineProperty(o,"hidden",{value:12});
        o.z=4;delete o.a;o.a=3;
        var spread={...o}, b=Object.assign({},o);
        [Object.keys(o).join("|"),Object.getOwnPropertyNames(o).join("|"),
        o.propertyIsEnumerable("hidden"),o.propertyIsEnumerable(sym),Reflect.ownKeys(o).pop()===sym,
        spread[sym], b[sym], Object.hasOwn(spread,"hidden"), spread.value,seen].join(",")
    "#
        ),
        "2|10|z|01|value|a,2|10|z|01|value|hidden|a,false,true,true,7,7,false,11,2"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var d=Object.getOwnPropertyDescriptors(o);
        [d.hidden.value,d.hidden.writable,d.value.enumerable,d[sym].configurable,typeof d.value.get].join()
    "#
        ),
        "12,false,true,true,function"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"var a=[,1,,3];a.x=5; [Object.keys(a).join("|"),Object.getOwnPropertyNames(a).join("|"), Object.hasOwn(a,0), Object.hasOwn(a,1)].join()"#
        ),
        "1|3|x,1|3|length|x,false,true"
    );
}

#[test]
fn frozen_and_sealed_properties_preserve_readonly_data_and_live_setters() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var assigned=0, obj={a:1, set b(x){assigned=x;}};
        obj.link=obj;
        var visitCount=0;
        function deepFreeze(v){
            if(Object.isFrozen(v))return;
            visitCount++;
            Object.freeze(v);
            for(const p of Object.getOwnPropertyNames(v)) deepFreeze(v[p]);
        }
        deepFreeze(obj);
        obj.b=3;obj.c=4;obj.a=8;
        var d=Object.getOwnPropertyDescriptor(obj,"a");
        [visitCount,obj.a,assigned,"c" in obj,delete obj.a,d.writable,d.configurable,Object.isSealed(obj),
         Object.isExtensible(obj),Reflect.defineProperty(obj,"a",{value:9}),Reflect.set(obj,"a",8)].join()
    "#
        ),
        "1,1,3,false,false,false,false,true,false,false,false"
    );
    assert!(
        rt.eval_script("Object.defineProperty(obj,'x',{value:7})")
            .is_err()
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var x=Object.seal({k:5}); x.k=1;x.extra=4;
        var y=Object.preventExtensions({a:1}); y.b=3;
        [x.k,delete x.k,Object.isFrozen(x),Object.isSealed(x), Object.keys(x),Object.keys(y),
         Reflect.setPrototypeOf(y,null),delete y.a,Object.isFrozen(y),Object.isFrozen(0)].join()
    "#
        ),
        "1,false,false,true,k,a,false,true,true,true"
    );
    assert!(
        rt.eval_script("var q={};Object.setPrototypeOf(q,q)")
            .is_err()
    );
    assert!(
        rt.eval_script("Object.defineProperty({},'prop',{value:1,get:undefined})")
            .is_err()
    );
}

#[test]
fn function_source_retains_comments_and_lexical_boundaries() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        function base (a) { /* source */ return a + 'Z'; }
        var o={ step(v) { return v + 1; } };
        var a = async (param) => param + 'x' /* outside */;
        var b = function(value){return this.parent.call(this,value)};
        function override(parent, f){
            if (f.toString().indexOf("parent") < 0) return f;
            return function(){this.parent=parent;return f.apply(this,arguments)};
        }
        var obj={func:override(base,b)};
    "#,
    );
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "obj.func('a')"), "aZ");
    assert_eq!(
        eval(&mut rt, "Function.prototype.toString.call(base)"),
        "function base (a) { /* source */ return a + 'Z'; }"
    );
    assert_eq!(
        eval(&mut rt, "o.step.toString()"),
        "step(v) { return v + 1; }"
    );
    assert_eq!(eval(&mut rt, "String(a)"), "async (param) => param + 'x'");
    assert!(
        rt.eval_script("Function.prototype.toString.call({})")
            .is_err()
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var bare={__proto__:null,val:1};
        var computed={["__proto__"]:2};
        [Object.keys(bare).join(),Object.getPrototypeOf(bare)===null,bare.__proto__===undefined,computed.__proto__].join()
    "#
        ),
        "val,true,true,2"
    );
}

#[test]
fn frozen_arrays_generic_methods_sparse_sort_and_live_index_descriptors() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var a=Object.freeze([3,1,2]), errors=0;
        for(const op of [()=>a.push(4),()=>a.pop(),()=>a.shift(),()=>a.unshift(0),()=>a.reverse(),
             ()=>a.sort(),()=>a.splice(0,1),()=>a.fill(4),()=>a.copyWithin(0,1)]){
            try{op()}catch(e){errors++}
        }
        a[0]=9;a.length=0;
        [a.join(""),delete a[2],Object.isFrozen(a),errors,a.toSorted().join(""),a.with(-1,8).join("")].join()
    "#
        ),
        "312,false,true,9,123,318"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var b = [3,,1,undefined,2], keys = a => Object.keys(a).join("");
        var sorted=b.sort((x,y)=>x-y);
        var parts=[keys(sorted),b.join(""),b.indexOf(undefined),b.includes(NaN)];
        b.reverse();parts.push(keys(b),b.indexOf(undefined));
        var old=b.splice(0,2,4);parts.push(keys(old),keys(b),b.join(""),[NaN].includes(NaN));
        parts.join()
    "#
        ),
        "0123,123,3,false,1234,1,1,0123,4321,true"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var c=[10,20];
        Object.defineProperty(c,"1",{get(){return this[0]*3},enumerable:false});
        var d={0:5,1:6,length:2};Array.prototype.push.call(d,7);
        var e=[,2,3]; e.unshift(4);
        [c.map(x=>x).join(""),keys(c),d.length,Array.prototype.shift.call(d),d[0],
          e.reduceRight((a,x)=>a*10+x),keys(e),keys(e.slice(0,3)),keys([,1].concat(e))].join()
    "#
        ),
        "1030,0,3,5,6,324,023,02,1245"
    );
    // Creating an iterator must not snapshot a trillion elements. Its
    // source is re-read by next(), while eager materialization stays bounded.
    assert_eq!(eval(&mut rt,r#"
        var huge={length:1e12}, it=Array.prototype.keys.call(huge);
        var out=[it.next().value,it.next().value]; huge.length=0;
        out.push(it.next().done); out.join()
    "#), "0,1,true");
    assert!(rt.eval_script("Array.from({length:1e12})").is_err());
    assert!(rt.eval_script("[,,,].reduce((a,b)=>a+b)").is_err());
}

#[test]
fn structured_clone_preserves_cycles_sparse_arrays_maps_and_shared_byte_views() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        var ab=new ArrayBuffer(8),u=new Uint8Array(ab),d=new DataView(ab);
        var input={d,u,ab,holes:[,1,,],date:new Date(1234)};
        input.self=input;
        input.map=new Map([[input,u]]);
        var clone=structuredClone(input);
        clone.u[2]=123;
    "#,
    )
    .unwrap();
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [clone!==input,clone.self===clone,clone.map.get(clone)===clone.u,clone.d.getUint8(2),u[2],
         clone.holes.length,0 in clone.holes,clone.date.getTime()].join()
    "#
        ),
        "true,true,true,123,0,3,false,1234"
    );
    assert_eq!(
        eval(&mut rt, "try{structuredClone(document)}catch(e){e.name}"),
        "DataCloneError"
    );
}

#[test]
fn raw_text_fallback_preserves_comment_boundaries_and_markup() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var part = document.createElement("div");
        var raw = '<!--open tile {"name":"<acme>"}--><noframes><b>text & more</b></noframes><!--close tile-->';
        part.innerHTML=raw;
        var end=part.lastChild;
        var tag=end.previousSibling.previousSibling.nodeValue.match(/^(open|close) (\w+) (.+)$/);
        [tag[1],tag[2],JSON.parse(tag[3]).name,part.childNodes.length,
          part.querySelector('b')===null,part.innerHTML===raw,end.nodeValue].join('|')
    "#
        ),
        "open|tile|<acme>|3|true|true|close tile"
    );
}

#[test]
fn large_lazy_capture_and_sticky_matches_track_progress_and_failure() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var message='open '+('Z'.repeat(70000))+'\nlast';
        var record=/^open (.*?)last$/s.exec(message);
        var re=/ab/gy, str='abab-ab', result=[record[1].length];
        result.push(re.test(str),re.lastIndex,re.exec(str).index,re.lastIndex,re.test(str),re.lastIndex);
        var ordinary=/c/;ordinary.lastIndex=3;result.push(ordinary.test('c'),ordinary.lastIndex);
        result.join()
    "#
        ),
        "70001,true,2,2,4,false,0,true,3"
    );
}

#[test]
fn primitive_wrappers_keep_internal_values_with_a_custom_new_target() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        function Target(){}
        var b=Reflect.construct(Boolean,[],Target);
        var obj=Object("letters");
        [b instanceof Target,Boolean.prototype.valueOf.call(b),Object.prototype.toString.call(b),
        (new Boolean(false)).toString(), Boolean(new Boolean(false)),new Number(255).toString(16),
        obj[2],obj.length,Object.keys(obj).length,Number(new Number(45)),JSON.stringify([new Boolean(false),obj])].join("|")
    "#
        ),
        r#"true|false|[object Boolean]|false|true|ff|t|7|7|45|[false,"letters"]"#
    );
    assert_eq!(
        eval(
            &mut rt,
            "try{Boolean.prototype.valueOf.call({})}catch(e){e.name}"
        ),
        "TypeError"
    );
}
#[test]
fn legacy_codecs_handle_utf16_and_reject_invalid_base64() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let encoded=escape("abc /éЖ🚲");
        [encoded,unescape(encoded),unescape("100%ready"),btoa(atob(" Zg ")),atob("AQI=" ).charCodeAt(1)].join("|")
    "#
        ),
        "abc%20/%E9%u0416%uD83D%uDEB2|abc /éЖ🚲|100%ready|Zg==|2"
    );
    assert!(rt.eval_script("btoa('Ж')").is_err());
    assert!(rt.eval_script("atob('Zg=')").is_err());
    assert!(rt.eval_script("atob('abc_')").is_err());
}

#[test]
fn js_strings_use_utf16_offsets_and_iterate_code_points() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var s='x😀й', it=s[Symbol.iterator](), empty=''[Symbol.iterator]();
        [s.length,s.indexOf("й"),s[3],s.charCodeAt(1),s.charCodeAt(2),s.codePointAt(1),
         s.slice(1,3),s.substr(-3,2),s.substring(3,1),s.at(-1),s.lastIndexOf("й",2),
         s.includes("😀",2),s.startsWith("й",3),s.endsWith("😀",3),
         it.next().value,empty.next().done,it===it[Symbol.iterator]()].join("|")
    "#
        ),
        "4|3|й|55357|56832|128512|😀|😀|😀|й|-1|false|true|true|x|true|true"
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [it.next().value,it.next().value,it.next().done,String.fromCharCode(55357,56832),String.fromCodePoint(128512)].join("/")
    "#
        ),
        "😀/й/true/😀/😀"
    );
    assert!(rt.eval_script("String.fromCodePoint(0x110000)").is_err());
}

#[test]
fn binary_views_keep_their_type_backing_and_metadata_across_gc() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let ab=new ArrayBuffer(12);
        let u=new Uint16Array(ab,2,4),dv=new DataView(ab,2,8);
        dv.setUint16(0,0x1234,true);
        ab.tag="original";
        let sub=u.subarray(0,2);
        let copy=ab.slice(2,4);
        [u.buffer===ab, u.buffer===dv.buffer, sub.buffer===ab, u[0],ab instanceof ArrayBuffer, u instanceof Uint16Array, u instanceof Uint8Array, ArrayBuffer.isView(dv),ArrayBuffer.isView(u),ArrayBuffer.isView(ab),u.constructor===Uint16Array,sub instanceof Uint16Array,copy.byteLength,new Uint16Array(copy)[0],Object.prototype.toString.call(u)].join('|')
    "#
        ),
        "true|true|true|4660|true|true|false|true|true|false|true|true|2|4660|[object Uint16Array]"
    );
    rt.eval_script("ab=null;dv=null;u=null;").unwrap();
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "sub.buffer.tag+'|'+sub[0]"), "original|4660");
    assert_eq!(
        eval(
            &mut rt,
            "let c=structuredClone({one:sub.buffer,two:sub}); c.one===c.two.buffer && c.one!==sub.buffer"
        ),
        "true"
    );
}

#[test]
fn binary_views_validate_bounds_before_writes_and_preserve_overlapping_source_bytes() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
    let xs=new Uint8Array([1,2,3,4,5]),ab=xs.buffer;
    function range(fn){try{fn();return false}catch(ex){return ex instanceof RangeError}}
    [
        ()=>new ArrayBuffer(-1), ()=>new ArrayBuffer(Infinity), ()=>new Float64Array(2**36),
        ()=>new Uint32Array(ab), ()=>new Uint16Array(ab,1,2), ()=>new Uint32Array(ab,4,1),
        ()=>new DataView(ab,2,7), ()=>new DataView(ab,-1),
        ()=>new DataView(ab).getUint8(4294967296),()=>xs.set([7,8],4),()=>xs.set([],9)
    ].every(range) && xs.join(',')==='1,2,3,4,5'"#
        ),
        "true"
    );
    assert_eq!(
        eval(&mut rt, r#"xs.set(xs.subarray(0,3),2); xs.join(',')"#),
        "1,2,1,2,3"
    );
    assert_eq!(
        eval(&mut rt, r#"xs.fill(9,-3,-1); xs.reverse().join(',')"#),
        "3,9,9,2,1"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"new Uint8ClampedArray([0.5,1.5,2.5,3.5,-1,265]).join()"#
        ),
        "0,2,2,4,0,255"
    );
    assert_eq!(
        eval(&mut rt, r#"new Uint8Array([-5, Infinity, 1e30]).join()"#),
        "251,0,0"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"new Uint8Array([12,3,1,50]).sort().filter(v=>v>2).map(n=>n+1).join()"#
        ),
        "4,13,51"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"xs.copyWithin(1,0,2);[...xs.entries()].map(x=>x.join(':')).join('|')"#
        ),
        "0:3|1:3|2:9|3:2|4:1"
    );
}

#[test]
fn encoding_api_respects_the_view_and_partial_code_points() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
       var enc=new TextEncoder(), dst=new Uint8Array(9).fill(90);
       var a=enc.encodeInto('Я🍑',dst.subarray(1,6));
       var b=enc.encodeInto('Я🍑',dst.subarray(1,7));
       var dec=new TextDecoder('UTF8',{fatal:true});
       var first=dec.decode(dst.subarray(1,5),{stream:true});
       [enc instanceof TextEncoder,dec instanceof TextDecoder,enc.encode().length,a.read,a.written,b.read,b.written,dst[0],dst[7],first,dec.decode(dst.subarray(5,7))].join('|')
   "#
        ),
        "true|true|0|1|2|3|6|90|90|Я|🍑"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"new TextDecoder("cp1251").decode(new Uint8Array([207,240,232,226,229,242]))"#
        ),
        "Привет"
    );
    assert_eq!(
        eval(
            &mut rt,
            "try{dec.decode(new Uint8Array([255]))}catch(e){e.name}"
        ),
        "TypeError"
    );
    assert_eq!(
        eval(&mut rt, "try{new TextDecoder('made-up')}catch(e){e.name}"),
        "RangeError"
    );
    assert_eq!(eval(&mut rt, "dec.decode(enc.encode('OK'))"), "OK");
}

#[test]
fn dataset_and_tokens_are_live_and_never_replaced_on_attribute_updates() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var el=document.querySelector('form'), ds=el.dataset, cl=el.classList, css=el.style;
        ds.searchValue='abc'; ds.key2=14; el.setAttribute('data-a--b','X');
        el.className='foo foo bar baz';
        [ds instanceof DOMStringMap, ds===el.dataset, el.getAttribute('data-search-value'), typeof ds.key2, ds['a-B'], Object.keys(ds),cl instanceof DOMTokenList,cl===el.classList,cl.length,cl.item(0),cl[1],Array.from(cl).join(':')].join('|')
    "#
        ),
        "true|true|abc|string|X|searchValue,key2,a-B|true|true|3|foo|bar|foo:bar:baz"
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        el.setAttribute('data-key2','42');delete ds.searchValue;
        cl.replace('foo','baz');cl.add('hello','x');cl.toggle('x',false);
        [ds.key2,'searchValue' in ds,el.hasAttribute('data-search-value'),String(cl),[...cl].join(' '),css===el.style].join('|')
    "#
        ),
        "42|false|false|baz bar hello|baz bar hello|true"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"try{cl.add('ok','not ok')}catch(e){e.name+'|'+cl.contains('ok')}"#
        ),
        "InvalidCharacterError|false"
    );
    assert_eq!(
        eval(&mut rt, r#"try{ds['a-b']=1}catch(e){e.name}"#),
        "SyntaxError"
    );
    assert_eq!(
        eval(&mut rt, r#"cl.value='updated';cl.remove('x');el.className"#),
        "updated"
    );
}

#[test]
fn timers_keep_arguments_alive_and_cancel_already_due_callbacks() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var order = [], skipped, task;
        setTimeout(function(a, b){
            order.push((this === window ? 'window-' : 'wrong-') + a.name + b);
            queueMicrotask(() => { clearInterval(skipped); order.push('micro'); });
        }, 0, {name:'task'}, 7);
        skipped = setTimeout(() => order.push('cancelled'), 0);
        task = setInterval(function(v){ order.push(v); clearTimeout(task); }, 0, 'interval');
    "#,
    );
    rt.collect_garbage();
    for _ in 0..3 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(
        eval(&mut rt, "order.join(',')"),
        "window-task7,micro,interval"
    );
}

#[test]
fn animation_callbacks_checkpoint_microtasks_and_idle_callbacks_have_deadlines() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var seen = [], second;
        requestAnimationFrame(t => {
            seen.push(typeof t);
            Promise.resolve().then(() => { cancelAnimationFrame(second); seen.push('checkpoint'); });
            requestAnimationFrame(() => seen.push('next'));
        });
        second = requestAnimationFrame(() => seen.push('cancelled'));
        var idle = requestIdleCallback(() => seen.push('cancelled'));
        cancelIdleCallback(idle);
        requestIdleCallback(d => seen.push([d instanceof IdleDeadline, d.didTimeout, typeof d.timeRemaining()].join('/')), {timeout:0});
    "#,
    );
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "seen.join(',')"),
        "number,checkpoint,true/false/number"
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "seen.join(',')"),
        "number,checkpoint,true/false/number,next"
    );
}

#[test]
fn timer_strings_obey_script_policy_like_dynamic_functions() {
    let mut rt = runtime();
    eval(&mut rt, "var marker = 1; setTimeout('marker += 2', 0)");
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "marker"), "3");
    rt.csp = Some(ferrum_net::CspPolicy::parse("script-src 'self'"));
    eval(
        &mut rt,
        r#"
        setTimeout('marker = 0', 0);
        try { new Function("marker = 0")(); } catch (e) { marker += 4; }
        setTimeout(() => marker += 8, 0);
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "marker"), "15");
}

#[test]
fn utf16_indexing_stays_correct_when_rotating_long_strings() {
    let mut rt = runtime();
    // Exercise ASCII, 2- and 3-byte UTF-8, surrogate pairs and cache eviction.
    let prefix = "ab\u{0416}\u{4E2D}\u{1F603}".repeat(4000);
    let js = format!(
        r#"
        var base="{prefix}", all=[], ok=true;
        for(let i=0;i<28;i++) all.push(base+String(i));
        for(let i=0;i<28;i++){{
            let s=all[i];
            ok=ok && s.length===24000+String(i).length && s.charCodeAt(23998)===0xd83d
                && s.codePointAt(23998)===0x1f603 && s.charAt(23996)===base[2]
                && s.slice(23998,24000)===base.substr(4,2) && s.substring(24000)===String(i);
        }}
        ok && ('a'.repeat(10000)+'b').at(-1)==='b'
    "#
    );
    assert_eq!(eval(&mut rt, &js), "true");
}

#[test]
fn keyed_collections_use_same_value_zero_and_live_iterators() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var k={}, m=new Map([[NaN,1],[0,2],[k,3],[NaN,4],[-0,5]]);
        var s=new Set([NaN,NaN,0,-0,k,k]), seen=[m.size,s.size,m.get(NaN),m.get(0),m.has({}),s.has(k)];
        var it=m.values();
        seen.push(it.next().value);
        m.delete(0);m.set(k,6);m.set("last",7);
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        seen.push(it.next().value);
        m.clear();m.set("more",8);
        seen.push(it.next().value, it.next().done);
        m.set("later",9);seen.push(it.next().done);
        s.forEach(function(v){ if(v!==v){s.delete(k);s.add(10);}seen.push(v); });
        seen.push(Set.prototype.values===Set.prototype.keys,Map.prototype[Symbol.iterator]===Map.prototype.entries);
        seen.join(',')
    "#
        ),
        "3,3,4,5,false,true,4,6,8,true,true,NaN,0,10,true,true"
    );
}

#[test]
fn weak_collections_mark_conditional_edges_and_reclaim_cycles() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var kept={}, retained, reference, names=[], token={};
        var registry=new FinalizationRegistry(v=>names.push(v.name));
        var cache=new WeakMap(), set=new WeakSet([kept]);
        (function (){
            var link={}, end={name:'end'};
            cache.set(kept,link);
            cache.set(link,end);
            cache.set(end,kept);
            retained=new WeakRef(end);
            var dead={};
            cache.set(dead,{back:dead});
            registry.register(dead,{name:'dead'});
            registry.register(dead,{name:'cancelled'},token);
            reference=new WeakRef(dead);
        })();
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [cache.get(cache.get(kept))===retained.deref(),set.has(kept),
         !!retained.deref(),typeof reference.deref(),typeof cache.size,names.length,
         registry.unregister(token),registry.unregister(token)].join(',')
    "#
        ),
        "true,true,true,undefined,undefined,0,true,false"
    );
    rt.tick_timers_and_raf();
    eval(&mut rt, "kept=null;");
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var bad=0;
        try{cache.set('bad',true)}catch(e){bad++}
        try{set.add(Symbol.for('bad'))}catch(e){bad++}
        try{new WeakRef(0)}catch(e){bad++}
        [names.join(' '),bad,typeof retained.deref()].join(',')
    "#
        ),
        "dead,3,undefined"
    );
}

#[test]
fn message_ports_deliver_snapshots_after_start_and_honor_close() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var pair=new MessageChannel(), send=pair.port1, recv=pair.port2, out=[];
        var obj={p:1};obj.self=obj;send.postMessage(obj);obj.p=9;
        recv.addEventListener('message',e=>{
            out.push([e.data.p,e.data===e.data.self, e.data===obj, e instanceof MessageEvent,
                      e.target===recv,e.source===null,e.ports.length].join('/'));
        },{once:true});
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "out.length"), "0");
    eval(&mut rt, "recv.start()");
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "out.join(',')"),
        "1/true/false/true/true/true/0"
    );
    eval(
        &mut rt,
        r#"
        out=[];
        recv.onmessage=e=>{
           out.push(e.data);
           Promise.resolve().then(()=>out.push('micro'));
        };
        send.postMessage('a');send.postMessage('b');
        try{send.postMessage({bad:()=>0})}catch(e){out.push(e.name)}
        send.close(); send.postMessage('ignored');
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "out.join(',')"),
        "DataCloneError,a,micro,b,micro"
    );
    assert_eq!(
        eval(
            &mut rt,
            "pair instanceof MessageChannel && send instanceof MessagePort && recv instanceof EventTarget"
        ),
        "true"
    );
}

#[test]
fn message_port_keeps_peer_and_queued_delivery_alive() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var result=[], task;
        (function(){
            const {port1, port2}=new MessageChannel();
            port1.onmessage=event=>result.push(event.data);
            task=()=>port2.postMessage(17);
        })()
    "#,
    );
    rt.collect_garbage();
    eval(&mut rt, "task();task=null");
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "result.join(',')"), "17");
}

#[test]
fn broadcasts_respect_storage_partition_origin_name_and_lifetime() {
    let bus = ferrum_js::channels::Bus::default();
    let mut sender = runtime();
    let mut peer = runtime();
    let mut other_top = runtime();
    let mut other_origin = runtime();
    let mut other_profile = runtime();
    let top = "https://example.test";
    other_origin.base_url = Url::parse("https://elsewhere.test/").unwrap();
    for rt in [&mut sender, &mut peer, &mut other_origin] {
        rt.connect_channels(&bus, top);
    }
    other_top.connect_channels(&bus, "https://different.test");
    for rt in [
        &mut sender,
        &mut peer,
        &mut other_top,
        &mut other_origin,
        &mut other_profile,
    ] {
        eval(
            rt,
            r#"
            var ch=new BroadcastChannel('topic'), seen=[];
            ch.onmessage=e=>seen.push(e.data.name+'@'+e.origin);
            new BroadcastChannel('other').onmessage=()=>seen.push('wrong');
        "#,
        );
    }
    eval(
        &mut sender,
        "var data={name:'first'};ch.postMessage(data);data.name='mutated'",
    );
    peer.collect_garbage();
    peer.tick_timers_and_raf();
    assert_eq!(
        eval(&mut peer, "seen.join(',')"),
        "first@https://example.test"
    );
    for rt in [
        &mut sender,
        &mut other_top,
        &mut other_origin,
        &mut other_profile,
    ] {
        rt.tick_timers_and_raf();
        assert_eq!(eval(rt, "seen.length"), "0");
    }
    eval(&mut sender, "ch.postMessage({name:'second'})");
    eval(
        &mut peer,
        "ch.close();try { ch.postMessage(2) } catch(e) {seen.push(e.name)}",
    );
    peer.tick_timers_and_raf();
    assert_eq!(
        eval(&mut peer, "seen.join(',')"),
        "first@https://example.test,InvalidStateError"
    );
    other_origin.frames.opaque = true;
    assert_eq!(
        eval(
            &mut other_origin,
            "var name='';try { new BroadcastChannel('t') } catch(e){ name=e.name; } name"
        ),
        "SecurityError"
    );
}

#[test]
fn file_reader_preserves_bytes_orders_progress_and_handles_reentrant_reads() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var out=[], r=new FileReader(), file=new File([new Uint8Array([0xcf,0xf0])],"t.txt",{type:"text/plain;charset=windows-1251"});
        r.onloadstart=e=>out.push(e.type+'-'+r.readyState);
        r.addEventListener('progress', e=>out.push([e instanceof ProgressEvent,e.loaded,e.total].join('/')));
        r.onload=e=>{
            if(typeof r.result==="string") {
                out.push(r.result.charCodeAt(0),e.target===r);
                r.readAsArrayBuffer(file);
            }else{out.push(new Uint8Array(r.result)[1]);}
        };
        r.onloadend=()=>out.push('end');
        r.readAsText(file);
        try{r.readAsDataURL(file)}catch(e){out.push(e.name)}
    "#,
    );
    assert_eq!(
        eval(
            &mut rt,
            "[r.readyState,r.result===null,out.length].join(',')"
        ),
        "1,true,1"
    );
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "out.join(',')"),
        "InvalidStateError,loadstart-1,true/2/2,1055,true,loadstart-1,true/2/2,240,end"
    );
    eval(
        &mut rt,
        r#"
        var log=[], a=new FileReader(), b=new Blob(['abc'],{type:"text/plain"});
        a.onabort=()=>log.push('abort');
        a.onloadend=()=>log.push('end');
        a.onload=()=>log.push(a.result);
        a.readAsText(b);a.abort();a.readAsDataURL(b);
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "log.join(',')"),
        "abort,end,data:text/plain;base64,YWJj,end"
    );
}

#[test]
fn animation_effect_seeking_changes_rendered_geometry_without_editing_inline_style() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var box=document.createElement('div');
        box.style.cssText='position:absolute;left:10px;top:0;width:100px;height:20px;opacity:0.3';
        document.body.append(box);
        var baseLeft=box.getBoundingClientRect().left;
        var anim=box.animate([{opacity:0,transform:'translateX(0px)'},{opacity:1,transform:'translateX(50%)'}],
            {duration:2000,fill:'both',id:'slide'});
        anim.pause();anim.currentTime=1000;
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [anim instanceof Animation, anim.effect instanceof KeyframeEffect,anim.playState,
         anim.effect.getComputedTiming().progress,anim.effect.getKeyframes().length,
         box.getAnimations()[0]===anim,document.getAnimations().length,getComputedStyle(box).opacity,
         box.style.opacity,box.getBoundingClientRect().left-baseLeft].join(',')
    "#
        ),
        "true,true,paused,0.5,2,true,1,0.5,0.3,25"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        box.style.opacity='0.8';anim.cancel();
        [anim.playState,anim.currentTime===null,box.getAnimations().length,getComputedStyle(box).opacity,
         box.getBoundingClientRect().left-baseLeft].join(',')
    "#
        ),
        "idle,true,0,0.8,0"
    );
}

#[test]
fn animation_finished_and_cancelled_promises_follow_timeline_events() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var el=document.querySelector('button'), log=[];
        var a=el.animate({opacity:[0,0.4,1]}, {duration:300,iterations:2,direction:'alternate',fill:'forwards'});
        a.onfinish=()=>log.push('event');
        a.finished.then(v=>log.push(v===a?'promise':'bad'));
        a.finish();
    "#,
    );
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [a.playState,a.currentTime,getComputedStyle(el).opacity,a.effect.getComputedTiming().currentIteration,log.join('/')].join(',')
    "#
        ),
        "finished,600,0,1,promise/event"
    );
    eval(
        &mut rt,
        r#"
        log=[];a.play();a.oncancel=()=>log.push('cancel');
        a.finished.catch(e=>log.push(e.name));a.cancel();
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "log.join(',')"), "AbortError,cancel");
}

#[test]
fn css_animation_below_display_none_is_cancelled_and_recreated_on_show() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
                var style=document.createElement('style'), wrap=document.createElement('div');
                style.textContent='@keyframes spin{to{opacity:0}} .spinner {animation:spin 10s infinite}';
                document.head.appendChild(style);
                var icon=document.createElement('div');
                icon.className='spinner';
                wrap.appendChild(icon);
                wrap.style.display='none';
                document.body.appendChild(wrap);
                icon.getAnimations().length
            "#
        ),
        "0"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
                wrap.style.display='block';
                var previous=icon.getAnimations()[0];
                wrap.style.visibility='hidden';
                previous instanceof CSSAnimation && icon.getAnimations()[0]===previous
            "#
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut rt,
            "wrap.style.display='none';[icon.getAnimations().length,previous.playState].join(',')"
        ),
        "0,idle"
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            "wrap.style.display='block';var next=icon.getAnimations()[0];next instanceof CSSAnimation && next!==previous"
        ),
        "true"
    );
}

#[test]
fn css_animations_pause_seek_and_do_not_restart_during_style_recalculation() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var sheet=document.createElement("style");
        sheet.textContent="@keyframes reveal {to{opacity:1} from {opacity:0} 50%{opacity:0.6}} .fade {animation: reveal 4s linear -1s both paused;}";
        document.head.appendChild(sheet);
        var button=document.querySelector("button"), events=[];
        document.body.addEventListener("animationstart",e=>events.push([e.animationName,e.elapsedTime].join('/')));
        button.onanimationend=e=>events.push(e.type);
        button.className="fade";
        var animation=button.getAnimations()[0];
        [animation instanceof CSSAnimation, animation instanceof Animation, animation.playState,getComputedStyle(button).opacity].join(',')
    "#
        ),
        "true,true,paused,0.3"
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        animation.currentTime=1000;document.body.setAttribute('data-change','x');
        [button.getAnimations()[0]===animation,getComputedStyle(button).opacity,events.join(',')].join(',')
    "#
        ),
        "true,0.6,reveal/1"
    );
    eval(&mut rt, "animation.finish()");
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            "[events.join(','),getComputedStyle(button).opacity].join(',')"
        ),
        "reveal/1,animationend,1"
    );
}

#[test]
fn css_transition_tracks_changed_values_and_dispatches_bubbling_end_once() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var el=document.querySelector('form'), log=[];
        el.style.cssText="opacity:0; transition:opacity 800ms linear";
        var oldOpacity=getComputedStyle(el).opacity;
        el.style.opacity=1;
        document.body.addEventListener('transitionend', e=>log.push([e.propertyName,e.elapsedTime,e instanceof TransitionEvent].join('/')));
        var change=el.getAnimations()[0];
        change.pause();change.currentTime=400;
        [oldOpacity,change instanceof CSSTransition,change.transitionProperty,getComputedStyle(el).opacity].join(',')
    "#
        ),
        "0,true,opacity,0.5"
    );
    eval(&mut rt, "change.finish()");
    rt.tick_timers_and_raf();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            "[log.join(','),getComputedStyle(el).opacity,el.getAnimations().length].join(',')"
        ),
        "opacity/0.8/true,1,0"
    );
}

#[test]
fn contextual_fragment_scripts_connect_once_and_respect_nonce() {
    let mut rt = runtime();
    rt.csp = Some(ferrum_net::CspPolicy::parse("script-src 'nonce-ferrum'"));
    let result = eval(
        &mut rt,
        r#"
        var order=[], r=document.createRange(), f=r.createContextualFragment(
            '<script nonce="ferrum">order.push(document.currentScript.id || "script",document.getElementById("after").textContent)</script>'+
            '<span id="after">sibling</span><script>order.push("blocked")</script>'+
            '<script type="application/json" nonce="ferrum">order.push("data")</script>');
        var box=document.createElement('section');
        box.appendChild(f);order.push('detached');
        document.body.appendChild(box);box.remove();document.body.appendChild(box);
        box.innerHTML='<script nonce="ferrum">order.push("inert")</script>';
        order.push(document.currentScript===null);
        order.join(',')
    "#,
    );
    assert_eq!(result, "detached,script,sibling,true");
}

#[test]
fn idle_callbacks_run_as_separate_ordered_tasks_with_readonly_deadlines() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
      let seen=[],expired,cancelled;
      const plain = d => { seen.push("ordinary:"+d.didTimeout); };
      requestIdleCallback(function (d){
        "use strict";
        seen.push(["zero",this===undefined,d.didTimeout,Object.hasOwn(d,"didTimeout"),
                  Object.prototype.toString.call(d),d.timeRemaining()<=50].join(":"));
        requestIdleCallback(plain);
      },{timeout:0});
      requestIdleCallback(d=>{seen.push("later:"+d.didTimeout);},{timeout:3});
      requestIdleCallback(function(d){
        "use strict";
        expired=d;
        seen.push(["first",this===undefined,d.didTimeout,d.timeRemaining()].join(":"));
        Promise.resolve().then(()=>cancelIdleCallback({valueOf:()=>cancelled}));
      },{timeout:{valueOf:()=>1}});
      cancelled=requestIdleCallback(()=>seen.push("cancelled"),{timeout:2});
    "#,
    );
    std::thread::sleep(std::time::Duration::from_millis(6));
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "seen.join()"),
        "first:true:true:0,later:true,zero:true:false:false:[object IdleDeadline]:true"
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let failures=0;
        for(let fn of [()=>requestIdleCallback(()=>{},true),
           ()=>requestIdleCallback(()=>{},{timeout:Symbol()}),()=>cancelIdleCallback(),
           ()=>IdleDeadline.prototype.timeRemaining.call({}),()=>IdleDeadline.prototype.didTimeout,
           ()=>cancelIdleCallback(1n)]){
             try{fn()}catch(e){if(e instanceof TypeError)failures++}
        }
        [seen.at(-1),expired.didTimeout,expired.timeRemaining(),Reflect.set(expired,"didTimeout",false),failures].join()
    "#
        ),
        "ordinary:false,true,0,false,6"
    );
}

#[test]
fn timer_conversions_can_throw_before_the_task_is_registered() {
    let mut rt = runtime();
    let result = eval(
        &mut rt,
        r#"
        let seen=[], ids=[];
        const marker={valueOf(){throw 9}};
        for(const start of [setTimeout,setInterval]){
            for(const v of [1n,Symbol(),marker]){
                try{ids.push(start(()=>seen.push("unexpected"),v));}
                catch(e){seen.push(e.name||e)}
            }
            try{ids.push(start({toString(){seen.push("handler");return "1"}},marker))}
            catch(e){seen.push(e.name||e)}
        }
        for(const id of ids)clearTimeout(id);
        for(const cancel of [clearTimeout,clearInterval,cancelAnimationFrame,cancelIdleCallback]){
            for(const arg of [[],[1n],[Symbol()],[marker]]){
                try{seen.push(typeof cancel(...arg))}
                catch(e){seen.push(e.name||e)}
            }
        }
        for(const accept of [requestIdleCallback,requestAnimationFrame]){
            try{accept(new Proxy({},{}))}
            catch(e){seen.push(e.name)}
        }
        seen.join()
        "#,
    );
    assert_eq!(
        result,
        concat!(
            "TypeError,TypeError,9,handler,9,TypeError,TypeError,9,handler,9,",
            "undefined,TypeError,TypeError,9,undefined,TypeError,TypeError,9,",
            "TypeError,TypeError,TypeError,9,TypeError,TypeError,TypeError,9,",
            "TypeError,TypeError"
        )
    );
    assert_eq!(eval(&mut rt, "ids.length"), "0");
    assert!(!rt.has_active_animations());
}

#[test]
fn cancel_uses_the_numeric_primitive_and_wraps_the_handle() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        let seen=[];
        let early=setTimeout(()=>seen.push("timeout"),0);
        clearInterval({valueOf(){seen.push("cross");return 2**32+early}});
        let frame=requestAnimationFrame(()=>seen.push("frame"));
        cancelAnimationFrame({valueOf(){seen.push("raf");return frame+0.6}});
        setTimeout(function(){"use strict";seen.push(this===window?"timer":"bad")},-1);
        requestAnimationFrame(function(){"use strict";seen.push(this===undefined?"paint":"wrong")});
        requestIdleCallback(function(){"use strict";seen.push(this===undefined?"idle":"wrong")});
        "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "seen.join()"), "cross,raf,timer,paint,idle");
}

#[test]
fn scheduler_message_and_timer_chain_progresses_within_one_tick() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var out = [];
        const {port1, port2} = new MessageChannel();
        port1.onmessage = e => {
            out.push(e.data);
            if (e.data < 3) port2.postMessage(e.data + 1);
            else setTimeout(() => out.push('timer'), 0);
        };
        port2.postMessage(1);
        "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "out.join(',')"), "1,2,3,timer");
}

#[test]
fn scope_direct_child_query_skips_descendants() {
    let doc = parse_html(
        r#"<!doctype html><div id="x"><script data-apiary="chunks"></script><div id="inner"><noframes data-apiary="patch"></noframes></div><noframes data-apiary="patch"></noframes><script data-apiary="marker"></script></div>"#,
    );
    let mut rt = JsRuntime::new(
        doc,
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var list = document.getElementById('x').querySelectorAll(':scope > [data-apiary]');
            Array.from(list).map(n => n.tagName + ':' + n.dataset.apiary).join(',')
            "#
        ),
        "SCRIPT:chunks,NOFRAMES:patch,SCRIPT:marker"
    );
}

#[test]
fn pseudo_element_keyframes_transitions_and_waapi_animate_tick_and_expose_pseudo_target() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var style = document.createElement('style');
            style.textContent = `
                @keyframes pulse { from { opacity: 0; } to { opacity: 1; } }
                #host { position: relative; width: 80px; height: 20px; }
                #host::before { content: ""; display: block; width: 20px; height: 20px; animation: pulse 400ms linear paused; }
                #host::after { content: ""; display: block; width: 20px; height: 20px; opacity: 0.2; transition: opacity 400ms linear; }
                #host.active::after { opacity: 1; }
            `;
            document.head.appendChild(style);
            var wrap = document.createElement('div');
            var host = document.createElement('div');
            host.id = 'host';
            wrap.appendChild(host);
            document.body.appendChild(wrap);

            var events = [];
            host.addEventListener('animationstart', e => events.push('astart:' + e.animationName + ':' + e.pseudoElement));
            host.addEventListener('animationend', e => events.push('aend:' + e.animationName + ':' + e.pseudoElement));
            host.addEventListener('transitionend', e => events.push('tend:' + e.propertyName + ':' + e.pseudoElement));

            var anims = host.getAnimations();
            var sub = wrap.getAnimations({ subtree: true });
            var beforeAnim = anims[0];
            beforeAnim.currentTime = 200;

            // Trigger ::after transition by adding class
            var initialAfter = getComputedStyle(host, '::after').opacity;
            host.className = 'active';
            var allAnims = host.getAnimations();
            var afterTrans = allAnims.find(a => a.effect.pseudoElement === '::after');
            afterTrans.pause();
            afterTrans.currentTime = 200;

            // Also test WAAPI element.animate with pseudoElement
            var waapi = host.animate({ backgroundColor: ['rgb(0, 0, 0)', 'rgb(200, 0, 0)'] }, {
                duration: 400,
                fill: 'both',
                pseudoElement: '::before'
            });
            waapi.pause();
            waapi.currentTime = 200;

            var badErr = '';
            try {
                host.animate({ opacity: [0, 1] }, { duration: 100, pseudoElement: 'not-a-pseudo' });
            } catch (e) {
                badErr = e.name;
            }

            [
                anims.length,
                sub.length,
                beforeAnim instanceof CSSAnimation,
                beforeAnim.effect.pseudoElement,
                getComputedStyle(host, '::before').opacity,
                initialAfter,
                afterTrans instanceof CSSTransition,
                afterTrans.effect.pseudoElement,
                getComputedStyle(host, '::after').opacity,
                waapi.effect.pseudoElement,
                getComputedStyle(host, '::before').backgroundColor,
                badErr
            ].join('|')
            "#
        ),
        "1|1|true|::before|0.5|0.2|true|::after|0.6|::before|rgb(100, 0, 0)|SyntaxError"
    );
    eval(&mut rt, "beforeAnim.finish(); afterTrans.finish();");
    rt.tick_timers_and_raf();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "events.join(',')"),
        "astart:pulse:::before,aend:pulse:::before,tend:opacity:::after"
    );
}

#[test]
fn css_motion_interpolates_extended_properties_and_expands_transition_shorthands() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var style = document.createElement('style');
            style.textContent = `
                #card {
                    width: 100px; height: 100px;
                    background-position: 0% 50%;
                    border: 2px solid rgb(0, 0, 0);
                    border-radius: 4px;
                    box-shadow: 0px 0px 0px 0px rgba(0, 0, 0, 0);
                    filter: blur(0px) brightness(1);
                    clip-path: inset(0% 100% 0% 0%);
                    margin: 4px 8px;
                    padding: 2px 6px;
                    transition:
                        background-position 400ms linear,
                        border-color 400ms linear,
                        border-radius 400ms linear,
                        box-shadow 400ms linear,
                        filter 400ms linear,
                        clip-path 400ms linear,
                        margin 400ms linear,
                        padding 400ms linear;
                }
                #card.on {
                    background-position: 100% 50%;
                    border-bottom-color: rgb(200, 100, 0);
                    border-radius: 24px;
                    box-shadow: 0px 10px 20px 4px rgb(0, 100, 200);
                    filter: blur(10px) brightness(1.5);
                    clip-path: inset(0% 0% 0% 0%);
                    margin: 14px 28px;
                    padding: 12px 26px;
                }
                #line {
                    stroke: rgb(0, 0, 0);
                    fill: rgb(0, 0, 0);
                    stroke-dasharray: 200;
                    stroke-dashoffset: 200;
                    transition: stroke-dashoffset 400ms linear, fill 400ms linear, stroke 400ms linear;
                }
                #line.draw {
                    stroke: rgb(0, 200, 100);
                    fill: rgb(100, 50, 200);
                    stroke-dashoffset: 0;
                }
            `;
            document.head.appendChild(style);
            var card = document.createElement('div');
            card.id = 'card';
            document.body.appendChild(card);
            var svgWrap = document.createElement('div');
            svgWrap.innerHTML = '<svg width="40" height="40"><path id="line" d="M0 0 L40 40"/></svg>';
            document.body.appendChild(svgWrap);
            var line = document.getElementById('line');

            // Initial cascade
            void getComputedStyle(card).marginTop;
            void getComputedStyle(line).strokeDashoffset;

            // Trigger transitions
            card.className = 'on';
            line.setAttribute('class', 'draw');

            for (var a of document.getAnimations()) {
                a.pause();
                a.currentTime = 200;
            }
            var cs = getComputedStyle(card);
            var ls = getComputedStyle(line);
            [
                cs.backgroundPosition,
                cs.borderBottomColor,
                cs.borderRadius,
                cs.filter,
                cs.clipPath,
                cs.marginTop,
                cs.marginLeft,
                cs.paddingTop,
                cs.paddingLeft,
                ls.strokeDashoffset,
                ls.fill,
                ls.stroke
            ].join('|')
            "#
        ),
        "50% 50%|rgb(100, 50, 0)|14px|blur(5px) brightness(1.25)|inset(0px 50% 0px 0px)|9px|18px|7px|16px|100px|rgb(50, 25, 100)|rgb(0, 100, 50)"
    );
}

#[test]
fn get_computed_style_serializes_stylesheet_animation_and_transition_properties() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var style = document.createElement('style');
            style.textContent = `
                @keyframes marquee { from { transform: translate3d(0,0,0); } to { transform: translate3d(-50%,0,0); } }
                #ticker {
                    animation: marquee 42s linear 500ms infinite alternate both paused;
                    transition: opacity 250ms ease-out 50ms, transform 1s linear;
                }
                #ticker::before {
                    content: "";
                    animation-name: marquee;
                    animation-duration: 200ms;
                    transition-duration: 150ms, 300ms;
                }
                #plain { display: block; }
            `;
            document.head.appendChild(style);
            var ticker = document.createElement('div');
            ticker.id = 'ticker';
            var plain = document.createElement('div');
            plain.id = 'plain';
            document.body.append(ticker, plain);

            var t = getComputedStyle(ticker);
            var b = getComputedStyle(ticker, '::before');
            var p = getComputedStyle(plain);
            [
                t.animationName,
                t.animationDuration,
                t.animationTimingFunction,
                t.animationDelay,
                t.animationIterationCount,
                t.animationDirection,
                t.animationFillMode,
                t.animationPlayState,
                t.transitionProperty,
                t.transitionDuration,
                t.transitionTimingFunction,
                t.transitionDelay,
                b.animationName,
                b.animationDuration,
                b.transitionDuration,
                p.animationName,
                p.animationDuration,
                p.transitionProperty,
                p.transitionDuration
            ].join('|')
            "#
        ),
        "marquee|42s|linear|0.5s|infinite|alternate|both|paused|opacity, transform|0.25s, 1s|ease-out, linear|0.05s, 0s|marquee|0.2s|0.15s, 0.3s|none|0s|all|0s"
    );
}

#[test]
fn width_max_content_marquee_translate_uses_unclamped_intrinsic_width() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var style = document.createElement('style');
            style.textContent = `
                body { margin: 0; }
                #vp { width: 400px; overflow: hidden; }
                #ticker { display: flex; gap: 20px; width: max-content; transform: translate3d(-50%, 0, 0); }
                #fit { display: flex; flex-wrap: wrap; gap: 20px; width: fit-content; }
                .seg { width: 300px; height: 24px; flex-shrink: 0; }
            `;
            document.head.appendChild(style);
            var vp = document.createElement('div');
            vp.id = 'vp';
            vp.innerHTML =
                '<div id="ticker">' + '<div class="seg"></div>'.repeat(6) + '</div>' +
                '<div id="fit">' + '<div class="seg"></div>'.repeat(6) + '</div>';
            document.body.appendChild(vp);
            var ticker = document.getElementById('ticker');
            var fit = document.getElementById('fit');
            var r = ticker.getBoundingClientRect();
            var rf = fit.getBoundingClientRect();
            // 6 * 300 + 5 * 20 = 1900px, translate3d(-50%) => left = -950px!
            [Math.round(r.width), Math.round(r.left), Math.round(rf.width), getComputedStyle(ticker).transform].join('|')
            "#
        ),
        "1900|-950|400|matrix(1, 0, 0, 1, -950, 0)"
    );
}

#[test]
fn computed_style_preserves_svg_paint_server_urls_and_percentage_border_radius_transitions() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var style = document.createElement('style');
            style.textContent = `
                #p_sheet { fill: url(#grad1); stroke: url(#grad2); }
                #p_override { fill: url(#grad1); fill: rgb(10, 20, 30); }
                #p_reset { fill: url(#grad1); fill: initial; stroke: url(#grad2); stroke: initial; }
                #pill { width: 100px; height: 100px; border-radius: 0%; transition: border-radius 1000ms linear; }
                #pill.round { border-radius: 50%; }
            `;
            document.head.appendChild(style);
            var host = document.createElement('div');
            host.innerHTML =
                '<svg width="20" height="20">' +
                  '<defs><linearGradient id="grad1"></linearGradient><linearGradient id="grad2"></linearGradient></defs>' +
                  '<path id="p_inline" style="fill: url(#grad1); stroke: url(#grad2)" d="M0 0h10v10z"/>' +
                  '<path id="p_attr" fill="url(#grad1)" stroke="url(#grad2)" d="M0 0h10v10z"/>' +
                  '<path id="p_sheet" d="M0 0h10v10z"/>' +
                  '<path id="p_override" d="M0 0h10v10z"/>' +
                  '<path id="p_reset" d="M0 0h10v10z"/>' +
                '</svg>' +
                '<div id="pill"></div>';
            document.body.appendChild(host);

            var pill = document.getElementById('pill');
            getComputedStyle(pill).borderRadius;
            pill.className = 'round';
            var anims = pill.getAnimations();
            anims.forEach(a => { a.pause(); a.currentTime = 500; });

            var pi = getComputedStyle(document.getElementById('p_inline'));
            var pa = getComputedStyle(document.getElementById('p_attr'));
            var ps = getComputedStyle(document.getElementById('p_sheet'));
            var po = getComputedStyle(document.getElementById('p_override'));
            var pr = getComputedStyle(document.getElementById('p_reset'));
            var br = getComputedStyle(pill);
            [
                pi.fill,
                pi.stroke,
                pa.fill,
                pa.stroke,
                ps.fill,
                ps.stroke,
                po.fill,
                pr.fill,
                pr.stroke,
                br.borderRadius,
                br.borderTopLeftRadius
            ].join('|')
            "#
        ),
        "url(#grad1)|url(#grad2)|url(#grad1)|url(#grad2)|url(#grad1)|url(#grad2)|rgb(10, 20, 30)|rgb(0, 0, 0)|none|25%|25%"
    );
}

#[test]
fn effect_pseudo_element_retargeting_and_current_color_shadow_animation() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var style = document.createElement('style');
            style.textContent = `
                #host::before { content: "A"; opacity: 1; }
                #host::after { content: "B"; opacity: 1; }
                #pos_host::after { content: "X"; position: absolute; left: 0; top: 0; }
                #glow { color: rgb(0, 0, 0); }
            `;
            document.head.appendChild(style);
            var host = document.createElement('div');
            host.id = 'host';
            var posHost = document.createElement('div');
            posHost.id = 'pos_host';
            var glow = document.createElement('div');
            glow.id = 'glow';
            document.body.append(host, posHost, glow);

            var pa = posHost.animate([{ opacity: 0 }, { opacity: 1 }], {
                duration: 1000,
                pseudoElement: '::after'
            });
            pa.pause();
            pa.currentTime = 500;
            var posAfterOpacity = getComputedStyle(posHost, '::after').opacity;

            var a = host.animate([{ opacity: 0 }, { opacity: 1 }], {
                duration: 1000,
                pseudoElement: '::before'
            });
            a.pause();
            a.currentTime = 500;
            var before1 = getComputedStyle(host, '::before').opacity;
            var after1 = getComputedStyle(host, '::after').opacity;

            a.effect.pseudoElement = '::after';
            var before2 = getComputedStyle(host, '::before').opacity;
            var after2 = getComputedStyle(host, '::after').opacity;
            var badErr = '';
            try { a.effect.pseudoElement = '::bogus'; } catch (e) { badErr = e.name; }

            var g = glow.animate([
                { color: 'rgb(255, 0, 0)', boxShadow: '0px 0px 0px currentColor' },
                { color: 'rgb(0, 0, 255)', boxShadow: '0px 0px 10px currentColor' }
            ], { duration: 1000 });
            g.pause();
            g.currentTime = 500;
            var gs = getComputedStyle(glow);

            // Animating a numeric width over `width: min-content` inside `width: max-content`
            // must clear intrinsic width metadata and never recurse infinitely during layout.
            var wrap = document.createElement('div');
            wrap.style.width = 'max-content';
            var inner = document.createElement('div');
            inner.style.width = 'min-content';
            inner.textContent = 'alpha beta';
            wrap.appendChild(inner);
            document.body.appendChild(wrap);
            var wAnim = inner.animate([{ width: '100px' }, { width: '200px' }], { duration: 1000 });
            wAnim.pause();
            wAnim.currentTime = 500;
            var wr = wrap.getBoundingClientRect();
            var ir = inner.getBoundingClientRect();

            [
                before1, after1, before2, after2, a.effect.pseudoElement, badErr,
                posAfterOpacity, gs.color, gs.boxShadow, Math.round(ir.width), Math.round(wr.width)
            ].join('|')
            "#
        ),
        "0.5|1|1|0.5|::after|SyntaxError|0.5|rgb(128, 0, 128)|rgb(128, 0, 128) 0px 0px 5px 0px|150|150"
    );
}
