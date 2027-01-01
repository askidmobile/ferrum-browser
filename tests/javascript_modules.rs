mod common;
use common::{response, server};
use ferrum_browser::app::BrowserApp;
use ferrum_js::LogLevel;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};
struct Page {
    app: BrowserApp,
    win: PlatformWindow,
}
impl Page {
    fn open(url: &str) -> Self {
        let mut page = Self {
            app: BrowserApp::new_isolated(900, 680, Some(url)),
            win: PlatformWindow::new_headless(WindowConfig {
                width: 900,
                height: 680,
                ..Default::default()
            }),
        };
        page.tick();
        page
    }
    fn tick(&mut self) {
        let start = Instant::now();
        let mut idle = 0;
        while idle < 6 {
            self.app.tick(&mut self.win);
            let tab = self.app.cur_tab_mut();
            if tab.is_loading() || tab.js.as_ref().is_some_and(|rt| rt.has_pending_requests()) {
                idle = 0;
            } else {
                idle += 1;
            }
            if let Some(rt) = &mut tab.js {
                rt.collect_garbage();
            }
            assert!(
                start.elapsed() < Duration::from_secs(7),
                "stalled: {:?}",
                self.errors()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn eval(&mut self, expr: &str) -> String {
        let rt = self.app.cur_tab_mut().js.as_mut().unwrap();
        let v = rt.eval_script(expr).unwrap();
        rt.val_to_string(&v)
    }
    fn errors(&self) -> Vec<String> {
        self.app
            .cur_tab()
            .js
            .as_ref()
            .unwrap()
            .console
            .iter()
            .filter(|c| matches!(c.level, LogLevel::Error))
            .map(|c| c.text.clone())
            .collect()
    }
}
fn site(
    count: usize,
    serve: impl Fn(&str) -> &'static str + Send + Sync + 'static,
) -> (String, std::thread::JoinHandle<()>) {
    server(count, move |req| {
        let path = req.split_whitespace().nth(1).unwrap();
        if path == "/favicon.ico" {
            return response("204 No Content", "", "");
        }
        let mime = if path == "/" {
            "text/html"
        } else {
            "text/javascript; charset=UTF-8"
        };
        response("200 OK", &format!("Content-Type: {mime}\r\n"), serve(path))
    })
}

#[test]
fn module_graph_scopes_namespace_live_bindings_and_order() {
    let (url, worker) = site(5, |path| match path {
        "/" => {
            r#"<!doctype html>
        <script>var log='';document.addEventListener('DOMContentLoaded',()=>log+='D');</script>
        <script type="importmap">{"imports":{"app/":"/build/"}}</script>
        <script type="module" src="/build/app.js" onload="log+='L'"></script>
        <script nomodule>log+='fail';</script>
        <script>log+='A';</script>
        <script type="module">
          import {value} from 'app/shared.js';
          import * as data from './build/index.js';
          window.log+=value+':'+data.count;
        </script>"#
        }
        "/build/app.js" => {
            r#"
            import increment, {count as number} from "./index.js";
            import * as api from "./shared.js";
            var localName = 60;
            window.log+=number;
            increment();
            window.log+=number+':'+api.value;
            window.check=import.meta.url;
            window.moduleScript=document.currentScript;
            try{number=6}catch(e){window.log+='R'}
        "#
        }
        "/build/index.js" => r#"export {value as count, default} from "./shared.js";"#,
        "/build/shared.js" => {
            r#"window.log+='B';export let value=2;export default function inc(){value++;}"#
        }
        _ => panic!("unexpected path {path}"),
    });
    let mut p = Page::open(&url);
    assert!(p.errors().is_empty(), "{:?}", p.errors());
    assert_eq!(p.eval("log"), "AB23:3RL3:3D");
    assert_eq!(
        p.eval("typeof localName+':'+moduleScript"),
        "undefined:null"
    );
    assert_eq!(p.eval("check"), format!("{url}/build/app.js"));
    worker.join().unwrap();
    let calls = p
        .app
        .cur_tab()
        .net_logs
        .iter()
        .filter(|r| r.url.ends_with("shared.js"))
        .count();
    assert_eq!(calls, 1);
}

#[test]
fn cyclic_functions_and_dynamic_import_resume_after_top_level_await() {
    let (url, worker) = site(5, |path| match path {
        "/" => r#"<!doctype html><script type="module" src="/a.js"></script>"#,
        "/a.js" => {
            r#"import {answer} from './b.js';
            export function base(){return 40}
            window.output=await Promise.resolve(answer());
            import('./lazy.js').then(m=>{window.output+=m.extra;});
        "#
        }
        "/b.js" => r#"import {base} from './a.js'; export function answer(){return base()+2;}"#,
        "/lazy.js" => r#"export const extra=3;"#,
        _ => panic!("unexpected path {path}"),
    });
    let mut p = Page::open(&url);
    assert!(p.errors().is_empty(), "{:?}", p.errors());
    assert_eq!(p.eval("output"), "45");
    worker.join().unwrap();
    p.eval("import('./lazy.js').then(m=>output+=m.extra);");
    p.tick();
    assert_eq!(p.eval("output"), "48");
}

#[test]
fn script_policy_applies_to_modules_and_mime_mismatch_is_an_error() {
    let (url, worker) = server(4, |req| match req.split_whitespace().nth(1).unwrap() {
        "/" => response(
            "200 OK",
            "Content-Type: text/html\r\nContent-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; connect-src 'none'\r\n",
            r#"<!doctype html><script>var statusLog='';</script>
                <script type="module" src="/bad" onerror="statusLog+='e'"></script>
                <script type="module" src="/ok"></script>"#,
        ),
        "/bad" => response(
            "200 OK",
            "Content-Type: text/plain\r\n",
            "window.statusLog+='bad';",
        ),
        "/ok" => response(
            "200 OK",
            "Content-Type: application/javascript\r\n",
            "window.statusLog+='ok';",
        ),
        "/favicon.ico" => response("204 No Content", "", ""),
        path => panic!("unexpected path {path}"),
    });
    let mut p = Page::open(&url);
    assert_eq!(p.eval("statusLog"), "eok");
    assert!(p.errors().iter().any(|s| s.contains("MIME")));
    worker.join().unwrap();
}

#[test]
fn cross_origin_modules_require_cors_and_missing_exports_stop_the_root() {
    let (other, child) = server(2, |req| {
        assert!(
            req.to_ascii_lowercase()
                .contains("\r\norigin: http://127.0.0.1:")
        );
        if req.starts_with("GET /allowed ") {
            response(
                "200 OK",
                "Content-Type: text/javascript\r\nAccess-Control-Allow-Origin: *\r\n",
                "export const n=9;",
            )
        } else {
            response(
                "200 OK",
                "Content-Type: text/javascript\r\n",
                "window.ran=true;",
            )
        }
    });
    let (url, root) = server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        response(
            "200 OK",
            "Content-Type: text/html\r\n",
            &format!(
                r#"<!doctype html>
            <script type="module" src="{other}/denied"></script>
            <script type="module">import {{n}} from '{other}/allowed'; window.number=n;</script>
            <script type="module">import {{absent}} from '{other}/allowed'; window.ran=true;</script>"#
            ),
        )
    });
    let mut p = Page::open(&url);
    assert_eq!(p.eval("typeof ran+':'+number"), "undefined:9");
    assert_eq!(p.errors().len(), 2, "{:?}", p.errors());
    assert!(p.errors().iter().any(|s| s.contains("CORS")));
    assert!(p.errors().iter().any(|s| s.contains("absent")));
    child.join().unwrap();
    root.join().unwrap();
}

fn sri(code: &str) -> String {
    let digest = ferrum_net::Sha2::Sha384.hash(code.as_bytes());
    format!("sha384-{}", ferrum_net::base64::encode(&digest))
}

#[test]
fn integrity_controls_parser_dynamic_and_module_code_and_nosniff() {
    const GOOD: &str = "window.good=(window.good||0)+1;";
    const CHANGED: &str = "window.changed=true;";
    let hash = sri(GOOD);
    let (url, h) = server(7, move |request| {
        match request.split_whitespace().nth(1).unwrap() {
            "/" => response(
                "200 OK",
                "Content-Type: text/html\r\n",
                &format!(
                    r#"<!doctype html>
                <script>window.errors=[];window.changed=false;</script>
                <script integrity="{hash}" src="/valid"></script>
                <script integrity="{hash}" src="/altered" onerror="errors.push('classic')"></script>
                <script type="module" integrity="{hash}" src="/module" onerror="errors.push('module')"></script>
                <script src="/nosniff" onerror="errors.push('mime')"></script>
                <script>
                    var s=document.createElement('script');
                    s.integrity='{hash}';s.src='/dynamic';
                    s.onerror=()=>errors.push('dynamic');
                    document.head.appendChild(s);s.integrity='';
                </script>"#
                ),
            ),
            "/valid" => response("200 OK", "Content-Type: application/javascript\r\n", GOOD),
            "/module" | "/altered" | "/dynamic" => {
                response("200 OK", "Content-Type: text/javascript\r\n", CHANGED)
            }
            "/nosniff" => response(
                "200 OK",
                "Content-Type: text/plain\r\nX-Content-Type-Options: nosniff\r\n",
                CHANGED,
            ),
            "/favicon.ico" => response("204 No Content", "", ""),
            path => panic!("unexpected {path}"),
        }
    });
    let mut page = Page::open(&url);
    assert_eq!(
        page.eval("[good,changed,errors.sort().join('/')].join('|')"),
        "1|false|classic/dynamic/mime/module"
    );
    h.join().unwrap();
}

#[test]
fn multiple_csp_headers_and_meta_restrict_inline_eval_and_redirects() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let destination = format!("http://{}/script", listener.local_addr().unwrap());
    let body = "window.approved=1;";
    let hash = sri(body);
    let (url, h) = server(3, move |req| match req.split_whitespace().nth(1).unwrap() {
        "/" => response(
            "200 OK",
            &format!(
                "Content-Type: text/html\r\nContent-Security-Policy: script-src 'unsafe-inline' 'nonce-good' '{hash}' 'self'\r\nContent-Security-Policy: script-src 'self' '{hash}'\r\n"
            ),
            &format!(
                r#"<!doctype html>
            <html><head><meta http-equiv="Content-Security-Policy" content="script-src 'self' '{hash}'">
            <script>{body}</script>
            <script nonce="good">window.bypass=true;</script>
            <script>window.bypass=true;</script>
            <script src="/redirect"></script></head><body></body></html>"#
            ),
        ),
        "/redirect" => response("302 Found", &format!("Location: {destination}\r\n"), ""),
        "/favicon.ico" => response("204 No Content", "", ""),
        path => panic!("unexpected {path}"),
    });
    let mut page = Page::open(&url);
    assert_eq!(
        page.eval("approved+'|'+typeof window.bypass"),
        "1|undefined"
    );
    assert_eq!(
        page.eval("var denied=false;try{eval('window.bypass=true')}catch(e){denied=true};denied"),
        "true"
    );
    h.join().unwrap();
    assert!(listener.accept().is_err());
}

