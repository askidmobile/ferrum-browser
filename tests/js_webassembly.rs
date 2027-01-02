//! WebAssembly boundaries, Promise integration and imported closures.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{CspPolicy, HttpClient, Url};

fn runtime() -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://account.example/").unwrap(),
        HttpClient::new(),
    );
    eval(
        &mut rt,
        r#"
        const W=WebAssembly,log=[];
        const bytes=new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,3,2,1,0,
            7,7,1,3,105,110,99,0,0,10,9,1,7,0,32,0,65,1,106,11]);
        function response(mime='application/wasm',status=200){
            return new Response(bytes,{headers:{'Content-Type':mime},status});
        }
    "#,
    );
    rt
}
fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let v = rt.eval_script(code).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&v)
}

#[test]
fn wasm_csp_intersects_policies_and_does_not_authorize_javascript_eval() {
    let mut rt = runtime();
    rt.csp = Some(CspPolicy::parse("script-src 'self' 'WASM-UNSAFE-EVAL'"));
    assert_eq!(
        eval(
            &mut rt,
            r#"
        const m=new W.Module(bytes);
        let e;try{eval("1")}catch(err){e=err.name}
        [new W.Instance(m).exports.inc(9),e].join(':')
    "#
        ),
        "10:EvalError"
    );
    rt.csp = Some(CspPolicy::parse(
        "default-src 'none', script-src 'unsafe-eval'",
    ));
    eval(
        &mut rt,
        r#"
        function bad(e){log.push(e instanceof W.CompileError&&e instanceof Error)}
        try{new W.Module(bytes)}catch(e){bad(e)}
        W.compile(bytes).catch(bad);
        W.instantiate(bytes).catch(bad);
        W.compileStreaming(response()).catch(bad);
        W.instantiateStreaming(Promise.resolve(response())).catch(bad);
    "#,
    );
    assert_eq!(eval(&mut rt, "log.join(',')"), "true,true,true,true,true");
    rt.csp = Some(CspPolicy::parse("script-src 'unsafe-eval'"));
    assert_eq!(
        eval(&mut rt, "new W.Module(bytes) instanceof W.Module"),
        "true"
    );
}

#[test]
fn streaming_waits_for_real_response_and_observes_body_use() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const gate=Promise.withResolvers();
        const r=response("Application/Wasm");
        W.instantiateStreaming(gate.promise).then(({module,instance})=>{
            log.push(module instanceof W.Module,instance instanceof W.Instance,instance.exports.inc(41),
                W.Module.exports(module)[0].name,W.Module.imports(module).length,r.bodyUsed);
        },e=>log.push(e.name));
        log.push(r.bodyUsed);
    "#,
    );
    rt.collect_garbage();
    eval(&mut rt, "gate.resolve(r)");
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "false/true/true/42/inc/0/true"
    );
    eval(
        &mut rt,
        r#"
        const fake={ok:true,_ab:bytes.buffer,headers:{get(){throw 0}}};
        const busy=response();busy.body.getReader();
        const inputs=[r,fake,busy,response('application/wasm; charset=utf-8'),response('application/wasm',400)];
        Promise.all(inputs.map(x=>W.compileStreaming(x).then(()=>0,e=>e.name))).then(rows=>log.push(...rows));
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.slice(7).join('/')"),
        "TypeError/TypeError/TypeError/TypeError/TypeError"
    );
}

#[test]
fn an_export_retains_its_javascript_import_after_gc() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const forwarding=new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,
            2,7,1,1,109,1,102,0,0,7,5,1,1,102,0,0]);
        function setup(){
            const offset=17, module=new W.Module(forwarding);
            let desc=W.Module.imports(module)[0];
            log.push(desc.module,desc.name,desc.kind);
            return new W.Instance(module,{m:{f:n=>n+offset}}).exports.f;
        }
        const saved=setup();
    "#,
    );
    rt.collect_garbage();
    eval(
        &mut rt,
        "for(let n=0;n<200;n++)({tmp:n});log.push(saved(25))",
    );
    assert_eq!(eval(&mut rt, "log.join('/')"), "m/f/function/42");
}

#[test]
fn growing_memory_detaches_fixed_views_and_preserves_bytes() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const mem=new W.Memory({initial:1,maximum:2}),a=mem.buffer;
        const view=new Uint8Array(a),d=new DataView(a);
        view[3]=71;
        log.push(a===mem.buffer,mem.grow(0),a.byteLength,a.detached,view.length);
        try{d.getUint8(3)}catch(e){log.push(e.name)}
        const b=mem.buffer;
        log.push(b!==a,b.byteLength,new Uint8Array(b)[3],mem.grow(1),b.detached);
        try{mem.grow(1)}catch(e){log.push(e.name)}
        log.push(new Uint8Array(mem.buffer)[3],mem.buffer.byteLength);
        try{mem.buffer.transfer()}catch(e){log.push(e.name)}
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "true/1/0/true/0/TypeError/true/65536/71/1/true/RangeError/71/131072/TypeError"
    );
}

#[test]
fn imports_are_checked_and_module_memory_is_live_and_shared() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const buf=new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,
        2,9,1,1,109,1,97,2,1,1,2,3,2,1,0,7,9,2,1,97,2,0,1,102,0,0,10,8,1,6,0,32,0,64,0,11]);
        const mod=new W.Module(buf);
        for (const args of [[],[{}],[{m:{}}],[{m:{a:new W.Memory({initial:0,maximum:2})}}],
            [{m:{a:new W.Memory({initial:1})}}]]){
            try{new W.Instance(mod,...args)}catch(e){log.push(e.name)}
        }
        const a=new W.Memory({initial:1,maximum:2}),old=a.buffer;
        const exports=new W.Instance(mod,{m:{a}}).exports;
        log.push(Object.isFrozen(exports),Object.getPrototypeOf(exports)===null,
                    exports.a===a,exports.f(1),old.detached,a.buffer.byteLength,exports.f(1));
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "TypeError/TypeError/LinkError/LinkError/LinkError/true/true/true/1/true/131072/-1"
    );
}

#[test]
fn host_can_reenter_the_instance_and_throw_the_original_value() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const mod=new W.Module(new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,126,1,126,
            2,7,1,1,109,1,102,0,0,7,5,1,1,102,0,0]));
        const reason={marker:1};
        let f=new W.Instance(mod,{m:{f(v){if(v<0n)throw reason; return v<2n?f(v+2n):v+1n}}}).exports.f;
        log.push(f(0n),f(9007199254740992n),f(9223372036854775807n));
        try{f(1)}catch(e){log.push(e.name)}
        try{f(-1n)}catch(e){log.push(e===reason)}
        let g=new W.Global({value:'i64',mutable:true},9007199254740993n);
        log.push(g.value);g.value+=2n;log.push(g.valueOf());
        try{new W.Global({value:'i32'}).value=1}catch(e){log.push(e.name)}
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "3/9007199254740993/-9223372036854775808/TypeError/true/9007199254740993/9007199254740995/TypeError"
    );
}

