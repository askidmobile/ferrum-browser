use ferrum_js::{JsRuntime, StorageNamespace};
use ferrum_net::{HttpClient, Url};
use std::time::{Duration, Instant};
pub fn realm(p: &StorageNamespace, origin: &str, top: &str) -> JsRuntime {
    let mut rt = JsRuntime::new(
        ferrum_html::parse_html("<body>"),
        Url::parse(origin).unwrap(),
        HttpClient::new(),
    );
    rt.connect_storage(p, &StorageNamespace::default(), &Url::parse(top).unwrap());
    js(&mut rt, "var log=[],done=false;");
    rt
}
pub const A: &str = "https://a.example.org/";
pub const B: &str = "https://top.example.net/";
pub fn js(rt: &mut JsRuntime, s: &str) -> String {
    let value = rt.eval_script(s).unwrap_or_else(|e| panic!("{e}\n{s}"));
    rt.val_to_string(&value)
}
pub fn until(rt: &mut JsRuntime, condition: &str) {
    let start = Instant::now();
    for _ in 0..2000 {
        rt.tick_timers_and_raf();
        if js(rt, condition) == "true" {
            return;
        }
        if start.elapsed() > Duration::from_secs(4) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let log = js(rt, "log.join('|')");
    let errors: Vec<_> = rt.console.iter().map(|e| e.text.clone()).collect();
    panic!("timeout waiting for {condition}: {log} {errors:?}");
}
