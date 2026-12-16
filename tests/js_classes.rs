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