#[test]
fn shared_table_uses_function_addresses_across_instances_after_gc() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const t=new W.Table({initial:1,maximum:3,element:'anyfunc'});
        const refs=new W.Table({initial:2,element:'externref'});
        const invoke=new W.Module(new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,
            2,9,1,1,109,1,116,1,112,0,1,3,2,1,0,7,5,1,1,102,0,0,10,11,1,9,0,32,0,65,0,17,0,0,11]));
        const run=new W.Instance(invoke,{m:{t}}).exports.f;
        try{ run(3) }catch(e){log.push(e instanceof W.RuntimeError)}
        function keep(){
            let inc=new W.Instance(new W.Module(bytes)).exports.inc;
            t.set(0,inc);
            log.push(t.get(0)===inc,t.grow(1,inc),t.length,refs.get(0)===undefined);
            refs.set(0,{n:17}); refs.set(1,123n);
        }
        keep();
    "#,
    );
    rt.collect_garbage();
    eval(
        &mut rt,
        r#"
        log.push(run(40),t.get(1)(41),refs.get(0).n,refs.get(1));
        try{t.set(0,()=>1)}catch(e){log.push(e.name)}
        try{t.grow(3)}catch(e){log.push(e.name)}
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "true/true/1/2/true/41/42/17/123/TypeError/RangeError"
    );
}

#[test]
fn validates_before_link_and_copies_custom_sections() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const bad=new Uint8Array(bytes);
        bad[bad.length-2]=124;
        log.push(W.validate(bad));
        try{new W.Module(bad)}catch(e){log.push(e instanceof W.CompileError)}
        const m=new W.Module(new Uint8Array([...bytes,0,3,1,120,7,0,4,1,120,9,2]));
        const sections=W.Module.customSections(m,'x');
        new Uint8Array(sections[0])[0]=4;
        log.push(sections.length,new Uint8Array(W.Module.customSections(m,'x')[0])[0]);
        for(const C of [W.Module,W.Memory,W.Table,W.Global,W.Instance]){
            try{C()}catch(e){log.push(e.name)}
        }
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "false/true/2/7/TypeError/TypeError/TypeError/TypeError/TypeError"
    );
}

#[test]
fn shared_wasm_memory_preserves_old_views_atomics_and_rejects_xhr() {
    let mut rt = runtime();
    // Module importing shared memory (flags=0x03, min=1, max=4) with:
    //   add(addr, val) -> old (i32.atomic.rmw.add align=2 offset=0)
    //   cas(addr, exp, rep) -> old (i32.atomic.rmw.cmpxchg align=2 offset=0)
    //   notify(addr, cnt) -> woken (memory.atomic.notify align=2 offset=0)
    let atomic_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type section (2 types): (i32,i32)->i32, (i32,i32,i32)->i32
        0x01, 0x0E, 0x02,
        0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F,
        0x60, 0x03, 0x7F, 0x7F, 0x7F, 0x01, 0x7F,
        // Import section: env.mem memory shared min=1 max=4
        0x02, 0x0D, 0x01,
        0x03, b'e', b'n', b'v',
        0x03, b'm', b'e', b'm',
        0x02, 0x03, 0x01, 0x04,
        // Function section: 3 functions (types 0, 1, 0)
        0x03, 0x04, 0x03, 0x00, 0x01, 0x00,
        // Export section: add=0, cas=1, notify=2
        0x07, 0x16, 0x03,
        0x03, b'a', b'd', b'd', 0x00, 0x00,
        0x03, b'c', b'a', b's', 0x00, 0x01,
        0x06, b'n', b'o', b't', b'i', b'f', b'y', 0x00, 0x02,
        // Code section: 3 bodies
        0x0A, 0x24, 0x03,
        // body 0: local.get 0, local.get 1, i32.atomic.rmw.add 2 0, end (10 bytes)
        0x0A, 0x00, 0x20, 0x00, 0x20, 0x01, 0xFE, 0x1E, 0x02, 0x00, 0x0B,
        // body 1: local.get 0, local.get 1, local.get 2, i32.atomic.rmw.cmpxchg 2 0, end (12 bytes)
        0x0C, 0x00, 0x20, 0x00, 0x20, 0x01, 0x20, 0x02, 0xFE, 0x48, 0x02, 0x00, 0x0B,
        // body 2: local.get 0, local.get 1, memory.atomic.notify 2 0, end (10 bytes)
        0x0A, 0x00, 0x20, 0x00, 0x20, 0x01, 0xFE, 0x00, 0x02, 0x00, 0x0B,
    ];
    let bytes_js = atomic_wasm
        .iter()
        .map(|b| b.to_string())
        .collect::<Vec<_>>()
        .join(",");
    eval(
        &mut rt,
        &format!(
            r#"
        try {{ new W.Memory({{initial:1,shared:true}}) }} catch(e) {{ log.push(e.name) }}
        var mem = new W.Memory({{initial:1,maximum:4,shared:true}});
        var b1 = mem.buffer;
        b1.tag = 'keep';
        log.push(typeof SharedArrayBuffer === 'undefined', Object.prototype.toString.call(b1), b1 === mem.buffer, b1.growable, b1.byteLength);
        var m = new W.Module(new Uint8Array([{bytes_js}]));
        var unshared = new W.Memory({{initial:1,maximum:4}});
        try {{ new W.Instance(m, {{env:{{mem:unshared}}}}) }} catch(e) {{ log.push(e instanceof W.LinkError) }}
        var inst = new W.Instance(m, {{env:{{mem}}}});
        log.push(inst.exports.add(0, 10), inst.exports.add(0, 5), inst.exports.cas(0, 15, 99), inst.exports.notify(0, 1));
        try {{ inst.exports.add(1, 1) }} catch(e) {{ log.push(e instanceof W.RuntimeError) }}
        var xhr = new XMLHttpRequest();
        xhr.open('POST', 'https://wasm.test/x');
        try {{ xhr.send(b1) }} catch(e) {{ log.push(e.name) }}
        try {{ xhr.send(new Uint8Array(b1)) }} catch(e) {{ log.push(e.name) }}
    "#
        ),
    );
    rt.collect_garbage();
    eval(
        &mut rt,
        r#"
        log.push(mem.buffer === b1, mem.buffer.tag);
        const oldPages = mem.grow(1);
        const b2 = mem.buffer;
        const v1 = new Int32Array(b1);
        const v2 = new Int32Array(b2);
        v1[1] = 777;
        v2[16384] = 888;
        log.push(oldPages, b1 !== b2, b1.byteLength, b2.byteLength, v2[0], v2[1], v2[16384]);
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "TypeError/true/[object SharedArrayBuffer]/true/false/65536/true/0/10/15/0/true/TypeError/TypeError/true/keep/1/true/65536/131072/99/777/888"
    );
}

