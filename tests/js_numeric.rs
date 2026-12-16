//! Numeric conversions must not silently round, even in Web API payloads.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn page() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

fn result(source: &str) -> String {
    let mut rt = page();
    let val = rt.eval_script(source).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&val)
}

#[test]
fn integers_remain_exact_during_evaluation_and_cloning() {
    assert_eq!(
        result(
            r#"
        let a=9_007_199_254_740_993n, b=0xff_ffn, c={n:-1n};
        let values=[typeof a, a > 9007199254740992, Number(a) == a,
                    a == "9007199254740993", b++, ++c.n, b,c.n--,c.n];
        a*=(-3n); a>>=-2n;
        let m=new Map([[a,1],[Number(a),2]]);
        let copy=structuredClone({a,arr:[a,b,3n]});
        values.push(copy.a,copy.arr[1],m.get(BigInt(copy.a.toString())),m.size,
          Object.getPrototypeOf(1n)===BigInt.prototype,
          Object.prototype.toString.call(Object(4n)), BigInt.asIntN(6,47n), BigInt.asUintN(6,-1n),
          (1n<<128n).toString(16),Object(2n)+3n);
        values.join('|')
    "#
        ),
        "bigint|true|false|true|65535|0|65536|0|-1|-108086391056891916|65536|1|2|true|[object BigInt]|-17|63|100000000000000000000000000000000|5"
    );
}

#[test]
fn invalid_operands_do_not_fall_through_to_nan_or_json_null() {
    assert_eq!(
        result(
            r#"
        let errors={};
        for(let f of [
            ()=>+1n,()=>1n>>>1n,()=>1n+1,()=>1n^0,()=>1n-true,
            ()=>Math.max(1n,2),()=>new BigInt(1),()=>BigInt.asUintN(3,4),
            ()=>isFinite(0n),()=>new Date(2n),()=>JSON.stringify({v:3n}),
            ()=>JSON.stringify(Object(1n)),()=>BigInt("-0x80"),()=>1n/0n,()=>2n**-1n,
            ()=>BigInt(1.5),()=>2n**99999999999999999999999999999999999999n
        ]) {
            try{f()}catch(e){errors[e.name]=(errors[e.name]||0)+1}
        }
        BigInt.prototype.toJSON=function(){return this.toString()};
        [errors.TypeError,errors.SyntaxError,errors.RangeError,JSON.stringify([123n])].join('|')
    "#
        ),
        r#"12|1|4|["123"]"#
    );
    for source in [
        "0x_80n", "00n", "1.2n", "1e2n", "123nn", "1n_0", "0x", "1__2",
    ] {
        assert!(page().eval_script(source).is_err(), "{source}");
    }
}

#[test]
fn data_view_endianness_typed_signedness_and_copied_buffers() {
    assert_eq!(
        result(
            r#"
        const raw=new ArrayBuffer(40), view=new DataView(raw,8,24);
        view.setBigInt64(0,-2n,true);
        view.setBigUint64(8,0x0180fffffffffff0n);
        view.setFloat16(16,1.0004882812500002,true);
        const vals=new BigInt64Array(raw,8,2), unsigned=new BigUint64Array(vals);
        const copy=structuredClone({vals,view});
        const ordered=BigInt64Array.from([7n,3n,-2n,1n<<63n],x=>x).sort();
        let wrong=0;
        for(let f of [()=>new BigInt64Array([1]),()=>vals.set(new Float32Array(0)),
          ()=>vals[1]=7,()=>new Uint32Array(vals),()=>new Float16Array([1n]),
          ()=>view.setBigInt64(1,123)]) try{f()}catch(e){if(e instanceof TypeError)wrong++}
        vals.fill(-3n,0,1);
        [view.getBigInt64(0,true),view.getBigUint64(8).toString(16),
            unsigned[0],ordered.join(','),ordered.map(n=>n+1n).filter(n=>n>0n).join(','),
            copy.vals[0],copy.view.buffer===copy.vals.buffer, copy.view.buffer!==raw,
            new Float16Array(raw,24,1)[0],view.getFloat16(16,true),wrong].join('|')
    "#
        ),
        "-3|180fffffffffff0|18446744073709551614|-9223372036854775808,-2,3,7|4,8|-2|true|true|1.0009765625|1.0009765625|6"
    )
}

