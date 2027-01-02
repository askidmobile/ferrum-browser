//! Native JavaScript errors and DOM exceptions. Creating an internal error
//! must not execute a page-provided constructor or getter.
use crate::{
    JsRuntime, JsVal, ObjId,
    events::prototype,
    value::{DomError, ErrorData, JsFunction, JsString, NativeFn, ObjectKind},
};

const NAMES: [&str; 12] = [
    "Error",
    "TypeError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "URIError",
    "EvalError",
    "AggregateError",
    "CompileError",
    "LinkError",
    "RuntimeError",
    "SuppressedError",
];
const DOM_NAMES: [&str; 26] = [
    "",
    "IndexSizeError",
    "DOMStringSizeError",
    "HierarchyRequestError",
    "WrongDocumentError",
    "InvalidCharacterError",
    "NoDataAllowedError",
    "NoModificationAllowedError",
    "NotFoundError",
    "NotSupportedError",
    "InUseAttributeError",
    "InvalidStateError",
    "SyntaxError",
    "InvalidModificationError",
    "NamespaceError",
    "InvalidAccessError",
    "ValidationError",
    "TypeMismatchError",
    "SecurityError",
    "NetworkError",
    "AbortError",
    "URLMismatchError",
    "QuotaExceededError",
    "TimeoutError",
    "InvalidNodeTypeError",
    "DataCloneError",
];

pub(crate) fn intrinsic(rt: &JsRuntime, name: &str) -> Option<ObjId> {
    NAMES
        .iter()
        .position(|&key| key == name)
        .map(|i| rt.error_prototypes[i])
        .filter(|id| id.0 != 0)
}
pub(crate) fn aggregate(rt: &mut JsRuntime, errors: ObjId) -> JsVal {
    let id = object(rt, "AggregateError");
    rt.set_hidden(id, "errors", JsVal::Object(errors));
    JsVal::Object(id)
}
pub(crate) fn suppressed(rt: &mut JsRuntime, error: JsVal, suppressed: JsVal) -> JsVal {
    let id = object(rt, "SuppressedError");
    rt.set_hidden(id, "error", error);
    rt.set_hidden(id, "suppressed", suppressed);
    JsVal::Object(id)
}

fn push_sanitized(out: &mut String, text: &str, max_chars: usize) {
    out.extend(
        text.chars()
            .take(max_chars)
            .map(|c| if c.is_control() { ' ' } else { c }),
    );
}

fn is_error_ctor_or_capture_name(name: &str) -> bool {
    NAMES.contains(&name) || matches!(name, "DOMException" | "QuotaExceededError" | "captureStackTrace")
}