#[test]
fn wasm_tag_exception_memory64_tail_calls_simd_and_gc_via_js_api() {
    let mut rt = runtime();
    // 1. WebAssembly.Tag / WebAssembly.Exception + throw/catch across JS <-> Wasm boundary
    let eh_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type section (2 types): (i32)->(), ()->i32 => 1 + 4 + 4 = 9 (0x09)
        0x01, 0x09, 0x02,
        0x60, 0x01, 0x7F, 0x00,
        0x60, 0x00, 0x01, 0x7F,
        // Import section: m.t (tag type 0), m.b (func type 1)
        0x02, 0x0E, 0x02,
        0x01, b'm', 0x01, b't', 0x04, 0x00, 0x00,
        0x01, b'm', 0x01, b'b', 0x00, 0x01,
        // Function section: 2 defined funcs (throw_tag: type 0, run: type 1)
        0x03, 0x03, 0x02, 0x00, 0x01,
        // Export section: "throw_tag"=func 1, "run"=func 2 => 1 + 12 + 6 = 19 (0x13)
        0x07, 0x13, 0x02,
        0x09, b't', b'h', b'r', b'o', b'w', b'_', b't', b'a', b'g', 0x00, 0x01,
        0x03, b'r', b'u', b'n', 0x00, 0x02,
        // Code section: 2 bodies (len = 1 + (1 + 6) + (1 + 14) = 23 = 0x17)
        0x0A, 0x17, 0x02,
        // func 1 (throw_tag): 0 locals, local.get 0, throw 0, end (6 bytes)
        0x06, 0x00, 0x20, 0x00, 0x08, 0x00, 0x0B,
        // func 2 (run): 0 locals, block(i32) try_table(i32)[catch 0 0] call 0 end end end (14 bytes)
        0x0E, 0x00, 0x02, 0x7F, 0x1F, 0x7F, 0x01, 0x00, 0x00, 0x00, 0x10, 0x00, 0x0B, 0x0B, 0x0B,
    ];
    let eh_js = eh_wasm.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    eval(
        &mut rt,
        &format!(
            r#"
        const t1 = new W.Tag({{parameters:['i32']}});
        const t2 = new W.Tag({{parameters:['i32']}});
        const ex = new W.Exception(t1, [123], {{traceStack:true}});
        log.push(t1.type().parameters.join(','), ex.is(t1), ex.is(t2), ex.getArg(t1, 0), typeof ex.stack === 'string');
        try {{ ex.getArg(t2, 0) }} catch(e) {{ log.push(e.name) }}
        try {{ W.Tag({{parameters:[]}}) }} catch(e) {{ log.push(e.name) }}
        const marker = {{id: 77}};
        const mod = new W.Module(new Uint8Array([{eh_js}]));
        log.push(W.Module.imports(mod)[0].kind);
        const inst = new W.Instance(mod, {{m:{{t:t1, b(){{ throw new W.Exception(t1, [99]); }}}}}});
        log.push(inst.exports.run());
        try {{ inst.exports.throw_tag(55); }} catch(e) {{ log.push(e instanceof W.Exception, e.is(t1), e.getArg(t1, 0)); }}
        const inst2 = new W.Instance(mod, {{m:{{t:t1, b(){{ throw marker; }}}}}});
        try {{ inst2.exports.run(); }} catch(e) {{ log.push(e === marker); }}
        // 2. Memory64 JS API (BigInt initial/maximum/grow)
        const m64 = new W.Memory({{address:'i64', initial:1n, maximum:3n}});
        log.push(m64.grow(1n) === 1n, m64.buffer.byteLength);
        try {{ new W.Memory({{address:'i64', initial:1}}) }} catch(e) {{ log.push(e.name) }}
    "#
        ),
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "i32/true/false/123/true/TypeError/TypeError/tag/99/true/true/55/true/true/131072/TypeError"
    );

    // 3. Multi-memory + tail call + SIMD + GC validate through WebAssembly.validate & run
    let multi_tail_simd_gc: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: (i32) -> i32 (5 bytes), Type 1: struct { i32 } (4 bytes) => 1 + 5 + 4 = 10 (0x0A)
        0x01, 0x0A, 0x02,
        0x60, 0x01, 0x7F, 0x01, 0x7F,
        0x5F, 0x01, 0x7F, 0x00,
        // Func 0: type 0
        0x03, 0x02, 0x01, 0x00,
        // Export "f": func 0
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        // Elem: declarative [func 0] (count=1, flags=3, kind=0, vec len=1, func 0) => 5 bytes
        0x09, 0x05, 0x01, 0x03, 0x00, 0x01, 0x00,
        // Code: 1 body, 16 bytes (0x10) => 1 + 1 + 16 = 18 (0x12)
        0x0A, 0x12, 0x01,
        0x10, 0x00,
        0x20, 0x00,
        0xFD, 0x11,
        0xFD, 0x1B, 0x01,
        0xFB, 0x00, 0x01,
        0xFB, 0x02, 0x01, 0x00,
        0x0B,
    ];
    let mtsg_js = multi_tail_simd_gc
        .iter()
        .map(|b| b.to_string())
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        eval(
            &mut rt,
            &format!(
                "const gm = new W.Module(new Uint8Array([{mtsg_js}])); new W.Instance(gm).exports.f(42)"
            )
        ),
        "42"
    );
}

#[test]
fn codex_gc_wrappers_and_exception_identity_match_chrome_159() {
    let mut rt = runtime();
    let gc_mod: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x11, 0x03,
        0x5F, 0x01, 0x7F, 0x00,
        0x60, 0x01, 0x7F, 0x01, 0x63, 0x00,
        0x60, 0x01, 0x63, 0x00, 0x01, 0x7F,
        0x03, 0x03, 0x02, 0x01, 0x02,
        0x07, 0x09, 0x02, 0x01, b'm', 0x00, 0x00, 0x01, b'g', 0x00, 0x01,
        0x0A, 0x12, 0x02,
        0x07, 0x00, 0x20, 0x00, 0xFB, 0x00, 0x00, 0x0B,
        0x08, 0x00, 0x20, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
    ];
    let exn_mod: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        0x02, 0x07, 0x01, 0x01, b'e', 0x01, b't', 0x00, 0x00,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x01,
        0x0A, 0x06, 0x01, 0x04, 0x00, 0x10, 0x00, 0x0B,
    ];
    let gc_js = gc_mod.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    let exn_js = exn_mod.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    eval(
        &mut rt,
        &format!(
            r#"
        const gm = new W.Module(new Uint8Array([{gc_js}]));
        const a = new W.Instance(gm).exports;
        const b = new W.Instance(gm).exports;
        const s1 = a.m(42);
        const s2 = b.m(42);
        log.push(typeof s1, Object.getPrototypeOf(s1) === null, a.g(s1), s1 !== s2);
        try {{ a.g(0); log.push('bad-num') }} catch(e) {{ log.push(e.name) }}
        log.push(b.g(s1));

        const tag = new W.Tag({{parameters:['i32']}});
        const orig = new W.Exception(tag, [99]);
        orig.customProp = 'keep';
        const em = new W.Module(new Uint8Array([{exn_js}]));
        const ei = new W.Instance(em, {{e:{{t(){{ throw orig; }}}}}});
        try {{ ei.exports.f(); }} catch(e) {{ log.push(e === orig, e.customProp); }}
    "#
        ),
    );
    assert_eq!(
        eval(&mut rt, "log.join('/')"),
        "object/true/42/true/TypeError/42/true/keep"
    );

    // Codex r2-2 & r2-3: any.convert_extern unwraps JS values; v128 return throws TypeError.
    let ext_any: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x06, 0x01, 0x60, 0x01, 0x6F, 0x01, 0x6E,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        0x0A, 0x08, 0x01, 0x06, 0x00, 0x20, 0x00, 0xFB, 0x1A, 0x0B,
    ];
    let v128_ret: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7B,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        0x0A, 0x16, 0x01, 0x14, 0x00, 0xFD, 0x0C,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0x0B,
    ];
    let ea_js = ext_any.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    let v128_js = v128_ret.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
                const ea = new W.Instance(new W.Module(new Uint8Array([{ea_js}]))).exports.f;
                const obj = {{k:1}};
                let v128Err = '';
                try {{ new W.Instance(new W.Module(new Uint8Array([{v128_js}]))).exports.f(); }}
                catch (e) {{ v128Err = e.name; }}
                [ea(obj) === obj, ea(7) === 7, ea('hi') === 'hi', v128Err].join('/')
                "#
            )
        ),
        "true/true/true/TypeError"
    );

    // Codex r3-1/2/3: anyref internalizes JS values, exported GC global keeps owner, i31ref validates range.
    let any_test: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x06, 0x01, 0x60, 0x01, 0x6E, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        0x0A, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0xFB, 0x14, 0x6E, 0x0B,
    ];
    let g_gc: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x03, 0x01, 0x5F, 0x00,
        0x06, 0x08, 0x01, 0x63, 0x00, 0x00, 0xFB, 0x00, 0x00, 0x0B,
        0x07, 0x05, 0x01, 0x01, b'g', 0x03, 0x00,
    ];
    let i31_mod: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x06, 0x01, 0x60, 0x01, 0x6C, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        0x0A, 0x08, 0x01, 0x06, 0x00, 0x20, 0x00, 0xFB, 0x1D, 0x0B,
    ];
    let any_js = any_test.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    let g_js = g_gc.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    let i31_js = i31_mod.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
                const ft = new W.Instance(new W.Module(new Uint8Array([{any_js}]))).exports.f;
                const gv = new W.Instance(new W.Module(new Uint8Array([{g_js}]))).exports.g.value;
                const fi = new W.Instance(new W.Module(new Uint8Array([{i31_js}]))).exports.f;
                const bad = ['7', 1.5, 1073741824, -1073741825, undefined].map(x => {{
                    try {{ fi(x); return 'ok'; }} catch (e) {{ return e.name; }}
                }});
                [ft({{}}), ft(7), ft('hi'), ft(null), typeof gv, Object.getPrototypeOf(gv) === null, fi(7), fi(-1073741824), fi(1073741823), ...bad].join('/')
                "#
            )
        ),
        "1/1/1/0/object/true/7/-1073741824/1073741823/TypeError/TypeError/TypeError/TypeError/TypeError"
    );
}

