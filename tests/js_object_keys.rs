//! Property enumeration and array callbacks must observe live descriptors.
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

fn eval(rt: &mut JsRuntime, script: &str) -> String {
    let value = rt.eval_script(script).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&value)
}

fn run(script: &str) -> String {
    eval(&mut runtime(), script)
}

#[test]
fn object_shorthand_requires_an_identifier_and_modifiers_require_a_method() {
    use ferrum_js::parser::parse_script;
    for source in [
        "({0})",
        "({1n})",
        "({'name'})",
        "({true})",
        "({this})",
        "'use strict'; ({private})",
        "'use strict'; ({let})",
        "'use strict'; ({yield})",
        "class C {static {({await})}}",
        "function* f(){return {yield}}",
        "async function f(){return {await}}",
        "({async async})",
        "({* field})",
        "({async field:1})",
        "({get value:3})",
        "({set *value(x){}})",
        "({async get value(){}})",
    ] {
        assert!(parse_script(source).is_err(), "accepted {source}");
    }
    for source in [
        "({0:'zero', 1n:1, 'name':'n', true:1, this:2})",
        "'use strict'; ({private:0,let:1,yield:2,static:3})",
        "'use strict'; function f(){return {arguments,eval}}",
        "var get,set,async; ({get=1, set=2, async=3}={})",
        "({get(){},set(){},async(){},*iterator(){},async *items(){}})",
        "({async get(){},async set(){},async async(){}})",
        "class C {static {({await:3})}}",
    ] {
        assert!(parse_script(source).is_ok(), "rejected {source}");
    }
}

#[test]
fn shorthand_methods_and_accessors_keep_names_and_home_objects() {
    assert_eq!(
        run(r#"
        const parent={title(){return this.value+1}};
        function make(n) {
            return {__proto__:parent, value:n, get count(){return this.value},
                set count(v){this.value=v}, title(){return super.title()+1},
                *items(){yield this.value}, async get(){return this.value},
                async(){return this.count}, get(){return 4}, set(){return 5}}
        }
        let out;
        for (let i=0;i<8;++i) out=make(i);
        out.count=11;
        const d = Object.getOwnPropertyDescriptor(out,"count");
        [out.title(),out.items().next().value, out.async(),out.get(),out.set(),
         out.title.name,d.get.name,d.set.name,Object.keys(out)].join('|')
    "#),
        "13|11|11|4|5|title|get count|set count|value,count,title,items,get,async,set"
    );
}

#[test]
fn member_hints_validate_live_keys_and_descriptors_across_shape_changes() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const plain = {a:0, field:11}, extended = {...plain, more:true};
        const record = {a:1, field:22, other:33};
        Object.defineProperty(record,"metadata",{value:7});
        function read(o) { return o.field }
        for(let i=0;i<20;i++) read(i%2?record:extended);
        const values=[read(plain),read(record)];
        delete record.field;
        values.push(read(record)===undefined);
        Object.setPrototypeOf(record,{get field(){return this.other+1}});
        values.push(read(record));
        Object.defineProperty(record,'field',{value:44,configurable:true});
        values.push(read(record));
        Object.defineProperty(record,'field',{get(){return this.a+55}});
        values.push(read(record));
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        const proxy = new Proxy(plain,{get(t,k){return 66}});
        values.push(read(proxy),read(extended),read(record));
        values.join()
    "#
        ),
        "11,22,true,34,44,56,66,11,56"
    );
}

#[test]
fn repeated_static_literals_evaluate_fresh_values_in_order_after_gc_and_reentry() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        let calls = [], saved;
        function note(n) {
            calls.push(n);
            if (n < 0) throw n;
            return n
        }
        function make(i) {
            return {id:note(i), child:i===3?make(4):null, value:note(i+1),
                    anUnusuallyLongMetadataFieldName:() => i, render:function() {return this.id}}
        }
        for(let i=0;i<12;++i) saved=make(i);
        saved.extra = true;
        Object.defineProperty(saved, 'value', {get(){return 77}});
        calls.length = 0;
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        try {make(-1)} catch (e) {calls.push('caught')}
        const item = make(3);
        [calls.join(), saved.id, saved.value, item.id, item.value, item.child.value,
         item.extra === undefined, item.render.name, item.render(),
         item.anUnusuallyLongMetadataFieldName(), saved.anUnusuallyLongMetadataFieldName()].join('|')
    "#
        ),
        "-1,caught,3,4,5,4|11|77|3|4|5|true|render|3|3|11"
    );
}