#[test]
fn integrity_requires_cors_and_hash_is_not_inherited_by_module_children() {
    let code = "window.approved=(window.approved||0)+1;";
    let hash = sri(code);
    let (remote, h) = server(2, move |req| {
        assert!(req.contains("Origin: http://127.0.0.1:"));
        if req.starts_with("GET /ok ") {
            response(
                "200 OK",
                "Access-Control-Allow-Origin: *\r\nContent-Type: text/javascript\r\n",
                code,
            )
        } else {
            response("200 OK", "Content-Type: text/javascript\r\n", code)
        }
    });
    let module = "import {n} from './dep'; window.total=n;";
    let digest = sri(module);
    let (url, local) = server(4, move |req| match req.split_whitespace().nth(1).unwrap() {
        "/" => response(
            "200 OK",
            "Content-Type: text/html\r\n",
            &format!(
                r#"
          <script>var failed=0;</script>
          <script src="{remote}/ok" crossorigin="anonymous" integrity="{hash}"></script>
          <script src="{remote}/nocors" integrity="{hash}" onerror="failed++"></script>
          <script src="{remote}/denied" crossorigin="anonymous" integrity="{hash}" onerror="failed++"></script>
          <script src="/module" type="module" integrity="{digest}"></script>"#
            ),
        ),
        "/module" => response("200 OK", "Content-Type: text/javascript\r\n", module),
        "/dep" => response(
            "200 OK",
            "Content-Type: text/javascript\r\n",
            "export const n=77;",
        ),
        "/favicon.ico" => response("204 No Content", "", ""),
        path => panic!("unexpected {path}"),
    });
    let mut page = Page::open(&url);
    assert_eq!(page.eval("approved+'|'+failed+'|'+total"), "1|2|77");
    h.join().unwrap();
    local.join().unwrap();
}

