use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    let html = r#"<!doctype html><body><form id="f" action="/send">
       <input name="x" value="1"><input name="x" value="2">
       <input name="ignored" disabled><button name="go" value="on">Send</button></form>
       <a href="sub?q=1#here">link</a></body>"#;
    JsRuntime::new(
        parse_html(html),
        Url::parse("https://example.org/dir/page").unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, code: &str) -> String {
    match rt.eval_script(code) {
        Ok(v) => rt.val_to_string(&v),
        Err(e) => panic!("Unexpected JS error: {e:?} in {code}"),
    }
}
#[test]
fn url_fields_and_live_search_parameters() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var url=new URL('../sort?z=2&x=1&x=a+b#hi',location);
        var p=url.searchParams;
        p.append('a','x ~+*&');
        p.sort();
        [p.size,p.getAll('x').join('|'),url.href].join(',')
    "#
        ),
        "4,1|a b,https://example.org/sort?a=x+%7E%2B*%26&x=1&x=a+b&z=2#hi"
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        url.search='?x=one&x=two&x=three';
        p.delete('x','two');
        url.port='8443'; url.hostname='WWW.example.com'; url.hash='two words';
        url.pathname='path?a#b';
        [p===url.searchParams, p.has('x','two'), url.origin,url.toString()].join('|')
    "#
        ),
        "true|false|https://www.example.com:8443|https://www.example.com:8443/path%3Fa%23b?x=one&x=three#two%20words"
    );
    assert_eq!(
        eval(
            &mut rt,
            "url.href='https://host:443/path';p.set('q','я +&'); JSON.stringify(url)"
        ),
        r#""https://host/path?q=%D1%8F+%2B%26""#
    );
    assert_eq!(
        eval(
            &mut rt,
            "[URL.parse('bad'),URL.canParse('bad',location),p instanceof URLSearchParams].join()"
        ),
        ",true,true"
    );
}
#[test]
fn ordered_pairs_iteration_records_and_headers() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var q=new URLSearchParams([['s','abc'],['y','?'],['s','def']]);
        var it=q.values(),one=it.next().value;
        q.append('z',5); q.set('s','123');
        [one,[...it].join('|'),String(new URLSearchParams(q)),new URLSearchParams({a:null,b:'y z'}).toString()].join('/')
    "#
        ),
        "abc/?|5/s=123&y=%3F&z=5/a=null&b=y+z"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var h=new Headers([['X-Test','  1 '],['x-test',' 2'],['Accept','*/*']]);
        h.append('set-cookie','a');h.append('set-cookie','b');
        var f=[]; h.forEach((v,k,o)=>{if(o===h)f.push(k+'='+v)});
        [h instanceof Headers,h.get('X-TEST'),h.getSetCookie().join(':'),f.join('|')].join('/')
    "#
        ),
        "true/1, 2/a:b/accept=*/*|set-cookie=a|set-cookie=b|x-test=1, 2"
    );
}
#[test]
fn formdata_event_alters_the_real_submission() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var form=document.querySelector('form'),btn=document.querySelector('button'),count=0;
        form.addEventListener('formdata', e=>{
           e.formData.append('extra','a&b'); count++;
        });
        var fd=new FormData(form,btn);
        [fd instanceof FormData, fd.getAll('x').join(':'), String(new URLSearchParams(fd))].join('/')
    "#
        ),
        "true/1:2/x=1&x=2&go=on&extra=a%26b"
    );
    assert_eq!(eval(&mut rt, "form.requestSubmit(btn);count"), "2");
    assert_eq!(
        rt.pending_form.take().unwrap().url.to_string(),
        "https://example.org/send?x=1&x=2&go=on&extra=a%26b"
    );
}
#[test]
fn uri_codecs_hyperlinks_and_exceptions() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var a=document.querySelector('a');
        a.hash='a#b';a.search='?q=a#b';
        [String(a),a.hostname,a.pathname,a.hash].join('|')
    "#
        ),
        "https://example.org/dir/sub?q=a%23b#a#b|example.org|/dir/sub|#a#b"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [encodeURIComponent("a +/?#*'!~"), encodeURI("a +/?#*'!~"), decodeURI('%2f%3F%23%20%2B'), decodeURIComponent('a+%F0%9F%A6%80')].join('|')
    "#
        ),
        "a%20%2B%2F%3F%23*'!~|a%20+/?#*'!~|%2f%3F%23 %2B|a+🦀"
    );
    assert_eq!(eval(&mut rt,r#"
        var hi=String.fromCharCode(0xd800),lo=String.fromCharCode(0xdd00);
        var encoded=hi+'%2f%F0%9F%A6%80'+lo;
        var output=[decodeURI(encoded)===hi+'%2f🦀'+lo,decodeURIComponent(encoded)===hi+'/🦀'+lo,
            unescape(escape(hi))===hi];
        for(var f of [encodeURI,encodeURIComponent]){
            try{f(lo)}catch(e){output.push(e.name)}
        }
        try{decodeURI('%F0%90'+lo+'%80%80')}catch(e){output.push(e.name)}
        try{decodeURI(Symbol())}catch(e){output.push(e.name)}
        output.join()
    "#),"true,true,true,URIError,URIError,URIError,TypeError");
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var errors=[];
        try{decodeURIComponent('%ff')}catch(e){errors.push(e instanceof URIError,e.name)}
        try{new Headers({'bad name':1})}catch(e){errors.push(e instanceof TypeError,e.name)}
        try{new URL('bad')}catch(e){errors.push(e instanceof Error,e.name)}
        errors.join()
    "#
        ),
        "true,URIError,true,TypeError,true,TypeError"
    );
}

