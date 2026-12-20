//! ECMAScript class element definition, receiver and private-name regressions.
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
fn run(rt: &mut JsRuntime, src: &str) -> String {
    let v = rt.eval_script(src).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&v)
}

#[test]
fn private_elements_are_lexical_hidden_and_survive_collection() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        const Factory=class {
            #secret={x:3};
            read(){return this.#secret.x;}
            #next(v){this.#secret.x+=v;}
            set #value(k){this.#next(k-this.#secret.x);}
            get #value(){return this.read();}
            step(v){this.#value+=v;return this.#value;}
            static contains(o){return #secret in o;}
        };
        const x=new Factory();
        x['#secret']=42;
        Object.freeze(x);
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        [x.read(),x.step(4),Reflect.ownKeys(x).join(),x['#secret'],Factory.contains(x),Factory.contains({'#secret':0}),
        Factory.contains(new Proxy(x,{}))].join();
    "#
        ),
        "3,7,#secret,42,true,false,false"
    );
}
#[test]
fn computed_keys_run_once_before_initializers_in_source_order() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let log=[];
        function key(n){log.push(n);return n}
        class C {
            [key('i')]=key('I');
            static [key('s')]=key('S');
            [key('m')](){}
            static{log.push(this.s+C.t)}
            static t=key('T');
            [key('j')]=key('J');
            constructor(v=key('param')){log.push('body')}
        }
        new C();new C(2);log.join();
    "#
        ),
        "i,s,m,j,S,Sundefined,T,I,J,param,body,I,J,body"
    );
}
#[test]
fn super_resolves_the_live_home_prototype_with_the_actual_receiver() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        class A{
            get x(){return this.v;}
            set x(n){this.v=n;}
            m(){return this.v;}
            static m(){return this.v*2;}
        }
        class B extends A{
            static v=5;
            v=3;
            static n(){return super.m();}
            n(){super['x']++;return [super.x,super['m'](),()=>super.x];}
        }
        const b=new B(), [x,y,read]=b.n();
        const a={v:11,read(){return super.x;}};
        Object.setPrototypeOf(a,A.prototype);
        Object.setPrototypeOf(B.prototype,{get x(){return this.v+10}});
        [x,y,b.v,read(),B.n(),a.read(),a.read.call(b)].join()
    "#
        ),
        "4,4,4,14,10,11,4"
    );
}
#[test]
fn private_syntax_errors_are_early_and_scoped() {
    let mut rt = runtime();
    for text in [
        "function f(o){return o.#x}",
        "class C { #x; static #x; }",
        "class C { #constructor(){} }",
        "class C { static prototype(){} }",
        "class C {get #x(){} static set #x(n){} }",
        "class C {x=arguments;}",
        "class C { static {return;} }",
        "class C {#x; y=super.#x;}",
        "class C { get x(s){} }",
        "class C {set x(...rest){} }",
        "class C { foo=1 bar=2 }",
        "class C {#x; m(){return delete this.#x} }",
        "class C { #x; static { () => super(); }}",
        "class C {#z; } class D{f(c){return c.#z}}",
    ] {
        assert!(rt.eval_script(text).is_err(), "{text}");
    }
}

#[test]
fn each_evaluation_has_new_private_names_and_proxies_cannot_supply_them() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        function make(n){
            return class{
                #code=n;
                static id(o){return o?.#code}
                static test(o){return #code in o}
                static change(o,k){o.#code=k}
            }
        }
        const One=make(16),Two=make(23),a=new One(),b=new Two();
        let failed=0,traps=0;
        const p=new Proxy(a,{has(){traps++;return true},get(){traps++;return 1}});
        for (let fn of [()=>One.id(p),()=>One.change(b,5),()=>Two.id(a),()=>One.test(1)]){
            try{fn()}catch(e){if(e instanceof TypeError)failed++}
        }
        [One.id(a),Two.id(b),One.test(b),One.test(p),One.id(null),failed,traps].join()
    "#
        ),
        "16,23,false,false,,4,0"
    );
}

#[test]
fn instance_methods_installed_before_fields_and_static_previous_elements() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
      class Base{
        static flag=#m in Base;
        static answer=this.#m();
        static #m(){return 12;}
        name=this.#report();
        #report(){return (#later in this)+'/'+(#report in this)}
        #later;
        run(){return this.#report()}
        static test(){return #m in this}
      }
      class Child extends Base{#later=1;}
      const c=new Child();
      [Base.flag,Child.answer,Base.test(),Child.test(),c.name,c.run()].join()
    "#
        ),
        "true,12,true,false,false/true,true/true"
    );
}

