use super::*;

fn run(rt: &mut JsRuntime, src: &str) -> String {
    let v = rt.eval_script(src).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&v)
}

fn prepared<'a>(rt: &mut JsRuntime, parsed: &'a [JsStmt]) -> Option<Plan<'a>> {
    let JsStmt::For(f) = &parsed[0] else {
        unreachable!()
    };
    Plan::prepare(
        rt,
        rt.global_env,
        f.cond.as_ref()?,
        &f.body,
        f.step.as_ref(),
        &JsVal::Object(rt.global_obj),
        &f.ic.hot,
    )
}

#[test]
fn cached_template_has_fresh_values_lengths_guards_and_views() {
    let mut rt = test_runtime();
    let program = parse_script("for(; i < a.length; ++i) s += a[i];").unwrap();
    run(&mut rt, "var i=0,s=1,a=new Uint8Array(128).fill(3)");
    let first = rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(rt.val_to_string(&first), "385");
    let cached = prepared(&mut rt, &program).unwrap();
    let template = cached.template.unwrap();
    assert!(template.lowered.get().unwrap().is_some());
    drop(cached);
    run(
        &mut rt,
        "i=0;s=5;a=new Uint8Array(new ArrayBuffer(123),9,37).fill(4)",
    );
    rt.collect_garbage();
    let bound = prepared(&mut rt, &program).unwrap();
    assert!(std::ptr::eq(template, bound.template.unwrap()));
    assert!(matches!(bound.code, Cow::Borrowed(_)));
    drop(bound);
    let second = rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(rt.val_to_string(&second), "153");
    assert_eq!(run(&mut rt, "[i,s].join()"), "37,153");
    run(&mut rt, "i=0;s=0;a=new Uint32Array(30).fill(12)");
    assert!(prepared(&mut rt, &program).unwrap().template.is_none());
    rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(run(&mut rt, "[i,s].join()"), "30,360");
    run(
        &mut rt,
        "i=0;s=0;a=new Uint8Array(29).fill(1);var hits=0;Object.defineProperty(a,'length',{get(){hits++;return 20}})",
    );
    assert!(prepared(&mut rt, &program).is_none());
    rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(run(&mut rt, "[i,s,hits].join()"), "20,20,21");
    run(
        &mut rt,
        "i=0;s=0;var ab=new ArrayBuffer(256,{maxByteLength:512});a=new Uint8Array(ab);a.fill(5);ab.resize(40)",
    );
    rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(run(&mut rt, "[i,s].join()"), "40,200");
    run(&mut rt, "i=0;s=0;ab.transfer()");
    assert!(prepared(&mut rt, &program).is_none());
    rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(run(&mut rt, "[i,s].join()"), "0,0");
    run(&mut rt, "i=0;s='';a=new Uint8Array(3).fill(7)");
    assert!(prepared(&mut rt, &program).is_none());
    rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(run(&mut rt, "s"), "777");
}

#[test]
fn changing_alias_sets_and_descriptors_are_checked_before_stores() {
    let mut rt = test_runtime();
    let p = parse_script("for(;i<32;i++){a[i]=i+1;s+=b[i]}").unwrap();
    run(
        &mut rt,
        "var i=0,s=0,a=new Uint8Array(32),b=new Uint8Array(32).fill(9)",
    );
    rt.eval_parsed(&p, 10000).unwrap();
    assert!(prepared(&mut rt, &p).unwrap().template.is_some());
    assert_eq!(run(&mut rt, "s"), "288");
    for expr in ["a", "new Uint8Array(a.buffer,1,32)"] {
        run(
            &mut rt,
            &format!("i=s=0;a=new Uint8Array(new ArrayBuffer(33),1,32);b={expr}"),
        );
        let rebound = prepared(&mut rt, &p).unwrap();
        assert!(rebound.template.is_none());
        rt.eval_parsed(&p, 10000).unwrap();
        assert_eq!(run(&mut rt, "[i,s,b[31]].join()"), "32,528,32");
    }
    let p = parse_script("for(;i<32;i++)a[i]=i+1").unwrap();
    run(&mut rt, "i=0;a=new Array(32).fill(-1)");
    rt.eval_parsed(&p, 10000).unwrap();
    run(&mut rt, "i=0;a=Object.freeze(new Array(32).fill(8))");
    assert!(prepared(&mut rt, &p).is_none());
    rt.eval_parsed(&p, 10000).unwrap();
    assert_eq!(run(&mut rt, "a[23]"), "8");
    run(
        &mut rt,
        "i=0;a=new Array(32).fill(-1);delete a[20];var proto=Object.create(Array.prototype),called=0;Object.defineProperty(proto,'20',{set(v){called+=v}});Object.setPrototypeOf(a,proto)",
    );
    assert!(prepared(&mut rt, &p).is_none());
    rt.eval_parsed(&p, 10000).unwrap();
    assert_eq!(
        run(&mut rt, "[called,Object.hasOwn(a,'20')].join()"),
        "21,false"
    );
}

