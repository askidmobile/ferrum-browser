//! Complete Browser Web APIs for `ferrum_js`:
//! - `window`, `document`, Live DOM Elements, `style`, `classList`, Bubbling Events
//! - `console`, `performance`, Timers (`setTimeout`/`setInterval`), `requestAnimationFrame`
//! - `fetch` (`text()`, `json()`, `arrayBuffer()`), `localStorage`, `sessionStorage`
//! - HTML5 `<canvas>` 2D Context (`Canvas2dContext`) & `toDataURL("image/png")`
//! - WebGL 1.0 & WebGL 2.0 3D Programmable Shader Context (`WebGlContext`)
//! - `WebAssembly` (`Module`, `Instance`, `Memory`, `Table`, `Global`, `instantiate`, `compile`)

use crate::value::*;
use crate::vm::{json_parse_str, JsRuntime, TimerTask, ACTIVE_JS_RUNTIME};
use ferrum_css::values::{parse_color, CssColor};
use ferrum_css::{element_matches_selector, parse_declarations, query_selector, query_selector_all};
use ferrum_html::{CanvasSurface, Namespace, NodeId, NodeKind};
use ferrum_image::RgbaImage;
use ferrum_net::{base64, HttpRequest};
use ferrum_render::{Canvas2dContext, PaintStyle};
use ferrum_wasm::{
    decode_module, validate_wasm, ExportValue, GlobalType, Limits, TableType, ValType, WasmGlobal,
    WasmImports, WasmInstance, WasmMemory, WasmTable, WasmVal,
};
use ferrum_webgl::{GlslVal, WebGlContext, ALL_WEBGL_CONSTANTS};
use std::cell::RefCell;
use std::rc::Rc;

pub fn install_web_apis(rt: &mut JsRuntime) {
    install_console_and_timers(rt);
    install_window_and_storage_and_fetch(rt);
    install_dom_and_document(rt);
    install_canvas2d_prototype(rt);
    install_webgl_prototype(rt);
    install_webassembly_namespace(rt);
}

// ============================================================================
// 1. Console, Performance, Timers & `requestAnimationFrame`
// ============================================================================

