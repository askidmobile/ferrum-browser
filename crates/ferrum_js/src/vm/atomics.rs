//! Integer atomics operate on byte offsets, including for two unrelated
//! views of the same block. Coercions may run arbitrary JS. Revalidate
//! after them and keep the atomic update itself free of user callbacks.
use super::*;
use crate::value::{SharedBlock, Storage};
use ferrum_wasm::{MAX_PENDING_WAITERS as MAX_PENDING, Waiter};
use std::{sync::Arc, time::Duration};

type Value = Result<JsVal, JsVal>;

struct Access {
    id: ObjId,
    kind: TypedKind,
    data: Storage,
    length: usize,
    base: usize,
    width: usize,
}
impl Access {
    fn new(rt: &mut JsRuntime, args: &[JsVal], waitable: bool, write: bool) -> Result<Self, JsVal> {
        if let Some(&JsVal::Object(id)) = args.first()
            && let Some((kind, data, base, length)) = rt.typed_info(id)
            && if waitable {
                matches!(kind, TypedKind::Int32 | TypedKind::BigInt64)
            } else {
                !matches!(
                    kind,
                    TypedKind::Float16
                        | TypedKind::Float32
                        | TypedKind::Float64
                        | TypedKind::Uint8Clamped
                )
            }
        {
            if write {
                rt.require_mutable(&data)?
            }
            return Ok(Self {
                id,
                kind,
                data,
                length,
                base,
                width: kind.bytes_per_element(),
            });
        }
        Err(rt.throw_str("TypeError: expected an integer typed array"))
    }
    fn offset(&self, rt: &mut JsRuntime, args: &[JsVal]) -> Result<usize, JsVal> {
        let i = binary::index(rt, args.get(1), self.length)?;
        if i >= self.length {
            return Err(rt.throw_str("RangeError: atomic index out of bounds"));
        }
        Ok(self.base + i * self.width)
    }
    fn convert(&self, rt: &mut JsRuntime, v: Option<&JsVal>) -> Result<(JsVal, u64), JsVal> {
        let v = v.unwrap_or(&JsVal::Undefined);
        if self.kind.is_big() {
            let n = rt.to_bigint(v, false)?;
            let value = n.modulo64();
            Ok((JsVal::BigInt(n), value))
        } else {
            let number = rt.number_checked(v)?.trunc();
            let n = if number == 0. || number.is_nan() {
                0.
            } else {
                number
            };
            let bits = u64::from(crate::value::integer_bits(n));
            Ok((
                JsVal::Number(n),
                bits & (u64::MAX >> ((8 - self.width) * 8)),
            ))
        }
    }
    fn valid(&self, rt: &mut JsRuntime, at: usize) -> Result<(), JsVal> {
        // A shared view can grow, but cannot detach or shrink.
        if !self.data.is_shared()
            && rt
                .typed_info(self.id)
                .is_none_or(|(_, _, _, len)| at - self.base >= len * self.width)
        {
            return Err(rt.throw_str("TypeError: atomic access to invalidated view"));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Op {
    Load,
    Store,
    Add,
    Sub,
    Or,
    And,
    Xor,
    Exchange,
    Compare,
}
fn modify(rt: &mut JsRuntime, args: &[JsVal], op: Op) -> Value {
    let a = Access::new(rt, args, false, op != Op::Load)?;
    let at = a.offset(rt, args)?;
    if op == Op::Load {
        a.valid(rt, at)?;
        return Ok(a.data.element(a.kind, at, 0));
    }
    let (converted, operand) = a.convert(rt, args.get(2))?;
    let replacement = if op == Op::Compare {
        a.convert(rt, args.get(3))?.1
    } else {
        0
    };
    a.valid(rt, at)?;
    let old = a.data.update(at, a.width, |old| match op {
        Op::Store | Op::Exchange => operand,
        Op::Add => old.wrapping_add(operand),
        Op::Sub => old.wrapping_sub(operand),
        Op::Or => old | operand,
        Op::And => old & operand,
        Op::Xor => old ^ operand,
        Op::Compare if old == operand => replacement,
        Op::Compare | Op::Load => old,
    });
    Ok(if op == Op::Store {
        converted
    } else {
        a.kind.decode(&old.to_le_bytes(), 0, 0)
    })
}

fn install_fn(rt: &mut JsRuntime, obj: ObjId, name: &'static str, len: u8, f: NativeFn) {
    rt.set_native_method(obj, name, f);
    if let JsVal::Object(id) = rt.heap[obj.0].props[name].value {
        rt.heap[id.0].native_length = len;
    }
}
pub(super) fn install(rt: &mut JsRuntime) {
    let obj = rt.alloc_plain_obj();
    rt.set_hidden(obj, "@@toStringTag", JsVal::str("Atomics"));
    rt.heap[obj.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    macro_rules! op {
        ($name:literal,$n:literal,$what:ident) => {
            install_fn(rt, obj, $name, $n, |rt, _, a| modify(rt, a, Op::$what))
        };
    }
    op!("load", 2, Load);
    op!("store", 3, Store);
    op!("add", 3, Add);
    op!("sub", 3, Sub);
    op!("or", 3, Or);
    op!("and", 3, And);
    op!("xor", 3, Xor);
    op!("compareExchange", 4, Compare);
    op!("exchange", 3, Exchange);
    install_fn(rt, obj, "isLockFree", 1, |rt, _, args| {
        let n = rt
            .number_checked(args.first().unwrap_or(&JsVal::Undefined))?
            .trunc();
        Ok(JsVal::Bool(matches!(n, 1. | 2. | 4. | 8.)))
    });
    install_fn(rt, obj, "pause", 0, |_, _, _| {
        std::hint::spin_loop();
        Ok(JsVal::Undefined)
    });
    install_fn(rt, obj, "notify", 3, |rt, _, a| notify(rt, a));
    install_fn(rt, obj, "wait", 4, |rt, _, a| wait(rt, a, false));
    install_fn(rt, obj, "waitAsync", 4, |rt, _, a| wait(rt, a, true));
    rt.set_global("Atomics", JsVal::Object(obj));
}

pub(super) struct Pending {
    waiter: Arc<Waiter>,
    promise: ObjId,
    _block: Arc<SharedBlock>,
}
impl JsRuntime {
    pub(super) fn waiters_ready(&self) -> bool {
        if self.atomic_waits.is_empty() {
            return false;
        }
        let now = Instant::now();
        self.atomic_waits
            .iter()
            .any(|p| p.waiter.ready(now).is_some())
    }
    pub(super) fn trace_waiters(&self, mut mark: impl FnMut(ObjId)) {
        for p in &self.atomic_waits {
            mark(p.promise);
        }
    }
    pub(super) fn discard_realm_waiters(&mut self, realm: u16) {
        self.atomic_waits
            .retain(|p| self.heap.get(p.promise.0).map_or(0, |o| o.realm) != realm);
    }
    pub(super) fn tick_waiters(&mut self) -> bool {
        if !self.waiters_ready() {
            return false;
        }
        let now = Instant::now();
        let mut finished = Vec::new();
        self.atomic_waits.retain(|p| {
            if let Some(result) = p.waiter.ready(now) {
                finished.push((p.promise, result));
                false
            } else {
                true
            }
        });
        let mut settled = false;
        for (promise, result) in finished {
            let realm = self.heap.get(promise.0).map_or(0, |o| o.realm);
            if realm != 0 && !self.realms.is_active(realm) {
                continue;
            }
            settled = true;
            self.with_realm(realm, |rt| {
                rt.settle_promise(promise, JsVal::str(result), false);
            });
        }
        settled
    }
}
fn notify(rt: &mut JsRuntime, args: &[JsVal]) -> Value {
    let a = Access::new(rt, args, true, false)?;
    let at = a.offset(rt, args)?;
    let count = match args.get(2) {
        None | Some(JsVal::Undefined) => usize::MAX,
        Some(value) => rt.number_checked(value)? as usize,
    };
    let n = a.data.block().map_or(0, |b| b.waiters.notify(at, count));
    Ok(JsVal::Number(n as f64))
}
fn result(rt: &mut JsRuntime, asynchronous: bool, status: JsVal) -> Value {
    if !asynchronous {
        return Ok(status);
    }
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(
        obj,
        "async",
        JsVal::Bool(matches!(status, JsVal::Object(_))),
    );
    rt.set_prop_raw(obj, "value", status);
    Ok(JsVal::Object(obj))
}
fn wait(rt: &mut JsRuntime, args: &[JsVal], asynchronous: bool) -> Value {
    let a = Access::new(rt, args, true, false)?;
    let Some(block) = a.data.block() else {
        return Err(rt.throw_str("TypeError: wait requires a SharedArrayBuffer"));
    };
    let at = a.offset(rt, args)?;
    let expected = a.convert(rt, args.get(2))?.1;
    let duration = rt.number_checked(args.get(3).unwrap_or(&JsVal::Undefined))?;
    let can_block = rt.workers.dedicated();
    #[cfg(feature = "conformance")]
    let can_block = can_block || rt.test_agent.as_ref().is_some_and(|a| a.can_block);
    if !asynchronous && !can_block {
        return Err(rt.throw_str("TypeError: blocking the document agent is not allowed"));
    }
    // Hold the wait-list lock from comparison through enqueue so a
    // notification cannot fall between the two operations. No JS runs
    // in the critical section.
    let mut queue = block.waiters.lock();
    let mut bytes = [0; 8];
    a.data.read(at, &mut bytes[..a.width]);
    if u64::from_le_bytes(bytes) != expected {
        drop(queue);
        return result(rt, asynchronous, JsVal::str("not-equal"));
    }
    if duration <= 0.0 {
        drop(queue);
        return result(rt, asynchronous, JsVal::str("timed-out"));
    }
    if queue.len() >= MAX_PENDING {
        queue.retain(|ref_| ref_.strong_count() != 0);
    }
    if queue.len() >= MAX_PENDING || (asynchronous && rt.atomic_waits.len() >= MAX_PENDING) {
        drop(queue);
        return Err(rt.throw_str("RangeError: too many pending atomic waits"));
    }
    let deadline = Duration::try_from_secs_f64(duration / 1000.)
        .ok()
        .and_then(|d| Instant::now().checked_add(d));
    let waiter = Waiter::new(at, deadline);
    queue.push_back(Arc::downgrade(&waiter));
    drop(queue);
    if asynchronous {
        let promise = rt.create_promise(PromiseState::Pending);
        rt.atomic_waits.push(Pending {
            waiter,
            promise,
            _block: block.clone(),
        });
        result(rt, true, JsVal::Object(promise))
    } else {
        Ok(JsVal::str(waiter.block(crate::interrupt::requested)))
    }
}
