use ferrum_html::parse_html;
use ferrum_js::vm::jit::{
    JitReject, emit_x64_win64, run_with_jit_or_portable,
};
use ferrum_js::{IncrementalPhaseSnapshot, JsRuntime, JsVal};
use ferrum_net::{HttpClient, Url};
use ferrum_platform::jit_mem::{JitCode, JitMemError, MAX_JIT_REGION_BYTES, target_supports_wx};
use ferrum_platform::js_vm::{
    BcInst, EXIT_BUDGET, EXIT_FINISHED, OP_ADD, OP_LOAD_CONST, OP_LOOP_END_LT, REGISTERS,
    VmExecCtx,
};

fn make_runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

#[test]
fn generational_stats_promotion_exact_roots_and_incremental_gc() {
    let mut rt = make_runtime();
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(obj, "label", JsVal::str("rooted"));

    let before = rt.generational_gc_stats();
    assert!(before.nursery_len > 0);
    assert_eq!(before.phase, IncrementalPhaseSnapshot::Idle);

    // Pin an otherwise unreachable object through the exact root stack.
    let scope = rt.push_root_scope("integration_root", None);
    rt.push_root_obj(obj);

    assert!(rt.begin_incremental_gc());
    assert_eq!(rt.generational_gc_stats().phase, IncrementalPhaseSnapshot::Marking);
    let mut turns = 0;
    while !rt.step_incremental_gc(32) {
        turns += 1;
        assert!(turns < 20_000, "incremental marking did not converge");
    }
    let (marked_objs, marked_envs) = rt.finish_incremental_gc().expect("incremental summary");
    assert!(marked_objs > 0 && marked_envs > 0);
    assert_eq!(rt.generational_gc_stats().phase, IncrementalPhaseSnapshot::Idle);

    // Survived cycle 1 (still valid through exact root stack).
    let label = rt.get_prop(&JsVal::Object(obj), "label").unwrap();
    assert_eq!(rt.val_to_string(&label), "rooted");

    // Survives cycle 2 -> promoted to Old generation.
    rt.collect_garbage();
    let after = rt.generational_gc_stats();
    assert!(after.promotions > 0);
    assert!(after.old_live > 0);

    // Closing the root scope drops the exact root slot cleanly.
    rt.pop_root_scope(scope);
    assert_eq!(rt.generational_gc_stats().exact_root_slots, 0);
    rt.collect_garbage();
    assert!(rt.generational_gc_stats().old_live > 0);
}

#[test]
fn baseline_x64_jit_wx_contract_and_counted_loop_execution() {
    assert_eq!(JitCode::from_bytes(&[]).unwrap_err(), JitMemError::InvalidSize);
    let oversized = vec![0xC3u8; MAX_JIT_REGION_BYTES + 1];
    if target_supports_wx() {
        assert!(matches!(
            JitCode::from_bytes(&oversized),
            Err(JitMemError::TooLarge { .. })
        ));
    } else {
        assert_eq!(
            JitCode::from_bytes(&oversized).unwrap_err(),
            JitMemError::Unsupported
        );
    }

    // Sum 0..1000 = 499500.
    let code = [
        BcInst { op: OP_LOAD_CONST, dst: 0, a: 0, b: 0, imm: 0 }, // sum = 0
        BcInst { op: OP_LOAD_CONST, dst: 1, a: 0, b: 0, imm: 0 }, // i = 0
        BcInst { op: OP_LOAD_CONST, dst: 2, a: 0, b: 0, imm: 1 }, // step = 1
        BcInst { op: OP_LOAD_CONST, dst: 3, a: 0, b: 0, imm: 2 }, // limit = 1000
        BcInst { op: OP_ADD, dst: 0, a: 0, b: 1, imm: 0 },
        BcInst { op: OP_LOOP_END_LT, dst: 1, a: 2, b: 3, imm: 4 },
    ];
    let consts = [0.0f64, 1.0, 1000.0];
    let emitted = emit_x64_win64(&code, consts.len()).expect("x64 emission succeeds");
    assert!(!emitted.bytes().is_empty());

    let mut regs = [0.0f64; REGISTERS];
    let mut ctx = VmExecCtx {
        code: code.as_ptr(),
        regs: regs.as_mut_ptr(),
        seqs: std::ptr::null(),
        consts: consts.as_ptr(),
        stores: std::ptr::null(),
        store_count: 0,
        exit_status: 99,
        budget_iters: 5000,
        iters_done: 0,
        completion_val: 0.0,
        completion_reg: 0,
        _pad: 0,
        helpers: std::ptr::null(),
        frames: std::ptr::null_mut(),
        frame_limit: 0,
        frame_depth: 0,
        resume_pc: 0,
        call_cost: 0,
        budget_left: 0,
    };
    let res = unsafe { run_with_jit_or_portable(&mut ctx, &code, consts.len()) };
    match res {
        Ok(_)
        | Err(JitReject::Memory(JitMemError::DynamicCodeBlocked(_)))
        | Err(JitReject::Memory(JitMemError::Unsupported))
        | Err(JitReject::PortableForced) => {}
        Err(e) => panic!("unexpected baseline JIT error: {e:?}"),
    }
    assert_eq!(ctx.exit_status, EXIT_FINISHED);
    assert_eq!(ctx.iters_done, 1000);
    assert_eq!(ctx.completion_val, 499_500.0);

    // Budget exhaustion stops cleanly at 25 iterations.
    let mut regs_b = [0.0f64; REGISTERS];
    let mut ctx_b = VmExecCtx {
        code: code.as_ptr(),
        regs: regs_b.as_mut_ptr(),
        seqs: std::ptr::null(),
        consts: consts.as_ptr(),
        stores: std::ptr::null(),
        store_count: 0,
        exit_status: 99,
        budget_iters: 25,
        iters_done: 0,
        completion_val: 0.0,
        completion_reg: 0,
        _pad: 0,
        helpers: std::ptr::null(),
        frames: std::ptr::null_mut(),
        frame_limit: 0,
        frame_depth: 0,
        resume_pc: 0,
        call_cost: 0,
        budget_left: 0,
    };
    let _ = unsafe { run_with_jit_or_portable(&mut ctx_b, &code, consts.len()) };
    assert_eq!(ctx_b.exit_status, EXIT_BUDGET);
    assert_eq!(ctx_b.iters_done, 25);
    assert_eq!(ctx_b.budget_left, 0);
}
