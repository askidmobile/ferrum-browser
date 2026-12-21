//! Lexical scope recycling must preserve every escaping environment.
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
fn local_reads_recheck_the_binding_in_each_activation() {
    let mut rt = runtime();
    run(&mut rt, r#"
        function read(mode, value) {
            if (mode === 1) eval('var another = 0');
            const next = () => value;
            return [value, next];
        }
        function observe(skip, value) {
            if (!skip) { let actual = value; return actual; }
            try {
                return actual;
                let actual;
            } catch (e) { return e.name; }
        }
        function readThrough(o) { with (o) { return item; } }
        var item = 'outer', saved = read(0, 'old')[1];
    "#);
    for i in 0..4 {
        rt.collect_garbage();
        assert_eq!(run(&mut rt, &format!(r#"
            [read({i} % 2, {i})[0], saved(), observe(false, {i}), observe(true),
             readThrough({{ item: {i} }}), readThrough({{}})].join(',')
        "#)), format!("{i},old,{i},ReferenceError,{i},outer"));
    }
}

#[test]
fn indexed_declarations_keep_hoisting_and_last_function_body() {
    let mut rt = runtime();
    for count in [4, 40, 41, 512] {
        let mut script = String::from(
            "(function() { function bulk(arg) { var arg, f0; const first = f0();",
        );
        for i in 0..count {
            script.push_str(&format!(
                "var v{i}; let l{i} = {i}; function f{i}() {{ return {i}; }}"
            ));
        }
        script.push_str(&format!(
            "var v0, f0; function f0() {{return 42;}}
             for (var [v0] of [[arg]]) {{}}
             return [first, v0, l{last}, f{last}()].join(',');
             }} return bulk(5) + '|' + bulk(8); }})()",
            last = count - 1,
        ));
        let last = count - 1;
        assert_eq!(
            run(&mut rt, &script),
            format!("42,5,{last},{last}|42,8,{last},{last}")
        );
    }
}

#[test]
fn indexed_lexical_scope_keeps_early_errors_and_legacy_block_functions() {
    let mut rt = runtime();
    let names = (0..96).map(|i| format!("v{i}")).collect::<Vec<_>>().join(",");
    for bad in [
        format!("function f() {{ let {names}; class v0 {{}} }}"),
        format!("function f(v43) {{ let {names}; }}"),
        format!("function f() {{ let {names}; if (false) {{ var v91; }} }}"),
        format!("try {{}} catch ([{names},v9]) {{}}"),
        format!("try {{}} catch ([{names}]) {{ var v2; }}"),
        format!("for (let [{names}] of []) {{ var v42; }}"),
        format!("'use strict'; {{ let {names}; function g() {{}} function g() {{}} }}"),
    ] {
        let error = rt.eval_script(&bad).unwrap_err();
        assert!(error.starts_with("SyntaxError"), "{error}");
    }
    let legacy = format!(
        "(function() {{ {{ let {names}; function g() {{return 1}} function g() {{return 2}} return g(); }} }})()"
    );
    assert_eq!(run(&mut rt, &legacy), "2");
}

#[test]
fn strict_assignment_rechecks_globals_deleted_before_the_write() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            Object.defineProperty(globalThis, 'lhsA', {configurable: true, value: 1});
            Object.defineProperty(globalThis, 'lhsB', {
                configurable: true, get() { delete this.lhsB; return 4; }
            });
            (function () {
                "use strict";
                const result = [];
                try { lhsA = (delete globalThis.lhsA, 2); } catch (e) { result.push(e.name); }
                try { lhsB ^= 1; } catch (e) { result.push(e.name); }
                return result.concat('lhsA' in globalThis, 'lhsB' in globalThis).join('|');
            })()
        "#),
        "ReferenceError|ReferenceError|false|false"
    );
}

#[test]
fn assignment_keeps_the_original_reference_when_the_rhs_changes_scope() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            let x = 9, scope = { x: 1 }, error = "";
            with (scope) { x += (delete scope.x, 4); }
            try {
                (function () {
                    "use strict";
                    missingBeforeRhs = (globalThis.missingBeforeRhs = 7, 8);
                })();
            } catch (e) { error = e.name; }
            [x, scope.x, error, globalThis.missingBeforeRhs].join("|")
        "#),
        "9|5|ReferenceError|7"
    );
}

#[test]
fn arguments_parameter_shadows_the_implicit_object_in_nested_closures() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        function save(first, arguments) {
            return () => [first, arguments.id].join();
        }
        const saved=save(8, {id:9});
        function mapped(value) {
            arguments[0]=value+1;
            return [value,arguments.length].join();
        }
        "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            "[saved(),mapped(5,1), (function(arguments){return [arguments].join()})(12)].join('|')"
        ),
        "8,9|6,2|12"
    );
}

#[test]
fn string_append_preserves_snapshots_global_slots_and_rhs_side_effects() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
            var text='abcdefghijklmnop';
            var before=text;
            text += 'a';
            let snapshot=text;
            for (let i=0; i<80; i++) text += 'z';
            let prefix=text;
            text += {valueOf(){ window.text='replacement'; return '!'; }};
            let lexical='ABCDEFGHIJKLMNOP';
            let copy=lexical;
            lexical+='B';
            let descriptors=Object.getOwnPropertyDescriptor(window,'text');
            [text===prefix+'!',window.text===text,descriptors.value===text,
             before,snapshot,copy,lexical].join('|')
            "#
        ),
        "true|true|true|abcdefghijklmnop|abcdefghijklmnopa|ABCDEFGHIJKLMNOP|ABCDEFGHIJKLMNOPB"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
            var fixed='abcdefghijklmnop';
            Object.defineProperty(window,'fixed',{writable:false});
            var returned=(fixed+='!');
            let threw=false;
            try { (function(){ 'use strict'; fixed+='?'; })() } catch (e) { threw=e instanceof TypeError; }
            [returned,window.fixed,fixed,threw].join('|')
            "#
        ),
        "abcdefghijklmnop!|abcdefghijklmnop|abcdefghijklmnop|true"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
            var broken='\ud83d';
            const first=broken;
            broken+='\ude80';
            var odd='\ud800';
            for(let i=0;i<100;i++)odd+='Ж';
            var old=odd; odd+='\udfff';
            [first.charCodeAt(0),broken.codePointAt(0),broken.length,
             old.length,odd.length,odd.charCodeAt(101),odd.charCodeAt(99)].join()
            "#
        ),
        "55357,128640,2,101,102,57343,1046"
    );
}

