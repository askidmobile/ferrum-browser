//! Comprehensive integration tests for WPT DOM Core, XML/DOM factories & namespaces,
//! cross-realm exceptions/constructors/functions, mirror DOM adoption, HTML §4.12.1.1
//! `<script>` document tracking & strict MIME/emptyish semantics, Selector API exposure,
//! `xhr.responseXML`, `fetch` `data:` `same-origin`, and frozen `MessageEvent.ports`.
mod common;

use ferrum_browser::app::BrowserApp;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

struct TestPage {
    app: BrowserApp,
    window: PlatformWindow,
}

impl TestPage {
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
        Self { app, window }
    }

    fn wait_until(&mut self, expr: &str, expected: &str, timeout: Duration) {
        let start = Instant::now();
        loop {
            self.app.tick(&mut self.window);
            if let Some(js) = self.app.cur_tab_mut().js.as_mut()
                && let Ok(v) = js.eval_script(expr)
                && js.val_to_string(&v) == expected
            {
                return;
            }
            assert!(
                start.elapsed() < timeout,
                "timed out waiting for `{expr}` == `{expected}`; current = {:?}",
                self.app
                    .cur_tab_mut()
                    .js
                    .as_mut()
                    .and_then(|js| js.eval_script(expr).ok().map(|v| js.val_to_string(&v)))
            );
            thread::sleep(Duration::from_millis(4));
        }
    }

    fn eval(&mut self, expr: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let val = js.eval_script(expr).unwrap();
        js.val_to_string(&val)
    }
}

#[test]
fn new_document_xml_factories_namespaces_and_isolated_event_bubbling() {
    let mut page =
        TestPage::open("data:text/html;charset=utf-8,<!doctype html><body><div id='seed'><b>x</b></div></body>");
    page.wait_until("document.readyState", "complete", Duration::from_secs(5));

    let res = page.eval(
        r##"
        (() => {
            const d = new Document();
            if (Object.getPrototypeOf(d) !== Document.prototype) return "bad-proto";
            if (d instanceof XMLDocument) return "unexpected-xmldoc";
            if (d.contentType !== "application/xml") return "bad-ct:" + d.contentType;
            if (d.compatMode !== "CSS1Compat") return "bad-compat:" + d.compatMode;
            if (d.defaultView !== null) return "bad-view";
            if (d.URL !== "about:blank" || d.documentURI !== "about:blank") return "bad-url:" + d.URL;

            // CDATASection validation on HTML vs XML documents
            let htmlCdataErr = "";
            try { document.createCDATASection("abc"); } catch (e) { htmlCdataErr = e.name; }
            if (htmlCdataErr !== "NotSupportedError") return "html-cdata:" + htmlCdataErr;

            let badCdataErr = "";
            try { d.createCDATASection("bad]]>data"); } catch (e) { badCdataErr = e.name; }
            if (badCdataErr !== "InvalidCharacterError") return "bad-cdata:" + badCdataErr;

            const cdata = d.createCDATASection("raw <tag> & text");
            if (cdata.nodeType !== 4 || cdata.nodeName !== "#cdata-section") return "cdata-meta";
            if (!(cdata instanceof CDATASection) || !(cdata instanceof Text)) return "cdata-brand";

            // ProcessingInstruction validation
            let badPiTarget = "";
            try { d.createProcessingInstruction("123bad", "ok"); } catch (e) { badPiTarget = e.name; }
            if (badPiTarget !== "InvalidCharacterError") return "bad-pi-target:" + badPiTarget;

            let badPiData = "";
            try { d.createProcessingInstruction("xml-stylesheet", "href='a'?>"); } catch (e) { badPiData = e.name; }
            if (badPiData !== "InvalidCharacterError") return "bad-pi-data:" + badPiData;

            const pi = d.createProcessingInstruction("xml-stylesheet", "type='text/xsl'");
            if (pi.nodeType !== 7 || pi.nodeName !== "xml-stylesheet" || pi.target !== "xml-stylesheet") {
                return "pi-meta";
            }
            if (!(pi instanceof ProcessingInstruction) || !(pi instanceof CharacterData)) return "pi-brand";

            // getElementsByTagNameNS and namespaced Attr methods
            const root = d.createElementNS("urn:ns1", "p:Root");
            const child1 = d.createElementNS("urn:ns1", "p:Item");
            const child2 = d.createElementNS("urn:ns2", "q:Item");
            d.appendChild(root);
            root.appendChild(cdata);
            root.appendChild(pi);
            root.appendChild(child1);
            root.appendChild(child2);

            if (d.getElementsByTagNameNS("urn:ns1", "Item").length !== 1) return "ns1-count";
            if (d.getElementsByTagNameNS("*", "Item").length !== 2) return "any-ns-count";
            if (root.getElementsByTagNameNS("urn:ns2", "*").length !== 1) return "el-ns2-count";

            const attr = d.createAttributeNS("urn:attr", "a:flag");
            attr.value = "yes";
            if (attr.namespaceURI !== "urn:attr" || attr.prefix !== "a" || attr.localName !== "flag") {
                return "attr-ns-meta";
            }
            const clonedAttr = attr.cloneNode(true);
            if (!(clonedAttr instanceof Attr) || clonedAttr.ownerElement !== null || clonedAttr.value !== "yes") {
                return "attr-clone";
            }
            if (d.createComment("a -- b").textContent !== "a -- b" || pi.textContent !== "type='text/xsl'") {
                return "comment-pi-textcontent";
            }
            child1.setAttributeNodeNS(attr);
            if (child1.getAttributeNS("urn:attr", "flag") !== "yes") return "get-attr-ns";
            if (child1.getAttributeNodeNS("urn:attr", "flag") !== attr) return "get-attr-node-ns";
            if (child1.attributes.getNamedItemNS("urn:attr", "flag") !== attr) return "named-item-ns";
            if (!Object.prototype.hasOwnProperty.call(root.childNodes, 0)) return "childnodes-hasown";

            // Document.body getter & setter (WHATWG HTML §3.1.3)
            const hd = document.implementation.createHTMLDocument("");
            const fs = hd.createElement("frameset");
            hd.body = fs;
            if (hd.body !== fs) return "doc-body-frameset";

            let inUseErr = "";
            try { child2.setAttributeNodeNS(attr); } catch (e) { inUseErr = e.name; }
            if (inUseErr !== "InUseAttributeError") return "in-use:" + inUseErr;

            // Event bubbling in new Document() and document.cloneNode(true) must NOT reach window
            let winClicks = 0;
            const onWin = () => { winClicks++; };
            window.addEventListener("click", onWin, true);
            window.addEventListener("click", onWin, false);
            let docClicks = 0;
            d.addEventListener("click", () => { docClicks++; });
            child1.dispatchEvent(new Event("click", { bubbles: true }));

            const clonedDoc = document.cloneNode(true);
            let clonedClicks = 0;
            clonedDoc.addEventListener("click", () => { clonedClicks++; });
            clonedDoc.getElementById("seed").dispatchEvent(new Event("click", { bubbles: true }));
            window.removeEventListener("click", onWin, true);
            window.removeEventListener("click", onWin, false);

            if (winClicks !== 0 || docClicks !== 1 || clonedClicks !== 1) {
                return `bubble:${winClicks}:${docClicks}:${clonedClicks}`;
            }
            return "ok";
        })()
        "##,
    );
    assert_eq!(res, "ok");
}