#[test]
fn binary_blob_slicing_stream_and_formdata_roundtrip() {
    let mut rt = runtime();
    rt.eval_script(r#"
        var data=new Uint8Array([0,1,255,128,65]);
        var b=new Blob([data.subarray(1,4),'x'],{type:'TeXT/Test'});
        data[1]=42;
        var part=b.slice(-3,-1,'App/Bin');
        var f=new File([part,'\0'], 'name; 1.bin',{type:'Test/File',lastModified:3});
        var fd=new FormData(); fd.append('a','x\ny'); fd.append('upload',f); fd.append('second',b,'clone.txt');
        var req=new Request('/post',{method:'post',body:fd}), raw=req.clone();
        var trace=[], failure='';
        (async function(){
            trace.push(b.size,b.type,part.size,part.type,f.name,f.lastModified,f instanceof Blob,fd.get('upload')===f);
            let parsed=await req.formData(), item=parsed.get('upload');
            trace.push(req.bodyUsed, parsed.get('a')==='x\r\ny', item instanceof File, item.type,item.name,
              [...await item.bytes()].join(','), parsed.get('second').name);
            let reader=b.stream().getReader();
            trace.push([...(await reader.read()).value].join(','),(await reader.read()).done);
            reader.releaseLock();
            let arr=await raw.arrayBuffer();
            trace.push(arr instanceof ArrayBuffer,arr.byteLength>40);
        })().catch(e=>{failure=String(e)});
    "#).unwrap();
    assert_eq!(eval(&mut rt, "failure"), "");
    assert_eq!(
        eval(&mut rt, "trace.join('|')"),
        "4|text/test|2|app/bin|name; 1.bin|3|true|true|true|true|true|test/file|name; 1.bin|255,128,0|clone.txt|1,255,128,120|true|true|true"
    );
}
#[test]
fn response_clone_one_use_read_lock_and_exceptions() {
    let mut rt = runtime();
    rt.eval_script(r#"
        var trace=[],failure='';
        var r=Response.json({ok:7},{status:201,statusText:'Saved',headers:{'X-Test':'val','Set-Cookie':'blocked'}});
        var c=r.clone();
        c.headers.set('x-test','different');
        var reader=c.body.getReader();
    "#).unwrap();
    rt.collect_garbage();
    rt.eval_script(r#"
        (async function(){
            trace.push(r instanceof Response,r.ok,r.status,r.statusText,r.headers.get('x-test'),r.headers.get('content-type'),r.headers.has('set-cookie'));
            trace.push((await r.json()).ok,r.bodyUsed,c.bodyUsed,c.body.locked);
            try {await r.text()}catch(e){ trace.push(e.name) }
            try {r.clone()}catch(e){ trace.push(e.name) }
            try {await c.blob()}catch(e){ trace.push(e.name) }
            reader.releaseLock();
            trace.push(c.body.locked,await c.text(),Response.error().type,Response.redirect('/done').headers.get('location'));
            try{await new Response('bad').json()}catch(e){trace.push(e.name)}
            try{new Response('bad',{status:204})}catch(e){trace.push(e.name)}
            try{new Request('/go',{method:'TRACE'})}catch(e){trace.push(e.name)}
            let ec=new DOMException('late','TimeoutError');
            trace.push(ec instanceof DOMException,ec instanceof Error,ec.code);
        })().catch(e=>{failure=String(e)});
    "#).unwrap();
    assert_eq!(eval(&mut rt, "failure"), "");
    assert_eq!(
        eval(&mut rt, "trace.join('|')"),
        r#"true|true|201|Saved|val|application/json|false|7|true|false|true|TypeError|TypeError|TypeError|false|{"ok":7}|error|https://example.org/done|SyntaxError|TypeError|TypeError|true|true|23"#
    );
}

#[test]
fn response_status_text_enforces_rfc9110_reason_phrase() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var bad = ["\x00", "\x01", "\x08", "\n", "\x0b", "\x0c", "\r", "\x1f", "\x7f", "OK\r\nX: 1", "\u0100"];
        var rejected = bad.every(s => {
            try { new Response("", { statusText: s }); return false; }
            catch (e) { return e instanceof TypeError; }
        });
        var good = ["", "\t", " ", "OK", "a\tb", "\x80", "\xff"];
        var accepted = good.every(s => new Response("", { statusText: s }).statusText === s);
        var hdr = new Response("", { headers: { "x-ctrl": "x\x01\x0b\x0c\x7fx" } }).headers.get("x-ctrl");
        [rejected, accepted, hdr === "x\x01\x0b\x0c\x7fx"].join("|")
    "#
        ),
        "true|true|true"
    );
}