impl JsRuntime {
    /// Formats a V8-compatible `eval at <caller> (<url>:<line>:<col>), <anonymous>`
    /// origin string for `eval(...)` and `new Function(...)` compilations when
    /// no explicit `//# sourceURL=` pragma overrides it.
    pub(crate) fn current_eval_origin_url(&self) -> String {
        let fallback_url = self.current_default_script_url();
        for frame in self.active_calls.iter().rev() {
            match frame.fn_obj {
                Some(id) => {
                    let ObjectKind::Function(JsFunction::User { ast, .. }) = &self.heap[id.0].kind
                    else {
                        continue;
                    };
                    let Some(orig) = frame
                        .origin
                        .as_deref()
                        .or_else(|| ast.source.as_ref().map(|s| &*s.origin))
                    else {
                        continue;
                    };
                    let obj_name = self.heap[id.0]
                        .props
                        .get("name")
                        .filter(|slot| !slot.accessor)
                        .and_then(|slot| match &slot.value {
                            JsVal::Str(s) if !s.is_empty() => Some(&**s),
                            _ => None,
                        });
                    let fn_name = ast
                        .name
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .or(obj_name)
                        .unwrap_or("<anonymous>");
                    let url = orig
                        .resolved_url()
                        .filter(|u| !u.is_empty())
                        .unwrap_or_else(|| {
                            if fallback_url.is_empty() {
                                "<anonymous>"
                            } else {
                                fallback_url.as_str()
                            }
                        });
                    let pos = if frame.pos != crate::ast::NO_POS {
                        frame.pos
                    } else {
                        ast.source.as_ref().map_or(0, |s| s.start)
                    };
                    let (line, col) = orig.line_col(pos);
                    if url.len() > 384 {
                        return format!("{url}");
                    }
                    return format!("eval at {fn_name} ({url}:{line}:{col}), <anonymous>");
                }
                None => {
                    let Some(orig) = frame.origin.as_deref() else {
                        continue;
                    };
                    let url = orig
                        .resolved_url()
                        .filter(|u| !u.is_empty())
                        .unwrap_or_else(|| {
                            if fallback_url.is_empty() {
                                "<anonymous>"
                            } else {
                                fallback_url.as_str()
                            }
                        });
                    let (line, col) = orig.line_col(frame.pos);
                    if url.len() > 384 {
                        return format!("{url}");
                    }
                    return if let Some(lbl) = frame.label.filter(|s| !s.is_empty()) {
                        format!("eval at {lbl} ({url}:{line}:{col}), <anonymous>")
                    } else {
                        format!("eval at {url}:{line}:{col}, <anonymous>")
                    };
                }
            }
        }
        String::from("<anonymous>")
    }
}

/// Resolved source position of one captured frame. URLs and names are
/// snapshot strings; no reference into the script heap or its source
/// buffers is retained after capture.
#[derive(Clone)]
pub(crate) struct TraceSource {
    url: JsString,
    line: u32,
    col: u32,
}