#[test]
fn modules_preserve_rejection_identity_and_distinguish_link_errors() {
    let (url, worker) = site(5, |path| match path {
        "/" => {
            r#"<!doctype html><script>
            var reason={custom:1}, calls=0, results=[];
            (async()=>{
                for (const path of ['./fail.js','./fail.js','./link.js']){
                    try {await import(path); results.push('unexpected')}
                    catch(e){results.push(e===reason?'same':e.name)}
                }
                try {await import({toString(){throw reason}})}
                catch(e){results.push(e===reason?'same':e.name)}
            })();
        </script>"#
        }
        "/fail.js" => "window.calls++; throw window.reason;",
        "/link.js" => "import {missing} from './other.js'; window.calls+=10;",
        "/other.js" => "export let x=0; window.calls+=100;",
        _ => panic!("unexpected request: {path}"),
    });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(
        page.eval("calls+':'+results.join(',')"),
        "1:same,same,SyntaxError,same"
    );
    worker.join().unwrap();
}

#[test]
fn json_and_text_have_separate_identities_and_cannot_be_run_as_scripts() {
    let (url, worker) = server(6, |req| match req.split_whitespace().nth(1).unwrap() {
        "/" => response(
            "200 OK",
            "Content-Type: text/html\r\n",
            r#"<!doctype html>
        <script>var ran=false, out=[];</script>
        <script type="module">
            import data from './catalog' with {type: "json"};
            import raw from './snippet' with {"type":"text",};
            out.push(data.items[0],raw);
            const again=await import('./catalog',{with:{type:'json'}});
            out.push(again.default===data);
            try{await import('./catalog')}catch(e){out.push(e.name)}
            try{await import('./wrong',{with:{type:'json'}})}catch(e){out.push(e.name)}
            try{await import('./never',{with:{type:0}})}catch(e){out.push(e.name)}
        </script>"#,
        ),
        "/catalog" => response(
            "200 OK",
            "Content-Type: application/ld+json; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\n",
            r#"{"items":["one"]}"#,
        ),
        "/snippet" => response("200 OK", "Content-Type: text/plain\r\n", "window.ran=true"),
        "/wrong" => response(
            "200 OK",
            "Content-Type: application/javascript\r\n",
            "window.ran=true",
        ),
        "/favicon.ico" => response("204 No Content", "", ""),
        path => panic!("unexpected request: {path}"),
    });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(
        page.eval("ran+':'+out.join('/')"),
        "false:one/window.ran=true/true/TypeError/TypeError/TypeError"
    );
    worker.join().unwrap();
}

