//! Offline WPT window runner for local .any.js and .window.js fixtures. Uses the upstream
//! testharness and the same VM, event queue and storage implementation as tabs.
//! Usage: cargo run --example wpt -- path/to/wpt IndexedDB [filename-prefix ...]
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal};
use ferrum_net::{CspPolicy, HttpClient, Url};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn eval(rt: &mut JsRuntime, code: &str) -> Result<String, String> {
    let v = rt.eval_script(code)?;
    Ok(rt.val_to_string(&v))
}
fn run(root: &Path, dir: &Path, file: &str, limit: Duration) -> Result<(bool, String), String> {
    let mut src = fs::read_to_string(dir.join(file)).map_err(|e| e.to_string())?;
    let path = dir
        .strip_prefix(root)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .replace('\\', "/");
    let port = std::env::var("WPT_LOCAL_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|p| *p != 0);
    let cross = matches!(path.as_str(), "service-workers/cache-storage" | "xhr")
        || path.starts_with("fetch/api/");
    if path == "xhr"
        && file.ends_with(".sub.any.js")
        && let Some(n) = port
    {
        // Use the alternate loopback hostname for the second origin.
        src = src
            .replace("nonexistent.{{host}}", "nonexistent.localhost")
            .replace("{{host}}", "127.0.0.1")
            .replace("{{ports[http][1]}}", &n.to_string())
            .replace("{{ports[http][0]}}", &n.to_string());
    }
    let host = if cross { "localhost" } else { "127.0.0.1" };
    let origin = port.map_or_else(
        || "https://web-platform.test".to_string(),
        |p| format!("http://{host}:{p}"),
    );
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><title>Window tests</title><body><div id=log></div>"),
        Url::parse(&format!("{origin}/{path}/{file}"))?,
        HttpClient::new(),
    );
    let connect = match port {
        Some(n) if path.starts_with("fetch/api/") || path == "xhr" => {
            format!("blob: data: 'self' http://127.0.0.1:{n}")
        }
        Some(n) if cross => format!("blob: 'self' http://127.0.0.1:{n}"),
        Some(_) if path == "fs" => "blob: data: 'self'".to_owned(),
        Some(_) => "blob: 'self'".to_owned(),
        None => "blob:".to_owned(),
    };
    rt.csp = Some(CspPolicy::parse(&format!(
        "default-src 'none'; script-src 'unsafe-eval'; connect-src {connect}; form-action 'none'"
    )));
    rt.set_global("__wpt_finished", JsVal::Bool(false));
    let include = |rt: &mut JsRuntime, p: PathBuf| -> Result<(), String> {
        let path = p
            .canonicalize()
            .map_err(|_| format!("missing helper {}", p.display()))?;
        if !path.starts_with(root) || !path.extension().is_some_and(|ext| ext == "js") {
            return Err("invalid fixture".into());
        }
        let mut body = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        if let Some(n) = port
            && cross
            && path == root.join("common/get-host-info.sub.js")
        {
            // Upstream WPT uses https origins on different hosts. Our
            // self-contained runner checks cross-origin Fetch over loopback
            // HTTP using localhost and 127.0.0.1. It does not test TLS.
            for key in [
                "http][0",
                "http][1",
                "https][0",
                "https][1",
                "https-public][0",
            ] {
                let field = format!("{{{{ports[{key}]}}}}");
                body = body.replace(&field, &n.to_string());
            }
            body = body
                .replace("{{host}}", host)
                .replace("{{domains[www2]}}", "127.0.0.1")
                .replace("{{hosts[alt][]}}", "127.0.0.1")
                .replace(
                    "HTTPS_REMOTE_ORIGIN: 'https://",
                    "HTTPS_REMOTE_ORIGIN: 'http://",
                );
        }
        rt.eval_script(&body)
            .map(|_| ())
            .map_err(|e| format!("{}: {e}", path.file_name().unwrap().to_string_lossy()))
    };
    // The .any.js Window wrapper normally supplies the GLOBAL predicates.
    rt.eval_script("self.GLOBAL={isWindow:()=>true,isWorker:()=>false,isShadowRealm:()=>false};")
        .map_err(|e| e.to_string())?;
    include(&mut rt, root.join("resources/testharness.js"))?;
    eval(
        &mut rt,
        r#"
        setup({output:false, explicit_timeout:true});
        globalThis.__wpt_results=[];
        add_result_callback(t=>__wpt_results.push([t.status,t.name,t.message||'']));
        add_completion_callback((tests,status)=>{
          __wpt_results.push(['suite',status.status,status.message||'']);
          globalThis.__wpt_finished=true;
        });
    "#,
    )?;
    for line in src.lines() {
        if let Some(meta) = line.trim().strip_prefix("// META:")
            && let Some(helper) = meta.trim().strip_prefix("script=")
        {
            // Same legacy URL rewrite as tools/serve/serve.py in WPT.
            let helper = match helper.trim() {
                "/resources/WebIDLParser.js" => "/resources/webidl2/lib/webidl2.js",
                other => other,
            };
            let p = if let Some(f) = helper.strip_prefix('/') {
                root.join(f)
            } else {
                dir.join(helper)
            };
            include(&mut rt, p)?;
        }
    }
    let script = rt.eval_script(&src);
    let load = rt.eval_script("window.dispatchEvent(new Event('load'))");
    let start = Instant::now();
    let mut complete = false;
    while start.elapsed() <= limit {
        rt.tick_timers_and_raf();
        if rt
            .get_prop(&JsVal::Object(rt.global_obj), "__wpt_finished")
            .is_ok_and(|v| v.to_bool())
        {
            complete = true;
            break;
        }
        if script.is_err() || load.is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let ok = complete
        && script.is_ok()
        && load.is_ok()
        && eval(
            &mut rt,
            "__wpt_results.length>1 && __wpt_results.every(([s,n])=>s===0||s==='suite'&&n===0)",
        )? == "true";
    let mut info = eval(&mut rt, "JSON.stringify(__wpt_results)")?;
    if !ok {
        if let Err(e) = script {
            info.push_str(&format!(" SCRIPT {e}"))
        }
        if let Err(e) = load {
            info.push_str(&format!(" LOAD {e}"))
        }
        if !complete {
            info.push_str(" INCOMPLETE")
        }
        for entry in rt.console.iter().take(6) {
            info.push_str(" LOG ");
            info.extend(entry.text.chars().take(500));
        }
    }
    Ok((ok, info))
}
fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().expect("WPT root"))
        .canonicalize()
        .expect("WPT checkout");
    let folder = args.next().expect("suite");
    let dir = root.join(&folder).canonicalize().expect("suite directory");
    assert!(dir.starts_with(&root));
    let prefixes: Vec<_> = args.collect();
    let limit = Duration::from_millis(
        std::env::var("WPT_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3000),
    );
    let mut files: Vec<_> = dir
        .read_dir()
        .unwrap()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|ty| ty.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            (if folder == "webstorage" {
                name.ends_with(".window.js")
            } else {
                name.ends_with(".any.js")
            }) && (prefixes.is_empty() || prefixes.iter().any(|p| name.starts_with(p)))
        })
        .collect();
    // Only run scripts that opt into the Window environment. A test
    // restricted to a different global can otherwise pass spuriously.
    files.retain(|file| {
        if folder == "webstorage"
            && matches!(
                file.as_str(),
                "inherited-origin.window.js"
                    | "localstorage-cross-origin-iframe.https.window.js"
                    | "storage_local_window_open.window.js"
                    | "storage_session_window_noopener.window.js"
                    | "storage_session_window_open.window.js"
                    | "storage_session_window_reopen.window.js"
            )
        {
            eprintln!("excluded fixture requiring multiple browsing contexts {file}");
            return false;
        }
        let Ok(src) = fs::read_to_string(dir.join(file)) else {
            return true;
        };
        if src.lines().any(|l| l.trim().starts_with("// META: pac=")) {
            eprintln!("excluded proxy-only fixture {file}");
            return false;
        }
        let allowed = src
            .lines()
            .filter_map(|line| line.trim().strip_prefix("// META:"))
            .filter_map(|meta| meta.trim().strip_prefix("global="))
            .all(|list| list.split(',').any(|name| name.trim() == "window"));
        if !allowed {
            eprintln!("excluded non-Window fixture {file}");
        }
        allowed
    });
    files.sort();
    let mut good = 0;
    for file in &files {
        let (ok, info) = run(&root, &dir, file, limit).unwrap_or_else(|err| (false, err));
        good += usize::from(ok);
        println!(
            "{}\t{}\t{}",
            file,
            if ok { "PASS" } else { "FAIL" },
            info.replace(['\n', '\r', '\t'], " ")
        );
    }
    eprintln!("{good}/{} files", files.len());
    if good != files.len() || files.is_empty() {
        std::process::exit(1)
    }
}
