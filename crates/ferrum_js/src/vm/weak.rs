//! Weak references and registry cells. Never invoke user code in the
//! collector. Dead references are cleared before slot reuse, and holdings
//! remain rooted until a cleanup task runs in a later turn.
use super::keyed::weak_key;
use super::*;

#[derive(Clone)]
struct Cell {
    target: JsVal,
    held: JsVal,
    token: JsVal,
}
#[derive(Clone)]
pub struct Registry {
    cleanup: ObjId,
    cells: Vec<Cell>,
    ready: VecDeque<Cell>,
}
fn clear_if_dead(target: &mut JsVal, live: &[bool]) -> bool {
    if let JsVal::Object(o) = *target
        && !live[o.0]
    {
        *target = JsVal::Undefined;
        return true;
    }
    false
}
impl Registry {
    pub(super) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        std::iter::once(self.cleanup).chain(self.cells.iter().chain(&self.ready).filter_map(|c| {
            if let JsVal::Object(o) = c.held {
                Some(o)
            } else {
                None
            }
        }))
    }
    fn sweep(&mut self, live: &[bool]) {
        self.cells.retain_mut(|cell| {
            clear_if_dead(&mut cell.token, live);
            if clear_if_dead(&mut cell.target, live) {
                self.ready.push_back(cell.clone());
                false
            } else {
                true
            }
        });
        for cell in &mut self.ready {
            clear_if_dead(&mut cell.token, live);
        }
    }
}
pub(super) fn sweep(kind: &mut ObjectKind, live: &[bool]) -> bool {
    match kind {
        ObjectKind::WeakRef(target) => {
            clear_if_dead(target, live);
        }
        ObjectKind::Registry(r) => {
            r.sweep(live);
            return !r.ready.is_empty();
        }
        ObjectKind::WeakMap(t) | ObjectKind::WeakSet(t) => t.prune(live),
        _ => {}
    }
    false
}
impl JsRuntime {
    pub(super) fn run_cleanups(&mut self) -> bool {
        if self.cleanups.is_empty() {
            return false;
        }
        let start = self.now_ms();
        for _ in 0..128 {
            let Some(id) = self.cleanups.pop_front() else {
                break;
            };
            let ObjectKind::Registry(r) = &mut self.heap[id.0].kind else {
                continue;
            };
            let Some(cell) = r.ready.pop_front() else {
                continue;
            };
            let callback = r.cleanup;
            if !r.ready.is_empty() {
                self.cleanups.push_back(id);
            }
            self.step_budget = self.task_budget();
            if let Err(e) = self.call_function(callback, JsVal::Undefined, &[cell.held]) {
                let text = self.format_console_val(&e, 0);
                self.push_console_entry(ConsoleEntry {
                    level: LogLevel::Error,
                    text: format!("FinalizationRegistry Error: {text}"),
                });
            }
            self.drain_microtasks();
            if self.now_ms() - start > 10.0 {
                break;
            }
        }
        true
    }
}
fn registry_id(rt: &mut JsRuntime, t: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = t
        && matches!(rt.heap[id.0].kind, ObjectKind::Registry(_))
    {
        Ok(id)
    } else {
        Err(rt.throw_str("TypeError: invalid FinalizationRegistry receiver"))
    }
}
fn constructor(rt: &mut JsRuntime, name: &'static str, f: NativeFn) -> ObjId {
    let p = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(name, p);
    let ctor = rt.alloc_native_fn(name, f);
    rt.set_hidden(p, "constructor", JsVal::Object(ctor));
    rt.set_hidden(p, "@@toStringTag", JsVal::str(name));
    rt.set_hidden(ctor, "prototype", JsVal::Object(p));
    rt.set_global(name, JsVal::Object(ctor));
    p
}
pub(super) fn install(rt: &mut JsRuntime) {
    let wr = constructor(rt, "WeakRef", |rt, t, a| {
        if !matches!(t,JsVal::Object(o) if o!=rt.global_obj) {
            return Err(rt.throw_str("TypeError: WeakRef requires new"));
        }
        let Some(v) = a.first().filter(|v| weak_key(v)) else {
            return Err(rt.throw_str("TypeError: invalid weak target"));
        };
        if let JsVal::Object(target) = *v {
            rt.kept_objects.push(target);
        }
        Ok(JsVal::Object(rt.alloc_obj(
            Some(rt.dom_interfaces["WeakRef"]),
            ObjectKind::WeakRef(v.clone()),
        )))
    });
    rt.set_native_method(wr, "deref", |rt, t, _| {
        if let JsVal::Object(o) = t
            && let ObjectKind::WeakRef(target) = &rt.heap[o.0].kind
        {
            let value = target.clone();
            if let JsVal::Object(target_id) = value {
                rt.kept_objects.push(target_id);
            }
            Ok(value)
        } else {
            Err(rt.throw_str("TypeError: invalid WeakRef receiver"))
        }
    });
    let fr = constructor(rt, "FinalizationRegistry", |rt, t, a| {
        if !matches!(t,JsVal::Object(o) if o!=rt.global_obj) {
            return Err(rt.throw_str("TypeError: FinalizationRegistry requires new"));
        }
        if let Some(&JsVal::Object(cleanup)) = a.first()
            && matches!(
                rt.heap[cleanup.0].kind,
                ObjectKind::Function(_) | ObjectKind::Proxy { .. }
            )
        {
            let payload = Registry {
                cleanup,
                cells: Vec::new(),
                ready: VecDeque::new(),
            };
            Ok(JsVal::Object(rt.alloc_obj(
                Some(rt.dom_interfaces["FinalizationRegistry"]),
                ObjectKind::Registry(Box::new(payload)),
            )))
        } else {
            Err(rt.throw_str("TypeError: cleanup callback required"))
        }
    });
    rt.set_native_method(fr, "register", |rt, t, a| {
        let o = registry_id(rt, t)?;
        let target = a.first().cloned().unwrap_or(JsVal::Undefined);
        let held = a.get(1).cloned().unwrap_or(JsVal::Undefined);
        let token = a.get(2).cloned().unwrap_or(JsVal::Undefined);
        if !weak_key(&target)
            || target.strict_eq(&held)
            || (!matches!(token, JsVal::Undefined) && !weak_key(&token))
        {
            return Err(rt.throw_str("TypeError: invalid finalization registration"));
        }
        if let ObjectKind::Registry(reg) = &mut rt.heap[o.0].kind {
            reg.cells.push(Cell {
                target,
                held,
                token,
            });
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(fr, "unregister", |rt, t, a| {
        let o = registry_id(rt, t)?;
        let Some(token) = a.first().filter(|v| weak_key(v)) else {
            return Err(rt.throw_str("TypeError: invalid unregister token"));
        };
        let ObjectKind::Registry(reg) = &mut rt.heap[o.0].kind else {
            unreachable!()
        };
        let before = reg.cells.len() + reg.ready.len();
        reg.cells.retain(|c| !c.token.strict_eq(token));
        reg.ready.retain(|c| !c.token.strict_eq(token));
        Ok(JsVal::Bool(before != reg.cells.len() + reg.ready.len()))
    });
}