#[test]
fn assignment_keeps_the_original_reference_across_side_effects() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
            function reroute() {
              var x = 10;
              const scope = {x:3, get y() { delete this.y; return 5 }, a: 7, b: 8};
              let outer = {y:0};
              with (outer) {
                with (scope) {
                  var x = (delete scope.x, 4);
                  y *= 2;
                  a = b = (delete scope.a, delete scope.b, 9);
                }
              }
              return [x, scope.x, outer.y, scope.y, scope.a, scope.b].join();
            }
            let count = 0;
            const changing = {
              x: 4,
              get [Symbol.unscopables]() { return {x: ++count > 1} }
            };
            let x = 0;
            with (changing) { x++; }
            [reroute(), changing.x, x, count].join('|')
            "#
        ),
        "10,4,0,10,9,9|5|0|1"
    );
}

#[test]
fn direct_eval_can_shadow_the_binding_only_for_later_references() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
            function outer() {
              var value = 3;
              function update(arg = 1) {
                value += (eval('var value = 20'), arg);
                return value;
              }
              const first = update(), second = update(5);
              function escaped() {
                value = (\u0065val("var value='local'"), 'outer');
                return value;
              }
              return [first, second, value, escaped(), value].join('|');
            }
            outer()
            "#
        ),
        "20|20|9|local|outer"
    );
}

#[test]
fn logical_assignment_infers_names_and_chained_targets_run_once() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
            let view, build=false, callback=true, first, second;
            view ??= class {};
            build ||= () => {};
            callback &&= function(){};
            (first) = second = function(){};
            let reads = 0, record = {};
            function getRecord() { ++reads; return record }
            class Carrier {
              #field;
              set(v) { getRecord().field = this.#field = v; return this.#field }
            }
            const result = new Carrier().set(7);
            [view.name,build.name,callback.name,first.name,reads,record.field,result,
             (null ?? 4) && 3, false || (null ?? 5), null ?? 4 | 1].join('|')
            "#
        ),
        "view|build|callback|second|1|7|7|3|5|5"
    );
    for script in [
        "true || 0 ?? 3",
        "true && 0 ?? 3",
        "null ?? false || 3",
        "null ?? true && 3",
    ] {
        assert!(rt.eval_script(script).is_err(), "{script}");
    }
}

#[test]
fn property_names_and_binding_identifiers_have_distinct_early_errors() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const value = {['__proto__']: 42};
            let first, second;
            const result = ({__proto__: first, '__proto__': second} = value);
            class C { static { const {await: ok} = {await: 7}; this.answer = ok; } }
            [first, second, result === value, C.answer].join('|')
            "#
        ),
        "42|42|true|7"
    );
    for source in [
        "({__proto__: null, __proto__: null})",
        "({x = {__proto__: null, __proto__: null}} = {})",
        "([x = {__proto__: null, __proto__: null}] = [])",
        "class C { static { var {await} = {} } }",
        "class C { static { var {nested: {await}} = {} } }",
    ] {
        assert!(rt.eval_script(source).is_err(), "{source}");
    }
}

#[test]
fn closure_blocks_exceptions_arguments_and_escaped_identifiers() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        var fns=[];
        function install(prefix){
            for(let i=0;i<3;i++){
                let n=i+1;
                fns.push(()=>arguments[0]+n);
            }
            try{throw prefix+'err'}catch(e){fns.push(()=>e)}
        }
        function escaped(){return argu\u006dents[0]}
        install('x');
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            "[fns[0](),fns[1](),fns[2](),fns[3](),escaped('ok')].join('|')"
        ),
        "x1|x2|x3|xerr|ok"
    );
}
#[test]
fn frames_are_reused_and_suspended_scopes_survive() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        function *g(start){
            {let x=start*3;yield x;yield ()=>++x}
        }
        function plus(n){let t=n+1;return t}
        function withError(n){try{throw n}catch(e){return plus(e)}}
        var it=g(4),a=it.next().value;
    "#,
    );
    rt.collect_garbage();
    let high = rt.envs.len();
    run(&mut rt, "var i=0;while(i<2000)i=withError(i);");
    assert!(rt.envs.len() < high + 18, "{} -> {}", high, rt.envs.len());
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, "var f=it.next().value;[a,f(),i].join('|')"),
        "12|13|2000"
    );
    rt.collect_garbage();
    assert_eq!(run(&mut rt, "f()"), "14");
}
#[test]
fn asynchronous_closures_resolve_after_new_calls_and_gc() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
       var signal, result;
       function outer(a){
           let b=a*2;
           async function job(){
              let c=await new Promise(r=>signal=r);
              result=()=>b+c;
           }
           return job();
       }
       var active=outer(12);
    "#,
    );
    rt.collect_garbage();
    run(&mut rt, "signal(6);");
    rt.tick_timers_and_raf();
    rt.collect_garbage();
    assert_eq!(run(&mut rt, "result()"), "30");
}

#[test]
fn constructor_prototype_identity_order_and_descriptors_survive_gc() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        function C(){}
        C.extra=1;
        function D(){}
        var target={x:42}; D.prototype=target;
        function E(){}
        function F(){}
        Object.preventExtensions(F);
        Object.freeze(E);
        var lazyFlags=[Object.hasOwn(C,"prototype"),'prototype' in C,delete C.prototype,Object.keys(C).join(''),
            Reflect.ownKeys(C).join(','),Object.isFrozen(F),Object.hasOwn(()=>{},'prototype'),
            Object.hasOwn(async function(){},'prototype')];
        lazyFlags.join('|')
    "#
        ),
        "true|true|false|extra|length,name,prototype,extra|false|false|false"
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var desc=Object.getOwnPropertyDescriptor(C,'prototype');
        [desc.value.constructor===C,desc.writable,desc.configurable,desc.enumerable,
        C.prototype===desc.value,new C() instanceof C,(new D()).x,E.prototype.constructor===E,
        Reflect.set(E,'prototype',null),Reflect.set(F,'prototype',target),F.prototype===target].join('|')
    "#
        ),
        "true|true|false|false|true|true|42|true|false|true|true"
    );
}

#[test]
fn ordinary_closures_do_not_allocate_unobserved_prototypes() {
    let mut rt = runtime();
    rt.collect_garbage();
    let before = rt.gc_live_counts().0;
    run(
        &mut rt,
        "var fns=[];for(let i=0;i<500;i++)fns.push(function(){return i})",
    );
    rt.collect_garbage();
    assert!(rt.gc_live_counts().0 < before + 540);
    assert_eq!(
        run(
            &mut rt,
            "fns[307]()+' '+(fns[42].prototype!==fns[37].prototype)"
        ),
        "307 true"
    );
}