#[test]
fn validation_state_is_live_and_prevents_invalid_submit() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var form=document.getElementById("f"), field=form.querySelector("input"), saved=field.validity, log=[];
        field.addEventListener("invalid",e=>{log.push(e.type);e.preventDefault()});
        form.addEventListener("submit", e=>{log.push(e.type);e.preventDefault()});
        field.setCustomValidity("Check this value");
        form.requestSubmit();
        [field.willValidate,saved instanceof ValidityState,saved.customError,saved.valid,field.validationMessage,log.join()].join("|")
    "#
        ),
        "true|true|true|false|Check this value|invalid"
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        field.setCustomValidity("");
        field.pattern="[0-9]{3}";
        var errors=[saved===field.validity,saved.patternMismatch,form.checkValidity()];
        field.value="012";
        form.requestSubmit();
        [errors.join(),log.join(),saved.valid,field.validationMessage].join("|")
    "#
        ),
        "true,true,false|invalid,invalid,submit|true|"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        field.type="number";field.min="2";field.max="10";field.step="2";
        field.value="1";var limit=[saved.rangeUnderflow,saved.stepMismatch];
        field.value="12"; limit.push(saved.rangeOverflow,saved.stepMismatch);
        field.disabled=true;limit.push(field.willValidate,form.checkValidity());
        limit.join()
    "#
        ),
        "true,true,true,false,false,true"
    );
}