#[test]
fn codex_r4_i31_anyref_indirect_subtype_cross_module_and_saved_exnref() {
    let mut rt = runtime();
    let fmt = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };

    // r4-1: JS Number in signed 31-bit range internalizes as i31ref for anyref/eqref.
    let any_i31: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type: (anyref) -> i32
        0x01, 0x06, 0x01, 0x60, 0x01, 0x6E, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        // Body: local.get 0; ref.test i31; end
        0x0A, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0xFB, 0x14, 0x6C, 0x0B,
    ];
    let eq_id: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type: (eqref) -> i32
        0x01, 0x06, 0x01, 0x60, 0x01, 0x6D, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        // Body: local.get 0; ref.cast i31; i31.get_s; end
        0x0A, 0x0B, 0x01, 0x09, 0x00, 0x20, 0x00, 0xFB, 0x16, 0x6C, 0xFB, 0x1D, 0x0B,
    ];
    // r4-2: call_indirect and return_call_indirect accept declared function subtypes.
    let indirect_sub: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: (sub (func (param eqref) (result i32))) (7 B)
        // Type 1: (sub 0 (func (param anyref) (result i32))) (8 B) => 1+7+8 = 16 (0x10)
        0x01, 0x10, 0x02,
        0x50, 0x00, 0x60, 0x01, 0x6D, 0x01, 0x7F,
        0x50, 0x01, 0x00, 0x60, 0x01, 0x6E, 0x01, 0x7F,
        // Funcs: [1, 0, 0]
        0x03, 0x04, 0x03, 0x01, 0x00, 0x00,
        // Table 0: funcref min=1 max=1
        0x04, 0x05, 0x01, 0x70, 0x01, 0x01, 0x01,
        // Export "c": func 1, "r": func 2
        0x07, 0x09, 0x02, 0x01, b'c', 0x00, 0x01, 0x01, b'r', 0x00, 0x02,
        // Elem: table 0 offset 0 [func 0]
        0x09, 0x07, 0x01, 0x00, 0x41, 0x00, 0x0B, 0x01, 0x00,
        // Code: 3 bodies (9 + 9 + 9) + 3 len bytes + 1 count byte = 31 (0x1F)
        0x0A, 0x1F, 0x03,
        0x09, 0x00, 0x20, 0x00, 0xFB, 0x16, 0x6C, 0xFB, 0x1D, 0x0B,
        0x09, 0x00, 0x20, 0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0B,
        0x09, 0x00, 0x20, 0x00, 0x41, 0x00, 0x13, 0x00, 0x00, 0x0B,
    ];

    // r4-3: Cross-module import signature matches canonical struct type across shifted TypeIdx.
    let mod_a: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: struct { i32 } (4 B), Type 1: (ref null 0) -> i32 (6 B) => 11 (0x0B)
        0x01, 0x0B, 0x02,
        0x5F, 0x01, 0x7F, 0x00,
        0x60, 0x01, 0x63, 0x00, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x01,
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00,
        // Body: local.get 0; struct.get 0 0; end (8 B)
        0x0A, 0x0A, 0x01, 0x08, 0x00, 0x20, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
    ];
    let mod_b: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: struct { f64 } (4 B)
        // Type 1: struct { i32 } (4 B)
        // Type 2: (ref null 1) -> i32 (6 B)
        // Type 3: () -> i32 (4 B) => 1 + 4 + 4 + 6 + 4 = 19 (0x13)
        0x01, 0x13, 0x04,
        0x5F, 0x01, 0x7C, 0x00,
        0x5F, 0x01, 0x7F, 0x00,
        0x60, 0x01, 0x63, 0x01, 0x01, 0x7F,
        0x60, 0x00, 0x01, 0x7F,
        // Import "m"."f": func type 2 (7 B)
        0x02, 0x07, 0x01, 0x01, b'm', 0x01, b'f', 0x00, 0x02,
        // Func 1: type 3
        0x03, 0x02, 0x01, 0x03,
        // Export "r": func 1
        0x07, 0x05, 0x01, 0x01, b'r', 0x00, 0x01,
        // Body: i32.const 42; struct.new 1; call 0; end (9 B)
        0x0A, 0x0B, 0x01, 0x09, 0x00, 0x41, 0x2A, 0xFB, 0x00, 0x01, 0x10, 0x00, 0x0B,
    ];
    // r4-4: Saved JS exception in exnref global survives across calls and GC.
    let saved_exn: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        // Import "m"."b": func type 0 (7 B)
        0x02, 0x07, 0x01, 0x01, b'm', 0x01, b'b', 0x00, 0x00,
        // Funcs 1, 2: type 0
        0x03, 0x03, 0x02, 0x00, 0x00,
        // Global 0: (mut exnref) = ref.null exn (6 B)
        0x06, 0x06, 0x01, 0x69, 0x01, 0xD0, 0x69, 0x0B,
        // Export "s": func 1, "t": func 2 (9 B)
        0x07, 0x09, 0x02, 0x01, b's', 0x00, 0x01, 0x01, b't', 0x00, 0x02,
        // Code: save (17 B = 0x11), rethrow (5 B = 0x05) => 1 + 1 + 17 + 1 + 5 = 25 (0x19)
        0x0A, 0x19, 0x02,
        0x11, 0x00,
        0x02, 0x69,
        0x1F, 0x40, 0x01, 0x03, 0x00,
        0x10, 0x00,
        0x0B,
        0xD0, 0x69,
        0x0B,
        0x24, 0x00,
        0x0B,
        0x05, 0x00, 0x23, 0x00, 0x0A, 0x0B,
    ];

    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
                const fi31 = new W.Instance(new W.Module(new Uint8Array([{}]))).exports.f;
                const feq = new W.Instance(new W.Module(new Uint8Array([{}]))).exports.f;
                let eqErr = '';
                try {{ feq(1.5); }} catch (e) {{ eqErr = e.name; }}
                const sub = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const ia = new W.Instance(new W.Module(new Uint8Array([{}])));
                const ib = new W.Instance(new W.Module(new Uint8Array([{}])), {{ m: {{ f: ia.exports.f }} }});
                globalThis.__savedInst = new W.Instance(new W.Module(new Uint8Array([{}])), {{ m: {{ b() {{ const m = {{ id: 99 }}; globalThis.__weakMarker = new WeakRef(m); throw m; }} }} }});
                globalThis.__savedInst.exports.s();
                [fi31(7), fi31(1.5), feq(7), eqErr, sub.c(7), sub.r(7), ib.exports.r()].join('/')
                "#,
                fmt(any_i31),
                fmt(eq_id),
                fmt(indirect_sub),
                fmt(mod_a),
                fmt(mod_b),
                fmt(saved_exn),
            )
        ),
        "1/0/7/TypeError/7/7/42"
    );
    // Run GC with only WeakRef + Instance::js_exceptions referencing the marker.
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            let same = false;
            try { globalThis.__savedInst.exports.t(); } catch (e) { same = (e === globalThis.__weakMarker.deref() && e.id === 99); }
            same
            "#
        ),
        "true"
    );
}