#[test]
fn a_reused_literal_location_validates_every_key_before_evaluating_fields() {
    use ferrum_js::JsVal;
    use ferrum_js::ast::{JsExpr, MethodKind, PropDef, PropKey};
    let mut rt = runtime();
    let field = |key: &str, value| PropDef::KeyVal {
        key: PropKey::Static(key.into()),
        val: JsExpr::Number(value),
        kind: MethodKind::Method,
    };
    let mut expression = JsExpr::Object(vec![field("a", 1.), field("b", 2.)]);
    for i in 0..8 {
        if i == 4
            && let JsExpr::Object(fields) = &mut expression
        {
            fields[1] = field("c", 3.);
        }
        let value = rt
            .eval_expr(&expression, rt.global_env, &JsVal::Undefined)
            .unwrap();
        rt.set_global("row", value);
        assert_eq!(
            eval(&mut rt, "[...Object.keys(row),row.b,row.c].join()"),
            if i < 4 { "a,b,2," } else { "a,c,,3" }
        );
        rt.collect_garbage();
    }
}

#[test]
fn cached_literal_constants_still_consume_their_evaluation_steps() {
    use ferrum_js::JsVal;
    let mut rt = runtime();
    let expression = ferrum_js::parser::parse_single_expr(
        "({ label:'row', visible:true, offset:42, parent:null })",
    )
    .unwrap();
    for _ in 0..4 {
        rt.step_budget = 11;
        let value = rt
            .eval_expr(&expression, rt.global_env, &JsVal::Undefined)
            .unwrap();
        assert!(matches!(value, JsVal::Object(_)));
        assert_eq!(rt.step_budget, 6);
    }
    rt.step_budget = 4;
    assert!(
        rt.eval_expr(&expression, rt.global_env, &JsVal::Undefined)
            .is_err()
    );
}

#[test]
fn parenthesized_sequence_wrappers_preserve_budget_while_commas_still_charge() {
    use ferrum_js::JsVal;
    use ferrum_js::ast::JsExpr;

    let mut rt = runtime();
    let measure_expr = |rt: &mut ferrum_js::JsRuntime, expr: &JsExpr| -> usize {
        rt.step_budget = 100;
        rt.eval_expr(expr, rt.global_env, &JsVal::Undefined)
            .unwrap();
        100 - rt.step_budget
    };

    let bare_obj = ferrum_js::parser::parse_single_expr("{ a: 1, b: 2 }").unwrap();
    let paren_obj = ferrum_js::parser::parse_single_expr("({ a: 1, b: 2 })").unwrap();
    let multi_paren_obj = ferrum_js::parser::parse_single_expr("((({ a: 1, b: 2 })))").unwrap();
    assert_eq!(measure_expr(&mut rt, &bare_obj), 3);
    assert_eq!(measure_expr(&mut rt, &paren_obj), 3);
    assert_eq!(measure_expr(&mut rt, &multi_paren_obj), 3);

    let bare_arr = ferrum_js::parser::parse_single_expr("[1, 2]").unwrap();
    let paren_arr = ferrum_js::parser::parse_single_expr("([1, 2])").unwrap();
    assert_eq!(
        measure_expr(&mut rt, &bare_arr),
        measure_expr(&mut rt, &paren_arr)
    );

    // Multi-element comma sequences still charge their own budget step plus each operand.
    let comma = ferrum_js::parser::parse_single_expr("(1, 2)").unwrap();
    assert_eq!(measure_expr(&mut rt, &comma), 3);
    rt.step_budget = 2;
    assert!(rt.eval_expr(&comma, rt.global_env, &JsVal::Undefined).is_err());

    // Empty and manually nested Sequence AST nodes still charge budget steps.
    let empty_seq = JsExpr::Sequence(Vec::new());
    assert_eq!(measure_expr(&mut rt, &empty_seq), 1);
    rt.step_budget = 0;
    assert!(
        rt.eval_expr(&empty_seq, rt.global_env, &JsVal::Undefined)
            .is_err()
    );
    let nested_seq = JsExpr::Sequence(vec![JsExpr::Sequence(vec![JsExpr::Number(7.0)])]);
    assert_eq!(measure_expr(&mut rt, &nested_seq), 2);

    // Strict-mode tail-return path (`return_expr`) matches `eval_expr` for paren wrappers and commas.
    rt.eval_script(
        r#"
        "use strict";
        function bare() { return { a: 1, b: 2 }; }
        function paren() { return ({ a: 1, b: 2 }); }
        function multi() { return ((({ a: 1, b: 2 }))); }
        function commaObj() { return (1, ({ a: 1, b: 2 })); }
        function justStr() { return "b"; }
        function commaStr() { return ("a", "b"); }
    "#,
    )
    .unwrap();
    let measure_call = |rt: &mut ferrum_js::JsRuntime, src: &str| -> usize {
        let expr = ferrum_js::parser::parse_single_expr(src).unwrap();
        rt.step_budget = 100;
        rt.eval_expr(&expr, rt.global_env, &JsVal::Undefined)
            .unwrap();
        100 - rt.step_budget
    };
    let bare_ret = measure_call(&mut rt, "bare()");
    assert_eq!(measure_call(&mut rt, "paren()"), bare_ret);
    assert_eq!(measure_call(&mut rt, "multi()"), bare_ret);
    assert_eq!(measure_call(&mut rt, "commaObj()"), bare_ret + 2);
    assert_eq!(
        measure_call(&mut rt, "commaStr()"),
        measure_call(&mut rt, "justStr()") + 2
    );

    // Parenthesized nested destructuring patterns remain rejected as SyntaxError.
    assert!(
        rt.eval_script("var a, b; ({ a: ({ b }) } = { a: { b: 42 } });")
            .is_err()
    );
    assert!(rt.eval_script("var a; [(a = 5)] = [1];").is_err());
}

