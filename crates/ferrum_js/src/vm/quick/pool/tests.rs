use super::*;
use Priority::*;

#[test]
fn weighted_batches_do_not_starve_background_or_reorder_a_lane() {
    let (send, mut ready) = channels();
    for lane in [Background, Startup, Interactive] {
        for n in 0..28 {
            send[lane as usize]
                .try_send(Work {
                    weight: 10,
                    item: (lane, n),
                })
                .unwrap();
        }
    }
    let mut delivered = [0; 3];
    let mut batch = Vec::new();
    let mut count = 0;
    loop {
        ready.batch(&mut batch);
        if batch.is_empty() {
            break;
        }
        assert!(batch.len() <= MAX_BATCH);
        for (lane, id) in batch.drain(..) {
            if count == 0 {
                assert_eq!(lane, Interactive);
            }
            let seq = &mut delivered[lane as usize];
            assert_eq!(*seq, id);
            *seq += 1;
            count += 1;
            if count == 28 {
                assert_eq!(delivered, [16, 8, 4]);
            }
        }
    }
    assert_eq!(delivered, [28; 3]);
}

#[test]
fn a_large_job_runs_on_its_own_and_is_never_lost() {
    let (send, mut ready) = channels();
    for (item, weight) in [1, 2, BATCH_BYTES + 1, 4, 5].into_iter().enumerate() {
        send[Startup as usize]
            .try_send(Work { weight, item })
            .unwrap();
    }
    let mut batch = Vec::new();
    for expected in [vec![0, 1], vec![2], vec![3, 4], vec![]] {
        ready.batch(&mut batch);
        assert_eq!(batch, expected);
        batch.clear();
    }
}

#[test]
fn reservations_preserve_interactive_headroom_and_adapt_to_backlog() {
    let budget = Budget::default();
    let mut jobs = Vec::new();
    assert_eq!(budget.target(MAX_WORKERS), 1);
    for _ in 0..QUEUE * 6 / 8 {
        jobs.push(budget.reserve(Background, 1).unwrap());
    }
    assert!(budget.reserve(Background, 1).is_none());
    assert_eq!(budget.target(MAX_WORKERS), MAX_WORKERS);
    assert_eq!(budget.target(1), 1);
    for _ in 0..QUEUE / 8 {
        jobs.push(budget.reserve(Startup, 1).unwrap());
    }
    assert!(budget.reserve(Startup, 1).is_none());
    for _ in 0..QUEUE / 8 {
        jobs.push(budget.reserve(Interactive, 1).unwrap());
    }
    assert!(budget.reserve(Interactive, 1).is_none());
    drop(jobs);
    assert_eq!(budget.target(MAX_WORKERS), 1);
    let reservation = budget.reserve(Interactive, MAX_SOURCE_BYTES).unwrap();
    assert!(budget.reserve(Interactive, usize::MAX).is_none());
    assert!(budget.reserve(Interactive, 1).is_none());
    assert_eq!(budget.count.load(Ordering::Relaxed), 1);
    drop(reservation);
    assert_eq!(budget.count.load(Ordering::Relaxed), 0);
    assert_eq!(budget.bytes.load(Ordering::Relaxed), 0);
}

fn runtime() -> JsRuntime {
    JsRuntime::new(
        ferrum_html::parse_html("<body>"),
        Url::parse("https://example.test").unwrap(),
        HttpClient::new(),
    )
}

#[test]
fn load_scroll_frame_and_background_have_distinct_priorities() {
    let mut rt = runtime();
    assert_eq!(Priority::classify(&rt), Startup);
    rt.set_ready_state("complete");
    assert_eq!(Priority::classify(&rt), Background);
    rt.perf.active_stage = PerfStage::JsRaf;
    assert_eq!(Priority::classify(&rt), Interactive);
    rt.perf.active_stage = PerfStage::JsEvents;
    assert_eq!(Priority::classify(&rt), Interactive);
    rt.perf.active_stage = PerfStage::JsTimers;
    rt.scroll_deadline = Some(10.);
    assert_eq!(Priority::classify(&rt), Interactive);
    rt.page_visible = false;
    assert_eq!(Priority::classify(&rt), Background);
}

fn function() -> Arc<FunctionAst> {
    let script = parse_script("function f(x) { if(x) return x; return 1; }").unwrap();
    let JsStmt::FuncDecl(f) = &script[0] else {
        panic!("expected function")
    };
    f.clone()
}

fn job(rt: &JsRuntime, ast: &Arc<FunctionAst>, reporter: &Reporter) -> Job {
    ast.quick
        .reason
        .store(Reject::Pending as u8, Ordering::Relaxed);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    Job {
        ast: Arc::downgrade(ast),
        ticket: Ticket::current(rt),
        report: Some((reporter.clone(), Instant::now())),
    }
}

#[test]
fn cancellation_and_owner_drop_discard_work_before_publication() {
    let mut rt = runtime();
    let ast = function();
    let reporter = Reporter::default();
    let old = job(&rt, &ast, &reporter);
    rt.set_ready_state("loading");
    let mut entered = false;
    old.run_with(0, 1, |a| {
        entered = true;
        compile(a)
    });
    assert!(!entered);
    assert!(ast.quick.ready().is_none());
    assert_eq!(ast.quick.calls.load(Ordering::Relaxed), 0);

    let signal = crate::Interrupt::default();
    let pending = signal.run(signal.version(), || job(&rt, &ast, &reporter));
    pending.run_with(1, 1, |a| {
        let result = compile(a);
        assert!(result.is_ok());
        signal.cancel();
        result
    });
    assert!(ast.quick.ready().is_none());
    assert_eq!(ast.quick.calls.load(Ordering::Relaxed), 0);

    let dead = job(&rt, &ast, &reporter);
    drop(rt);
    dead.run(0, 1);
    assert!(ast.quick.ready().is_none());
    assert_eq!(reporter.lock().unwrap().cancelled, 3);

    let rt = runtime();
    job(&rt, &ast, &reporter).run(1, 3);
    assert!(ast.quick.ready().is_some());
    let p = reporter.lock().unwrap();
    assert_eq!(
        (p.published, p.batched, p.largest_batch, p.workers_seen),
        (1, 1, 3, 2)
    );
}

#[test]
fn queued_work_does_not_keep_a_function_alive() {
    let rt = runtime();
    let ast = function();
    let reporter = Reporter::default();
    let pending = job(&rt, &ast, &reporter);
    drop(ast);
    pending.run(0, 1);
    assert_eq!(reporter.lock().unwrap().expired, 1);
}
