use super::*;
use ferrum_html::parse_html;

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}
fn execute(rt: &mut JsRuntime, script: &str) -> String {
    let value = rt.eval_script(script).unwrap();
    rt.val_to_string(&value)
}
fn enqueue(rt: &mut JsRuntime, script: &str) {
    // Leave the jobs in the queue to use a deliberately short checkpoint.
    rt.draining = true;
    rt.eval_script(script).unwrap();
    rt.draining = false;
}

#[test]
fn exhaustion_does_not_reject_later_jobs_or_hide_a_script_timeout() {
    let mut rt = runtime();
    enqueue(
        &mut rt,
        r#"
        var calls = [];
        Promise.resolve().then(() => { while(true){} }).catch(() => calls.push("catch"));
        Promise.resolve().then(() => calls.push("later"));
    "#,
    );
    rt.step_budget = 0;
    rt.checkpoint(100);
    assert_eq!(rt.step_budget, 0);
    assert!(!rt.microtasks.is_empty());
    rt.collect_garbage();
    rt.checkpoint(2000);
    assert_eq!(execute(&mut rt, "calls.join(',')"), "later,catch");
    let loop_script = parse_script("while(true){}").unwrap();
    assert!(rt.eval_parsed(&loop_script, 40).is_err());
    assert_eq!(rt.step_budget, 0);
}

#[test]
fn observers_resume_once_in_registration_order_after_interrupt() {
    let mut rt = runtime();
    enqueue(
        &mut rt,
        r#"
        var counts=[], target=document.body;
        var first=new MutationObserver(()=>{ target.removeAttribute("foo"); while(true){} });
        first.observe(target,{attributes:true});
        for (let id of [1,2]) new MutationObserver(list=>counts.push(id+":"+list.length)).observe(target,{attributes:true});
        target.setAttribute("foo","a");
    "#,
    );
    rt.checkpoint(90);
    assert!(rt.doc.mutations.busy());
    rt.collect_garbage();
    execute(&mut rt, "first.disconnect()");
    assert_eq!(execute(&mut rt, "counts.join(',')"), "1:2,2:2");
}

#[test]
fn queued_custom_element_callbacks_survive_an_exhausted_script() {
    let mut rt = runtime();
    execute(
        &mut rt,
        r#"
        var calls=[];
        class Item extends HTMLElement {
            connectedCallback(){
                if (this.id==="slow") {while (true){}}
                calls.push(this.id);
            }
        }
        customElements.define("x-item",Item);
        var items = ["slow","one","two"].map(id => {
            let x = document.createElement("x-item");
            x.id = id;
            return x;
        });
    "#,
    );
    let script = parse_script("document.body.append(...items)").unwrap();
    let _ = rt.eval_parsed(&script, 150);
    assert!(rt.doc.pending_reactions());
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert!(!rt.doc.pending_reactions());
    assert_eq!(execute(&mut rt, "calls.join(',')"), "one,two");
}