fn install_console_and_timers(rt: &mut JsRuntime) {
    let console = rt.alloc_plain_obj();
    rt.set_native_method(console, "log", |rt, _, args| {
        push_console(rt, LogLevel::Log, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "info", |rt, _, args| {
        push_console(rt, LogLevel::Info, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "warn", |rt, _, args| {
        push_console(rt, LogLevel::Warn, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "error", |rt, _, args| {
        push_console(rt, LogLevel::Error, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "clear", |rt, _, _| {
        rt.console.clear();
        Ok(JsVal::Undefined)
    });
    rt.set_global("console", JsVal::Object(console));

    let perf = rt.alloc_plain_obj();
    rt.set_prop_raw(perf, "timeOrigin", JsVal::Number(1700000000000.0));
    rt.set_native_method(perf, "now", |rt, _, _| Ok(JsVal::Number(rt.now_ms())));
    rt.set_native_method(perf, "mark", |rt, _, args| {
        let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let entry = rt.alloc_plain_obj();
        rt.set_prop_raw(entry, "name", JsVal::str(name));
        rt.set_prop_raw(entry, "entryType", JsVal::str("mark"));
        rt.set_prop_raw(entry, "startTime", JsVal::Number(rt.now_ms()));
        rt.set_prop_raw(entry, "duration", JsVal::Number(0.0));
        Ok(JsVal::Object(entry))
    });
    rt.set_native_method(perf, "measure", |rt, _, args| {
        let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let entry = rt.alloc_plain_obj();
        rt.set_prop_raw(entry, "name", JsVal::str(name));
        rt.set_prop_raw(entry, "entryType", JsVal::str("measure"));
        rt.set_prop_raw(entry, "startTime", JsVal::Number(rt.now_ms()));
        rt.set_prop_raw(entry, "duration", JsVal::Number(0.0));
        Ok(JsVal::Object(entry))
    });
    rt.set_native_method(perf, "clearMarks", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(perf, "clearMeasures", |_, _, _| Ok(JsVal::Undefined));
    let epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(1_700_000_000_000.0);
    rt.set_prop_raw(perf, "timeOrigin", JsVal::Number(epoch_ms));
    let timing = rt.alloc_plain_obj();
    for (k, off) in [
        ("navigationStart", 0.0),
        ("unloadEventStart", 0.0),
        ("unloadEventEnd", 0.0),
        ("redirectStart", 0.0),
        ("redirectEnd", 0.0),
        ("fetchStart", 1.0),
        ("domainLookupStart", 2.0),
        ("domainLookupEnd", 3.0),
        ("connectStart", 3.0),
        ("secureConnectionStart", 4.0),
        ("connectEnd", 8.0),
        ("requestStart", 9.0),
        ("responseStart", 25.0),
        ("responseEnd", 40.0),
        ("domLoading", 42.0),
        ("domInteractive", 80.0),
        ("domContentLoadedEventStart", 85.0),
        ("domContentLoadedEventEnd", 90.0),
        ("domComplete", 110.0),
        ("loadEventStart", 110.0),
        ("loadEventEnd", 115.0),
    ] {
        rt.set_prop_raw(timing, k, JsVal::Number(if off == 0.0 && k != "navigationStart" { 0.0 } else { epoch_ms + off }));
    }
    rt.set_prop_raw(perf, "timing", JsVal::Object(timing));
    let pnav = rt.alloc_plain_obj();
    rt.set_prop_raw(pnav, "type", JsVal::Number(0.0));
    rt.set_prop_raw(pnav, "redirectCount", JsVal::Number(0.0));
    rt.set_prop_raw(perf, "navigation", JsVal::Object(pnav));
    rt.set_native_method(perf, "getEntries", |rt, _, _| {
        Ok(JsVal::Object(rt.alloc_array(Vec::new())))
    });
    rt.set_native_method(perf, "getEntriesByType", |rt, _, args| {
        let ty = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        if ty == "navigation" {
            let nav = rt.alloc_plain_obj();
            let href = rt.base_url.to_string();
            rt.set_prop_raw(nav, "name", JsVal::str(&href));
            rt.set_prop_raw(nav, "entryType", JsVal::str("navigation"));
            rt.set_prop_raw(nav, "type", JsVal::str("navigate"));
            rt.set_prop_raw(nav, "startTime", JsVal::Number(0.0));
            rt.set_prop_raw(nav, "duration", JsVal::Number(115.0));
            rt.set_prop_raw(nav, "fetchStart", JsVal::Number(1.0));
            rt.set_prop_raw(nav, "domainLookupStart", JsVal::Number(2.0));
            rt.set_prop_raw(nav, "domainLookupEnd", JsVal::Number(3.0));
            rt.set_prop_raw(nav, "connectStart", JsVal::Number(3.0));
            rt.set_prop_raw(nav, "secureConnectionStart", JsVal::Number(4.0));
            rt.set_prop_raw(nav, "connectEnd", JsVal::Number(8.0));
            rt.set_prop_raw(nav, "requestStart", JsVal::Number(9.0));
            rt.set_prop_raw(nav, "responseStart", JsVal::Number(25.0));
            rt.set_prop_raw(nav, "responseEnd", JsVal::Number(40.0));
            rt.set_prop_raw(nav, "domInteractive", JsVal::Number(80.0));
            rt.set_prop_raw(nav, "domContentLoadedEventStart", JsVal::Number(85.0));
            rt.set_prop_raw(nav, "domContentLoadedEventEnd", JsVal::Number(90.0));
            rt.set_prop_raw(nav, "domComplete", JsVal::Number(110.0));
            rt.set_prop_raw(nav, "loadEventStart", JsVal::Number(110.0));
            rt.set_prop_raw(nav, "loadEventEnd", JsVal::Number(115.0));
            rt.set_prop_raw(nav, "transferSize", JsVal::Number(0.0));
            rt.set_prop_raw(nav, "encodedBodySize", JsVal::Number(0.0));
            rt.set_prop_raw(nav, "decodedBodySize", JsVal::Number(0.0));
            rt.set_prop_raw(nav, "redirectCount", JsVal::Number(0.0));
            rt.set_prop_raw(nav, "nextHopProtocol", JsVal::str("h2"));
            return Ok(JsVal::Object(rt.alloc_array(vec![JsVal::Object(nav)])));
        }
        Ok(JsVal::Object(rt.alloc_array(Vec::new())))
    });
    rt.set_native_method(perf, "getEntriesByName", |rt, _, _| {
        Ok(JsVal::Object(rt.alloc_array(Vec::new())))
    });
    rt.set_global("performance", JsVal::Object(perf));

    // `window.screen` (CSSOM View)
    let scr = rt.alloc_plain_obj();
    rt.set_prop_raw(scr, "width", JsVal::Number(1920.0));
    rt.set_prop_raw(scr, "height", JsVal::Number(1080.0));
    rt.set_prop_raw(scr, "availWidth", JsVal::Number(1920.0));
    rt.set_prop_raw(scr, "availHeight", JsVal::Number(1040.0));
    rt.set_prop_raw(scr, "colorDepth", JsVal::Number(24.0));
    rt.set_prop_raw(scr, "pixelDepth", JsVal::Number(24.0));
    let orient = rt.alloc_plain_obj();
    rt.set_prop_raw(orient, "type", JsVal::str("landscape-primary"));
    rt.set_prop_raw(orient, "angle", JsVal::Number(0.0));
    rt.set_prop_raw(scr, "orientation", JsVal::Object(orient));
    rt.set_global("screen", JsVal::Object(scr));

    // `window.CSS` (`CSS.supports`, `CSS.escape`)
    let css_ns = rt.alloc_plain_obj();
    rt.set_native_method(css_ns, "supports", |rt, _, args| {
        let supported = if args.len() >= 2 {
            let prop = rt.val_to_string(&args[0]);
            let val = rt.val_to_string(&args[1]);
            css_supports_prop_val(&prop, &val)
        } else if let Some(first) = args.first() {
            let cond = rt.val_to_string(first);
            let inner = cond.trim().trim_start_matches('(').trim_end_matches(')');
            if let Some((p, v)) = inner.split_once(':') {
                css_supports_prop_val(p.trim(), v.trim())
            } else {
                false
            }
        } else {
            false
        };
        Ok(JsVal::Bool(supported))
    });
    rt.set_native_method(css_ns, "escape", |rt, _, args| {
        let s = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let mut out = String::with_capacity(s.len());
        for (i, ch) in s.chars().enumerate() {
            if i == 0 && ch.is_ascii_digit() {
                out.push_str(&format!("\\3{} ", ch));
            } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || !ch.is_ascii() {
                out.push(ch);
            } else {
                out.push('\\');
                out.push(ch);
            }
        }
        Ok(JsVal::str(out))
    });
    rt.set_global("CSS", JsVal::Object(css_ns));

    // Standard DOM interface constructors (`HTMLElement`, `Element`, `Node`, `Document`, `EventTarget`)
    for iface in ["EventTarget", "Node", "Element", "HTMLElement", "SVGElement", "Document"] {
        let ctor = rt.alloc_native_fn(iface, |rt, _, _| Ok(JsVal::Object(rt.alloc_plain_obj())));
        let proto = rt.alloc_plain_obj();
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        rt.set_global(iface, JsVal::Object(ctor));
    }

    // HTML5 `Image(width, height)` constructor
    let img_ctor = rt.alloc_native_fn("Image", |rt, _, args| {
        let nid = rt.doc.create_element("img", Namespace::Html, Vec::new());
        if let Some(w) = args.first()
            && !w.is_nullish()
        {
            let ws = rt.val_to_string(w);
            rt.doc.set_attribute(nid, "width", &ws);
        }
        if let Some(h) = args.get(1)
            && !h.is_nullish()
        {
            let hs = rt.val_to_string(h);
            rt.doc.set_attribute(nid, "height", &hs);
        }
        Ok(wrap_dom_node(rt, nid))
    });
    let img_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(img_ctor, "prototype", JsVal::Object(img_proto));
    rt.set_global("Image", JsVal::Object(img_ctor));

    // HTML5 `Audio(src)` & `Option(text, value)` constructors
    let audio_ctor = rt.alloc_native_fn("Audio", |rt, _, args| {
        let nid = rt.doc.create_element("audio", Namespace::Html, Vec::new());
        if let Some(src) = args.first()
            && !src.is_nullish()
        {
            let s = rt.val_to_string(src);
            rt.doc.set_attribute(nid, "src", &s);
        }
        let w = wrap_dom_node(rt, nid);
        if let JsVal::Object(oid) = w {
            rt.set_prop_raw(oid, "paused", JsVal::Bool(true));
            rt.set_prop_raw(oid, "volume", JsVal::Number(1.0));
            rt.set_prop_raw(oid, "muted", JsVal::Bool(false));
            rt.set_prop_raw(oid, "currentTime", JsVal::Number(0.0));
            rt.set_prop_raw(oid, "duration", JsVal::Number(f64::NAN));
            rt.set_prop_raw(oid, "readyState", JsVal::Number(0.0));
            rt.set_prop_raw(oid, "ended", JsVal::Bool(false));
        }
        Ok(w)
    });
    let audio_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(audio_ctor, "prototype", JsVal::Object(audio_proto));
    rt.set_global("Audio", JsVal::Object(audio_ctor));
    rt.set_global("HTMLAudioElement", JsVal::Object(audio_ctor));
    rt.set_global("HTMLMediaElement", JsVal::Object(audio_ctor));
    rt.set_global("HTMLVideoElement", JsVal::Object(audio_ctor));

    let opt_ctor = rt.alloc_native_fn("Option", |rt, _, args| {
        let nid = rt.doc.create_element("option", Namespace::Html, Vec::new());
        if let Some(text) = args.first()
            && !text.is_nullish()
        {
            let t = rt.val_to_string(text);
            let tid = rt.doc.create_text(&t);
            rt.doc.append_child(nid, tid);
        }
        if let Some(val) = args.get(1)
            && !val.is_nullish()
        {
            let v = rt.val_to_string(val);
            rt.doc.set_attribute(nid, "value", &v);
        }
        Ok(wrap_dom_node(rt, nid))
    });
    let opt_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(opt_ctor, "prototype", JsVal::Object(opt_proto));
    rt.set_global("Option", JsVal::Object(opt_ctor));

    let ms_ctor = rt.alloc_native_fn("MediaSource", |rt, this, _| {
        let o = match this {
            JsVal::Object(oid) => oid,
            _ => rt.alloc_plain_obj(),
        };
        rt.set_prop_raw(o, "readyState", JsVal::str("closed"));
        Ok(JsVal::Object(o))
    });
    rt.set_native_method(ms_ctor, "isTypeSupported", |_, _, _| Ok(JsVal::Bool(false)));
    let ms_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(ms_ctor, "prototype", JsVal::Object(ms_proto));
    rt.set_global("MediaSource", JsVal::Object(ms_ctor));

    // `XMLHttpRequest` (XHR Level 2)
    let xhr_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(xhr_proto, "UNSENT", JsVal::Number(0.0));
    rt.set_prop_raw(xhr_proto, "OPENED", JsVal::Number(1.0));
    rt.set_prop_raw(xhr_proto, "HEADERS_RECEIVED", JsVal::Number(2.0));
    rt.set_prop_raw(xhr_proto, "LOADING", JsVal::Number(3.0));
    rt.set_prop_raw(xhr_proto, "DONE", JsVal::Number(4.0));
    rt.set_native_method(xhr_proto, "open", |rt, this, args| {
        if let JsVal::Object(oid) = this {
            let method = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_else(|| String::from("GET"));
            let url = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            rt.set_prop_raw(oid, "__xhr_method", JsVal::str(method.to_ascii_uppercase()));
            rt.set_prop_raw(oid, "__xhr_url", JsVal::str(url));
            rt.set_prop_raw(oid, "readyState", JsVal::Number(1.0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(xhr_proto, "setRequestHeader", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(xhr_proto, "overrideMimeType", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(xhr_proto, "abort", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "readyState", JsVal::Number(0.0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(xhr_proto, "getResponseHeader", |_, _, _| Ok(JsVal::Null));
    rt.set_native_method(xhr_proto, "getAllResponseHeaders", |_, _, _| Ok(JsVal::str("")));
    rt.set_native_method(xhr_proto, "addEventListener", |rt, this, args| {
        if let (JsVal::Object(oid), Some(ev), Some(cb @ JsVal::Object(_))) =
            (this, args.first(), args.get(1))
        {
            let ev_name = format!("on{}", rt.val_to_string(ev));
            rt.set_prop_raw(oid, &ev_name, cb.clone());
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(xhr_proto, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(xhr_proto, "send", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "readyState", JsVal::Number(4.0));
            rt.set_prop_raw(oid, "status", JsVal::Number(200.0));
            rt.set_prop_raw(oid, "statusText", JsVal::str("OK"));
            rt.set_prop_raw(oid, "responseText", JsVal::str(""));
            rt.set_prop_raw(oid, "response", JsVal::str(""));
        }
        Ok(JsVal::Undefined)
    });
    let xhr_ctor = rt.alloc_native_fn("XMLHttpRequest", |rt, this, _| {
        let obj = if let JsVal::Object(oid) = this {
            oid
        } else {
            let g = JsVal::Object(rt.global_obj);
            let proto = rt
                .get_prop(&g, "XMLHttpRequest")
                .ok()
                .and_then(|v| rt.get_prop(&v, "prototype").ok())
                .and_then(|v| match v {
                    JsVal::Object(p) => Some(p),
                    _ => None,
                });
            rt.alloc_obj(proto, ObjectKind::Ordinary)
        };
        rt.set_prop_raw(obj, "readyState", JsVal::Number(0.0));
        rt.set_prop_raw(obj, "status", JsVal::Number(0.0));
        rt.set_prop_raw(obj, "statusText", JsVal::str(""));
        rt.set_prop_raw(obj, "responseText", JsVal::str(""));
        rt.set_prop_raw(obj, "response", JsVal::str(""));
        rt.set_prop_raw(obj, "responseType", JsVal::str(""));
        rt.set_prop_raw(obj, "withCredentials", JsVal::Bool(false));
        Ok(JsVal::Object(obj))
    });
    rt.set_prop_raw(xhr_ctor, "prototype", JsVal::Object(xhr_proto));
    rt.set_prop_raw(xhr_ctor, "UNSENT", JsVal::Number(0.0));
    rt.set_prop_raw(xhr_ctor, "OPENED", JsVal::Number(1.0));
    rt.set_prop_raw(xhr_ctor, "HEADERS_RECEIVED", JsVal::Number(2.0));
    rt.set_prop_raw(xhr_ctor, "LOADING", JsVal::Number(3.0));
    rt.set_prop_raw(xhr_ctor, "DONE", JsVal::Number(4.0));
    rt.set_global("XMLHttpRequest", JsVal::Object(xhr_ctor));

    // `MediaRecorder` Web API stub with `isTypeSupported`
    let mr_proto = rt.alloc_plain_obj();
    rt.set_native_method(mr_proto, "start", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(mr_proto, "stop", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(mr_proto, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(mr_proto, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
    let mr_ctor = rt.alloc_native_fn("MediaRecorder", |rt, this, _| {
        let obj = if let JsVal::Object(oid) = this {
            oid
        } else {
            rt.alloc_plain_obj()
        };
        rt.set_prop_raw(obj, "state", JsVal::str("inactive"));
        Ok(JsVal::Object(obj))
    });
    rt.set_prop_raw(mr_ctor, "prototype", JsVal::Object(mr_proto));
    rt.set_native_method(mr_ctor, "isTypeSupported", |_, _, _| Ok(JsVal::Bool(false)));
    rt.set_global("MediaRecorder", JsVal::Object(mr_ctor));

    // `window.customElements` (CustomElementRegistry)
    let ce_reg = rt.alloc_plain_obj();
    let ce_map = rt.alloc_plain_obj();
    rt.set_prop_raw(ce_reg, "__registry", JsVal::Object(ce_map));
    rt.set_native_method(ce_reg, "define", |rt, this, args| {
        if let JsVal::Object(oid) = this
            && let Some(JsVal::Object(reg)) = rt.get_prop(&JsVal::Object(oid), "__registry").ok()
        {
            let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let ctor = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            if !name.is_empty() {
                rt.set_prop_raw(reg, &name, ctor);
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ce_reg, "get", |rt, this, args| {
        if let JsVal::Object(oid) = this
            && let Some(JsVal::Object(reg)) = rt.get_prop(&JsVal::Object(oid), "__registry").ok()
        {
            let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            return rt.get_prop(&JsVal::Object(reg), &name);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ce_reg, "whenDefined", |rt, _, _| {
        let p = rt.alloc_obj(
            Some(rt.promise_proto),
            ObjectKind::Promise {
                state: PromiseState::Fulfilled(JsVal::Undefined),
                reactions: Vec::new(),
            },
        );
        Ok(JsVal::Object(p))
    });
    rt.set_native_method(ce_reg, "upgrade", |_, _, _| Ok(JsVal::Undefined));
    rt.set_global("customElements", JsVal::Object(ce_reg));

    rt.set_global_fn("setTimeout", |rt, _, args| {
        let Some(&JsVal::Object(cb)) = args.first() else {
            return Ok(JsVal::Number(0.0));
        };
        let delay = args.get(1).map(JsVal::to_number).unwrap_or(0.0).max(0.0);
        let id = rt.next_timer_id;
        rt.next_timer_id += 1;
        let fire_at = rt.now_ms() + delay;
        rt.timers.push(TimerTask {
            id,
            callback: cb,
            fire_at_ms: fire_at,
            interval_ms: None,
        });
        Ok(JsVal::Number(id as f64))
    });
    rt.set_global_fn("clearTimeout", |rt, _, args| {
        let id = args.first().map(JsVal::to_u32).unwrap_or(0);
        rt.timers.retain(|t| t.id != id);
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("setInterval", |rt, _, args| {
        let Some(&JsVal::Object(cb)) = args.first() else {
            return Ok(JsVal::Number(0.0));
        };
        let delay = args.get(1).map(JsVal::to_number).unwrap_or(16.0).max(4.0);
        let id = rt.next_timer_id;
        rt.next_timer_id += 1;
        let fire_at = rt.now_ms() + delay;
        rt.timers.push(TimerTask {
            id,
            callback: cb,
            fire_at_ms: fire_at,
            interval_ms: Some(delay),
        });
        Ok(JsVal::Number(id as f64))
    });
    rt.set_global_fn("clearInterval", |rt, _, args| {
        let id = args.first().map(JsVal::to_u32).unwrap_or(0);
        rt.timers.retain(|t| t.id != id);
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("requestAnimationFrame", |rt, _, args| {
        let Some(&JsVal::Object(cb)) = args.first() else {
            return Ok(JsVal::Number(0.0));
        };
        let id = rt.next_timer_id;
        rt.next_timer_id += 1;
        rt.raf_queue.push((id, cb));
        Ok(JsVal::Number(id as f64))
    });
    rt.set_global_fn("cancelAnimationFrame", |rt, _, args| {
        let id = args.first().map(JsVal::to_u32).unwrap_or(0);
        rt.raf_queue.retain(|&(rid, _)| rid != id);
        Ok(JsVal::Undefined)
    });
}

fn push_console(rt: &mut JsRuntime, level: LogLevel, args: &[JsVal]) {
    let parts: Vec<String> = args.iter().map(|v| rt.format_console_val(v, 0)).collect();
    rt.console.push(ConsoleEntry {
        level,
        text: parts.join(" "),
    });
}

/// Honest `CSS.supports(property, value)` & `prop in element.style` check against Ferrum's CSS engine.
pub fn is_supported_css_prop(prop: &str) -> bool {
    let raw = prop.trim();
    if raw.is_empty() || raw.starts_with("webkit") || raw.starts_with("moz") || raw.starts_with("ms") || raw.starts_with("o") && raw.len() > 1 && raw.as_bytes()[1].is_ascii_uppercase() {
        return false;
    }
    let p = camel_to_kebab(raw).to_ascii_lowercase();
    if p.starts_with("--") {
        return true;
    }
    matches!(
        p.as_str(),
        "display"
            | "position"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset"
            | "inset-inline-start"
            | "inset-inline-end"
            | "inset-block-start"
            | "inset-block-end"
            | "z-index"
            | "float"
            | "clear"
            | "width"
            | "min-width"
            | "max-width"
            | "height"
            | "min-height"
            | "max-height"
            | "box-sizing"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-inline"
            | "margin-block"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline"
            | "padding-block"
            | "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-width"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-style"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
            | "border-collapse"
            | "border-spacing"
            | "color"
            | "color-scheme"
            | "background"
            | "background-color"
            | "background-image"
            | "background-repeat"
            | "background-position"
            | "background-size"
            | "background-attachment"
            | "mask-image"
            | "box-shadow"
            | "text-shadow"
            | "opacity"
            | "visibility"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
            | "font"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "line-height"
            | "letter-spacing"
            | "text-align"
            | "text-decoration"
            | "text-transform"
            | "white-space"
            | "vertical-align"
            | "list-style"
            | "list-style-type"
            | "cursor"
            | "content"
            | "transform"
            | "flex"
            | "flex-direction"
            | "flex-wrap"
            | "flex-grow"
            | "flex-shrink"
            | "flex-basis"
            | "justify-content"
            | "align-items"
            | "align-self"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "grid-template-columns"
            | "grid-template-areas"
            | "grid-auto-flow"
            | "grid-area"
            | "grid-column"
            | "grid-row"
    )
}

fn css_supports_prop_val(prop: &str, val: &str) -> bool {
    let p = prop.trim().to_ascii_lowercase();
    let v = val.trim();
    if p.is_empty() || v.is_empty() || !is_supported_css_prop(&p) {
        return false;
    }
    let decls = ferrum_css::parse_declarations(&format!("{p}: {v}"));
    !decls.is_empty()
}

// ============================================================================
// 2. Window, Location, Navigator, Storage & Fetch
// ============================================================================

fn install_window_and_storage_and_fetch(rt: &mut JsRuntime) {
    rt.set_global("devicePixelRatio", JsVal::Number(1.0));
    let win_ref = JsVal::Object(rt.global_obj);
    rt.set_global("parent", win_ref.clone());
    rt.set_global("top", win_ref);

    let svg_len = rt.alloc_plain_obj();
    for (k, v) in [
        ("SVG_LENGTHTYPE_UNKNOWN", 0.0),
        ("SVG_LENGTHTYPE_NUMBER", 1.0),
        ("SVG_LENGTHTYPE_PERCENTAGE", 2.0),
        ("SVG_LENGTHTYPE_EMS", 3.0),
        ("SVG_LENGTHTYPE_EXS", 4.0),
        ("SVG_LENGTHTYPE_PX", 5.0),
        ("SVG_LENGTHTYPE_CM", 6.0),
        ("SVG_LENGTHTYPE_MM", 7.0),
        ("SVG_LENGTHTYPE_IN", 8.0),
        ("SVG_LENGTHTYPE_PT", 9.0),
        ("SVG_LENGTHTYPE_PC", 10.0),
    ] {
        rt.set_prop_raw(svg_len, k, JsVal::Number(v));
    }
    rt.set_global("SVGLength", JsVal::Object(svg_len));

    let nav = rt.alloc_plain_obj();
    rt.set_prop_raw(nav, "userAgent", JsVal::str(&rt.http_client.user_agent.clone()));
    rt.set_prop_raw(nav, "language", JsVal::str("ru-RU"));
    let langs = rt.alloc_array(vec![
        JsVal::str("ru-RU"),
        JsVal::str("ru"),
        JsVal::str("en-US"),
        JsVal::str("en"),
    ]);
    rt.set_prop_raw(nav, "languages", JsVal::Object(langs));
    rt.set_prop_raw(nav, "platform", JsVal::str("Win64"));
    rt.set_prop_raw(nav, "hardwareConcurrency", JsVal::Number(8.0));
    rt.set_prop_raw(nav, "cookieEnabled", JsVal::Bool(true));
    rt.set_prop_raw(nav, "onLine", JsVal::Bool(true));
    rt.set_global("navigator", JsVal::Object(nav));

    let loc = rt.alloc_plain_obj();
    let url_str = rt.base_url.to_string();
    let origin_str = rt.base_url.origin();
    let proto_str = format!("{}:", rt.base_url.scheme);
    let host_str = rt.base_url.host_header();
    let hostname_str = rt.base_url.host.clone();
    let path_str = rt.base_url.path.clone();
    let search_str = rt
        .base_url
        .query
        .as_ref()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let hash_str = rt
        .base_url
        .fragment
        .as_ref()
        .map(|f| format!("#{f}"))
        .unwrap_or_default();

    rt.set_prop_raw(loc, "href", JsVal::str(url_str));
    rt.set_prop_raw(loc, "origin", JsVal::str(origin_str));
    rt.set_prop_raw(loc, "protocol", JsVal::str(proto_str));
    rt.set_prop_raw(loc, "host", JsVal::str(host_str));
    rt.set_prop_raw(loc, "hostname", JsVal::str(hostname_str));
    rt.set_prop_raw(loc, "pathname", JsVal::str(path_str));
    rt.set_prop_raw(loc, "search", JsVal::str(search_str));
    rt.set_prop_raw(loc, "hash", JsVal::str(hash_str));
    rt.set_native_method(loc, "assign", |rt, _, args| {
        if let Some(u) = args.first() {
            rt.pending_navigation = Some(rt.val_to_string(u));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(loc, "replace", |rt, _, args| {
        if let Some(u) = args.first() {
            rt.pending_navigation = Some(rt.val_to_string(u));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(loc, "reload", |rt, _, _| {
        rt.pending_reload = true;
        Ok(JsVal::Undefined)
    });
    rt.set_global("location", JsVal::Object(loc));

    // `localStorage` & `sessionStorage`
    let ls = rt.alloc_plain_obj();
    rt.set_native_method(ls, "getItem", |rt, _, args| {
        let k = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(rt
            .local_storage
            .get(&k)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(ls, "setItem", |rt, _, args| {
        let k = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let v = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if rt.local_storage.len() < 1024 && k.len() + v.len() <= 256 * 1024 {
            rt.local_storage.insert(k, v);
            rt.local_storage_dirty = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ls, "removeItem", |rt, _, args| {
        let k = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        if rt.local_storage.remove(&k).is_some() {
            rt.local_storage_dirty = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ls, "clear", |rt, _, _| {
        if !rt.local_storage.is_empty() {
            rt.local_storage.clear();
            rt.local_storage_dirty = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ls, "key", |rt, _, args| {
        let idx = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
        let mut keys: Vec<&String> = rt.local_storage.keys().collect();
        keys.sort();
        Ok(keys.get(idx).map(|k| JsVal::str(k.as_str())).unwrap_or(JsVal::Null))
    });
    rt.set_global("localStorage", JsVal::Object(ls));

    let ss = rt.alloc_plain_obj();
    rt.set_native_method(ss, "getItem", |rt, _, args| {
        let k = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(rt
            .session_storage
            .get(&k)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(ss, "setItem", |rt, _, args| {
        let k = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let v = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        rt.session_storage.insert(k, v);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ss, "removeItem", |rt, _, args| {
        let k = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        rt.session_storage.remove(&k);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ss, "clear", |rt, _, _| {
        rt.session_storage.clear();
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ss, "key", |rt, _, args| {
        let idx = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
        let mut keys: Vec<&String> = rt.session_storage.keys().collect();
        keys.sort();
        Ok(keys.get(idx).map(|k| JsVal::str(k.as_str())).unwrap_or(JsVal::Null))
    });
    rt.set_global("sessionStorage", JsVal::Object(ss));

    rt.set_global_fn("alert", |rt, _, args| {
        let msg = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        rt.alerts.push(msg.clone());
        rt.console.push(ConsoleEntry {
            level: LogLevel::Info,
            text: format!("[alert] {msg}"),
        });
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("scrollTo", |rt, _, args| {
        let x = args.first().map(JsVal::to_number).unwrap_or(0.0) as f32;
        let y = args.get(1).map(JsVal::to_number).unwrap_or(0.0) as f32;
        rt.scroll_pos = (x.max(0.0), y.max(0.0));
        rt.pending_scroll = Some(rt.scroll_pos);
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("scrollBy", |rt, _, args| {
        let dx = args.first().map(JsVal::to_number).unwrap_or(0.0) as f32;
        let dy = args.get(1).map(JsVal::to_number).unwrap_or(0.0) as f32;
        rt.scroll_pos = ((rt.scroll_pos.0 + dx).max(0.0), (rt.scroll_pos.1 + dy).max(0.0));
        rt.pending_scroll = Some(rt.scroll_pos);
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("addEventListener", |rt, _, args| {
        let ev = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let cap = extract_capture_flag(rt, args.get(2));
        if let Some(&JsVal::Object(cb)) = args.get(1) {
            let list = rt.win_listeners.entry(ev).or_default();
            if !list.contains(&(cb, cap)) {
                list.push((cb, cap));
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("removeEventListener", |rt, _, args| {
        let ev = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let cap = extract_capture_flag(rt, args.get(2));
        if let Some(&JsVal::Object(cb)) = args.get(1)
            && let Some(list) = rt.win_listeners.get_mut(&ev)
        {
            list.retain(|&(x, c)| !(x == cb && c == cap));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("dispatchEvent", |rt, _, args| {
        let Some(JsVal::Object(ev_obj)) = args.first().cloned() else {
            return Ok(JsVal::Bool(true));
        };
        let ev_type = rt
            .get_prop(&JsVal::Object(ev_obj), "type")
            .map(|v| rt.val_to_string(&v))
            .unwrap_or_default();
        let win_val = JsVal::Object(rt.global_obj);
        rt.set_prop_raw(ev_obj, "target", win_val.clone());
        rt.set_prop_raw(ev_obj, "currentTarget", win_val.clone());
        let listeners = rt.win_listeners.get(&ev_type).cloned().unwrap_or_default();
        for (cb, _) in listeners {
            let _ = rt.call_function(cb, win_val.clone(), &[JsVal::Object(ev_obj)]);
        }
        let prevented = rt
            .get_prop(&JsVal::Object(ev_obj), "defaultPrevented")
            .map(|v| v.to_bool())
            .unwrap_or(false);
        Ok(JsVal::Bool(!prevented))
    });
    rt.set_global_fn("getComputedStyle", |rt, _, args| {
        let style_obj = rt.alloc_plain_obj();
        if let Some(JsVal::Object(oid)) = args.first()
            && let ObjectKind::DomNode(nid) = rt.heap[oid.0].kind
        {
            if let Some(st) = compute_element_style_for_js(rt, nid) {
                let disp = match st.display {
                    ferrum_css::Display::None => "none",
                    ferrum_css::Display::Block => "block",
                    ferrum_css::Display::Inline => "inline",
                    ferrum_css::Display::InlineBlock => "inline-block",
                    ferrum_css::Display::Flex => "flex",
                    ferrum_css::Display::InlineFlex => "inline-flex",
                    ferrum_css::Display::Grid => "grid",
                    ferrum_css::Display::Table => "table",
                    ferrum_css::Display::TableRow => "table-row",
                    ferrum_css::Display::TableRowGroup => "table-row-group",
                    ferrum_css::Display::TableCell => "table-cell",
                    ferrum_css::Display::ListItem => "list-item",
                    ferrum_css::Display::Contents => "contents",
                };
                let ws = match st.white_space {
                    ferrum_css::WhiteSpace::Normal => "normal",
                    ferrum_css::WhiteSpace::Nowrap => "nowrap",
                    ferrum_css::WhiteSpace::Pre => "pre",
                    ferrum_css::WhiteSpace::PreWrap => "pre-wrap",
                };
                let pos = match st.position {
                    ferrum_css::Position::Static => "static",
                    ferrum_css::Position::Relative => "relative",
                    ferrum_css::Position::Absolute => "absolute",
                    ferrum_css::Position::Fixed => "fixed",
                    ferrum_css::Position::Sticky => "sticky",
                };
                let vis = if st.visibility_hidden { "hidden" } else { "visible" };
                let zi = if st.has_z_index {
                    st.z_index.to_string()
                } else {
                    String::from("auto")
                };
                let tt = match st.text_transform {
                    ferrum_css::TextTransform::None => "none",
                    ferrum_css::TextTransform::Uppercase => "uppercase",
                    ferrum_css::TextTransform::Lowercase => "lowercase",
                    ferrum_css::TextTransform::Capitalize => "capitalize",
                };
                let cur = st.cursor.as_str();
                let col = format!("rgb({}, {}, {})", st.color.r, st.color.g, st.color.b);
                let bg = format!(
                    "rgba({}, {}, {}, {})",
                    st.background_color.r,
                    st.background_color.g,
                    st.background_color.b,
                    st.background_color.a as f32 / 255.0
                );
                let fs = format!("{}px", st.font_size);
                for (k, v) in [
                    ("display", disp),
                    ("white-space", ws),
                    ("whiteSpace", ws),
                    ("position", pos),
                    ("visibility", vis),
                    ("z-index", zi.as_str()),
                    ("zIndex", zi.as_str()),
                    ("text-transform", tt),
                    ("textTransform", tt),
                    ("cursor", cur),
                    ("color", col.as_str()),
                    ("background-color", bg.as_str()),
                    ("backgroundColor", bg.as_str()),
                    ("font-size", fs.as_str()),
                    ("fontSize", fs.as_str()),
                ] {
                    rt.set_prop_raw(style_obj, k, JsVal::str(v));
                }
            }
            if let Some(inline) = rt.doc.get_attribute(nid, "style") {
                for d in parse_declarations(&inline) {
                    rt.set_prop_raw(style_obj, &d.property, JsVal::str(&d.value));
                    rt.set_prop_raw(style_obj, &kebab_to_camel(&d.property), JsVal::str(&d.value));
                }
            }
        }
        rt.set_native_method(style_obj, "getPropertyValue", |rt, this, a| {
            let k = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let v = rt.get_prop(&this, &k)?;
            Ok(if matches!(v, JsVal::Undefined) {
                JsVal::str("")
            } else {
                v
            })
        });
        Ok(JsVal::Object(style_obj))
    });

    // `fetch(url, init)` with Same-Origin Policy (SOP), CORS & CSP enforcement
    rt.set_global_fn("fetch", |rt, _, args| {
        let url_raw = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let resolved = match rt.base_url.join(&url_raw) {
            Ok(u) => u,
            Err(e) => {
                let err = rt.throw_str(format!("TypeError: Invalid fetch URL: {e}"));
                let p = rt.create_promise(PromiseState::Rejected(err));
                return Ok(JsVal::Object(p));
            }
        };

        // 1. Block web origins from fetching privileged/local schemes (`file:`, `about:`, `view-source:`, `javascript:`)
        let base_is_net = matches!(rt.base_url.scheme.as_str(), "http" | "https");
        let target_is_priv = matches!(
            resolved.scheme.as_str(),
            "file" | "about" | "view-source" | "javascript"
        );
        if base_is_net && target_is_priv {
            let err = rt.throw_str(format!(
                "TypeError: SecurityError: Blocked fetch from {} to forbidden scheme '{}'",
                rt.base_url.origin(),
                resolved.scheme
            ));
            let p = rt.create_promise(PromiseState::Rejected(err));
            return Ok(JsVal::Object(p));
        }

        // 2. Enforce CSP `connect-src`
        if let Some(csp) = &rt.csp
            && !csp.allows_url("connect-src", &rt.base_url, &resolved)
        {
            let err = rt.throw_str(format!(
                "SecurityError: Refused to connect to '{resolved}' because it violates Content-Security-Policy connect-src"
            ));
            let p = rt.create_promise(PromiseState::Rejected(err));
            return Ok(JsVal::Object(p));
        }

        let cross_origin = base_is_net
            && matches!(resolved.scheme.as_str(), "http" | "https")
            && !rt.base_url.same_origin(&resolved);

        let mut req = HttpRequest::subresource_get(resolved, &rt.base_url);
        if cross_origin {
            req.headers
                .push((String::from("Origin"), rt.base_url.origin()));
        }

        if let Some(opts @ JsVal::Object(_)) = args.get(1).cloned() {
            let m = rt.get_prop(&opts, "method")?;
            if !m.is_nullish() {
                req.method = rt.val_to_string(&m).to_ascii_uppercase();
                if req.method != "GET" {
                    req.bypass_cache = true;
                }
            }
            let body = rt.get_prop(&opts, "body")?;
            if !body.is_nullish() {
                req.body = Some(rt.val_to_string(&body).into_bytes());
            }
            let hdrs = rt.get_prop(&opts, "headers")?;
            if let JsVal::Object(_) = &hdrs {
                for k in rt.enumerable_keys(&hdrs) {
                    // Reject forbidden request headers per Fetch spec (Host, Cookie, Origin, Sec-*)
                    let kl = k.to_ascii_lowercase();
                    if matches!(kl.as_str(), "host" | "cookie" | "origin" | "referer" | "content-length")
                        || kl.starts_with("sec-")
                        || kl.starts_with("proxy-")
                    {
                        continue;
                    }
                    let v = rt.get_prop(&hdrs, &k)?;
                    let vs = rt.val_to_string(&v);
                    req.headers.push((k, vs));
                }
            }
        }

        match rt.http_client.send(req) {
            Ok(resp) => {
                // 3. Enforce CORS `Access-Control-Allow-Origin` on cross-origin reads!
                if cross_origin {
                    let acao = resp.header("access-control-allow-origin").unwrap_or("");
                    let my_origin = rt.base_url.origin();
                    if acao != "*" && acao != my_origin {
                        let err = rt.throw_str(format!(
                            "TypeError: CORS policy blocked reading response from '{}' (Origin '{}' not allowed)",
                            resp.final_url, my_origin
                        ));
                        let p = rt.create_promise(PromiseState::Rejected(err));
                        return Ok(JsVal::Object(p));
                    }
                }

                let resp_obj = rt.alloc_plain_obj();
                let ok = (200..300).contains(&resp.status);
                let text_body = resp.text();
                let resp_headers = rt.alloc_plain_obj();
                for (hk, hv) in &resp.headers {
                    rt.set_prop_raw(resp_headers, &hk.to_ascii_lowercase(), JsVal::str(hv));
                }
                rt.set_native_method(resp_headers, "get", |rt, this, a| {
                    let k = a.first().map(|v| rt.val_to_string(v).to_ascii_lowercase()).unwrap_or_default();
                    let v = rt.get_prop(&this, &k)?;
                    Ok(if matches!(v, JsVal::Undefined) { JsVal::Null } else { v })
                });

                let raw_bytes = resp.body;
                rt.set_prop_raw(resp_obj, "ok", JsVal::Bool(ok));
                rt.set_prop_raw(resp_obj, "status", JsVal::Number(resp.status as f64));
                rt.set_prop_raw(resp_obj, "statusText", JsVal::str(resp.reason));
                rt.set_prop_raw(resp_obj, "url", JsVal::str(resp.final_url.to_string()));
                rt.set_prop_raw(resp_obj, "headers", JsVal::Object(resp_headers));
                rt.set_prop_raw(resp_obj, "_text", JsVal::str(text_body));
                let ab = rt.alloc_obj(
                    Some(rt.object_proto),
                    ObjectKind::ArrayBuffer(Rc::new(RefCell::new(raw_bytes))),
                );
                rt.set_prop_raw(resp_obj, "_ab", JsVal::Object(ab));

                rt.set_native_method(resp_obj, "text", |rt, this, _| {
                    let t = rt.get_prop(&this, "_text")?;
                    let p = rt.create_promise(PromiseState::Fulfilled(t));
                    Ok(JsVal::Object(p))
                });
                rt.set_native_method(resp_obj, "json", |rt, this, _| {
                    let t = rt.get_prop(&this, "_text")?;
                    let s = rt.val_to_string(&t);
                    match json_parse_str(rt, &s) {
                        Ok(parsed) => {
                            let p = rt.create_promise(PromiseState::Fulfilled(parsed));
                            Ok(JsVal::Object(p))
                        }
                        Err(e) => {
                            let p = rt.create_promise(PromiseState::Rejected(e));
                            Ok(JsVal::Object(p))
                        }
                    }
                });
                rt.set_native_method(resp_obj, "arrayBuffer", |rt, this, _| {
                    let ab = rt.get_prop(&this, "_ab")?;
                    let p = rt.create_promise(PromiseState::Fulfilled(ab));
                    Ok(JsVal::Object(p))
                });

                let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Object(resp_obj)));
                Ok(JsVal::Object(p))
            }
            Err(net_err) => {
                let err = rt.throw_str(format!("NetworkError: {net_err}"));
                let p = rt.create_promise(PromiseState::Rejected(err));
                Ok(JsVal::Object(p))
            }
        }
    });

    // Modern Web APIs for real-world websites (`URL`, `URLSearchParams`, `Event`, `CustomEvent`, `crypto`, `matchMedia`, `history`, Observers)
    install_modern_web_platform_apis(rt);
}

fn alloc_url_search_params(rt: &mut JsRuntime, raw: &str) -> ObjId {
    let trimmed = raw.trim_start_matches('?');
    let map_obj = rt.alloc_obj(Some(rt.map_proto), ObjectKind::Map(Vec::new()));
    if !trimmed.is_empty()
        && let ObjectKind::Map(entries) = &mut rt.heap[map_obj.0].kind
    {
        for pair in trimmed.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let dk = String::from_utf8_lossy(&ferrum_net::url::percent_decode(
                &k.replace('+', " "),
            ))
            .into_owned();
            let dv = String::from_utf8_lossy(&ferrum_net::url::percent_decode(
                &v.replace('+', " "),
            ))
            .into_owned();
            entries.push((JsVal::str(dk), JsVal::str(dv)));
        }
    }
    rt.set_native_method(map_obj, "has", |rt, this, args| {
        let key = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let val_filter = args.get(1).filter(|v| !matches!(v, JsVal::Undefined)).map(|v| rt.val_to_string(v));
        if let JsVal::Object(oid) = this
            && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
        {
            for (k, v) in entries {
                if rt.val_to_string(&k) == key {
                    if let Some(ref vf) = val_filter {
                        if rt.val_to_string(&v) == *vf {
                            return Ok(JsVal::Bool(true));
                        }
                    } else {
                        return Ok(JsVal::Bool(true));
                    }
                }
            }
        }
        Ok(JsVal::Bool(false))
    });
    rt.set_native_method(map_obj, "get", |rt, this, args| {
        let key = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let JsVal::Object(oid) = this
            && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
        {
            for (k, v) in entries {
                if rt.val_to_string(&k) == key {
                    return Ok(v);
                }
            }
        }
        Ok(JsVal::Null)
    });
    rt.set_native_method(map_obj, "getAll", |rt, this, args| {
        let key = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let mut out = Vec::new();
        if let JsVal::Object(oid) = this
            && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
        {
            for (k, v) in entries {
                if rt.val_to_string(&k) == key {
                    out.push(v);
                }
            }
        }
        Ok(JsVal::Object(rt.alloc_array(out)))
    });
    rt.set_native_method(map_obj, "append", |rt, this, args| {
        let key = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let val = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let JsVal::Object(oid) = this
            && let ObjectKind::Map(entries) = &mut rt.heap[oid.0].kind
        {
            entries.push((JsVal::str(key), JsVal::str(val)));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(map_obj, "toString", |rt, this, _| {
        if let JsVal::Object(oid) = this
            && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
        {
            let mut pairs = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                let ks = ferrum_net::url::percent_encode_query(&rt.val_to_string(&k));
                let vs = ferrum_net::url::percent_encode_query(&rt.val_to_string(&v));
                pairs.push(format!("{ks}={vs}"));
            }
            return Ok(JsVal::str(pairs.join("&")));
        }
        Ok(JsVal::str(""))
    });
    map_obj
}

fn install_modern_web_platform_apis(rt: &mut JsRuntime) {
    // `new URL(input, base)`
    let url_proto = rt.alloc_plain_obj();
    let url_ctor = rt.alloc_native_fn("URL", |rt, _, args| {
        let input = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let parsed = if let Some(base_v) = args.get(1)
            && !base_v.is_nullish()
        {
            let b_str = rt.val_to_string(base_v);
            ferrum_net::Url::parse(&b_str)
                .and_then(|b| b.join(&input))
                .map_err(|e| rt.throw_str(format!("TypeError: Invalid URL: {e}")))?
        } else if input.starts_with("//") {
            rt.base_url
                .join(&input)
                .map_err(|e| rt.throw_str(format!("TypeError: Invalid URL: {e}")))?
        } else {
            ferrum_net::Url::parse(&input)
                .map_err(|e| rt.throw_str(format!("TypeError: Invalid URL: {e}")))?
        };
        let proto = rt
            .get_prop(&JsVal::Object(rt.global_obj), "URL")
            .ok()
            .and_then(|u| rt.get_prop(&u, "prototype").ok())
            .and_then(|p| if let JsVal::Object(o) = p { Some(o) } else { None })
            .unwrap_or(rt.object_proto);
        let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
        rt.set_prop_raw(obj, "href", JsVal::str(parsed.to_string()));
        rt.set_prop_raw(obj, "origin", JsVal::str(parsed.origin()));
        rt.set_prop_raw(obj, "protocol", JsVal::str(format!("{}:", parsed.scheme)));
        rt.set_prop_raw(obj, "host", JsVal::str(parsed.host_header()));
        rt.set_prop_raw(obj, "hostname", JsVal::str(&parsed.host));
        rt.set_prop_raw(
            obj,
            "port",
            JsVal::str(parsed.port.map(|p| p.to_string()).unwrap_or_default()),
        );
        rt.set_prop_raw(obj, "pathname", JsVal::str(&parsed.path));
        rt.set_prop_raw(
            obj,
            "search",
            JsVal::str(
                parsed
                    .query
                    .as_ref()
                    .map(|q| format!("?{q}"))
                    .unwrap_or_default(),
            ),
        );
        rt.set_prop_raw(
            obj,
            "hash",
            JsVal::str(
                parsed
                    .fragment
                    .as_ref()
                    .map(|f| format!("#{f}"))
                    .unwrap_or_default(),
            ),
        );
        let query_str = parsed.query.clone().unwrap_or_default();
        let search_params = alloc_url_search_params(rt, &query_str);
        rt.set_prop_raw(obj, "searchParams", JsVal::Object(search_params));
        rt.set_native_method(obj, "toString", |rt, this, _| rt.get_prop(&this, "href"));
        Ok(JsVal::Object(obj))
    });
    rt.set_prop_raw(url_ctor, "prototype", JsVal::Object(url_proto));
    rt.set_native_method(url_ctor, "canParse", |rt, _, args| {
        let input = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let ok = if let Some(base_v) = args.get(1)
            && !base_v.is_nullish()
        {
            let b_str = rt.val_to_string(base_v);
            ferrum_net::Url::parse(&b_str)
                .and_then(|b| b.join(&input))
                .is_ok()
        } else {
            ferrum_net::Url::parse(&input).is_ok()
        };
        Ok(JsVal::Bool(ok))
    });
    rt.set_global("URL", JsVal::Object(url_ctor));

    // `new URLSearchParams(init)`
    let usp_ctor = rt.alloc_native_fn("URLSearchParams", |rt, _, args| {
        let raw = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let map_obj = alloc_url_search_params(rt, &raw);
        Ok(JsVal::Object(map_obj))
    });
    rt.set_global("URLSearchParams", JsVal::Object(usp_ctor));

    // `new Event(type)` & `new CustomEvent(type, { detail })`
    let ev_ctor = rt.alloc_native_fn("Event", |rt, _, args| {
        let etype = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let obj = rt.alloc_plain_obj();
        rt.set_prop_raw(obj, "type", JsVal::str(etype));
        rt.set_prop_raw(obj, "defaultPrevented", JsVal::Bool(false));
        if let Some(opts @ JsVal::Object(_)) = args.get(1) {
            let det = rt.get_prop(opts, "detail")?;
            rt.set_prop_raw(obj, "detail", det);
        }
        rt.set_native_method(obj, "preventDefault", |rt, this, _| {
            if let JsVal::Object(oid) = this {
                rt.set_prop_raw(oid, "defaultPrevented", JsVal::Bool(true));
            }
            Ok(JsVal::Undefined)
        });
        rt.set_native_method(obj, "stopPropagation", |_, _, _| Ok(JsVal::Undefined));
        Ok(JsVal::Object(obj))
    });
    let ev_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(ev_ctor, "prototype", JsVal::Object(ev_proto));
    for ev_name in [
        "Event",
        "CustomEvent",
        "UIEvent",
        "MouseEvent",
        "KeyboardEvent",
        "PointerEvent",
        "FocusEvent",
        "InputEvent",
        "MessageEvent",
        "ErrorEvent",
        "HashChangeEvent",
        "PopStateEvent",
        "TransitionEvent",
        "AnimationEvent",
    ] {
        rt.set_global(ev_name, JsVal::Object(ev_ctor));
    }

    // `AbortSignal` & `AbortController`
    let sig_proto = rt.alloc_plain_obj();
    rt.set_native_method(sig_proto, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(sig_proto, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(sig_proto, "throwIfAborted", |rt, this, _| {
        if rt.get_prop(&this, "aborted").map(|v| v.to_bool()).unwrap_or(false) {
            let reason = rt.get_prop(&this, "reason").unwrap_or_else(|_| JsVal::str("AbortError"));
            return Err(reason);
        }
        Ok(JsVal::Undefined)
    });
    let as_ctor = rt.alloc_native_fn("AbortSignal", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_prop_raw(as_ctor, "prototype", JsVal::Object(sig_proto));
    rt.set_native_method(as_ctor, "abort", |rt, _, args| {
        let sig = rt.alloc_plain_obj();
        rt.set_prop_raw(sig, "aborted", JsVal::Bool(true));
        rt.set_prop_raw(
            sig,
            "reason",
            args.first().cloned().unwrap_or_else(|| JsVal::str("AbortError")),
        );
        Ok(JsVal::Object(sig))
    });
    rt.set_native_method(as_ctor, "timeout", |rt, _, _| {
        let sig = rt.alloc_plain_obj();
        rt.set_prop_raw(sig, "aborted", JsVal::Bool(false));
        Ok(JsVal::Object(sig))
    });
    rt.set_native_method(as_ctor, "any", |rt, _, _| {
        let sig = rt.alloc_plain_obj();
        rt.set_prop_raw(sig, "aborted", JsVal::Bool(false));
        Ok(JsVal::Object(sig))
    });
    rt.set_global("AbortSignal", JsVal::Object(as_ctor));

    let ac_ctor = rt.alloc_native_fn("AbortController", |rt, _, _| {
        let sig_p = rt
            .get_prop(&JsVal::Object(rt.global_obj), "AbortSignal")
            .ok()
            .and_then(|v| rt.get_prop(&v, "prototype").ok())
            .and_then(|v| match v {
                JsVal::Object(p) => Some(p),
                _ => None,
            });
        let sig = rt.alloc_obj(sig_p.or(Some(rt.object_proto)), ObjectKind::Ordinary);
        rt.set_prop_raw(sig, "aborted", JsVal::Bool(false));
        let ctrl = rt.alloc_plain_obj();
        rt.set_prop_raw(ctrl, "signal", JsVal::Object(sig));
        rt.set_native_method(ctrl, "abort", |rt, this, args| {
            if let Ok(JsVal::Object(s)) = rt.get_prop(&this, "signal") {
                rt.set_prop_raw(s, "aborted", JsVal::Bool(true));
                if let Some(r) = args.first() {
                    rt.set_prop_raw(s, "reason", r.clone());
                }
            }
            Ok(JsVal::Undefined)
        });
        Ok(JsVal::Object(ctrl))
    });
    let ac_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(ac_ctor, "prototype", JsVal::Object(ac_proto));
    rt.set_global("AbortController", JsVal::Object(ac_ctor));

    // `MessageChannel` (used by React 19 Scheduler!) & `BroadcastChannel`
    let mc_ctor = rt.alloc_native_fn("MessageChannel", |rt, _, _| {
        let make_port = |rt: &mut JsRuntime| -> ObjId {
            let p = rt.alloc_plain_obj();
            let q = rt.alloc_array(Vec::new());
            let ls = rt.alloc_array(Vec::new());
            rt.set_prop_raw(p, "__queue__", JsVal::Object(q));
            rt.set_prop_raw(p, "__listeners__", JsVal::Object(ls));
            rt.set_prop_raw(p, "onmessage", JsVal::Null);
            rt.set_native_method(p, "start", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(p, "close", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(p, "addEventListener", |rt, this, args| {
                let ev = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
                if ev == "message"
                    && let Some(cb) = args.get(1)
                    && let Ok(JsVal::Object(ls_id)) = rt.get_prop(&this, "__listeners__")
                    && let ObjectKind::Array(vec) = &mut rt.heap[ls_id.0].kind
                {
                    vec.push(cb.clone());
                }
                Ok(JsVal::Undefined)
            });
            rt.set_native_method(p, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(p, "postMessage", |rt, this, args| {
                let data = args.first().cloned().unwrap_or(JsVal::Undefined);
                let Ok(JsVal::Object(peer)) = rt.get_prop(&this, "__peer__") else {
                    return Ok(JsVal::Undefined);
                };
                if let Ok(JsVal::Object(q_id)) = rt.get_prop(&JsVal::Object(peer), "__queue__")
                    && let ObjectKind::Array(vec) = &mut rt.heap[q_id.0].kind
                {
                    vec.push(data);
                }
                let deliver = rt.alloc_native_fn("__mc_deliver__", |rt, bound_peer, _| {
                    let msg_val = if let Ok(JsVal::Object(q_id)) =
                        rt.get_prop(&bound_peer, "__queue__")
                        && let ObjectKind::Array(vec) = &mut rt.heap[q_id.0].kind
                        && !vec.is_empty()
                    {
                        vec.remove(0)
                    } else {
                        return Ok(JsVal::Undefined);
                    };
                    let ev = rt.alloc_plain_obj();
                    rt.set_prop_raw(ev, "type", JsVal::str("message"));
                    rt.set_prop_raw(ev, "data", msg_val);
                    if let Ok(JsVal::Object(cb)) = rt.get_prop(&bound_peer, "onmessage")
                        && matches!(rt.heap[cb.0].kind, ObjectKind::Function(_))
                        && let Err(err) = rt.call_function(cb, bound_peer.clone(), &[JsVal::Object(ev)])
                    {
                        let msg = rt.format_console_val(&err, 0);
                        rt.console.push(crate::value::ConsoleEntry {
                            level: crate::value::LogLevel::Error,
                            text: format!("MessageChannel Error: {msg}"),
                        });
                    }
                    if let Ok(JsVal::Object(ls_id)) = rt.get_prop(&bound_peer, "__listeners__")
                        && let ObjectKind::Array(cbs) = rt.heap[ls_id.0].kind.clone()
                    {
                        for cbv in cbs {
                            if let JsVal::Object(cb) = cbv
                                && let Err(err) =
                                    rt.call_function(cb, bound_peer.clone(), &[JsVal::Object(ev)])
                            {
                                let msg = rt.format_console_val(&err, 0);
                                rt.console.push(crate::value::ConsoleEntry {
                                    level: crate::value::LogLevel::Error,
                                    text: format!("MessageChannel Error: {msg}"),
                                });
                            }
                        }
                    }
                    Ok(JsVal::Undefined)
                });
                let bound = rt.alloc_obj(
                    Some(rt.function_proto),
                    ObjectKind::Function(JsFunction::Bound {
                        target: deliver,
                        bound_this: JsVal::Object(peer),
                        bound_args: Vec::new(),
                    }),
                );
                let tid = rt.next_timer_id;
                rt.next_timer_id += 1;
                let fire_at = rt.now_ms();
                rt.timers.push(crate::vm::TimerTask {
                    id: tid,
                    callback: bound,
                    fire_at_ms: fire_at,
                    interval_ms: None,
                });
                Ok(JsVal::Undefined)
            });
            p
        };
        let p1 = make_port(rt);
        let p2 = make_port(rt);
        rt.set_prop_raw(p1, "__peer__", JsVal::Object(p2));
        rt.set_prop_raw(p2, "__peer__", JsVal::Object(p1));
        let ch = rt.alloc_plain_obj();
        rt.set_prop_raw(ch, "port1", JsVal::Object(p1));
        rt.set_prop_raw(ch, "port2", JsVal::Object(p2));
        Ok(JsVal::Object(ch))
    });
    let mc_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(mc_ctor, "prototype", JsVal::Object(mc_proto));
    rt.set_global("MessageChannel", JsVal::Object(mc_ctor));

    let bc_ctor = rt.alloc_native_fn("BroadcastChannel", |rt, _, args| {
        let o = rt.alloc_plain_obj();
        let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        rt.set_prop_raw(o, "name", JsVal::str(name));
        rt.set_native_method(o, "postMessage", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "close", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
        Ok(JsVal::Object(o))
    });
    let bc_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(bc_ctor, "prototype", JsVal::Object(bc_proto));
    rt.set_global("BroadcastChannel", JsVal::Object(bc_ctor));

    // `Headers`, `FormData`, `Blob`, `File`, `Request`, `Response`
    let headers_ctor = rt.alloc_native_fn("Headers", |rt, _, args| {
        let h = rt.alloc_obj(Some(rt.map_proto), ObjectKind::Map(Vec::new()));
        rt.set_native_method(h, "append", |rt, this, a| {
            let k = a.first().map(|v| rt.val_to_string(v).to_ascii_lowercase()).unwrap_or_default();
            let v = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = &mut rt.heap[oid.0].kind
            {
                if let Some(pair) = entries.iter_mut().find(|(ek, _)| ek.strict_eq(&JsVal::str(&k))) {
                    let cur = match &pair.1 {
                        JsVal::Str(s) => format!("{s}, {v}"),
                        _ => v,
                    };
                    pair.1 = JsVal::str(cur);
                } else {
                    entries.push((JsVal::str(k), JsVal::str(v)));
                }
            }
            Ok(JsVal::Undefined)
        });
        if let Some(JsVal::Object(init_id)) = args.first() {
            let pairs: Vec<(String, JsVal)> = rt.heap[init_id.0]
                .props
                .iter()
                .map(|(k, s)| (k.to_ascii_lowercase(), s.value.clone()))
                .collect();
            if let ObjectKind::Map(entries) = &mut rt.heap[h.0].kind {
                for (k, v) in pairs {
                    entries.push((JsVal::str(k), v));
                }
            }
        }
        Ok(JsVal::Object(h))
    });
    rt.set_prop_raw(headers_ctor, "prototype", JsVal::Object(rt.map_proto));
    rt.set_global("Headers", JsVal::Object(headers_ctor));
    rt.set_global("FormData", JsVal::Object(headers_ctor));

    let blob_proto = rt.alloc_plain_obj();
    rt.set_native_method(blob_proto, "text", |rt, this, _| {
        let t = rt.get_prop(&this, "__text__").unwrap_or_else(|_| JsVal::str(""));
        Ok(JsVal::Object(rt.create_promise(PromiseState::Fulfilled(t))))
    });
    rt.set_native_method(blob_proto, "arrayBuffer", |rt, this, _| {
        let s = rt
            .get_prop(&this, "__text__")
            .map(|v| rt.val_to_string(&v))
            .unwrap_or_default();
        let ab = rt.alloc_obj(
            Some(rt.object_proto),
            ObjectKind::ArrayBuffer(Rc::new(RefCell::new(s.into_bytes()))),
        );
        Ok(JsVal::Object(
            rt.create_promise(PromiseState::Fulfilled(JsVal::Object(ab))),
        ))
    });
    let blob_ctor = rt.alloc_native_fn("Blob", |rt, _, args| {
        let mut combined = String::new();
        if let Some(parts) = args.first()
            && let Ok(items) = rt.iterable_to_vec(parts)
        {
            for it in items {
                combined.push_str(&rt.val_to_string(&it));
            }
        }
        let mime = args
            .get(1)
            .and_then(|opt| rt.get_prop(opt, "type").ok())
            .map(|v| rt.val_to_string(&v))
            .unwrap_or_default();
        let bp = rt
            .get_prop(&JsVal::Object(rt.global_obj), "Blob")
            .ok()
            .and_then(|c| rt.get_prop(&c, "prototype").ok())
            .and_then(|v| match v {
                JsVal::Object(id) => Some(id),
                _ => None,
            });
        let b = rt.alloc_obj(bp.or(Some(rt.object_proto)), ObjectKind::Ordinary);
        rt.set_prop_raw(b, "size", JsVal::Number(combined.len() as f64));
        rt.set_prop_raw(b, "type", JsVal::str(mime));
        rt.set_prop_raw(b, "__text__", JsVal::str(combined));
        Ok(JsVal::Object(b))
    });
    rt.set_prop_raw(blob_ctor, "prototype", JsVal::Object(blob_proto));
    rt.set_global("Blob", JsVal::Object(blob_ctor));
    rt.set_global("File", JsVal::Object(blob_ctor));

    let req_proto = rt.alloc_plain_obj();
    let req_ctor = rt.alloc_native_fn("Request", |rt, _, args| {
        let o = rt.alloc_plain_obj();
        let url = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        rt.set_prop_raw(o, "url", JsVal::str(url));
        rt.set_prop_raw(o, "method", JsVal::str("GET"));
        Ok(JsVal::Object(o))
    });
    rt.set_prop_raw(req_ctor, "prototype", JsVal::Object(req_proto));
    rt.set_global("Request", JsVal::Object(req_ctor));

    let resp_proto = rt.alloc_plain_obj();
    let resp_ctor = rt.alloc_native_fn("Response", |rt, _, args| {
        let body = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let o = rt.alloc_plain_obj();
        rt.set_prop_raw(o, "status", JsVal::Number(200.0));
        rt.set_prop_raw(o, "ok", JsVal::Bool(true));
        rt.set_prop_raw(o, "__body__", JsVal::str(body));
        rt.set_native_method(o, "text", |rt, this, _| {
            let t = rt.get_prop(&this, "__body__").unwrap_or_else(|_| JsVal::str(""));
            Ok(JsVal::Object(rt.create_promise(PromiseState::Fulfilled(t))))
        });
        rt.set_native_method(o, "json", |rt, this, _| {
            let s = rt
                .get_prop(&this, "__body__")
                .map(|v| rt.val_to_string(&v))
                .unwrap_or_default();
            let v = crate::vm::json_parse_str(rt, &s).unwrap_or(JsVal::Null);
            Ok(JsVal::Object(rt.create_promise(PromiseState::Fulfilled(v))))
        });
        Ok(JsVal::Object(o))
    });
    rt.set_prop_raw(resp_ctor, "prototype", JsVal::Object(resp_proto));
    rt.set_global("Response", JsVal::Object(resp_ctor));

    // `DOMParser` & `XMLSerializer`
    let dp_ctor = rt.alloc_native_fn("DOMParser", |rt, _, _| {
        let o = rt.alloc_plain_obj();
        rt.set_native_method(o, "parseFromString", |rt, _, args| {
            let src = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let parsed = ferrum_html::parse_html(&src);
            let sub_doc = rt.doc.alloc_node(NodeKind::Document);
            for c in parsed.children(parsed.root()) {
                let imp = rt.doc.import_subtree(&parsed, c);
                rt.doc.append_child(sub_doc, imp);
            }
            Ok(wrap_sub_document(rt, sub_doc))
        });
        Ok(JsVal::Object(o))
    });
    let dp_p = rt.alloc_plain_obj();
    rt.set_prop_raw(dp_ctor, "prototype", JsVal::Object(dp_p));
    rt.set_global("DOMParser", JsVal::Object(dp_ctor));

    let xs_ctor = rt.alloc_native_fn("XMLSerializer", |rt, _, _| {
        let o = rt.alloc_plain_obj();
        rt.set_native_method(o, "serializeToString", |rt, _, args| {
            let s = args
                .first()
                .and_then(|v| unwrap_dom_node(rt, v))
                .map(|nid| rt.doc.outer_html(nid))
                .unwrap_or_default();
            Ok(JsVal::str(s))
        });
        Ok(JsVal::Object(o))
    });
    let xs_p = rt.alloc_plain_obj();
    rt.set_prop_raw(xs_ctor, "prototype", JsVal::Object(xs_p));
    rt.set_global("XMLSerializer", JsVal::Object(xs_ctor));

    // `DOMRect`, `Range`, `Storage`, `History`, `Intl`
    let dr_ctor = rt.alloc_native_fn("DOMRect", |rt, _, args| {
        let x = args.first().map(|v| v.to_number()).unwrap_or(0.0);
        let y = args.get(1).map(|v| v.to_number()).unwrap_or(0.0);
        let w = args.get(2).map(|v| v.to_number()).unwrap_or(0.0);
        let h = args.get(3).map(|v| v.to_number()).unwrap_or(0.0);
        let r = rt.alloc_plain_obj();
        rt.set_prop_raw(r, "x", JsVal::Number(x));
        rt.set_prop_raw(r, "y", JsVal::Number(y));
        rt.set_prop_raw(r, "left", JsVal::Number(x));
        rt.set_prop_raw(r, "top", JsVal::Number(y));
        rt.set_prop_raw(r, "width", JsVal::Number(w));
        rt.set_prop_raw(r, "height", JsVal::Number(h));
        rt.set_prop_raw(r, "right", JsVal::Number(x + w));
        rt.set_prop_raw(r, "bottom", JsVal::Number(y + h));
        Ok(JsVal::Object(r))
    });
    let dr_p = rt.alloc_plain_obj();
    rt.set_prop_raw(dr_ctor, "prototype", JsVal::Object(dr_p));
    rt.set_global("DOMRect", JsVal::Object(dr_ctor));
    rt.set_global("DOMRectReadOnly", JsVal::Object(dr_ctor));

    for iface in ["Range", "Storage", "History"] {
        let c = rt.alloc_native_fn(iface, |rt, _, _| Ok(JsVal::Object(rt.alloc_plain_obj())));
        let p = rt.alloc_plain_obj();
        rt.set_prop_raw(c, "prototype", JsVal::Object(p));
        rt.set_global(iface, JsVal::Object(c));
    }

    let intl = rt.alloc_plain_obj();
    let fmt_ctor = rt.alloc_native_fn("IntlFormat", |rt, _, _| {
        let f = rt.alloc_plain_obj();
        rt.set_native_method(f, "format", |rt, _, args| {
            Ok(JsVal::str(
                args.first().map(|v| rt.val_to_string(v)).unwrap_or_default(),
            ))
        });
        rt.set_native_method(f, "resolvedOptions", |rt, _, _| {
            let o = rt.alloc_plain_obj();
            rt.set_prop_raw(o, "locale", JsVal::str("ru-RU"));
            rt.set_prop_raw(o, "timeZone", JsVal::str("UTC"));
            Ok(JsVal::Object(o))
        });
        rt.set_native_method(f, "compare", |rt, _, args| {
            let a = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let b = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::Number(a.cmp(&b) as i32 as f64))
        });
        rt.set_native_method(f, "select", |_, _, _| Ok(JsVal::str("other")));
        Ok(JsVal::Object(f))
    });
    let fmt_p = rt.alloc_plain_obj();
    rt.set_prop_raw(fmt_ctor, "prototype", JsVal::Object(fmt_p));
    for sub in [
        "DateTimeFormat",
        "NumberFormat",
        "Collator",
        "PluralRules",
        "RelativeTimeFormat",
        "ListFormat",
        "Segmenter",
    ] {
        rt.set_prop_raw(intl, sub, JsVal::Object(fmt_ctor));
    }
    rt.set_native_method(intl, "getCanonicalLocales", |rt, _, args| {
        let arr = match args.first() {
            Some(JsVal::Str(s)) => vec![JsVal::str(s.clone())],
            Some(v) => rt.iterable_to_vec(v).unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(JsVal::Object(rt.alloc_array(arr)))
    });
    rt.set_global("Intl", JsVal::Object(intl));

    // `crypto.getRandomValues(typedArray)`
    let crypto = rt.alloc_plain_obj();
    rt.set_native_method(crypto, "getRandomValues", |rt, _, args| {
        let Some(target) = args.first().cloned() else {
            return Err(rt.throw_str("TypeError: crypto.getRandomValues requires a TypedArray"));
        };
        if let JsVal::Object(oid) = &target
            && let ObjectKind::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } = rt.heap[oid.0].kind.clone()
        {
            let byte_len = (length * kind.bytes_per_element()).min(65536);
            let mut b = buffer.borrow_mut();
            let end = (byte_offset + byte_len).min(b.len());
            for byte in &mut b[byte_offset..end] {
                *byte = (rt.next_random() * 256.0) as u8;
            }
        }
        Ok(target)
    });
    rt.set_native_method(crypto, "randomUUID", |rt, _, _| {
        let mut b = [0u8; 16];
        for slot in &mut b {
            *slot = (rt.next_random() * 256.0) as u8;
        }
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        Ok(JsVal::str(format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )))
    });
    rt.set_global("crypto", JsVal::Object(crypto));

    // `window.matchMedia(query)`
    rt.set_global_fn("matchMedia", |rt, _, args| {
        let q = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let mql = rt.alloc_plain_obj();
        let vp = ferrum_css::MediaViewport {
            width: rt.viewport_size.0,
            height: rt.viewport_size.1,
            dark_mode: rt.dark_mode,
        };
        let matches = ferrum_css::parser::matches_media_query(&q, vp);
        rt.set_prop_raw(mql, "media", JsVal::str(q));
        rt.set_prop_raw(mql, "matches", JsVal::Bool(matches));
        rt.set_native_method(mql, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(mql, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(mql, "addListener", |_, _, _| Ok(JsVal::Undefined));
        Ok(JsVal::Object(mql))
    });

    // `history`
    let hist = rt.alloc_plain_obj();
    rt.set_prop_raw(hist, "length", JsVal::Number(1.0));
    rt.set_prop_raw(hist, "state", JsVal::Null);
    rt.set_prop_raw(hist, "scrollRestoration", JsVal::str("auto"));
    rt.set_native_method(hist, "pushState", |rt, this, args| {
        if let JsVal::Object(hid) = this {
            let st = args.first().cloned().unwrap_or(JsVal::Null);
            rt.set_prop_raw(hid, "state", st);
            let cur_len = rt.get_prop(&this, "length").map(|v| v.to_number()).unwrap_or(1.0);
            rt.set_prop_raw(hid, "length", JsVal::Number(cur_len + 1.0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(hist, "replaceState", |rt, this, args| {
        if let JsVal::Object(hid) = this {
            let st = args.first().cloned().unwrap_or(JsVal::Null);
            rt.set_prop_raw(hid, "state", st);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(hist, "back", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(hist, "forward", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(hist, "go", |_, _, _| Ok(JsVal::Undefined));
    rt.set_global("history", JsVal::Object(hist));

    // Observer shims (`MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `PerformanceObserver`)
    let obs_ctor = rt.alloc_native_fn("Observer", |rt, _, _| {
        let o = rt.alloc_plain_obj();
        rt.set_native_method(o, "observe", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "unobserve", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "disconnect", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "takeRecords", |rt, _, _| {
            Ok(JsVal::Object(rt.alloc_array(Vec::new())))
        });
        Ok(JsVal::Object(o))
    });
    let obs_proto = rt.alloc_plain_obj();
    rt.set_prop_raw(obs_ctor, "prototype", JsVal::Object(obs_proto));
    rt.set_global("MutationObserver", JsVal::Object(obs_ctor));
    rt.set_global("ResizeObserver", JsVal::Object(obs_ctor));
    rt.set_global("IntersectionObserver", JsVal::Object(obs_ctor));
    let po_ctor = rt.alloc_native_fn("PerformanceObserver", |rt, _, _| {
        let o = rt.alloc_plain_obj();
        rt.set_native_method(o, "observe", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "disconnect", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(o, "takeRecords", |rt, _, _| {
            Ok(JsVal::Object(rt.alloc_array(Vec::new())))
        });
        Ok(JsVal::Object(o))
    });
    let po_types = rt.alloc_array(
        ["navigation", "resource", "mark", "measure", "paint", "longtask", "largest-contentful-paint", "layout-shift", "first-input", "event"]
            .into_iter()
            .map(JsVal::str)
            .collect(),
    );
    rt.set_prop_raw(po_ctor, "supportedEntryTypes", JsVal::Object(po_types));
    rt.set_prop_raw(po_ctor, "prototype", JsVal::Object(obs_proto));
    rt.set_global("PerformanceObserver", JsVal::Object(po_ctor));

    // Web Audio API (`AudioContext` / `webkitAudioContext`)
    let ac_proto = rt.alloc_plain_obj();
    rt.set_native_method(ac_proto, "resume", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "state", JsVal::str("running"));
        }
        let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined));
        Ok(JsVal::Object(p))
    });
    rt.set_native_method(ac_proto, "suspend", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "state", JsVal::str("suspended"));
        }
        let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined));
        Ok(JsVal::Object(p))
    });
    rt.set_native_method(ac_proto, "close", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "state", JsVal::str("closed"));
        }
        let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined));
        Ok(JsVal::Object(p))
    });
    rt.set_native_method(ac_proto, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(ac_proto, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
    for m in [
        "createGain",
        "createAnalyser",
        "createBufferSource",
        "createMediaStreamSource",
        "createMediaElementSource",
        "createOscillator",
        "createBiquadFilter",
        "createDynamicsCompressor",
        "createScriptProcessor",
    ] {
        rt.set_native_method(ac_proto, m, |rt, _, _| {
            let node = rt.alloc_plain_obj();
            rt.set_native_method(node, "connect", |_, _, args| {
                Ok(args.first().cloned().unwrap_or(JsVal::Undefined))
            });
            rt.set_native_method(node, "disconnect", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "start", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "stop", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
            let gain = rt.alloc_plain_obj();
            rt.set_prop_raw(gain, "value", JsVal::Number(1.0));
            rt.set_native_method(gain, "setValueAtTime", |_, _, _| Ok(JsVal::Undefined));
            rt.set_prop_raw(node, "gain", JsVal::Object(gain));
            rt.set_prop_raw(node, "fftSize", JsVal::Number(2048.0));
            rt.set_prop_raw(node, "frequencyBinCount", JsVal::Number(1024.0));
            rt.set_native_method(node, "getByteTimeDomainData", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "getByteFrequencyData", |_, _, _| Ok(JsVal::Undefined));
            Ok(JsVal::Object(node))
        });
    }
    rt.set_native_method(ac_proto, "decodeAudioData", |rt, _, _| {
        let buf = rt.alloc_plain_obj();
        rt.set_prop_raw(buf, "duration", JsVal::Number(0.0));
        rt.set_prop_raw(buf, "sampleRate", JsVal::Number(48000.0));
        rt.set_prop_raw(buf, "numberOfChannels", JsVal::Number(1.0));
        let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Object(buf)));
        Ok(JsVal::Object(p))
    });
    let ac_ctor = rt.alloc_native_fn("AudioContext", |rt, this, _| {
        let o = match this {
            JsVal::Object(oid) => oid,
            _ => rt.alloc_plain_obj(),
        };
        rt.set_prop_raw(o, "state", JsVal::str("suspended"));
        rt.set_prop_raw(o, "sampleRate", JsVal::Number(48000.0));
        rt.set_prop_raw(o, "currentTime", JsVal::Number(0.0));
        rt.set_prop_raw(o, "baseLatency", JsVal::Number(0.01));
        let dest = rt.alloc_plain_obj();
        rt.set_prop_raw(dest, "maxChannelCount", JsVal::Number(2.0));
        rt.set_prop_raw(o, "destination", JsVal::Object(dest));
        Ok(JsVal::Object(o))
    });
    rt.set_prop_raw(ac_ctor, "prototype", JsVal::Object(ac_proto));
    rt.set_global("AudioContext", JsVal::Object(ac_ctor));
    rt.set_global("webkitAudioContext", JsVal::Object(ac_ctor));
    rt.set_global("OfflineAudioContext", JsVal::Object(ac_ctor));
    for iface in [
        "AudioNode",
        "AnalyserNode",
        "GainNode",
        "AudioBuffer",
        "AudioBufferSourceNode",
        "AudioDestinationNode",
        "MediaStream",
        "MediaStreamTrack",
    ] {
        let p = rt.alloc_plain_obj();
        let c = rt.alloc_native_fn(iface, |rt, this, _| {
            let o = match this {
                JsVal::Object(oid) => oid,
                _ => rt.alloc_plain_obj(),
            };
            Ok(JsVal::Object(o))
        });
        rt.set_prop_raw(c, "prototype", JsVal::Object(p));
        rt.set_global(iface, JsVal::Object(c));
    }

    // `WebSocket`, `EventSource`, `Worker`, `FileReader` constructors
    let ws_proto = rt.alloc_plain_obj();
    for (k, v) in [("CONNECTING", 0.0), ("OPEN", 1.0), ("CLOSING", 2.0), ("CLOSED", 3.0)] {
        rt.set_prop_raw(ws_proto, k, JsVal::Number(v));
    }
    rt.set_native_method(ws_proto, "send", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(ws_proto, "close", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "readyState", JsVal::Number(3.0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ws_proto, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(ws_proto, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
    let ws_ctor = rt.alloc_native_fn("WebSocket", |rt, this, args| {
        let o = match this {
            JsVal::Object(oid) => oid,
            _ => rt.alloc_plain_obj(),
        };
        let url = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        rt.set_prop_raw(o, "url", JsVal::str(url));
        rt.set_prop_raw(o, "readyState", JsVal::Number(3.0));
        rt.set_prop_raw(o, "bufferedAmount", JsVal::Number(0.0));
        rt.set_prop_raw(o, "protocol", JsVal::str(""));
        rt.set_prop_raw(o, "extensions", JsVal::str(""));
        rt.set_prop_raw(o, "binaryType", JsVal::str("blob"));
        Ok(JsVal::Object(o))
    });
    for (k, v) in [("CONNECTING", 0.0), ("OPEN", 1.0), ("CLOSING", 2.0), ("CLOSED", 3.0)] {
        rt.set_prop_raw(ws_ctor, k, JsVal::Number(v));
    }
    rt.set_prop_raw(ws_ctor, "prototype", JsVal::Object(ws_proto));
    rt.set_global("WebSocket", JsVal::Object(ws_ctor));

    for (iface, methods) in [
        ("FileReader", &["readAsText", "readAsDataURL", "readAsArrayBuffer", "abort", "addEventListener", "removeEventListener"][..]),
        ("Worker", &["postMessage", "terminate", "addEventListener", "removeEventListener"][..]),
        ("EventSource", &["close", "addEventListener", "removeEventListener"][..]),
    ] {
        let p = rt.alloc_plain_obj();
        for &m in methods {
            rt.set_native_method(p, m, |_, _, _| Ok(JsVal::Undefined));
        }
        let c = rt.alloc_native_fn(iface, |rt, this, _| {
            let o = match this {
                JsVal::Object(oid) => oid,
                _ => rt.alloc_plain_obj(),
            };
            rt.set_prop_raw(o, "readyState", JsVal::Number(0.0));
            Ok(JsVal::Object(o))
        });
        rt.set_prop_raw(c, "prototype", JsVal::Object(p));
        rt.set_global(iface, JsVal::Object(c));
    }
}

// ============================================================================
// 3. Live DOM (`document`, `Element`, `Node`, `style`, `classList`, `Events`)
// ============================================================================

pub fn wrap_dom_node(rt: &mut JsRuntime, node_id: NodeId) -> JsVal {
    if let Some(&cached) = rt.dom_wrappers.get(&node_id) {
        return JsVal::Object(cached);
    }
    let oid = rt.alloc_obj(Some(rt.dom_proto), ObjectKind::DomNode(node_id));
    rt.dom_wrappers.insert(node_id, oid);
    JsVal::Object(oid)
}

pub(crate) fn unwrap_dom_node(rt: &JsRuntime, val: &JsVal) -> Option<NodeId> {
    if let JsVal::Object(oid) = val
        && let ObjectKind::DomNode(nid) = rt.heap[oid.0].kind
    {
        Some(nid)
    } else {
        None
    }
}

fn install_dom_and_document(rt: &mut JsRuntime) {
    let dp = rt.dom_proto;

    // Element / Node prototype methods
    rt.set_native_method(dp, "getAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(rt
            .doc
            .get_attribute(nid, &name)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(dp, "setAttribute", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let val = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            rt.doc.set_attribute(nid, &name, &val);
            rt.dom_mutated = true;
            if let Some(tag) = rt.doc.as_element(nid).map(|e| e.tag_name.as_str())
                && ((tag == "iframe" && name.eq_ignore_ascii_case("src"))
                    || (tag == "object" && name.eq_ignore_ascii_case("data")))
                && is_connected_to_main_doc(&rt.doc, nid)
            {
                queue_frame_load(rt, nid, &val, true);
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "removeAttribute", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            rt.doc.remove_attribute(nid, &name);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "hasAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(JsVal::Bool(rt.doc.get_attribute(nid, &name).is_some()))
    });
    // Namespace-aware DOM attribute APIs (used by React 19 for SVG `xlink:href`, `xml:lang`, etc.)
    rt.set_native_method(dp, "setAttributeNS", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let qname = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            let val = args.get(2).map(|v| rt.val_to_string(v)).unwrap_or_default();
            let local = qname.rsplit_once(':').map(|(_, l)| l).unwrap_or(&qname);
            rt.doc.set_attribute(nid, &qname, &val);
            if local != qname {
                rt.doc.set_attribute(nid, local, &val);
            }
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "getAttributeNS", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let local = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(rt
            .doc
            .get_attribute(nid, &local)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(dp, "removeAttributeNS", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let local = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            rt.doc.remove_attribute(nid, &local);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "hasAttributeNS", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        let local = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(JsVal::Bool(rt.doc.get_attribute(nid, &local).is_some()))
    });
    // HTMLMediaElement methods on `dom_proto` (`<audio>` / `<video>`)
    rt.set_native_method(dp, "canPlayType", |_, _, _| Ok(JsVal::str("")));
    rt.set_native_method(dp, "play", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "paused", JsVal::Bool(false));
        }
        let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined));
        Ok(JsVal::Object(p))
    });
    rt.set_native_method(dp, "pause", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "paused", JsVal::Bool(true));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "load", |_, _, _| Ok(JsVal::Undefined));
    // HTMLInputElement / HTMLTextAreaElement selection methods
    rt.set_native_method(dp, "setSelectionRange", |rt, this, args| {
        if let JsVal::Object(oid) = this {
            let start = args.first().map(|v| v.to_number().max(0.0)).unwrap_or(0.0);
            let end = args.get(1).map(|v| v.to_number().max(start)).unwrap_or(start);
            rt.set_prop_raw(oid, "selectionStart", JsVal::Number(start));
            rt.set_prop_raw(oid, "selectionEnd", JsVal::Number(end));
            if let Some(dir) = args.get(2) {
                let d = rt.val_to_string(dir);
                rt.set_prop_raw(oid, "selectionDirection", JsVal::str(d));
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "select", |rt, this, _| {
        if let (JsVal::Object(oid), Some(nid)) = (this.clone(), unwrap_dom_node(rt, &this)) {
            let len = rt
                .doc
                .as_element(nid)
                .map(|e| e.input_value.chars().count() as f64)
                .unwrap_or(0.0);
            rt.set_prop_raw(oid, "selectionStart", JsVal::Number(0.0));
            rt.set_prop_raw(oid, "selectionEnd", JsVal::Number(len));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "setRangeText", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let repl = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(el) = rt.doc.as_element_mut(nid) {
                let cur: Vec<char> = el.input_value.chars().collect();
                let s = args
                    .get(1)
                    .map(|v| (v.to_number().max(0.0) as usize).min(cur.len()))
                    .unwrap_or(cur.len());
                let e = args
                    .get(2)
                    .map(|v| (v.to_number().max(s as f64) as usize).min(cur.len()))
                    .unwrap_or(cur.len());
                let mut next: String = cur[..s].iter().collect();
                next.push_str(&repl);
                next.extend(&cur[e..]);
                el.input_value = next;
                rt.dom_mutated = true;
            }
        }
        Ok(JsVal::Undefined)
    });
    // HTML Living Standard GlobalEventHandlers (`"oninput" in document === true` for React 19!)
    for ev_prop in [
        "oninput",
        "onbeforeinput",
        "onchange",
        "onclick",
        "ondblclick",
        "onkeydown",
        "onkeyup",
        "onkeypress",
        "onfocus",
        "onblur",
        "onfocusin",
        "onfocusout",
        "onmousedown",
        "onmouseup",
        "onmousemove",
        "onmouseenter",
        "onmouseleave",
        "onmouseover",
        "onmouseout",
        "onpointerdown",
        "onpointerup",
        "onpointermove",
        "onpointerenter",
        "onpointerleave",
        "onpointercancel",
        "onsubmit",
        "onreset",
        "onscroll",
        "onwheel",
        "onresize",
        "onload",
        "onerror",
        "onpaste",
        "oncopy",
        "oncut",
        "onselect",
        "onselectionchange",
        "oncontextmenu",
        "ondrag",
        "ondragstart",
        "ondragend",
        "ondragover",
        "ondragenter",
        "ondragleave",
        "ondrop",
        "onanimationstart",
        "onanimationend",
        "ontransitionend",
        "oncompositionstart",
        "oncompositionupdate",
        "oncompositionend",
    ] {
        rt.set_prop_raw(dp, ev_prop, JsVal::Null);
        rt.set_prop_raw(rt.global_obj, ev_prop, JsVal::Null);
    }
    rt.set_native_method(dp, "toggleAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let exists = rt.doc.get_attribute(nid, &name).is_some();
        let should_add = match args.get(1) {
            Some(v) if !matches!(v, JsVal::Undefined) => v.to_bool(),
            _ => !exists,
        };
        if should_add {
            if !exists {
                rt.doc.set_attribute(nid, &name, "");
                rt.dom_mutated = true;
            }
            Ok(JsVal::Bool(true))
        } else {
            if exists {
                rt.doc.remove_attribute(nid, &name);
                rt.dom_mutated = true;
            }
            Ok(JsVal::Bool(false))
        }
    });
    rt.set_native_method(dp, "appendChild", |rt, this, args| {
        let (Some(parent), Some(child_val)) = (unwrap_dom_node(rt, &this), args.first()) else {
            return Ok(JsVal::Null);
        };
        if let Some(child) = unwrap_dom_node(rt, child_val) {
            validate_insert_hierarchy(rt, parent, child, None)?;
            crate::dom_traversal_range::notify_dom_pre_remove(rt, child);
            let idx = rt.doc.children(parent).len();
            rt.doc.append_child(parent, child);
            crate::dom_traversal_range::notify_dom_post_insert(rt, parent, idx);
            maybe_queue_connected_frames(rt, child);
            rt.dom_mutated = true;
        }
        Ok(child_val.clone())
    });
    rt.set_native_method(dp, "append", |rt, this, args| {
        let Some(parent) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        for a in args {
            if let Some(cid) = unwrap_dom_node(rt, a) {
                validate_insert_hierarchy(rt, parent, cid, None)?;
                crate::dom_traversal_range::notify_dom_pre_remove(rt, cid);
                rt.doc.append_child(parent, cid);
            } else {
                let s = rt.val_to_string(a);
                let tid = rt.doc.create_text(&s);
                rt.doc.append_child(parent, tid);
            }
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "prepend", |rt, this, args| {
        let Some(parent) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let first = rt.doc.nodes[parent.0].first_child;
        for a in args {
            let cid = if let Some(c) = unwrap_dom_node(rt, a) {
                validate_insert_hierarchy(rt, parent, c, None)?;
                crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                c
            } else {
                let s = rt.val_to_string(a);
                rt.doc.create_text(&s)
            };
            rt.doc.insert_before(parent, cid, first);
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "insertBefore", |rt, this, args| {
        let Some(parent) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let Some(new_val) = args.first() else {
            return Ok(JsVal::Null);
        };
        if let Some(new_child) = unwrap_dom_node(rt, new_val) {
            let ref_child = args.get(1).and_then(|v| unwrap_dom_node(rt, v));
            validate_insert_hierarchy(rt, parent, new_child, None)?;
            crate::dom_traversal_range::notify_dom_pre_remove(rt, new_child);
            rt.doc.insert_before(parent, new_child, ref_child);
            maybe_queue_connected_frames(rt, new_child);
            rt.dom_mutated = true;
        }
        Ok(new_val.clone())
    });
    rt.set_native_method(dp, "removeChild", |rt, this, args| {
        let Some(child_val) = args.first() else {
            return Ok(JsVal::Null);
        };
        if let (Some(_parent), Some(child)) = (unwrap_dom_node(rt, &this), unwrap_dom_node(rt, child_val))
        {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, child);
            rt.doc.detach(child);
            rt.dom_mutated = true;
        }
        Ok(child_val.clone())
    });
    rt.set_native_method(dp, "replaceChild", |rt, this, args| {
        let (Some(parent), Some(new_v), Some(old_v)) =
            (unwrap_dom_node(rt, &this), args.first(), args.get(1))
        else {
            return Ok(JsVal::Null);
        };
        if let (Some(new_c), Some(old_c)) = (unwrap_dom_node(rt, new_v), unwrap_dom_node(rt, old_v))
        {
            validate_insert_hierarchy(rt, parent, new_c, Some(old_c))?;
            if new_c != old_c {
                crate::dom_traversal_range::notify_dom_pre_remove(rt, new_c);
                rt.doc.insert_before(parent, new_c, Some(old_c));
                crate::dom_traversal_range::notify_dom_pre_remove(rt, old_c);
                rt.doc.detach(old_c);
                maybe_queue_connected_frames(rt, new_c);
                rt.dom_mutated = true;
            }
        }
        Ok(old_v.clone())
    });
    rt.set_native_method(dp, "remove", |rt, this, _| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, nid);
            rt.doc.detach(nid);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "cloneNode", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let deep = args.first().map(JsVal::to_bool).unwrap_or(false);
        let cloned = rt.doc.clone_node(nid, deep);
        Ok(wrap_dom_node(rt, cloned))
    });
    rt.set_native_method(dp, "insertAdjacentHTML", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let pos = args
            .first()
            .map(|v| rt.val_to_string(v).to_ascii_lowercase())
            .unwrap_or_default();
        let html = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        let frag = ferrum_html::parse_fragment(&html, Namespace::Html);
        let root_kids = frag.children(frag.root());
        let parent_opt = rt.doc.nodes[nid.0].parent;
        match pos.as_str() {
            "beforeend" => {
                for c in root_kids {
                    let imp = rt.doc.import_subtree(&frag, c);
                    rt.doc.append_child(nid, imp);
                }
            }
            "afterbegin" => {
                let first = rt.doc.nodes[nid.0].first_child;
                for c in root_kids {
                    let imp = rt.doc.import_subtree(&frag, c);
                    rt.doc.insert_before(nid, imp, first);
                }
            }
            "beforebegin" => {
                if let Some(parent) = parent_opt {
                    for c in root_kids {
                        let imp = rt.doc.import_subtree(&frag, c);
                        rt.doc.insert_before(parent, imp, Some(nid));
                    }
                }
            }
            "afterend" => {
                if let Some(parent) = parent_opt {
                    let next = rt.doc.nodes[nid.0].next_sibling;
                    for c in root_kids {
                        let imp = rt.doc.import_subtree(&frag, c);
                        rt.doc.insert_before(parent, imp, next);
                    }
                }
            }
            _ => {}
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "querySelector", |rt, this, args| {
        let root = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let sel = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        match query_selector(&rt.doc, root, &sel) {
            Ok(Some(id)) => Ok(wrap_dom_node(rt, id)),
            Ok(None) => Ok(JsVal::Null),
            Err(e) => Err(rt.throw_str(format!("DOMException: {e}"))),
        }
    });
    rt.set_native_method(dp, "querySelectorAll", |rt, this, args| {
        let root = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let sel = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        match query_selector_all(&rt.doc, root, &sel) {
            Ok(ids) => {
                let items = ids.into_iter().map(|id| wrap_dom_node(rt, id)).collect();
                Ok(JsVal::Object(rt.alloc_array(items)))
            }
            Err(e) => Err(rt.throw_str(format!("DOMException: {e}"))),
        }
    });
    rt.set_native_method(dp, "getElementsByTagName", |rt, this, args| {
        let root = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let tag = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let items = rt
            .doc
            .get_elements_by_tag_name(root, &tag)
            .into_iter()
            .map(|id| wrap_dom_node(rt, id))
            .collect();
        Ok(JsVal::Object(rt.alloc_array(items)))
    });
    rt.set_native_method(dp, "getElementsByClassName", |rt, this, args| {
        let root = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let cls = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let items = rt
            .doc
            .get_elements_by_class_name(root, &cls)
            .into_iter()
            .map(|id| wrap_dom_node(rt, id))
            .collect();
        Ok(JsVal::Object(rt.alloc_array(items)))
    });
    rt.set_native_method(dp, "matches", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        let sel = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(JsVal::Bool(
            element_matches_selector(&rt.doc, nid, &sel).unwrap_or(false),
        ))
    });
    rt.set_native_method(dp, "closest", |rt, this, args| {
        let Some(mut cur) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let sel = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        loop {
            if element_matches_selector(&rt.doc, cur, &sel).unwrap_or(false) {
                return Ok(wrap_dom_node(rt, cur));
            }
            let Some(p) = rt.doc.nodes[cur.0].parent else {
                break;
            };
            cur = p;
        }
        Ok(JsVal::Null)
    });
    rt.set_native_method(dp, "getBoundingClientRect", |rt, this, _| {
        let (x, y, w, h) = unwrap_dom_node(rt, &this)
            .and_then(|nid| rt.node_bounds.get(&nid).copied())
            .unwrap_or((0.0, 0.0, 0.0, 0.0));
        let vx = (x - rt.scroll_pos.0) as f64;
        let vy = (y - rt.scroll_pos.1) as f64;
        let wf = w as f64;
        let hf = h as f64;
        let rect = rt.alloc_plain_obj();
        rt.set_prop_raw(rect, "x", JsVal::Number(vx));
        rt.set_prop_raw(rect, "y", JsVal::Number(vy));
        rt.set_prop_raw(rect, "left", JsVal::Number(vx));
        rt.set_prop_raw(rect, "top", JsVal::Number(vy));
        rt.set_prop_raw(rect, "width", JsVal::Number(wf));
        rt.set_prop_raw(rect, "height", JsVal::Number(hf));
        rt.set_prop_raw(rect, "right", JsVal::Number(vx + wf));
        rt.set_prop_raw(rect, "bottom", JsVal::Number(vy + hf));
        Ok(JsVal::Object(rect))
    });
    rt.set_native_method(dp, "addEventListener", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let ev = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let cap = extract_capture_flag(rt, args.get(2));
        if let Some(&JsVal::Object(cb)) = args.get(1) {
            let list = if nid == rt.doc.root() {
                rt.doc_listeners.entry(ev).or_default()
            } else {
                rt.node_listeners.entry((nid, ev)).or_default()
            };
            if !list.contains(&(cb, cap)) {
                list.push((cb, cap));
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "removeEventListener", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let ev = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let cap = extract_capture_flag(rt, args.get(2));
        if let Some(&JsVal::Object(cb)) = args.get(1) {
            if nid == rt.doc.root() {
                if let Some(list) = rt.doc_listeners.get_mut(&ev) {
                    list.retain(|&(x, c)| !(x == cb && c == cap));
                }
            } else if let Some(list) = rt.node_listeners.get_mut(&(nid, ev)) {
                list.retain(|&(x, c)| !(x == cb && c == cap));
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "dispatchEvent", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(true));
        };
        let Some(&JsVal::Object(ev_obj)) = args.first() else {
            return Ok(JsVal::Bool(true));
        };
        let prevented = dispatch_existing_event(rt, Some(nid), ev_obj);
        Ok(JsVal::Bool(!prevented))
    });
    rt.set_native_method(dp, "focus", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        if rt.focused_node != Some(nid) {
            let prev = rt.focused_node;
            rt.focused_node = Some(nid);
            rt.focus_changed = true;
            rt.dom_mutated = true;
            if let Some(p) = prev {
                let _ = dispatch_dom_event(
                    rt,
                    Some(p),
                    DomEventInit {
                        event_type: String::from("blur"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
                let _ = dispatch_dom_event(
                    rt,
                    Some(p),
                    DomEventInit {
                        event_type: String::from("focusout"),
                        bubbles: true,
                        ..Default::default()
                    },
                );
            }
            let _ = dispatch_dom_event(
                rt,
                Some(nid),
                DomEventInit {
                    event_type: String::from("focus"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            let _ = dispatch_dom_event(
                rt,
                Some(nid),
                DomEventInit {
                    event_type: String::from("focusin"),
                    bubbles: true,
                    ..Default::default()
                },
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "blur", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        if rt.focused_node == Some(nid) {
            rt.focused_node = None;
            rt.focus_changed = true;
            rt.dom_mutated = true;
            let _ = dispatch_dom_event(
                rt,
                Some(nid),
                DomEventInit {
                    event_type: String::from("blur"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            let _ = dispatch_dom_event(
                rt,
                Some(nid),
                DomEventInit {
                    event_type: String::from("focusout"),
                    bubbles: true,
                    ..Default::default()
                },
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "hasChildNodes", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        Ok(JsVal::Bool(rt.doc.nodes[nid.0].first_child.is_some()))
    });
    rt.set_native_method(dp, "click", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let (is_submit, input_kind) = match rt.doc.as_element(nid) {
            Some(el) => {
                let it = el.get_attr("type").unwrap_or("").to_ascii_lowercase();
                let sub = (el.tag_name == "input" && it == "submit")
                    || (el.tag_name == "button" && (it.is_empty() || it == "submit"));
                (sub, (el.tag_name.clone(), it))
            }
            None => (false, (String::new(), String::new())),
        };
        if input_kind.0 == "input" && input_kind.1 == "checkbox" {
            let cur = rt.doc.as_element(nid).map(|e| e.checked).unwrap_or(false);
            set_input_checked_state(rt, nid, !cur);
        } else if input_kind.0 == "input" && input_kind.1 == "radio" {
            set_input_checked_state(rt, nid, true);
        }
        let prevented = dispatch_dom_event(
            rt,
            Some(nid),
            DomEventInit {
                event_type: String::from("click"),
                bubbles: true,
                cancelable: true,
                ..Default::default()
            },
        );
        if !prevented && is_submit {
            if let Some(form_id) = rt
                .doc
                .ancestors(nid)
                .into_iter()
                .find(|&a| rt.doc.as_element(a).map(|e| e.tag_name.as_str()) == Some("form"))
            {
                let _ = dispatch_dom_event(
                    rt,
                    Some(form_id),
                    DomEventInit {
                        event_type: String::from("submit"),
                        bubbles: true,
                        cancelable: true,
                        ..Default::default()
                    },
                );
            }
        }
        Ok(JsVal::Undefined)
    });
    // HTMLTableElement / HTMLTableSectionElement / HTMLTableRowElement methods
    rt.set_native_method(dp, "createCaption", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        if let Some(existing) = direct_child_with_tag(&rt.doc, nid, "caption") {
            return Ok(wrap_dom_node(rt, existing));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let cap = rt.doc.create_element("caption", Namespace::Html, Vec::new());
        rt.doc.nodes[cap.0].owner_doc = owner;
        let first = rt.doc.nodes[nid.0].first_child;
        rt.doc.insert_before(nid, cap, first);
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, cap))
    });
    rt.set_native_method(dp, "deleteCaption", |rt, this, _| {
        if let Some(nid) = unwrap_dom_node(rt, &this)
            && let Some(cap) = direct_child_with_tag(&rt.doc, nid, "caption")
        {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, cap);
            rt.doc.detach(cap);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "createTHead", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        if let Some(existing) = direct_child_with_tag(&rt.doc, nid, "thead") {
            return Ok(wrap_dom_node(rt, existing));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let th = rt.doc.create_element("thead", Namespace::Html, Vec::new());
        rt.doc.nodes[th.0].owner_doc = owner;
        let insert_ref = rt.doc.element_children(nid).into_iter().find(|&c| {
            !matches!(
                rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                Some("caption" | "colgroup")
            )
        });
        rt.doc.insert_before(nid, th, insert_ref);
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, th))
    });
    rt.set_native_method(dp, "deleteTHead", |rt, this, _| {
        if let Some(nid) = unwrap_dom_node(rt, &this)
            && let Some(th) = direct_child_with_tag(&rt.doc, nid, "thead")
        {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, th);
            rt.doc.detach(th);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "createTFoot", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        if let Some(existing) = direct_child_with_tag(&rt.doc, nid, "tfoot") {
            return Ok(wrap_dom_node(rt, existing));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let tf = rt.doc.create_element("tfoot", Namespace::Html, Vec::new());
        rt.doc.nodes[tf.0].owner_doc = owner;
        rt.doc.append_child(nid, tf);
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, tf))
    });
    rt.set_native_method(dp, "deleteTFoot", |rt, this, _| {
        if let Some(nid) = unwrap_dom_node(rt, &this)
            && let Some(tf) = direct_child_with_tag(&rt.doc, nid, "tfoot")
        {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, tf);
            rt.doc.detach(tf);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "insertRow", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let tag = rt
            .doc
            .as_element(nid)
            .map(|e| e.tag_name.clone())
            .unwrap_or_default();
        let owner = rt.doc.nodes[nid.0].owner_doc;
        if tag == "table" {
            let rows = collect_table_rows(&rt.doc, nid);
            if idx < -1 || idx > rows.len() as i64 {
                return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
            }
            let tr = rt.doc.create_element("tr", Namespace::Html, Vec::new());
            rt.doc.nodes[tr.0].owner_doc = owner;
            if rows.is_empty() {
                let tbodies: Vec<NodeId> = rt
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tbody"))
                    .collect();
                if let Some(&last_tb) = tbodies.last() {
                    rt.doc.append_child(last_tb, tr);
                } else {
                    let tb = rt.doc.create_element("tbody", Namespace::Html, Vec::new());
                    rt.doc.nodes[tb.0].owner_doc = owner;
                    rt.doc.append_child(nid, tb);
                    rt.doc.append_child(tb, tr);
                }
            } else if idx == -1 || idx as usize == rows.len() {
                let last_row = *rows.last().unwrap();
                let parent = rt.doc.nodes[last_row.0].parent.unwrap_or(nid);
                rt.doc.append_child(parent, tr);
            } else {
                let ref_row = rows[idx as usize];
                let parent = rt.doc.nodes[ref_row.0].parent.unwrap_or(nid);
                rt.doc.insert_before(parent, tr, Some(ref_row));
            }
            rt.dom_mutated = true;
            return Ok(wrap_dom_node(rt, tr));
        }
        // thead / tbody / tfoot
        let rows: Vec<NodeId> = rt
            .doc
            .element_children(nid)
            .into_iter()
            .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
            .collect();
        if idx < -1 || idx > rows.len() as i64 {
            return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
        }
        let tr = rt.doc.create_element("tr", Namespace::Html, Vec::new());
        rt.doc.nodes[tr.0].owner_doc = owner;
        if idx == -1 || idx as usize == rows.len() {
            rt.doc.append_child(nid, tr);
        } else {
            rt.doc.insert_before(nid, tr, Some(rows[idx as usize]));
        }
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, tr))
    });
    rt.set_native_method(dp, "deleteRow", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let tag = rt
            .doc
            .as_element(nid)
            .map(|e| e.tag_name.clone())
            .unwrap_or_default();
        let rows = if tag == "table" {
            collect_table_rows(&rt.doc, nid)
        } else {
            rt.doc
                .element_children(nid)
                .into_iter()
                .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
                .collect()
        };
        let target_idx = if idx == -1 {
            rows.len().checked_sub(1)
        } else if idx >= 0 && (idx as usize) < rows.len() {
            Some(idx as usize)
        } else {
            None
        };
        if let Some(ti) = target_idx {
            let row = rows[ti];
            crate::dom_traversal_range::notify_dom_pre_remove(rt, row);
            rt.doc.detach(row);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "insertCell", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let cells: Vec<NodeId> = rt
            .doc
            .element_children(nid)
            .into_iter()
            .filter(|&c| {
                matches!(
                    rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                    Some("td" | "th")
                )
            })
            .collect();
        if idx < -1 || idx > cells.len() as i64 {
            return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let td = rt.doc.create_element("td", Namespace::Html, Vec::new());
        rt.doc.nodes[td.0].owner_doc = owner;
        if idx == -1 || idx as usize == cells.len() {
            rt.doc.append_child(nid, td);
        } else {
            rt.doc.insert_before(nid, td, Some(cells[idx as usize]));
        }
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, td))
    });
    rt.set_native_method(dp, "deleteCell", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let cells: Vec<NodeId> = rt
            .doc
            .element_children(nid)
            .into_iter()
            .filter(|&c| {
                matches!(
                    rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                    Some("td" | "th")
                )
            })
            .collect();
        let target_idx = if idx == -1 {
            cells.len().checked_sub(1)
        } else if idx >= 0 && (idx as usize) < cells.len() {
            Some(idx as usize)
        } else {
            None
        };
        if let Some(ti) = target_idx {
            let cell = cells[ti];
            crate::dom_traversal_range::notify_dom_pre_remove(rt, cell);
            rt.doc.detach(cell);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    // HTMLSelectElement.add(element, before)
    rt.set_native_method(dp, "add", |rt, this, args| {
        let Some(select_nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let Some(opt_nid) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Ok(JsVal::Undefined);
        };
        let before_nid = match args.get(1) {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(JsVal::Number(n)) => {
                let opts = collect_select_options(&rt.doc, select_nid);
                if *n >= 0.0 {
                    opts.get(*n as usize).copied()
                } else {
                    None
                }
            }
            Some(v) => unwrap_dom_node(rt, v),
        };
        crate::dom_traversal_range::notify_dom_pre_remove(rt, opt_nid);
        rt.doc.insert_before(select_nid, opt_nid, before_nid);
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    // SVG DOM methods (`getSVGDocument`, `getNumberOfChars`)
    rt.set_native_method(dp, "getSVGDocument", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        if let Some(&sub_id) = rt.iframe_docs.get(&nid) {
            let is_svg = rt.doc.element_children(sub_id).into_iter().any(|c| {
                rt.doc.as_element(c).is_some_and(|e| {
                    e.tag_name == "svg"
                        || e.namespace == Namespace::Svg
                        || e.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
                })
            });
            if is_svg {
                return Ok(wrap_sub_document(rt, sub_id));
            }
        }
        Ok(JsVal::Null)
    });
    rt.set_native_method(dp, "getNumberOfChars", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Number(0.0));
        };
        let n = rt.doc.text_content(nid).encode_utf16().count();
        Ok(JsVal::Number(n as f64))
    });
    rt.set_native_method(dp, "getRootNode", |rt, this, _| {
        let Some(mut cur) = unwrap_dom_node(rt, &this) else {
            return Ok(this);
        };
        while let Some(p) = rt.doc.nodes[cur.0].parent {
            cur = p;
        }
        Ok(wrap_dom_node(rt, cur))
    });
    rt.set_native_method(dp, "contains", |rt, this, args| {
        let Some(this_nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        let Some(other_nid) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Ok(JsVal::Bool(false));
        };
        if this_nid == other_nid {
            return Ok(JsVal::Bool(true));
        }
        let mut cur = rt.doc.nodes[other_nid.0].parent;
        while let Some(p) = cur {
            if p == this_nid {
                return Ok(JsVal::Bool(true));
            }
            cur = rt.doc.nodes[p.0].parent;
        }
        Ok(JsVal::Bool(false))
    });
    // Prototype `value` / `checked` accessors so React's `Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')` works
    let val_getter = rt.alloc_native_fn("get value", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        get_dom_node_prop(rt, nid, "value").unwrap_or(Ok(JsVal::Undefined))
    });
    let val_setter = rt.alloc_native_fn("set value", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let v = args.first().cloned().unwrap_or(JsVal::Undefined);
            let _ = set_dom_node_prop(rt, nid, "value", v)?;
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[dp.0].props.insert(
        String::from("value"),
        crate::value::PropSlot {
            value: JsVal::Undefined,
            getter: Some(val_getter),
            setter: Some(val_setter),
        },
    );
    let chk_getter = rt.alloc_native_fn("get checked", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        get_dom_node_prop(rt, nid, "checked").unwrap_or(Ok(JsVal::Bool(false)))
    });
    let chk_setter = rt.alloc_native_fn("set checked", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let v = args.first().cloned().unwrap_or(JsVal::Bool(false));
            let _ = set_dom_node_prop(rt, nid, "checked", v)?;
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[dp.0].props.insert(
        String::from("checked"),
        crate::value::PropSlot {
            value: JsVal::Undefined,
            getter: Some(chk_getter),
            setter: Some(chk_setter),
        },
    );
    rt.set_native_method(dp, "scrollIntoView", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(dp, "scrollTo", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(dp, "scrollBy", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(dp, "setPointerCapture", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(dp, "releasePointerCapture", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(dp, "hasPointerCapture", |_, _, _| Ok(JsVal::Bool(false)));
    rt.set_native_method(dp, "submit", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let _ = dispatch_dom_event(
            rt,
            Some(nid),
            DomEventInit {
                event_type: String::from("submit"),
                bubbles: true,
                ..Default::default()
            },
        );
        Ok(JsVal::Undefined)
    });
    // Standard DOM `Node` type constants on prototype & standard DOM interface constructors
    let node_consts = [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
    ];
    let node_global = rt.alloc_native_fn("Node", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_prop_raw(node_global, "prototype", JsVal::Object(dp));
    for (k, v) in node_consts {
        rt.set_prop_raw(dp, k, JsVal::Number(v));
        rt.set_prop_raw(node_global, k, JsVal::Number(v));
    }
    rt.set_global("Node", JsVal::Object(node_global));

    for dom_iface in [
        "EventTarget",
        "Element",
        "HTMLElement",
        "HTMLInputElement",
        "HTMLTextAreaElement",
        "HTMLButtonElement",
        "HTMLFormElement",
        "HTMLAnchorElement",
        "HTMLImageElement",
        "HTMLScriptElement",
        "HTMLLinkElement",
        "HTMLIFrameElement",
        "HTMLCanvasElement",
        "HTMLDivElement",
        "HTMLSpanElement",
        "HTMLSelectElement",
        "HTMLOptionElement",
        "HTMLHeadElement",
        "HTMLBodyElement",
        "HTMLHtmlElement",
        "SVGElement",
        "Document",
        "HTMLDocument",
        "DocumentFragment",
        "CharacterData",
        "Text",
        "Comment",
        "ShadowRoot",
    ] {
        let ctor = rt.alloc_native_fn(dom_iface, |rt, _, _| {
            Err(rt.throw_str("TypeError: Illegal constructor"))
        });
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(dp));
        rt.set_global(dom_iface, JsVal::Object(ctor));
    }
    let win_ctor = rt.alloc_native_fn("Window", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_prop_raw(win_ctor, "prototype", JsVal::Object(rt.object_proto));
    rt.set_global("Window", JsVal::Object(win_ctor));

    // Standard `DOMException` constants
    let dom_ex_ctor = rt.alloc_plain_obj();
    attach_dom_exception_constants(rt, dom_ex_ctor);
    rt.set_global("DOMException", JsVal::Object(dom_ex_ctor));

    // `<canvas>.getContext('2d' | 'webgl' | 'webgl2')` & `<canvas>.toDataURL()`
    rt.set_native_method(dp, "getContext", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let is_canvas = rt
            .doc
            .as_element(nid)
            .map(|e| e.tag_name == "canvas")
            .unwrap_or(false);
        if !is_canvas {
            return Ok(JsVal::Null);
        }
        let ctx_type = args
            .first()
            .map(|v| rt.val_to_string(v).to_ascii_lowercase())
            .unwrap_or_default();
        let (cw, ch) = canvas_dimensions(rt, nid);

        match ctx_type.as_str() {
            "2d" => {
                if !rt.canvas2d_map.contains_key(&nid) {
                    rt.canvas2d_map.insert(nid, Canvas2dContext::new(cw, ch));
                }
                let ctx_obj = rt.alloc_obj(Some(rt.canvas2d_proto), ObjectKind::Canvas2D(nid));
                rt.set_prop_raw(ctx_obj, "canvas", this);
                Ok(JsVal::Object(ctx_obj))
            }
            "webgl" | "experimental-webgl" | "webgl2" => {
                if !rt.webgl_map.contains_key(&nid) {
                    rt.webgl_map.insert(nid, WebGlContext::new(cw, ch));
                }
                let gl_obj = rt.alloc_obj(Some(rt.webgl_proto), ObjectKind::WebGL(nid));
                rt.set_prop_raw(gl_obj, "canvas", this);
                Ok(JsVal::Object(gl_obj))
            }
            _ => Ok(JsVal::Null),
        }
    });
    rt.set_native_method(dp, "toDataURL", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::str("data:,"));
        };
        let surf = rt
            .doc
            .canvas_surfaces
            .get(&nid)
            .cloned()
            .unwrap_or_else(|| CanvasSurface::new(1, 1));
        let img = RgbaImage {
            width: surf.width,
            height: surf.height,
            data: surf.rgba,
        };
        let png = img.encode_png();
        Ok(JsVal::str(format!(
            "data:image/png;base64,{}",
            base64::encode(&png)
        )))
    });

    // `document` object wrapping `NodeId(0)`
    let JsVal::Object(doc_obj) = wrap_dom_node(rt, rt.doc.root()) else {
        unreachable!()
    };
    rt.set_prop_raw(doc_obj, "readyState", JsVal::str("complete"));
    rt.set_prop_raw(doc_obj, "compatMode", JsVal::str("CSS1Compat"));
    rt.set_prop_raw(doc_obj, "defaultView", JsVal::Object(rt.global_obj));
    let base_href = rt.base_url.to_string();
    rt.set_prop_raw(doc_obj, "baseURI", JsVal::str(&base_href));
    rt.set_prop_raw(doc_obj, "documentURI", JsVal::str(&base_href));
    rt.set_prop_raw(doc_obj, "URL", JsVal::str(&base_href));
    // W3C Selection API (`window.getSelection()` / `document.getSelection()`)
    let get_sel_fn = rt.alloc_native_fn("getSelection", |rt, _, _| {
        let sel = rt.alloc_plain_obj();
        rt.set_prop_raw(sel, "anchorNode", JsVal::Null);
        rt.set_prop_raw(sel, "anchorOffset", JsVal::Number(0.0));
        rt.set_prop_raw(sel, "focusNode", JsVal::Null);
        rt.set_prop_raw(sel, "focusOffset", JsVal::Number(0.0));
        rt.set_prop_raw(sel, "isCollapsed", JsVal::Bool(true));
        rt.set_prop_raw(sel, "rangeCount", JsVal::Number(0.0));
        rt.set_prop_raw(sel, "type", JsVal::str("None"));
        rt.set_native_method(sel, "toString", |_, _, _| Ok(JsVal::str("")));
        rt.set_native_method(sel, "removeAllRanges", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(sel, "empty", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(sel, "addRange", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(sel, "collapse", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(sel, "collapseToStart", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(sel, "collapseToEnd", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(sel, "selectAllChildren", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(sel, "containsNode", |_, _, _| Ok(JsVal::Bool(false)));
        rt.set_native_method(sel, "getRangeAt", |rt, _, _| {
            let root = rt.doc.root();
            Ok(crate::dom_traversal_range::create_range(rt, root))
        });
        Ok(JsVal::Object(sel))
    });
    rt.set_prop_raw(doc_obj, "getSelection", JsVal::Object(get_sel_fn));
    rt.set_global("getSelection", JsVal::Object(get_sel_fn));
    rt.set_native_method(doc_obj, "write", |rt, _, args| {
        let mut html = String::new();
        for a in args {
            html.push_str(&rt.val_to_string(a));
        }
        if !html.is_empty() {
            let frag = ferrum_html::parse_fragment(&html, Namespace::Html);
            let insert_target = rt.current_script.and_then(|sid| {
                rt.doc
                    .nodes
                    .get(sid.0)
                    .and_then(|n| n.parent.map(|p| (p, n.next_sibling)))
            });
            for c in frag.children(frag.root()) {
                let imp = rt.doc.import_subtree(&frag, c);
                if let Some((parent, after_ref)) = insert_target {
                    rt.doc.insert_before(parent, imp, after_ref);
                } else {
                    let target = rt.doc.body().unwrap_or_else(|| rt.doc.root());
                    rt.doc.append_child(target, imp);
                }
            }
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(doc_obj, "writeln", |rt, _, args| {
        let mut html = String::new();
        for a in args {
            html.push_str(&rt.val_to_string(a));
        }
        html.push('\n');
        let frag = ferrum_html::parse_fragment(&html, Namespace::Html);
        let target = rt.doc.body().unwrap_or_else(|| rt.doc.root());
        for c in frag.children(frag.root()) {
            let imp = rt.doc.import_subtree(&frag, c);
            rt.doc.append_child(target, imp);
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(doc_obj, "open", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(doc_obj, "close", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(doc_obj, "createComment", |rt, _, args| {
        let txt = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let nid = rt.doc.create_comment(&txt);
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_obj, "hasFocus", |_, _, _| Ok(JsVal::Bool(true)));
    rt.set_native_method(doc_obj, "getElementById", |rt, _, args| {
        let id = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        Ok(rt
            .doc
            .get_element_by_id(&id)
            .map(|nid| wrap_dom_node(rt, nid))
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(doc_obj, "createElement", |rt, _, args| {
        let tag = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        if !is_valid_dom_tag_name(&tag) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let ns = if tag.eq_ignore_ascii_case("svg") {
            Namespace::Svg
        } else {
            Namespace::Html
        };
        let nid = rt.doc.create_element(&tag, ns, Vec::new());
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_obj, "createElementNS", |rt, _, args| {
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.val_to_string(v);
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let tag = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        validate_qualified_name(rt, ns_opt.as_deref(), &tag, false)?;
        let nid = rt.doc.create_element_ns(ns_opt.as_deref(), &tag, Vec::new());
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_obj, "createTextNode", |rt, _, args| {
        let txt = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let nid = rt.doc.create_text(&txt);
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_obj, "createDocumentFragment", |rt, _, _| {
        let nid = rt.doc.create_fragment();
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_obj, "createNodeIterator", |rt, _, args| {
        crate::dom_traversal_range::create_node_iterator(rt, args)
    });
    rt.set_native_method(doc_obj, "createTreeWalker", |rt, _, args| {
        crate::dom_traversal_range::create_tree_walker(rt, args)
    });
    rt.set_native_method(doc_obj, "createRange", |rt, this, _| {
        let root = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        Ok(crate::dom_traversal_range::create_range(rt, root))
    });
    rt.set_native_method(doc_obj, "createEvent", |rt, _, args| {
        Ok(create_dom_event_obj(rt, args))
    });

    // Global `NodeFilter` constants
    let nf = rt.alloc_plain_obj();
    for (k, v) in [
        ("FILTER_ACCEPT", 1.0),
        ("FILTER_REJECT", 2.0),
        ("FILTER_SKIP", 3.0),
        ("SHOW_ALL", 0xFFFF_FFFFu32 as f64),
        ("SHOW_ELEMENT", 0x01 as f64),
        ("SHOW_ATTRIBUTE", 0x02 as f64),
        ("SHOW_TEXT", 0x04 as f64),
        ("SHOW_CDATA_SECTION", 0x08 as f64),
        ("SHOW_ENTITY_REFERENCE", 0x10 as f64),
        ("SHOW_ENTITY", 0x20 as f64),
        ("SHOW_PROCESSING_INSTRUCTION", 0x40 as f64),
        ("SHOW_COMMENT", 0x80 as f64),
        ("SHOW_DOCUMENT", 0x100 as f64),
        ("SHOW_DOCUMENT_TYPE", 0x200 as f64),
        ("SHOW_DOCUMENT_FRAGMENT", 0x400 as f64),
    ] {
        rt.set_prop_raw(nf, k, JsVal::Number(v));
    }
    rt.set_global("NodeFilter", JsVal::Object(nf));

    // `document.implementation` (`createDocument`, `createDocumentType`, `createHTMLDocument`)
    let impl_obj = rt.alloc_plain_obj();
    rt.set_native_method(impl_obj, "hasFeature", |_, _, _| Ok(JsVal::Bool(true)));
    rt.set_native_method(impl_obj, "createDocumentType", |rt, _, args| {
        let qname = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let public_id = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        let system_id = args.get(2).map(|v| rt.val_to_string(v)).unwrap_or_default();
        validate_qualified_name(rt, None, &qname, true)?;
        let nid = rt.doc.alloc_node(NodeKind::Doctype {
            name: qname,
            public_id,
            system_id,
        });
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(impl_obj, "createDocument", |rt, _, args| {
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.val_to_string(v);
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let qname = match args.get(1) {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => String::new(),
            Some(v) => rt.val_to_string(v),
        };
        let sub_doc = rt.doc.alloc_node(NodeKind::Document);
        if let Some(dt_val) = args.get(2)
            && let Some(dt_nid) = unwrap_dom_node(rt, dt_val)
        {
            rt.doc.nodes[dt_nid.0].owner_doc = sub_doc;
            rt.doc.append_child(sub_doc, dt_nid);
        }
        if !qname.is_empty() {
            validate_qualified_name(rt, ns_opt.as_deref(), &qname, false)?;
            let root_el = rt.doc.create_element_ns(ns_opt.as_deref(), &qname, Vec::new());
            rt.doc.nodes[root_el.0].owner_doc = sub_doc;
            rt.doc.append_child(sub_doc, root_el);
        }
        Ok(wrap_sub_document(rt, sub_doc))
    });
    rt.set_native_method(impl_obj, "createHTMLDocument", |rt, _, args| {
        let title = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let sub_doc = create_blank_html_subdoc(rt, &title);
        Ok(wrap_sub_document(rt, sub_doc))
    });
    rt.set_prop_raw(doc_obj, "implementation", JsVal::Object(impl_obj));

    rt.set_global("document", JsVal::Object(doc_obj));
}

fn is_valid_dom_tag_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == ':') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

fn is_valid_ncname(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn validate_qualified_name(
    rt: &mut JsRuntime,
    ns_uri: Option<&str>,
    qname: &str,
    is_doctype: bool,
) -> Result<(), JsVal> {
    if !is_valid_dom_tag_name(qname) {
        return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
    }
    let parts: Vec<&str> = qname.split(':').collect();
    if parts.len() > 2 {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    if parts.len() == 2 {
        let (prefix, local) = (parts[0], parts[1]);
        if !is_valid_ncname(prefix) || !is_valid_ncname(local) {
            return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
        }
        if !is_doctype {
            if ns_uri.is_none() {
                return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
            }
            if prefix == "xml" && ns_uri != Some("http://www.w3.org/XML/1998/namespace") {
                return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
            }
            if prefix == "xmlns" && ns_uri != Some("http://www.w3.org/2000/xmlns/") {
                return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
            }
            if ns_uri == Some("http://www.w3.org/2000/xmlns/") && prefix != "xmlns" {
                return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
            }
        }
    } else if !is_doctype {
        if qname == "xmlns" && ns_uri != Some("http://www.w3.org/2000/xmlns/") {
            return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
        }
        if ns_uri == Some("http://www.w3.org/2000/xmlns/") && qname != "xmlns" {
            return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
        }
    }
    Ok(())
}

fn attach_dom_exception_constants(rt: &mut JsRuntime, obj: ObjId) {
    for (cname, cval) in [
        ("INDEX_SIZE_ERR", 1.0),
        ("DOMSTRING_SIZE_ERR", 2.0),
        ("HIERARCHY_REQUEST_ERR", 3.0),
        ("WRONG_DOCUMENT_ERR", 4.0),
        ("INVALID_CHARACTER_ERR", 5.0),
        ("NO_DATA_ALLOWED_ERR", 6.0),
        ("NO_MODIFICATION_ALLOWED_ERR", 7.0),
        ("NOT_FOUND_ERR", 8.0),
        ("NOT_SUPPORTED_ERR", 9.0),
        ("INUSE_ATTRIBUTE_ERR", 10.0),
        ("INVALID_STATE_ERR", 11.0),
        ("SYNTAX_ERR", 12.0),
        ("INVALID_MODIFICATION_ERR", 13.0),
        ("NAMESPACE_ERR", 14.0),
        ("INVALID_ACCESS_ERR", 15.0),
        ("VALIDATION_ERR", 16.0),
        ("TYPE_MISMATCH_ERR", 17.0),
        ("BAD_BOUNDARYPOINTS_ERR", 1.0),
        ("INVALID_NODE_TYPE_ERR", 24.0),
    ] {
        rt.set_prop_raw(obj, cname, JsVal::Number(cval));
    }
}

pub(crate) fn throw_dom_exception(rt: &mut JsRuntime, code: u16, name: &str) -> JsVal {
    let obj = rt.alloc_plain_obj();
    attach_dom_exception_constants(rt, obj);
    rt.set_prop_raw(obj, "code", JsVal::Number(code as f64));
    rt.set_prop_raw(obj, "name", JsVal::str(name));
    rt.set_prop_raw(obj, "message", JsVal::str(format!("DOMException: {name}")));
    JsVal::Object(obj)
}

fn set_input_checked_state(rt: &mut JsRuntime, nid: NodeId, checked: bool) {
    let (is_radio, radio_name) = match rt.doc.as_element(nid) {
        Some(el) => (
            el.tag_name == "input"
                && el
                    .get_attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("radio")),
            el.get_attr("name").unwrap_or("").to_owned(),
        ),
        None => return,
    };
    if let Some(el) = rt.doc.as_element_mut(nid) {
        el.checked = checked;
        el.dirty_checked = true;
    }
    if is_radio && checked && !radio_name.is_empty() {
        // Scope radio group to enclosing `<form>` or root of its tree (document/detached subtree)
        let form_anc = rt
            .doc
            .ancestors(nid)
            .into_iter()
            .find(|&a| rt.doc.as_element(a).map(|e| e.tag_name.as_str()) == Some("form"));
        let root_scope = form_anc.unwrap_or_else(|| {
            rt.doc
                .ancestors(nid)
                .into_iter()
                .last()
                .unwrap_or(nid)
        });
        let peers: Vec<NodeId> = rt
            .doc
            .descendants(root_scope)
            .into_iter()
            .filter(|&other| {
                if other == nid {
                    return false;
                }
                let Some(oel) = rt.doc.as_element(other) else {
                    return false;
                };
                if oel.tag_name != "input"
                    || !oel
                        .get_attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                    || oel.get_attr("name") != Some(radio_name.as_str())
                {
                    return false;
                }
                // If outside a form, ignore radios that belong to a form
                if form_anc.is_none()
                    && rt
                        .doc
                        .ancestors(other)
                        .into_iter()
                        .any(|a| rt.doc.as_element(a).map(|e| e.tag_name.as_str()) == Some("form"))
                {
                    return false;
                }
                true
            })
            .collect();
        for peer in peers {
            if let Some(pel) = rt.doc.as_element_mut(peer) {
                pel.checked = false;
                pel.dirty_checked = true;
            }
        }
    }
}

fn compute_element_style_for_js(
    rt: &JsRuntime,
    nid: NodeId,
) -> Option<ferrum_css::ComputedStyle> {
    let mut owner_root = nid;
    while let Some(p) = rt.doc.nodes[owner_root.0].parent {
        owner_root = p;
    }
    let mut sheets = Vec::new();
    for id in rt.doc.descendants(owner_root) {
        if rt
            .doc
            .ancestors(id)
            .into_iter()
            .any(|a| rt.doc.as_element(a).is_some_and(|ae| matches!(ae.tag_name.as_str(), "noscript" | "template")))
        {
            continue;
        }
        if let Some(el) = rt.doc.as_element(id)
            && el.tag_name == "style"
        {
            let css = rt.doc.text_content(id);
            if !css.trim().is_empty() {
                sheets.push(ferrum_css::parse_stylesheet(&css));
            }
        }
    }
    let (mut vp_w, mut vp_h) = (rt.viewport_size.0, rt.viewport_size.1);
    if owner_root != rt.doc.root()
        && let Some((&iframe_nid, _)) = rt
            .iframe_docs
            .iter()
            .find(|&(_, &doc_id)| doc_id == owner_root)
    {
        let mut main_sheets = Vec::new();
        for id in rt.doc.descendants(rt.doc.root()) {
            if let Some(el) = rt.doc.as_element(id)
                && el.tag_name == "style"
            {
                let css = rt.doc.text_content(id);
                if !css.trim().is_empty() {
                    main_sheets.push(ferrum_css::parse_stylesheet(&css));
                }
            }
        }
        let main_vp = ferrum_css::MediaViewport {
            width: rt.viewport_size.0,
            height: rt.viewport_size.1,
            dark_mode: rt.dark_mode,
        };
        let main_styles = ferrum_css::style::compute_styles_from_root(
            &rt.doc,
            rt.doc.root(),
            &main_sheets,
            main_vp,
            &ferrum_css::InteractionState::default(),
        );
        if let Some(ist) = main_styles.get(&iframe_nid) {
            vp_w = ist.width.resolve(rt.viewport_size.0).unwrap_or(300.0);
            vp_h = ist.height.resolve(rt.viewport_size.1).unwrap_or(150.0);
        }
    }
    let vp = ferrum_css::MediaViewport {
        width: vp_w,
        height: vp_h,
        dark_mode: rt.dark_mode,
    };
    let styles = ferrum_css::style::compute_styles_from_root(
        &rt.doc,
        owner_root,
        &sheets,
        vp,
        &ferrum_css::InteractionState::default(),
    );
    styles.get(&nid).cloned()
}

fn create_svg_animated_length(rt: &mut JsRuntime, val: f64) -> JsVal {
    let base = rt.alloc_plain_obj();
    rt.set_prop_raw(base, "value", JsVal::Number(val));
    rt.set_prop_raw(base, "valueInSpecifiedUnits", JsVal::Number(val));
    rt.set_prop_raw(base, "unitType", JsVal::Number(1.0));
    let anim = rt.alloc_plain_obj();
    rt.set_prop_raw(anim, "value", JsVal::Number(val));
    rt.set_prop_raw(anim, "valueInSpecifiedUnits", JsVal::Number(val));
    rt.set_prop_raw(anim, "unitType", JsVal::Number(1.0));
    let wrap = rt.alloc_plain_obj();
    rt.set_prop_raw(wrap, "baseVal", JsVal::Object(base));
    rt.set_prop_raw(wrap, "animVal", JsVal::Object(anim));
    JsVal::Object(wrap)
}

fn split_css_rule_blocks(css: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let bytes = css.as_bytes();
    let mut i = 0;
    let mut start = 0;
    let mut depth = 0usize;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'"' | b'\'' => in_str = Some(b),
            b'{' => depth += 1,
            b'}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        let seg = css[start..=i].trim();
                        if !seg.is_empty() {
                            blocks.push(seg.to_owned());
                        }
                        start = i + 1;
                    }
                }
            }
            b';' if depth == 0 => {
                let seg = css[start..=i].trim();
                if !seg.is_empty() {
                    blocks.push(seg.to_owned());
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    blocks
}

fn create_stylesheet_obj(rt: &mut JsRuntime, style_nid: NodeId) -> JsVal {
    let sh = rt.alloc_plain_obj();
    let owner_val = wrap_dom_node(rt, style_nid);
    rt.set_prop_raw(sh, "ownerNode", owner_val);
    let href_val = match rt.doc.as_element(style_nid) {
        Some(el) if el.tag_name == "link" => el
            .get_attr("href")
            .map(JsVal::str)
            .unwrap_or(JsVal::Null),
        _ => JsVal::Null,
    };
    rt.set_prop_raw(sh, "href", href_val);
    let rule_list = rt.alloc_obj(Some(rt.object_proto), ObjectKind::CssRuleList(style_nid));
    rt.set_prop_raw(sh, "cssRules", JsVal::Object(rule_list));
    rt.set_prop_raw(sh, "__style_nid", JsVal::Number(style_nid.0 as f64));
    rt.set_native_method(sh, "insertRule", |rt, this, args| {
        let snid = NodeId(rt.get_prop(&this, "__style_nid")?.to_u32() as usize);
        let rule_txt = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let idx = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
        let cur = rt.doc.text_content(snid);
        let mut blocks = split_css_rule_blocks(&cur);
        if idx > blocks.len() {
            return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
        }
        blocks.insert(idx, rule_txt);
        rt.doc.set_text_content(snid, &blocks.join("\n"));
        rt.dom_mutated = true;
        Ok(JsVal::Number(idx as f64))
    });
    rt.set_native_method(sh, "deleteRule", |rt, this, args| {
        let snid = NodeId(rt.get_prop(&this, "__style_nid")?.to_u32() as usize);
        let idx = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
        let cur = rt.doc.text_content(snid);
        let mut blocks = split_css_rule_blocks(&cur);
        if idx >= blocks.len() {
            return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
        }
        blocks.remove(idx);
        rt.doc.set_text_content(snid, &blocks.join("\n"));
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    JsVal::Object(sh)
}

pub fn get_css_rule_list_prop(rt: &mut JsRuntime, style_nid: NodeId, key: &str) -> JsVal {
    let cur = rt.doc.text_content(style_nid);
    let blocks = split_css_rule_blocks(&cur);
    if key == "length" {
        return JsVal::Number(blocks.len() as f64);
    }
    if let Ok(idx) = key.parse::<usize>() {
        if let Some(txt) = blocks.get(idx) {
            let rule_obj = rt.alloc_plain_obj();
            rt.set_prop_raw(rule_obj, "cssText", JsVal::str(txt));
            return JsVal::Object(rule_obj);
        }
        return JsVal::Undefined;
    }
    JsVal::Undefined
}

fn is_connected_to_main_doc(doc: &ferrum_html::Document, nid: NodeId) -> bool {
    let root = doc.root();
    let mut cur = Some(nid);
    while let Some(id) = cur {
        if id == root {
            return true;
        }
        cur = doc.nodes[id.0].parent;
    }
    false
}

fn maybe_queue_connected_frames(rt: &mut JsRuntime, root_inserted: NodeId) {
    if !is_connected_to_main_doc(&rt.doc, root_inserted) {
        return;
    }
    let mut to_queue: Vec<(NodeId, String)> = Vec::new();
    let mut all = vec![root_inserted];
    all.extend(rt.doc.descendants(root_inserted));
    for nid in all {
        if let Some(el) = rt.doc.as_element(nid) {
            if el.tag_name == "iframe"
                && let Some(src) = el.get_attr("src").filter(|s| !s.trim().is_empty())
            {
                to_queue.push((nid, src.to_owned()));
            } else if el.tag_name == "object"
                && let Some(data) = el.get_attr("data").filter(|s| !s.trim().is_empty())
            {
                to_queue.push((nid, data.to_owned()));
            }
        }
    }
    for (nid, raw_url) in to_queue {
        queue_frame_load(rt, nid, &raw_url, false);
    }
}

fn queue_frame_load(rt: &mut JsRuntime, frame_nid: NodeId, raw_url: &str, force: bool) {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("about:")
        || trimmed.starts_with("javascript:")
        || trimmed.starts_with("data:")
    {
        return;
    }
    let Ok(resolved) = rt.base_url.join(trimmed) else {
        return;
    };
    if !matches!(resolved.scheme.as_str(), "http" | "https") {
        return;
    }
    let url_str = resolved.to_string();
    if !force && rt.loaded_frame_urls.get(&frame_nid) == Some(&url_str) {
        return;
    }
    rt.loaded_frame_urls.insert(frame_nid, url_str.clone());
    rt.pending_frame_count += 1;

    let http = rt.http_client.clone();
    let tx = rt.frame_tx.clone();
    let base = rt.base_url.clone();
    std::thread::spawn(move || {
        let req = HttpRequest::subresource_get(resolved.clone(), &base);
        let resp = http
            .send(req)
            .or_else(|_| http.send(HttpRequest::subresource_get(resolved, &base)));
        let msg = match resp {
            Ok(r) => {
                let ct = r
                    .header("content-type")
                    .unwrap_or("")
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                crate::vm::FrameLoadResult {
                    frame_nid,
                    url: url_str,
                    status: r.status,
                    content_type: ct,
                    body: r.body,
                }
            }
            Err(_) => crate::vm::FrameLoadResult {
                frame_nid,
                url: url_str,
                status: 0,
                content_type: String::new(),
                body: Vec::new(),
            },
        };
        let _ = tx.send(msg);
    });
}

pub fn drain_completed_frame_loads(rt: &mut JsRuntime) -> bool {
    let mut completed = Vec::new();
    while let Ok(res) = rt.frame_rx.try_recv() {
        rt.pending_frame_count = rt.pending_frame_count.saturating_sub(1);
        completed.push(res);
    }
    if completed.is_empty() {
        return false;
    }
    for res in completed {
        let frame_nid = res.frame_nid;
        if frame_nid.0 >= rt.doc.nodes.len() {
            continue;
        }
        let is_object = rt
            .doc
            .as_element(frame_nid)
            .map(|e| e.tag_name.as_str())
            == Some("object");

        let is_xml = matches!(
            res.content_type.as_str(),
            "image/svg+xml" | "application/xml" | "text/xml" | "application/xhtml+xml"
        ) || res.content_type.ends_with("+xml");

        let mut xhtml_scripts: Vec<String> = Vec::new();

        if (200..300).contains(&res.status) {
            if is_xml {
                match ferrum_html::parse_xml_strict(&res.body) {
                    Ok(parsed) => {
                        let sub_doc = rt.doc.alloc_node(NodeKind::Document);
                        for child in parsed.children(parsed.root()) {
                            let imp = rt.doc.import_subtree(&parsed, child);
                            rt.doc.set_subtree_owner_doc(imp, sub_doc);
                            rt.doc.append_child(sub_doc, imp);
                        }
                        // Collect scripts strictly in the XHTML namespace (`http://www.w3.org/1999/xhtml`)
                        for nid in rt.doc.descendants(sub_doc) {
                            if let Some(el) = rt.doc.as_element(nid)
                                && el.tag_name == "script"
                                && el.namespace_uri.as_deref()
                                    == Some("http://www.w3.org/1999/xhtml")
                            {
                                let code = rt.doc.text_content(nid);
                                if !code.trim().is_empty() {
                                    xhtml_scripts.push(code);
                                }
                            }
                        }
                        rt.iframe_docs.insert(frame_nid, sub_doc);
                    }
                    Err(err_msg) => {
                        // Well-formedness error: expose `<parsererror>` document (never `<root>` or `<script>`)
                        let sub_doc = rt.doc.alloc_node(NodeKind::Document);
                        let pe = rt
                            .doc
                            .create_element_ns(None, "parsererror", Vec::new());
                        let tn = rt.doc.create_text(&err_msg);
                        rt.doc.append_child(pe, tn);
                        rt.doc.append_child(sub_doc, pe);
                        rt.doc.set_subtree_owner_doc(sub_doc, sub_doc);
                        rt.iframe_docs.insert(frame_nid, sub_doc);
                    }
                }
            } else if res.content_type == "text/html" {
                let html = String::from_utf8_lossy(&res.body);
                let parsed = ferrum_html::parse_html(&html);
                let sub_doc = rt.doc.alloc_node(NodeKind::Document);
                for child in parsed.children(parsed.root()) {
                    let imp = rt.doc.import_subtree(&parsed, child);
                    rt.doc.set_subtree_owner_doc(imp, sub_doc);
                    rt.doc.append_child(sub_doc, imp);
                }
                rt.iframe_docs.insert(frame_nid, sub_doc);
            }
            // Note: `image/*` and `text/plain` MUST NOT be parsed as HTML or execute scripts (Acid3 tests 14 & 15)
        }

        // Execute well-formed XHTML `<script>` elements before firing frame `onload`
        for code in xhtml_scripts {
            let _ = rt.eval_script(&code);
        }

        // Fire `<iframe onload="...">` / `iframe.onload` / `<object>.onload`
        let should_fire_load = !is_object || (200..300).contains(&res.status);
        if should_fire_load {
            if let Some(code) = rt.doc.get_attribute(frame_nid, "onload") {
                let wrapped = format!("(function(event) {{ {code} }})");
                if let Ok(JsVal::Object(fn_id)) = rt.eval_script(&wrapped) {
                    let this_val = wrap_dom_node(rt, frame_nid);
                    let _ = rt.call_function(fn_id, this_val, &[]);
                }
            }
            let _ = dispatch_dom_event(
                rt,
                Some(frame_nid),
                DomEventInit {
                    event_type: String::from("load"),
                    bubbles: false,
                    cancelable: false,
                    ..Default::default()
                },
            );
        }
        rt.dom_mutated = true;
    }
    true
}

fn direct_child_with_tag(doc: &ferrum_html::Document, parent: NodeId, tag: &str) -> Option<NodeId> {
    doc.element_children(parent)
        .into_iter()
        .find(|&c| doc.as_element(c).map(|e| e.tag_name.as_str()) == Some(tag))
}

fn collect_table_rows(doc: &ferrum_html::Document, table: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();
    let kids = doc.element_children(table);
    for &c in &kids {
        if doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("thead") {
            for gc in doc.element_children(c) {
                if doc.as_element(gc).map(|e| e.tag_name.as_str()) == Some("tr") {
                    rows.push(gc);
                }
            }
        }
    }
    for &c in &kids {
        match doc.as_element(c).map(|e| e.tag_name.as_str()) {
            Some("tr") => rows.push(c),
            Some("tbody") => {
                for gc in doc.element_children(c) {
                    if doc.as_element(gc).map(|e| e.tag_name.as_str()) == Some("tr") {
                        rows.push(gc);
                    }
                }
            }
            _ => {}
        }
    }
    for &c in &kids {
        if doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tfoot") {
            for gc in doc.element_children(c) {
                if doc.as_element(gc).map(|e| e.tag_name.as_str()) == Some("tr") {
                    rows.push(gc);
                }
            }
        }
    }
    rows
}

fn collect_form_controls(doc: &ferrum_html::Document, form: NodeId) -> Vec<NodeId> {
    doc.descendants(form)
        .into_iter()
        .filter(|&c| {
            doc.as_element(c).is_some_and(|e| {
                matches!(
                    e.tag_name.as_str(),
                    "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
                ) && !(e.tag_name == "input"
                    && e.get_attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("image")))
            })
        })
        .collect()
}

fn collect_select_options(doc: &ferrum_html::Document, select: NodeId) -> Vec<NodeId> {
    doc.descendants(select)
        .into_iter()
        .filter(|&c| doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("option"))
        .collect()
}

fn create_blank_html_subdoc(rt: &mut JsRuntime, title: &str) -> NodeId {
    let sub_doc = rt.doc.alloc_node(NodeKind::Document);
    let html = rt.doc.create_element("html", Namespace::Html, Vec::new());
    let head = rt.doc.create_element("head", Namespace::Html, Vec::new());
    let t_el = rt.doc.create_element("title", Namespace::Html, Vec::new());
    if !title.is_empty() {
        let tn = rt.doc.create_text(title);
        rt.doc.append_child(t_el, tn);
    }
    let body = rt.doc.create_element("body", Namespace::Html, Vec::new());
    rt.doc.append_child(head, t_el);
    rt.doc.append_child(html, head);
    rt.doc.append_child(html, body);
    rt.doc.append_child(sub_doc, html);
    rt.doc.set_subtree_owner_doc(sub_doc, sub_doc);
    sub_doc
}

fn wrap_sub_document(rt: &mut JsRuntime, doc_id: NodeId) -> JsVal {
    let JsVal::Object(obj) = wrap_dom_node(rt, doc_id) else {
        return JsVal::Null;
    };
    rt.set_prop_raw(obj, "defaultView", JsVal::Object(rt.global_obj));
    rt.set_prop_raw(obj, "compatMode", JsVal::str("CSS1Compat"));
    rt.set_native_method(obj, "getElementById", |rt, this, args| {
        let root = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let id = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let found = rt.doc.descendants(root).into_iter().find(|&nid| {
            rt.doc.as_element(nid).and_then(|e| e.id.as_deref()) == Some(id.as_str())
        });
        Ok(found.map(|nid| wrap_dom_node(rt, nid)).unwrap_or(JsVal::Null))
    });
    rt.set_native_method(obj, "createElement", |rt, this, args| {
        let owner = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let tag = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        if !is_valid_dom_tag_name(&tag) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let ns = if tag.eq_ignore_ascii_case("svg") {
            Namespace::Svg
        } else {
            Namespace::Html
        };
        let nid = rt.doc.create_element(&tag, ns, Vec::new());
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(obj, "createElementNS", |rt, this, args| {
        let owner = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.val_to_string(v);
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let tag = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        validate_qualified_name(rt, ns_opt.as_deref(), &tag, false)?;
        let nid = rt.doc.create_element_ns(ns_opt.as_deref(), &tag, Vec::new());
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(obj, "createTextNode", |rt, this, args| {
        let owner = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let txt = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let nid = rt.doc.create_text(&txt);
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(obj, "createComment", |rt, this, args| {
        let owner = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let txt = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let nid = rt.doc.create_comment(&txt);
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(obj, "createDocumentFragment", |rt, this, _| {
        let owner = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        let nid = rt.doc.create_fragment();
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(obj, "createNodeIterator", |rt, _, args| {
        crate::dom_traversal_range::create_node_iterator(rt, args)
    });
    rt.set_native_method(obj, "createTreeWalker", |rt, _, args| {
        crate::dom_traversal_range::create_tree_walker(rt, args)
    });
    rt.set_native_method(obj, "createRange", |rt, this, _| {
        let root = unwrap_dom_node(rt, &this).unwrap_or_else(|| rt.doc.root());
        Ok(crate::dom_traversal_range::create_range(rt, root))
    });
    rt.set_native_method(obj, "createEvent", |rt, _, args| {
        Ok(create_dom_event_obj(rt, args))
    });
    rt.set_native_method(obj, "open", |rt, this, _| {
        if let Some(doc_nid) = unwrap_dom_node(rt, &this) {
            rt.open_doc_buffers.insert(doc_nid, String::new());
            rt.doc.clear_children(doc_nid);
            rt.dom_mutated = true;
        }
        Ok(this)
    });
    rt.set_native_method(obj, "write", |rt, this, args| {
        if let Some(doc_nid) = unwrap_dom_node(rt, &this) {
            let mut s = String::new();
            for a in args {
                s.push_str(&rt.val_to_string(a));
            }
            rt.open_doc_buffers.entry(doc_nid).or_default().push_str(&s);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "close", |rt, this, _| {
        if let Some(doc_nid) = unwrap_dom_node(rt, &this)
            && let Some(buf) = rt.open_doc_buffers.remove(&doc_nid)
        {
            let parsed = ferrum_html::parse_html(&buf);
            rt.doc.clear_children(doc_nid);
            for child in parsed.children(parsed.root()) {
                let imp = rt.doc.import_subtree(&parsed, child);
                rt.doc.set_subtree_owner_doc(imp, doc_nid);
                rt.doc.append_child(doc_nid, imp);
            }
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    JsVal::Object(obj)
}

pub fn get_dom_node_prop(
    rt: &mut JsRuntime,
    nid: NodeId,
    key: &str,
) -> Option<Result<JsVal, JsVal>> {
    if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) {
        let doc_el = rt
            .doc
            .element_children(nid)
            .into_iter()
            .next();
        match key {
            "documentElement" => {
                return Some(Ok(doc_el
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "body" => {
                let b = doc_el.and_then(|de| {
                    rt.doc
                        .element_children(de)
                        .into_iter()
                        .find(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("body"))
                });
                return Some(Ok(b
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "activeElement" => {
                let active = rt.focused_node.or_else(|| {
                    doc_el.and_then(|de| {
                        rt.doc.element_children(de).into_iter().find(|&c| {
                            rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("body")
                        })
                    })
                });
                return Some(Ok(active
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "head" => {
                let h = doc_el.and_then(|de| {
                    rt.doc
                        .element_children(de)
                        .into_iter()
                        .find(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("head"))
                });
                return Some(Ok(h
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "title" => {
                let t = rt
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .find(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("title"))
                    .map(|c| rt.doc.text_content(c))
                    .unwrap_or_default();
                return Some(Ok(JsVal::str(t)));
            }
            "forms" => {
                let forms: Vec<NodeId> = rt
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("form"))
                    .collect();
                let mut vals = Vec::with_capacity(forms.len());
                let mut named: Vec<(String, JsVal)> = Vec::new();
                for f in forms {
                    let v = wrap_dom_node(rt, f);
                    if let Some(nm) = rt.doc.get_attribute(f, "name").filter(|s| !s.is_empty()) {
                        named.push((nm, v.clone()));
                    }
                    if let Some(id) = rt.doc.get_attribute(f, "id").filter(|s| !s.is_empty()) {
                        named.push((id, v.clone()));
                    }
                    vals.push(v);
                }
                let arr = rt.alloc_array(vals);
                for (k, v) in named {
                    rt.set_prop_raw(arr, &k, v);
                }
                return Some(Ok(JsVal::Object(arr)));
            }
            "links" => {
                let links: Vec<JsVal> = rt
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&c| {
                        rt.doc.as_element(c).is_some_and(|e| {
                            (e.tag_name == "a" || e.tag_name == "area")
                                && e.get_attr("href").is_some()
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|c| wrap_dom_node(rt, c))
                    .collect();
                return Some(Ok(JsVal::Object(rt.alloc_array(links))));
            }
            "images" => {
                let imgs: Vec<JsVal> = rt
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("img"))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|c| wrap_dom_node(rt, c))
                    .collect();
                return Some(Ok(JsVal::Object(rt.alloc_array(imgs))));
            }
            "styleSheets" => {
                let style_nodes: Vec<NodeId> = rt
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&c| {
                        rt.doc.as_element(c).is_some_and(|e| {
                            e.tag_name == "style"
                                || (e.tag_name == "link"
                                    && e.get_attr("rel")
                                        .is_some_and(|r| r.eq_ignore_ascii_case("stylesheet")))
                        })
                    })
                    .collect();
                let mut sheets = Vec::with_capacity(style_nodes.len());
                for snid in style_nodes {
                    sheets.push(create_stylesheet_obj(rt, snid));
                }
                return Some(Ok(JsVal::Object(rt.alloc_array(sheets))));
            }
            "cookie" => {
                // RFC 6265: strictly hide `HttpOnly` cookies from JavaScript!
                let c = rt.http_client.cookies.cookie_header_for_js(&rt.base_url);
                return Some(Ok(JsVal::str(c)));
            }
            _ => {}
        }
    }

    match key {
        "ownerDocument" => {
            if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) {
                return Some(Ok(JsVal::Null));
            }
            let od = rt.doc.nodes[nid.0].owner_doc;
            if od == rt.doc.root() {
                let doc_global = rt.get_prop(&JsVal::Object(rt.global_obj), "document").ok()?;
                Some(Ok(doc_global))
            } else {
                Some(Ok(wrap_sub_document(rt, od)))
            }
        }
        "nodeType" => {
            let nt = match &rt.doc.nodes[nid.0].kind {
                NodeKind::Element(_) => 1.0,
                NodeKind::Text(_) => 3.0,
                NodeKind::Comment(_) => 8.0,
                NodeKind::Document => 9.0,
                NodeKind::DocumentFragment => 11.0,
                NodeKind::Doctype { .. } => 10.0,
            };
            Some(Ok(JsVal::Number(nt)))
        }
        "tagName" | "nodeName" => {
            let name = match &rt.doc.nodes[nid.0].kind {
                NodeKind::Element(el) => {
                    if el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                        && el.prefix().is_none()
                    {
                        el.qualified_name.to_ascii_uppercase()
                    } else {
                        el.qualified_name.clone()
                    }
                }
                NodeKind::Text(_) => String::from("#text"),
                NodeKind::Comment(_) => String::from("#comment"),
                NodeKind::Document => String::from("#document"),
                NodeKind::DocumentFragment => String::from("#document-fragment"),
                NodeKind::Doctype { name, .. } => name.clone(),
            };
            Some(Ok(JsVal::str(name)))
        }
        "prefix" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Element(el) => Some(Ok(el
                .prefix()
                .map(JsVal::str)
                .unwrap_or(JsVal::Null))),
            _ => Some(Ok(JsVal::Null)),
        },
        "localName" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Element(el) => Some(Ok(JsVal::str(el.local_name()))),
            _ => Some(Ok(JsVal::Null)),
        },
        "namespaceURI" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Element(el) => Some(Ok(el
                .namespace_uri
                .as_ref()
                .map(JsVal::str)
                .unwrap_or(JsVal::Null))),
            _ => Some(Ok(JsVal::Null)),
        },
        "publicId" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype { public_id, .. } => Some(Ok(JsVal::str(public_id.clone()))),
            _ => None,
        },
        "systemId" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype { system_id, .. } => Some(Ok(JsVal::str(system_id.clone()))),
            _ => None,
        },
        "internalSubset" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype { .. } => Some(Ok(JsVal::Null)),
            _ => None,
        },
        "id" => Some(Ok(JsVal::str(
            rt.doc
                .as_element(nid)
                .and_then(|e| e.id.clone())
                .unwrap_or_default(),
        ))),
        "className" => Some(Ok(JsVal::str(
            rt.doc.get_attribute(nid, "class").unwrap_or_default(),
        ))),
        "textContent" | "innerText" => Some(Ok(JsVal::str(rt.doc.text_content(nid)))),
        "data" | "nodeValue" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Text(t) | NodeKind::Comment(t) => Some(Ok(JsVal::str(t.clone()))),
            NodeKind::Element(el) if key == "data" && el.tag_name == "object" => {
                let raw = el.get_attr("data").unwrap_or("");
                if raw.is_empty() {
                    Some(Ok(JsVal::str("")))
                } else {
                    let resolved = rt
                        .base_url
                        .join(raw)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| raw.to_owned());
                    Some(Ok(JsVal::str(resolved)))
                }
            }
            _ => Some(Ok(JsVal::Null)),
        },
        "length" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Text(t) | NodeKind::Comment(t) => {
                Some(Ok(JsVal::Number(t.encode_utf16().count() as f64)))
            }
            NodeKind::Element(el) if el.tag_name == "form" => {
                let n = collect_form_controls(&rt.doc, nid).len();
                Some(Ok(JsVal::Number(n as f64)))
            }
            NodeKind::Element(el) if el.tag_name == "select" => {
                let n = collect_select_options(&rt.doc, nid).len();
                Some(Ok(JsVal::Number(n as f64)))
            }
            _ => None,
        },
        "caption" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                return Some(Ok(direct_child_with_tag(&rt.doc, nid, "caption")
                    .map(|c| wrap_dom_node(rt, c))
                    .unwrap_or(JsVal::Null)));
            }
            None
        }
        "tHead" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                return Some(Ok(direct_child_with_tag(&rt.doc, nid, "thead")
                    .map(|c| wrap_dom_node(rt, c))
                    .unwrap_or(JsVal::Null)));
            }
            None
        }
        "tFoot" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                return Some(Ok(direct_child_with_tag(&rt.doc, nid, "tfoot")
                    .map(|c| wrap_dom_node(rt, c))
                    .unwrap_or(JsVal::Null)));
            }
            None
        }
        "tBodies" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let bodies: Vec<JsVal> = rt
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tbody"))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|c| wrap_dom_node(rt, c))
                    .collect();
                return Some(Ok(JsVal::Object(rt.alloc_array(bodies))));
            }
            None
        }
        "rows" => {
            let tag = rt.doc.as_element(nid).map(|e| e.tag_name.as_str());
            match tag {
                Some("table") => {
                    let rows: Vec<JsVal> = collect_table_rows(&rt.doc, nid)
                        .into_iter()
                        .map(|r| wrap_dom_node(rt, r))
                        .collect();
                    Some(Ok(JsVal::Object(rt.alloc_array(rows))))
                }
                Some("thead" | "tbody" | "tfoot") => {
                    let rows: Vec<JsVal> = rt
                        .doc
                        .element_children(nid)
                        .into_iter()
                        .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
                        .collect::<Vec<_>>()
                        .into_iter()
                        .map(|r| wrap_dom_node(rt, r))
                        .collect();
                    Some(Ok(JsVal::Object(rt.alloc_array(rows))))
                }
                _ => None,
            }
        }
        "cells" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("tr") {
                let cells: Vec<JsVal> = rt
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| {
                        matches!(
                            rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                            Some("td" | "th")
                        )
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|c| wrap_dom_node(rt, c))
                    .collect();
                return Some(Ok(JsVal::Object(rt.alloc_array(cells))));
            }
            None
        }
        "rowIndex" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("tr") {
                let parent = rt.doc.nodes[nid.0].parent;
                let table_opt = parent.and_then(|p| {
                    let ptag = rt.doc.as_element(p).map(|e| e.tag_name.as_str());
                    if ptag == Some("table") {
                        Some(p)
                    } else if matches!(ptag, Some("thead" | "tbody" | "tfoot")) {
                        rt.doc.nodes[p.0].parent.filter(|&gp| {
                            rt.doc.as_element(gp).map(|e| e.tag_name.as_str()) == Some("table")
                        })
                    } else {
                        None
                    }
                });
                let idx = table_opt
                    .and_then(|t| collect_table_rows(&rt.doc, t).iter().position(|&r| r == nid))
                    .map(|i| i as f64)
                    .unwrap_or(-1.0);
                return Some(Ok(JsVal::Number(idx)));
            }
            None
        }
        "sectionRowIndex" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("tr") {
                let idx = rt.doc.nodes[nid.0]
                    .parent
                    .and_then(|p| {
                        rt.doc
                            .element_children(p)
                            .into_iter()
                            .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
                            .position(|r| r == nid)
                    })
                    .map(|i| i as f64)
                    .unwrap_or(-1.0);
                return Some(Ok(JsVal::Number(idx)));
            }
            None
        }
        "elements" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("form") {
                let ctrls = collect_form_controls(&rt.doc, nid);
                let mut vals = Vec::with_capacity(ctrls.len());
                let mut by_name: std::collections::HashMap<String, Vec<NodeId>> =
                    std::collections::HashMap::new();
                for &c in &ctrls {
                    vals.push(wrap_dom_node(rt, c));
                    if let Some(nm) = rt.doc.get_attribute(c, "name").filter(|s| !s.is_empty()) {
                        by_name.entry(nm).or_default().push(c);
                    }
                    if let Some(id) = rt.doc.get_attribute(c, "id").filter(|s| !s.is_empty()) {
                        let entry = by_name.entry(id).or_default();
                        if !entry.contains(&c) {
                            entry.push(c);
                        }
                    }
                }
                let arr = rt.alloc_array(vals);
                for (name, nodes) in by_name {
                    let prop_val = if nodes.len() == 1 {
                        wrap_dom_node(rt, nodes[0])
                    } else {
                        let sub: Vec<JsVal> =
                            nodes.into_iter().map(|n| wrap_dom_node(rt, n)).collect();
                        JsVal::Object(rt.alloc_array(sub))
                    };
                    rt.set_prop_raw(arr, &name, prop_val);
                }
                return Some(Ok(JsVal::Object(arr)));
            }
            None
        }
        "options" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("select") {
                let opts: Vec<JsVal> = collect_select_options(&rt.doc, nid)
                    .into_iter()
                    .map(|o| wrap_dom_node(rt, o))
                    .collect();
                return Some(Ok(JsVal::Object(rt.alloc_array(opts))));
            }
            None
        }
        "selectedIndex" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("select") {
                let opts = collect_select_options(&rt.doc, nid);
                if opts.is_empty() {
                    return Some(Ok(JsVal::Number(-1.0)));
                }
                let sel = opts
                    .iter()
                    .rposition(|&o| {
                        rt.doc
                            .as_element(o)
                            .is_some_and(|e| e.selected || e.default_selected)
                    })
                    .unwrap_or(0);
                return Some(Ok(JsVal::Number(sel as f64)));
            }
            None
        }
        "defaultSelected" => {
            if let Some(el) = rt.doc.as_element(nid)
                && el.tag_name == "option"
            {
                return Some(Ok(JsVal::Bool(
                    el.default_selected || el.get_attr("selected").is_some(),
                )));
            }
            None
        }
        "selected" => {
            if let Some(el) = rt.doc.as_element(nid)
                && el.tag_name == "option"
            {
                return Some(Ok(JsVal::Bool(el.selected || el.default_selected)));
            }
            None
        }
        "innerHTML" => Some(Ok(JsVal::str(rt.doc.inner_html(nid)))),
        "outerHTML" => Some(Ok(JsVal::str(rt.doc.outer_html(nid)))),
        "value" => Some(Ok(JsVal::str(
            rt.doc
                .as_element(nid)
                .map(|e| e.input_value.clone())
                .unwrap_or_default(),
        ))),
        "checked" => Some(Ok(JsVal::Bool(
            rt.doc.as_element(nid).map(|e| e.checked).unwrap_or(false),
        ))),
        "disabled" => Some(Ok(JsVal::Bool(
            rt.doc.as_element(nid).map(|e| e.disabled).unwrap_or(false),
        ))),
        "contentDocument" => {
            let tag = rt.doc.as_element(nid).map(|e| e.tag_name.as_str());
            if tag == Some("iframe") {
                if let Some(&sub_id) = rt.iframe_docs.get(&nid) {
                    return Some(Ok(wrap_sub_document(rt, sub_id)));
                }
                let sub_id = create_blank_html_subdoc(rt, "");
                rt.iframe_docs.insert(nid, sub_id);
                return Some(Ok(wrap_sub_document(rt, sub_id)));
            }
            if tag == Some("object")
                && let Some(&sub_id) = rt.iframe_docs.get(&nid)
            {
                return Some(Ok(wrap_sub_document(rt, sub_id)));
            }
            Some(Ok(JsVal::Null))
        }
        "type" => {
            let tag = rt.doc.as_element(nid).map(|e| e.tag_name.as_str()).unwrap_or("");
            let raw = rt.doc.get_attribute(nid, "type");
            let val = match (tag, raw) {
                ("button", None) => String::from("submit"),
                ("button", Some(s)) if s.is_empty() => String::from("submit"),
                ("input", None) => String::from("text"),
                ("input" | "button", Some(s)) => s.to_ascii_lowercase(),
                (_, Some(s)) => s,
                (_, None) => String::new(),
            };
            Some(Ok(JsVal::str(val)))
        }
        "htmlFor" => Some(Ok(JsVal::str(
            rt.doc.get_attribute(nid, "for").unwrap_or_default(),
        ))),
        "httpEquiv" => Some(Ok(JsVal::str(
            rt.doc.get_attribute(nid, "http-equiv").unwrap_or_default(),
        ))),
        "name" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype { name, .. } => Some(Ok(JsVal::str(name.clone()))),
            _ => Some(Ok(JsVal::str(
                rt.doc.get_attribute(nid, "name").unwrap_or_default(),
            ))),
        },
        "href" | "src" | "placeholder" | "lang" | "title" | "dir" | "alt" | "rel"
        | "action" | "method" => Some(Ok(JsVal::str(
            rt.doc.get_attribute(nid, key).unwrap_or_default(),
        ))),
        "width" => {
            if let Some(el) = rt.doc.as_element(nid) {
                if el.namespace == Namespace::Svg
                    || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
                {
                    let val = el
                        .get_attr("width")
                        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                        .unwrap_or(0.0);
                    return Some(Ok(create_svg_animated_length(rt, val)));
                }
                if el.tag_name == "canvas" {
                    return Some(Ok(JsVal::Number(canvas_dimensions(rt, nid).0 as f64)));
                }
                if el.tag_name == "img" {
                    if let Some(st) = compute_element_style_for_js(rt, nid)
                        && let Some(px) = st.width.resolve(rt.viewport_size.0)
                    {
                        return Some(Ok(JsVal::Number(px as f64)));
                    }
                    if let Some(attr_w) = rt
                        .doc
                        .get_attribute(nid, "width")
                        .and_then(|s| s.parse::<f64>().ok())
                    {
                        return Some(Ok(JsVal::Number(attr_w)));
                    }
                }
            }
            let w = rt.node_bounds.get(&nid).map(|b| b.2).unwrap_or(0.0);
            Some(Ok(JsVal::Number(w as f64)))
        }
        "height" => {
            if let Some(el) = rt.doc.as_element(nid) {
                if el.namespace == Namespace::Svg
                    || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
                {
                    let val = el
                        .get_attr("height")
                        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                        .unwrap_or(0.0);
                    return Some(Ok(create_svg_animated_length(rt, val)));
                }
                if el.tag_name == "canvas" {
                    return Some(Ok(JsVal::Number(canvas_dimensions(rt, nid).1 as f64)));
                }
                if el.tag_name == "img" {
                    if let Some(st) = compute_element_style_for_js(rt, nid)
                        && let Some(px) = st.height.resolve(rt.viewport_size.1)
                    {
                        return Some(Ok(JsVal::Number(px as f64)));
                    }
                    if let Some(attr_h) = rt
                        .doc
                        .get_attribute(nid, "height")
                        .and_then(|s| s.parse::<f64>().ok())
                    {
                        return Some(Ok(JsVal::Number(attr_h)));
                    }
                }
            }
            let h = rt.node_bounds.get(&nid).map(|b| b.3).unwrap_or(0.0);
            Some(Ok(JsVal::Number(h as f64)))
        }
        "x" | "y" => {
            if let Some(el) = rt.doc.as_element(nid)
                && (el.namespace == Namespace::Svg
                    || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg"))
            {
                let val = el
                    .get_attr(key)
                    .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                    .unwrap_or(0.0);
                return Some(Ok(create_svg_animated_length(rt, val)));
            }
            None
        }
        "clientWidth" | "offsetWidth" => {
            let w = rt
                .node_bounds
                .get(&nid)
                .map(|b| b.2)
                .unwrap_or_else(|| canvas_dimensions(rt, nid).0 as f32);
            Some(Ok(JsVal::Number(w as f64)))
        }
        "clientHeight" | "offsetHeight" => {
            let h = rt
                .node_bounds
                .get(&nid)
                .map(|b| b.3)
                .unwrap_or_else(|| canvas_dimensions(rt, nid).1 as f32);
            Some(Ok(JsVal::Number(h as f64)))
        }
        "parentNode" | "parentElement" => Some(Ok(rt.doc.nodes[nid.0]
            .parent
            .map(|p| wrap_dom_node(rt, p))
            .unwrap_or(JsVal::Null))),
        "firstChild" => Some(Ok(rt.doc.nodes[nid.0]
            .first_child
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "lastChild" => Some(Ok(rt.doc.nodes[nid.0]
            .last_child
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "nextSibling" => Some(Ok(rt.doc.nodes[nid.0]
            .next_sibling
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "previousSibling" => Some(Ok(rt.doc.nodes[nid.0]
            .prev_sibling
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "firstElementChild" => {
            let c = rt.doc.element_children(nid).into_iter().next();
            Some(Ok(c.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null)))
        }
        "lastElementChild" => {
            let c = rt.doc.element_children(nid).into_iter().last();
            Some(Ok(c.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null)))
        }
        "children" => {
            let kids: Vec<JsVal> = rt
                .doc
                .element_children(nid)
                .into_iter()
                .map(|id| wrap_dom_node(rt, id))
                .collect();
            Some(Ok(JsVal::Object(rt.alloc_array(kids))))
        }
        "childNodes" => {
            let kids: Vec<JsVal> = rt
                .doc
                .children(nid)
                .into_iter()
                .map(|id| wrap_dom_node(rt, id))
                .collect();
            Some(Ok(JsVal::Object(rt.alloc_array(kids))))
        }
        "style" => {
            let st_obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::DomStyle(nid));
            Some(Ok(JsVal::Object(st_obj)))
        }
        "classList" => Some(Ok(create_class_list_obj(rt, nid))),
        "dataset" => {
            let ds = rt.alloc_plain_obj();
            if let Some(el) = rt.doc.as_element(nid).cloned() {
                for (k, v) in el.attributes {
                    if let Some(rest) = k.strip_prefix("data-") {
                        rt.set_prop_raw(ds, &kebab_to_camel(rest), JsVal::str(v));
                    }
                }
            }
            Some(Ok(JsVal::Object(ds)))
        }
        _ => None,
    }
}

pub fn set_dom_node_prop(
    rt: &mut JsRuntime,
    nid: NodeId,
    key: &str,
    val: JsVal,
) -> Result<bool, JsVal> {
    if nid == rt.doc.root() {
        match key {
            "title" => {
                let s = rt.val_to_string(&val);
                rt.doc.set_title(&s);
                rt.dom_mutated = true;
                return Ok(true);
            }
            "cookie" => {
                let s = rt.val_to_string(&val);
                let _ = rt.http_client.cookies.store_from_js(&rt.base_url, &s);
                return Ok(true);
            }
            _ => {}
        }
    }

    // Event property assignment e.g. `btn.onclick = (e) => ...`
    if let Some(ev_name) = key.strip_prefix("on") {
        let ev = ev_name.to_ascii_lowercase();
        if let JsVal::Object(fn_id) = val
            && matches!(rt.heap[fn_id.0].kind, ObjectKind::Function(_))
        {
            if nid == rt.doc.root() {
                rt.doc_listeners.insert(ev, vec![(fn_id, false)]);
            } else {
                rt.node_listeners.insert((nid, ev), vec![(fn_id, false)]);
            }
            return Ok(true);
        } else if val.is_nullish() {
            rt.node_listeners.remove(&(nid, ev));
            return Ok(true);
        }
    }

    match key {
        "id" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, "id", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "className" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, "class", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "textContent" | "innerText" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_text_content(nid, &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "data" | "nodeValue" => {
            let s = rt.val_to_string(&val);
            match &mut rt.doc.nodes[nid.0].kind {
                NodeKind::Text(t) | NodeKind::Comment(t) => {
                    *t = s;
                    rt.dom_mutated = true;
                }
                NodeKind::Element(el) if key == "data" && el.tag_name == "object" => {
                    rt.doc.set_attribute(nid, "data", &s);
                    rt.dom_mutated = true;
                    if is_connected_to_main_doc(&rt.doc, nid) {
                        queue_frame_load(rt, nid, &s, true);
                    }
                }
                _ => {}
            }
            Ok(true)
        }
        "innerHTML" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_inner_html(nid, &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "value" => {
            let s = rt.val_to_string(&val);
            if let Some(el) = rt.doc.as_element_mut(nid) {
                el.input_value = s;
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "checked" => {
            let b = val.to_bool();
            set_input_checked_state(rt, nid, b);
            rt.dom_mutated = true;
            Ok(true)
        }
        "disabled" => {
            let b = val.to_bool();
            if b {
                rt.doc.set_attribute(nid, "disabled", "");
            } else {
                rt.doc.remove_attribute(nid, "disabled");
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "href" | "src" | "placeholder" | "type" | "name" | "lang" | "title" | "dir" | "alt"
        | "rel" | "action" | "method" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, key, &s);
            rt.dom_mutated = true;
            if key == "src"
                && rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("iframe")
                && is_connected_to_main_doc(&rt.doc, nid)
            {
                queue_frame_load(rt, nid, &s, true);
            }
            Ok(true)
        }
        "htmlFor" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, "for", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "httpEquiv" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, "http-equiv", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "caption" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let cur = direct_child_with_tag(&rt.doc, nid, "caption");
                if val.is_nullish() {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                } else if let Some(new_cap) = unwrap_dom_node(rt, &val)
                    && cur != Some(new_cap)
                {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                    crate::dom_traversal_range::notify_dom_pre_remove(rt, new_cap);
                    let first = rt.doc.nodes[nid.0].first_child;
                    rt.doc.insert_before(nid, new_cap, first);
                }
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "tHead" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let cur = direct_child_with_tag(&rt.doc, nid, "thead");
                if val.is_nullish() {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                } else if let Some(new_th) = unwrap_dom_node(rt, &val)
                    && cur != Some(new_th)
                {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                    crate::dom_traversal_range::notify_dom_pre_remove(rt, new_th);
                    let insert_ref = rt.doc.element_children(nid).into_iter().find(|&c| {
                        !matches!(
                            rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                            Some("caption" | "colgroup")
                        )
                    });
                    rt.doc.insert_before(nid, new_th, insert_ref);
                }
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "tFoot" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let cur = direct_child_with_tag(&rt.doc, nid, "tfoot");
                if val.is_nullish() {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                } else if let Some(new_tf) = unwrap_dom_node(rt, &val)
                    && cur != Some(new_tf)
                {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                    crate::dom_traversal_range::notify_dom_pre_remove(rt, new_tf);
                    rt.doc.append_child(nid, new_tf);
                }
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "defaultSelected" => {
            let b = val.to_bool();
            if let Some(el) = rt.doc.as_element_mut(nid) {
                el.default_selected = b;
                el.selected = b;
            }
            if b {
                rt.doc.set_attribute(nid, "selected", "");
            } else {
                rt.doc.remove_attribute(nid, "selected");
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "selected" => {
            let b = val.to_bool();
            if let Some(el) = rt.doc.as_element_mut(nid) {
                el.selected = b;
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "selectedIndex" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("select") {
                let target = val.to_i32();
                let opts = collect_select_options(&rt.doc, nid);
                for (i, o) in opts.into_iter().enumerate() {
                    if let Some(el) = rt.doc.as_element_mut(o) {
                        el.selected = target >= 0 && i == target as usize;
                    }
                }
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "width" | "height" => {
            let num = val.to_u32().clamp(1, 4096);
            rt.doc.set_attribute(nid, key, &num.to_string());
            let (cw, ch) = canvas_dimensions(rt, nid);
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.resize(cw, ch);
            }
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.resize(cw, ch);
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn get_dom_style_prop(rt: &mut JsRuntime, nid: NodeId, key: &str) -> JsVal {
    match key {
        "cssText" => return JsVal::str(rt.doc.get_attribute(nid, "style").unwrap_or_default()),
        "setProperty" => {
            let f = rt.alloc_native_fn("setProperty", |rt, this, args| {
                if let JsVal::Object(oid) = this
                    && let ObjectKind::DomStyle(nid) = rt.heap[oid.0].kind
                {
                    let prop = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
                    let val = args.get(1).cloned().unwrap_or(JsVal::str(""));
                    if !prop.is_empty() {
                        set_dom_style_prop(rt, nid, &prop, &val);
                    }
                }
                Ok(JsVal::Undefined)
            });
            return JsVal::Object(f);
        }
        "getPropertyValue" => {
            let f = rt.alloc_native_fn("getPropertyValue", |rt, this, args| {
                if let JsVal::Object(oid) = this
                    && let ObjectKind::DomStyle(nid) = rt.heap[oid.0].kind
                {
                    let prop = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
                    return Ok(get_dom_style_prop(rt, nid, &prop));
                }
                Ok(JsVal::str(""))
            });
            return JsVal::Object(f);
        }
        "removeProperty" => {
            let f = rt.alloc_native_fn("removeProperty", |rt, this, args| {
                if let JsVal::Object(oid) = this
                    && let ObjectKind::DomStyle(nid) = rt.heap[oid.0].kind
                {
                    let prop = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
                    let prev = get_dom_style_prop(rt, nid, &prop);
                    if !prop.is_empty() {
                        set_dom_style_prop(rt, nid, &prop, &JsVal::str(""));
                    }
                    return Ok(prev);
                }
                Ok(JsVal::str(""))
            });
            return JsVal::Object(f);
        }
        _ => {}
    }
    let css_prop = if key.starts_with("--") {
        key.to_owned()
    } else {
        camel_to_kebab(key)
    };
    if let Some(raw) = rt.doc.get_attribute(nid, "style") {
        for d in parse_declarations(&raw) {
            if d.property == css_prop {
                return JsVal::str(d.value);
            }
        }
    }
    JsVal::str("")
}

pub fn set_dom_style_prop(rt: &mut JsRuntime, nid: NodeId, key: &str, val: &JsVal) {
    let val_str = rt.val_to_string(val);
    if key == "cssText" {
        rt.doc.set_attribute(nid, "style", &val_str);
        rt.dom_mutated = true;
        return;
    }
    let css_prop = if key.starts_with("--") {
        key.to_owned()
    } else {
        camel_to_kebab(key)
    };
    let existing = rt.doc.get_attribute(nid, "style").unwrap_or_default();
    let mut decls = parse_declarations(&existing);
    decls.retain(|d| d.property != css_prop);
    if !val_str.trim().is_empty() {
        decls.push(ferrum_css::Declaration {
            property: css_prop,
            value: val_str,
            important: false,
        });
    }
    let serialized: Vec<String> = decls
        .into_iter()
        .map(|d| {
            if d.important {
                format!("{}: {} !important", d.property, d.value)
            } else {
                format!("{}: {}", d.property, d.value)
            }
        })
        .collect();
    rt.doc.set_attribute(nid, "style", &serialized.join("; "));
    rt.dom_mutated = true;
}

fn create_class_list_obj(rt: &mut JsRuntime, nid: NodeId) -> JsVal {
    let cl = rt.alloc_obj(Some(rt.object_proto), ObjectKind::DomClassList(nid));
    rt.set_native_method(cl, "add", |rt, this, args| {
        if let JsVal::Object(oid) = this
            && let ObjectKind::DomClassList(nid) = rt.heap[oid.0].kind
        {
            let mut classes = rt
                .doc
                .as_element(nid)
                .map(|e| e.classes.clone())
                .unwrap_or_default();
            for a in args {
                let c = rt.val_to_string(a);
                if !c.is_empty() && !classes.contains(&c) {
                    classes.push(c);
                }
            }
            rt.doc.set_attribute(nid, "class", &classes.join(" "));
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cl, "remove", |rt, this, args| {
        if let JsVal::Object(oid) = this
            && let ObjectKind::DomClassList(nid) = rt.heap[oid.0].kind
        {
            let mut classes = rt
                .doc
                .as_element(nid)
                .map(|e| e.classes.clone())
                .unwrap_or_default();
            for a in args {
                let c = rt.val_to_string(a);
                classes.retain(|x| x != &c);
            }
            rt.doc.set_attribute(nid, "class", &classes.join(" "));
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cl, "toggle", |rt, this, args| {
        if let JsVal::Object(oid) = this
            && let ObjectKind::DomClassList(nid) = rt.heap[oid.0].kind
        {
            let c = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let mut classes = rt
                .doc
                .as_element(nid)
                .map(|e| e.classes.clone())
                .unwrap_or_default();
            let present = if let Some(force) = args.get(1).map(JsVal::to_bool) {
                if force {
                    if !classes.contains(&c) {
                        classes.push(c);
                    }
                    true
                } else {
                    classes.retain(|x| x != &c);
                    false
                }
            } else if classes.contains(&c) {
                classes.retain(|x| x != &c);
                false
            } else {
                classes.push(c);
                true
            };
            rt.doc.set_attribute(nid, "class", &classes.join(" "));
            rt.dom_mutated = true;
            return Ok(JsVal::Bool(present));
        }
        Ok(JsVal::Bool(false))
    });
    rt.set_native_method(cl, "contains", |rt, this, args| {
        if let JsVal::Object(oid) = this
            && let ObjectKind::DomClassList(nid) = rt.heap[oid.0].kind
        {
            let c = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            return Ok(JsVal::Bool(
                rt.doc
                    .as_element(nid)
                    .map(|e| e.has_class(&c))
                    .unwrap_or(false),
            ));
        }
        Ok(JsVal::Bool(false))
    });
    JsVal::Object(cl)
}

#[derive(Debug, Clone, Default)]
pub struct DomEventInit {
    pub event_type: String,
    pub client_x: f32,
    pub client_y: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub button: i32,
    pub buttons: i32,
    pub delta_y: f32,
    pub key: String,
    pub code: String,
    pub key_code: u32,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub bubbles: bool,
    pub cancelable: bool,
}

/// Dispatches a DOM event at `target` (or `window` if `target == None`), bubbling up
/// through ancestors -> `document` -> `window`. Returns `true` if `preventDefault()` was called.
fn extract_capture_flag(rt: &mut JsRuntime, arg: Option<&JsVal>) -> bool {
    match arg {
        Some(JsVal::Object(_)) => arg
            .and_then(|v| rt.get_prop(v, "capture").ok())
            .map(|v| v.to_bool())
            .unwrap_or(false),
        Some(v) => v.to_bool(),
        None => false,
    }
}

fn validate_insert_hierarchy(
    rt: &mut JsRuntime,
    parent: NodeId,
    child: NodeId,
    replacing: Option<NodeId>,
) -> Result<(), JsVal> {
    if parent == child {
        return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
    }
    let mut anc = rt.doc.nodes[parent.0].parent;
    while let Some(a) = anc {
        if a == child {
            return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
        }
        anc = rt.doc.nodes[a.0].parent;
    }
    if matches!(rt.doc.nodes[parent.0].kind, NodeKind::Document)
        && matches!(rt.doc.nodes[child.0].kind, NodeKind::Element(_))
        && rt
            .doc
            .element_children(parent)
            .iter()
            .any(|&c| c != child && Some(c) != replacing)
    {
        return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
    }
    Ok(())
}

fn create_dom_event_obj(rt: &mut JsRuntime, args: &[JsVal]) -> JsVal {
    let kind = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
    let ev = rt.alloc_plain_obj();
    rt.set_prop_raw(ev, "type", JsVal::str(&kind));
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(false));
    rt.set_prop_raw(ev, "cancelable", JsVal::Bool(false));
    rt.set_prop_raw(ev, "defaultPrevented", JsVal::Bool(false));
    rt.set_prop_raw(ev, "_stopped", JsVal::Bool(false));
    rt.set_prop_raw(ev, "eventPhase", JsVal::Number(0.0));
    rt.set_prop_raw(ev, "detail", JsVal::Number(0.0));
    rt.set_prop_raw(ev, "CAPTURING_PHASE", JsVal::Number(1.0));
    rt.set_prop_raw(ev, "AT_TARGET", JsVal::Number(2.0));
    rt.set_prop_raw(ev, "BUBBLING_PHASE", JsVal::Number(3.0));
    rt.set_native_method(ev, "initEvent", |rt, this, a| {
        if let JsVal::Object(oid) = this {
            let t = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let b = a.get(1).map(JsVal::to_bool).unwrap_or(false);
            let c = a.get(2).map(JsVal::to_bool).unwrap_or(false);
            rt.set_prop_raw(oid, "type", JsVal::str(t));
            rt.set_prop_raw(oid, "bubbles", JsVal::Bool(b));
            rt.set_prop_raw(oid, "cancelable", JsVal::Bool(c));
            rt.set_prop_raw(oid, "defaultPrevented", JsVal::Bool(false));
            rt.set_prop_raw(oid, "_stopped", JsVal::Bool(false));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ev, "initUIEvent", |rt, this, a| {
        if let JsVal::Object(oid) = this {
            let t = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let b = a.get(1).map(JsVal::to_bool).unwrap_or(false);
            let c = a.get(2).map(JsVal::to_bool).unwrap_or(false);
            let view = a.get(3).cloned().unwrap_or(JsVal::Null);
            let detail = a.get(4).map(JsVal::to_number).unwrap_or(0.0);
            rt.set_prop_raw(oid, "type", JsVal::str(t));
            rt.set_prop_raw(oid, "bubbles", JsVal::Bool(b));
            rt.set_prop_raw(oid, "cancelable", JsVal::Bool(c));
            rt.set_prop_raw(oid, "view", view);
            rt.set_prop_raw(oid, "detail", JsVal::Number(detail));
            rt.set_prop_raw(oid, "defaultPrevented", JsVal::Bool(false));
            rt.set_prop_raw(oid, "_stopped", JsVal::Bool(false));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ev, "preventDefault", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            let cancelable = rt
                .get_prop(&this, "cancelable")
                .map(|v| v.to_bool())
                .unwrap_or(true);
            if cancelable {
                rt.set_prop_raw(oid, "defaultPrevented", JsVal::Bool(true));
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ev, "stopPropagation", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "_stopped", JsVal::Bool(true));
        }
        Ok(JsVal::Undefined)
    });
    JsVal::Object(ev)
}

fn invoke_listener_callback(
    rt: &mut JsRuntime,
    cb: ObjId,
    this_val: JsVal,
    ev_val: &JsVal,
) {
    let call_res = if matches!(rt.heap[cb.0].kind, ObjectKind::Function(_)) {
        rt.call_function(cb, this_val, std::slice::from_ref(ev_val))
    } else if let Ok(JsVal::Object(he_fn)) = rt.get_prop(&JsVal::Object(cb), "handleEvent")
        && matches!(rt.heap[he_fn.0].kind, ObjectKind::Function(_))
    {
        rt.call_function(he_fn, JsVal::Object(cb), std::slice::from_ref(ev_val))
    } else {
        Ok(JsVal::Undefined)
    };
    if let Err(err) = call_res {
        let msg = rt.format_console_val(&err, 0);
        rt.console.push(ConsoleEntry {
            level: LogLevel::Error,
            text: format!("Event Error: {msg}"),
        });
    }
}

fn dispatch_existing_event(rt: &mut JsRuntime, target: Option<NodeId>, ev_obj: ObjId) -> bool {
    rt.set_prop_raw(ev_obj, "_stopped", JsVal::Bool(false));
    rt.set_prop_raw(ev_obj, "_imm_stopped", JsVal::Bool(false));
    let ev_val = JsVal::Object(ev_obj);
    let event_type = rt
        .get_prop(&ev_val, "type")
        .map(|v| rt.val_to_string(&v))
        .unwrap_or_default();
    let bubbles = rt
        .get_prop(&ev_val, "bubbles")
        .map(|v| v.to_bool())
        .unwrap_or(false);
    let target_js = match target {
        Some(nid) => wrap_dom_node(rt, nid),
        None => JsVal::Object(rt.global_obj),
    };
    rt.set_prop_raw(ev_obj, "target", target_js.clone());
    rt.set_prop_raw(ev_obj, "srcElement", target_js);

    // Build real `event.composedPath()` array (`[target, ...ancestors, window]`)
    let mut path_vals = Vec::new();
    if let Some(sn) = target {
        path_vals.push(wrap_dom_node(rt, sn));
        for anc in rt.doc.ancestors(sn) {
            path_vals.push(wrap_dom_node(rt, anc));
        }
    }
    path_vals.push(JsVal::Object(rt.global_obj));
    let path_arr = rt.alloc_array(path_vals);
    rt.set_prop_raw(ev_obj, "__path__", JsVal::Object(path_arr));
    rt.set_native_method(ev_obj, "composedPath", |rt, this, _| {
        if let Ok(JsVal::Object(pa)) = rt.get_prop(&this, "__path__")
            && let ObjectKind::Array(items) = rt.heap[pa.0].kind.clone()
        {
            return Ok(JsVal::Object(rt.alloc_array(items)));
        }
        Ok(JsVal::Object(rt.alloc_array(Vec::new())))
    });
    rt.set_native_method(ev_obj, "stopImmediatePropagation", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "_stopped", JsVal::Bool(true));
            rt.set_prop_raw(oid, "_imm_stopped", JsVal::Bool(true));
        }
        Ok(JsVal::Undefined)
    });

    let invoke_listeners = |rt: &mut JsRuntime, nid: NodeId, want_capture: Option<bool>| {
        let cur_js = wrap_dom_node(rt, nid);
        rt.set_prop_raw(ev_obj, "currentTarget", cur_js.clone());
        // Inline `on<type>` HTML attribute & JS property (`el.onclick = fn`) run during AT_TARGET or BUBBLE
        if want_capture != Some(true) {
            let inline_attr = format!("on{event_type}");
            if let Some(code) = rt.doc.get_attribute(nid, &inline_attr) {
                let wrapped = format!("(function(event) {{ {code} }})");
                if let Ok(fn_val) = rt.eval_script(&wrapped)
                    && let JsVal::Object(fn_id) = fn_val
                {
                    let _ = rt.call_function(fn_id, cur_js.clone(), &[ev_val.clone()]);
                }
            }
            if let JsVal::Object(cur_oid) = cur_js
                && let Some(slot) = rt.heap[cur_oid.0].props.get(&inline_attr)
                && let JsVal::Object(prop_fn) = slot.value
                && matches!(rt.heap[prop_fn.0].kind, ObjectKind::Function(_))
            {
                if let Err(err) = rt.call_function(prop_fn, cur_js.clone(), &[ev_val.clone()]) {
                    let msg = rt.format_console_val(&err, 0);
                    rt.console.push(ConsoleEntry {
                        level: LogLevel::Error,
                        text: format!("Event Error: {msg}"),
                    });
                }
            }
        }
        let cbs = if nid == rt.doc.root() {
            rt.doc_listeners
                .get(&event_type)
                .cloned()
                .unwrap_or_default()
        } else {
            rt.node_listeners
                .get(&(nid, event_type.clone()))
                .cloned()
                .unwrap_or_default()
        };
        for (cb, is_cap) in cbs {
            if rt
                .get_prop(&ev_val, "_imm_stopped")
                .map(|v| v.to_bool())
                .unwrap_or(false)
            {
                break;
            }
            if let Some(want) = want_capture
                && is_cap != want
            {
                continue;
            }
            invoke_listener_callback(rt, cb, cur_js.clone(), &ev_val);
        }
    };

    if let Some(start_node) = target {
        let ancestors = rt.doc.ancestors(start_node); // [parent, ..., doc]

        // Phase 1: CAPTURING_PHASE (1) — top-down from root to parent
        rt.set_prop_raw(ev_obj, "eventPhase", JsVal::Number(1.0));
        // Window capture listeners
        let win_val = JsVal::Object(rt.global_obj);
        if let Some(wcbs) = rt.win_listeners.get(&event_type).cloned() {
            rt.set_prop_raw(ev_obj, "currentTarget", win_val.clone());
            for (cb, is_cap) in wcbs {
                if is_cap {
                    invoke_listener_callback(rt, cb, win_val.clone(), &ev_val);
                }
            }
        }
        for &anc in ancestors.iter().rev() {
            if rt
                .get_prop(&ev_val, "_stopped")
                .map(|v| v.to_bool())
                .unwrap_or(false)
            {
                break;
            }
            invoke_listeners(rt, anc, Some(true));
        }

        // Phase 2: AT_TARGET (2)
        if !rt
            .get_prop(&ev_val, "_stopped")
            .map(|v| v.to_bool())
            .unwrap_or(false)
        {
            rt.set_prop_raw(ev_obj, "eventPhase", JsVal::Number(2.0));
            invoke_listeners(rt, start_node, None);
        }

        // Phase 3: BUBBLING_PHASE (3) — bottom-up from parent to document
        if bubbles {
            rt.set_prop_raw(ev_obj, "eventPhase", JsVal::Number(3.0));
            for &anc in &ancestors {
                if rt
                    .get_prop(&ev_val, "_stopped")
                    .map(|v| v.to_bool())
                    .unwrap_or(false)
                {
                    break;
                }
                invoke_listeners(rt, anc, Some(false));
            }
        }
    }

    // Window bubble / target listeners (plus `<body onload>` on window load)
    let stopped = rt
        .get_prop(&ev_val, "_stopped")
        .map(|v| v.to_bool())
        .unwrap_or(false);
    if !stopped && (target.is_none() || bubbles) {
        if target.is_none()
            && event_type == "load"
            && let Some(body_id) = rt.doc.body()
            && let Some(code) = rt.doc.get_attribute(body_id, "onload")
        {
            let wrapped = format!("(function(event) {{ {code} }})");
            if let Ok(fn_val) = rt.eval_script(&wrapped)
                && let JsVal::Object(fn_id) = fn_val
            {
                let win_val = JsVal::Object(rt.global_obj);
                if let Err(err) = rt.call_function(fn_id, win_val, &[ev_val.clone()]) {
                    let msg = rt.format_console_val(&err, 0);
                    rt.console.push(ConsoleEntry {
                        level: LogLevel::Error,
                        text: format!("onload Error: {msg}"),
                    });
                }
            }
        }
        let win_val = JsVal::Object(rt.global_obj);
        rt.set_prop_raw(ev_obj, "currentTarget", win_val.clone());
        rt.set_prop_raw(
            ev_obj,
            "eventPhase",
            JsVal::Number(if target.is_none() { 2.0 } else { 3.0 }),
        );
        if let Some(cbs) = rt.win_listeners.get(&event_type).cloned() {
            for (cb, is_cap) in cbs {
                if target.is_none() || !is_cap {
                    invoke_listener_callback(rt, cb, win_val.clone(), &ev_val);
                }
            }
        }
    }

    rt.drain_microtasks();
    rt.get_prop(&ev_val, "defaultPrevented")
        .map(|v| v.to_bool())
        .unwrap_or(false)
}

pub fn dispatch_dom_event(
    rt: &mut JsRuntime,
    target: Option<NodeId>,
    init: DomEventInit,
) -> bool {
    rt.step_budget = 30_000_000;
    let ev_proto = rt
        .get_prop(&JsVal::Object(rt.global_obj), "Event")
        .ok()
        .and_then(|c| rt.get_prop(&c, "prototype").ok())
        .and_then(|v| match v {
            JsVal::Object(id) => Some(id),
            _ => None,
        });
    let ev_obj = rt.alloc_obj(ev_proto.or(Some(rt.object_proto)), ObjectKind::Ordinary);
    rt.set_prop_raw(ev_obj, "type", JsVal::str(&init.event_type));
    rt.set_prop_raw(ev_obj, "bubbles", JsVal::Bool(init.bubbles));
    rt.set_prop_raw(ev_obj, "cancelable", JsVal::Bool(init.cancelable));
    rt.set_prop_raw(ev_obj, "composed", JsVal::Bool(true));
    rt.set_prop_raw(ev_obj, "isTrusted", JsVal::Bool(true));
    rt.set_prop_raw(ev_obj, "timeStamp", JsVal::Number(rt.now_ms()));
    rt.set_prop_raw(ev_obj, "eventPhase", JsVal::Number(0.0));
    rt.set_prop_raw(ev_obj, "CAPTURING_PHASE", JsVal::Number(1.0));
    rt.set_prop_raw(ev_obj, "AT_TARGET", JsVal::Number(2.0));
    rt.set_prop_raw(ev_obj, "BUBBLING_PHASE", JsVal::Number(3.0));
    rt.set_prop_raw(ev_obj, "clientX", JsVal::Number(init.client_x as f64));
    rt.set_prop_raw(ev_obj, "clientY", JsVal::Number(init.client_y as f64));
    rt.set_prop_raw(ev_obj, "pageX", JsVal::Number((init.client_x + rt.scroll_pos.0) as f64));
    rt.set_prop_raw(ev_obj, "pageY", JsVal::Number((init.client_y + rt.scroll_pos.1) as f64));
    rt.set_prop_raw(ev_obj, "screenX", JsVal::Number(init.client_x as f64));
    rt.set_prop_raw(ev_obj, "screenY", JsVal::Number(init.client_y as f64));
    rt.set_prop_raw(ev_obj, "offsetX", JsVal::Number(init.offset_x as f64));
    rt.set_prop_raw(ev_obj, "offsetY", JsVal::Number(init.offset_y as f64));
    rt.set_prop_raw(ev_obj, "button", JsVal::Number(init.button as f64));
    rt.set_prop_raw(ev_obj, "buttons", JsVal::Number(init.buttons as f64));
    rt.set_prop_raw(ev_obj, "detail", JsVal::Number(1.0));
    rt.set_prop_raw(ev_obj, "pointerId", JsVal::Number(1.0));
    rt.set_prop_raw(ev_obj, "pointerType", JsVal::str("mouse"));
    rt.set_prop_raw(ev_obj, "isPrimary", JsVal::Bool(true));
    rt.set_prop_raw(ev_obj, "deltaY", JsVal::Number(init.delta_y as f64));
    rt.set_prop_raw(ev_obj, "key", JsVal::str(&init.key));
    rt.set_prop_raw(ev_obj, "code", JsVal::str(&init.code));
    rt.set_prop_raw(ev_obj, "keyCode", JsVal::Number(init.key_code as f64));
    rt.set_prop_raw(ev_obj, "which", JsVal::Number(if init.key_code > 0 { init.key_code as f64 } else { (init.button + 1) as f64 }));
    rt.set_prop_raw(ev_obj, "ctrlKey", JsVal::Bool(init.ctrl_key));
    rt.set_prop_raw(ev_obj, "shiftKey", JsVal::Bool(init.shift_key));
    rt.set_prop_raw(ev_obj, "altKey", JsVal::Bool(init.alt_key));
    rt.set_prop_raw(ev_obj, "metaKey", JsVal::Bool(false));
    rt.set_prop_raw(ev_obj, "defaultPrevented", JsVal::Bool(false));
    rt.set_prop_raw(ev_obj, "_stopped", JsVal::Bool(false));
    rt.set_prop_raw(ev_obj, "_imm_stopped", JsVal::Bool(false));

    rt.set_native_method(ev_obj, "preventDefault", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "defaultPrevented", JsVal::Bool(true));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ev_obj, "stopPropagation", |rt, this, _| {
        if let JsVal::Object(oid) = this {
            rt.set_prop_raw(oid, "_stopped", JsVal::Bool(true));
        }
        Ok(JsVal::Undefined)
    });

    dispatch_existing_event(rt, target, ev_obj)
}

// ============================================================================
// 4. HTML5 `<canvas>` 2D Rendering Context Bindings
// ============================================================================

fn canvas_dimensions(rt: &JsRuntime, nid: NodeId) -> (u32, u32) {
    if let Some(s) = rt.doc.canvas_surfaces.get(&nid) {
        return (s.width, s.height);
    }
    let w = rt
        .doc
        .get_attribute(nid, "width")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(300);
    let h = rt
        .doc
        .get_attribute(nid, "height")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(150);
    (w.clamp(1, 4096), h.clamp(1, 4096))
}

fn sync_canvas2d_to_dom(rt: &mut JsRuntime, nid: NodeId) {
    if let Some(c2d) = rt.canvas2d_map.get(&nid) {
        let surf = rt
            .doc
            .canvas_surfaces
            .entry(nid)
            .or_insert_with(|| CanvasSurface::new(c2d.surface.width, c2d.surface.height));
        surf.width = c2d.surface.width;
        surf.height = c2d.surface.height;
        surf.rgba.clear();
        surf.rgba.extend_from_slice(&c2d.surface.data);
    }
}

fn unwrap_c2d(rt: &JsRuntime, this: &JsVal) -> Option<NodeId> {
    if let JsVal::Object(oid) = this
        && let ObjectKind::Canvas2D(nid) = rt.heap[oid.0].kind
    {
        Some(nid)
    } else {
        None
    }
}

pub fn get_canvas2d_prop(rt: &JsRuntime, nid: NodeId, key: &str) -> Option<JsVal> {
    let c2d = rt.canvas2d_map.get(&nid)?;
    match key {
        "lineWidth" => Some(JsVal::Number(c2d.state.line_width as f64)),
        "globalAlpha" => Some(JsVal::Number(c2d.state.global_alpha as f64)),
        "textAlign" => Some(JsVal::str(&c2d.state.text_align)),
        "font" => Some(JsVal::str(format!(
            "{}px {}",
            c2d.state.font_size, c2d.state.font_family
        ))),
        _ => None,
    }
}

pub fn set_canvas2d_prop(rt: &mut JsRuntime, nid: NodeId, key: &str, val: &JsVal) -> bool {
    match key {
        "fillStyle" | "strokeStyle" => {
            let paint = if let JsVal::Object(oid) = val
                && let ObjectKind::CanvasGradient(grad) = rt.heap[oid.0].kind.clone()
            {
                grad
            } else {
                let s = rt.val_to_string(val);
                let c = parse_color(&s, CssColor::BLACK).unwrap_or(CssColor::BLACK);
                PaintStyle::Solid(c.to_rgba_array())
            };
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                if key == "fillStyle" {
                    c2d.state.fill_style = paint;
                } else {
                    c2d.state.stroke_style = paint;
                }
            }
            true
        }
        "lineWidth" => {
            let w = val.to_number() as f32;
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.state.line_width = w.max(0.1);
            }
            true
        }
        "globalAlpha" => {
            let a = (val.to_number() as f32).clamp(0.0, 1.0);
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.state.global_alpha = a;
            }
            true
        }
        "font" => {
            let s = rt.val_to_string(val);
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.set_font(&s);
            }
            true
        }
        "textAlign" => {
            let s = rt.val_to_string(val);
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.state.text_align = s;
            }
            true
        }
        "lineCap" | "lineJoin" | "textBaseline" | "shadowColor" | "shadowBlur" => true,
        _ => false,
    }
}

fn install_canvas2d_prototype(rt: &mut JsRuntime) {
    let cp = rt.canvas2d_proto;
    rt.set_native_method(cp, "save", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.save();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "restore", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.restore();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "translate", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.translate(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "scale", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.scale(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "rotate", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.rotate(f_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "setTransform", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            if a.is_empty() {
                c.reset_transform();
            } else {
                c.set_transform(
                    f_arg(a, 0),
                    f_arg(a, 1),
                    f_arg(a, 2),
                    f_arg(a, 3),
                    f_arg(a, 4),
                    f_arg(a, 5),
                );
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "resetTransform", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.reset_transform();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "clearRect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.clear_rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "fillRect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.fill_rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "strokeRect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.stroke_rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "beginPath", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.begin_path();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "closePath", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.close_path();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "moveTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.move_to(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "lineTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.line_to(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "rect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "quadraticCurveTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.quadratic_curve_to(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "bezierCurveTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.bezier_curve_to(
                f_arg(a, 0),
                f_arg(a, 1),
                f_arg(a, 2),
                f_arg(a, 3),
                f_arg(a, 4),
                f_arg(a, 5),
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "arc", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            let ccw = a.get(5).map(JsVal::to_bool).unwrap_or(false);
            c.arc(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), f_arg(a, 4), ccw);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "fill", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.fill();
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "stroke", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.stroke();
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "fillText", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            let txt = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let x = f_arg(a, 1);
            let y = f_arg(a, 2);
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.fill_text(&mut rt.fonts, &txt, x, y);
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "measureText", |rt, this, a| {
        let txt = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let w = if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get(&nid)
        {
            rt.fonts.measure_text(
                &txt,
                &c.state.font_family,
                c.state.font_size,
                c.state.font_weight,
                c.state.font_italic,
                0.0,
            )
        } else {
            0.0
        };
        let m = rt.alloc_plain_obj();
        rt.set_prop_raw(m, "width", JsVal::Number(w as f64));
        Ok(JsVal::Object(m))
    });
    rt.set_native_method(cp, "createLinearGradient", |rt, _, a| {
        let grad = PaintStyle::LinearGradient {
            x0: f_arg(a, 0),
            y0: f_arg(a, 1),
            x1: f_arg(a, 2),
            y1: f_arg(a, 3),
            stops: Vec::new(),
        };
        Ok(create_gradient_obj(rt, grad))
    });
    rt.set_native_method(cp, "createRadialGradient", |rt, _, a| {
        let grad = PaintStyle::RadialGradient {
            x0: f_arg(a, 0),
            y0: f_arg(a, 1),
            r0: f_arg(a, 2),
            x1: f_arg(a, 3),
            y1: f_arg(a, 4),
            r1: f_arg(a, 5),
            stops: Vec::new(),
        };
        Ok(create_gradient_obj(rt, grad))
    });
    rt.set_native_method(cp, "createImageData", |rt, _, a| {
        let w = a.first().map(JsVal::to_u32).unwrap_or(1).clamp(1, 4096);
        let h = a.get(1).map(JsVal::to_u32).unwrap_or(1).clamp(1, 4096);
        Ok(alloc_image_data_obj(rt, w, h, vec![0u8; (w as usize) * (h as usize) * 4]))
    });
    rt.set_native_method(cp, "getImageData", |rt, this, a| {
        let Some(nid) = unwrap_c2d(rt, &this) else {
            return Err(rt.throw_str("Invalid Canvas2D context"));
        };
        let sx = a.first().map(JsVal::to_i32).unwrap_or(0);
        let sy = a.get(1).map(JsVal::to_i32).unwrap_or(0);
        let sw = a.get(2).map(JsVal::to_u32).unwrap_or(1).clamp(1, 4096);
        let sh = a.get(3).map(JsVal::to_u32).unwrap_or(1).clamp(1, 4096);
        let data = rt
            .canvas2d_map
            .get(&nid)
            .map(|c| c.get_image_data(sx, sy, sw, sh))
            .unwrap_or_else(|| vec![0u8; (sw as usize) * (sh as usize) * 4]);
        Ok(alloc_image_data_obj(rt, sw, sh, data))
    });
    rt.set_native_method(cp, "putImageData", |rt, this, a| {
        let Some(nid) = unwrap_c2d(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let Some(img_data) = a.first().cloned() else {
            return Ok(JsVal::Undefined);
        };
        let dx = a.get(1).map(JsVal::to_i32).unwrap_or(0);
        let dy = a.get(2).map(JsVal::to_i32).unwrap_or(0);
        let w = rt.get_prop(&img_data, "width")?.to_u32();
        let h = rt.get_prop(&img_data, "height")?.to_u32();
        let arr_val = rt.get_prop(&img_data, "data")?;
        if let Some(bytes) = rt.extract_buffer_source(&arr_val) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.put_image_data(&bytes, w, h, dx, dy);
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
}

fn create_gradient_obj(rt: &mut JsRuntime, grad: PaintStyle) -> JsVal {
    let gid = rt.alloc_obj(Some(rt.object_proto), ObjectKind::CanvasGradient(grad));
    rt.set_native_method(gid, "addColorStop", |rt, this, a| {
        let offset = (f_arg(a, 0)).clamp(0.0, 1.0);
        let col_str = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        let col = parse_color(&col_str, CssColor::BLACK)
            .unwrap_or(CssColor::BLACK)
            .to_rgba_array();
        if let JsVal::Object(oid) = this
            && let ObjectKind::CanvasGradient(g) = &mut rt.heap[oid.0].kind
        {
            match g {
                PaintStyle::LinearGradient { stops, .. }
                | PaintStyle::RadialGradient { stops, .. } => {
                    stops.push((offset, col));
                    stops.sort_by(|x, y| x.0.total_cmp(&y.0));
                }
                _ => {}
            }
        }
        Ok(JsVal::Undefined)
    });
    JsVal::Object(gid)
}

fn alloc_image_data_obj(rt: &mut JsRuntime, w: u32, h: u32, bytes: Vec<u8>) -> JsVal {
    let len = bytes.len();
    let ta = rt.alloc_obj(
        Some(rt.typed_array_proto),
        ObjectKind::TypedArray {
            kind: TypedKind::Uint8Clamped,
            buffer: Rc::new(RefCell::new(bytes)),
            byte_offset: 0,
            length: len,
        },
    );
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(obj, "width", JsVal::Number(w as f64));
    rt.set_prop_raw(obj, "height", JsVal::Number(h as f64));
    rt.set_prop_raw(obj, "data", JsVal::Object(ta));
    JsVal::Object(obj)
}

// ============================================================================
// 5. WebGL 1.0 & WebGL 2.0 Programmable 3D Context Bindings
// ============================================================================

fn unwrap_gl(rt: &JsRuntime, this: &JsVal) -> Option<NodeId> {
    if let JsVal::Object(oid) = this
        && let ObjectKind::WebGL(nid) = rt.heap[oid.0].kind
    {
        Some(nid)
    } else {
        None
    }
}

fn unwrap_gl_res(rt: &JsRuntime, val: Option<&JsVal>) -> Option<u32> {
    if let Some(JsVal::Object(oid)) = val
        && let ObjectKind::WebGLResource { gl_id, .. } = rt.heap[oid.0].kind
    {
        Some(gl_id)
    } else {
        val.and_then(|v| {
            if matches!(v, JsVal::Number(_)) {
                Some(v.to_u32())
            } else {
                None
            }
        })
    }
}

fn wrap_gl_res(rt: &mut JsRuntime, kind: &'static str, gl_id: u32) -> JsVal {
    let oid = rt.alloc_obj(
        Some(rt.object_proto),
        ObjectKind::WebGLResource { kind, gl_id },
    );
    JsVal::Object(oid)
}

fn sync_webgl_to_dom(rt: &mut JsRuntime, nid: NodeId) {
    if let Some(gl) = rt.webgl_map.get(&nid) {
        let surf = rt
            .doc
            .canvas_surfaces
            .entry(nid)
            .or_insert_with(|| CanvasSurface::new(gl.width, gl.height));
        surf.width = gl.width;
        surf.height = gl.height;
        surf.rgba.clear();
        surf.rgba.extend_from_slice(&gl.color_buffer);
    }
}

pub fn get_webgl_prop(rt: &JsRuntime, nid: NodeId, key: &str) -> Option<JsVal> {
    let gl = rt.webgl_map.get(&nid)?;
    match key {
        "drawingBufferWidth" => Some(JsVal::Number(gl.width as f64)),
        "drawingBufferHeight" => Some(JsVal::Number(gl.height as f64)),
        _ => None,
    }
}

fn install_webgl_prototype(rt: &mut JsRuntime) {
    let gp = rt.webgl_proto;

    // Attach all standard WebGL GL_* constants onto prototype AND global constructors
    let gl_ctor = rt.alloc_plain_obj();
    rt.set_prop_raw(gl_ctor, "prototype", JsVal::Object(gp));
    for &(cname, cval) in ALL_WEBGL_CONSTANTS {
        rt.set_prop_raw(gp, cname, JsVal::Number(cval as f64));
        rt.set_prop_raw(gl_ctor, cname, JsVal::Number(cval as f64));
    }
    rt.set_global("WebGLRenderingContext", JsVal::Object(gl_ctor));
    rt.set_global("WebGL2RenderingContext", JsVal::Object(gl_ctor));

    rt.set_native_method(gp, "getContextAttributes", |rt, _, _| {
        let attrs = rt.alloc_plain_obj();
        rt.set_prop_raw(attrs, "alpha", JsVal::Bool(true));
        rt.set_prop_raw(attrs, "depth", JsVal::Bool(true));
        rt.set_prop_raw(attrs, "stencil", JsVal::Bool(false));
        rt.set_prop_raw(attrs, "antialias", JsVal::Bool(true));
        Ok(JsVal::Object(attrs))
    });
    rt.set_native_method(gp, "getExtension", |rt, this, a| {
        let name = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        match name.as_str() {
            "OES_element_index_uint" | "OES_standard_derivatives" | "OES_texture_float" => {
                Ok(JsVal::Object(rt.alloc_plain_obj()))
            }
            "OES_vertex_array_object" => {
                let ext = rt.alloc_plain_obj();
                rt.set_prop_raw(ext, "_gl", this);
                rt.set_native_method(ext, "createVertexArrayOES", |rt, t, _| {
                    let g = rt.get_prop(&t, "_gl")?;
                    let fn_v = rt.get_prop(&g, "createVertexArray")?;
                    if let JsVal::Object(fid) = fn_v {
                        rt.call_function(fid, g, &[])
                    } else {
                        Ok(JsVal::Null)
                    }
                });
                rt.set_native_method(ext, "bindVertexArrayOES", |rt, t, args| {
                    let g = rt.get_prop(&t, "_gl")?;
                    let fn_v = rt.get_prop(&g, "bindVertexArray")?;
                    if let JsVal::Object(fid) = fn_v {
                        rt.call_function(fid, g, args)
                    } else {
                        Ok(JsVal::Undefined)
                    }
                });
                Ok(JsVal::Object(ext))
            }
            _ => Ok(JsVal::Null),
        }
    });
    rt.set_native_method(gp, "getSupportedExtensions", |rt, _, _| {
        let exts = vec![
            JsVal::str("OES_element_index_uint"),
            JsVal::str("OES_vertex_array_object"),
            JsVal::str("OES_texture_float"),
        ];
        Ok(JsVal::Object(rt.alloc_array(exts)))
    });
    rt.set_native_method(gp, "getParameter", |rt, this, a| {
        let pname = u_arg(a, 0);
        match pname {
            ferrum_webgl::VENDOR => Ok(JsVal::str("Ferrum Browser Project")),
            ferrum_webgl::RENDERER => Ok(JsVal::str("Ferrum Pure-Rust x64 Programmable WebGL 2.0")),
            ferrum_webgl::VERSION => Ok(JsVal::str("WebGL 2.0 (Ferrum 0.1 x64)")),
            ferrum_webgl::SHADING_LANGUAGE_VERSION => Ok(JsVal::str("WebGL GLSL ES 3.00")),
            ferrum_webgl::MAX_TEXTURE_SIZE => Ok(JsVal::Number(4096.0)),
            ferrum_webgl::MAX_VERTEX_ATTRIBS => Ok(JsVal::Number(16.0)),
            ferrum_webgl::MAX_TEXTURE_IMAGE_UNITS => Ok(JsVal::Number(32.0)),
            ferrum_webgl::VIEWPORT => {
                let vp = unwrap_gl(rt, &this)
                    .and_then(|n| rt.webgl_map.get(&n))
                    .map(|g| g.viewport)
                    .unwrap_or([0, 0, 300, 150]);
                let arr = vec![
                    JsVal::Number(vp[0] as f64),
                    JsVal::Number(vp[1] as f64),
                    JsVal::Number(vp[2] as f64),
                    JsVal::Number(vp[3] as f64),
                ];
                Ok(JsVal::Object(rt.alloc_array(arr)))
            }
            _ => Ok(JsVal::Number(0.0)),
        }
    });
    rt.set_native_method(gp, "getError", |rt, this, _| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let err = gl.last_error;
            gl.last_error = 0;
            return Ok(JsVal::Number(err as f64));
        }
        Ok(JsVal::Number(0.0))
    });

    // State & Clear
    rt.set_native_method(gp, "viewport", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.viewport(i_arg(a, 0), i_arg(a, 1), i_arg(a, 2), i_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "scissor", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.scissor(i_arg(a, 0), i_arg(a, 1), i_arg(a, 2), i_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "clearColor", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.clear_color(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "clearDepth", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.clear_depth(f_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "clearStencil", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "clear", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.clear(u_arg(a, 0));
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "enable", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.enable(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "disable", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.disable(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "depthFunc", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.depth_func = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "depthMask", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.depth_mask = a.first().map(JsVal::to_bool).unwrap_or(true);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "cullFace", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.cull_mode = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "frontFace", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.front_face = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "blendFunc", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let s = u_arg(a, 0);
            let d = u_arg(a, 1);
            gl.blend_src_rgb = s;
            gl.blend_dst_rgb = d;
            gl.blend_src_a = s;
            gl.blend_dst_a = d;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "blendFuncSeparate", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.blend_src_rgb = u_arg(a, 0);
            gl.blend_dst_rgb = u_arg(a, 1);
            gl.blend_src_a = u_arg(a, 2);
            gl.blend_dst_a = u_arg(a, 3);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "blendEquation", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.blend_eq = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "colorMask", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.color_mask = [
                a.first().map(JsVal::to_bool).unwrap_or(true),
                a.get(1).map(JsVal::to_bool).unwrap_or(true),
                a.get(2).map(JsVal::to_bool).unwrap_or(true),
                a.get(3).map(JsVal::to_bool).unwrap_or(true),
            ];
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "pixelStorei", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            match u_arg(a, 0) {
                ferrum_webgl::UNPACK_FLIP_Y_WEBGL => {
                    gl.unpack_flip_y = a.get(1).map(JsVal::to_bool).unwrap_or(false);
                }
                ferrum_webgl::UNPACK_PREMULTIPLY_ALPHA_WEBGL => {
                    gl.unpack_premultiply_alpha = a.get(1).map(JsVal::to_bool).unwrap_or(false);
                }
                _ => {}
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "flush", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "finish", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "lineWidth", |_, _, _| Ok(JsVal::Undefined));

    // Buffers & VAOs
    rt.set_native_method(gp, "createBuffer", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let id = rt.webgl_map.get_mut(&nid).unwrap().create_buffer();
        Ok(wrap_gl_res(rt, "WebGLBuffer", id))
    });
    rt.set_native_method(gp, "deleteBuffer", |rt, this, a| {
        if let (Some(nid), Some(bid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.delete_buffer(bid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bindBuffer", |rt, this, a| {
        let target = u_arg(a, 0);
        let bid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_buffer(target, bid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bufferData", |rt, this, a| {
        let target = u_arg(a, 0);
        let bytes = match a.get(1) {
            Some(JsVal::Number(size)) => vec![0u8; (*size as usize).min(64 * 1024 * 1024)],
            Some(src) => rt.extract_buffer_source(src).unwrap_or_default(),
            None => Vec::new(),
        };
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.buffer_data(target, &bytes);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bufferSubData", |rt, this, a| {
        let target = u_arg(a, 0);
        let offset = u_arg(a, 1) as usize;
        let bytes = a
            .get(2)
            .and_then(|v| rt.extract_buffer_source(v))
            .unwrap_or_default();
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.buffer_sub_data(target, offset, &bytes);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "createVertexArray", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let id = rt.webgl_map.get_mut(&nid).unwrap().create_vertex_array();
        Ok(wrap_gl_res(rt, "WebGLVertexArrayObject", id))
    });
    rt.set_native_method(gp, "bindVertexArray", |rt, this, a| {
        let vid = unwrap_gl_res(rt, a.first());
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_vertex_array(vid);
        }
        Ok(JsVal::Undefined)
    });

    // Shaders & Programs
    rt.set_native_method(gp, "createShader", |rt, this, a| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let stype = u_arg(a, 0);
        match rt.webgl_map.get_mut(&nid).unwrap().create_shader(stype) {
            Some(id) => Ok(wrap_gl_res(rt, "WebGLShader", id)),
            None => Ok(JsVal::Null),
        }
    });
    rt.set_native_method(gp, "shaderSource", |rt, this, a| {
        let src = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.shader_source(sid, &src);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "compileShader", |rt, this, a| {
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let _ = gl.compile_shader(sid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "getShaderParameter", |rt, this, a| {
        let pname = u_arg(a, 1);
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(sh) = rt.webgl_map.get(&nid).and_then(|g| g.shaders.get(&sid))
            && pname == ferrum_webgl::COMPILE_STATUS
        {
            return Ok(JsVal::Bool(sh.compiled.is_some()));
        }
        Ok(JsVal::Bool(true))
    });
    rt.set_native_method(gp, "getShaderInfoLog", |rt, this, a| {
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(sh) = rt.webgl_map.get(&nid).and_then(|g| g.shaders.get(&sid))
        {
            return Ok(JsVal::str(&sh.info_log));
        }
        Ok(JsVal::str(""))
    });
    rt.set_native_method(gp, "deleteShader", |_, _, _| Ok(JsVal::Undefined));

    rt.set_native_method(gp, "createProgram", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let pid = rt.webgl_map.get_mut(&nid).unwrap().create_program();
        Ok(wrap_gl_res(rt, "WebGLProgram", pid))
    });
    rt.set_native_method(gp, "attachShader", |rt, this, a| {
        if let (Some(nid), Some(pid), Some(sid)) = (
            unwrap_gl(rt, &this),
            unwrap_gl_res(rt, a.first()),
            unwrap_gl_res(rt, a.get(1)),
        ) && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.attach_shader(pid, sid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bindAttribLocation", |rt, this, a| {
        let idx = u_arg(a, 1);
        let name = a.get(2).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_attrib_location(pid, idx, &name);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "linkProgram", |rt, this, a| {
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let _ = gl.link_program(pid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "validateProgram", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "deleteProgram", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "getProgramParameter", |rt, this, a| {
        let pname = u_arg(a, 1);
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(p) = rt.webgl_map.get(&nid).and_then(|g| g.programs.get(&pid))
        {
            match pname {
                ferrum_webgl::LINK_STATUS | ferrum_webgl::VALIDATE_STATUS => {
                    return Ok(JsVal::Bool(p.linked));
                }
                ferrum_webgl::ACTIVE_UNIFORMS => {
                    return Ok(JsVal::Number(p.uniforms.len() as f64));
                }
                ferrum_webgl::ACTIVE_ATTRIBUTES => {
                    return Ok(JsVal::Number(p.attrib_locations.len() as f64));
                }
                _ => {}
            }
        }
        Ok(JsVal::Bool(true))
    });
    rt.set_native_method(gp, "getProgramInfoLog", |rt, this, a| {
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(p) = rt.webgl_map.get(&nid).and_then(|g| g.programs.get(&pid))
        {
            return Ok(JsVal::str(&p.info_log));
        }
        Ok(JsVal::str(""))
    });
    rt.set_native_method(gp, "useProgram", |rt, this, a| {
        let pid = unwrap_gl_res(rt, a.first());
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.use_program(pid);
        }
        Ok(JsVal::Undefined)
    });

    // Vertex Attributes
    rt.set_native_method(gp, "getAttribLocation", |rt, this, a| {
        let name = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get(&nid)
        {
            return Ok(JsVal::Number(gl.get_attrib_location(pid, &name) as f64));
        }
        Ok(JsVal::Number(-1.0))
    });
    rt.set_native_method(gp, "enableVertexAttribArray", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.enable_vertex_attrib_array(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "disableVertexAttribArray", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.disable_vertex_attrib_array(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttribPointer", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.vertex_attrib_pointer(
                u_arg(a, 0),
                i_arg(a, 1),
                u_arg(a, 2),
                a.get(3).map(JsVal::to_bool).unwrap_or(false),
                i_arg(a, 4),
                u_arg(a, 5) as usize,
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttribDivisor", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.vertex_attrib_divisor(u_arg(a, 0), u_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttrib3f", |rt, this, a| {
        let loc = u_arg(a, 0) as usize;
        if loc < 16
            && let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.generic_attribs[loc] = [f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), 1.0];
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttrib4f", |rt, this, a| {
        let loc = u_arg(a, 0) as usize;
        if loc < 16
            && let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.generic_attribs[loc] = [f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), f_arg(a, 4)];
        }
        Ok(JsVal::Undefined)
    });

    // Uniforms
    rt.set_native_method(gp, "getUniformLocation", |rt, this, a| {
        let name = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get(&nid)
            && let Some(loc) = gl.get_uniform_location(pid, &name)
        {
            return Ok(wrap_gl_res(rt, "WebGLUniformLocation", loc));
        }
        Ok(JsVal::Null)
    });
    rt.set_native_method(gp, "uniform1f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Float(f_arg(a, 1)));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform1i", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Int(i_arg(a, 1)));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform2f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec2([f_arg(a, 1), f_arg(a, 2)]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform3f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec3([f_arg(a, 1), f_arg(a, 2), f_arg(a, 3)]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform4f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(
                loc,
                GlslVal::Vec4([f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), f_arg(a, 4)]),
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform2fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(1));
        if v.len() >= 2
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec2([v[0], v[1]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform3fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(1));
        if v.len() >= 3
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec3([v[0], v[1], v[2]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform4fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(1));
        if v.len() >= 4
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec4([v[0], v[1], v[2], v[3]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniformMatrix2fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(2));
        if v.len() >= 4
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Mat2([v[0], v[1], v[2], v[3]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniformMatrix3fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(2));
        if v.len() >= 9
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let mut m = [0.0f32; 9];
            m.copy_from_slice(&v[..9]);
            gl.set_uniform(loc, GlslVal::Mat3(m));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniformMatrix4fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(2));
        if v.len() >= 16
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let mut m = [0.0f32; 16];
            m.copy_from_slice(&v[..16]);
            gl.set_uniform(loc, GlslVal::Mat4(m));
        }
        Ok(JsVal::Undefined)
    });

    // Textures & Framebuffers
    rt.set_native_method(gp, "createTexture", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let tid = rt.webgl_map.get_mut(&nid).unwrap().create_texture();
        Ok(wrap_gl_res(rt, "WebGLTexture", tid))
    });
    rt.set_native_method(gp, "deleteTexture", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "activeTexture", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.active_texture(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bindTexture", |rt, this, a| {
        let target = u_arg(a, 0);
        let tid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_texture(target, tid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "texParameteri", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.tex_parameteri(u_arg(a, 0), u_arg(a, 1), u_arg(a, 2));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "generateMipmap", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "texImage2D", |rt, this, a| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        if a.len() >= 8 {
            // `texImage2D(target, level, internalformat, width, height, border, format, type, pixels)`
            let w = u_arg(a, 3);
            let h = u_arg(a, 4);
            let fmt = u_arg(a, 6);
            let pix = a.get(8).and_then(|v| rt.extract_buffer_source(v));
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.tex_image_2d(w, h, fmt, pix.as_deref());
            }
        } else if a.len() == 6 {
            // `texImage2D(target, level, internalformat, format, type, imageOrCanvasOrImageData)`
            let fmt = u_arg(a, 3);
            let src = &a[5];
            let mut uploaded: Option<(u32, u32, Vec<u8>)> = None;
            if let Some(dom_id) = unwrap_dom_node(rt, src) {
                if let Some(surf) = rt.doc.canvas_surfaces.get(&dom_id) {
                    uploaded = Some((surf.width, surf.height, surf.rgba.clone()));
                } else if let Some(src_attr) = rt.doc.get_attribute(dom_id, "src")
                    && let Some(img) = rt.images.get(&src_attr)
                {
                    uploaded = Some((img.width, img.height, img.data.clone()));
                }
            } else {
                let w = rt.get_prop(src, "width").map(|v| v.to_u32()).unwrap_or(0);
                let h = rt.get_prop(src, "height").map(|v| v.to_u32()).unwrap_or(0);
                if let Ok(d) = rt.get_prop(src, "data")
                    && let Some(bytes) = rt.extract_buffer_source(&d)
                {
                    uploaded = Some((w, h, bytes));
                }
            }
            if let (Some((w, h, rgba)), Some(gl)) = (uploaded, rt.webgl_map.get_mut(&nid)) {
                gl.tex_image_2d(w, h, fmt, Some(&rgba));
            }
        }
        Ok(JsVal::Undefined)
    });

    rt.set_native_method(gp, "createFramebuffer", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let fid = rt.webgl_map.get_mut(&nid).unwrap().create_framebuffer();
        Ok(wrap_gl_res(rt, "WebGLFramebuffer", fid))
    });
    rt.set_native_method(gp, "bindFramebuffer", |rt, this, a| {
        let fid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_framebuffer(fid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "framebufferTexture2D", |rt, this, a| {
        let attachment = u_arg(a, 1);
        let tid = unwrap_gl_res(rt, a.get(3));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.framebuffer_texture_2d(attachment, tid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "createRenderbuffer", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let rbid = rt.webgl_map.get_mut(&nid).unwrap().create_renderbuffer();
        Ok(wrap_gl_res(rt, "WebGLRenderbuffer", rbid))
    });
    rt.set_native_method(gp, "bindRenderbuffer", |rt, this, a| {
        let rbid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_renderbuffer(rbid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "renderbufferStorage", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.renderbuffer_storage(u_arg(a, 2), u_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "framebufferRenderbuffer", |rt, this, a| {
        let attachment = u_arg(a, 1);
        let rbid = unwrap_gl_res(rt, a.get(3));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.framebuffer_renderbuffer(attachment, rbid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "checkFramebufferStatus", |_, _, _| {
        Ok(JsVal::Number(ferrum_webgl::FRAMEBUFFER_COMPLETE as f64))
    });

    // Draw Calls & Readback
    rt.set_native_method(gp, "drawArrays", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_arrays(u_arg(a, 0), u_arg(a, 1) as usize, u_arg(a, 2) as usize);
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "drawArraysInstanced", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_arrays_instanced(
                    u_arg(a, 0),
                    u_arg(a, 1) as usize,
                    u_arg(a, 2) as usize,
                    u_arg(a, 3) as usize,
                );
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "drawElements", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_elements(
                    u_arg(a, 0),
                    u_arg(a, 1) as usize,
                    u_arg(a, 2),
                    u_arg(a, 3) as usize,
                );
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "drawElementsInstanced", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_elements_instanced(
                    u_arg(a, 0),
                    u_arg(a, 1) as usize,
                    u_arg(a, 2),
                    u_arg(a, 3) as usize,
                    u_arg(a, 4) as usize,
                );
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "readPixels", |rt, this, a| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let x = i_arg(a, 0);
        let y = i_arg(a, 1);
        let w = u_arg(a, 2);
        let h = u_arg(a, 3);
        let Some(pixels) = rt.webgl_map.get(&nid).map(|g| g.read_pixels(x, y, w, h)) else {
            return Ok(JsVal::Undefined);
        };
        if let Some(JsVal::Object(dst_oid)) = a.get(6)
            && let ObjectKind::TypedArray {
                buffer,
                byte_offset,
                length,
                kind,
            } = &rt.heap[dst_oid.0].kind
        {
            let max_bytes = (length * kind.bytes_per_element()).min(pixels.len());
            let mut b = buffer.borrow_mut();
            if *byte_offset + max_bytes <= b.len() {
                b[*byte_offset..*byte_offset + max_bytes].copy_from_slice(&pixels[..max_bytes]);
            }
        }
        Ok(JsVal::Undefined)
    });
}

fn extract_float_vec(rt: &mut JsRuntime, val: Option<&JsVal>) -> Vec<f32> {
    let Some(v) = val else {
        return Vec::new();
    };
    if let JsVal::Object(oid) = v
        && let ObjectKind::TypedArray {
            kind,
            buffer,
            byte_offset,
            length,
        } = &rt.heap[oid.0].kind
    {
        let b = buffer.borrow();
        return (0..*length)
            .map(|i| kind.read_elem(&b, *byte_offset, i) as f32)
            .collect();
    }
    rt.iterable_to_vec(v)
        .unwrap_or_default()
        .into_iter()
        .map(|x| x.to_number() as f32)
        .collect()
}

// ============================================================================
// 6. `WebAssembly` Global JavaScript API
// ============================================================================

fn install_webassembly_namespace(rt: &mut JsRuntime) {
    let wasm_ns = rt.alloc_plain_obj();

    // `WebAssembly.validate(bufferSource)`
    rt.set_native_method(wasm_ns, "validate", |rt, _, args| {
        let ok = args
            .first()
            .and_then(|v| rt.extract_buffer_source(v))
            .map(|b| validate_wasm(&b))
            .unwrap_or(false);
        Ok(JsVal::Bool(ok))
    });

    // `new WebAssembly.Memory({ initial, maximum })`
    let mem_proto = rt.alloc_plain_obj();
    rt.set_native_method(mem_proto, "grow", |rt, this, args| {
        let delta = u_arg(args, 0);
        if let JsVal::Object(oid) = this
            && let ObjectKind::WasmMemory(mem) = &rt.heap[oid.0].kind
        {
            let res = mem.grow(delta);
            if res < 0 {
                return Err(rt.throw_str("RangeError: WebAssembly.Memory.grow failed"));
            }
            return Ok(JsVal::Number(res as f64));
        }
        Err(rt.throw_str("TypeError: WebAssembly.Memory.grow on non-Memory"))
    });
    let mem_ctor = rt.alloc_native_fn("Memory", |rt, _, args| {
        let desc = args.first().cloned().unwrap_or(JsVal::Undefined);
        let init = rt.get_prop(&desc, "initial")?.to_u32();
        let max_v = rt.get_prop(&desc, "maximum")?;
        let max = if max_v.is_nullish() {
            None
        } else {
            Some(max_v.to_u32())
        };
        let mem = WasmMemory::new(init, max).map_err(|e| rt.throw_str(e))?;
        let mp = mem_proto_lookup(rt);
        let obj = rt.alloc_obj(Some(mp), ObjectKind::WasmMemory(mem));
        Ok(JsVal::Object(obj))
    });
    rt.set_prop_raw(mem_ctor, "prototype", JsVal::Object(mem_proto));
    rt.set_prop_raw(wasm_ns, "Memory", JsVal::Object(mem_ctor));

    // `new WebAssembly.Global({ value, mutable }, initVal)`
    let glob_ctor = rt.alloc_native_fn("Global", |rt, _, args| {
        let desc = args.first().cloned().unwrap_or(JsVal::Undefined);
        let vtype_s = rt.get_prop(&desc, "value")?;
        let vtype_str = rt.val_to_string(&vtype_s);
        let mutable = rt.get_prop(&desc, "mutable")?.to_bool();
        let init_num = args.get(1).map(JsVal::to_number).unwrap_or(0.0);
        let (val_type, init_val) = match vtype_str.as_str() {
            "i64" => (ValType::I64, WasmVal::I64(init_num as i64)),
            "f32" => (ValType::F32, WasmVal::F32(init_num as f32)),
            "f64" => (ValType::F64, WasmVal::F64(init_num)),
            _ => (ValType::I32, WasmVal::I32(init_num as i32)),
        };
        let wg = WasmGlobal {
            ty: GlobalType { val_type, mutable },
            value: Rc::new(RefCell::new(init_val)),
        };
        Ok(JsVal::Object(
            rt.alloc_obj(Some(rt.object_proto), ObjectKind::WasmGlobal(wg)),
        ))
    });
    rt.set_prop_raw(wasm_ns, "Global", JsVal::Object(glob_ctor));

    // `new WebAssembly.Table({ initial, maximum, element })`
    let tbl_ctor = rt.alloc_native_fn("Table", |rt, _, args| {
        let desc = args.first().cloned().unwrap_or(JsVal::Undefined);
        let init = rt.get_prop(&desc, "initial")?.to_u32();
        let max_v = rt.get_prop(&desc, "maximum")?;
        let max = if max_v.is_nullish() {
            None
        } else {
            Some(max_v.to_u32())
        };
        let tbl = WasmTable::new(TableType {
            elem_type: ValType::FuncRef,
            limits: Limits { min: init, max },
        });
        Ok(JsVal::Object(
            rt.alloc_obj(Some(rt.object_proto), ObjectKind::WasmTable(tbl)),
        ))
    });
    rt.set_prop_raw(wasm_ns, "Table", JsVal::Object(tbl_ctor));

    // `new WebAssembly.Module(bufferSource)`
    let mod_ctor = rt.alloc_native_fn("Module", |rt, _, args| {
        let bytes = args
            .first()
            .and_then(|v| rt.extract_buffer_source(v))
            .ok_or_else(|| rt.throw_str("TypeError: WebAssembly.Module expects BufferSource"))?;
        let m = decode_module(&bytes).map_err(|e| rt.throw_str(format!("CompileError: {e}")))?;
        Ok(JsVal::Object(rt.alloc_obj(
            Some(rt.object_proto),
            ObjectKind::WasmModule(Rc::new(m)),
        )))
    });
    rt.set_prop_raw(wasm_ns, "Module", JsVal::Object(mod_ctor));

    // `new WebAssembly.Instance(module, importObject)`
    let inst_ctor = rt.alloc_native_fn("Instance", |rt, _, args| {
        let Some(JsVal::Object(mod_oid)) = args.first() else {
            return Err(rt.throw_str("TypeError: WebAssembly.Instance expects WebAssembly.Module"));
        };
        let ObjectKind::WasmModule(module_rc) = rt.heap[mod_oid.0].kind.clone() else {
            return Err(rt.throw_str("TypeError: First argument is not a WebAssembly.Module"));
        };
        instantiate_wasm_module_js(rt, module_rc, args.get(1))
    });
    rt.set_prop_raw(wasm_ns, "Instance", JsVal::Object(inst_ctor));

    // `WebAssembly.compile(bufferSource)` -> `Promise<Module>`
    rt.set_native_method(wasm_ns, "compile", |rt, _, args| {
        let Some(bytes) = args.first().and_then(|v| rt.extract_buffer_source(v)) else {
            let err = rt.throw_str("TypeError: WebAssembly.compile expects BufferSource");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        match decode_module(&bytes) {
            Ok(m) => {
                let m_obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::WasmModule(Rc::new(m)));
                let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Object(m_obj)));
                Ok(JsVal::Object(p))
            }
            Err(e) => {
                let err = rt.throw_str(format!("CompileError: {e}"));
                Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))))
            }
        }
    });

    // `WebAssembly.instantiate(bufferOrModule, importObject)` -> `Promise<{module, instance} | Instance>`
    rt.set_native_method(wasm_ns, "instantiate", |rt, _, args| {
        let first = args.first().cloned().unwrap_or(JsVal::Undefined);
        let import_opt = args.get(1);

        if let JsVal::Object(oid) = &first
            && let ObjectKind::WasmModule(mod_rc) = rt.heap[oid.0].kind.clone()
        {
            return match instantiate_wasm_module_js(rt, mod_rc, import_opt) {
                Ok(inst_val) => {
                    let p = rt.create_promise(PromiseState::Fulfilled(inst_val));
                    Ok(JsVal::Object(p))
                }
                Err(err) => Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err)))),
            };
        }

        let Some(bytes) = rt.extract_buffer_source(&first) else {
            let err = rt.throw_str("TypeError: WebAssembly.instantiate expects BufferSource or Module");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };

        match decode_module(&bytes) {
            Ok(m) => {
                let mod_rc = Rc::new(m);
                let mod_obj = rt.alloc_obj(
                    Some(rt.object_proto),
                    ObjectKind::WasmModule(Rc::clone(&mod_rc)),
                );
                match instantiate_wasm_module_js(rt, mod_rc, import_opt) {
                    Ok(inst_val) => {
                        let pair = rt.alloc_plain_obj();
                        rt.set_prop_raw(pair, "module", JsVal::Object(mod_obj));
                        rt.set_prop_raw(pair, "instance", inst_val);
                        let p = rt.create_promise(PromiseState::Fulfilled(JsVal::Object(pair)));
                        Ok(JsVal::Object(p))
                    }
                    Err(err) => Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err)))),
                }
            }
            Err(e) => {
                let err = rt.throw_str(format!("CompileError: {e}"));
                Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))))
            }
        }
    });

    // `WebAssembly.instantiateStreaming(responseOrPromise, importObject)`
    rt.set_native_method(wasm_ns, "instantiateStreaming", |rt, _, args| {
        rt.drain_microtasks();
        let mut resp = args.first().cloned().unwrap_or(JsVal::Undefined);
        if let JsVal::Object(pid) = &resp
            && let ObjectKind::Promise {
                state: PromiseState::Fulfilled(v),
                ..
            } = rt.heap[pid.0].kind.clone()
        {
            resp = v;
        }
        let ab = rt.get_prop(&resp, "_ab")?;
        let mut fwd_args = vec![ab];
        if let Some(imp) = args.get(1) {
            fwd_args.push(imp.clone());
        }
        let wasm_obj = rt.lookup_ident(rt.global_env, "WebAssembly")?;
        let inst_fn = rt.get_prop(&wasm_obj, "instantiate")?;
        if let JsVal::Object(fid) = inst_fn {
            rt.call_function(fid, wasm_obj, &fwd_args)
        } else {
            Ok(JsVal::Undefined)
        }
    });

    rt.set_global("WebAssembly", JsVal::Object(wasm_ns));
}

fn mem_proto_lookup(rt: &mut JsRuntime) -> ObjId {
    if let Ok(wasm) = rt.lookup_ident(rt.global_env, "WebAssembly")
        && let Ok(mem_c) = rt.get_prop(&wasm, "Memory")
        && let Ok(JsVal::Object(mp)) = rt.get_prop(&mem_c, "prototype")
    {
        mp
    } else {
        rt.object_proto
    }
}

fn instantiate_wasm_module_js(
    rt: &mut JsRuntime,
    module_rc: Rc<ferrum_wasm::WasmModule>,
    import_obj_opt: Option<&JsVal>,
) -> Result<JsVal, JsVal> {
    let mut imports = WasmImports::new();

    if let Some(imp_root) = import_obj_opt
        && !imp_root.is_nullish()
    {
        for imp_entry in &module_rc.imports {
            let mod_ns = rt.get_prop(imp_root, &imp_entry.module)?;
            if mod_ns.is_nullish() {
                continue;
            }
            let val = rt.get_prop(&mod_ns, &imp_entry.name)?;
            match (&imp_entry.kind, val) {
                (ferrum_wasm::ImportKind::Func(tidx), JsVal::Object(js_fn_id)) => {
                    let res_types = module_rc
                        .types
                        .get(*tidx as usize)
                        .map(|t| t.results.clone())
                        .unwrap_or_default();
                    imports.add_func(&imp_entry.module, &imp_entry.name, move |w_args, _| {
                        let ptr = ACTIVE_JS_RUNTIME.with(|c| c.get());
                        if ptr.is_null() {
                            return Err(String::from("No active JS runtime during Wasm host call"));
                        }
                        let host_rt = unsafe { &mut *ptr };
                        let js_args: Vec<JsVal> = w_args
                            .iter()
                            .map(|wv| JsVal::Number(wv.to_f64_lossy()))
                            .collect();
                        let ret = host_rt
                            .call_function(js_fn_id, JsVal::Undefined, &js_args)
                            .map_err(|e| host_rt.format_console_val(&e, 0))?;
                        let mut out = Vec::with_capacity(res_types.len());
                        if let Some(rty) = res_types.first() {
                            let n = ret.to_number();
                            out.push(match rty {
                                ValType::I32 => WasmVal::I32(n as i32),
                                ValType::I64 => WasmVal::I64(n as i64),
                                ValType::F32 => WasmVal::F32(n as f32),
                                _ => WasmVal::F64(n),
                            });
                        }
                        Ok(out)
                    });
                }
                (ferrum_wasm::ImportKind::Memory(_), JsVal::Object(oid)) => {
                    if let ObjectKind::WasmMemory(m) = rt.heap[oid.0].kind.clone() {
                        imports
                            .memories
                            .insert((imp_entry.module.clone(), imp_entry.name.clone()), m);
                    }
                }
                (ferrum_wasm::ImportKind::Table(_), JsVal::Object(oid)) => {
                    if let ObjectKind::WasmTable(t) = rt.heap[oid.0].kind.clone() {
                        imports
                            .tables
                            .insert((imp_entry.module.clone(), imp_entry.name.clone()), t);
                    }
                }
                (ferrum_wasm::ImportKind::Global(gt), JsVal::Object(oid)) => {
                    if let ObjectKind::WasmGlobal(g) = rt.heap[oid.0].kind.clone() {
                        imports
                            .globals
                            .insert((imp_entry.module.clone(), imp_entry.name.clone()), g);
                    }
                    let _ = gt;
                }
                (ferrum_wasm::ImportKind::Global(gt), prim) => {
                    let n = prim.to_number();
                    let wv = match gt.val_type {
                        ValType::I32 => WasmVal::I32(n as i32),
                        ValType::I64 => WasmVal::I64(n as i64),
                        ValType::F32 => WasmVal::F32(n as f32),
                        _ => WasmVal::F64(n),
                    };
                    imports.globals.insert(
                        (imp_entry.module.clone(), imp_entry.name.clone()),
                        WasmGlobal {
                            ty: *gt,
                            value: Rc::new(RefCell::new(wv)),
                        },
                    );
                }
                _ => {}
            }
        }
    }

    let wasm_inst = {
        let _guard = crate::vm::ActiveRuntimeGuard::enter(rt);
        WasmInstance::instantiate(module_rc, imports)
            .map_err(|e| rt.throw_str(format!("LinkError: {e}")))?
    };

    let export_entries: Vec<(String, ExportValue)> = wasm_inst
        .exports
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let inst_rc = Rc::new(RefCell::new(wasm_inst));
    let exports_obj = rt.alloc_plain_obj();
    let mp = mem_proto_lookup(rt);

    for (ename, eval) in export_entries {
        let js_export = match eval {
            ExportValue::Func(_) => {
                let fn_id = rt.alloc_obj(
                    Some(rt.function_proto),
                    ObjectKind::Function(JsFunction::WasmExport {
                        instance: Rc::clone(&inst_rc),
                        export_name: ename.clone(),
                    }),
                );
                JsVal::Object(fn_id)
            }
            ExportValue::Memory(mem) => {
                JsVal::Object(rt.alloc_obj(Some(mp), ObjectKind::WasmMemory(mem)))
            }
            ExportValue::Global(gl) => {
                JsVal::Object(rt.alloc_obj(Some(rt.object_proto), ObjectKind::WasmGlobal(gl)))
            }
            ExportValue::Table(tbl) => {
                JsVal::Object(rt.alloc_obj(Some(rt.object_proto), ObjectKind::WasmTable(tbl)))
            }
        };
        rt.set_prop_raw(exports_obj, &ename, js_export);
    }

    let inst_obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::WasmInstance(inst_rc));
    rt.set_prop_raw(inst_obj, "exports", JsVal::Object(exports_obj));
    Ok(JsVal::Object(inst_obj))
}

#[inline]
fn f_arg(a: &[JsVal], idx: usize) -> f32 {
    a.get(idx).map(JsVal::to_number).unwrap_or(0.0) as f32
}

#[inline]
fn i_arg(a: &[JsVal], idx: usize) -> i32 {
    a.get(idx).map(JsVal::to_i32).unwrap_or(0)
}

#[inline]
fn u_arg(a: &[JsVal], idx: usize) -> u32 {
    a.get(idx).map(JsVal::to_u32).unwrap_or(0)
}

fn camel_to_kebab(s: &str) -> String {
    if s == "cssFloat" {
        return String::from("float");
    }
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn kebab_to_camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut upper_next = false;
    for ch in s.chars() {
        if ch == '-' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}