#[test]
fn concatenation_observes_rhs_mutations_aliases_and_utf16_length() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        function check(){
            let prefix='abcdefghijklmnop', x=prefix, old, seen;
            for(let i=0;i<20;i++) x+='я';
            let saved=x, n=x.length;
            let value=x+={valueOf(){old=x; x='overwritten'; return '🦀'}};
            let twice=x+=x;
            let map=new Map([[twice,123]]);
            let len=twice.length;
            try{x+={toString(){seen=x;throw 42}}}catch(e){}
            let guard=false;
            try {const locked=twice; locked+='!'} catch(e){guard=true}
            x+='!';
            return [prefix,saved===old,n,value===old+'🦀',len,seen===twice,
                map.get(value+value),map.has(x),guard,x.length,value.length].join('|')
        }
        check()
    "#
        ),
        "abcdefghijklmnop|true|36|true|76|true|123|false|true|77|38"
    );
}

#[test]
fn long_appends_with_frequent_length_reads() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
       function joinParts(){
          let value='', save, len=0;
          for (let i=0;i<10000;i++) {
              if(i===1234)save=value;
              value+='0123456789abcdef🦀';
              len=value.length;
          }
          return [save.length,len,value.slice(-6),value.substring(0,4)].join(':');
       }
       joinParts()
    "#
        ),
        "22212:180000:cdef🦀:0123"
    );
}

#[test]
fn padding_coercion_limits_and_utf16_units() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var touched=0, limit=0, argument={toString(){touched++;return 'x'}};
        try{'abc'.padStart(Infinity)}catch(e){if(e instanceof RangeError)limit++}
        try{'abc'.padEnd(4294967297,'!!')}catch(e){if(e instanceof RangeError)limit++}
        ['abc'.padEnd(-1,argument),'abc'.padStart(2,argument),
        '🐋'.padStart(4,'abc'),'xx'.padEnd(6,'xy'),'.'.padStart(20,''),
        'x'.padEnd({valueOf(){return 3}}, '7'),touched,limit].join('|')
    "#
        ),
        "abc|abc|ab🐋|xxxyxy|.|x77|0|2"
    );
}

#[test]
fn typed_array_accessors_have_branded_receivers() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var view=new Uint16Array(new ArrayBuffer(16),2,4);
        var proto=Object.getPrototypeOf(Uint8Array.prototype);
        var desc=Object.getOwnPropertyDescriptor(proto,'byteLength'),fails=0;
        try{desc.get.call({length:1})}catch(e){if(e instanceof TypeError)fails++}
        var s=Object.getOwnPropertyDescriptor(Set.prototype,'size').get;
        try{s.call(new Map())}catch(e){if(e instanceof TypeError)fails++}
        [view.byteLength,view.byteOffset,desc.get.call(view),desc.enumerable,desc.set===undefined,
        view.buffer.byteLength,s.call(new Set([1,2,1])),Object.prototype.toString.call(view),
        Object.prototype.toString.call(Math),fails].join('|')
    "#
        ),
        "8|2|8|false|true|16|2|[object Uint16Array]|[object Math]|2"
    );
}

#[test]
fn raw_lengths_and_array_with_index_coercion_are_bounded() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
       function Maybe(){}
       var a=[],f=0;
       var bad={valueOf(){throw new Maybe()}};
       try{[].with(bad,0)}catch(e){if(e instanceof Maybe)f++}
       try{[].with(NaN,0)}catch(e){if(e instanceof RangeError)f++}
       try{String.raw({raw:{length:bad}})}catch(e){if(e instanceof Maybe)f++}
       try{String.raw({raw:{length:1e20}})}catch(e){if(e instanceof RangeError)f++}
       Object.defineProperty(a,0,{get(){throw new Maybe()}});
       [f,a.with(NaN,'safe')[0],String.raw({raw:{length:-1}})==='',
        String.raw({raw:{length:'-2'}})==='',String.raw({raw:['a','z']},1)].join('|')
    "#
        ),
        "4|safe|true|true|a1z"
    );
}

#[test]
fn callable_descriptors_and_constructor_rules() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        function Named(a,b,c=2){}
        var v=Named.bind(null,1),s=String.prototype.padStart;
        var n=Object.getOwnPropertyDescriptor(s,'name');
        var f=Object.getOwnPropertyDescriptor(Named,'length');
        var denied=0;
        for (let fn of [s,()=>1,async function(){},({m(){}}).m,Math.sin]){
            try{Reflect.construct(function(){},[],fn)}catch(e){if(e instanceof TypeError)denied++}
        }
        Object.defineProperty(Named,'name',{value:'changed'});
        [n.value,n.enumerable,n.writable,n.configurable,s.length,f.value,
        v.name,v.length,Named.name,denied,typeof Function.prototype,
        delete Named.name,Object.hasOwn(Named,'name')].join('|')
    "#
        ),
        "padStart|false|false|true|1|2|bound Named|1|changed|5|function|true|false"
    );
}

#[test]
fn destructuring_names_and_object_rest_are_real_bindings() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var calls=0, data={x:undefined,get y(){calls++;return 5},z:16};
        Object.defineProperty(data,'private',{value:3});
        const {x:fn=()=>fn, ...copy}=data;
        var [[first],...[second,third]]=[[1],2,3,4];
        var [cls=class {static seen=this.name},named=function Other(){}]=[];
        var parenthesized; (parenthesized)=function(){};
        let out=[];
        for ({missing:out[0]=7,...out[1]} of [{extra:4}]) {}
        [fn.name,fn()===fn,cls.name,cls.seen,named.name,parenthesized.name,
        Object.keys(copy).join(),copy.y,calls,first+second+third,out[0]+out[1].extra].join('|')
    "#
        ),
        "fn|true|cls|cls|Other||y,z|5|1|6|11"
    );
}

#[test]
fn iterator_close_has_precise_order_and_error_precedence() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let events=[], i=0, source={
            [Symbol.iterator](){return this},
            get next(){events.push('get');return function(){
                let n=++i;events.push('n'+n);
                return {done:false,get value(){events.push('v'+n);return n}}
            }},
            return(){events.push('close');return {}}
        };
        let [,value]=source;
        for (const x of source){events.push('b'+x);break}
        source.return=()=>{events.push('fail');throw 42};
        try{Array.from(source,()=>{throw 99})}catch(err){events.push(err)}
        let bad={ [Symbol.iterator](){return {next(){throw 33},return(){events.push("extra");return {}}}} };
        try{let [x]=bad}catch(e){events.push(e)}
        events.join('|')
    "#
        ),
        "get|n1|n2|v2|close|get|n3|v3|b3|close|get|n4|v4|fail|99|33"
    );
}