#[test]
fn namespace_descriptors_track_live_values_and_protect_the_binding() {
    let (url, worker) = site(4, |path| match path {
        "/" => {
            r#"<!doctype html><script type="module">
            import * as ns from "./lib.js";
            import {increment} from "./reexport.js";
            let before=Object.getOwnPropertyDescriptor(ns,"count");
            increment();
            let after=Object.getOwnPropertyDescriptor(ns,"count");
            window.answer=[before.value,after.value,ns.count,after.writable,after.configurable,
                Reflect.set(ns,"count",3),Reflect.defineProperty(ns,"count",{value:2}),
                Reflect.defineProperty(ns,"count",{value:4}),Object.isExtensible(ns),
                Object.prototype.toString.call(ns)].join('/');
        </script>"#
        }
        "/lib.js" => "export let count=1; export function increment(){count++}",
        "/reexport.js" => "export {increment} from './lib.js'",
        _ => panic!("unexpected request: {path}"),
    });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(
        page.eval("answer"),
        "1/2/2/true/false/false/true/false/false/[object Module]"
    );
    worker.join().unwrap();
}

fn module_bytes(mime: &str, bytes: &[u8]) -> Vec<u8> {
    let mut out=format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).into_bytes();
    out.extend(bytes);
    out
}

#[test]
fn source_compilation_does_not_load_imports_or_execute_dependencies() {
    let (url, worker) =
        common::server_bytes(5, |req, _| match req.split_whitespace().nth(1).unwrap() {
            "/" => module_bytes(
                "text/html",
                br#"<!doctype html><script>var events=[];</script>
        <script type="module">
            import source m from './inc.wasm';
            import data from './data.bin' with {type:"bytes"};
            events.push(m instanceof WebAssembly.Module,m===await import.source('./inc.wasm'));
            const i=new WebAssembly.Instance(m,{'./d':{f:v=>v+1}});
            events.push(i.exports.f(41),data instanceof Uint8Array,data[1]);
            try{await import.source('./code.js')}catch(e){events.push(e.name)}
        </script>"#,
            ),
            "/inc.wasm" => module_bytes(
                "application/wasm",
                &[
                    0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 2, 9, 1, 3, 46, 47,
                    100, 1, 102, 0, 0, 7, 5, 1, 1, 102, 0, 0,
                ],
            ),
            "/data.bin" => module_bytes("application/octet-stream", &[0, 255, 7]),
            "/code.js" => module_bytes("text/javascript", b"events.push('executed')"),
            "/favicon.ico" => response("204 No Content", "", "").into_bytes(),
            path => panic!("Unexpected fetch by source import {path}"),
        });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(
        page.eval("events.join('/')"),
        "true/true/42/true/255/SyntaxError"
    );
    worker.join().unwrap();
}