#[test]
fn codex_r5_shared_gc_nested_ownership_and_dynamic_subtype() {
    let mut rt = runtime();
    let fmt = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };

    // r5-1: Nested parent -> child(42) passed from inst A to inst B (which already allocated child(99)),
    // post-import mutation on A (77), and replacing parent.child on B (99) must stay ownership-safe.
    let nested_a: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: struct { mut i32 } (4 B)
        // Type 1: struct { mut (ref null 0) } (5 B)
        // Type 2: (i32) -> (ref null 1) (6 B)
        // Type 3: (i32) -> () (4 B)
        // Type 4: (ref null 1) -> i32 (6 B) => 1+4+5+6+4+6 = 26 (0x1A)
        0x01, 0x1A, 0x05,
        0x5F, 0x01, 0x7F, 0x01,
        0x5F, 0x01, 0x63, 0x00, 0x01,
        0x60, 0x01, 0x7F, 0x01, 0x63, 0x01,
        0x60, 0x01, 0x7F, 0x00,
        0x60, 0x01, 0x63, 0x01, 0x01, 0x7F,
        // Funcs: [2, 3, 4]
        0x03, 0x04, 0x03, 0x02, 0x03, 0x04,
        // Global 0: mut (ref null 0) = ref.null 0 (7 B)
        0x06, 0x07, 0x01, 0x63, 0x00, 0x01, 0xD0, 0x00, 0x0B,
        // Exports: "m"=0, "u"=1, "r"=2 (13 B)
        0x07, 0x0D, 0x03, 0x01, b'm', 0x00, 0x00, 0x01, b'u', 0x00, 0x01, 0x01, b'r', 0x00, 0x02,
        // Code: 14+10+12 + 3 + 1 = 40 (0x28)
        0x0A, 0x28, 0x03,
        0x0E, 0x00, 0x20, 0x00, 0xFB, 0x00, 0x00, 0x24, 0x00, 0x23, 0x00, 0xFB, 0x00, 0x01, 0x0B,
        0x0A, 0x00, 0x23, 0x00, 0x20, 0x00, 0xFB, 0x05, 0x00, 0x00, 0x0B,
        0x0C, 0x00, 0x20, 0x00, 0xFB, 0x02, 0x01, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
    ];
    let nested_b: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: struct { mut i32 } (4 B)
        // Type 1: struct { mut (ref null 0) } (5 B)
        // Type 2: () -> i32 (4 B) - init dummy child(99) into global 0 and return its value
        // Type 3: (ref null 1) -> i32 (6 B) - read p.child.val
        // Type 4: (ref null 1) -> () (5 B) - replace p.child = global 0 => 1+4+5+4+6+5 = 25 (0x19)
        0x01, 0x19, 0x05,
        0x5F, 0x01, 0x7F, 0x01,
        0x5F, 0x01, 0x63, 0x00, 0x01,
        0x60, 0x00, 0x01, 0x7F,
        0x60, 0x01, 0x63, 0x01, 0x01, 0x7F,
        0x60, 0x01, 0x63, 0x01, 0x00,
        // Funcs: [2, 3, 4]
        0x03, 0x04, 0x03, 0x02, 0x03, 0x04,
        // Global 0: mut (ref null 0) = ref.null 0 (7 B)
        0x06, 0x07, 0x01, 0x63, 0x00, 0x01, 0xD0, 0x00, 0x0B,
        // Exports: "i"=0, "r"=1, "p"=2 (13 B)
        0x07, 0x0D, 0x03, 0x01, b'i', 0x00, 0x00, 0x01, b'r', 0x00, 0x01, 0x01, b'p', 0x00, 0x02,
        // Code: 16+12+10 + 3 + 1 = 42 (0x2A)
        0x0A, 0x2A, 0x03,
        0x10, 0x00, 0x41, 0xE3, 0x00, 0xFB, 0x00, 0x00, 0x24, 0x00, 0x23, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
        0x0C, 0x00, 0x20, 0x00, 0xFB, 0x02, 0x01, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
        0x0A, 0x00, 0x20, 0x00, 0x23, 0x00, 0xFB, 0x05, 0x01, 0x00, 0x0B,
    ];

    // r5-2: Dynamic subtype retention for both Struct and Array across instances with shifted indices.
    let sub_a: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: (sub (struct (field i32))) (6 B)
        // Type 1: (sub final 0 (struct (field i32) (field i32))) (9 B)
        // Type 2: (sub (array (mut i32))) (5 B)
        // Type 3: (sub final 2 (array (mut i32))) (6 B)
        // Type 4: (struct (field f64)) (4 B) - sibling for mismatch check
        // Type 5: (i32, i32) -> (ref null 0) (7 B)
        // Type 6: (i32) -> (ref null 2) (6 B)
        // Type 7: () -> (ref null 4) (5 B) => 1+6+9+5+6+4+7+6+5 = 49 (0x31)
        0x01, 0x31, 0x08,
        0x50, 0x00, 0x5F, 0x01, 0x7F, 0x00,
        0x4F, 0x01, 0x00, 0x5F, 0x02, 0x7F, 0x00, 0x7F, 0x00,
        0x50, 0x00, 0x5E, 0x7F, 0x01,
        0x4F, 0x01, 0x02, 0x5E, 0x7F, 0x01,
        0x5F, 0x01, 0x7C, 0x00,
        0x60, 0x02, 0x7F, 0x7F, 0x01, 0x63, 0x00,
        0x60, 0x01, 0x7F, 0x01, 0x63, 0x02,
        0x60, 0x00, 0x01, 0x63, 0x04,
        // Funcs: [5, 6, 7]
        0x03, 0x04, 0x03, 0x05, 0x06, 0x07,
        // Exports: "s"=0, "a"=1, "x"=2 (13 B)
        0x07, 0x0D, 0x03, 0x01, b's', 0x00, 0x00, 0x01, b'a', 0x00, 0x01, 0x01, b'x', 0x00, 0x02,
        // Code: 9+8+14 + 3 + 1 = 35 (0x23)
        0x0A, 0x23, 0x03,
        0x09, 0x00, 0x20, 0x00, 0x20, 0x01, 0xFB, 0x00, 0x01, 0x0B,
        0x08, 0x00, 0x20, 0x00, 0xFB, 0x08, 0x03, 0x01, 0x0B,
        0x0E, 0x00, 0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0xFB, 0x00, 0x04, 0x0B,
    ];
    let sub_b: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type 0: (struct (field f64)) (4 B) - dummy shifts indices by +1
        // Type 1: (sub (struct (field i32))) (6 B)
        // Type 2: (sub final 1 (struct (field i32) (field i32))) (9 B)
        // Type 3: (sub (array (mut i32))) (5 B)
        // Type 4: (sub final 3 (array (mut i32))) (6 B)
        // Type 5: (ref null 1) -> i32 (6 B)
        // Type 6: (ref null 3) -> i32 (6 B) => 1+4+6+9+5+6+6+6 = 43 (0x2B)
        0x01, 0x2B, 0x07,
        0x5F, 0x01, 0x7C, 0x00,
        0x50, 0x00, 0x5F, 0x01, 0x7F, 0x00,
        0x4F, 0x01, 0x01, 0x5F, 0x02, 0x7F, 0x00, 0x7F, 0x00,
        0x50, 0x00, 0x5E, 0x7F, 0x01,
        0x4F, 0x01, 0x03, 0x5E, 0x7F, 0x01,
        0x60, 0x01, 0x63, 0x01, 0x01, 0x7F,
        0x60, 0x01, 0x63, 0x03, 0x01, 0x7F,
        // Funcs: [5, 5, 6, 6]
        0x03, 0x05, 0x04, 0x05, 0x05, 0x06, 0x06,
        // Exports: "p"=0 (test struct), "q"=1 (cast+get struct[1]), "g"=2 (test arr), "h"=3 (cast+get arr[0]) (17 B)
        0x07, 0x11, 0x04,
        0x01, b'p', 0x00, 0x00,
        0x01, b'q', 0x00, 0x01,
        0x01, b'g', 0x00, 0x02,
        0x01, b'h', 0x00, 0x03,
        // Code: 7+11+7+12 + 4 + 1 = 42 (0x2A)
        0x0A, 0x2A, 0x04,
        0x07, 0x00, 0x20, 0x00, 0xFB, 0x14, 0x02, 0x0B,
        0x0B, 0x00, 0x20, 0x00, 0xFB, 0x16, 0x02, 0xFB, 0x02, 0x02, 0x01, 0x0B,
        0x07, 0x00, 0x20, 0x00, 0xFB, 0x14, 0x04, 0x0B,
        0x0C, 0x00, 0x20, 0x00, 0xFB, 0x16, 0x04, 0x41, 0x00, 0xFB, 0x0B, 0x04, 0x0B,
    ];

    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
                const na = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const nb = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const dummy = nb.i();
                const parent = na.m(42);
                const read1 = nb.r(parent);
                na.u(77);
                const read2 = nb.r(parent);
                nb.p(parent);
                const read3 = na.r(parent);

                const sa = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const sb = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const subS = sa.s(10, 55);
                const subA = sa.a(88);
                const sib = sa.x();
                let badErr = '';
                try {{ sb.p(sib); }} catch (e) {{ badErr = e.name; }}
                [dummy, read1, read2, read3, sb.p(subS), sb.q(subS), sb.g(subA), sb.h(subA), badErr].join('/')
                "#,
                fmt(nested_a),
                fmt(nested_b),
                fmt(sub_a),
                fmt(sub_b),
            )
        ),
        "99/42/77/99/1/55/1/88/TypeError"
    );
}