#[test]
fn modern_unicode_create_element_xml_case_selectors_and_webmessaging() {
    let mut page =
        TestPage::open("data:text/html;charset=utf-8,<!doctype html><body><div id='a'><span class='c'></span></div></body>");
    page.wait_until("document.readyState", "complete", Duration::from_secs(5));

    let res = page.eval(
        r##"
        (() => {
            // 1. Modern WHATWG DOM §4.5 createElement / createElementNS Unicode & case rules
            const colonHtml = document.createElement("f:oo");
            if (colonHtml.prefix !== null || colonHtml.localName !== "f:oo" || colonHtml.tagName !== "F:OO") {
                return "colon-html:" + colonHtml.prefix + ":" + colonHtml.localName + ":" + colonHtml.tagName;
            }
            const uniHtml = document.createElement("A-·-‿-⁀-Ω");
            if (uniHtml.localName !== "a-·-‿-⁀-Ω" || uniHtml.tagName !== "A-·-‿-⁀-Ω") {
                return "uni-html:" + uniHtml.localName + ":" + uniHtml.tagName;
            }
            for (const bad of ["", "1abc", "-abc", ".abc", "a b", "a>b", "a/b"]) {
                let name = "";
                try { document.createElement(bad); } catch (e) { name = e.name; }
                if (name !== "InvalidCharacterError") return "bad-ce-" + bad + ":" + name;
            }

            const xmlDoc = new Document();
            const xmlEl = xmlDoc.createElement("MixedCase");
            if (xmlEl.namespaceURI !== null || xmlEl.localName !== "MixedCase" || xmlEl.tagName !== "MixedCase") {
                return "xml-ce:" + xmlEl.namespaceURI + ":" + xmlEl.tagName;
            }
            const xhtmlDoc = new DOMParser().parseFromString(
                "<html xmlns='http://www.w3.org/1999/xhtml'><body></body></html>",
                "application/xhtml+xml"
            );
            const xhtmlEl = xhtmlDoc.createElement("MixedXhtml");
            if (xhtmlEl.namespaceURI !== "http://www.w3.org/1999/xhtml" || xhtmlEl.tagName !== "MixedXhtml") {
                return "xhtml-ce:" + xhtmlEl.namespaceURI + ":" + xhtmlEl.tagName;
            }

            // 2. Selector exposure & 0-arg TypeError
            if (typeof Element.prototype.matches !== "function" || typeof Element.prototype.closest !== "function") {
                return "missing-el-matches";
            }
            if ("matches" in Document.prototype || "closest" in Document.prototype) {
                return "leaked-doc-matches";
            }
            if ("matches" in DocumentFragment.prototype || "closest" in DocumentFragment.prototype) {
                return "leaked-frag-matches";
            }
            const div = document.getElementById("a");
            for (const fn of [
                () => document.querySelector(),
                () => document.querySelectorAll(),
                () => div.querySelector(),
                () => div.querySelectorAll(),
                () => div.matches(),
                () => div.closest(),
            ]) {
                let ok = false;
                try { fn(); } catch (e) { ok = e instanceof TypeError; }
                if (!ok) return "zero-arg-did-not-throw-typeerror";
            }

            // 3. Frozen MessageEvent.ports & window.onmessage
            if (!("onmessage" in window) || window.onmessage !== null) {
                return "bad-onmessage:" + window.onmessage;
            }
            const me = new MessageEvent("message");
            if (!Object.isFrozen(me.ports)) return "ctor-ports-not-frozen";

            // 4. Event listener uncaught exception -> window.onerror + ErrorEvent
            let reportedErr = null;
            const onErr = (ev) => {
                reportedErr = ev.error;
                ev.preventDefault();
            };
            window.addEventListener("error", onErr);
            const boom = new RangeError("listener-boom");
            const target = new EventTarget();
            target.addEventListener("ping", () => { throw boom; });
            target.dispatchEvent(new Event("ping"));
            window.removeEventListener("error", onErr);
            if (reportedErr !== boom) return "listener-error-not-reported";

            return "ok";
        })()
        "##,
    );
    assert_eq!(res, "ok");
}

