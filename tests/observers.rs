use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal};
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html(
            r#"<!doctype html><body><div id="root"><p class="before">text</p><b>last</b></div></body>"#,
        ),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, source: &str) -> String {
    match rt.eval_script(source) {
        Ok(v) => rt.val_to_string(&v),
        Err(err) => panic!("{err} in {source}"),
    }
}

#[test]
fn observer_orders_jobs_and_batches_mutations_across_garbage_collection() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
      var root=document.getElementById("root"), p=root.firstChild, out=[];
      var observer=new MutationObserver(function(records,self){
        out.push(this===self && self===observer && records[0] instanceof MutationRecord);
        out.push(records.map(r=>[r.type,r.attributeName,r.oldValue].join(":")).join("/"));
        if(records.length>1) p.className="inside";
      });
      observer.observe(root,{attributeOldValue:true,attributeFilter:["class"],characterDataOldValue:true,subtree:true})
    "#,
    );
    rt.collect_garbage();
    eval(
        &mut rt,
        r#"
      Promise.resolve().then(()=>out.push("before"));
      p.className="one";
      p.setAttribute("data-z","ignored");
      queueMicrotask(()=>out.push("after"));
      p.className="two";
      p.firstChild.data="new";
      out.push("sync");
    "#,
    );
    assert_eq!(
        eval(&mut rt, "out.join('|')"),
        "sync|before|true|attributes:class:before/attributes:class:one/characterData::text|after|true|attributes:class:two"
    );
}

#[test]
fn fragment_and_replacement_use_stable_node_lists_and_sibling_references() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var root=document.querySelector('div'), p=root.firstChild, b=root.lastChild;
        var chosen=[], observer=new MutationObserver(records=>chosen.push('unexpected'));
        var frag=document.createDocumentFragment();
        frag.append(document.createElement('i'),document.createTextNode("hello"));
        observer.observe(frag,{childList:true});observer.observe(root,{childList:true});
        root.insertBefore(frag,b);
        var batch=observer.takeRecords();
        var r=batch[1];
        chosen.push(batch.length,batch[0].target===frag,batch[0].removedNodes.length,
            r.addedNodes instanceof NodeList,r.addedNodes.item(1).data,r.previousSibling===p,r.nextSibling===b);
        root.innerHTML='<em>A</em><strong>B</strong>';
        var more=observer.takeRecords();
        chosen.push(more.length,more[0].removedNodes.length,more[0].addedNodes.length,
               more[0].previousSibling===null,more[0].nextSibling===null,r.addedNodes.length);
        observer.disconnect();
        root.remove();
        chosen.join()
    "#
        ),
        "2,true,2,true,hello,true,true,1,4,2,true,true,2"
    );
    assert_eq!(eval(&mut rt, "chosen.length"), "13");
}

#[test]
fn options_take_records_transient_subtrees_and_disconnect() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        var root=document.querySelector('div'), p=root.firstChild, out=[];
        var o=new MutationObserver(records=>out.push(records.map(r=>r.type).join()));
        for (var bad of [{},{attributes:false,attributeFilter:[],childList:true},{characterData:false,characterDataOldValue:true}]) {
            try{o.observe(root,bad)}catch(e){out.push(e.name)}
        }
        o.observe(root,{childList:true,attributes:true,subtree:true});
        p.remove();p.id="detached";
    "#,
    );
    eval(&mut rt, "p.id='outside';root.id='new-root';o.disconnect()");
    assert_eq!(
        eval(&mut rt, "out.join('|')"),
        "TypeError|TypeError|TypeError|childList,attributes"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        o.observe(p,{attributes:true});o.observe(p,{attributeOldValue:true});
        p.id='twice';
        var records=o.takeRecords();
        [records.length,records[0].oldValue,o.takeRecords().length].join()
    "#
        ),
        "1,outside,0"
    );
}

#[test]
fn records_deduplicate_ancestors_and_monitor_character_data() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
       var root=document.querySelector('div'), text=root.firstChild.firstChild;
       var o=new MutationObserver(()=>{});
       o.observe(root,{subtree:true,characterData:true});
       o.observe(text,{characterDataOldValue:true});
       text.textContent='new';
       text.nodeValue=null;
       var r=o.takeRecords();
       [r.length,r[0].oldValue,r[1].oldValue,r[1].target===text,text.length].join()
    "#
        ),
        "2,text,new,true,0"
    );
}

