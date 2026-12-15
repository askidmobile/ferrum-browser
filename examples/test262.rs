//! Script and module worker for tools/test262.py. Names are virtual archive
//! paths only. Neither the filesystem nor a server supplies module sources.
//! Only the syntax trees of unmodified harness scripts are reused.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal, ast::JsStmt, parser::parse_script};
use ferrum_net::{CspPolicy, HttpClient, Url};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::rc::Rc;

const MAX_RECORD: usize = 2 * 1024 * 1024;
const DEFAULT_STEPS: usize = 1_000_000;
type Harness = HashMap<String, Result<Vec<JsStmt>, String>>;
type Fixtures = Rc<HashMap<String, Vec<u8>>>;
struct Case<'a> {
    includes: &'a str,
    phase: &'a str,
    expected: &'a str,
    source: &'a str,
    module: bool,
    path: &'a str,
}

fn run(harness: &Harness, fixtures: &Fixtures, case: Case<'_>, steps: usize) -> Result<(), String> {
    let Case {
        includes,
        phase,
        expected,
        source,
        module,
        path,
    } = case;
    let script = if module {
        JsRuntime::parse_conformance_module(source).map(|_| vec![])
    } else {
        parse_script(source)
    };
    if phase == "parse" {
        return match script {
            Err(e)
                if expected == "SyntaxError"
                    && !e.contains("depth limit")
                    && !e.contains("stack") =>
            {
                Ok(())
            }
            Err(e) => Err(format!("unexpected parse error: {e}")),
            Ok(_) => Err("parsed invalid source".into()),
        };
    }
    let script = script.map_err(|e| format!("parse: {e}"))?;
    let mut rt = JsRuntime::new_conformance(
        parse_html("<!doctype html>"),
        Url::parse(&format!("https://test262.invalid/{path}"))?,
        HttpClient::new(),
    );
    let mut sources = fixtures.clone();
    if source.contains(path.rsplit('/').next().unwrap_or(path)) {
        Rc::make_mut(&mut sources).insert(path.into(), source.as_bytes().to_vec());
    }
    rt.set_conformance_modules(sources);
    let host = rt.alloc_plain_obj();
    rt.set_native_method(host, "detachArrayBuffer", |rt, _, args| {
        if let Some(&JsVal::Object(id)) = args.first()
            && rt.detach_array_buffer(id)
        {
            return Ok(JsVal::Undefined);
        }
        Err(rt.throw_str("TypeError: expected transferable ArrayBuffer"))
    });
    if source.contains("$262.agent")
        || path.starts_with("built-ins/Atomics/")
        || source.contains("CanBlockIsTrue")
    {
        rt.enable_test_agents(host, !source.contains("CanBlockIsFalse"));
    }
    rt.set_global("$262", JsVal::Object(host));
    // The harness may print diagnostics. Keep stdout reserved for the
    // worker protocol and give each test its own bounded log.
    rt.set_global_fn("print", |rt, _, args| {
        if rt.console.len() < 256 {
            let text = args
                .iter()
                .take(16)
                .map(|v| rt.val_to_string(v).chars().take(512).collect::<String>())
                .collect::<Vec<_>>()
                .join(" ");
            rt.console.push(ferrum_js::ConsoleEntry {
                level: ferrum_js::LogLevel::Log,
                text,
            });
        }
        Ok(JsVal::Undefined)
    });
    rt.csp = Some(CspPolicy::parse(
        "default-src 'none'; script-src 'unsafe-eval'; connect-src 'none'; form-action 'none'",
    ));
    for name in includes.split(',').filter(|name| *name != "-") {
        let statements = harness
            .get(name)
            .ok_or_else(|| format!("harness missing {name}"))?
            .as_ref()
            .map_err(|e| format!("harness {name}: {e}"))?;
        if let Err(e) = rt.eval_parsed(statements, steps) {
            return Err(format!("harness {name}: {}", rt.format_console_val(&e, 0)));
        }
    }
    let ctor = if matches!(phase, "runtime" | "resolution") {
        let object = JsVal::Object(rt.global_obj);
        let value = rt
            .get_prop(&object, expected)
            .map_err(|_| "unavailable exception class")?;
        if !matches!(value, JsVal::Object(_)) {
            return Err("unavailable exception class".into());
        }
        Some(value)
    } else {
        None
    };
    let result = if module {
        match rt.link_conformance_module(source) {
            Err(e) if phase == "resolution" => Err(e),
            Err(e) => return Err(format!("resolution: {}", rt.format_console_val(&e, 0))),
            Ok(_) if phase == "resolution" => Ok(JsVal::Undefined),
            Ok(id) => {
                let started = std::time::Instant::now();
                loop {
                    match rt.poll_conformance_module(id) {
                        Ok(true) => break Ok(JsVal::Undefined),
                        Err(e) => break Err(e),
                        Ok(false) => {}
                    }
                    if started.elapsed() > std::time::Duration::from_millis(250)
                        || !rt.has_active_animations()
                    {
                        return Err("module did not complete".into());
                    }
                    if !rt.tick_timers_and_raf() {
                        std::thread::sleep(std::time::Duration::from_millis(1))
                    }
                }
            }
        }
    } else {
        rt.eval_conformance_case(&script, steps)
    };
    match result {
        Ok(_) if ctor.is_some() => Err(format!("expected {expected}")),
        Ok(_) if phase == "async" => finish_async(
            &mut rt,
            path.starts_with("built-ins/Atomics/") || source.contains("$262.agent"),
        ),
        Ok(_) => Ok(()),
        Err(e) => {
            if rt.step_budget == 0 {
                return Err("instruction budget".into());
            }
            if let Some(ctor) = ctor
                && matches!(e, JsVal::Object(_))
                && rt
                    .get_prop(&e, "constructor")
                    .is_ok_and(|c| c.strict_eq(&ctor))
            {
                return Ok(());
            }
            Err(format!("threw: {}", rt.format_console_val(&e, 0)))
        }
    }
}