#[test]
fn strict_script_type_emptyish_scripts_current_script_xhr_xml_and_fetch_data() {
    let html = r#"<!doctype html><html><head></head><body>
        <script id="s-empty"></script>
        <script id="s-ws"> </script>
        <script type="">window.__ranEmptyType = true;</script>
        <script type=" ">window.__ranSpaceType = true;</script>
        <script type="text/javascript; charset=utf-8">window.__ranParamType = true;</script>
        <script language="JavaScript">window.__ranJsLang = true;</script>
        <script language="VBScript">window.__ranVbsLang = true;</script>
        <svg><script language="VBScript">window.__ranSvgIgnoreLang = true;</script></svg>
        <script id="s-move-eval">
            const otherDoc = document.implementation.createHTMLDocument("dest");
            window.__csBefore = document.currentScript === document.getElementById("s-move-eval");
            otherDoc.body.appendChild(document.getElementById("s-move-eval"));
            window.__csAfterMoveSource = document.currentScript !== null && document.currentScript.id === "s-move-eval";
            window.__csAfterMoveDest = otherDoc.currentScript === null;
        </script>
        <script id="s-after">
            const st = document.createElement("script");
            st.appendChild(document.createTextNode("a"));
            const sp = document.createElement("span");
            sp.appendChild(document.createTextNode("IGNORED"));
            st.appendChild(sp);
            st.appendChild(document.createComment("comment"));
            st.appendChild(document.createTextNode("b"));
            window.__scriptTextGetter = st.text;

            const e = document.getElementById("s-empty");
            e.appendChild(document.createElement("span"));
            e.appendChild(document.createTextNode("window.__emptyActivated = true;"));
            const ws = document.getElementById("s-ws");
            ws.appendChild(document.createTextNode("window.__wsActivated = true;"));

            window.__asyncSummary = "pending";
            (async () => {
                const dataResp = await fetch("data:text/plain;base64,aGVsbG8td3B0", { mode: "same-origin" });
                const dataTxt = await dataResp.text();
                window.__csAfterDone = document.currentScript === null;

                const xmlText = await new Promise((resolve) => {
                    const xhr = new XMLHttpRequest();
                    xhr.open("GET", "/sample.xml");
                    xhr.onload = () => {
                        const xd = xhr.responseXML;
                        if (!xd) return resolve("null-xml");
                        if (xd instanceof XMLDocument) return resolve("was-xmldocument");
                        const rootTag = xd.documentElement ? xd.documentElement.tagName : "none";
                        const hasHtmlWrap = xd.getElementsByTagName("html").length > 0;
                        resolve(`${rootTag}:${hasHtmlWrap}:${xd.contentType}:${Boolean(window.__xhrXmlScript)}`);
                    };
                    xhr.send();
                });

                const portFrozen = await new Promise((resolve) => {
                    const ch = new MessageChannel();
                    const transferred = new MessageChannel();
                    ch.port1.onmessage = (ev) => resolve(`${Object.isFrozen(ev.ports)}:${ev.ports.length}`);
                    ch.port2.postMessage("hi", [transferred.port1]);
                });

                window.__asyncSummary = `${dataTxt}|${xmlText}|${portFrozen}`;
            })();
        </script>
    </body></html>"#;

    let xml_body = r#"<?xml version="1.0" encoding="UTF-8"?><Catalog><Book id="1"><![CDATA[raw]]><?note ok?><script xmlns="http://www.w3.org/1999/xhtml">window.__xhrXmlScript = true;</script></Book></Catalog>"#;

    let (base, server) = common::server(3, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/sample.xml" => common::response("200 OK", "Content-Type: application/xml\r\n", xml_body),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until(
        "window.__asyncSummary !== 'pending' ? 'done' : 'wait'",
        "done",
        Duration::from_secs(6),
    );

    let sync_check = page.eval(
        r#"
        [
            Boolean(window.__ranEmptyType),
            Boolean(window.__ranSpaceType),
            Boolean(window.__ranParamType),
            Boolean(window.__ranJsLang),
            Boolean(window.__ranVbsLang),
            Boolean(window.__ranSvgIgnoreLang),
            Boolean(window.__emptyActivated),
            Boolean(window.__wsActivated),
            window.__scriptTextGetter,
            window.__csBefore,
            window.__csAfterMoveSource,
            window.__csAfterMoveDest,
            window.__csAfterDone,
        ].join("|")
        "#,
    );
    assert_eq!(
        sync_check,
        "true|false|false|true|false|true|true|false|ab|true|true|true|true"
    );
    assert_eq!(
        page.eval("window.__asyncSummary"),
        "hello-wpt|Catalog:false:application/xml:false|true:1"
    );
    server.join().unwrap();
}