#[test]
fn spreading_observes_getters_that_remove_or_expose_later_properties() {
    assert_eq!(
        run(r#"
        const sym = Symbol('key'), seen = [];
        function source(){
            const o = {__proto__: {removed: 99}, keep: 8,
                get first(){
                    seen.push('get');
                    delete this.removed;
                    Object.defineProperty(this, 'hidden', {enumerable:true});
                    return 1;
                },
                removed: 2, [sym]: 4};
            Object.defineProperty(o, 'hidden', {value:3,configurable:true});
            return o;
        }
        const copy = {...source()};
        const {keep,...rest} = source();
        [Object.keys(copy),Object.keys(rest), copy.first, rest.hidden,copy[sym],rest[sym],
         Object.hasOwn(copy,'removed'),Object.hasOwn(rest,'removed'),seen].join('|')
    "#),
        "keep,first,hidden|first,hidden|1|3|4|4|false|false|get,get"
    );
}

#[test]
fn copy_data_properties_interleaves_proxy_traps_and_stops_at_the_first_exception() {
    assert_eq!(
        run(r#"
        let trace=[], fail=true, tail=0;
        const src=new Proxy({a:1,b:2,c:3},{
            ownKeys(){trace.push("keys");return ["a","b","c"]},
            getOwnPropertyDescriptor(o,k){trace.push("own-"+k);return Object.getOwnPropertyDescriptor(o,k)},
            get(o,k){trace.push("get-"+k);if(k==="b" && fail) throw 31;return o[k]}
        });
        try {const out={...src,tail:++tail}} catch(e){trace.push(e)}
        fail=false;
        function* pick() { const {[yield "skip"]:omit,...rest}=src;return rest }
        const it=pick();
        it.next();
        const rest=it.next("a").value;
        [trace.join(),tail, Object.keys(rest)].join('|')
    "#),
        "keys,own-a,get-a,own-b,get-b,31,get-a,keys,own-b,get-b,own-c,get-c|0|b,c"
    );
}

#[test]
fn spread_creates_ordinary_writable_data_and_never_invokes_target_setters() {
    assert_eq!(
        run(r#"
        const s=Symbol('s'), proto={}, source={a:1,[s]:2,['__proto__']:3,b:4};
        Object.defineProperty(source,'cache',{value:17});
        Object.freeze(source);
        let calls=0;
        for(let i=0;i<15;i++){
            const target={__proto__:proto, set a(v){calls++}, ...source};
            if (Object.getPrototypeOf(target)!==proto || target.__proto__!==3)throw 1;
            if(target.a!==1||target[s]!==2)throw 2;
        }
        const fresh={...source};
        fresh.a=8;delete fresh.b;
        const d=Object.getOwnPropertyDescriptor(fresh,'a');
        [calls,Object.getPrototypeOf(fresh)===Object.prototype,
         Object.keys(fresh),Object.hasOwn(fresh,'cache'),fresh.a,source.a,
         d.writable,d.configurable,d.enumerable,fresh[s]].join('|')
    "#),
        "0|true|a,__proto__|false|8|1|true|true|true|2"
    );
}

#[test]
fn names_are_fresh_ordered_snapshots_of_the_original_utf16_keys() {
    assert_eq!(
        run(r#"
            let calls = 0;
            const long = 'a property name that does not fit inline';
            const obj = {z:1, [long]:2, get a() { ++calls; return 3 }};
            Object.defineProperty(obj, 'hidden', {value:4});
            obj[Symbol('s')] = 5;
            obj['@@user'] = 6;
            obj['\0u12'] = 7;
            obj['\ud800'] = 8;
            const snapshot = Object.getOwnPropertyNames(obj);
            snapshot[1] += ' extended';
            const keys = Object.keys(obj), again = Object.getOwnPropertyNames(obj);
            const out = [snapshot !== again, again.length, keys.length,
                         again[1] === long, again[3], again[4], keys[4] === '\0u12',
                         keys[5].charCodeAt(0), calls];
            delete obj.z;
            obj.z = 9;
            const reordered = Object.keys(obj);
            out.push(reordered[0] === long, reordered[1], reordered[5], snapshot[0]);
            out.join('|')
        "#),
        "true|7|6|true|hidden|@@user|true|55296|0|true|a|z|z"
    );
}

#[test]
fn indices_holes_and_proxy_traps_keep_their_distinct_ordering_rules() {
    assert_eq!(
        run(r#"
            const obj = {z:1, 10:2, '01':3, '4294967295':4, 2:5, '-0':6};
            const items = [1, 2, 3];
            const log = [Object.keys(obj), Object.getOwnPropertyNames(items)];
            delete items[1];
            items.x = 4;
            log.push(Object.getOwnPropertyNames(items), Object.keys(items));
            const proxy = new Proxy({x:1,y:2}, {
                ownKeys(){ log.push('own'); return ['y', 'x'] },
                getOwnPropertyDescriptor(o, k) {
                    log.push(k); return {configurable:true, enumerable:k === 'y'}
                }
            });
            log.push(Object.getOwnPropertyNames(proxy), Object.keys(proxy));
            log.join('|')
        "#),
        "2,10,z,01,4294967295,-0|0,1,2,length|0,2,length,x|0,2,x|own|own|y|x|y,x|y"
    );
}

#[test]
fn filter_observes_redefined_species_and_mutations_after_a_plain_call() {
    assert_eq!(
        run(r#"
            const values = [1, 2, 3, 4];
            const selected = values.filter(x => x < 3);
            const log = [selected.join(',')];
            const descriptor = Object.getOwnPropertyDescriptor(Array, Symbol.species);
            function Result(n) { log.push('new-' + n) }
            Object.defineProperty(Array, Symbol.species, {configurable:true,
                get(){ log.push('species'); return Result }
            });
            const out = values.filter((v, i, a) => {
                if (i === 0) {
                    delete a[1];
                    a[2] = 30;
                    a.push(50);
                }
                return v > 1;
            });
            Object.defineProperty(Array, Symbol.species, descriptor);
            log.push(out instanceof Result, out[0], out[1], 2 in out);
            const ctor = Object.getOwnPropertyDescriptor(Array.prototype, 'constructor');
            Object.defineProperty(Array.prototype, 'constructor', {configurable:true,
                get(){ log.push('prototype'); return Array }
            });
            values.map(x => x);
            Object.defineProperty(Array.prototype, 'constructor', ctor);
            Object.defineProperty(values, 'constructor', {
                get(){ log.push('own'); return {[Symbol.species]:Result} }
            });
            values.map(x => x);
            log.join('|')
        "#),
        "1,2|species|new-0|true|30|4|false|prototype|own|new-5"
    );
}
