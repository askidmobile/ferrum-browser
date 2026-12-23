//! Single-script runner for tools/js_diff.py corpus mode. Evaluates one file
//! in a fresh runtime and reports the completion value or the thrown error
//! on the first stdout line, followed by the captured console text. An
//! unknown FERRUM_QUICK_MODE aborts instead of silently running `auto`.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, parser::parse_script};
use ferrum_net::{HttpClient, Url};

fn main() {
    if let Ok(value) = std::env::var("FERRUM_QUICK_MODE")
        && ferrum_js::vm::QuickMode::parse(&value).is_none()
    {
        eprintln!("Unknown FERRUM_QUICK_MODE value '{value}' (expected auto, off or force)");
        std::process::exit(78);
    }
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: js_run <script.js> [steps]");
        std::process::exit(2);
    };
    let steps = args
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=250_000_000).contains(n))
        .unwrap_or(10_000_000);
    let source = match std::fs::read_to_string(&path) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(2);
        }
    };
    let script = match parse_script(&source) {
        Err(e) => {
            println!("throw SyntaxError: {e}");
            return;
        }
        Ok(script) => script,
    };
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html>"),
        Url::parse("https://corpus.invalid/").unwrap(),
        HttpClient::new(),
    );
    let result = rt.eval_parsed(&script, steps);
    // Each drain checkpoint is bounded (4096 jobs), so scripts queuing more
    // continuations need several rounds; keep draining until the queues are
    // idle and report a script that never settles instead of silently
    // comparing an unexecuted tail.
    let mut rounds = 0;
    while rt.has_pending_jobs() && rounds < 1024 {
        rt.drain_microtasks();
        rounds += 1;
    }
    if rt.has_pending_jobs() {
        eprintln!("warning: {path}: microtasks did not settle after {rounds} drain rounds");
    }
    match result {
        Ok(value) => println!("ok {}", rt.val_to_string(&value)),
        Err(e) => println!("throw {}", rt.format_console_val(&e, 0)),
    }
    for entry in &rt.console {
        println!("log {}", entry.text);
    }
    // The coverage summary goes to stderr: stdout is the compared protocol.
    if ferrum_js::vm::coverage_enabled() {
        eprintln!(
            "{}",
            ferrum_js::vm::format_coverage(&ferrum_js::vm::take_coverage())
        );
    }
}