#[test]
fn nested_classes_and_direct_eval_resolve_the_nearest_private_scope() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        class A {
            #n=4;
            make(){
                let outer=this;
                return class B{
                   read(){return eval("outer.#n")}
                   #own=3;
                   add(){return this.#own+outer.#n}
                };
            }
            different(){
                return new class {
                    #n=7;
                    read(){return this.#n}
                }();
            }
            static staticReader=(obj)=>obj.#n;
        }
        const a=new A(),T=a.make(),b=new T(),c=a.different();
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let status='';
        try{eval('a.#n')}catch(e){status=e.name}
        [b.read(),b.add(),c.read(),A.staticReader(a),status].join()
    "#
        ),
        "4,7,7,4,SyntaxError"
    );
}

#[test]
fn private_fields_cannot_be_stamped_on_a_nonextensible_returned_object() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        class Parent{constructor(o){return o}}
        class Child extends Parent{#count=1;static next(o){return o.#count++}}
        let o=Object.preventExtensions({}),stamp,again,read,dup;
        try{new Child(o)}catch(err){stamp=err.name}
        try{new Child(o)}catch(err){again=err.name}
        try{Child.next(o)}catch(err){read=err.name}
        let x={};
        new Child(x);
        try{new Child(x)}catch(err){dup=err.name}
        [Child.next(x),stamp,again,read,dup,Reflect.ownKeys(o).length,Reflect.ownKeys(x).length].join()
    "#
        ),
        "1,TypeError,TypeError,TypeError,TypeError,0,0"
    );
}

#[test]
fn methods_and_static_blocks_keep_their_respective_home_objects() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        class A{static get v(){return this.q} get v(){return this.q+1}}
        class B extends A{
            static q=1;
            static fromField=super.v;
            static { this.read=()=>super.v; this.target=new.target;}
            q=4;
            v1=super.v;
            get target(){return (()=>new.target)();}
            v2=()=>super.v;
            v3(){return eval("super.v");}
        }
        class C{static get v(){return this.q+10}}
        let b=new B();
        Object.setPrototypeOf(B,C);
        [B.fromField,B.read(),b.v1,b.v2(),b.v3(),typeof b.target,typeof B.target].join()
    "#
        ),
        "1,11,5,5,5,undefined,undefined"
    );
}

#[test]
fn named_class_is_uninitialized_in_its_heritage_and_computed_names() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const Outer=class{};
        let caught=0;
        try{(class Outer extends Outer {})}catch(e){caught+=e instanceof ReferenceError}
        try{(class Outer { [Outer](){} })}catch(e){caught+=e instanceof ReferenceError}
        let C=class Name{static copy=Name};
        [caught,C.copy===C].join()
    "#
        ),
        "2,true"
    );
}

#[test]
fn parameter_initializers_have_distinct_bindings_from_class_method_vars() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let found=0;
        let text="outer",early,late;
        class C{
            fail(v=v){}
            fail2(x=y,y=2){}
            read(p,probe=()=>text){
                early=probe;
                var text="inner",p;
                late=()=>text;
                return p;
            }
        }
        const c=new C();
        for(let name of ["fail","fail2"]){
            try{c[name]()}catch(e){found+=e instanceof ReferenceError}
        }
        [c.read(7),early(),late(),found].join()
    "#
        ),
        "7,outer,inner,2"
    );
}
#[test]
fn auto_accessors_use_private_storage_and_generated_accessors() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        class C{
            accessor text='ok';
            static accessor n=1;
            accessor #count=2;
            read(){return this.#count++}
        }
        const c=new C();
        const d=Object.getOwnPropertyDescriptor(C.prototype,"text");
        let failed=false;
        try{d.get.call({})}catch(e){failed=e instanceof TypeError}
        c.text+="!";
        [c.text,c.read(),c.read(),++C.n,failed,d.get.name,d.set.length,Object.keys(c).length].join()
    "#
        ),
        "ok!,2,3,2,true,get text,1,0"
    );
}
#[test]
fn generator_yields_during_class_key_evaluation_and_preserves_home() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
      function* build(){
        class A{get prop(){return this.x}}
        class B extends A{
            [yield "name"]=3;
            [yield](){return super.prop;}
        }
        return B;
      }
      let iter=build(),first=iter.next().value;
      iter.next("x");
      const Klass=iter.next("read").value;
      [first,new Klass().read()].join()
    "#
        ),
        "name,3"
    );
}