#[test]
fn live_array_iterator_traces_source_and_looks_up_overrides() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        var it=[{text:'ok'}].values(), values=[1], iter=values.entries();
        iter.next(); values.push(3);
        var changed=[8,9];
        changed[Symbol.iterator]=function*(){yield 20;yield 21};
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let [a]=changed;
        [it.next().value.text,iter.next().value.join(),iter.next().done,
        Array.prototype.values===Array.prototype[Symbol.iterator],
        a,[...changed].join(),Array.from(changed).join(),
        Array.prototype.toReversed.call(changed).join(),
        (function(a,b){return a+b}).apply(null,changed)].join('|')
    "#
        ),
        "ok|1,3|true|true|20|20,21|20,21|9,8|17"
    );
}

#[test]
fn assignment_and_import_errors_are_detected_before_script_execution() {
    use ferrum_js::parser::parse_script;
    for s in [
        "a?.x=1",
        "++(x+y)",
        "(a||b)++",
        "({})=x",
        "({a=1})",
        "import()",
        "import(...p)",
        "import('a','b','c')",
        "import.meta.url",
        "new import('x')",
        "function f(){'use strict'; eval=1;}",
        "class C{#key; f(){delete this.#key}}",
        "async (x=await)=>{}",
        "for ([...x,] of y){}",
        "for(x in y;;){}",
        "function f(a=1){'use strict';return a}",
    ] {
        assert!(parse_script(s).is_err(), "accepted {s}");
    }
    for s in [
        "import(x,)",
        "import('a',{with:{type:'json'}},)",
        "import('x').then(f)",
        "for ({a:b=1} of many){}",
        "let [x,...[y,z]] = a",
        "function f(await){return await}",
        "var o = {import(){return 3}};o.import()",
    ] {
        assert!(parse_script(s).is_ok(), "rejected {s}");
    }
}

#[test]
fn derived_construction_uses_real_new_target_and_forwards_without_iteration() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        class Base {
            constructor(n){this.n=n;this.target=new.target}
            set y(_) {throw 6}
        }
        class Child extends Base { y=this.n+1 }
        var old=Array.prototype[Symbol.iterator];
        Array.prototype[Symbol.iterator]=function(){throw 7};
        var c=new Child(33);
        Array.prototype[Symbol.iterator]=old;
        var errors=0;
        try{Base()}catch(e){if(e instanceof TypeError)errors++}
        try{class Early extends Base {constructor(){this.n=0}} new Early()}catch(e){if(e instanceof ReferenceError)errors++}
        class Custom extends Base {
            constructor(n){let get=()=>this;super(n);this.self=get}
        }
        var d=new Custom(5);
        class More extends Array {}
        let arr=new More(1,3,5);
        [c.n,c.y,c.target===Child,c instanceof Base,d.self()===d,d.target===Custom,
        errors,arr instanceof More,arr.length,arr.join()].join('|')
    "#
        ),
        "33|34|true|true|true|true|2|true|3|1,3,5"
    );
}

#[test]
fn class_source_and_proxy_prototype_for_wrapped_components() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const anonymous=class {};
        class A /* keep */ {constructor(x){this.x=x;this.dest=new.target}}
        class B extends A {info(){return this.x}}
        const host={};let reads=0, writes=0, same;
        function Wrap(){}
        Wrap.prototype=new Proxy(host,{
            get(o,k,r){reads++;same=r;return k in o?o[k]:B.prototype[k]},
            set(o,k,v,r){writes++;same=r;o[k]=v;return true},
            has(o,k){return k in o||k in B.prototype}
        });
        const b=Reflect.construct(B,[12],Wrap);
        [anonymous.toString(), A.toString(),B.toString(),b.info(),host.x,host.dest===Wrap,
        b===same,'info' in b,'x' in b,'missing' in b,reads,writes,b.hasOwnProperty("x")].join('|')
    "#
        ),
        "class {}|class A /* keep */ {constructor(x){this.x=x;this.dest=new.target}}|class B extends A {info(){return this.x}}|12|12|true|true|true|true|false|2|2|false"
    );
}

#[test]
fn proxy_receivers_traps_revocation_and_frozen_data() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var a={get y(){return this.x},set p(v){this.x=v}};
        var p=new Proxy(a,{}),other={x:7},child=Object.create(p);
        child.p=6;p.p=5;
        var t=[];const store=Object.freeze({k:3});
        const frozen=new Proxy(store,{get(){return 7},set(){return true},has(){return false}});
        var fn=Proxy.revocable(function(n){this.n=n},{
            apply(t,o,a){return a[0]*2},construct(t,a,N){return {x:a[0]+1,ok:N===fn.proxy}}
        });
        var made=new fn.proxy(4),called=fn.proxy(4);fn.revoke();fn.revoke();
        for(const f of [()=>frozen.k,()=>frozen.k=8,()=>'k' in frozen,()=>fn.proxy(),()=>new fn.proxy(),()=>fn.proxy.x,()=>Proxy({},{}),()=>new Proxy({},{get:1}).a]){
            try{f();t.push(0)}catch(e){t.push(e instanceof TypeError?1:0)}
        }
        [a.x,child.x,child.y,Reflect.get(p,'y',other),
         Reflect.set(new Proxy({},{set(){return false}}),'a',3),
         made.x,made.ok,called,typeof fn.proxy,t.join('')].join('|')
    "#
        ),
        "5|6|6|7|false|5|true|8|function|11111111"
    );
}

#[test]
fn computed_keys_order_errors_holes_and_logical_setters() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var log=[], key={toString(){log.push("key");return "x"}}, o={x:2};
        o[key]=(log.push("rhs"),7);
        o[key]+=(log.push("rhs2"),1);
        try { null[key]=(log.push("rhs3"),0); } catch(e){log.push(e.name)}
        try { o[{toString(){throw "fail"}}] } catch(e){log.push(e)}
        var a=[3,,5];
        Object.defineProperty(a,"0",{get(){return 17}});
        Array.prototype[1]=19;
        var v=[a[0],a[1],a[2],a[-0],a[4294967295]];
        delete Array.prototype[1];
        var w=0, obj={get x(){return 2},set x(x){w++}};
        obj.x ||= 9; obj["x"] ??= 3; obj.x &&= 4;
        [log.join(","),o.x,v.join(","),w].join("|")
    "#
        ),
        "rhs,key,key,rhs2,rhs3,TypeError,fail|8|17,19,5,17,|1"
    );
}
#[test]
fn index_and_property_number_spelling() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var a={};a[1e21]=1;a[1e-7]=2;a[1e-6]=3;a[-0]=4;a[4294967295]=5;
        var typed=new Uint8Array([5,6,7]);
        [Object.keys(a).join(","),typed[1],typed[-0],typed[3],typed[0.5],("abc")[2]].join("|")
    "#
        ),
        "0,1e+21,1e-7,0.000001,4294967295|6|5|||c"
    );
    assert!(rt.eval_script("/*/").is_err());
    assert_eq!(run(&mut rt, "let e=7;//comment\u{2028}e+2"), "9");
}