#[test]
fn folded_runtime_dependencies_are_not_reused() {
    let mut rt = test_runtime();
    let p = parse_script("for(;i<80;i++)s+=key==='a'?1:3").unwrap();
    run(&mut rt, "var key='a',i=0,s=0");
    rt.eval_parsed(&p, 10000).unwrap();
    assert_eq!(run(&mut rt, "s"), "80");
    assert!(prepared(&mut rt, &p).unwrap().template.is_none());
    run(&mut rt, "key='b';i=s=0");
    rt.eval_parsed(&p, 10000).unwrap();
    assert_eq!(run(&mut rt, "s"), "240");
    assert_eq!(
        run(
            &mut rt,
            r#"
        function make(step) { return function(n) { let i=0,s=0; while(i<n){s+=step;i++} return s } }
        let add=make(3),sub=make(-1); [add(100),sub(70),add(7)].join()
    "#
        ),
        "300,-70,21"
    );
}

#[test]
fn fused_reductions_match_vm_at_chunk_limits_and_side_exits() {
    for size in [1u32, 2, 4095, 4096, 4097, 8200] {
        for (source, read) in [
            (
                "new Uint8Array(new ArrayBuffer(8300),3,8250).fill(255)",
                "a[i]",
            ),
            ("new Uint32Array(512).fill(4294967295)", "a[i&511]"),
            ("new Array(256).fill(0.1)", "a[i&255]"),
        ] {
            let n = size + u32::from(WARMUP - 1);
            let script = format!("var i=0,s=0,a={source};for(;i<{n};i++) s+=aValue;")
                .replace("aValue", read);
            let parsed = parse_script(&script).unwrap();
            let mut previous = None;
            for force in [false, true] {
                let _guard = ForcePortableGuard::set(force);
                reduction::FUSED.with(|n| n.set(0));
                let mut rt = test_runtime();
                rt.reset_numeric_bytecode_stats();
                let last = rt.eval_parsed(&parsed, 50000).unwrap();
                let budget = rt.step_budget;
                let stats = rt.numeric_bytecode_stats();
                assert_eq!(stats.2, u64::from(size));
                let observed = (
                    rt.val_to_string(&last),
                    run(&mut rt, "[i,s].join()"),
                    budget,
                    stats,
                );
                if let Some(expected) = &previous {
                    assert_eq!(expected, &observed, "{script}");
                } else {
                    previous = Some(observed);
                }
                assert_eq!(
                    reduction::FUSED.with(|n| n.get()) > 0,
                    !force && !ferrum_platform::js_kernels::is_portable_mode()
                );
            }
        }
    }
    for src in [
        "var a=new Uint8Array(40).fill(3),s=9007199254740992;for(var i=0;i<40;i++)s+=a[i];[i,s].join()",
        "var a=new Uint8Array(16).fill(1),s=0;for(var i=0;i<40;i++)s+=a[i];[i,s].join()",
        "var a=new Uint8Array(16).fill(1),s=0;for(var i=0;i<40;i++)s+=a[i&6];[i,s].join()",
        "var a=new Array(40).fill(3),s=0;a[20]='x';for(var i=0;i<40;i++)s+=a[i];[i,s].join()",
        "var a=new Uint8Array(90).fill(1),s=0;for(var i=0;i<80;i+=2)s+=a[i];[i,s].join()",
        "var a=new Uint8Array(90).fill(1),s=80;for(var i=0;i<s;i++)s-=a[i];[i,s].join()",
    ] {
        reduction::FUSED.with(|n| n.set(0));
        assert_eq!(
            eval_with_mode(src, false),
            eval_with_mode(src, true),
            "{src}"
        );
        assert_eq!(reduction::FUSED.with(|n| n.get()), 0, "{src}");
    }
}