#[test]
fn decorators_evaluate_once_and_apply_in_reverse_with_receiver() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            const log = [];
            const ns = {
                get replace() {
                    log.push("read");
                    return function (C, ctx) {
                        log.push(this===ns, ctx.kind, ctx.name);
                        ctx.addInitializer(function(){log.push("class-init", this.ready)});
                        return class extends C { answer(){return 42} };
                    };
                }
            };
            function outer(x) {
                log.push("factory",x);
                return C => { log.push("outer", new C().answer()); };
            }
            const Result = @outer(1) @ns.replace class {
                static ready = 7;
                static { log.push("static",this.ready) }
            };
            log.push(new Result().answer());
            log.join()
        "#),
        "factory,1,read,true,class,Result,outer,42,static,7,class-init,7,42"
    );
    assert_eq!(
        run(&mut rt, "function identity(c) {return c} @identity class Named {} Named.toString()"),
        "@identity class Named {}"
    );
}

#[test]
fn decorators_order_keys_methods_fields_and_extra_initializers() {
    let mut rt = runtime();
    run(&mut rt, r#"
        const log = [];
        function mark(s) {
            log.push('eval'+s);
            return (value,c) => {
                log.push('apply'+s, c.static);
                c.addInitializer(function(){log.push('extra'+s)});
                if(c.kind==='field') {
                    if(value!==undefined) throw new Error('field input');
                    return function(n){log.push('init'+s); return n+s};
                }
                return function(...args){ return value.apply(this,args)*2 };
            };
        }
        function key(){log.push('key');return 'm'}
        class C {
            @mark('a') @mark('b') f='x';
            @mark('i') [key()](x){return this.n + x}
            @mark('s') static n=2;
            @mark('t') static twice(x){return x;}
            n=3;
            constructor(){log.push('body')}
        }
    "#);
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, r#"
            const c = new C();
            log.push(c.f,c.m(4),C.n,C.twice(4));
            log.join()
        "#),
        "evala,evalb,evali,key,evals,evalt,applyt,true,applyi,false,applys,true,applyb,false,applya,false,extrat,inits,extras,extrai,inita,initb,extrab,extraa,body,xab,14,2s,8"
    );
}

#[test]
fn decorated_accessors_and_private_access_keep_the_original_brand() {
    let mut rt = runtime();
    run(&mut rt, r#"
        let field, method, pub;
        const sym = Symbol("method");
        function capture(v,c) {
            if(c.name==='#x' && c.private) field=c.access;
            if(c.name==='#read' && c.private) method=c.access;
            if(c.name===sym && !c.private) pub=c.access;
        }
        function wrap({get,set}, c) {
            if(c.kind!=='accessor') throw new Error(c.kind);
            return {
                init(x) {return x+1},
                get() {return get.call(this)*2},
                set(x) {set.call(this,x+3)}
            }
        }
        class Box {
            @capture #x=1;
            @capture #read(){return this.#x}
            @capture [sym]() {return 4}
            @wrap accessor amount = 5;
        }
    "#);
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, r#"
            const b = new Box(), first=b.amount;
            b.amount=8; field.set(b,9);
            let wrong;
            try {field.get({'#x':8})} catch(e){wrong=e.name}
            [first,b.amount,field.has(b),field.has({}),field.get(b),method.get(b).call(b),
             typeof method.set,pub.has(b),pub.get(b)===b[sym],wrong].join()
        "#),
        "12,22,true,false,9,9,undefined,true,true,TypeError"
    );
}

#[test]
fn getter_setter_decorators_accept_only_their_own_access_operation() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            let read, write;
            function change(f,c) {
                if(c.kind==='getter') {
                    read=c.access;
                    return function(){return f.call(this)+1}
                }
                write=c.access;
                return function(n){f.call(this,n*3)}
            }
            class B {
                @change get value(){return this.n}
                @change set value(x){this.n=x}
            }
            const b = new B();
            write.set(b,4);
            [read.get(b),typeof read.set,typeof write.get].join()
        "#),
        "13,undefined,undefined"
    );
}

#[test]
fn decorator_access_requires_an_object_even_for_a_public_property() {
    // TC39 CreateDecoratorAccessObject checks the receiver before it
    // selects an ordinary property key or a private name.
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            let access;
            function capture(_, c) { access = c.access; }
            class C { @capture length; }
            let rejected = 0;
            for (const fn of [access.get, access.set, access.has]) {
                for (const value of ["abc", 1, null, undefined]) {
                    try { fn(value, 5) } catch(e) {
                        if (e instanceof TypeError) rejected++;
                    }
                }
            }
            const obj = {};
            access.set(obj, 7);
            [access.get(new String("abc")), access.has(obj), access.get(obj), rejected].join()
        "#),
        "3,true,7,12"
    );
}

