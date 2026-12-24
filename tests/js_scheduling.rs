//! A visible frame has one budget across message and timer drains.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal};
use ferrum_net::{HttpClient, Url};
use std::time::Duration;

fn page() -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    );
    // Model an expensive callback without sleeping or relying on CPU speed.
    rt.set_global_fn("advanceClock", |rt, _, _| {
        rt.start_instant -= Duration::from_millis(20);
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("advanceClockMs", |rt, _, args| {
        let ms = match args.first() {
            Some(JsVal::Number(n)) => n.clamp(0.0, 1000.0),
            _ => 1.0,
        };
        rt.start_instant -= Duration::from_secs_f64(ms / 1000.0);
        Ok(JsVal::Undefined)
    });
    rt
}

fn trace(rt: &mut JsRuntime) -> String {
    let value = rt.eval_script("seen.join()").unwrap();
    rt.val_to_string(&value)
}

#[test]
fn slow_visual_update_is_presentable_before_idle_work_without_starving_it() {
    let mut rt = page();
    rt.eval_script(r#"
        const seen = [];
        function render() {
            document.body.textContent = 'menu ' + seen.length;
            seen.push('render');
            queueMicrotask(() => seen.push('promise'));
            advanceClock();
            requestAnimationFrame(render);
        }
        requestAnimationFrame(render);
        requestIdleCallback(() => seen.push('idle'));
    "#).unwrap();
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "render,promise");
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "render,promise,render,promise,idle");
}

#[test]
fn slow_nonvisual_callback_preserves_the_idle_opportunity() {
    let mut rt = page();
    rt.eval_script(r#"
        const seen = [];
        setTimeout(() => { seen.push('timer'); advanceClock(); }, 0);
        requestIdleCallback(() => seen.push('idle'));
    "#).unwrap();
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "timer,idle");
}

#[test]
fn a_runnable_timer_precedes_ordinary_idle_work() {
    let mut rt = page();
    rt.eval_script(r#"
        const seen = [];
        requestIdleCallback(() => seen.push('idle'));
        setTimeout(() => {
            seen.push('timer');
            queueMicrotask(() => setTimeout(() => seen.push('ready'), 0));
        }, 0);
    "#).unwrap();
    for _ in 0..4 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(trace(&mut rt), "timer,ready,idle");
}

#[test]
fn expired_idle_work_keeps_its_timeout_but_cannot_start_another_idle_period() {
    let mut rt = page();
    rt.eval_script(r#"
        const seen = [];
        requestIdleCallback(() => seen.push('ordinary'));
        requestIdleCallback(d => {
            seen.push([d.didTimeout, d.timeRemaining()].join('/'));
            Promise.resolve().then(() => setTimeout(() => seen.push('ready'), 0));
        }, {timeout: 5});
        advanceClock();
    "#).unwrap();
    for _ in 0..4 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(trace(&mut rt), "true/0,ready,ordinary");
}

#[test]
fn an_idle_callback_rechecks_ready_messages_after_the_previous_promise() {
    let mut rt = page();
    rt.eval_script(r#"
        const seen = [], pair = new MessageChannel();
        pair.port1.onmessage = () => seen.push('message');
        requestIdleCallback(() => {
            seen.push('first');
            Promise.resolve().then(() => pair.port2.postMessage(1));
        });
        requestIdleCallback(() => seen.push('next'));
    "#).unwrap();
    for _ in 0..4 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(trace(&mut rt), "first,message,next");
}

#[test]
fn a_continuously_busy_timer_cannot_starve_idle_work() {
    let mut rt = page();
    rt.eval_script(r#"
        const seen = [];
        function frame() {
            setTimeout(() => seen.push('timer'), 0);
            requestAnimationFrame(frame);
            advanceClock();
        }
        requestAnimationFrame(frame);
        requestIdleCallback(d => seen.push([d.didTimeout, d.timeRemaining()].join('/')));
    "#).unwrap();
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "");
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "timer,false/0");
}

#[test]
fn posted_work_yields_to_the_next_frame_without_losing_microtasks() {
    let mut rt = page();
    rt.eval_script(
        r#"
        const seen = [], pair = new MessageChannel();
        pair.port1.onmessage = ({data: n}) => {
          seen.push('m'+n);
          queueMicrotask(() => seen.push('p'+n));
          advanceClock();
          if (n < 8) pair.port2.postMessage(n+1);
        };
        pair.port2.postMessage(1);
        requestAnimationFrame(() => {
          seen.push('first');
          requestAnimationFrame(() => seen.push('next'));
        });
        "#,
    )
    .unwrap();
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "m1,p1,first");
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "m1,p1,first,m2,p2,next");
    for _ in 0..8 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(
        trace(&mut rt),
        "m1,p1,first,m2,p2,next,m3,p3,m4,p4,m5,p5,m6,p6,m7,p7,m8,p8"
    );
}