#[test]
fn observer_delivery_is_buffered_ordered_and_tracks_clearing() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var data={k:42}, mark=performance.mark("one",{startTime:5,detail:data});data.k=99;
        var log=[], performanceObserver=new PerformanceObserver((list,observer)=>{
          log.push(list instanceof PerformanceObserverEntryList,observer===performanceObserver,
            list.getEntries().map(x=>x.name).join('/'),list.getEntriesByType("mark")[0].detail.k);
        });
        performanceObserver.observe({type:"mark",buffered:true});
        performanceObserver.observe({type:"measure"});
        performance.mark("two",{startTime:10});
        var span=performance.measure("elapsed","one","two");
        [mark instanceof PerformanceMark,span instanceof PerformanceMeasure,span.startTime,span.duration,
          performance.getEntriesByName("elapsed").length,log.length].join()
    "#
        ),
        "true,true,5,5,1,0"
    );
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "log.join()"), "true,true,one/elapsed/two,42");
    assert_eq!(
        eval(
            &mut rt,
            r#"
        performance.clearMeasures();
        performance.clearMarks("two");
        performance.mark("three");
        var pending=performanceObserver.takeRecords();
        performanceObserver.disconnect();
        [performance.getEntriesByType("mark").length,performance.getEntriesByType("measure").length,pending[0].name].join()
    "#
        ),
        "2,0,three"
    );
    assert!(
        rt.eval_script("performance.measure('no','missing')")
            .is_err()
    );
}

#[test]
fn wall_and_document_timestamps_survive_collection_and_negative_marks_stay_invalid() {
    use std::time::{Duration, Instant};
    let mut rt = runtime();
    rt.navigation_clock(Instant::now() - Duration::from_secs(1), None);
    eval(
        &mut rt,
        r#"
        const clock = window.performance, origin = clock.timeOrigin;
        const navigation = clock.getEntriesByType("navigation")[0];
        const timings = {};
        function stamp(name, t) {
            const wall = t || (clock.timing.navigationStart + clock.now());
            timings[name] = wall;
            return wall - origin;
        }
        for (let i=0; i<16; ++i) {
            const name = "stage-"+i;
            clock.mark(name, {startTime:stamp(name, 0)});
        }
        "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            const restored = JSON.parse(JSON.stringify(timings));
            let caught = false;
            try {
                clock.mark("fallback", {startTime:navigation.startTime-origin});
            } catch (e) {
                caught = e instanceof TypeError;
                clock.mark("fallback");
            }
            const marks = clock.getEntriesByType("mark");
            [clock === window.performance, origin > 1e12, navigation.startTime,
             Date.now() > 1e12, (new Date).getTime() > 1e12,
             Object.keys(restored).every(k => restored[k] === timings[k] && restored[k] >= origin),
             marks.every(e => e.startTime >= 0 && e.startTime <= clock.now()+0.01),
             caught, marks.length].join()
            "#,
        ),
        "true,true,0,true,true,true,true,true,17"
    );
}

#[test]
fn user_timing_converts_numeric_objects_once_and_preserves_thrown_errors() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            const log = [];
            const mark = performance.mark("record", {
                get detail() {log.push("detail");return {n:7}},
                get startTime() {log.push("start");return {valueOf(){log.push("value");return 2.5}}}
            });
            const standalone = new PerformanceMark("standalone", {startTime:new Date(17)});
            const measure = performance.measure("interval", {
                get duration(){log.push("duration");return new Number(4)},
                get start(){log.push("from");return "record"},
                get end(){log.push("to")}
            });
            let invalid = 0;
            for (const startTime of [-1, new Date(-1), NaN, Infinity, 2n, Symbol()]) {
                try {performance.mark("invalid", {startTime})}
                catch (e) {if (e instanceof TypeError) ++invalid}
            }
            for (const run of [
                () => performance.mark("bad", 1),
                () => performance.measure("bad", {detail:5}),
                () => performance.measure("bad", {start:0,duration:-1})
            ]) {
                try {run()} catch (e) {if (e instanceof TypeError) ++invalid}
            }
            try {
                performance.mark("conversion", {startTime:{valueOf(){throw new RangeError()}}});
            } catch (e) {log.push(e.name)}
            try {
                performance.mark({toString(){throw new URIError()}});
            } catch (e) {log.push(e.name)}
            [log.join(), mark.startTime, mark.detail.n, standalone.startTime, measure.duration,
             performance.measure("until", {}, "record").duration,
             invalid, performance.getEntriesByType("mark").length].join("|")
            "#,
        ),
        "detail,start,value,duration,to,from,RangeError,URIError|2.5|7|17|4|2.5|9|1"
    );
}

#[test]
fn named_navigation_milestones_use_relative_time_and_reject_missing_events() {
    use std::time::{Duration, Instant};
    let mut rt = runtime();
    rt.navigation_clock(Instant::now() - Duration::from_secs(1), None);
    rt.navigation_event("domInteractive");
    assert_eq!(
        eval(
            &mut rt,
            r#"
            const timing = performance.timing;
            const span = performance.measure("startup","navigationStart","domInteractive");
            const out = [span.startTime,
                Math.abs(span.duration-(timing.domInteractive-timing.navigationStart)) < 0.01,
                performance.measure("parsing", "domLoading").startTime > 0];
            for (const f of [
                () => performance.mark("navigationStart"),
                () => performance.measure("load", "loadEventEnd"),
                () => performance.measure("size", "responseStatus")
            ]) {
                try {f()} catch(e) {out.push(e instanceof DOMException, e.name)}
            }
            out.join()
            "#,
        ),
        "0,true,true,true,SyntaxError,true,InvalidAccessError,true,SyntaxError"
    );
    rt.navigation_event("loadEventEnd");
    assert_eq!(
        eval(
            &mut rt,
            "performance.measure('loaded', 'loadEventEnd').startTime > 0"
        ),
        "true"
    );
}