#[test]
fn document_title_normalization_and_scope_ignore_svg_tooltips() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        document.body.innerHTML='<svg><title>tooltip</title></svg>';
        let initial=document.title;
        document.title=" \t Hello\n  World  \r\n";
        let t=document.querySelector("head title");
        let extra=document.createElement("span");extra.textContent="hidden";t.appendChild(extra);
        let nested=document.querySelector("svg title").textContent;
        let answer=[initial,document.title,nested];
        document.title=" Next \u00a0  page  ";
        answer.push(document.title);
        answer.join("|");
    "#
        ),
        "|Hello World|tooltip|Next \u{a0} page"
    );
}

#[test]
fn direct_eval_keeps_the_callers_lexical_scope_and_indirect_eval_uses_global() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var place="window";
        function sloppy(){
          var place="here";let local=1;
          eval("local+=2; var made=place+'!'; let secret=9;");
          return [local,made,typeof secret,(0,eval)("place")].join('/');
        }
        function strict(){
          'use strict';let x=4;
          eval("x+=3; var y=1;");
          let errors=[];
          for(let s of ["newGlobal=1", "var a=012;", "with({}){}"])try{eval(s)}catch(e){errors.push(e.name)}
          return [x,typeof y,typeof newGlobal].concat(errors).join('/');
        }
        [sloppy(),strict(),typeof made].join('|')
    "#
        ),
        "3/here!/undefined/window|7/undefined/undefined/ReferenceError/SyntaxError/SyntaxError|undefined"
    );
}

#[test]
fn object_environment_receivers_and_unscopables_survive_escaping_functions() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        let answer;
        let o={n:6,x:4,inc(){return ++this.n},[Symbol.unscopables]:{x:true}};
        let x=1;
        with(o){answer=()=>[inc(),x,n].join(); x++;n+=2;}
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, "[answer(),o.n,o.x,x].join('|')"),
        "9,2,9|9|4|2"
    );
}

#[test]
fn entered_blocks_create_functions_for_each_turn_and_suspend_safely() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        "use strict";
        function* make(){
            for(let v of [4,8]){
                const snapshot=v;
                yield read;
                function read(){return snapshot;}
            }
        }
        let it=make(),a=it.next().value;
        let second=it.next().value;
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, "[a(),second(),it.next().done,typeof read].join()"),
        "4,8,true,undefined"
    );
}

#[test]
fn single_statements_require_blocks_for_lexical_declarations() {
    let mut rt = runtime();
    for body in [
        "let a=1",
        "class A {}",
        "function f(){}",
        "async function f(){}",
        "f1:f2:function f(){}",
        "let\n[a]=[]",
    ] {
        for head in ["with({})", "while(false)", "for(;false;)"] {
            let code = format!("if(false) {head} {body}");
            assert!(rt.eval_script(&code).is_err(), "{code}");
        }
    }
    assert_eq!(
        run(&mut rt, "if(true) function hello() { return 42; } hello()"),
        "42"
    );
    assert!(
        rt.eval_script("'use strict';if(false) function f(){}")
            .is_err()
    );
}

#[test]
fn generic_array_methods_recheck_indices_and_proxy_has_before_access() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const buffer=new ArrayBuffer(8,{maxByteLength:16});
        const tracked=new Uint16Array(buffer);
        tracked.set([1,2,3,4]);
        let total=Array.prototype.reduce.call(tracked,(sum,v)=>{buffer.resize(4);return sum+v;},0);
        let seen=[];
        const p=new Proxy([2,7,3], {has(target,k){seen.push(k);return k!=="1"}});
        [total,p.reduceRight((n,v)=>n+v,0),seen.join("")].join();
    "#
        ),
        "3,5,210"
    );
}

#[test]
fn assigned_prototypes_are_distinct_from_intrinsic_prototypes() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        "use strict";
        const f=()=>1;
        Math.abs.prototype=1;
        f.prototype=2;
        let threw=false;
        try{delete (function(){}).prototype;}catch(e){threw=e instanceof TypeError}
        [delete f.prototype,delete Math.abs.prototype,threw].join();
    "#
        ),
        "true,true,true"
    );
}