#[test]
fn due_timers_still_progress_when_a_message_spends_the_frame_budget() {
    let mut rt = page();
    rt.eval_script(
        r#"
        const seen = [], pair = new MessageChannel();
        pair.port1.onmessage = () => { seen.push('message'); advanceClock(); };
        pair.port2.postMessage(0);
        const timer = setTimeout(() => {seen.push('timer'); clearTimeout(cancel);}, 0);
        const cancel = setTimeout(() => seen.push('cancelled'), 0);
        setTimeout(() => seen.push('later'), 0);
        requestAnimationFrame(() => seen.push('frame'));
        "#,
    )
    .unwrap();
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "message,timer,frame");
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "message,timer,frame,later");
}

#[test]
fn short_hydration_chains_progress_before_a_second_tick() {
    let mut rt = page();
    rt.eval_script(
        r#"
        const seen = [], pair = new MessageChannel();
        pair.port1.onmessage = ({data: n}) => {
          seen.push(n);
          if (n < 3) pair.port2.postMessage(n+1);
          else setTimeout(() => seen.push('timer'), 0);
        };
        setTimeout(() => pair.port2.postMessage(1), 0);
        "#,
    )
    .unwrap();
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "1,2,3,timer");
}

#[test]
fn microtask_slices_finish_before_timers_and_rendering() {
    for chain in [
        "function step(){ if (++n < 12000) queueMicrotask(step); else done() } queueMicrotask(step)",
        "const p=Promise.resolve(); function step(){ if (++n < 12000) p.then(step); else done() } p.then(step)",
        "async function step(){ for (; n < 12000; n++) await 1; done() } step()",
    ] {
        let mut rt = page();
        let setup = r#"
            const seen=[];
            let n=0;
            function done(){seen.push('done')}
            setTimeout(()=>seen.push('timer:'+n), 0);
            requestAnimationFrame(()=>seen.push('frame:'+n));
        "#;
        rt.eval_script(&format!("{setup}{chain}")).unwrap();
        rt.collect_garbage();
        for _ in 0..64 {
            if !rt.has_active_animations() {
                break;
            }
            rt.tick_timers_and_raf();
        }
        assert_eq!(trace(&mut rt), "done,timer:12000,frame:12000", "{chain}");
    }
}

#[test]
fn a_late_microtask_can_cancel_another_already_due_callback() {
    for schedule in [
        "setTimeout(start,0); const other=setTimeout(later,0); function cancel(){clearTimeout(other)}",
        "requestAnimationFrame(start); const other=requestAnimationFrame(later); function cancel(){cancelAnimationFrame(other)}",
    ] {
        let mut rt = page();
        let setup = r#"
            const seen=[];
            let n=0;
            function start(){ seen.push('start'); queueMicrotask(step) }
            function later(){ seen.push('late') }
            function step(){
              if (++n < 12000) queueMicrotask(step);
              else { cancel(); seen.push('cancelled') }
            }
        "#;
        rt.eval_script(&format!("{setup}{schedule}")).unwrap();
        for _ in 0..32 {
            if !rt.has_active_animations() {
                break;
            }
            rt.tick_timers_and_raf();
        }
        assert_eq!(trace(&mut rt), "start,cancelled", "{schedule}");
    }
}