#[test]
fn exact_sums_cancellation_negative_zero_and_checked_math() {
    assert_eq!(
        result(
            r#"
        let m=Number.MAX_VALUE,q=Number.MIN_VALUE;
        let seen=0; try{Math.min(NaN,{valueOf(){seen++;throw 1}})}catch(e){seen++}
        [Math.sumPrecise([m,m,1,-m,-m]),Math.sumPrecise([m,q,-m])===q,
         Object.is(Math.sumPrecise([]),-0),Object.is(Math.sumPrecise([-0,0]),0),
         Object.is(Math.round(-.5),-0),Math.round(-1.5),Math.round(0.49999999999999994),
         Math.hypot(3,4),Math.hypot(NaN,Infinity),Math.clz32(1),Math.f16round(65520),seen].join('|')
    "#
        ),
        "1|true|true|true|true|-1|0|5|Infinity|31|Infinity|2"
    )
}

#[test]
fn resizable_views_track_the_store_across_gc_and_regrowth() {
    let mut rt = page();
    rt.eval_script(r#"
        var b=new ArrayBuffer(12,{maxByteLength:128});
        var dynamic=new Uint16Array(b,4), fixed=new Uint16Array(b,4,3);
        var tail=dynamic.subarray(1), d=new DataView(b,6,4);
        fixed.set([1,2,3]);
        var copy=structuredClone({dynamic,fixed,tail,d,other:Object(-42n)});
        b.resize(5);
        var before=[dynamic.length,fixed.length,tail.byteOffset,fixed.byteOffset,fixed[0]===undefined];
        before.push(d.byteLength,d.byteOffset);try{d.getInt8(0)}catch(e){before.push(e.name)}
    "#).unwrap();
    rt.collect_garbage();
    let answer=rt.eval_script(r#"
        b.resize(20);copy.dynamic.buffer.resize(32);
        before.concat([b.maxByteLength,dynamic.length,fixed.length,tail.length,fixed.join(),d.byteOffset,
            copy.dynamic.length,copy.fixed.length,copy.tail.length,copy.d.getUint16(0,true),
            copy.other.valueOf()]).join('|')
    "#).unwrap();
    assert_eq!(
        rt.val_to_string(&answer),
        "0|0|0|0|true|0|0|TypeError|128|8|3|7|1,0,0|6|14|3|13|2|-42"
    );
}

#[test]
fn transfers_detach_all_aliases_only_after_successful_capture() {
    assert_eq!(
        result(
            r#"
        let b=new ArrayBuffer(6,{maxByteLength:80});
        let a=new Uint8Array(b),d=new DataView(b);
        a.set([9,8,7]);let errors=[];
        for(let f of [
          ()=>structuredClone(a,{transfer:[b,b]}),
          ()=>structuredClone(()=>0,{transfer:[b]}),
          ()=>b.transfer(81)
        ]) try{f()}catch(e){errors.push(e.name)}
        errors.push(a[1],b.detached);
        let other=structuredClone({a,d},{transfer:[b]});
        errors.push(b.detached,a.length,a.buffer===b,d.buffer===b,other.d.getUint8(1));
        for(let f of [()=>new DataView(b),()=>d.getUint8(0),()=>a.join(),()=>b.transfer(),()=>structuredClone(a)])
            try{f()}catch(e){errors.push(e.name)}
        let next=other.d.buffer.transfer(7),last=next.transferToFixedLength(9);
        errors.concat([other.a.length,next.detached,next.resizable,last.resizable,last.byteLength,
          new Uint8Array(last).join()]).join('|')
    "#
        ),
        "DataCloneError|DataCloneError|RangeError|8|false|true|0|true|true|8|TypeError|TypeError|TypeError|TypeError|DataCloneError|0|true|true|false|9|9,8,7,0,0,0,0,0,0"
    )
}

#[test]
fn conversions_that_resize_during_access_cannot_leave_stale_ranges() {
    assert_eq!(
        result(
            r#"
        const b=new ArrayBuffer(16,{maxByteLength:32});
        let a=new Uint16Array(b,4,4),fixed=new DataView(b,4,6),all=new Uint8Array(b);
        const shrink={valueOf(){b.resize(3);return 1}};
        let log=[];
        for(let f of [
          ()=>fixed.setInt16(0,shrink),()=>fixed.getUint32(shrink),()=>a.copyWithin(shrink,0,1),
          ()=>a.fill(shrink),()=>a.slice(shrink),()=>a.set([1],shrink),
          ()=>{a[0]=shrink},()=>a.set({length:1,0:shrink}),()=>a.map((x,i)=>{b.resize(3);return x}),
          ()=>a.join({toString(){b.resize(3);return "."}})
        ]){
            b.resize(16);a.fill(7);
            try{f();log.push("ok")}catch(e){log.push(e.name)}
            if(b.byteLength!==3)log.push("no shrink");
        }
        b.resize(16);log.push(a.join(),all.length);
        log.join('|')
    "#
        ),
        "TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|ok|ok|ok|ok|0,0,0,0|16"
    )
}

#[test]
fn typed_methods_observe_internal_length_species_and_callbacks() {
    assert_eq!(
        result(
            r#"
        class Samples extends Uint8Array{static get [Symbol.species](){return Float32Array}}
        let a=new Samples([2,4,6]);
        Object.defineProperty(a,'length',{value:50});
        let m=a.map(n=>n/4);
        let q=new BigInt64Array([9n,-5n,7n]);
        [m.constructor.name,m.join(),a.reduce((n,v)=>n+v),a.at(-1),a.findLastIndex(v=>v<5),
          a.with(-2,7).join(),q.toSorted().join(),q.join(),q.includes(9n),q.indexOf(9),q.lastIndexOf(7n),
          new Float16Array([NaN]).includes(NaN)].join('|')
    "#
        ),
        "Float32Array|0.5,1,1.5|12|6|1|2,7,6|-5,7,9|9,-5,7|true|-1|2|true"
    )
}

#[test]
fn indexed_property_descriptors_and_receivers_use_array_buffer_contents() {
    assert_eq!(
        result(
            r#"
        let a=new Uint16Array(3),p=Object.create(a),short=new Uint8Array(0);
        let calls=0;
        for(const k of ["0","4","-0","NaN","3.5"]) Object.defineProperty(Uint16Array.prototype,k,{
           get(){calls++}, set(v){calls++}
        });
        Object.defineProperty(a,"0",{value:65539,enumerable:true,configurable:true,writable:true});
        p[0]=7;p[4]=1;
        [a[0],new Uint8Array(a.buffer)[0],p[0],Object.hasOwn(p,"4"),("3.5" in a),
          a.NaN===undefined,Reflect.set(a,"0",1,short),Reflect.set(a,"4",1,undefined),
          Reflect.defineProperty(a,"0",{writable:false}),
          Reflect.defineProperty(a,"-0",{value:5}),Reflect.deleteProperty(a,"0"),calls].join('|')
    "#
        ),
        "3|3|7|false|false|true|false|true|false|false|false|0"
    )
}

#[test]
fn comparison_sort_preserves_ties_across_runs_and_stops_on_error() {
    assert_eq!(
        result(
            r#"
        let a=[27,23,19,17,12,14,2,0,31,30,18,13,16,8,88];
        let cmp=(a,b)=>(a/10|0)-(b/10|0);
        let ta=new Uint16Array(a),sorted=ta.toSorted(cmp);
        let seen=0;
        try{ta.sort(()=>{if(++seen==3)throw 1;return 1})}catch(e){}
        let b=(ta.join()==a.join());
        let invalid=false;
        try{ta.sort(()=>1n)}catch(e){invalid=e instanceof TypeError}
        [b,invalid,seen,a.sort(cmp).join(),sorted.join()].join('|')
    "#
        ),
        "true|true|3|2,0,8,19,17,12,14,18,13,16,27,23,31,30,88|2,0,8,19,17,12,14,18,13,16,27,23,31,30,88"
    )
}

#[test]
fn block_functions_close_over_each_iteration_even_when_called_early() {
    assert_eq!(
        result(
            r#"
        "use strict";
        let fs=[],copies=[];
        for(let x of [17,29,31]){
            const view=new Uint16Array([x]);
            copies.push(read());
            function read(){return view[0]}
            fs.push(read);
        }
        let data=fs.map(f=>f());
        [copies.join(),data.join(),typeof read].join('|')
    "#
        ),
        "17,29,31|17,29,31|undefined"
    )
}

#[test]
fn immutable_buffers_block_all_views_and_survive_cloning() {
    assert_eq!(
        result(
            r#"
        const old=Uint8Array.of(4,5,6,7),ab=old.buffer.transferToImmutable(),a=new Uint8Array(ab);
        const out=[ab.immutable,old.length,a[1],a.subarray(1).buffer===ab];
        const copy=structuredClone({a,ab});
        out.push(copy.ab===copy.a.buffer,copy.ab.immutable,Reflect.set(a,1,0));
        let hit=0;
        const index={valueOf(){hit++;return 0}};
        for(let op of [()=>a.fill(0),()=>a.set([9],index),()=>new DataView(ab).setInt16(index,0),
                       ()=>a.copyWithin(0,1),()=>a.setFromHex("12"),()=>new TextEncoder().encodeInto("A",a),
                       ()=>crypto.getRandomValues(a),()=>copy.ab.transfer()]){
            try{op()}catch(e){if(e instanceof TypeError)out.push("blocked")}
        }
        out.push(hit,a.join("-"),ab.sliceToImmutable(1,3).byteLength);
        out.join("/")
    "#
        ),
        "true/0/5/true/true/true/false/blocked/blocked/blocked/blocked/blocked/blocked/blocked/blocked/0/4-5-6-7/2"
    );
}

#[test]
fn uint8_codecs_check_partial_chunks_and_typed_view_bounds() {
    assert_eq!(
        result(
            r#"
        const buf=new Uint8Array(7).fill(255), view=buf.subarray(1,6);
        let {read,written}=view.setFromBase64(" Zm9v YmFy");
        let r=[read,written,buf.toHex(),view.toBase64({alphabet:"base64url",omitPadding:true})];
        try{view.setFromBase64("YWJj!!")}catch(e){r.push(e.name)}
        r.push(buf.toHex(),Uint8Array.fromHex("fa00DE").toBase64());
        try{Uint8Array.fromBase64("AB==",{lastChunkHandling:"strict"})}catch(e){r.push(e.name)}
        r.push(Uint8Array.fromBase64("YQ",{lastChunkHandling:"stop-before-partial"}).length);
        r.join("/")
    "#
        ),
        "5/3/ff666f6fffffff/Zm9v__8/SyntaxError/ff616263ffffff/+gDe/SyntaxError/0"
    );
}

#[test]
fn integer_prefixes_rounding_and_number_parsers_agree() {
    assert_eq!(
        result(
            r#"
        [Number("0b1110"),Number("0O23"),Number("0B0"),Number("0x10000000000000000"),
          Number("0X+1"),Number("inf"),Number("\uFEFF12\uFEFF"),Number("\x851"),
          parseFloat("-2e+"),Number.parseFloat("+Infinity!"),Number.parseInt===parseInt,
          Number.parseFloat===parseFloat,parseInt("0x20!",{valueOf(){return 16}})].join("/")
    "#
        ),
        "14/19/0/18446744073709552000/NaN/NaN/12/NaN/-2/Infinity/true/true/32"
    );
}

#[test]
fn hot_numeric_loops_keep_the_last_value_and_global_bindings() {
    assert_eq!(result("for(let i=0;i<500;++i){i**2}"), "249001");
    assert_eq!(result("for(var i=30;i>=0;--i){i++;i--}"), "1");
    assert_eq!(
        result("var n=0,j=0;for(;j<500;j++) n+=j;[j,n,globalThis.j,globalThis.n].join()"),
        "500,124750,500,124750"
    );
    assert_eq!(
        result("let n=0;for(let i=0;i<1000;i++){n++;if(i<0)n--}"),
        "undefined"
    );
    assert_eq!(
        result("let a=1,b=3,t=0;for(let i=0;i<301;i++){t=a;a=b;b=t}[a,b,t].join()"),
        "3,1,1"
    );
}

#[test]
fn string_code_units_are_read_in_hot_loops_without_losing_surrogates() {
    let mut rt = page();
    let code = ferrum_js::parser::parse_script(
        r#"
        function read(text) {
            let sum=0;
            for (let i=0; i<text.length; ++i) sum+=text.charCodeAt(i);
            return sum;
        }
        let text="AЖ\ud83d\ude80\ud800Béx", sum=0;
        for (let i=0; i<2048; i++) sum+=text.charCodeAt(i&7);
        let source='aA09'.repeat(256), bytes=new Uint8Array(source.length);
        for (let i=0; i<source.length; ++i) bytes[i]=source.charCodeAt(i);
        [sum,read(source),read("ёж".repeat(512)), bytes[1000],bytes[1023]].join()
        "#,
    )
    .unwrap();
    let result = rt.eval_parsed(&code, 12_000).unwrap();
    assert_eq!(rt.val_to_string(&result), "43300608,68352,1117696,97,57");
}

#[test]
fn optimized_string_reads_respect_replaced_methods_and_index_coercion() {
    assert_eq!(
        result(
            r#"
            function read(s){let sum=0;for(let i=0;i<s.length;i++)sum+=s.charCodeAt(i);return sum}
            let s="x".repeat(64), first=read(s), calls=0;
            let partial=0, invalid=0, extra=0, count=0;
            for(let i=0; i<64; i++) partial+=s.charCodeAt(i+0.5);
            for(let i=0; i<65; i++){count++;invalid+=s.charCodeAt(i)}
            for(let i=0; i<64; i++) s.charCodeAt(i, extra++);
            String.prototype.charCodeAt=function(i){calls++;return i};
            let replaced=read(s);
            let getters=0;
            Object.defineProperty(String.prototype,'charCodeAt',{get(){getters++;return function(){return 3}}});
            [first,partial,count,Number.isNaN(invalid),extra,replaced,calls,read(s),getters].join()
            "#
        ),
        "7680,7680,65,true,64,2016,64,192,64"
    );
}

#[test]
fn character_loops_commit_only_completed_iterations_and_keep_prior_values() {
    let mut rt = page();
    let program = ferrum_js::parser::parse_script(r#"
        function key(alphabet,n){
            let text='';
            for(let i=0;i<n;i++) text+=alphabet.charAt((i+1)&7);
            return text;
        }
        var out='abcdefghijklmnop', old=out, source="AЖ\ud83d\ude80\ud800Béx";
        for(var i=0;i<1024;i++){ out=out+source[i&7]; }
        let bytes=new Uint16Array(4096);
        for(let i=0;i<bytes.length;i++)bytes[i]=0xd800+(i&2047);
        let converted='';
        for(let i=0;i<bytes.length;i++)converted+=String.fromCharCode(bytes[i]);
        let text=key(source,2048);
        [out===old+source.repeat(128),old,window.out===out,text.length,text.charCodeAt(3),
         converted.length,converted.charCodeAt(4095)].join()
    "#).unwrap();
    let result = rt.eval_parsed(&program, 24_000).unwrap();
    assert_eq!(rt.val_to_string(&result), "true,abcdefghijklmnop,true,2048,55296,4096,57343");
}

#[test]
fn character_loops_bail_out_for_observable_properties_and_changing_lengths() {
    assert_eq!(result(r#"
        function read(src,n) { let s='';for(let i=0;i<n;i++)s+=src.charAt(i);return s; }
        let letters='ABCDEFGHIJKLMNOPQRSTUVWXYZ';
        let first=read(letters,30), boxed='';
        for(let i=0;i<29;i++) boxed+=letters[i];
        let s=''; for(let i=0;s.length<32;i++) s+=letters.charAt(i&7);
        let t='0123456789abcdef'; for(let i=0;i<64;i++)t+=t.charAt(i);
        let count=0, charCalls=0;
        Object.defineProperty(String.prototype,'charAt',{get(){
            count++;return function(i){charCalls++;return i&1?'y':'x'}
        }});
        let replaced=read(letters,70);
        let fromCalls=0, again='';
        String.fromCharCode=function(n){fromCalls++;return '!'};
        for(let i=0;i<70;i++)again+=String.fromCharCode(i);
        [first===letters,boxed===letters+'undefined'.repeat(3),s==='ABCDEFGH'.repeat(4),
         t==='0123456789abcdef'.repeat(5),replaced==='xy'.repeat(35),
         count,charCalls,fromCalls,again.length].join()
    "#), "true,true,true,true,true,70,70,70,70");
    assert_eq!(result(r#"
        let text='', source='A'.repeat(100);for(let i=0;i<100;i++) text+=source.charAt(i)
    "#), "A".repeat(100));
}

#[test]
fn bytecode_compiles_many_iterations_with_bounded_fuel() {
    let mut rt = page();
    let program = ferrum_js::parser::parse_script(
        r#"
        function run(bytes) {
            let s=0;
            for(let i=0,j=11;i<bytes.length;i+=2,j=(j+5)&255){
                bytes[i]=i;
                bytes[i+1]=j;
            }
            for(let i=0;i<bytes.length;++i)s+=bytes[i];
            return s
        }
        run(new Uint8Array(262144))
    "#,
    )
    .unwrap();
    let n = rt.eval_parsed(&program, 500_000).unwrap();
    assert_eq!(rt.val_to_string(&n), "33357824");
    let endless =
        ferrum_js::parser::parse_script("var count=0;for(let i=10;i>0;i++)count++").unwrap();
    assert!(rt.eval_parsed(&endless, 20_000).is_err());
    let count = rt.eval_script("count").unwrap();
    assert!(matches!(count,ferrum_js::JsVal::Number(n) if (10.0..=20000.).contains(&n)));
}

#[test]
fn numeric_side_exits_cannot_duplicate_effects_or_skip_observers() {
    assert_eq!(
        result(
            r#"
        let a=new Uint8Array(128), b=new Uint8Array(128), n=0, seen=[];
        for(let i=0;i<128;i++) {
            a[i]=++n;
            if(i===48 || i===88)seen.push(i);
            b[i]=n*2;
        }
        [seen,n,b[50],a[48],a[88],b[127]].join()
    "#
        ),
        "48,88,128,102,49,89,0"
    );
    assert_eq!(
        result(
            r#"
        let a=new Uint8Array(128), b=new Uint8Array(128), n=0, seen=[];
        for(let i=0;i<128;i++) {
            n+=1;
            a[i]=n;
            if(i===48 || i===88)seen.push([i,a[i],n]);
            b[i]=n*2;
        }
        [seen,n,b[50],a[48],a[88],b[127]].join()
    "#
        ),
        "48,49,49,88,89,89,128,102,49,89,0"
    );
    assert_eq!(
        result(
            r#"
        let count=0, a=Array(100).fill(1), b=Array(100).fill(0), s=0;
        a[50]={valueOf(){count++;return 7}};
        for(let i=0;i<100;++i){s+=i;b[i]+=1;s+=a[i]}
        [b[50],s,count].join()
    "#
        ),
        "1,5056,1"
    );
    assert_eq!(
        result(
            r#"
        let a=new Uint8Array(50), count=0;
        Object.defineProperty(a,"length",{get(){count++;return 50}});
        for(let i=0;i<a.length;++i)a[i]=i;
        [a[49],count].join()
    "#
        ),
        "49,51"
    );
}

#[test]
fn aliases_frozen_arrays_and_lexical_closures_survive_hot_loops() {
    assert_eq!(
        result(
            r#"
        let a=new Uint8Array(120),b=new Uint8Array(a.buffer,9,100),s=0;
        for(let i=0;i<100;i++){a[i+9]=257+i;s+=b[i]}
        [s,a[108],b[99]].join()
    "#
        ),
        "5050,100,100"
    );
    assert_eq!(
        result(
            r#"
        let a=Object.freeze(Array(100).fill(12)),s=0;
        for(let i=0;i<100;i++){a[i]=i;s+=a[i]}
        s
    "#
        ),
        "1200"
    );
    assert_eq!(
        result(
            r#"
        let first, list=[],sum=0;
        for(let i=0, f=first=()=>i; i<200; i++) {
            sum+=i;
            if(i%71===0)list.push(()=>i);
        }
        [first(),list.map(fn=>fn()),sum].join()
    "#
        ),
        "0,0,71,142,19900"
    );
}

#[test]
fn hot_reads_observe_overlapping_views_in_program_order() {
    // Run the same body via the general evaluator (while) and the
    // register interpreter (for). Enough fuel for only the latter.
    let init = r#"
        let data=new ArrayBuffer(88), u=new Uint32Array(data,8,16);
        let b=new Uint8Array(data,7,68), h=new Int16Array(data,6,34);
        let bytes=new Uint8ClampedArray(data,8), i=0, sum=0, hash=17;
    "#;
    let body = r#"
        u[i&15]=i*9859709;
        sum+=b[1+(i&15)*4];
        b[2+(i&15)*4]=i+257;
        h[2+(i&15)*2]^=i*3;
        hash=(hash*31+u[i&15])|0;
        bytes[(i&15)*4]=i/8-33.5;
        sum+=h[1+(i&15)*2];
        b[6+(i&15)*4]=sum;
        hash^=h[3+(i&15)*2];
    "#;
    let tail = "[sum,hash,String(u),String(h),String(b)].join('|')";
    let reference = result(&format!("{init} while(i<8192){{{body} i++;}} {tail}"));
    let program =
        ferrum_js::parser::parse_script(&format!("{init} for(;i<8192;i++){{{body}}} {tail}"))
            .unwrap();
    let mut rt = page();
    let n = rt.eval_parsed(&program, 60_000).unwrap();
    assert_eq!(rt.val_to_string(&n), reference);
}

#[test]
fn numeric_object_reads_require_own_unobservable_properties() {
    let program = ferrum_js::parser::parse_script(
        r#"
        let table={3:9,0:0,2:4,1:1}, cells=[0,0,0,0], other=cells, sum=0;
        for(let j=0;j<131072;j++){
            cells[j&3]=table[j&3];
            other[j&3]+=j&3;
            sum+=cells[j&3];
        }
        [sum,cells].join()
    "#,
    )
    .unwrap();
    let mut rt = page();
    let n = rt.eval_parsed(&program, 290_000).unwrap();
    assert_eq!(rt.val_to_string(&n), "655360,0,2,6,12");
    assert_eq!(
        result(
            r#"
        let calls=0, s=0, o={0:1,1:2,2:3,get 3(){return ++calls}};
        for(let i=0;i<120;i++)s+=o[i&3];
        let a=Object.create({get 1(){++calls;return 5}});
        a[0]=1;a["01"]=7;
        for(let i=0;i<100;i++)s+=a[i&1];
        let b={0:7,1:8};
        for(let i=0;i<120;i++){if(i===40)b[1]=12;s+=b[i&1];}
        for(let i=0;i<b.length;i++)s+=b[i];
        [s,calls].join()
    "#
        ),
        "2005,80"
    );
}

#[test]
fn numeric_bytecode_deopts_on_holes_undefined_and_strings_after_warmup() {
    let run_checked = |source: &str| -> (String, (u64, u64, u64, u64)) {
        let mut rt = page();
        rt.reset_numeric_bytecode_stats();
        let val = rt.eval_script(source).unwrap_or_else(|e| panic!("{e}"));
        let stats = rt.numeric_bytecode_stats();
        (rt.val_to_string(&val), stats)
    };

    // 1. Hole read after warmup (>12) with prototype getter side effect and per-iteration hit counter.
    let hole_for = r#"
        let protoCalls = 0;
        let a = new Array(100).fill(2);
        a[20] = 0; // genuine numeric 0.0 must not deopt
        delete a[40];
        let hits = new Array(100).fill(0);
        let sum = 0;
        Object.defineProperty(Array.prototype, 40, {
            configurable: true,
            get() { protoCalls++; return 1000; }
        });
        let out;
        try {
            for (let i = 0; i < a.length; i++) {
                hits[i] += 1;
                sum += a[i];
            }
            out = [
                sum, protoCalls, 40 in a, Object.hasOwn(a, 40),
                20 in a, a[20], hits.every(h => h === 1), hits[39], hits[40], hits[41]
            ].join('|');
        } finally {
            delete Array.prototype[40];
        }
        out
    "#;
    let hole_ref = hole_for.replace(
        "for (let i = 0; i < a.length; i++) {\n                hits[i] += 1;\n                sum += a[i];\n            }",
        "let i = 0; do { hits[i] += 1; sum += a[i]; i++; } while (i < a.length);",
    );
    let (res_hole, stats_hole) = run_checked(hole_for);
    let (ref_hole, _) = run_checked(&hole_ref);
    assert_eq!(res_hole, "1196|1|true|false|true|0|true|1|1|1");
    assert_eq!(res_hole, ref_hole);
    assert!(
        stats_hole.0 > 0 && stats_hole.2 > 0 && stats_hole.3 > 0,
        "hole loop must enter bytecode with defined bitmap: {stats_hole:?}"
    );

    // 2. Explicit undefined and string slots after warmup: verify exact JS coercion,
    //    `i in a`, and absence of duplicated iteration effects.
    let non_num_for = r#"
        let a = new Array(80).fill(3);
        a[24] = 0;
        a[45] = undefined;
        let hitsA = new Array(80).fill(0);
        let sumA = 0;
        for (let i = 0; i < a.length; i++) {
            hitsA[i] += 1;
            sumA += a[i];
        }

        let b = new Array(80).fill(1);
        b[45] = "7";
        let hitsB = new Array(80).fill(0);
        let sumB = 0;
        for (let i = 0; i < b.length; i++) {
            hitsB[i] += 1;
            sumB += b[i];
        }

        [
            Number.isNaN(sumA), 45 in a, a[45] === undefined, hitsA.every(h => h === 1),
            sumB, typeof sumB, 45 in b, b[45], hitsB.every(h => h === 1)
        ].join('|')
    "#;
    let non_num_ref = r#"
        let a = new Array(80).fill(3);
        a[24] = 0;
        a[45] = undefined;
        let hitsA = new Array(80).fill(0);
        let sumA = 0;
        { let i = 0; do { hitsA[i] += 1; sumA += a[i]; i++; } while (i < a.length); }

        let b = new Array(80).fill(1);
        b[45] = "7";
        let hitsB = new Array(80).fill(0);
        let sumB = 0;
        { let i = 0; do { hitsB[i] += 1; sumB += b[i]; i++; } while (i < b.length); }

        [
            Number.isNaN(sumA), 45 in a, a[45] === undefined, hitsA.every(h => h === 1),
            sumB, typeof sumB, 45 in b, b[45], hitsB.every(h => h === 1)
        ].join('|')
    "#;
    let (res_nn, stats_nn) = run_checked(non_num_for);
    let (ref_nn, _) = run_checked(non_num_ref);
    assert_eq!(res_nn, ref_nn);
    let expected_nn = format!(
        "true|true|true|true|457{}|string|true|7|true",
        "1".repeat(34)
    );
    assert_eq!(res_nn, expected_nn);
    assert!(
        stats_nn.0 >= 2 && stats_nn.2 > 0 && stats_nn.3 >= 2,
        "undefined/string loops must enter bytecode with defined bitmap: {stats_nn:?}"
    );

    // 3. Deferred write into hole/undefined/string + forward read + forward miss on hole.
    let write_and_fwd = r#"
        let a = new Array(96);
        for (let i = 0; i < 20; i++) a[i] = i;
        a[40] = undefined;
        a[48] = "abc";
        let writtenSum = 0;
        for (let i = 0; i < 64; i++) {
            a[i] = i * 2 + 1;
            writtenSum += a[i];
        }
        let rereadSum = 0;
        for (let i = 0; i < 64; i++) {
            rereadSum += a[i];
        }

        // Deferred write at i followed by forwarded miss on hole at i + 1:
        let c = new Array(80).fill(4);
        delete c[38];
        let side = new Array(80).fill(0);
        let acc = 0;
        for (let i = 0; i < 79; i++) {
            c[i] = i + 100;
            side[i] += 1;
            acc += c[i + 1];
        }

        [
            writtenSum, rereadSum,
            25 in a, a[25], 40 in a, a[40], 48 in a, a[48], 63 in a, a[63],
            64 in a, 95 in a,
            Number.isNaN(acc), c[37], c[38], 38 in c, side.slice(0, 79).every(h => h === 1)
        ].join('|')
    "#;
    let (res_wf, stats_wf) = run_checked(write_and_fwd);
    assert_eq!(
        res_wf,
        "4096|4096|true|51|true|81|true|97|true|127|false|false|true|137|138|true|true"
    );
    assert!(
        stats_wf.0 >= 3 && stats_wf.2 > 0 && stats_wf.3 >= 2,
        "write/forward loops must enter bytecode with defined bitmap: {stats_wf:?}"
    );

    // 4. Max dense snapshot length (8192 elements), crossing the 4096-iteration chunk boundary.
    let large_8192 = r#"
        let a = new Array(8192);
        for (let i = 0; i < 24; i++) a[i] = i;
        // Fill numeric values across 0..8192 except specific holes/non-numbers after chunk boundary 4096.
        for (let i = 24; i < 8192; i++) a[i] = 1;
        a[100] = 0;
        a[4096] = 0;
        delete a[5000];
        a[6000] = undefined;
        a[7000] = "Z";

        let hits = new Uint8Array(8192);
        let acc = 0;
        for (let i = 0; i < a.length; i++) {
            hits[i] += 1;
            acc += a[i];
        }
        let allOne = true;
        for (let i = 0; i < hits.length; i++) {
            if (hits[i] !== 1) allOne = false;
        }

        // Write numbers into an 8192-element array containing holes past 4096, verify `i in b` and values.
        let b = new Array(8192);
        for (let i = 0; i < 32; i++) b[i] = i;
        for (let i = 0; i < 7500; i++) {
            b[i] = i + 5;
        }
        let bSum = 0;
        for (let i = 0; i < 7500; i++) {
            bSum += b[i];
        }

        [
            typeof acc, acc.startsWith("NaNZ"),
            5000 in a, 6000 in a, 7000 in a, a[4096], allOne,
            bSum, 5000 in b, b[5000], 7499 in b, b[7499], 7500 in b, 8191 in b
        ].join('|')
    "#;
    let (res_8192, stats_8192) = run_checked(large_8192);
    assert_eq!(
        res_8192,
        "string|true|false|true|true|0|true|28158750|true|5005|true|7504|false|false"
    );
    assert!(
        stats_8192.0 >= 3 && stats_8192.1 >= 4 && stats_8192.2 > 8192 && stats_8192.3 >= 2,
        "8192-element loops must cross 4096 chunk boundary in bytecode with defined bitmap: {stats_8192:?}"
    );
}