#[test]
fn proxy_virtual_keys_validate_results_and_preserve_receiver() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
    let trace=[];
    const t={a:1};
    const p=new Proxy(t,{
        ownKeys(){trace.push('keys');return ['b','a']},
        getOwnPropertyDescriptor(t,k){
            trace.push('d'+k);
            return {configurable:true,enumerable:true,writable:true,value:k==='b'?3:t[k]};
        },
        get(t,k){trace.push('g'+k);return k==='b'?3:t[k]},
        defineProperty(t,k,d){trace.push('w'+k+d.value);return Reflect.defineProperty(t,k,d)}
    });
    const values=Object.values(p);
    p.a=4;
    [values.join(''),trace.join(' '),t.a].join();
 "#
        ),
        "31,keys db gb da ga da wa4,4"
    );
}
#[test]
fn proxy_cannot_hide_fixed_keys_or_invent_extensibility() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
    "use strict";
    const target=Object.freeze({id:1});
    const p=new Proxy(target,{
        ownKeys(){return []},
        deleteProperty(){return true},
        getOwnPropertyDescriptor(){},
        setPrototypeOf(){return true},
        getPrototypeOf(){return null},
        isExtensible(){return true},
        defineProperty(){return true}
    });
    const p2=new Proxy({}, {preventExtensions(){return true}});
    let errors=0;
    for(const action of [()=>Object.keys(p),()=>delete p.id,()=>Object.getOwnPropertyDescriptor(p,'id'),
        ()=>Object.setPrototypeOf(p,null),()=>Object.getPrototypeOf(p),()=>Object.isExtensible(p),
        ()=>Reflect.defineProperty(p,'id',{value:2}),()=>Object.freeze(p2)]){
        try{action()}catch(e){if(e instanceof TypeError) errors++}
    }
    [errors,target.id].join()
 "#
        ),
        "8,1"
    );
}
#[test]
fn descriptors_are_snapshotted_before_mutating_the_target() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
    let reads=0,failed=false;
    const t={};
    const first={get value(){reads++;return 7}, writable:true};
    const second={get value(){reads++;throw 1}};
    try{Object.defineProperties(t,{a:first,b:second})}catch(e){failed=e===1}
    let keys=[];
    const p=new Proxy(t,{defineProperty(t,k,d){keys.push(Object.keys(d).join('/'));return Reflect.defineProperty(t,k,d)}});
    const empty=Reflect.ownKeys(t).length===0;
    Object.defineProperty(p,'c',first);
    [reads,failed,empty,t.c,keys.join()].join()
 "#
        ),
        "3,true,true,7,value/writable"
    );
}
#[test]
fn classes_define_fields_through_a_returned_proxy_but_keep_private_names_out() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
    let touched=[];
    class A{constructor(){return new Proxy(this,{
        set(){throw 1},
        defineProperty(t,k,d){touched.push([k,d.value,d.enumerable].join('/'));return Reflect.defineProperty(t,k,d)}
    })}}
    class B extends A{
        x=3;
        #secret=5;
        read(){return this.#secret}
    }
    const b=new B();
    [b.x,b.read(),touched.join()].join()
 "#
        ),
        "3,5,x/3/true"
    );
}
#[test]
fn proto_accessor_respects_null_prototypes_and_can_be_shadowed() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
    const getter=Object.getOwnPropertyDescriptor(Object.prototype,'__proto__').get;
    const t=Object.create(null);
    t.__proto__={x:4};
    let o={};
    const parent={get __proto__(){return 14}};
    Object.setPrototypeOf(o,parent);
    const p=new Proxy({}, {getPrototypeOf(){return t}});
    [o.__proto__,getter.call(p)===t,Object.getPrototypeOf(t)===null,t.__proto__.x,
     Reflect.setPrototypeOf(Object.prototype,null),Reflect.setPrototypeOf(Object.prototype,t)].join()
 "#
        ),
        "14,true,true,4,true,false"
    );
}

#[test]
fn a_missing_writable_flag_and_a_false_trap_reject_strict_assignment() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
   const t={n:1};
   const p=new Proxy(t,{getOwnPropertyDescriptor(){return {configurable:true,value:1}}});
   const p2=new Proxy(new Proxy(t,{set(){return false}}),{});
   let n=0;
   for (let x of [p,p2]){
       x.n=2;
       try{(function(){"use strict";x.n=3})()}catch(err){n+=err instanceof TypeError}
   }
   [n,t.n,Reflect.set(p,'n',4),Reflect.set(p2,'n',5)].join();
 "#
        ),
        "2,1,false,false"
    );
}

#[test]
fn inherited_indices_and_array_length_use_the_actual_prototype() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
   const obj=Object.create(Array.prototype);
   const p=new Proxy(obj,{});
   let n;
   with(p){n=length}
   const base=[2,3];
   const child=Object.create(base);
   const marker=new Proxy([], {getPrototypeOf(){return base}});
   function Type(){}
   Type.prototype=base;
   [n,child.length,child[0],child[1],marker instanceof Type, Array.isArray(marker)].join()
 "#
        ),
        "0,2,2,3,true,true"
    );
}
#[test]
fn from_entries_and_group_by_close_iterators_on_abrupt_entry_or_callback() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
  let trace=[];
  function* entries(){try{trace.push("first");yield 1;trace.push("second");yield 2}finally{trace.push("closed")}}
  try{Object.fromEntries(entries())}catch(e){trace.push(e.name)}
  try{Object.groupBy(entries(),()=>{throw 7})}catch(e){trace.push(e)}
  const g=Object.groupBy([1,2,3],n=>n%2?"__proto__":"even");
  [trace.join('/'),Object.getPrototypeOf(g)===null,g.__proto__.join('+'),g.even.join()].join()
 "#
        ),
        "first/closed/TypeError/first/closed/7,true,1+3,2"
    );
}

#[test]
fn observable_proxy_search_and_super_reference_order() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const calls=[];
        const array = new Proxy({length:2,1:8}, {
            get(target,key){calls.push('g'+key);return target[key]},
            has(target,key){calls.push('h'+key);return key in target}
        });
        [Array.prototype.includes.call(array,8),Array.prototype.indexOf.call(array,8),calls].join('|')
    "#
        ),
        "true|1|glength,g0,g1,glength,h0,h1,g1"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        let order = [];
        const name = { toString(){ order.push('key');return 'value' } };
        function key(){order.push('expression');return name;}
        function rhs(){order.push('rhs');return 7;}
        class C extends class { get value(){return 1} set value(v){order.push(v)} } {
            test(){ super[key()] = rhs(); super[key()] += rhs(); }
            remove(){ delete super[key()]; }
        }
        let c=new C();
        c.test();
        try{c.remove()}catch(e){order.push(e.name)}
        order.join(',')
    "#
        ),
        "expression,rhs,key,7,expression,key,rhs,8,expression,ReferenceError"
    );
}

#[test]
fn dynamic_functions_parse_boundaries_and_preserve_abrupt_completion() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var events=[], outside=9;
        function source(s){return {toString(){events.push(s);return s;}}}
        function test(){
            let outside=0;
            const f=Function(source('x'),source('return x + outside; // trailing'));
            return [f.name,f.length,f(3),events.join('|')].join('/');
        }
        test()
    "#
        ),
        "anonymous/1/12/x|return x + outside; // trailing"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        const errors=[];
        for(const args of [['var #x=1'],['a)/*','*/return 1'],['} ) ; outside=4; (function () {'],[Symbol()]]){
            try{Function(...args)}catch(e){errors.push(e.name)}
        }
        try{Function({toString(){throw 11}})}catch(e){errors.push(e)}
        errors.push(outside);
        errors.join()
    "#
        ),
        "SyntaxError,SyntaxError,SyntaxError,TypeError,11,9"
    );
    assert_eq!(
        run(&mut rt, "function* yield(){yield 4}; yield().next().value"),
        "4"
    );
    assert!(
        rt.eval_script("class D { #field; f(){for (#field in value;;) break;} }")
            .is_err()
    );
}

#[test]
fn constructors_close_on_adder_failures_and_respect_subclasses() {
    let mut rt = runtime();
    let script = r#"
        let log=[];
        class Index extends Map {
            get set() {
                log.push('read');
                return function(k,v){log.push(k+v); throw 'first'}
            }
        }
        function* entries(){
            try {yield [2,3];log.push('unreachable')} finally {log.push('closed')}
        }
        try{new Index(entries())}catch(reason){log.push(reason)}
        const cls=Map.groupBy([1,2,0,4], v=>v%2);
        log.push(cls.get(0).join('-'));
        const key={}, refs = new WeakMap();
        refs.getOrInsertComputed(key, k=>{refs.set(k,0);return 7});
        log.push(refs.getOrInsert(key,-1));
        log.join()
    "#;
    assert_eq!(run(&mut rt, script), "read,5,closed,first,2-0-4,7");
}