#[test]
fn codex_r6_table_ownership_func_subtype_extern_convert_and_delegate() {
    let mut rt = runtime();
    let fmt = |b: &[u8]| b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");

    let tbl_a: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x10, 0x04, 0x5F, 0x01, 0x7F, 0x00, 0x60,
        0x01, 0x7F, 0x00, 0x60, 0x00, 0x00, 0x60, 0x00, 0x01, 0x7F, 0x03, 0x04, 0x03, 0x01, 0x02, 0x03,
        0x04, 0x04, 0x01, 0x6D, 0x00, 0x02, 0x07, 0x11, 0x04, 0x01, 0x74, 0x01, 0x00, 0x01, 0x70, 0x00,
        0x00, 0x01, 0x63, 0x00, 0x01, 0x01, 0x67, 0x00, 0x02, 0x0A, 0x28, 0x03, 0x0B, 0x00, 0x41, 0x00,
        0x20, 0x00, 0xFB, 0x00, 0x00, 0x26, 0x00, 0x0B, 0x0C, 0x00, 0x41, 0x01, 0x41, 0x00, 0x41, 0x01,
        0xFC, 0x0E, 0x00, 0x00, 0x0B, 0x0D, 0x00, 0x41, 0x00, 0x25, 0x00, 0xFB, 0x16, 0x00, 0xFB, 0x02,
        0x00, 0x00, 0x0B,
    ];
    let tbl_b: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0E, 0x03, 0x5F, 0x01, 0x7F, 0x00, 0x60,
        0x00, 0x01, 0x7F, 0x60, 0x01, 0x7F, 0x01, 0x7F, 0x02, 0x09, 0x01, 0x01, 0x65, 0x01, 0x74, 0x01,
        0x6D, 0x00, 0x02, 0x03, 0x03, 0x02, 0x01, 0x02, 0x06, 0x07, 0x01, 0x63, 0x00, 0x01, 0xD0, 0x00,
        0x0B, 0x07, 0x09, 0x02, 0x01, 0x69, 0x00, 0x00, 0x01, 0x72, 0x00, 0x01, 0x0A, 0x20, 0x02, 0x10,
        0x00, 0x41, 0xE3, 0x00, 0xFB, 0x00, 0x00, 0x24, 0x00, 0x23, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
        0x0D, 0x00, 0x20, 0x00, 0x25, 0x00, 0xFB, 0x16, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
    ];
    let fn_sub_a: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x10, 0x02, 0x50, 0x00, 0x60, 0x01, 0x6D,
        0x01, 0x7F, 0x4F, 0x01, 0x00, 0x60, 0x01, 0x6E, 0x01, 0x7F, 0x03, 0x02, 0x01, 0x01, 0x07, 0x05,
        0x01, 0x01, 0x66, 0x00, 0x00, 0x0A, 0x0F, 0x01, 0x0D, 0x00, 0x20, 0x00, 0xFB, 0x16, 0x6C, 0xFB,
        0x1D, 0x41, 0xE4, 0x00, 0x6A, 0x0B,
    ];
    let fn_sub_b: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0D, 0x02, 0x50, 0x00, 0x60, 0x01, 0x6D,
        0x01, 0x7F, 0x60, 0x01, 0x7F, 0x01, 0x7F, 0x02, 0x07, 0x01, 0x01, 0x65, 0x01, 0x66, 0x00, 0x00,
        0x03, 0x02, 0x01, 0x01, 0x07, 0x05, 0x01, 0x01, 0x63, 0x00, 0x01, 0x0A, 0x0A, 0x01, 0x08, 0x00,
        0x20, 0x00, 0xFB, 0x1C, 0x10, 0x00, 0x0B,
    ];
    let fn_sub_c: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0D, 0x02, 0x50, 0x00, 0x60, 0x01, 0x6D,
        0x01, 0x7F, 0x60, 0x01, 0x7F, 0x01, 0x7F, 0x03, 0x02, 0x01, 0x01, 0x04, 0x04, 0x01, 0x70, 0x00,
        0x01, 0x07, 0x09, 0x02, 0x01, 0x74, 0x01, 0x00, 0x01, 0x63, 0x00, 0x00, 0x0A, 0x0D, 0x01, 0x0B,
        0x00, 0x20, 0x00, 0xFB, 0x1C, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0B,
    ];
    let ext_conv: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x21, 0x06, 0x5F, 0x01, 0x7F, 0x00, 0x60,
        0x00, 0x01, 0x7F, 0x60, 0x01, 0x63, 0x00, 0x01, 0x6F, 0x60, 0x01, 0x6F, 0x01, 0x7F, 0x60, 0x01,
        0x7F, 0x01, 0x63, 0x00, 0x60, 0x02, 0x63, 0x00, 0x6F, 0x01, 0x7F, 0x03, 0x07, 0x06, 0x01, 0x01,
        0x04, 0x02, 0x03, 0x05, 0x07, 0x19, 0x06, 0x01, 0x74, 0x00, 0x00, 0x01, 0x72, 0x00, 0x01, 0x01,
        0x6D, 0x00, 0x02, 0x01, 0x78, 0x00, 0x03, 0x01, 0x65, 0x00, 0x04, 0x01, 0x71, 0x00, 0x05, 0x0A,
        0x49, 0x06, 0x0C, 0x00, 0x41, 0x2A, 0xFB, 0x00, 0x00, 0xFB, 0x1B, 0xFB, 0x14, 0x6F, 0x0B, 0x16,
        0x01, 0x01, 0x63, 0x00, 0x41, 0x2A, 0xFB, 0x00, 0x00, 0x22, 0x00, 0xFB, 0x1B, 0xFB, 0x1A, 0xFB,
        0x17, 0x6D, 0x20, 0x00, 0xD3, 0x0B, 0x07, 0x00, 0x20, 0x00, 0xFB, 0x00, 0x00, 0x0B, 0x06, 0x00,
        0x20, 0x00, 0xFB, 0x1B, 0x0B, 0x07, 0x00, 0x20, 0x00, 0xFB, 0x14, 0x6F, 0x0B, 0x0C, 0x00, 0x20,
        0x00, 0x20, 0x01, 0xFB, 0x1A, 0xFB, 0x17, 0x6D, 0xD3, 0x0B,
    ];
    let del_mod: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x60, 0x00, 0x00, 0x60, 0x00,
        0x01, 0x7F, 0x03, 0x04, 0x03, 0x01, 0x01, 0x01, 0x0D, 0x03, 0x01, 0x00, 0x00, 0x07, 0x10, 0x03,
        0x02, 0x64, 0x31, 0x00, 0x00, 0x02, 0x64, 0x30, 0x00, 0x01, 0x02, 0x64, 0x32, 0x00, 0x02, 0x0A,
        0x46, 0x03, 0x16, 0x00, 0x06, 0x7F, 0x06, 0x7F, 0x06, 0x40, 0x08, 0x00, 0x18, 0x01, 0x41, 0x01,
        0x19, 0x41, 0x0B, 0x0B, 0x19, 0x41, 0x16, 0x0B, 0x0B, 0x16, 0x00, 0x06, 0x7F, 0x06, 0x7F, 0x06,
        0x40, 0x08, 0x00, 0x18, 0x00, 0x41, 0x01, 0x19, 0x41, 0x0B, 0x0B, 0x19, 0x41, 0x16, 0x0B, 0x0B,
        0x16, 0x00, 0x06, 0x7F, 0x06, 0x7F, 0x06, 0x40, 0x08, 0x00, 0x18, 0x02, 0x41, 0x01, 0x19, 0x41,
        0x0B, 0x0B, 0x19, 0x41, 0x16, 0x0B, 0x0B,
    ];

    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
                const ta = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const tb = new W.Instance(new W.Module(new Uint8Array([{}])), {{e: {{t: ta.t}}}}).exports;
                const tbInit = tb.i();
                ta.p(42);
                ta.c();
                ta.t.grow(1, ta.t.get(0));
                const tblRes = [tbInit, tb.r(0), tb.r(1), tb.r(2), ta.g()];

                const fa = new W.Instance(new W.Module(new Uint8Array([{}]))).exports.f;
                const fb = new W.Instance(new W.Module(new Uint8Array([{}])), {{e: {{f: fa}}}}).exports.c(42);
                const fc = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                fc.t.set(0, fa);
                const ind = fc.c(7);

                const ec = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const s = ec.m(42);
                const ex = ec.x(s);
                const extRes = [ec.t(), ec.r(), ex === s, ec.e(ex), ec.q(s, ex)];

                const dm = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                let d2Err = false;
                try {{ dm.d2(); }} catch (e) {{ d2Err = e instanceof W.Exception; }}
                [...tblRes, fb, ind, ...extRes, dm.d1(), dm.d0(), d2Err].join('/')
                "#,
                fmt(tbl_a),
                fmt(tbl_b),
                fmt(fn_sub_a),
                fmt(fn_sub_b),
                fmt(fn_sub_c),
                fmt(ext_conv),
                fmt(del_mod),
            )
        ),
        "99/42/42/42/42/142/107/1/1/true/1/1/22/11/true"
    );
}