#[test]
fn wasm_evaluation_links_javascript_bindings_from_the_same_source() {
    let (url, worker) =
        common::server_bytes(4, |req, _| match req.split_whitespace().nth(1).unwrap() {
            "/" => module_bytes(
                "text/html",
                br#"<!doctype html><script>var events=[];</script>
        <script type="module">
            import source m from './inc.wasm';
            import {f} from "./inc.wasm";
            events.push(m instanceof WebAssembly.Module,f(40));
            events.push(f===(await import("./inc.wasm")).f);
        </script>"#,
            ),
            "/inc.wasm" => module_bytes(
                "application/wasm",
                &[
                    0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 2, 9, 1, 3, 46, 47,
                    100, 1, 102, 0, 0, 7, 5, 1, 1, 102, 0, 0,
                ],
            ),
            "/d" => module_bytes(
                "text/javascript",
                b"events.push('dep');export function f(x){return x+2}",
            ),
            "/favicon.ico" => response("204 No Content", "", "").into_bytes(),
            path => panic!("Unexpected Wasm dependency {path}"),
        });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(page.eval("events.join('/')"), "dep/true/42/true");
    worker.join().unwrap();
}

#[test]
fn deferred_import_is_shared_and_evaluates_on_first_ordinary_read() {
    let (url, worker) = site(5, |path| match path {
        "/" => {
            r#"<!doctype html><script>var events=[];</script>
            <script type="module">
                import defer * as a from './entry.js';
                import defer * as b from './failing.js';
                const tag=Object.prototype.toString.call(a);
                const again=await import.defer('./entry.js');
                events.push(a===again,tag,a.then===undefined,Reflect.set(a,'x',0));
                events.push(a.x,again.x);
                const ns=await import('./entry.js');
                events.push(a!==ns,ns.x);
                let thrown;
                try{b.x}catch(e){thrown=e}
                try{Object.keys(b)}catch(e){events.push(e===thrown)}
            </script>"#
        }
        "/entry.js" => "import './ready.js';events.push('entry');export const x=7;",
        "/ready.js" => "events.push('start');await Promise.resolve(0);events.push('ready');",
        "/failing.js" => "events.push('failing');throw {marker:true};",
        _ => panic!("unexpected {path}"),
    });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(
        page.eval("events.join('/')"),
        "start/ready/true/[object Deferred Module]/true/false/entry/7/7/true/7/failing/true"
    );
    worker.join().unwrap();
}