// A fulfilled return value is not an async pass. Use Test262's own
// doneprintHandle.js, including its failure marker and repeated calls.
fn finish_async(rt: &mut JsRuntime, concurrent: bool) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    loop {
        let mut done = 0;
        for entry in &rt.console {
            if entry.text == "Test262:AsyncTestComplete" {
                done += 1;
            }
            if let Some(failure) = entry.text.strip_prefix("Test262:AsyncTestFailure:") {
                return Err(format!("async: {failure}"));
            }
        }
        if done > 1 {
            return Err("multiple async completions".into());
        }
        if done == 1 {
            return Ok(());
        }
        let deadline = if concurrent {
            Duration::from_secs(12)
        } else {
            Duration::from_millis(125)
        };
        if (!concurrent && !rt.has_active_animations()) || start.elapsed() > deadline {
            return Err("async did not complete".into());
        }
        if !rt.tick_timers_and_raf() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn main() -> io::Result<()> {
    #[cfg(windows)]
    if let Err(e) = ferrum_platform::worker::limit_worker_memory(512 * 1024 * 1024) {
        eprintln!("Unable to limit test worker memory: {e}");
        std::process::exit(78);
    }
    let steps = std::env::args()
        .nth(1)
        .map(|s| {
            s.parse::<usize>()
                .ok()
                .filter(|n| (1..=250_000_000).contains(n))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid instruction limit")
                })
        })
        .transpose()?
        .unwrap_or(DEFAULT_STEPS);
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut harness = Harness::new();
    let mut fixtures = Fixtures::default();
    let mut total = 0usize;
    let mut line = String::new();
    while input.read_line(&mut line)? > 0 {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid test frame");
        let mut fields = line.split_ascii_whitespace();
        let tag = fields.next().ok_or_else(bad)?;
        let len: usize = fields
            .next()
            .and_then(|s| s.parse().ok())
            .filter(|&v| v <= MAX_RECORD)
            .ok_or_else(bad)?;
        let mut bytes = vec![0; len];
        std::io::Read::read_exact(&mut input, &mut bytes)?;
        if tag == "fixture" {
            let name = fields.next().ok_or_else(bad)?;
            total = total
                .checked_add(bytes.len() + name.len())
                .ok_or_else(bad)?;
            if total > 16 * 1024 * 1024 || fixtures.len() >= 4096 {
                return Err(bad());
            }
            Rc::make_mut(&mut fixtures).insert(name.to_owned(), bytes);
            line.clear();
            continue;
        }
        let source = std::str::from_utf8(&bytes).map_err(|_| bad())?;
        if tag == "include" {
            let name = fields.next().ok_or_else(bad)?;
            harness.insert(name.to_owned(), parse_script(source));
        } else {
            let phase = fields.next().ok_or_else(bad)?;
            let expected = fields.next().ok_or_else(bad)?;
            let includes = fields.next().ok_or_else(bad)?;
            let module = fields.next().ok_or_else(bad)? == "module";
            let path = fields.next().ok_or_else(bad)?;
            let case = Case {
                includes,
                phase,
                expected,
                source,
                module,
                path,
            };
            let status: String = match run(&harness, &fixtures, case, steps) {
                Ok(()) => "PASS".into(),
                Err(s) => s
                    .chars()
                    .take(360)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect(),
            };
            writeln!(out, "{tag}\t{status}")?;
            out.flush()?;
        }
        line.clear();
    }
    Ok(())
}