#[test]
fn codex_r7_shared_global_ownership_and_concrete_func_ref_checks() {
    let mut rt = runtime();
    let fmt = |b: &[u8]| b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");

    let glob_a: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x5F, 0x01, 0x7F, 0x00, 0x06,
        0x09, 0x01, 0x6D, 0x00, 0x41, 0x2A, 0xFB, 0x00, 0x00, 0x0B, 0x07, 0x05, 0x01, 0x01, 0x67, 0x03,
        0x00,
    ];
    let glob_b: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x09, 0x02, 0x5F, 0x01, 0x7F, 0x00, 0x60,
        0x00, 0x01, 0x7F, 0x02, 0x08, 0x01, 0x01, 0x65, 0x01, 0x67, 0x03, 0x6D, 0x00, 0x03, 0x03, 0x02,
        0x01, 0x01, 0x06, 0x07, 0x01, 0x63, 0x00, 0x01, 0xD0, 0x00, 0x0B, 0x07, 0x09, 0x02, 0x01, 0x69,
        0x00, 0x00, 0x01, 0x72, 0x00, 0x01, 0x0A, 0x1E, 0x02, 0x10, 0x00, 0x41, 0xE3, 0x00, 0xFB, 0x00,
        0x00, 0x24, 0x01, 0x23, 0x01, 0xFB, 0x02, 0x00, 0x00, 0x0B, 0x0B, 0x00, 0x23, 0x00, 0xFB, 0x16,
        0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
    ];
    let glob_c: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x09, 0x02, 0x5F, 0x01, 0x7F, 0x00, 0x60,
        0x00, 0x01, 0x7F, 0x02, 0x08, 0x01, 0x01, 0x65, 0x01, 0x67, 0x03, 0x6D, 0x00, 0x03, 0x02, 0x01,
        0x01, 0x06, 0x06, 0x01, 0x6D, 0x00, 0x23, 0x00, 0x0B, 0x07, 0x05, 0x01, 0x01, 0x63, 0x00, 0x00,
        0x0A, 0x0D, 0x01, 0x0B, 0x00, 0x23, 0x01, 0xFB, 0x16, 0x00, 0xFB, 0x02, 0x00, 0x00, 0x0B,
    ];
    let fn_ref_a: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x13, 0x03, 0x60, 0x00, 0x00, 0x50, 0x00,
        0x60, 0x01, 0x6D, 0x01, 0x7F, 0x4F, 0x01, 0x01, 0x60, 0x01, 0x6E, 0x01, 0x7F, 0x03, 0x03, 0x02,
        0x00, 0x02, 0x07, 0x09, 0x02, 0x01, 0x76, 0x00, 0x00, 0x01, 0x73, 0x00, 0x01, 0x0A, 0x11, 0x02,
        0x02, 0x00, 0x0B, 0x0C, 0x00, 0x20, 0x00, 0xFB, 0x16, 0x6C, 0xFB, 0x1D, 0x41, 0x0A, 0x6A, 0x0B,
    ];
    let fn_ref_b: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x14, 0x03, 0x50, 0x00, 0x60, 0x01, 0x6D,
        0x01, 0x7F, 0x60, 0x01, 0x63, 0x00, 0x01, 0x7F, 0x60, 0x01, 0x64, 0x00, 0x01, 0x7F, 0x03, 0x03,
        0x02, 0x01, 0x02, 0x07, 0x09, 0x02, 0x01, 0x63, 0x00, 0x00, 0x01, 0x6E, 0x00, 0x01, 0x0A, 0x20,
        0x02, 0x13, 0x00, 0x20, 0x00, 0xD1, 0x04, 0x7F, 0x41, 0x7F, 0x05, 0x41, 0x05, 0xFB, 0x1C, 0x20,
        0x00, 0x14, 0x00, 0x0B, 0x0B, 0x0A, 0x00, 0x41, 0x07, 0xFB, 0x1C, 0x20, 0x00, 0x14, 0x00, 0x0B,
    ];

    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
                const ga = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const gb = new W.Instance(new W.Module(new Uint8Array([{}])), {{e: {{g: ga.g}}}}).exports;
                const gc = new W.Instance(new W.Module(new Uint8Array([{}])), {{e: {{g: ga.g}}}}).exports;
                const gbInit = gb.i();

                const ra = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const rb = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                const errName = (fn) => {{ try {{ fn(); return 'ok'; }} catch (e) {{ return e.name; }} }};
                [
                    gbInit,
                    gb.r(),
                    gc.c(),
                    rb.c(null),
                    rb.c(ra.s),
                    rb.n(ra.s),
                    errName(() => rb.c(ra.v)),
                    errName(() => rb.c(() => 1)),
                    errName(() => rb.n(null)),
                ].join('/')
                "#,
                fmt(glob_a),
                fmt(glob_b),
                fmt(glob_c),
                fmt(fn_ref_a),
                fmt(fn_ref_b),
            )
        ),
        "99/42/42/-1/15/17/TypeError/TypeError/TypeError"
    );
}