#[test]
fn import_map_scopes_prefixes_fallback_invalid_entries_and_null_blocking() {
    let (url, worker) = site(10, |path| match path {
        "/" => {
            r#"<!doctype html>
            <script>window.out = [];</script>
            <script type="importmap">{
                "imports": {
                    "lit": "/node_modules/lit/index.js",
                    "shared": "/shared/top.js",
                    "blocked-in-scope": "/shared/top.js",
                    "bad-prefix/": "/missing-slash",
                    "bad-num": 42
                },
                "scopes": {
                    "http://[invalid": { "ignored": "/never.js" },
                    "/node_modules/lit/": {
                        "@lit/reactive-element": "/node_modules/@lit/reactive-element/reactive-element.js",
                        "lit-html/": "/node_modules/lit-html/",
                        "lit-html/directives/": "/node_modules/lit-html-custom-directives/",
                        "blocked-in-scope": null
                    },
                    "/node_modules/lit/sub/": {
                        "lit-html/": "/node_modules/lit-html-sub/"
                    }
                }
            }</script>
            <script type="module" src="/views/wpt-app.js"></script>"#
        }
        "/views/wpt-app.js" => {
            r#"
            import { summary } from 'lit';
            import { tag as topTag } from 'shared';
            import { tag as subTag } from '/node_modules/lit/sub/entry.js';
            window.out.push(summary, topTag, subTag);
            try { await import('bad-prefix/x.js'); window.out.push('unexpected'); }
            catch (e) { window.out.push(e.name); }
            try { await import('@lit/reactive-element'); window.out.push('unexpected'); }
            catch (e) { window.out.push(e.name); }
            "#
        }
        "/node_modules/lit/index.js" => {
            r#"
            import { reactive } from '@lit/reactive-element';
            import { html } from 'lit-html/lit-html.js';
            import { customDir } from 'lit-html/directives/if-defined.js';
            import { tag as fallbackTag } from 'shared';
            let blockedErr = 'none';
            try { await import('blocked-in-scope'); }
            catch (e) { blockedErr = e.name; }
            export const summary = [reactive, html, customDir, fallbackTag, blockedErr].join(':');
            "#
        }
        "/node_modules/@lit/reactive-element/reactive-element.js" => {
            r#"export const reactive = 're';"#
        }
        "/node_modules/lit-html/lit-html.js" => r#"export const html = 'lh';"#,
        "/node_modules/lit-html-custom-directives/if-defined.js" => {
            r#"export const customDir = 'dir';"#
        }
        "/node_modules/lit/sub/entry.js" => {
            r#"
            import { subHtml } from 'lit-html/core.js';
            import { reactive } from '@lit/reactive-element';
            export const tag = subHtml + '+' + reactive;
            "#
        }
        "/node_modules/lit-html-sub/core.js" => r#"export const subHtml = 'sub';"#,
        "/shared/top.js" => r#"export const tag = 'top';"#,
        _ => panic!("unexpected path {path}"),
    });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(
        page.eval("out.join('|')"),
        "re:lh:dir:top:TypeError|top|sub+re|TypeError|TypeError"
    );
    worker.join().unwrap();
}

#[test]
fn import_meta_resolve_supports_relative_absolute_import_maps_and_errors() {
    let (url, worker) = site(3, |path| match path {
        "/" => {
            r#"<!doctype html>
            <script>window.res = [];</script>
            <script type="importmap">{
                "imports": {
                    "pkg": "/vendor/pkg/index.js",
                    "pkg/": "/vendor/pkg/",
                    "blocked": null
                },
                "scopes": {
                    "/app/": {
                        "pkg": "/app-vendor/pkg.js"
                    }
                }
            }</script>
            <script type="module" src="/app/entry.js"></script>
            <script>
                try { eval("import.meta.resolve('./x.js')"); window.res.push('unexpected'); }
                catch (e) { window.res.push(e.name); }
            </script>"#
        }
        "/app/entry.js" => {
            r#"
            const detached = import.meta.resolve;
            window.res.push(
                typeof import.meta.resolve,
                import.meta.resolve.name,
                import.meta.resolve.length,
                import.meta.resolve('./dep.js'),
                detached('../other.js?v=1#h'),
                import.meta.resolve('/root.js'),
                import.meta.resolve('https://other.example/mod.js'),
                import.meta.resolve('pkg'),
                import.meta.resolve('pkg/sub.js')
            );
            for (const run of [
                () => import.meta.resolve('unmapped-bare'),
                () => import.meta.resolve('blocked'),
                () => import.meta.resolve('pkg/../secret.js'),
                () => import.meta.resolve(''),
                () => import.meta.resolve(),
                () => import.meta.resolve(Symbol('s')),
                () => new import.meta.resolve('./dep.js'),
            ]) {
                try { run(); window.res.push('unexpected'); }
                catch (e) { window.res.push(e.name); }
            }
            "#
        }
        _ => panic!("unexpected path {path}"),
    });
    let mut page = Page::open(&url);
    assert!(page.errors().is_empty(), "{:?}", page.errors());
    assert_eq!(
        page.eval("res.join('|')"),
        format!(
            "SyntaxError|function|resolve|1|{url}/app/dep.js|{url}/other.js?v=1#h|{url}/root.js|https://other.example/mod.js|{url}/app-vendor/pkg.js|{url}/vendor/pkg/sub.js|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError"
        )
    );
    worker.join().unwrap();
}