#[test]
fn invalid_decorators_fail_early_and_initializer_capability_expires() {
    for source in [
        "@d let x", "@d class {}", "@d function f(){}", "@d()() class C{}",
        "@d?.x class C{}", "@d[x] class C{}", "class C{@d constructor(){}}",
        "class C{@d static {}}", "class C{@d;}", "class C{static @d x;}",
        "@C.#unknown class D{}", "'use strict'; @yield class C{}",
        "async function f(){@await class C{}}", "class C{ @x get y(a){} }",
    ] {
        assert!(ferrum_js::parser::parse_script(source).is_err(), "{source}");
    }
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            let late, abrupt;
            function bad(v,c) {late=c.addInitializer;return 123}
            function fail(v,c) {abrupt=c.addInitializer;throw new RangeError()}
            function wrong(f,c){c.addInitializer(1)}
            function error(fn){try{fn()}catch(e){return e.name}}
            [error(()=>{ @bad class C{} }),error(()=>late(()=>{})),
             error(()=>{class C{@fail x}}),error(()=>abrupt(()=>{})),
             error(()=>{class C{@wrong m(){}}}),error(()=>{class C{@bad x}}),
             error(()=>{class C{@bad accessor x}}),error(()=>{ @missing class C{} })].join()
        "#),
        "TypeError,TypeError,RangeError,TypeError,TypeError,TypeError,TypeError,ReferenceError"
    );
}

#[test]
fn decorator_evaluation_keeps_receiver_across_generator_suspension() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            let seen = [];
            const ns = { f(v,c){seen.push(this===ns, c.name)} };
            function* make(){
                @ns.f class C {
                    @(yield 'decorator') [yield 'key'](){}
                }
                return C;
            }
            let it=make(), a=it.next().value;
            let b=it.next((v,c)=>{seen.push(c.name)}).value;
            it.next('method');
            [a,b,...seen].join()
        "#),
        "decorator,key,method,true,C"
    );
}

#[test]
fn replacement_class_has_the_static_private_brand_before_initialization() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            let during, initialized;
            function replace(C, ctx) {
                during = C.check();
                ctx.addInitializer(function(){ initialized = this; });
                return class extends C {};
            }
            @replace class C {
                static #read(){return 1}
                static check(){return this.#read()}
                static #value = this.#read();
                static get #doubled(){return this.#value * 2}
                static value = this.#doubled;
                static { this.total = this.#value + this.value; }
            }
            [during, C.check(), C.value, C.total, initialized===C, Object.hasOwn(C,'total')].join()
        "#),
        "1,1,2,3,true,true"
    );
}

#[test]
fn generator_decorator_captures_with_binding_and_receiver_before_yield() {
    let mut rt = runtime();
    assert_eq!(
        run(&mut rt, r#"
            let make, reads = 0, seen = [];
            const ns = {
                tag: 'scope',
                get decorate() {
                    reads++;
                    return function(v,c) {seen.push(this.tag, c.name)}
                }
            };
            with (ns) {
                make = function* () {
                    @decorate class C { @decorate [yield "key"]() {} }
                    return C;
                }
            }
            const it=make(), first=it.next().value;
            delete ns.decorate;
            it.next('method');
            [first,reads,...seen].join()
        "#),
        "key,2,scope,method,scope,C"
    );
}

#[test]
fn element_decorators_close_over_the_class_across_suspension_and_gc() {
    let mut rt = runtime();
    run(&mut rt, r#"
        const C = 'outer';
        function* make() {
            return class C {
                #field = 40;
                @((v, ctx) => function(){ return [C===this.constructor, this.#field + 2]; })
                [yield 'method']() {}
            };
        }
        const it = make();
        it.next();
    "#);
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, r#"
            const Built = it.next('read').value;
            const result = new Built().read();
            [C,...result].join()
        "#),
        "outer,true,42"
    );
    assert_eq!(
        run(&mut rt, r#"
            function* invalid() {
                return class C { @(C) [yield 0](){} };
            }
            try { invalid().next(); "no error" } catch(e) { e.name }
        "#),
        "ReferenceError"
    );
}

#[test]
fn decorators_can_precede_or_follow_a_module_export() {
    for source in [
        "@d export class C {}", "export @d class C {}", "@d export default class {}",
        "export default @d class C {}", "export default @d class {}",
    ] {
        let mut rt = runtime();
        rt.set_conformance_modules(Default::default());
        let code = format!("function d(v,c){{globalThis.called=c.kind}} {source}");
        let id = rt.link_conformance_module(&code).unwrap();
        assert!(rt.poll_conformance_module(id).unwrap());
        assert_eq!(run(&mut rt, "called"), "class", "{source}");
    }
    for source in ["@d export @e class C {}", "@d export default @e class {}", "@d export let x=1"] {
        assert!(JsRuntime::parse_conformance_module(source).is_err(), "{source}");
    }
}