#[test]
fn interrupt_after_fused_chunk_flushes_exactly_once() {
    let _guard = CancelHookGuard;
    let mut rt = test_runtime();
    run(&mut rt, "var i=0,s=5,a=new Uint8Array(6000).fill(2)");
    let parsed = parse_script("for(;i<a.length;i++)s+=a[i]").unwrap();
    let interrupt = crate::Interrupt::default();
    CANCEL_AFTER_CHUNKS.with_borrow_mut(|h| *h = Some((interrupt.clone(), 1)));
    let error = interrupt
        .run(interrupt.version(), || rt.eval_parsed(&parsed, 50000))
        .unwrap_err();
    assert!(rt.val_to_string(&error).contains("AbortError"));
    assert_eq!(rt.step_budget, 0);
    let i = 4096 + WARMUP as usize - 1;
    assert_eq!(run(&mut rt, "[i,s].join()"), format!("{i},{}", 5 + 2 * i));
}

#[test]
fn polymorphic_method_template_reuses_and_revalidates() {
    let mut rt = test_runtime();
    run(
        &mut rt,
        r#"
            function K0(v){this.v=v}K0.prototype.step=function(d){return this.v+d+0};
            function K1(v){this.v=v}K1.prototype.step=function(d){return this.v+d+1};
            var items=[];for(var i=0;i<16;i++)items.push(new (i&1?K1:K0)(i));
            var s=0;
        "#,
    );
    let program = parse_script("for(var j=0;j<64;j++)s+=items[j&15].step(2);s").unwrap();
    let first = rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(rt.val_to_string(&first), "640");
    let bound = prepared(&mut rt, &program).unwrap();
    let template = bound.template.unwrap();
    assert!(template.lowered.get().unwrap().is_some());
    drop(bound);
    let again = prepared(&mut rt, &program).unwrap();
    assert!(std::ptr::eq(template, again.template.unwrap()));
    drop(again);
    run(&mut rt, "items[3].extra=1");
    assert!(prepared(&mut rt, &program).is_none());
    run(&mut rt, "s=0");
    let second = rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(rt.val_to_string(&second), "640");
    run(&mut rt, "K1.prototype.step=function(d){return this.v+d+100}");
    assert!(prepared(&mut rt, &program).is_none());
    run(&mut rt, "s=0");
    let third = rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(rt.val_to_string(&third), "3808");
    run(&mut rt, "items.push(new K0(16))");
    assert!(prepared(&mut rt, &program).is_none());
}

#[test]
fn store_into_method_receiver_is_rejected() {
    let mut rt = test_runtime();
    run(
        &mut rt,
        r#"
            function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
            var objs=[];for(var i=0;i<16;i++)objs.push(new P(i));
            var i=0;
        "#,
    );
    let p = parse_script("for(;i<64;i++)objs[i&15]=objs[i&15].step(2)").unwrap();
    assert!(prepared(&mut rt, &p).is_none());
}