#[test]
fn post_frame_delivery_keeps_brief_intersections_and_allows_take_records() {
    use std::time::Duration;
    let mut rt = JsRuntime::new(
        parse_html(
            r#"<!doctype html><body style='margin:0;height:3000px'>
        <div id='target' style='position:absolute;top:800px;width:30px;height:40px'></div>"#,
        ),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    rt.use_post_frame_intersections();
    rt.viewport_size = (600., 400.);
    rt.eval_script(
        r#"
        var seen=0,log=[], times=[];
        const ob=new IntersectionObserver(entries=>{
            seen++;
            for (const e of entries){log.push(e.isIntersecting);times.push(e.time)}
        });
        ob.observe(document.getElementById('target'));
    "#,
    )
    .unwrap();
    for y in [0., 600., 1200.] {
        rt.scroll_pos = (0., y);
        rt.view_changed();
        rt.tick_scroll_presentation();
        rt.start_instant -= Duration::from_millis(15);
    }
    assert_eq!(eval(&mut rt, "String(seen)"), "0");
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "[seen,log,times[2]-times[0]>=25].join()"),
        "1,false,true,false,true"
    );
    rt.scroll_pos = (0., 600.);
    rt.view_changed();
    rt.tick_scroll_presentation();
    assert_eq!(eval(&mut rt, "ob.takeRecords().length"), "1");
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "String(seen)"), "1");
}

#[test]
fn a_resize_chain_yields_between_layout_passes_without_losing_observations() {
    let mut rt = JsRuntime::new(
        parse_html("<div id=a><div id=b><div id=c><div id=d>test</div></div></div></div>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    rt.use_post_frame_intersections();
    eval(
        &mut rt,
        r#"
        const ids=['a','b','c','d'], changes=[];
        const resize = new ResizeObserver(entries => {
            for(const e of entries) changes.push(e.target.id);
            const next = document.getElementById(ids[changes.length]);
            if (next) {
                next.style.height = (30 + changes.length) + 'px';
                resize.observe(next);
            }
        });
        document.getElementById('a').style.height='150px';
        resize.observe(document.getElementById('a'));
    "#,
    );
    rt.tick_timers_and_raf();
    let first = eval(&mut rt, "changes.join()");
    assert!(matches!(first.as_str(), "a" | "a,b"), "{first}");
    for _ in 0..6 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(eval(&mut rt, "changes.join()"), "a,b,c,d");
}

#[test]
fn observer_storm_fits_frame_budget_and_settles_without_repeating_entries() {
    let mut html = String::from(
        r#"<!doctype html><style>
        body { margin: 0; }
        .card { width: 40px; height: 12px; background: rgb(255,255,255); }
        .card.hi { background: rgb(230,240,255); }
        </style><div id="host">"#,
    );
    for i in 0..60 {
        html.push_str(&format!("<div class='card' id='c{i}'></div>"));
    }
    html.push_str("</div>");
    let doc = parse_html(&html);
    let mut rt = JsRuntime::new(
        doc,
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    rt.set_global_fn("advanceClockMs", |rt, _, args| {
        let ms = match args.first() {
            Some(JsVal::Number(n)) => n.clamp(0.0, 1000.0),
            _ => 1.0,
        };
        rt.start_instant -= std::time::Duration::from_secs_f64(ms / 1000.0);
        Ok(JsVal::Undefined)
    });
    eval(
        &mut rt,
        r#"
        window.__entries = 0;
        window.__runs = 0;
        for (let i = 0; i < 60; i++) {
            const card = document.getElementById('c' + i);
            new ResizeObserver(entries => {
                window.__runs++;
                window.__entries += entries.length;
                for (const e of entries) e.target.classList.toggle('hi');
                advanceClockMs(1);
            }).observe(card);
        }
        "#,
    );
    // One tick must not drain the whole observer queue: callbacks share the
    // frame budget between themselves.
    rt.tick_timers_and_raf();
    let first_runs: usize = eval(&mut rt, "String(window.__runs)").parse().unwrap();
    assert!(
        first_runs > 0 && first_runs < 60,
        "one observer tick must share the budget, ran {first_runs}/60"
    );
    // Every queued callback still reaches the page on later frames.
    for _ in 0..16 {
        if eval(&mut rt, "String(window.__entries)") == "60" {
            break;
        }
        rt.tick_timers_and_raf();
    }
    assert_eq!(eval(&mut rt, "String(window.__entries)"), "60");
    assert_eq!(eval(&mut rt, "String(window.__runs)"), "60");
    assert_eq!(
        eval(&mut rt, "String(document.querySelectorAll('.card.hi').length)"),
        "60"
    );
    // The toggles are paint-only, so no new size change may keep the storm
    // alive: callbacks stop after the initial batch.
    for _ in 0..4 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(eval(&mut rt, "String(window.__runs)"), "60");
    assert_eq!(eval(&mut rt, "String(window.__entries)"), "60");
}