#[test]
fn codex_r8_any_convert_i31_exn_payload_and_v128_boundary() {
    let mut rt = runtime();
    let fmt = |b: &[u8]| b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");

    let i31_ext: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0A, 0x02, 0x60, 0x01, 0x6F, 0x01, 0x7F,
        0x60, 0x00, 0x01, 0x7F, 0x02, 0x08, 0x01, 0x01, 0x65, 0x01, 0x67, 0x03, 0x6F, 0x00, 0x03, 0x03,
        0x02, 0x00, 0x01, 0x07, 0x09, 0x02, 0x01, 0x66, 0x00, 0x00, 0x01, 0x67, 0x00, 0x01, 0x0A, 0x15,
        0x02, 0x09, 0x00, 0x20, 0x00, 0xFB, 0x1A, 0xFB, 0x14, 0x6C, 0x0B, 0x09, 0x00, 0x23, 0x00, 0xFB,
        0x1A, 0xFB, 0x14, 0x6C, 0x0B,
    ];
    let exn_gc: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x11, 0x04, 0x5F, 0x01, 0x7F, 0x00, 0x60,
        0x01, 0x6D, 0x00, 0x60, 0x00, 0x00, 0x60, 0x01, 0x6D, 0x01, 0x7F, 0x03, 0x03, 0x02, 0x02, 0x03,
        0x0D, 0x03, 0x01, 0x00, 0x01, 0x07, 0x0D, 0x03, 0x01, 0x74, 0x04, 0x00, 0x01, 0x66, 0x00, 0x00,
        0x01, 0x73, 0x00, 0x01, 0x0A, 0x13, 0x02, 0x09, 0x00, 0x41, 0x2A, 0xFB, 0x00, 0x00, 0x08, 0x00,
        0x0B, 0x07, 0x00, 0x20, 0x00, 0xFB, 0x14, 0x00, 0x0B,
    ];
    let v128_bnd: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0C, 0x03, 0x60, 0x00, 0x00, 0x60, 0x00,
        0x01, 0x7B, 0x60, 0x01, 0x7B, 0x00, 0x02, 0x07, 0x01, 0x01, 0x65, 0x01, 0x68, 0x00, 0x00, 0x03,
        0x03, 0x02, 0x01, 0x02, 0x07, 0x09, 0x02, 0x01, 0x72, 0x00, 0x01, 0x01, 0x70, 0x00, 0x02, 0x0A,
        0x1D, 0x02, 0x16, 0x00, 0x10, 0x00, 0xFD, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0B, 0x04, 0x00, 0x10, 0x00, 0x0B,
    ];

    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
                const errName = (fn) => {{ try {{ fn(); return 'ok'; }} catch (e) {{ return e.name; }} }};
                const im = new W.Module(new Uint8Array([{}]));
                const g7 = new W.Global({{value: 'externref'}}, 7);
                const gNeg0 = new W.Global({{value: 'externref'}}, -0);
                const ie = new W.Instance(im, {{e: {{g: g7}}}}).exports;
                const ie0 = new W.Instance(im, {{e: {{g: gNeg0}}}}).exports;
                const i31Res = [
                    ie.f(7),
                    ie.f(-1073741824),
                    ie.f(1073741823),
                    ie.f(-0),
                    ie.f(1.5),
                    ie.f('7'),
                    ie.f(1073741824),
                    ie.g(),
                    ie0.g(),
                    Object.is(gNeg0.value, -0),
                ];

                const eg = new W.Instance(new W.Module(new Uint8Array([{}]))).exports;
                let caught = null;
                try {{ eg.f(); }} catch (e) {{ caught = e; }}
                const arg = caught.getArg(eg.t, 0);

                let cnt = 0;
                const vi = new W.Instance(new W.Module(new Uint8Array([{}])), {{e: {{h() {{ cnt++; }}}}}}).exports;
                const rErr = errName(() => vi.r());
                const pErr = errName(() => vi.p({{ valueOf() {{ cnt++; return 0; }} }}));

                [...i31Res, typeof arg, Object.getPrototypeOf(arg) === null, eg.s(arg), rErr, pErr, cnt].join('/')
                "#,
                fmt(i31_ext),
                fmt(exn_gc),
                fmt(v128_bnd),
            )
        ),
        "1/1/1/0/0/0/0/1/0/true/object/true/1/TypeError/TypeError/0"
    );
}