#[test]
fn fused_counting_loops_emit_new_opcodes_and_preserve_state() {
    use crate::vm::numeric_vm::{
        OP_ADD_ADD, OP_ADD_AND_IMM, OP_BACKEDGE, OP_CHECK_LOAD_SEQ, OP_LOOP_END_LE,
        OP_LOOP_END_LT, OP_MOVE,
    };

    let mut rt = test_runtime();
    let program = parse_script("for(var j=0;j<64;j++)s+=j&7").unwrap();
    run(&mut rt, "var s=0,j=0");
    let plan = prepared(&mut rt, &program).unwrap();
    let lowered = plan.lower().unwrap();
    let ops: Vec<u8> = lowered.code.iter().map(|i| i.op).collect();
    assert!(ops.contains(&OP_LOOP_END_LT), "{ops:?}");
    assert!(ops.contains(&OP_ADD_AND_IMM), "{ops:?}");
    assert!(!ops.contains(&OP_BACKEDGE), "{ops:?}");
    assert_eq!(ops.iter().filter(|&&o| o == OP_MOVE).count(), 0, "{ops:?}");
    drop(plan);
    let first = rt.eval_parsed(&program, 10000).unwrap();
    assert_eq!(rt.val_to_string(&first), "224");
    assert_eq!(run(&mut rt, "[j,s].join()"), "64,224");

    let le = parse_script("for(var j=0;j<=8;j++)s+=j").unwrap();
    run(&mut rt, "var s=0,j=0");
    let plan = prepared(&mut rt, &le).unwrap();
    let lowered = plan.lower().unwrap();
    assert!(
        lowered.code.iter().any(|i| i.op == OP_LOOP_END_LE),
        "{:?}",
        lowered.code.iter().map(|i| i.op).collect::<Vec<_>>()
    );
    drop(plan);
    rt.eval_parsed(&le, 10000).unwrap();
    assert_eq!(run(&mut rt, "[j,s].join()"), "9,36");

    let mut rt = test_runtime();
    run(
        &mut rt,
        "function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};\
         var objs=[];for(var i=0;i<8;i++)objs.push(new P(i));var s=0,j=0;",
    );
    let method = parse_script("for(var j=0;j<64;j++)s+=objs[j&7].step(2)").unwrap();
    let plan = prepared(&mut rt, &method).unwrap();
    let lowered = plan.lower().unwrap();
    let ops: Vec<u8> = lowered.code.iter().map(|i| i.op).collect();
    assert!(ops.contains(&OP_CHECK_LOAD_SEQ), "{ops:?}");
    assert!(ops.contains(&OP_ADD_ADD), "{ops:?}");
    assert!(ops.contains(&OP_LOOP_END_LT), "{ops:?}");
    drop(plan);
    let res = rt.eval_parsed(&method, 10000).unwrap();
    assert_eq!(rt.val_to_string(&res), "352");
    assert_eq!(run(&mut rt, "[j,s].join()"), "64,352");

    let src = r#"
        var s=0;
        for(var j=0;j<100;j++){s+=j;if(j===37){s+=1}}
        [s,j].join()
    "#;
    let (native, native_stats) = eval_with_mode(src, false);
    let (portable, portable_stats) = eval_with_mode(src, true);
    assert_eq!(native, "4951,100");
    assert_eq!(portable, native);
    assert_eq!(native_stats, portable_stats);
    assert!(native_stats.2 > 0, "{native_stats:?}");
}

#[test]
fn dense_sequence_save_with_gap_promotes_and_tracks_holes() {
    let mut rt = test_runtime();
    let id = rt.alloc_array(Vec::new());
    let mut seq = Sequence {
        id: Some(id),
        elements: Elements::Dense(id),
        length: 0,
        writable: true,
        growable: true,
    };
    let mut bufs: Vec<BorrowedBuf<'_>> = Vec::new();
    seq.save(&mut rt, &mut bufs, 2, 7.0);
    let obj = &rt.heap[id.0];
    let ObjectKind::Array(payload) = &obj.kind else {
        panic!("expected an array payload");
    };
    match payload {
        ArrayPayload::Values(values) => {
            assert_eq!(values.len(), 3);
            assert!(matches!(&values[0], JsVal::Undefined));
            assert!(matches!(&values[1], JsVal::Undefined));
            assert!(matches!(&values[2], JsVal::Number(n) if *n == 7.0));
        }
        other => panic!("gap write must promote to Values, got {other:?}"),
    }
    assert_eq!(obj.array_holes(), &[0, 1]);
    // A following contiguous write stays Values and appends at the end.
    seq.save(&mut rt, &mut bufs, 3, 8.0);
    let ObjectKind::Array(payload) = &rt.heap[id.0].kind else {
        panic!("expected an array payload");
    };
    assert!(matches!(payload, ArrayPayload::Values(values) if values.len() == 4));
    assert_eq!(rt.heap[id.0].array_holes(), &[0, 1]);
}