/// Snapshot copy of a captured text, bounded to the rendering limit with the
/// same character mapping the formatter applies. Long `data:` script URLs
/// are truncated before a string is allocated for the snapshot.
fn bounded_text(text: &str, max_chars: usize) -> String {
    text.chars()
        .take(max_chars)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// One captured call frame. Names, sources and positions are resolved at
/// throw time; the text is only built when `.stack` is first read.
#[derive(Clone)]
pub(crate) enum TraceEntry {
    User {
        name: Option<JsString>,
        source: Option<TraceSource>,
        constructor: bool,
    },
    Native {
        name: &'static str,
        constructor: bool,
    },
    Wasm {
        name: JsString,
        index: u32,
    },
    Script {
        label: Option<&'static str>,
        source: TraceSource,
    },
}

/// Captured frames. Most traces hold one or two entries, so they stay
/// inline and the whole `Trace` costs a single `Rc` allocation.
#[derive(Clone)]
enum TraceEntries {
    None,
    One([TraceEntry; 1]),
    Two([TraceEntry; 2]),
    Many(Vec<TraceEntry>),
}

impl TraceEntries {
    fn as_slice(&self) -> &[TraceEntry] {
        match self {
            Self::None => &[],
            Self::One(entries) => entries.as_slice(),
            Self::Two(entries) => entries.as_slice(),
            Self::Many(entries) => entries.as_slice(),
        }
    }
}

/// A captured stack trace. Storing resolved frames instead of a formatted
/// string keeps internal (usually caught) errors cheap: the `\n    at ...`
/// block is only rendered when a page actually reads `.stack`, once.
#[derive(Clone)]
pub(crate) struct Trace {
    entries: TraceEntries,
    rendered: std::cell::OnceCell<std::rc::Rc<str>>,
}

impl Trace {
    /// Rebuilds the `\n    at ...` block exactly as the eager formatter did.
    pub(crate) fn render(&self) -> &str {
        self.rendered
            .get_or_init(|| std::rc::Rc::from(self.render_to_string()))
    }

    fn render_to_string(&self) -> String {
        let mut out = String::new();
        for entry in self.entries.as_slice() {
            out.push_str("\n    at ");
            match entry {
                TraceEntry::User {
                    name,
                    source,
                    constructor,
                } => match source {
                    Some(src) => {
                        if let Some(name) = name {
                            if *constructor {
                                out.push_str("new ");
                            }
                            push_sanitized(&mut out, name, 128);
                            out.push_str(" (");
                            push_sanitized(&mut out, &src.url, 512);
                            let _ = std::fmt::Write::write_fmt(
                                &mut out,
                                format_args!(":{}:{})", src.line, src.col),
                            );
                        } else {
                            push_sanitized(&mut out, &src.url, 512);
                            let _ = std::fmt::Write::write_fmt(
                                &mut out,
                                format_args!(":{}:{}", src.line, src.col),
                            );
                        }
                    }
                    None => {
                        if *constructor {
                            out.push_str("new ");
                        }
                        push_sanitized(&mut out, name.as_deref().unwrap_or("<anonymous>"), 128);
                    }
                },
                TraceEntry::Native { name, constructor } => {
                    if *constructor {
                        out.push_str("new ");
                    }
                    push_sanitized(&mut out, name, 128);
                    out.push_str(" (<anonymous>)");
                }
                TraceEntry::Wasm { name, index } => {
                    push_sanitized(&mut out, name, 128);
                    let _ = std::fmt::Write::write_fmt(
                        &mut out,
                        format_args!(" (wasm://wasm/module:1:{})", index.saturating_add(1)),
                    );
                }
                TraceEntry::Script { label, source } => {
                    if let Some(lbl) = label.filter(|s| !s.is_empty()) {
                        push_sanitized(&mut out, lbl, 128);
                        out.push_str(" (");
                        push_sanitized(&mut out, &source.url, 512);
                        let _ = std::fmt::Write::write_fmt(
                            &mut out,
                            format_args!(":{}:{})", source.line, source.col),
                        );
                    } else {
                        push_sanitized(&mut out, &source.url, 512);
                        let _ = std::fmt::Write::write_fmt(
                            &mut out,
                            format_args!(":{}:{}", source.line, source.col),
                        );
                    }
                }
            }
        }
        out
    }
}

/// Collects up to two frames inline before spilling into a vector. Repeated
/// URLs and AST function names are interned so deep recursive stacks do not
/// allocate a copy per frame.
struct TraceBuilder {
    entries: TraceEntries,
    count: usize,
    fallback: Option<JsString>,
    interned_url: Option<JsString>,
    interned_name: Option<JsString>,
}

impl TraceBuilder {
    fn new() -> Self {
        Self {
            entries: TraceEntries::None,
            count: 0,
            fallback: None,
            interned_url: None,
            interned_name: None,
        }
    }

    /// Document default URL at capture time, resolved on first use and
    /// empty-defaulted to `<anonymous>` exactly like the eager formatter.
    fn fallback_url(&mut self, rt: &JsRuntime) -> JsString {
        self.fallback
            .get_or_insert_with(|| {
                let url = rt.current_default_script_url();
                if url.is_empty() {
                    JsString::from("<anonymous>")
                } else {
                    JsString::from(bounded_text(&url, 512))
                }
            })
            .clone()
    }

    fn intern_url(&mut self, url: &str) -> JsString {
        let bounded = bounded_text(url, 512);
        if self.interned_url.as_deref() == Some(&bounded[..]) {
            return self.interned_url.clone().unwrap();
        }
        let shared = JsString::from(bounded);
        self.interned_url = Some(shared.clone());
        shared
    }

    fn intern_name(&mut self, name: &str) -> JsString {
        let bounded = bounded_text(name, 128);
        if self.interned_name.as_deref() == Some(&bounded[..]) {
            return self.interned_name.clone().unwrap();
        }
        let shared = JsString::from(bounded);
        self.interned_name = Some(shared.clone());
        shared
    }

    fn push(&mut self, entry: TraceEntry) {
        match &mut self.entries {
            TraceEntries::None => self.entries = TraceEntries::One([entry]),
            TraceEntries::One(one) => {
                let first = std::mem::replace(
                    &mut one[0],
                    TraceEntry::Native {
                        name: "",
                        constructor: false,
                    },
                );
                self.entries = TraceEntries::Two([first, entry]);
            }
            TraceEntries::Two(two) => {
                let second = std::mem::replace(
                    &mut two[1],
                    TraceEntry::Native {
                        name: "",
                        constructor: false,
                    },
                );
                let mut rest = Vec::with_capacity(self.count + 1);
                rest.push(std::mem::replace(
                    &mut two[0],
                    TraceEntry::Native {
                        name: "",
                        constructor: false,
                    },
                ));
                rest.push(second);
                rest.push(entry);
                self.entries = TraceEntries::Many(rest);
            }
            // The vector keeps its spare capacity between frames, so the
            // whole capture stays amortized linear in frame count.
            TraceEntries::Many(many) => many.push(entry),
        }
        self.count += 1;
    }
}

fn capture_trace(rt: &JsRuntime, skip_until: Option<ObjId>) -> std::rc::Rc<Trace> {
    // Capture only JS call names and script URLs + 1-based line:column offsets.
    // Never retain a closure/environment or put source text, receiver, or argument
    // values into a page-visible trace.
    let mut builder = TraceBuilder::new();
    let mut seen_stop = match skip_until {
        None => true,
        Some(stop_fn) => {
            matches!(
                &rt.heap[stop_fn.0].kind,
                ObjectKind::Function(JsFunction::Native {
                    name: "captureStackTrace",
                    ..
                })
            ) && !rt.active_calls.iter().any(|f| f.fn_obj == Some(stop_fn))
        }
    };
    let mut emitted = 0usize;
    for (idx, frame) in rt.active_calls.iter().rev().enumerate() {
        if let Some(stop_fn) = skip_until
            && !seen_stop
        {
            if frame.fn_obj == Some(stop_fn) {
                seen_stop = true;
            }
            continue;
        }
        if idx == 0
            && skip_until.is_none()
            && let Some(id) = frame.fn_obj
            && let ObjectKind::Function(JsFunction::Native { name, .. }) = &rt.heap[id.0].kind
            && is_error_ctor_or_capture_name(name)
        {
            continue;
        }

        match frame.fn_obj {
            Some(id) => match &rt.heap[id.0].kind {
                ObjectKind::Function(JsFunction::User { ast, .. }) => {
                    let obj_name = rt.heap[id.0]
                        .props
                        .get("name")
                        .filter(|slot| !slot.accessor)
                        .and_then(|slot| match &slot.value {
                            JsVal::Str(s) if !s.is_empty() => Some(&**s),
                            _ => None,
                        });
                    let fn_name = obj_name
                        .map(|n| builder.intern_name(n))
                        .or_else(|| {
                            ast.name
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .map(|n| builder.intern_name(n))
                        });
                    let origin = frame
                        .origin
                        .as_deref()
                        .or_else(|| ast.source.as_ref().map(|s| &*s.origin));
                    let pos = if frame.pos != crate::ast::NO_POS {
                        frame.pos
                    } else {
                        ast.source.as_ref().map_or(0, |s| s.start)
                    };
                    let source = origin.map(|orig| {
                        let (line, col) = orig.line_col(pos);
                        let url = orig
                            .resolved_url()
                            .filter(|u| !u.is_empty())
                            .map(|u| builder.intern_url(u))
                            .unwrap_or_else(|| builder.fallback_url(rt));
                        TraceSource { url, line, col }
                    });
                    builder.push(TraceEntry::User {
                        name: fn_name,
                        source,
                        constructor: frame.is_constructor,
                    });
                    emitted += 1;
                }
                ObjectKind::Function(JsFunction::Native { name, .. }) => {
                    if name.is_empty() || is_error_ctor_or_capture_name(name) {
                        continue;
                    }
                    builder.push(TraceEntry::Native {
                        name: *name,
                        constructor: frame.is_constructor,
                    });
                    emitted += 1;
                }
                ObjectKind::Function(JsFunction::WasmExport(w)) => {
                    builder.push(TraceEntry::Wasm {
                        name: JsString::from(bounded_text(&w.export_name, 128)),
                        index: w.index,
                    });
                    emitted += 1;
                }
                _ => continue,
            },
            None => {
                let Some(origin) = frame.origin.as_deref() else {
                    continue;
                };
                let (line, col) = origin.line_col(frame.pos);
                let url = origin
                    .resolved_url()
                    .filter(|u| !u.is_empty())
                    .map(|u| builder.intern_url(u))
                    .unwrap_or_else(|| builder.fallback_url(rt));
                builder.push(TraceEntry::Script {
                    label: frame.label,
                    source: TraceSource { url, line, col },
                });
                emitted += 1;
            }
        }
        if emitted >= 32 {
            break;
        }
    }
    if !seen_stop {
        return std::rc::Rc::new(Trace {
            entries: TraceEntries::None,
            rendered: std::cell::OnceCell::new(),
        });
    }
    std::rc::Rc::new(Trace {
        entries: builder.entries,
        rendered: std::cell::OnceCell::new(),
    })
}

pub(crate) fn capture_stack_string(rt: &JsRuntime) -> String {
    capture_trace(rt, None).render().to_owned()
}

fn capture_stack_trace(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(JsVal::Object(target_id)) = args.first().cloned() else {
        return Err(rt.throw_str("TypeError: Error.captureStackTrace requires an object"));
    };
    let skip_until = match args.get(1) {
        Some(JsVal::Object(fn_id)) if rt.is_callable(*fn_id) => Some(*fn_id),
        _ => None,
    };
    let trace = capture_trace(rt, skip_until);
    if matches!(rt.heap[target_id.0].kind, ObjectKind::Error(_)) {
        let formatted = format_error_object_stack(rt, target_id, trace.render());
        let existing = rt.heap[target_id.0]
            .props
            .get("stack")
            .map(|s| (s.configurable, s.accessor, s.writable));
        if matches!(existing, Some((false, false, true))) {
            if let Some(slot) = rt.heap[target_id.0].props.get_mut("stack") {
                slot.value = formatted;
            }
        } else {
            rt.define_captured_stack(target_id, formatted)?;
        }
        if let ObjectKind::Error(err_data) = &mut rt.heap[target_id.0].kind {
            err_data.trace = trace;
        }
        return Ok(JsVal::Undefined);
    }
    let header_val = stringify(rt, JsVal::Object(target_id), &[])?;
    let header = rt.val_to_string(&header_val);
    let formatted = format!("{header}{rendered}", rendered = trace.render());
    rt.define_captured_stack(target_id, JsVal::str(formatted))?;
    Ok(JsVal::Undefined)
}

fn object(rt: &mut JsRuntime, name: &str) -> ObjId {
    let proto = intrinsic(rt, name)
        .or_else(|| prototype(rt, name))
        .unwrap_or(rt.object_proto);
    let trace = capture_trace(rt, None);
    let label = NAMES
        .into_iter()
        .find(|&n| n == name)
        .unwrap_or("DOMException");
    rt.alloc_obj(
        Some(proto),
        ObjectKind::Error(Box::new(ErrorData {
            label,
            trace,
            dom: None,
        })),
    )
}
pub(crate) fn exception(rt: &mut JsRuntime, message: &str) -> JsVal {
    let (name, msg) = message
        .split_once(": ")
        .filter(|(n, _)| NAMES.contains(n) || DOM_NAMES[1..].contains(n))
        .unwrap_or(("Error", message));
    if !NAMES.contains(&name) {
        return dom(rt, name, msg, None);
    }
    let id = object(rt, name);
    rt.set_hidden(id, "message", JsVal::str(msg));
    JsVal::Object(id)
}

pub(crate) fn dom(rt: &mut JsRuntime, name: &str, message: &str, code: Option<u16>) -> JsVal {
    let code = code.unwrap_or_else(|| {
        DOM_NAMES
            .iter()
            .position(|s| *s == name)
            .unwrap_or_default() as u16
    });
    let name = if name.ends_with("_ERR") {
        DOM_NAMES.get(code as usize).copied().unwrap_or(name)
    } else {
        name
    };
    let limits=(name=="QuotaExceededError").then_some((None,None));
    JsVal::Object(from_dom(rt,DomError{name:name.into(),message:message.into(),code,limits}))
}
fn construct<const I: usize>(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let id = object(rt, NAMES[I]);
    let offset = if I == 11 { 2 } else { usize::from(I == 7) };
    if let Some(msg) = args.get(offset).filter(|v| !matches!(v, JsVal::Undefined)) {
        let text = rt.checked_text(msg)?;
        rt.set_hidden(id, "message", JsVal::Str(text));
    }
    if I == 11 {
        rt.set_hidden(id, "error", args.first().cloned().unwrap_or(JsVal::Undefined));
        rt.set_hidden(id, "suppressed", args.get(1).cloned().unwrap_or(JsVal::Undefined));
    } else if let Some(options @ JsVal::Object(o)) = args.get(offset + 1)
        && rt.has_property(*o, "cause")?
    {
        let cause = rt.get_prop(options, "cause")?;
        rt.set_hidden(id, "cause", cause);
    }
    if I == 7 {
        let list = rt.collect_iterated(args.first().unwrap_or(&JsVal::Undefined))?;
        let arr = rt.alloc_array(list);
        rt.set_hidden(id, "errors", JsVal::Object(arr));
    }
    Ok(JsVal::Object(id))
}
fn stringify(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if !matches!(this, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: Invalid Error receiver"));
    }
    let name = rt.get_prop(&this, "name")?;
    let name = if matches!(name, JsVal::Undefined) {
        "Error".into()
    } else {
        rt.checked_text(&name)?.to_string()
    };
    let message = rt.get_prop(&this, "message")?;
    let message = if matches!(message, JsVal::Undefined) {
        String::new()
    } else {
        rt.checked_text(&message)?.to_string()
    };
    Ok(JsVal::str(if message.is_empty() {
        name
    } else if name.is_empty() {
        message
    } else {
        format!("{name}: {message}")
    }))
}
fn format_error_object_stack(rt: &JsRuntime, id: ObjId, trace: &str) -> JsVal {
    let err = &rt.heap[id.0];
    let ObjectKind::Error(err_data) = &err.kind else {
        return JsVal::Undefined;
    };
    let ErrorData { label, dom, .. } = &**err_data;
    if let Some(detail) = dom {
        return JsVal::str(format!("{}{}", detail.text(), trace));
    }
    // Reading a trace must not recurse into user-defined accessors; walk the
    // bounded prototype chain for plain string data slots (e.g. `SubError.prototype.name`).
    let lookup_str = |key: &str| -> Option<&str> {
        let mut cur = Some(id);
        for _ in 0..=16 {
            let cur_id = cur?;
            let obj = &rt.heap[cur_id.0];
            if let Some(slot) = obj.props.get(key) {
                if !slot.accessor
                    && let JsVal::Str(s) = &slot.value
                {
                    return Some(&**s);
                }
                return None;
            }
            cur = obj.proto();
        }
        None
    };
    let mut result = lookup_str("name").unwrap_or(label).to_owned();
    if let Some(message) = lookup_str("message").filter(|m| !m.is_empty()) {
        if !result.is_empty() {
            result.push_str(": ");
        }
        result.push_str(message);
    }
    result.push_str(trace);
    JsVal::str(result)
}

/// Returns an error formatted with its lazily captured stack for diagnostic
/// console messages (timer/callback crashes). Only internal Error traces and
/// data slots are read; user-defined accessors are never invoked.
pub(crate) fn console_stack(rt: &JsRuntime, val: &JsVal) -> Option<String> {
    let JsVal::Object(id) = val else {
        return None;
    };
    if let ObjectKind::Error(data) = &rt.heap[id.0].kind {
        let trace = data.trace.render();
        if let JsVal::Str(text) = format_error_object_stack(rt, *id, trace) {
            return Some(text.to_string());
        }
    }
    let mut cur = Some(*id);
    for _ in 0..=16 {
        let cid = cur?;
        let obj = &rt.heap[cid.0];
        if let Some(slot) = obj.props.get("stack") {
            return match &slot.value {
                JsVal::Str(text) if !slot.accessor => Some(text.to_string()),
                _ => None,
            };
        }
        cur = obj.proto();
    }
    None
}

fn get_stack(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: invalid stack receiver"));
    };
    let ObjectKind::Error(err_data) = &rt.heap[id.0].kind else {
        return Ok(JsVal::Undefined);
    };
    let trace = err_data.trace.clone();
    Ok(format_error_object_stack(rt, id, trace.render()))
}
fn set_stack(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (JsVal::Object(id), Some(value @ JsVal::Str(_))) = (this, args.first()) else {
        return Err(rt.throw_str("TypeError: stack requires an object and a string"));
    };
    rt.set_own_or_create(id, rt.error_prototypes[0], "stack", value.clone())
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let base = rt.alloc_plain_obj();
    rt.set_native_method(base, "toString", stringify);
    rt.native_getter(base, "stack", "get stack", get_stack);
    let setter = rt.alloc_native_fn("set stack", set_stack);
    rt.heap[setter.0].constructible = false;
    rt.heap[setter.0].native_length = 1;
    rt.heap[base.0].accessor("stack", setter, false, false);
    let functions: [NativeFn; 12] = [
        construct::<0>,
        construct::<1>,
        construct::<2>,
        construct::<3>,
        construct::<4>,
        construct::<5>,
        construct::<6>,
        construct::<7>,
        construct::<8>,
        construct::<9>,
        construct::<10>,
        construct::<11>,
    ];
    let mut root = None;
    for (i, (name, make)) in NAMES.into_iter().zip(functions).enumerate() {
        let proto = if name == "Error" {
            base
        } else {
            rt.alloc_obj(Some(base), ObjectKind::Ordinary)
        };
        rt.error_prototypes[i] = proto;
        rt.set_hidden(proto, "name", JsVal::str(name));
        rt.set_hidden(proto, "message", JsVal::str(""));
        let ctor = rt.alloc_native_fn(name, make);
        if let Some(parent) = root {
            rt.heap[ctor.0].set_proto(Some(parent))
        } else {
            root = Some(ctor);
            rt.set_native_method(ctor,"isError",|rt,_,args|{
                let found=matches!(args.first(),Some(JsVal::Object(o)) if matches!(rt.heap[o.0].kind,ObjectKind::Error(_)));
                Ok(JsVal::Bool(found))
            });
            if let Some(JsVal::Object(f)) = rt.heap[ctor.0].props.get("isError").map(|s| s.value.clone()) {
                rt.heap[f.0].native_length = 1;
            }
            rt.set_native_method(ctor, "captureStackTrace", capture_stack_trace);
            if let Some(JsVal::Object(f)) = rt.heap[ctor.0].props.get("captureStackTrace").map(|s| s.value.clone()) {
                rt.heap[f.0].native_length = 2;
            }
        }
        rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        if i<8 || i==11{
            rt.set_global(name, JsVal::Object(ctor));
        }else{
            rt.heap[ctor.0].native_length=1;
            rt.heap[ctor.0].props.get_mut("prototype").unwrap().writable=false;
        }
    }
}
pub(crate) fn from_dom(rt:&mut JsRuntime,details:DomError)->ObjId{
    let interface=if details.limits.is_some(){"QuotaExceededError"}else{"DOMException"};
    let id=object(rt,interface);
    if let Some(&proto)=rt.dom_interfaces.get(interface){
        rt.heap[id.0].set_proto(Some(proto));
    }
    if let ObjectKind::Error(err)=&mut rt.heap[id.0].kind{
        err.dom=Some(std::rc::Rc::new(details));
    }
    id
}
fn read_dom(rt:&mut JsRuntime,t:JsVal,k:&str)->Result<JsVal,JsVal>{
    if let JsVal::Object(id)=t && let ObjectKind::Error(err)=&rt.heap[id.0].kind && let Some(details)=&err.dom{
        match k{
            "code"=>return Ok(JsVal::Number(details.code as f64)),
            "name"=>return Ok(JsVal::str(&details.name)),
            "message"=>return Ok(JsVal::str(&details.message)),
            _=>if let Some((quota,requested))=details.limits{
                return Ok((if k=="quota"{quota}else{requested}).map_or(JsVal::Null,JsVal::Number))
            }
        }
    }
    Err(rt.throw_str("TypeError: Invalid exception receiver"))
}
fn message(rt:&mut JsRuntime,args:&[JsVal])->Result<String,JsVal>{
    match args.first(){
        Some(v) if !matches!(v,JsVal::Undefined)=>Ok(rt.checked_text(v)?.to_string()),
        _=>Ok(String::new())
    }
}
fn construct_quota(rt:&mut JsRuntime,t:JsVal,args:&[JsVal])->Result<JsVal,JsVal>{
    if !matches!(t,JsVal::Object(id) if id!=rt.global_obj){
        return Err(rt.throw_str("TypeError: QuotaExceededError requires new"))
    }
    let message=message(rt,args)?;
    let mut limits=[None;2];
    if let Some(opt)=args.get(1).filter(|v|!v.is_nullish()){
        if !matches!(opt,JsVal::Object(_)){return Err(rt.throw_str("TypeError: Expected exception options"))}
        for (i,k) in ["quota","requested"].into_iter().enumerate(){
            let v=rt.get_prop(opt,k)?;
            if !matches!(v,JsVal::Undefined){
                let n=rt.number_checked(&v)?;
                if !n.is_finite(){return Err(rt.throw_str("TypeError: Expected a finite number"))}
                limits[i]=Some(n);
            }
        }
    }
    if limits.iter().flatten().any(|x|*x<0.){return Err(rt.throw_str("RangeError: Negative quota"))}
    Ok(JsVal::Object(from_dom(rt,DomError{name:"QuotaExceededError".into(),message,code:22,limits:Some((limits[0],limits[1]))})))
}
pub(crate) fn install_dom(rt: &mut JsRuntime) -> (ObjId, ObjId) {
    let (ctor,proto)=crate::channels::interface(rt,"DOMException",|rt,t,args|{
        if !matches!(t,JsVal::Object(id) if id!=rt.global_obj){
            return Err(rt.throw_str("TypeError: DOMException requires new"))
        }
        let message=message(rt,args)?;
        let name=match args.get(1){
            Some(v) if !matches!(v,JsVal::Undefined)=>rt.checked_text(v)?.to_string(),
            _=>"Error".to_owned()
        };
        let code=DOM_NAMES.iter().position(|s|*s==name).unwrap_or_default() as u16;
        Ok(JsVal::Object(from_dom(rt,DomError{name,message,code,limits:None})))
    },false);
    let dom_error_proto = intrinsic(rt, "Error").or(Some(rt.object_proto));
    rt.heap[proto.0].set_proto(dom_error_proto);
    let (_,quota)=crate::channels::interface(rt,"QuotaExceededError",construct_quota,false);
    macro_rules! fields{
        ($owner:ident,$($key:literal),+)=>{$(
            rt.native_getter($owner,$key,concat!("get ",$key),|rt,t,_|read_dom(rt,t,$key));
        )+};
    }
    fields!(proto,"name","message","code");
    fields!(quota,"quota","requested");
    crate::web_apis::idl::finish(rt,"DOMException",None,0,"","");
    crate::web_apis::idl::finish(rt,"QuotaExceededError",Some("DOMException"),0,"","");
    (ctor, proto)
}