#[test]
fn set_like_receiver_mutations_keep_order_and_close_on_early_exit() {
    let mut rt = runtime();
    let script = r#"
        const base=new Set([3,2,1]), log=[];
        let other={size:2,has(){throw 'unused'},*keys(){
            try{yield -0;yield 2;yield 2;yield NaN;yield NaN}finally{log.push('return')}
        }};
        const diff=base.symmetricDifference(other);
        log.push([...diff].join('-'));
        log.push(base.isSupersetOf(other));
        log.push(base.isDisjointFrom(other));
        let more={size:8,keys(){throw 1},has(key){
            if(key===3){base.add(4);base.delete(2)}
            return true;
        }};
        log.push([...base.intersection(more)].join('-'));
        log.join()
    "#;
    assert_eq!(
        run(&mut rt, script),
        "return,3-1-0-NaN,return,false,return,false,3-1-4"
    );
}

#[test]
fn mapped_arguments_alias_only_the_last_duplicate_and_detach_at_mutation() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        function create(a,a,b){
            const list=arguments;
            return [list, v=>{a=v;b=v+1},()=>a+":"+b];
        }
        const [args, change, read]=create(10,20,30);
        change(5);
        [Array.isArray(args),Object.prototype.toString.call(args),...args].join('/');
    "#
        ),
        "false/[object Arguments]/10/5/6"
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        args[1]=7;
        const old=read();
        Object.defineProperty(args,'1',{writable:false});
        delete args[2];
        change(8);
        args[2]=100;
        [old,read(),...args].join('/');
    "#
        ),
        "7:6/8:9/10/7/100"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        function view(x){x=42;Object.freeze(arguments);x=44;return arguments[0]}
        function defaults(x=1){x=2;try{arguments.callee}catch(e){return arguments[0]+':'+e.name}}
        [view(1),defaults(9)].join('/');
    "#
        ),
        "42/9:TypeError"
    );
}

#[test]
fn lexical_conflicts_and_invalid_control_flow_are_early_errors() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let count=0, effect=0;
        for(const text of [
            "{ let x; { var x } }",
            "switch(0){case 0:let y;break;default:const y=1}",
            "try{}catch({p}){var p}",
            "for(let [n,n] of []){}",
            "async function f(x){let x}",
            "a:{continue a}",
            "while(true){function f(){break}}",
            "function f(){throw\n1}",
            "for(let v \\u006ff []){}"
        ]){
            try {eval("effect++;"+text)}catch(e){if(e instanceof SyntaxError)count++}
        }
        count+':'+effect
    "#
        ),
        "9:0"
    );
}

#[test]
fn empty_completions_per_iteration_bindings_and_with_assignments() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var outer={caption:"old"}, callbacks=[];
        with(outer){var caption="new"}
        for(let i=0, origin=()=>i; i<3; ++i) callbacks.push(()=>origin()+":"+i);
        implicit=42;
        [outer.caption,typeof caption,callbacks.map(f=>f()).join(','),
         eval('7; let x;'), eval('for(let i=0;i<5;i++){i*2}'),
         eval('3; label:{2;break label;}'),
         delete implicit,typeof implicit,delete callbacks].join('|')
    "#
        ),
        "new|undefined|0:0,0:1,0:2|7|8|2|true|undefined|false"
    );
}

#[test]
fn sparse_array_length_is_independent_of_allocated_slots_and_clone_size() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let a=new Array(4294967295);
        a[0]='start'; a[4294967294]='end'; a[4294967295]='metadata';
        let b=structuredClone(a);
        let keys=Object.keys(b).join(',');
        let tail=b.slice(-3);
        let result=[b.length,b.indexOf('end',4294967290),keys,b[0],tail.join(':')];
        b.length=2;
        result.push(b.length,b[4294967295],b.hasOwnProperty(4294967294));
        result.join('|')
    "#
        ),
        "4294967295|4294967294|0,4294967294,4294967295|start|::end|2|metadata|false"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        let v=[0,1,2,3];
        Object.defineProperty(v,2,{configurable:false});
        let order=[];
        let length={valueOf(){order.push('L');return 1}};
        let ok=Reflect.defineProperty(v,'length',{value:length,writable:false});
        [ok,v.length,v.join('/'),Reflect.set(v,'length',5),order.join('')].join('|')
    "#
        ),
        "false|3|0/1/2|false|LL"
    );
}

#[test]
fn array_operations_interleave_reads_conversions_and_species_writes() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let log=[];
        class List extends Array {
          static get [Symbol.species](){
             return function(n){log.push(n);return new Proxy({},{
                 defineProperty(o,k,d){log.push(k+':'+d.value);return Reflect.defineProperty(o,k,d)}
             })}
          }
        }
        let out=new List(1,2).map(x=>{log.push('read'+x);return x*3});
        let args=(function(){return arguments})("a","b");
        args[Symbol.isConcatSpreadable]=true;
        let a=[{toString(){a[1]="new";return 'A'}},"old"];
        let cyclic=[1];cyclic.push(cyclic);
        [out[1],log.join(','),[].concat(args).join(''),a.join('/'),cyclic.join(':'),
         ['\ud801','\udc00'].join('').codePointAt(0)].join('|')
    "#
        ),
        "6|2,read1,0:3,read2,1:6|ab|A/new|1:|66560"
    );
}

#[test]
fn enumerating_properties_respects_prototypes_shadowing_and_late_deletion() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        function data(){
           let proto={extra:1,hidden:2};
           let o=Object.create(proto);
           o.first=1; o.remove=2;
           Object.defineProperty(o,'hidden',{value:3,enumerable:false});
           o[Symbol('other')]=4;
           return o
        }
        let o=data(), keys=[];
        for (let k in o){keys.push(k);delete o.remove}
        function* visit(obj){for(const k in obj){yield k}}
        let p=data(), iterator=visit(p), first=iterator.next();
        delete p.remove;
        delete Set.prototype[Symbol.toStringTag];
        [keys.join(','),first.value,Array.from(iterator).join(','),Object.prototype.toString.call(new Set())].join('|')
        "#
        ),
        "first,extra|first|extra|[object Object]"
    );
}