#[test]
fn a_long_job_chain_returns_control_to_the_host_before_the_next_frame() {
    let mut rt = page();
    rt.eval_script(
        r#"
        var completed = 0, seen = [];
        requestAnimationFrame(() => seen.push(completed));
        function next() {
          advanceClock();
          if (++completed < 4) queueMicrotask(next);
        }
        queueMicrotask(next);
        "#,
    )
    .unwrap();
    for expected in 1..=4 {
        let count = rt
            .get_prop(&JsVal::Object(rt.global_obj), "completed")
            .unwrap();
        assert!(matches!(count, JsVal::Number(v) if v == expected as f64));
        rt.tick_timers_and_raf();
    }
    assert_eq!(trace(&mut rt), "4");
}

#[test]
fn visible_idle_page_slices_long_microtask_chains() {
    let mut rt = page();
    rt.eval_script(
        r#"
        var seen = [];
        var done = 0;
        setTimeout(() => {
          seen.push('timer');
          function step() {
            advanceClockMs(1);
            if (++done < 200) queueMicrotask(step);
            else seen.push('done');
          }
          queueMicrotask(step);
        }, 0);
        setTimeout(() => seen.push('next'), 0);
        "#,
    )
    .unwrap();
    rt.tick_timers_and_raf();
    assert_eq!(trace(&mut rt), "timer");
    assert!(rt.has_drainable_microtask_checkpoint());
    let completed = rt
        .get_prop(&JsVal::Object(rt.global_obj), "done")
        .unwrap();
    assert!(matches!(completed, JsVal::Number(v) if v > 0.0 && v < 200.0));
    for _ in 0..64 {
        if !rt.has_active_animations() {
            break;
        }
        rt.tick_timers_and_raf();
    }
    assert_eq!(trace(&mut rt), "timer,done,next");
}

#[test]
fn visible_idle_page_does_not_drain_a_timer_storm_in_one_tick() {
    let mut rt = page();
    rt.eval_script(
        r#"
        var seen = [];
        for (let i = 0; i < 100; i++) {
          setTimeout(() => { seen.push(i); advanceClockMs(1); }, 0);
        }
        "#,
    )
    .unwrap();
    rt.tick_timers_and_raf();
    let first = trace(&mut rt);
    let count = first.split(',').filter(|s| !s.is_empty()).count();
    assert!(count > 0 && count < 40, "one tick drained {count} timers");
    let mut ticks = 1;
    while rt.has_active_animations() && ticks < 200 {
        rt.tick_timers_and_raf();
        ticks += 1;
    }
    let all = trace(&mut rt);
    let items: Vec<&str> = all.split(',').collect();
    assert_eq!(items.len(), 100);
    assert_eq!(items.first(), Some(&"0"));
    assert_eq!(items.last(), Some(&"99"));
    assert!(ticks > 2, "the storm finished in only {ticks} ticks");
}

#[test]
fn visible_raf_callbacks_share_the_frame_budget() {
    let mut rt = page();
    rt.eval_script(
        r#"
        var seen = [];
        for (let i = 0; i < 40; i++) {
          requestAnimationFrame(() => { seen.push(i); advanceClockMs(1); });
        }
        "#,
    )
    .unwrap();
    rt.tick_timers_and_raf();
    let count = trace(&mut rt).split(',').filter(|s| !s.is_empty()).count();
    assert!(count > 0 && count < 20, "one tick ran {count} rAF callbacks");
    let mut ticks = 1;
    while rt.has_active_animations() && ticks < 100 {
        rt.tick_timers_and_raf();
        ticks += 1;
    }
    assert_eq!(trace(&mut rt).split(',').count(), 40);
    assert!(ticks >= 4, "rAF burst finished in only {ticks} ticks");
}
