//! Lazy iterator helpers, abrupt completion and suspended references.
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
fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let value = rt.eval_script(code).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&value)
}

#[test]
fn suspend_and_resume_nested_iterators_across_collection() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const trace=[];
        function *sequence(){
            try {for(let i=1;i<=8;i++){trace.push(i); yield i}}
            finally {trace.push("closed")}
        }
        const result=sequence().filter(x=>x%2).flatMap((x,i)=>[x,x+i]).take(4);
    "#,
    );
    assert_eq!(eval(&mut rt, "trace.length"), "0");
    assert_eq!(eval(&mut rt, "result.next().value"), "1");
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "result.toArray().join(',')"), "1,3,4");
    assert_eq!(eval(&mut rt, "trace.join(',')"), "1,2,3,closed");
    assert_eq!(eval(&mut rt, "result.next().done"), "true");
}

#[test]
fn next_is_read_once_return_is_looked_up_late_and_self_resume_is_rejected() {
    let mut rt = runtime();
    let out = eval(
        &mut rt,
        r#"
        const trace=[];
        const src={
            get next(){trace.push("read");return ()=>({value:4,done:false})},
            return(){throw "old"}
        };
        const h=Iterator.from(src).map(x=>{
            try{h.next()}catch(e){trace.push(e.name)}
            throw x;
        });
        src.return=()=>{trace.push("new");throw "secondary"};
        try{h.next()}catch(e){trace.push(e)}
        trace.push(h.next().done);
        trace.join(",")
    "#,
    );
    assert_eq!(out, "read,TypeError,new,4,true");
}

#[test]
fn keyed_zip_padding_windows_and_chunking_keep_their_values_alive() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const stream=Iterator.zipKeyed(
            {a:new Set([1,2]),b:["x"]},
            {mode:"longest",padding:{b:{name:"end"}}}
        );
        const windows=Iterator.concat([1,2], [3,4,5]).windows(3);
        const start=windows.next().value;
        const first=stream.next().value;
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let last=stream.next().value;
        [Object.getPrototypeOf(last)===null,first.b,last.a,last.b.name,
            start,windows.map(x=>x.join("")).join(":"),[1,2,3].values().chunks(2).join("+")].join("/")
    "#
        ),
        "true/x/2/end/1,2,3/234:345/1,2+3"
    );
}

#[test]
fn iterator_close_all_runs_in_reverse_order_and_preserves_first_error() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        const order=[];
        function item(id){return {next(){return {value:id}},return(){order.push(id);throw id}}}
        const combined=Iterator.zip([[1],item(2),item(3)]);
        combined.next();
        try {combined.next()} catch(e){order.push("error"+e)}
        const rec=Iterator.from({next(){return {value:1}},return(){order.push("disposed")}});
        rec[Symbol.dispose]();
        order.join("/")
    "#
        ),
        "3/2/error3/disposed"
    );
}

#[test]
fn invalid_sizes_close_before_reading_next_and_wrappers_keep_identity() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        class Numbers extends Iterator { next(){return {done:true}} }
        const v=new Numbers(),log=[Iterator.from(v)===v, v instanceof Iterator];
        for (const size of [0,"1",Infinity,1.25]){
            const src={get next(){log.push("early")},return(){log.push("close");return {}}};
            try {Iterator.prototype.chunks.call(src,size)} catch(e){log.push(e.name)}
        }
        log.push(Iterator.from("a😀b").drop(1).join("|"));
        log.push([0,NaN].values().includes(NaN));
        log.join("/")
    "#
        ),
        "true/true/close/RangeError/close/TypeError/close/TypeError/close/TypeError/😀|b/true"
    );
}

#[test]
fn visible_strings_do_not_alias_symbol_keys_or_vm_escapes() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        const secret=Symbol("iterator"), v={
            "@@iterator":"text", [Symbol.iterator]:function*(){yield 7},
            [secret]:9, "\0@@iterator":"escaped"
        };
        const proxy=new Proxy(v,{
            get(o,k){ return Reflect.get(o,k) },
            ownKeys(o){ return Reflect.ownKeys(o) }
        });
        const {"@@iterator":name,...rest}=proxy;
        const roundTrip=JSON.parse(JSON.stringify(proxy));
        const encoded=Object.keys(roundTrip);
        const symbols=Object.getOwnPropertySymbols(rest);
        [name,roundTrip["@@iterator"],roundTrip["\0@@iterator"],
            roundTrip[Symbol.iterator]===undefined,
            symbols.length,rest[secret], [...rest],
            Object.keys(proxy).length,encoded[0],encoded[1].length,
            String(Symbol.iterator),Symbol().description===undefined,Symbol("").description===""].join("/")
    "#
        ),
        "text/text/escaped/true/2/9/7/2/@@iterator/11/Symbol(Symbol.iterator)/true/true"
    );
}

#[test]
fn registry_and_json_distinguish_wide_code_units() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let k="\ud800",s=Symbol.for(k),t=Symbol.for("\ufffd");
        let obj={[k]:1, ["\ufffd"]:2};
        const out=JSON.parse(JSON.stringify(obj));
        [s!==t,Symbol.keyFor(s)===k,s.description===k,Symbol(k).description===k,
         out[k],out["\ufffd"],Object.keys(out)[0]===k].join("/")
    "#
        ),
        "true/true/true/true/1/2/true"
    );
}

#[test]
fn storage_string_keys_cannot_create_a_symbol_iterator() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        localStorage.setItem("@@iterator","a");
        localStorage["\0@@iterator"]="b";
        const result=[localStorage[Symbol.iterator]===undefined,
           localStorage["@@iterator"],localStorage.getItem("\0@@iterator"),
           Object.keys(localStorage).includes("@@iterator"),
           Object.getOwnPropertySymbols(localStorage).length];
        delete localStorage["@@iterator"];
        result.push(localStorage.getItem("@@iterator")===null,localStorage.length);
        localStorage.clear();
        result.join("/")
    "#
        ),
        "true/a/b/true/0/true/1"
    );
}