#[test]
fn strict_tail_calls_reuse_frames_and_preserve_receivers_and_cleanup_order(){
    let mut rt=runtime();
    let r=run(&mut rt,r#"
        "use strict";
        const obj={
            id:91,
            f(n){return n===0 ? this.id : this.g.call(this,n-1)},
            g(n){return n===0 ? this.id : Reflect.apply(this.f,this,[n-1])}
        };
        const bound = obj.f.bind(obj);
        const log=[bound(15000)];
        function work(){log.push("work");return 1}
        function close(){
            using res = {[Symbol.dispose](){log.push("close")}};
            return work();
        }
        function attempt(){
            try {return (()=>{throw 7})()}
            catch(e){log.push(e);return close()}
            finally{log.push("finally")}
        }
        log.push(attempt());
        log.join(",")
    "#);
    assert_eq!(r,"91,7,work,close,finally,1");
}

#[test]
fn tail_call_budget_interrupts_cycles_without_invalidating_the_next_call(){
    let mut rt=runtime();
    let body=ferrum_js::parser::parse_script(r#""use strict";function again(){return again()}again()"#).unwrap();
    assert!(rt.eval_parsed(&body,5000).is_err());
    assert_eq!(run(&mut rt,"(function(x){return x+1})(42)"),"43");
}

#[test]
fn destructuring_references_precede_reads_and_close_on_abrupt_completion(){
    let mut rt=runtime();
    assert_eq!(run(&mut rt,r#"
       const log=[];
       const iterable={
          [Symbol.iterator](){return this},
          next(){log.push("next");return {value:1,done:false}},
          return(){log.push("close");return {}}
       };
       const out={};
       const key=()=>{log.push("key");return "x"};
       [out[key()]]=iterable;
       ({value:out[key()]}={get value(){log.push("get");return 2}});
       function fail(){log.push("fail");throw 1}
       try{[...out[fail()]]=iterable}catch(e){log.push(e)}
       log.push(out.x);
       log.join(",")
    "#),"key,next,close,key,get,fail,close,1,2");
}

#[test]
fn template_sites_are_reused_frozen_and_preserve_unicode_and_invalid_escapes(){
    let mut rt=runtime();
    run(&mut rt,r#"
        function tag(a){return a}
        function site(){return tag`a\uD800${1}\xZ`}
        const first=site();
    "#);
    rt.collect_garbage();
    assert_eq!(run(&mut rt,r#"
        const other=tag`a\uD800${1}\xZ`;
        [first===site(),first===other,Object.isFrozen(first),Object.isFrozen(first.raw),
         first[0].charCodeAt(1),first[1]===undefined,first.raw[1],
         `\uD800${'\uDC00'}`.codePointAt(0)].join("/")
    "#),r"true/false/true/true/55296/true/\xZ/65536");
}

#[test]
fn global_descriptors_keep_object_and_lexical_bindings_separate() {
    let mut rt = runtime();
    let r = run(&mut rt, r#"
        let shadow=7;
        Object.defineProperty(globalThis,"shadow",{value:8});
        globalThis.observable=1;
        const log=[];
        Object.defineProperty(globalThis,"observable",{
            get(){log.push('read');return 2},
            set(x){log.push(x)}, configurable:true
        });
        log.push(observable);
        observable=3;
        Object.defineProperty(globalThis,"observable",{value:4,writable:false});
        observable=5;
        log.push(observable,shadow,globalThis.shadow);
        try { (function(){'use strict';observable=6})() } catch(e){log.push(e.name)}
        delete globalThis.observable;
        log.push(typeof observable);
        Infinity=42; NaN=123; undefined=9;
        log.push(Infinity,Number.isNaN(NaN),undefined===void 0);
        log.join(",")
    "#);
    assert_eq!(r,"read,2,3,4,7,8,TypeError,undefined,Infinity,true,true");
}

#[test]
fn bound_functions_observe_prototype_own_length_then_name() {
    let mut rt = runtime();
    let r = run(&mut rt, r#"
        function source(a,b){}
        const parent={get length(){throw 1}};
        delete source.length;
        Object.setPrototypeOf(source,parent);
        const log=[];
        const proxy=new Proxy(source,{
            getPrototypeOf(o){log.push('proto');return Reflect.getPrototypeOf(o)},
            getOwnPropertyDescriptor(o,k){log.push('own '+k);return Reflect.getOwnPropertyDescriptor(o,k)},
            get(o,k){log.push('get '+k);return Reflect.get(o,k)}
        });
        const bound=Function.prototype.bind.call(proxy,null,0);
        log.push(bound.length,Object.getPrototypeOf(bound)===parent);
        log.join(',')
    "#);
    assert_eq!(r,"proto,own length,get name,0,true");
}

#[test]
fn a_conflicting_classic_script_fails_before_side_effects() {
    let mut rt = runtime();
    run(&mut rt,"var touched=0; let existing=1;");
    for src in ["touched++;let undefined", "touched++;class existing{}", "touched++;var existing"] {
        assert!(rt.eval_script(src).unwrap_err().contains("SyntaxError"));
    }
    assert_eq!(run(&mut rt,"touched + ',' + existing"),"0,1");
}

#[test]
fn json_preserves_precise_tokens_and_invalidates_changed_sources() {
    let mut rt=runtime();
    let r=run(&mut rt,r#"
        const log=[];
        const value=JSON.parse('{"n":9007199254740993,"k":-0,"d":1e1}',function(k,v,ctx){
            if(k==='n') {this.k=0;return BigInt(ctx.source)}
            log.push(k+':'+(ctx.source??'?'));return v
        });
        const text=JSON.stringify(value,(k,v)=>typeof v==='bigint'?JSON.rawJSON(v):v);
        [text,log.join(','),JSON.isRawJSON({rawJSON:'1'}),JSON.isRawJSON(JSON.rawJSON('true'))].join('|')
    "#);
    assert_eq!(r,r#"{"n":9007199254740993,"k":0,"d":10}|k:?,d:1e1,:?|false|true"#);
    let r=run(&mut rt,r#"
        const input='"\udc00"';
        const raw=JSON.rawJSON(input);
        let failures=0;
        for(const s of ['','{}','[1]','1 ','1,2','false\n','"a"x']) {
            try {JSON.rawJSON(s)} catch(e) {if (e instanceof SyntaxError)failures++}
        }
        const round=JSON.parse(input,(_,v,ctx)=>ctx.source===input&&v.charCodeAt(0)===0xdc00);
        [JSON.stringify(raw)===input,round,failures,Object.isFrozen(raw)].join()
    "#);
    assert_eq!(r,"true,true,7,true")
}