#[test]
fn cross_frame_constructors_callbacks_mirror_adoption_and_moving_scripts_abort_cleanly() {
    let allow_slow = Arc::new(AtomicBool::new(false));
    let allow_slow_srv = allow_slow.clone();

    let main_html = r#"<!doctype html><html><body>
        <iframe id="srcFrame" src="/source.html"></iframe>
        <iframe id="dstFrame" src="/dest.html"></iframe>
    </body></html>"#;

    let source_html = r#"<!doctype html><html><head>
        <script>parent.postMessage("source-ready", "*");</script>
    </head><body>
        <div id="carrier">
            <script id="s-classic" src="/slow.js" onload="onScriptLoad('classic')" onerror="onScriptError(event)"></script>
            <script id="s-err" src="/missing.js" onload="onScriptLoad('err')" onerror="onScriptError(event)"></script>
            <script id="s-mod" type="module" src="/slow-mod.js" onload="onScriptLoad('mod')" onerror="onScriptError(event)"></script>
        </div>
    </body></html>"#;

    let dest_html = r#"<!doctype html><html><head>
        <script>parent.postMessage("dest-ready", "*");</script>
    </head><body></body></html>"#;

    let (base, server) = common::server(7, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", main_html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/source.html" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", source_html),
            "/dest.html" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", dest_html),
            "/slow.js" | "/slow-mod.js" => {
                let start = Instant::now();
                while !allow_slow_srv.load(Ordering::Acquire)
                    && start.elapsed() < Duration::from_secs(4)
                {
                    thread::sleep(Duration::from_millis(5));
                }
                common::response(
                    "200 OK",
                    "Content-Type: text/javascript; charset=utf-8\r\n",
                    "window.didExecute = 'executed';",
                )
            }
            "/missing.js" => {
                let start = Instant::now();
                while !allow_slow_srv.load(Ordering::Acquire)
                    && start.elapsed() < Duration::from_secs(4)
                {
                    thread::sleep(Duration::from_millis(5));
                }
                common::response("404 Not Found", "Content-Type: text/plain\r\n", "not found")
            }
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    // Wait until both child Tab documents have committed their mirrors.
    page.wait_until(
        "Boolean(document.getElementById('srcFrame').contentDocument && document.getElementById('srcFrame').contentDocument.getElementById('carrier') && document.getElementById('dstFrame').contentDocument && document.getElementById('dstFrame').contentDocument.body) ? 'ready' : 'wait'",
        "ready",
        Duration::from_secs(5),
    );

    // 1. Run cross-frame assertions inside a real `app.tick()` timer task so `with_children`
    //    links the child Tab runtimes just as in real web pages and WPT.
    page.eval(
        r#"
        window.__setupRes = "pending";
        setTimeout(() => {
            window.__setupRes = (() => {
              try {
                const srcWin = document.getElementById("srcFrame").contentWindow;
                const srcDoc = document.getElementById("srcFrame").contentDocument;
                const dstWin = document.getElementById("dstFrame").contentWindow;
                const dstDoc = document.getElementById("dstFrame").contentDocument;

                // Cross-frame constructors & prototypes
                const te = new srcWin.TypeError("child-te");
                if (!(te instanceof srcWin.TypeError) || !(te instanceof srcWin.Error)) return "bad-te-instanceof";
                if (te instanceof TypeError) return "te-matched-parent";
                if (Object.getPrototypeOf(srcWin.TypeError) !== srcWin.Error) return "bad-te-super";
                const de = new srcWin.DOMException("m", "SyntaxError");
                if (!(de instanceof srcWin.DOMException)) return "bad-de-instanceof";
                const cd = new srcWin.Document();
                if (!(cd instanceof srcWin.Document) || cd.contentType !== "application/xml") return "bad-child-doc-ctor";

                // Receiver-realm DOMException & TypeError on mirrored child Document
                let domErrOk = false;
                try { srcDoc.createElement(""); } catch (e) {
                    domErrOk = (e instanceof srcWin.DOMException) && e.name === "InvalidCharacterError";
                }
                if (!domErrOk) return "bad-child-domexception-realm";

                let typeErrOk = false;
                try { srcDoc.querySelector(); } catch (e) {
                    typeErrOk = (e instanceof srcWin.TypeError) && e.constructor === srcWin.TypeError;
                }
                if (!typeErrOk) return "bad-child-typeerror-realm";

                // Cross-frame JS function assignment & Event propagation back to child
                window.__events = [];
                const fnLoad = (tag) => window.__events.push("load:" + tag);
                const fnErr = (ev) => {
                    ev.stopPropagation();
                    window.__events.push("error:" + ev.type);
                };
                srcWin.onScriptLoad = fnLoad;
                srcWin.onScriptError = fnErr;
                dstWin.onScriptLoad = fnLoad;
                dstWin.onScriptError = fnErr;
                if (srcWin.onScriptLoad !== fnLoad) return "fn-identity-lost";

                srcWin.onCustomPing = (ev) => {
                    ev.preventDefault();
                    window.__events.push("ping:" + ev.type);
                };
                srcWin.eval("window.__pingRes = !window.onCustomPing ? 'missing' : (() => { const e = new Event('p', { cancelable: true }); onCustomPing(e); return String(e.defaultPrevented); })()");
                if (srcWin.__pingRes !== "true") return "bad-ping:" + srcWin.__pingRes;

                srcWin.didExecute = false;
                dstWin.didExecute = false;

                // Move <div id="carrier"> from srcDoc to dstDoc, then move it back (move-back!)
                const carrier = srcDoc.getElementById("carrier");
                dstDoc.body.appendChild(carrier);
                if (srcWin.eval("document.getElementById('carrier') !== null")) return "not-detached-in-source-child";
                srcDoc.body.appendChild(dstDoc.getElementById("carrier"));
                return "moved";
              } catch (err) {
                return "threw:" + String(err);
              }
            })();
        }, 0);
        "#,
    );
    page.wait_until(
        "window.__setupRes !== 'pending' ? 'done' : 'wait'",
        "done",
        Duration::from_secs(5),
    );
    assert_eq!(page.eval("window.__setupRes"), "moved");

    // Now release the in-flight slow scripts and wait for srcFrame's window load event!
    allow_slow.store(true, Ordering::Release);
    page.wait_until(
        "document.getElementById('srcFrame').contentDocument.readyState",
        "complete",
        Duration::from_secs(5),
    );
    // Give extra ticks for any module/event tasks to settle.
    for _ in 0..20 {
        page.app.tick(&mut page.window);
        thread::sleep(Duration::from_millis(5));
    }

    page.eval(
        r#"
        window.__finalState = "pending";
        setTimeout(() => {
            const srcWin = document.getElementById("srcFrame").contentWindow;
            const dstWin = document.getElementById("dstFrame").contentWindow;
            window.__finalState = `${srcWin.didExecute}|${dstWin.didExecute}|${window.__events.join(",")}`;
        }, 0);
        "#,
    );
    page.wait_until(
        "window.__finalState !== 'pending' ? 'done' : 'wait'",
        "done",
        Duration::from_secs(5),
    );
    assert_eq!(page.eval("window.__finalState"), "false|false|ping:p");
    server.join().unwrap();
}

#[test]
fn xml_depth_cap_well_formedness_namednodemap_proxy_and_body_setter_activation() {
    let deep_600 = format!("{}x{}", "<a>".repeat(600), "</a>".repeat(600));
    let html = r#"<!doctype html><html><head></head><body><div id="seed" data-a="1"><span>hi</span></div></body></html>"#;

    let (base, server) = common::server(3, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/deep600.xml" => common::response(
                "200 OK",
                "Content-Type: application/xml\r\n",
                &deep_600,
            ),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until("document.readyState", "complete", Duration::from_secs(5));

    let sync_res = page.eval(
        r##"
        (() => {
            const parser = new DOMParser();

            // P0-1: 500-level XML succeeds iteratively; 600-level XML returns parsererror cleanly
            const okXml = "<a>".repeat(500) + "leaf" + "</a>".repeat(500);
            const okDoc = parser.parseFromString(okXml, "application/xml");
            if (okDoc.getElementsByTagName("parsererror").length !== 0) return "depth-500-failed";
            if (okDoc.documentElement.textContent !== "leaf") return "depth-500-text";

            const deepXml = "<a>".repeat(600) + "leaf" + "</a>".repeat(600);
            const deepDoc = parser.parseFromString(deepXml, "application/xml");
            if (deepDoc.getElementsByTagName("parsererror").length === 0) return "depth-600-not-rejected";

            // P2-6: Illegal numeric char refs, `--->` comment ending, and uppercase `<?XML`
            const badXmlCases = [
                "<r>&#0;</r>",
                "<r>&#x01;</r>",
                "<r>&#xFFFE;</r>",
                "<r>&#xFFFF;</r>",
                "<r><!---></r>",
                "<r><!-- trailing ---></r>",
                "<?XML version='1.0'?><r/>",
                "<r><?xml version='1.0'?></r>",
            ];
            for (let i = 0; i < badXmlCases.length; i++) {
                const d = parser.parseFromString(badXmlCases[i], "application/xml");
                if (d.getElementsByTagName("parsererror").length === 0) {
                    return "bad-xml-accepted-" + i;
                }
            }

            // P1-4: NamedNodeMap & NodeCollection own indexed descriptors & ES Proxy invariants
            const fresh = document.createElement("div");
            fresh.setAttribute("alpha", "1");
            const desc0 = Object.getOwnPropertyDescriptor(fresh.attributes, 0);
            if (!desc0 || !(desc0.value instanceof Attr) || desc0.writable !== false || !desc0.enumerable || !desc0.configurable) {
                return "bad-attr-desc0";
            }
            if (!Object.hasOwn(fresh.attributes, 0) || Object.hasOwn(fresh.attributes, 1)) {
                return "bad-attr-hasown";
            }
            const proxyAttrs = new Proxy(fresh.attributes, {});
            const attrKeys = Reflect.ownKeys(proxyAttrs);
            if (!attrKeys.includes("0")) return "bad-proxy-attr-keys";
            const fresh2 = document.createElement("p");
            fresh2.setAttribute("beta", "2");
            const proxyDesc = Object.getOwnPropertyDescriptor(new Proxy(fresh2.attributes, {}), 0);
            if (!proxyDesc || !(proxyDesc.value instanceof Attr) || proxyDesc.value.value !== "2") {
                return "bad-proxy-attr-desc";
            }
            const holder = document.createElement("section");
            holder.appendChild(document.createElement("em"));
            const proxyNodeDesc = Object.getOwnPropertyDescriptor(new Proxy(holder.childNodes, {}), 0);
            if (!proxyNodeDesc || !(proxyNodeDesc.value instanceof Element) || proxyNodeDesc.value.localName !== "em") {
                return "bad-proxy-nodelist-desc";
            }

            // P2-5a: setAttributeNode & Attr.value match strictly by (namespace, localName)
            const xmlDoc = new Document();
            const host = document.createElement("div");
            host.setAttributeNS("urn:ns", "foo", "from-ns");
            const plainAttr = xmlDoc.createAttribute("foo");
            plainAttr.value = "from-null-ns";
            const prev = host.setAttributeNode(plainAttr);
            if (prev !== null) return "clobbered-ns-attr";
            if (host.getAttributeNS("urn:ns", "foo") !== "from-ns") return "lost-ns-attr";
            if (host.getAttributeNodeNS(null, "foo") !== plainAttr) return "missing-null-ns-attr";
            plainAttr.value = "updated-null-ns";
            if (host.getAttributeNS("urn:ns", "foo") !== "from-ns" || host.getAttributeNS(null, "foo") !== "updated-null-ns") {
                return "attr-value-clobbered-ns";
            }

            // P2-5b: Document.prototype.body setter runs process_connected_nodes & Range pre-remove
            const newBody = document.createElement("body");
            const sc = document.createElement("script");
            sc.textContent = "window.__bodySetterScriptRan = (window.__bodySetterScriptRan || 0) + 1;";
            newBody.appendChild(sc);
            document.body = newBody;
            if (window.__bodySetterScriptRan !== 1) {
                return "body-setter-script:" + window.__bodySetterScriptRan;
            }

            window.__xhrDeep600 = "pending";
            const xhr = new XMLHttpRequest();
            xhr.open("GET", "/deep600.xml");
            xhr.onload = () => {
                window.__xhrDeep600 = xhr.responseXML === null ? "null-ok" : "unexpected-doc";
            };
            xhr.send();
            return "ok";
        })()
        "##,
    );
    assert_eq!(sync_res, "ok");
    page.wait_until(
        "window.__xhrDeep600 !== 'pending' ? 'done' : 'wait'",
        "done",
        Duration::from_secs(5),
    );
    assert_eq!(page.eval("window.__xhrDeep600"), "null-ok");
    server.join().unwrap();
}

#[test]
fn sop_opaque_same_origin_fetch_get_svg_document_and_live_mirror_realm_tasks() {
    let main_html = r#"<!doctype html><html><body>
        <iframe id="sbSvg" sandbox="allow-scripts" src="/secret.svg"></iframe>
        <iframe id="okSvg" src="/secret.svg"></iframe>
        <iframe id="sbProbe" sandbox="allow-scripts" src="/sandbox_probe.html"></iframe>
        <iframe id="okChild" src="/child.html"></iframe>
        <script>
            window.__sbMsg = "pending";
            window.addEventListener("message", (ev) => {
                if (typeof ev.data === "string" && ev.data.startsWith("sb:")) {
                    window.__sbMsg = ev.data;
                }
            });
        </script>
    </body></html>"#;

    let svg_body = r#"<svg xmlns="http://www.w3.org/2000/svg" id="rootSvg"><rect width="10" height="10"/></svg>"#;

    let sandbox_probe_html = r#"<!doctype html><html><body><script>
        (async () => {
            let sameOriginRejected = false;
            try {
                await fetch("/secret.svg", { mode: "same-origin" });
            } catch (e) {
                sameOriginRejected = (e instanceof TypeError);
            }
            const dataRes = await fetch("data:text/plain,opaque-data-ok", { mode: "same-origin" });
            const dataTxt = await dataRes.text();
            parent.postMessage(`sb:${sameOriginRejected}:${dataTxt}`, "*");
        })();
    </script></body></html>"#;

    let child_html = r#"<!doctype html><html><body><div id="c">ready</div></body></html>"#;

    let (base, server) = common::server(7, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", main_html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/secret.svg" => common::response(
                "200 OK",
                "Content-Type: image/svg+xml\r\nCache-Control: no-store\r\n",
                svg_body,
            ),
            "/sandbox_probe.html" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                sandbox_probe_html,
            ),
            "/child.html" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", child_html),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until(
        "window.__sbMsg !== 'pending' && Boolean(document.getElementById('okSvg').contentDocument) && Boolean(document.getElementById('okChild').contentDocument && document.getElementById('okChild').contentDocument.getElementById('c')) ? 'ready' : 'wait'",
        "ready",
        Duration::from_secs(6),
    );
    assert_eq!(page.eval("window.__sbMsg"), "sb:true:opaque-data-ok");

    // Verify getSVGDocument() SOP enforcement and P1-3 live mirror_realm tasks/observers/XHR/channels
    page.eval(
        r#"
        window.__mirrorChecks = {
            svgSop: "pending",
            timer: false,
            raf: false,
            mo: false,
            mc: false,
            xhr: "",
        };
        setTimeout(() => {
            const sbSvg = document.getElementById("sbSvg");
            const okSvg = document.getElementById("okSvg");
            const sbDoc = sbSvg.getSVGDocument();
            const okDoc = okSvg.getSVGDocument();
            window.__mirrorChecks.svgSop = `${sbDoc === null}:${Boolean(okDoc && okDoc.documentElement && okDoc.documentElement.localName === "svg")}`;

            const win = document.getElementById("okChild").contentWindow;
            win.setTimeout(() => { window.__mirrorChecks.timer = true; }, 0);
            win.requestAnimationFrame(() => { window.__mirrorChecks.raf = true; });

            const d = new win.Document();
            const root = d.createElement("r");
            d.appendChild(root);
            const mo = new win.MutationObserver((records) => {
                if (records.length > 0) window.__mirrorChecks.mo = true;
            });
            mo.observe(root, { attributes: true });
            root.setAttribute("k", "v");

            const ch = new win.MessageChannel();
            ch.port1.onmessage = (e) => {
                if (e.data === "pong") window.__mirrorChecks.mc = true;
            };
            ch.port2.postMessage("pong");

            const xhr = new win.XMLHttpRequest();
            xhr.open("GET", "/secret.svg");
            xhr.onload = () => {
                window.__mirrorChecks.xhr = xhr.responseXML && xhr.responseXML.documentElement
                    ? xhr.responseXML.documentElement.localName
                    : "bad-xml";
            };
            xhr.send();
        }, 0);
        "#,
    );

    page.wait_until(
        "(() => { const c = window.__mirrorChecks; return (c.svgSop !== 'pending' && c.timer && c.raf && c.mo && c.mc && c.xhr !== '') ? 'done' : 'wait'; })()",
        "done",
        Duration::from_secs(6),
    );
    assert_eq!(
        page.eval("(() => { const c = window.__mirrorChecks; return `${c.svgSop}|${c.timer}|${c.raf}|${c.mo}|${c.mc}|${c.xhr}`; })()"),
        "true:true|true|true|true|true|svg"
    );
    server.join().unwrap();
}

