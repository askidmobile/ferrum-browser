use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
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