#[test]
fn required_groups_multivalue_email_and_novalidate() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var f=document.getElementById("f");
        f.innerHTML='<input type=radio name=A required><input type=radio name=A><input type=email multiple required>';
        var list=f.querySelectorAll("input"), r=list[0], s=list[1], mail=list[2];
        var report=[r.validity.valueMissing,s.validity.valueMissing,mail.validity.valueMissing];
        s.checked=true;mail.value='first@example.org,broken';
        report.push(r.validity.valid,mail.validity.typeMismatch,f.checkValidity());
        mail.value='one@example.org, two@example.org';report.push(f.checkValidity());
        mail.setCustomValidity('rejected'); f.noValidate=true;
        f.onsubmit=e=>{report.push("submitted");e.preventDefault()}; f.requestSubmit();
        report.join()
    "#
        ),
        "true,true,true,true,true,false,true,submitted"
    );
}

// TEXTAREA-RAW-VALUE-START

#[test]
fn textarea_raw_value_follows_text_children_like_chrome_159() {
    // Chrome 159 (textarea_value_159.py: the value is the live concatenation of the text node children until the API value is set).
    let html = r#"<!doctype html><body><textarea id="p">a</textarea></body>"#;
    let mut failures = Vec::new();
    for (name, code, expected) in [
        (r#"innerHTML"#, r#"(() => {const d=document.createElement('div');d.innerHTML='<textarea>abc</textarea>';return (d.querySelector('textarea').value);})()"#, r#"abc"#),
        (r#"innerHTML-nl"#, r#"(() => {const d=document.createElement('div');d.innerHTML='<textarea>\nabc</textarea>';return (d.querySelector('textarea').value);})()"#, r#"abc"#),
        (r#"innerHTML-attached"#, r#"(() => {const d=document.createElement('div');d.innerHTML='<textarea>abc</textarea>';document.body.appendChild(d);return (d.querySelector('textarea').value);})()"#, r#"abc"#),
        (r#"ta.innerHTML"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='x';return (t.value);})()"#, r#"x"#),
        (r#"ta.innerHTML-nl"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='\nx';return (t.value);})()"#, r#"
x"#),
        (r#"ta.innerHTML-element"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='<b>x</b>y';return (t.value);})()"#, r#"<b>x</b>y"#),
        (r#"ta.appendChild(text)"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('x'));return (t.value);})()"#, r#"x"#),
        (r#"ta.appendChild(comment)"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createComment('c'));return (JSON.stringify(t.value));})()"#, r#""""#),
        (r#"ta.appendChild(element)"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createElement('b'));return (JSON.stringify(t.value));})()"#, r#""""#),
        (r#"ta.data"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('a'));t.firstChild.data='y';return (t.value);})()"#, r#"y"#),
        (r#"ta-selection-append"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('abcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,5);t.appendChild(document.createTextNode('g'));return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"2|5|abcdefg"#),
        (r#"ta-selection-data"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('abcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,5);t.firstChild.data='zbcdef';return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"2|5|zbcdef"#),
        (r#"ta-selection-insert"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('bc'));document.body.appendChild(t);t.focus();t.setSelectionRange(1,2);t.insertBefore(document.createTextNode('a'),t.firstChild);return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"1|2|abc"#),
        (r#"ta-selection-remove"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('ab'));const c=document.createTextNode('c');t.appendChild(c);document.body.appendChild(t);t.focus();t.setSelectionRange(1,2);t.removeChild(c);return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"1|2|ab"#),
        (r#"ta-selection-textContent"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('abcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,5);t.textContent='hello';return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"0|0|hello"#),
        (r#"ta-selection-innerHTML"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('abcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,5);t.innerHTML='q';return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"0|0|q"#),
        (r#"ta-selection-utf16-wide"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('abcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,5);t.firstChild.data='ébcdef';return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"2|5|ébcdef"#),
        (r#"ta-selection-utf16-narrow"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('ébcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,5);t.firstChild.data='abcdef';return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"2|5|abcdef"#),
        (r#"ta-selection-clamp"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('abcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,5);t.firstChild.data='a';return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"1|1|a"#),
        (r#"ta-selection-astral"#, r#"(() => {const t=document.createElement('textarea');t.appendChild(document.createTextNode('😀bcdef'));document.body.appendChild(t);t.focus();t.setSelectionRange(2,4);t.firstChild.data='Xbcdef';return ([t.selectionStart,t.selectionEnd,t.value].join('|'));})()"#, r#"2|4|Xbcdef"#),
        (r#"ta.textContent"#, r#"(() => {const t=document.createElement('textarea');t.textContent='z';return (t.value);})()"#, r#"z"#),
        (r#"ta.textContent-nl"#, r#"(() => {const t=document.createElement('textarea');t.textContent='\nz';return (t.value);})()"#, r#"
z"#),
        (r#"ta.textContent-element"#, r#"(() => {const t=document.createElement('textarea');t.textContent='a';t.appendChild(document.createElement('b'));t.appendChild(document.createTextNode('c'));return (t.value);})()"#, r#"ac"#),
        (r#"ta.remove-first"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='ab';t.firstChild.remove();return (JSON.stringify(t.value));})()"#, r#""""#),
        (r#"ta.insertBefore"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='bc';t.insertBefore(document.createTextNode('a'),t.firstChild);return (t.value);})()"#, r#"abc"#),
        (r#"range-contextual"#, r#"(() => {;return (document.createRange().createContextualFragment('<textarea>abc</textarea>').firstChild.value);})()"#, r#"abc"#),
        (r#"insertAdjacentHTML"#, r#"(() => {const d=document.createElement('div');d.insertAdjacentHTML('beforeend','<textarea>abc</textarea>');return (d.querySelector('textarea').value);})()"#, r#"abc"#),
        (r#"parsed"#, r#"(() => {;return (document.querySelector('#p').value);})()"#, r#"a"#),
        (r#"parsed-data"#, r#"(() => {const t=document.querySelector('#p');t.firstChild.data='y';return (t.value);})()"#, r#"y"#),
        (r#"parsed-innerHTML"#, r#"(() => {const t=document.querySelector('#p');t.innerHTML='q';return (t.value);})()"#, r#"q"#),
        (r#"dirty-then-textContent"#, r#"(() => {const t=document.createElement('textarea');t.value='u';t.textContent='v';return (t.value);})()"#, r#"u"#),
        (r#"dirty-then-innerHTML"#, r#"(() => {const t=document.createElement('textarea');t.value='u';t.innerHTML='';return (t.value);})()"#, r#"u"#),
        (r#"dirty-then-appendChild"#, r#"(() => {const t=document.createElement('textarea');t.value='u';t.appendChild(document.createTextNode('w'));return (t.value);})()"#, r#"u"#),
        (r#"set-value-empty"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';t.value='';return (t.value.length);})()"#, r#"0"#),
        (r#"set-value-same"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';t.value='a';t.firstChild.data='b';return (t.value);})()"#, r#"a"#),
        (r#"default-value"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';return (t.defaultValue);})()"#, r#"a"#),
        (r#"default-after-set"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';t.value='u';return (t.defaultValue);})()"#, r#"a"#),
        (r#"svg-innerHTML-textarea"#, r#"(() => {const d=document.createElement('div');d.innerHTML='<div><svg></div><textarea>a<b>c</textarea>';const t=d.querySelector('textarea');return ([t.namespaceURI,t.value,t.textContent].join('|'));})()"#, r#"http://www.w3.org/1999/xhtml|a<b>c|a<b>c"#),
        (r#"outerHTML"#, r#"(() => {const d=document.createElement('div');d.innerHTML='<p>x</p>';d.firstElementChild.outerHTML='<textarea>abc</textarea>';return (d.querySelector('textarea').value);})()"#, r#"abc"#),
        (r#"parseFromString"#, r#"(() => {;return (new DOMParser().parseFromString('<textarea>abc</textarea>','text/html').body.firstChild.value);})()"#, r#"abc"#),
        (r#"clone"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';return (t.cloneNode(true).value);})()"#, r#"a"#),
        (r#"reset"#, r#"(() => {const f=document.createElement('form');const t=document.createElement('textarea');t.innerHTML='a';f.appendChild(t);document.body.appendChild(f);t.value='u';f.reset();return (t.value);})()"#, r#"a"#),
    ] {
        let mut rt = JsRuntime::new(
            parse_html(html),
            Url::parse("https://example.org/").unwrap(),
            HttpClient::new(),
        );
        let actual = eval(&mut rt, code);
        if actual != expected {
            failures.push(format!("{name}: got {actual:?}, expected {expected:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn textarea_default_value_is_the_raw_value_like_chrome_159() {
    // Chrome 159 (textarea_default_159.py: `defaultValue` of a textarea is its raw value and its setter acts as `textContent`; of an input it is the `value` attribute).
    let html = r#"<!doctype html><body><textarea id="p">a</textarea></body>"#;
    let mut failures = Vec::new();
    for (name, code, expected) in [
        (r#"default-element-child"#, r#"(() => {const t=document.createElement('textarea');const b=document.createElement('b');b.textContent='q';t.appendChild(b);t.appendChild(document.createTextNode('c'));return (JSON.stringify([t.defaultValue,t.value,t.textContent]));})()"#, r#"["c","c","qc"]"#),
        (r#"default-set"#, r#"(() => {const t=document.createElement('textarea');t.defaultValue='z';return (JSON.stringify([t.defaultValue,t.value,t.textContent,t.childNodes.length]));})()"#, r#"["z","z","z",1]"#),
        (r#"default-set-dirty"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';t.value='u';t.defaultValue='z';return (JSON.stringify([t.defaultValue,t.value,t.textContent]));})()"#, r#"["z","u","z"]"#),
        (r#"default-set-empty"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';t.defaultValue='';return (JSON.stringify([t.defaultValue,t.value,t.textContent,t.childNodes.length]));})()"#, r#"["","","",0]"#),
        (r#"default-set-null"#, r#"(() => {const t=document.createElement('textarea');t.innerHTML='a';t.defaultValue=null;return (JSON.stringify([t.defaultValue,t.value]));})()"#, r#"["null","null"]"#),
        (r#"default-set-number"#, r#"(() => {const t=document.createElement('textarea');t.defaultValue=5;return (JSON.stringify([t.defaultValue,t.value]));})()"#, r#"["5","5"]"#),
        (r#"default-parsed"#, r#"(() => {const t=document.querySelector('#p');return (JSON.stringify([t.defaultValue,t.value]));})()"#, r#"["a","a"]"#),
        (r#"default-parsed-set-value"#, r#"(() => {const t=document.querySelector('#p');t.value='u';return (JSON.stringify([t.defaultValue,t.value]));})()"#, r#"["a","u"]"#),
        (r#"default-input"#, r#"(() => {const i=document.createElement('input');i.value='v';return (JSON.stringify([i.defaultValue,i.value]));})()"#, r#"["","v"]"#),
        (r#"default-set-then-innerHTML"#, r#"(() => {const t=document.createElement('textarea');t.defaultValue='z';t.innerHTML='y';return (JSON.stringify([t.defaultValue,t.value]));})()"#, r#"["y","y"]"#),
        (r#"default-select"#, r#"(() => {const s=document.createElement('select');return (JSON.stringify([s.defaultValue,s.value]));})()"#, r#"[null,""]"#),
        (r#"default-textarea-nl"#, r#"(() => {const t=document.createElement('textarea');t.textContent='\nz';return (JSON.stringify([t.defaultValue,t.value]));})()"#, r#"["\nz","\nz"]"#),
        (r#"default-in"#, r#"(() => {const i=document.createElement('input');const t=document.createElement('textarea');const s=document.createElement('select');return (['defaultValue' in i,'defaultValue' in t,'defaultValue' in s,Reflect.has(i,'defaultValue'),Reflect.has(t,'defaultValue')].join('|'));})()"#, r#"true|true|false|true|true"#),
    ] {
        let mut rt = JsRuntime::new(
            parse_html(html),
            Url::parse("https://example.org/").unwrap(),
            HttpClient::new(),
        );
        let actual = eval(&mut rt, code);
        if actual != expected {
            failures.push(format!("{name}: got {actual:?}, expected {expected:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// TEXTAREA-RAW-VALUE-END