#[test]
fn codex_round1_live_attr_clone_adopt_mirror_script_reconcile_and_xpath_pi() {
    let main_html = r#"<!doctype html><html><body>
        <iframe id="child" src="/child.html"></iframe>
    </body></html>"#;
    let child_html = r#"<!doctype html><html><body><div id="box"></div><script id="empty-seed"></script></body></html>"#;

    let (base, server) = common::server(3, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", main_html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/child.html" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", child_html),
            _ => common::response("404 Not Found", "", ""),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until(
        "Boolean(document.getElementById('child').contentDocument && document.getElementById('child').contentDocument.getElementById('box')) ? 'ready' : 'wait'",
        "ready",
        Duration::from_secs(5),
    );

    page.eval(
        r##"
        window.__codexR1 = "pending";
        setTimeout(() => {
            window.__codexR1 = (() => {
                // 1. Live Attr value preserved across cloneNode, importNode, and adoptNode
                const el = document.createElement("div");
                el.setAttribute("data-k", "old");
                const attr = el.getAttributeNode("data-k");
                el.setAttribute("data-k", "new");
                const cloned = attr.cloneNode();
                if (cloned.value !== "new") return "clone-stale:" + cloned.value;
                const otherDoc = new Document();
                const imported = otherDoc.importNode(attr);
                if (imported.value !== "new" || imported.ownerDocument !== otherDoc) {
                    return "import-stale:" + imported.value;
                }
                const adopted = otherDoc.adoptNode(attr);
                if (adopted !== attr || adopted.value !== "new" || adopted.ownerElement !== null || adopted.ownerDocument !== otherDoc) {
                    return "adopt-stale:" + adopted.value;
                }

                // 2. Reconcile inline script DOM mutations inside mirrored same-origin child Tab
                const childDoc = document.getElementById("child").contentDocument;
                const box = childDoc.getElementById("box");
                const sc = childDoc.createElement("script");
                sc.textContent = "const sib = document.createElement('span'); sib.id = 'added-by-script'; sib.textContent = 'synced'; document.getElementById('box').appendChild(sib);";
                box.appendChild(sc);
                const found = childDoc.querySelector("#added-by-script");
                if (!found || found.textContent !== "synced" || box.childNodes.length !== 2) {
                    return "mirror-script-not-synced:" + (found ? found.textContent : "null") + ":" + box.childNodes.length;
                }

                // 3. XPath comment() vs processing-instruction() distinction
                const xmlDoc = new DOMParser().parseFromString(
                    "<r><?work alpha?><!-- real-comment --><?other beta?></r>",
                    "application/xml"
                );
                const cCount = xmlDoc.evaluate("count(//comment())", xmlDoc, null, XPathResult.NUMBER_TYPE, null).numberValue;
                const piAll = xmlDoc.evaluate("count(//processing-instruction())", xmlDoc, null, XPathResult.NUMBER_TYPE, null).numberValue;
                const piWork = xmlDoc.evaluate("count(//processing-instruction('work'))", xmlDoc, null, XPathResult.NUMBER_TYPE, null).numberValue;
                const piName = xmlDoc.evaluate("local-name(//processing-instruction('work'))", xmlDoc, null, XPathResult.STRING_TYPE, null).stringValue;
                const piVal = xmlDoc.evaluate("string(//processing-instruction('work'))", xmlDoc, null, XPathResult.STRING_TYPE, null).stringValue;
                if (`${cCount}|${piAll}|${piWork}|${piName}|${piVal}` !== "1|2|1|work|alpha") {
                    return `xpath:${cCount}|${piAll}|${piWork}|${piName}|${piVal}`;
                }

                // 4. Codex Round 2: IdIndex invalidation on setAttributeNS/removeAttributeNS(null, "id", ...)
                const bigDoc = new Document();
                const bigRoot = bigDoc.createElement("root");
                bigDoc.appendChild(bigRoot);
                let targetEl = null;
                for (let i = 0; i < 80; i++) {
                    const item = bigDoc.createElement("item");
                    item.setAttribute("id", "n" + i);
                    if (i === 40) targetEl = item;
                    bigRoot.appendChild(item);
                }
                for (let i = 0; i < 16; i++) {
                    if (bigDoc.getElementById("n40") !== targetEl) return "id-index-warmup";
                }
                targetEl.setAttribute("id", "mid40");
                if (bigDoc.getElementById("mid40") !== targetEl) return "id-set-mid";
                targetEl.setAttributeNS(null, "id", "ns40");
                if (bigDoc.getElementById("mid40") !== null || bigDoc.getElementById("ns40") !== targetEl) {
                    return "id-setns-stale";
                }
                targetEl.removeAttributeNS(null, "id");
                if (bigDoc.getElementById("ns40") !== null) {
                    return "id-removens-stale";
                }

                // 5. Codex Round 2: MutationObserver record metadata on setAttribute/removeAttribute("p:x")
                const nsXml = new DOMParser().parseFromString("<r xmlns:p='urn:test' p:x='old'/>", "application/xml");
                const rEl = nsXml.documentElement;
                const mo = new MutationObserver(() => {});
                mo.observe(rEl, { attributes: true, attributeOldValue: true });
                rEl.setAttribute("p:x", "new");
                rEl.removeAttribute("p:x");
                const recs = mo.takeRecords();
                if (
                    recs.length !== 2 ||
                    recs[0].attributeName !== "x" ||
                    recs[0].attributeNamespace !== "urn:test" ||
                    recs[0].oldValue !== "old" ||
                    recs[1].attributeName !== "x" ||
                    recs[1].attributeNamespace !== "urn:test" ||
                    recs[1].oldValue !== "new"
                ) {
                    return "bad-qname-mutation-records:" + JSON.stringify(recs.map(r => [r.attributeName, r.attributeNamespace, r.oldValue]));
                }

                // 6. Codex Round 3a: Parsed SVG foreign attributes (xlink:href) update in place via setAttributeNS
                const svgWrap = document.createElement("div");
                svgWrap.innerHTML = "<svg><use xlink:href='#old'></use></svg>";
                const useEl = svgWrap.querySelector("use");
                useEl.setAttributeNS("http://www.w3.org/1999/xlink", "xlink:href", "#new");
                if (
                    useEl.attributes.length !== 1 ||
                    useEl.getAttribute("xlink:href") !== "#new" ||
                    useEl.getAttributeNS("http://www.w3.org/1999/xlink", "href") !== "#new"
                ) {
                    return "svg-xlink-dup:" + useEl.attributes.length + ":" + useEl.getAttribute("xlink:href");
                }

                // 7. Codex Round 3b: Range cloneContents/extractContents preserve CDATASection & ProcessingInstruction
                const cdNode = xmlDoc.createCDATASection("abcdef");
                const piNode = xmlDoc.createProcessingInstruction("proc", "12345");
                xmlDoc.documentElement.appendChild(cdNode);
                xmlDoc.documentElement.appendChild(piNode);
                const rCd = xmlDoc.createRange();
                rCd.setStart(cdNode, 1);
                rCd.setEnd(cdNode, 4);
                const cdFrag = rCd.cloneContents();
                if (cdFrag.firstChild.nodeType !== 4 || cdFrag.firstChild.data !== "bcd") {
                    return "range-cdata-lost:" + cdFrag.firstChild.nodeType + ":" + cdFrag.firstChild.data;
                }
                const rPi = xmlDoc.createRange();
                rPi.setStart(piNode, 0);
                rPi.setEnd(piNode, 3);
                const piFrag = rPi.extractContents();
                if (piFrag.firstChild.nodeType !== 7 || piFrag.firstChild.target !== "proc" || piFrag.firstChild.data !== "123" || piNode.data !== "45") {
                    return "range-pi-lost:" + piFrag.firstChild.nodeType;
                }

                // 8. Codex Round 3c: Multi-node append(script, marker) into mirrored child inserts entire batch before script runs
                const batchSc = childDoc.createElement("script");
                batchSc.textContent = "window.__sawBatchMarker = document.getElementById('batch-marker') !== null;";
                const batchMarker = childDoc.createElement("div");
                batchMarker.id = "batch-marker";
                childDoc.body.append(batchSc, batchMarker);
                if (document.getElementById("child").contentWindow.__sawBatchMarker !== true) {
                    return "mirror-batch-order-broken";
                }

                // 9. Codex Round 4a: Reinserting an initially empty mirrored <script> runs connection steps
                const childWin = document.getElementById("child").contentWindow;
                const seedSc = childDoc.getElementById("empty-seed");
                seedSc.remove();
                seedSc.textContent = "window.__seedReinsertedRan = 1;";
                childDoc.body.appendChild(seedSc);
                if (childWin.__seedReinsertedRan !== 1) {
                    return "mirror-reinsert-did-not-run";
                }

                // 10. Codex Round 4b: Synchronous callback from inserted script resolves document.currentScript identity
                let capturedScript = null;
                childWin.captureCurrent = (node) => { capturedScript = node; };
                const idSc = childDoc.createElement("script");
                idSc.textContent = "captureCurrent(document.currentScript);";
                childDoc.body.appendChild(idSc);
                if (capturedScript !== idSc) {
                    return "mirror-current-script-identity-null";
                }

                // 11. Codex Round 4c: Custom element attributeChangedCallback fires with namespace on setAttributeNS/removeAttributeNS
                const ceLog = [];
                class NsBox extends HTMLElement {
                    static get observedAttributes() { return ["color"]; }
                    attributeChangedCallback(name, oldVal, newVal, ns) {
                        ceLog.push(`${name}|${oldVal}|${newVal}|${ns}`);
                    }
                }
                customElements.define("x-ns-box", NsBox);
                const ce = document.createElement("x-ns-box");
                ce.setAttributeNS("urn:test", "p:color", "blue");
                ce.removeAttributeNS("urn:test", "color");
                if (ceLog.join(";") !== "color|null|blue|urn:test;color|blue|null|urn:test") {
                    return "ce-ns-callback:" + ceLog.join(";");
                }

                // 12. Codex Round 5: Case-sensitive & null-namespace fast-field extraction (`ID` vs `id`, `CLASS` vs `class`)
                const csDoc = new Document();
                const csRoot = csDoc.createElement("root");
                const csChild = csDoc.createElement("item");
                csChild.setAttributeNS("urn:ns", "id", "namespaced-id");
                csChild.setAttribute("ID", "upper");
                csChild.setAttributeNS(null, "id", "lower");
                csChild.setAttribute("CLASS", "UPPER_CLS");
                csChild.setAttribute("class", "lower_cls");
                csRoot.appendChild(csChild);
                csDoc.appendChild(csRoot);
                if (
                    csDoc.getElementById("lower") !== csChild ||
                    csDoc.getElementById("upper") !== null ||
                    csDoc.getElementById("namespaced-id") !== null ||
                    csDoc.querySelector(".lower_cls") !== csChild ||
                    csDoc.querySelector(".UPPER_CLS") !== null
                ) {
                    return "fast-fields-case-collision";
                }

                // 13. Codex Round 6a: Range.insertNode splitting a Text node in a mirrored same-origin child Tab
                const splitHost = childDoc.createElement("p");
                splitHost.id = "split-host";
                splitHost.textContent = "ab";
                childDoc.body.appendChild(splitHost);
                const splitRange = childDoc.createRange();
                splitRange.setStart(splitHost.firstChild, 1);
                splitRange.setEnd(splitHost.firstChild, 2);
                const insBold = childDoc.createElement("b");
                insBold.textContent = "X";
                splitRange.insertNode(insBold);
                const childSplitHtml = childWin.eval("document.getElementById('split-host').innerHTML");
                if (
                    splitHost.innerHTML !== "a<b>X</b>b" ||
                    childSplitHtml !== "a<b>X</b>b" ||
                    !splitRange.endContainer.isConnected ||
                    splitRange.endContainer.data !== "b" ||
                    splitRange.endOffset !== 1
                ) {
                    return `mirror-range-split:${splitHost.innerHTML}|${childSplitHtml}|${splitRange.endContainer.isConnected}|${splitRange.endContainer.data}`;
                }

                // 14. Codex Round 6b: document.location setter on active, mirrored, and inactive documents
                (() => {
                    "use strict";
                    document.location = "#main-loc-ok";
                    childDoc.location = "#child-loc-ok";
                })();
                if (location.hash !== "#main-loc-ok" || childWin.location.hash !== "#child-loc-ok") {
                    return `doc-location-hash:${location.hash}|${childWin.location.hash}`;
                }
                let inertLocThrew = false;
                try {
                    "use strict";
                    new Document().location = "#nope";
                } catch (err) {
                    inertLocThrew = err instanceof TypeError;
                }
                if (!inertLocThrew) {
                    return "inert-doc-location-did-not-throw";
                }

                // 15. Codex Round 6c: HTML-parsed SVG camelCase tag & attribute canonicalization
                const svgHost = document.createElement("div");
                svgHost.innerHTML = '<svg viewbox="0 0 10 10"><defs><linearGradient id="lg1" gradientunits="userSpaceOnUse"></linearGradient></defs><foreignObject id="fo1"></foreignObject></svg>';
                const lgList = svgHost.getElementsByTagName("linearGradient");
                const foList = svgHost.getElementsByTagName("foreignObject");
                const lgLowerList = svgHost.getElementsByTagName("lineargradient");
                const lgNsList = svgHost.getElementsByTagNameNS("http://www.w3.org/2000/svg", "linearGradient");
                const parsedSvg = svgHost.firstChild;
                if (
                    lgList.length !== 1 ||
                    foList.length !== 1 ||
                    lgLowerList.length !== 0 ||
                    lgNsList.length !== 1 ||
                    lgList[0].localName !== "linearGradient" ||
                    lgList[0].tagName !== "linearGradient" ||
                    foList[0].localName !== "foreignObject" ||
                    parsedSvg.getAttributeNode("viewBox") === null ||
                    lgList[0].getAttributeNode("gradientUnits") === null
                ) {
                    return "svg-canonicalization-broken";
                }

                return "ok";
            })();
        }, 0);
        "##,
    );
    page.wait_until(
        "window.__codexR1 !== 'pending' ? 'done' : 'wait'",
        "done",
        Duration::from_secs(5),
    );
    assert_eq!(page.eval("window.__codexR1"), "ok");
    server.join().unwrap();
}
