//! Array index updates and higher-order methods. The length is snapshotted
//! once, but each element is read when the callback reaches its index.
use super::*;
pub(super) mod join;
pub(super) mod species;
use species::{Output, receiver};
pub(super) const MAX_ELEMENTS: usize = 2_000_000;
type ValueResult = Result<JsVal, JsVal>;

fn valid_length(rt: &mut JsRuntime, n: f64) -> Result<usize, JsVal> {
    if !(0.0..=MAX_ELEMENTS as f64).contains(&n) || n.fract() != 0. {
        return Err(rt.throw_str("RangeError: Invalid array length"));
    }
    Ok(n as usize)
}
mod length;
pub(super) use length::{assign_length, construct, define_length, resize_to, set_index};
pub(crate) fn index(key: &str) -> Option<usize> {
    if key.len() > 10
        || !key.as_bytes().first()?.is_ascii_digit()
        || (key.len() > 1 && key.starts_with('0'))
    {
        return None;
    }
    key.parse::<u32>()
        .ok()
        .filter(|n| *n != u32::MAX)
        .map(|i| i as usize)
}
pub(crate) fn delete(rt: &mut JsRuntime, id: ObjId, key: &str) -> bool {
    let Some(i) = index(key) else { return false };
    let target = &mut rt.heap[id.0];
    let cleared = if let ObjectKind::Array(items) = &mut target.kind {
        if i < items.len() {
            items.set_value(i, JsVal::Undefined);
            true
        } else {
            false
        }
    } else {
        return false;
    };
    if cleared {
        let holes = target.array_holes_mut();
        if let Err(at) = holes.binary_search(&i) {
            holes.insert(at, i);
        }
    }
    true
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    ForEach,
    Map,
    Filter,
    FlatMap,
    Some,
    Every,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
}
fn iterate(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], op: Op) -> ValueResult {
    use Op::*;
    let this = receiver(rt, this)?;
    let length = to_length(rt, &this)?;
    let std::option::Option::Some(&JsVal::Object(cb)) = args.first() else {
        return Err(rt.throw_str("TypeError: Expected a callback"));
    };
    if !rt.is_callable(cb) {
        return Err(rt.throw_str("TypeError: Expected a callback"));
    }
    let context = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let reverse = matches!(op, FindLast | FindLastIndex);
    let skip_holes = !matches!(op, Find | FindIndex | FindLast | FindLastIndex);
    let mut out = if matches!(op, Map | FlatMap | Filter) {
        Output::new(rt, &this, if op == Map { length } else { 0 })?
    } else {
        Output::empty()
    };
    for n in 0..length {
        if length > MAX_ELEMENTS || n % 128 == 0 {
            rt.check_budget()?
        }
        let i = if reverse { length - 1 - n } else { n };
        let value = if skip_holes {
            element(rt, &this, i)?
        } else {
            std::option::Option::Some(rt.get_computed(&this, JsVal::Number(i as f64))?)
        };
        if value.is_none() {
            if op == Map {
                out.add(rt, None)?
            }
            continue;
        }
        let v = value.unwrap_or(JsVal::Undefined);
        let index = JsVal::Number(i as f64);
        let result = rt.call_function(
            cb,
            context.clone(),
            &[v.clone(), index.clone(), this.clone()],
        )?;
        match op {
            Map => out.add(rt, std::option::Option::Some(result))?,
            FlatMap => {
                if rt.array_brand(&result)? {
                    let len = self::length(rt, &result)?;
                    for i in 0..len {
                        if let std::option::Option::Some(v) = element(rt, &result, i)? {
                            out.add(rt, std::option::Option::Some(v))?;
                        }
                    }
                } else {
                    out.add(rt, std::option::Option::Some(result))?
                }
            }
            Filter if result.to_bool() => out.add(rt, std::option::Option::Some(v))?,
            Some if result.to_bool() => return Ok(JsVal::Bool(true)),
            Every if !result.to_bool() => return Ok(JsVal::Bool(false)),
            Find | FindLast if result.to_bool() => return Ok(v),
            FindIndex | FindLastIndex if result.to_bool() => return Ok(index),
            _ => {}
        }
    }
    Ok(match op {
        Map | Filter | FlatMap => return out.finish(rt, false),
        Some | Every => JsVal::Bool(op == Every),
        FindIndex | FindLastIndex => JsVal::Number(-1.),
        _ => JsVal::Undefined,
    })
}
/// True when an index write may be intercepted or rejected by the prototype
/// chain (a proxy, an exotic object, an indexed accessor or a non-writable
/// data property). Plain chains without indexed properties cannot observe it.
/// Shared with the numeric-loop compiler's element-creation guard.
pub(in crate::vm) fn prototype_may_intercept_index(rt: &JsRuntime, id: ObjId) -> bool {
    let mut parent = rt.heap[id.0].proto();
    for _ in 0..16 {
        let Some(pid) = parent else {
            return false;
        };
        let obj = &rt.heap[pid.0];
        if !matches!(obj.kind, ObjectKind::Ordinary)
            && !matches!(&obj.kind, ObjectKind::Array(a) if a.is_empty() && obj.sparse_len() == 0)
        {
            return true;
        }
        if obj.props.len() > 256 || obj.props.iter().any(|(key, _)| index(key).is_some()) {
            return true;
        }
        parent = obj.proto();
    }
    true
}
fn fill(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let this = receiver(rt, this)?;
    let len = to_length(rt, &this)?;
    let start = position(rt, args.get(1), len, 0)?;
    let end = position(rt, args.get(2), len, len)?;
    let val = args.first().cloned().unwrap_or(JsVal::Undefined);
    if end <= start {
        return Ok(this);
    }
    let work = end - start;
    // Dense in-place fill of an existing plain range. Charge the same
    // per-element budget as the generic loop below; when the budget is short,
    // fall through so the loop reports exhaustion/interruption normally.
    if let JsVal::Object(id) = &this {
        let id = *id;
        let fast_fill = {
            let o = &rt.heap[id.0];
            o.extensible
                && !o.sealed_elements
                && !o.frozen_elements
                && o.props.is_empty()
                && !o.has_holes()
                && matches!(&o.kind, ObjectKind::Array(items) if end <= items.len())
        };
        if fast_fill && work <= rt.step_budget {
            rt.step_budget -= work;
            let ObjectKind::Array(items) = &mut rt.heap[id.0].kind else {
                unreachable!("fast_fill checked ObjectKind::Array");
            };
            items.fill(start, end, val.clone());
            return Ok(this);
        }
    }
    // A whole-array numeric fill of a plain array (for example
    // `new Array(n).fill(0)`) replaces the payload directly: every position is
    // written, so holes disappear and the numeric shape stays compact.
    if let JsVal::Number(number) = &val
        && start == 0
        && end <= MAX_ELEMENTS
        && end <= rt.step_budget
        && let JsVal::Object(id) = &this
    {
        let id = *id;
        let number = *number;
        let replace = {
            let o = &rt.heap[id.0];
            let total = match &o.kind {
                ObjectKind::Array(items) => items.len().max(o.sparse_len() as usize),
                _ => usize::MAX,
            };
            o.extensible
                && !o.length_readonly
                && !o.sealed_elements
                && !o.frozen_elements
                && o.props.is_empty()
                && !o.has_holes()
                && end == total
                && !prototype_may_intercept_index(rt, id)
        };
        if replace {
            rt.step_budget -= end;
            let o = &mut rt.heap[id.0];
            if let ObjectKind::Array(items) = &mut o.kind {
                *items = ArrayPayload::filled_number(end, number);
            }
            o.set_sparse_len(0);
            return Ok(this);
        }
    }
    for i in start..end {
        rt.check_budget()?;
        write(rt, &this, i, Some(val.clone()))?
    }
    Ok(this)
}
pub(super) fn install(rt: &mut JsRuntime) {
    let p = rt.array_proto;
    let fns: [(&str, NativeFn); 10] = [
        ("forEach", |rt, t, a| iterate(rt, t, a, Op::ForEach)),
        ("map", |rt, t, a| iterate(rt, t, a, Op::Map)),
        ("filter", |rt, t, a| iterate(rt, t, a, Op::Filter)),
        ("some", |rt, t, a| iterate(rt, t, a, Op::Some)),
        ("every", |rt, t, a| iterate(rt, t, a, Op::Every)),
        ("flatMap", |rt, t, a| iterate(rt, t, a, Op::FlatMap)),
        ("find", |rt, t, a| iterate(rt, t, a, Op::Find)),
        ("findIndex", |rt, t, a| iterate(rt, t, a, Op::FindIndex)),
        ("findLast", |rt, t, a| iterate(rt, t, a, Op::FindLast)),
        ("findLastIndex", |rt, t, a| {
            iterate(rt, t, a, Op::FindLastIndex)
        }),
    ];
    for (name, func) in fns {
        rt.set_native_method(p, name, func);
    }
    rt.set_native_method(p, "fill", fill);
    let blocked = rt.alloc_obj(None, ObjectKind::Ordinary);
    for name in "at copyWithin entries fill find findIndex findLast findLastIndex flat flatMap includes keys toReversed toSorted toSpliced values".split_ascii_whitespace(){
        rt.set_prop_raw(blocked,name,JsVal::Bool(true));
    }
    rt.set_hidden(p, "@@unscopables", JsVal::Object(blocked));
    rt.heap[p.0]
        .props
        .get_mut("@@unscopables")
        .unwrap()
        .writable = false;
    join::install(rt);
    install_mutations(rt);
}

// Standard array mutation methods also work on array-like receivers. Keep
// holes distinct from actual undefined values and honor property attributes.
pub(super) fn length(rt: &mut JsRuntime, target: &JsVal) -> Result<usize, JsVal> {
    let n = to_length(rt, target)?;
    valid_length(rt, n as f64)
}
pub(super) fn to_length(rt: &mut JsRuntime, target: &JsVal) -> Result<usize, JsVal> {
    if let JsVal::Object(id) = target
        && let o = &rt.heap[id.0]
        && let ObjectKind::Array(items) = &o.kind
        && o.props.is_empty()
    {
        return Ok(items.len().max(o.sparse_len() as usize));
    }
    let value = rt.get_prop(target, "length")?;
    Ok(rt
        .number_checked(&value)?
        .floor()
        .max(0.)
        .min(9_007_199_254_740_991.) as usize)
}
fn element(rt: &mut JsRuntime, target: &JsVal, i: usize) -> Result<Option<JsVal>, JsVal> {
    let JsVal::Object(id) = target else {
        return rt.get_prop(target, &i.to_string()).map(Some);
    };
    if let ObjectKind::Array(items) = &rt.heap[id.0].kind
        && rt.heap[id.0].props.is_empty()
    {
        if i < items.len() && rt.heap[id.0].array_holes().binary_search(&i).is_err() {
            return Ok(Some(items.get(i).unwrap()));
        }
    }
    // HasProperty is observable on proxies. A resizable view may also
    // lose indices between two callback invocations.
    let key = i.to_string();
    if !rt.has_property(*id, &key)? {
        return Ok(None);
    }
    rt.get_prop(target, &key).map(Some)
}
fn put(rt: &mut JsRuntime, target: &JsVal, k: &str, v: JsVal) -> Result<(), JsVal> {
    rt.write_property(target, k, v, true, true)
}
fn write(rt: &mut JsRuntime, target: &JsVal, i: usize, value: Option<JsVal>) -> Result<(), JsVal> {
    let key = i.to_string();
    if let Some(v) = value {
        put(rt, target, &key, v)
    } else if let JsVal::Object(id) = target
        && rt.checked_delete(*id, &key)?
    {
        Ok(())
    } else {
        Err(rt.throw_str("TypeError: Cannot delete array element"))
    }
}
fn resize(rt: &mut JsRuntime, target: &JsVal, n: usize) -> Result<(), JsVal> {
    put(rt, target, "length", JsVal::Number(n as f64))
}
fn sparse(rt: &mut JsRuntime, items: Vec<JsVal>, holes: Vec<usize>) -> JsVal {
    let id = rt.alloc_array(items);
    rt.heap[id.0].set_array_holes(holes);
    JsVal::Object(id)
}
fn slice(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let this = receiver(rt, this)?;
    let n = to_length(rt, &this)?;
    let start = position(rt, args.first(), n, 0)?;
    let end = position(rt, args.get(1), n, n)?;
    let mut output = Output::new(rt, &this, end.saturating_sub(start))?;
    output.copy(rt, &this, start, end)?;
    output.finish(rt, true)
}
fn position(
    rt: &mut JsRuntime,
    arg: Option<&JsVal>,
    len: usize,
    default: usize,
) -> Result<usize, JsVal> {
    let Some(value) = arg.filter(|v| !matches!(v, JsVal::Undefined)) else {
        return Ok(default);
    };
    let n = rt.number_checked(value)?.trunc();
    Ok(if n < 0. {
        (n + len as f64).max(0.) as usize
    } else {
        (n as usize).min(len)
    })
}
fn splice(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], copy: bool) -> ValueResult {
    let target = receiver(rt, this)?;
    let n = to_length(rt, &target)?;
    let start = position(rt, args.first(), n, 0)?;
    let count = match args.len() {
        0 => 0,
        1 => n - start,
        _ => (rt.number_checked(&args[1])? as usize).min(n - start),
    };
    let insert = args.get(2..).unwrap_or(&[]);
    let total = n - count + insert.len();
    if total > 9_007_199_254_740_991 {
        return Err(rt.throw_str("TypeError: array is too long"));
    }
    if copy {
        valid_length(rt, total as f64)?;
        let mut values = Vec::with_capacity(total);
        for i in 0..start {
            values.push(rt.get_computed(&target, JsVal::Number(i as f64))?)
        }
        values.extend_from_slice(insert);
        for i in start + count..n {
            values.push(rt.get_computed(&target, JsVal::Number(i as f64))?)
        }
        return Ok(JsVal::Object(rt.alloc_array(values)));
    }
    let mut removed = Output::new(rt, &target, count)?;
    removed.copy(rt, &target, start, start + count)?;
    let previous = removed.finish(rt, true)?;
    move_items(rt, &target, n, start, count, insert)?;
    Ok(previous)
}
fn move_items(
    rt: &mut JsRuntime,
    this: &JsVal,
    n: usize,
    start: usize,
    count: usize,
    insert: &[JsVal],
) -> Result<(), JsVal> {
    let add = insert.len();
    let total = n - count + add;
    if total > 9_007_199_254_740_991 {
        return Err(rt.throw_str("TypeError: array is too long"));
    }
    if total <= MAX_ELEMENTS
        && let &JsVal::Object(id) = this
        && (add <= count || !prototype_may_intercept_index(rt, id))
        && let o = &mut rt.heap[id.0]
        && o.extensible
        && !o.length_readonly
        && !o.sealed_elements
        && !o.frozen_elements
        && o.sparse_len() == 0
        && o.props.is_empty()
        && !o.has_holes()
        && let ObjectKind::Array(a) = &mut o.kind
        && a.len() == n
    {
        // Numeric payloads keep their compact representation when every
        // inserted value is a number; anything else promotes to `Values`.
        if a.splice_dense(start, count, insert) {
            return Ok(());
        }
        a.as_vec_mut()
            .splice(start..start + count, insert.iter().cloned());
        return Ok(());
    }
    if add < count {
        for i in start + count..n {
            rt.check_budget()?;
            let v = element(rt, this, i)?;
            write(rt, this, i - count + add, v)?
        }
        for i in (total..n).rev() {
            rt.check_budget()?;
            write(rt, this, i, None)?
        }
    } else if add > count {
        for i in (start + count..n).rev() {
            rt.check_budget()?;
            let v = element(rt, this, i)?;
            write(rt, this, i - count + add, v)?
        }
    }
    for (i, v) in insert.iter().enumerate() {
        write(rt, this, start + i, Some(v.clone()))?
    }
    resize(rt, this, total)
}
/// Append to a dense intrinsic array in place when no own descriptor or
/// prototype link can observe or intercept the new indices. Returns `None`
/// for any exotic shape and preserves the generic property path.
fn dense_push(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal], n: usize) -> Option<JsVal> {
    let JsVal::Object(id) = this else {
        return None;
    };
    let end = n.checked_add(args.len())?;
    if args.is_empty() || end > MAX_ELEMENTS {
        return None;
    }
    {
        let o = &rt.heap[id.0];
        let ObjectKind::Array(items) = &o.kind else {
            return None;
        };
        if !o.extensible
            || o.length_readonly
            || o.sealed_elements
            || o.frozen_elements
            || !o.props.is_empty()
            || o.has_holes()
            || o.sparse_len() != 0
            || items.len() != n
        {
            return None;
        }
        // OrdinarySet inspects the prototype chain only up to the first own
        // property: an inherited accessor or non-writable data property
        // intercepts or rejects the new index, while a writable data property
        // is shadowed by the own element created on the receiver.
        let proto = o.proto();
        for i in n..end {
            let key = i.to_string();
            let mut depth = 0usize;
            let mut cur = proto;
            while let Some(pid) = cur {
                let p = &rt.heap[pid.0];
                if !matches!(p.kind, ObjectKind::Ordinary | ObjectKind::Array(_)) {
                    return None;
                }
                if let Some(slot) = rt.own_slot(pid, &key) {
                    if slot.accessor || !slot.writable {
                        return None;
                    }
                    break;
                }
                depth += 1;
                if depth > 256 {
                    return None;
                }
                cur = p.proto();
            }
        }
    }
    let o = &mut rt.heap[id.0];
    let ObjectKind::Array(items) = &mut o.kind else {
        return None;
    };
    for value in args {
        items.push_value(value.clone());
    }
    Some(JsVal::Number(end as f64))
}
fn push(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let this = receiver(rt, this)?;
    let n = to_length(rt, &this)?;
    let end = n + args.len();
    if end > 9_007_199_254_740_991 {
        return Err(rt.throw_str("TypeError: array is too long"));
    }
    if let Some(length) = dense_push(rt, &this, args, n) {
        return Ok(length);
    }
    for (i, v) in args.iter().enumerate() {
        write(rt, &this, n + i, Some(v.clone()))?;
    }
    resize(rt, &this, end)?;
    Ok(JsVal::Number(end as f64))
}
fn pop(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let this = receiver(rt, this)?;
    let n = to_length(rt, &this)?;
    if n == 0 {
        resize(rt, &this, 0)?;
        return Ok(JsVal::Undefined);
    }
    let value = rt.get_computed(&this, JsVal::Number((n - 1) as f64))?;
    // A plain dense array has no observable delete: removing the last element
    // is just shortening its payload, which keeps numeric arrays compact. If
    // `resize_to` cannot shorten (sealed/non-configurable cases are excluded
    // above), fall back to the observable delete + length update.
    if let JsVal::Object(id) = &this
        && let o = &mut rt.heap[id.0]
        && matches!(o.kind, ObjectKind::Array(_))
        && !o.length_readonly
        && !o.sealed_elements
        && !o.frozen_elements
        && o.props.is_empty()
        && o.array_holes().last().is_none_or(|&hole| hole < n - 1)
    {
        let resized = resize_to(o, n - 1);
        debug_assert!(resized, "plain dense pop must shorten the array length");
        if resized {
            return Ok(value);
        }
    }
    write(rt, &this, n - 1, None)?;
    resize(rt, &this, n - 1)?;
    Ok(value)
}
fn reverse(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let this = receiver(rt, this)?;
    let n = to_length(rt, &this)?;
    if let JsVal::Object(id) = this
        && let o = &mut rt.heap[id.0]
        && o.extensible
        && o.props.is_empty()
        && !o.has_holes()
        && let ObjectKind::Array(a) = &mut o.kind
        && a.len() == n
    {
        a.reverse();
    } else {
        for i in 0..n / 2 {
            rt.check_budget()?;
            let k = n - 1 - i;
            let left = element(rt, &this, i)?;
            let right = element(rt, &this, k)?;
            if left.is_some() || right.is_some() {
                write(rt, &this, i, right)?;
                write(rt, &this, k, left)?;
            }
        }
    }
    Ok(this)
}
fn copy_within(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let this = receiver(rt, this)?;
    let n = to_length(rt, &this)?;
    let to = position(rt, args.first(), n, 0)?;
    let start = position(rt, args.get(1), n, 0)?;
    let end = position(rt, args.get(2), n, n)?;
    let count = (n - to).min(end.saturating_sub(start));
    for i in 0..count {
        rt.check_budget()?;
        let k = if start < to { count - 1 - i } else { i };
        let v = element(rt, &this, start + k)?;
        write(rt, &this, to + k, v)?;
    }
    Ok(this)
}
fn reduce(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], right: bool) -> ValueResult {
    let this = receiver(rt, this)?;
    let n = to_length(rt, &this)?;
    let Some(&JsVal::Object(cb)) = args
        .first()
        .filter(|v| matches!(v,JsVal::Object(id) if rt.is_callable(*id)))
    else {
        return Err(rt.throw_str("TypeError: reduce requires a callback"));
    };
    let mut result = args.get(1).cloned();
    for i in 0..n {
        if n > MAX_ELEMENTS || i % 128 == 0 {
            rt.check_budget()?
        }
        let k = if right { n - 1 - i } else { i };
        let Some(v) = element(rt, &this, k)? else {
            continue;
        };
        result = Some(if let Some(prev) = result {
            rt.call_function(
                cb,
                JsVal::Undefined,
                &[prev, v, JsVal::Number(k as f64), this.clone()],
            )?
        } else {
            v
        });
    }
    result.ok_or_else(|| rt.throw_str("TypeError: Reduce of empty array with no initial value"))
}
fn flat(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let this = receiver(rt, this)?;
    let n = to_length(rt, &this)?;
    let depth = match args.first() {
        None | Some(JsVal::Undefined) => 1,
        Some(v) => rt.number_checked(v)? as usize,
    };
    let mut out = Output::new(rt, &this, 0)?;
    let mut stack = vec![(this, 0, n, depth)];
    let mut budget = MAX_ELEMENTS * 2;
    while let Some((target, i, n, depth)) = stack.pop() {
        if i >= n {
            continue;
        }
        if budget == 0 || stack.len() > 65536 {
            return Err(rt.throw_str("RangeError: Array limit exceeded"));
        }
        budget -= 1;
        let item = element(rt, &target, i)?;
        stack.push((target, i + 1, n, depth));
        let Some(v) = item else { continue };
        if depth > 0 && rt.array_brand(&v)? {
            let len = to_length(rt, &v)?;
            stack.push((v, 0, len, depth - 1));
        } else {
            out.add(rt, Some(v))?
        }
    }
    out.finish(rt, false)
}
// A plain array with no indexed accessors or inherited entries has no
// observable property operations during this scan. Linear hole cursors
// avoid repeated string allocation and binary searches on sparse arrays.
fn plain_search(rt: &JsRuntime, target: &JsVal, end: usize) -> Option<ObjId> {
    let JsVal::Object(id) = *target else {
        return None;
    };
    let obj = &rt.heap[id.0];
    let ObjectKind::Array(items) = &obj.kind else {
        return None;
    };
    if end > items.len() || obj.props.iter().any(|(k, _)| index(k).is_some()) {
        return None;
    }
    if !obj.has_holes() {
        return Some(id);
    }
    let mut parent = obj.proto();
    for _ in 0..8 {
        let Some(next) = parent else { return Some(id) };
        let obj = &rt.heap[next.0];
        match &obj.kind {
            ObjectKind::Ordinary => {}
            ObjectKind::Array(a) if a.is_empty() => {}
            _ => return None,
        }
        if obj.props.iter().any(|(k, _)| index(k).is_some()) {
            return None;
        }
        parent = obj.proto();
    }
    None
}
fn search(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    last: bool,
    includes: bool,
) -> ValueResult {
    let len = rt.get_prop(&this, "length")?;
    let n = rt
        .number_checked(&len)?
        .floor()
        .max(0.)
        .min(9_007_199_254_740_991.) as usize;
    let needle = args.first().unwrap_or(&JsVal::Undefined);
    let mut from = if n > 0
        && let Some(v) = args.get(1)
    {
        rt.number_checked(v)?.trunc()
    } else if last {
        n as f64
    } else {
        0.
    };
    if from.is_nan() {
        from = 0.;
    }
    if from < 0. {
        from += n as f64;
    }
    let (start, end) = if last {
        (0, ((from + 1.) as usize).min(n))
    } else {
        ((from as usize).min(n), n)
    };
    if start < end
        && let Some(id) = plain_search(rt, &this, end)
    {
        let holes = rt.heap[id.0].array_holes();
        let mut cursor = holes.partition_point(|&k| k < if last { end } else { start });
        for offset in start..end {
            if offset & 255 == 0 {
                rt.check_budget()?;
            }
            let i = if last { end - offset - 1 } else { offset };
            let obj = &rt.heap[id.0];
            let ObjectKind::Array(items) = &obj.kind else {
                unreachable!()
            };
            let holes = obj.array_holes();
            let hole = if last {
                if cursor > 0 && holes[cursor - 1] == i {
                    cursor -= 1;
                    true
                } else {
                    false
                }
            } else if holes.get(cursor) == Some(&i) {
                cursor += 1;
                true
            } else {
                false
            };
            let hit = if hole {
                includes && matches!(needle, JsVal::Undefined)
            } else {
                let v = items.get(i).unwrap();
                v.strict_eq(needle)
                    || includes
                        && matches!((&v,needle),(JsVal::Number(a),JsVal::Number(b)) if a.is_nan()&&b.is_nan())
            };
            if hit {
                return Ok(if includes {
                    JsVal::Bool(true)
                } else {
                    JsVal::Number(i as f64)
                });
            }
        }
        return Ok(if includes {
            JsVal::Bool(false)
        } else {
            JsVal::Number(-1.)
        });
    }
    for offset in start..end {
        rt.check_budget()?;
        let i = if last { end - offset - 1 } else { offset };
        // includes reads every position. indexOf/lastIndexOf must
        // first check for a property, observable on sparse proxies.
        let v = if includes {
            rt.get_computed(&this, JsVal::Number(i as f64))?
        } else if let Some(v) = element(rt, &this, i)? {
            v
        } else {
            continue;
        };
        if v.strict_eq(needle)
            || includes
                && matches!((&v,needle),(JsVal::Number(a),JsVal::Number(b)) if a.is_nan()&&b.is_nan())
        {
            return Ok(if includes {
                JsVal::Bool(true)
            } else {
                JsVal::Number(i as f64)
            });
        }
    }
    Ok(if includes {
        JsVal::Bool(false)
    } else {
        JsVal::Number(-1.)
    })
}
// A user comparator can throw, mutate its receiver, or be inconsistent.
// Merge bounded runs so no comparison can panic a Rust sort or loop forever.
/// Stable merge sort over natural runs. Scripts can throw or mutate the
/// input while comparing. Work on the captured values, and do not assume
/// the comparator defines a total order.
pub(super) fn sort_by_callback(
    rt: &mut JsRuntime,
    items: &mut Vec<JsVal>,
    f: ObjId,
) -> Result<(), JsVal> {
    fn compare(
        rt: &mut JsRuntime,
        f: ObjId,
        x: &JsVal,
        y: &JsVal,
    ) -> Result<std::cmp::Ordering, JsVal> {
        rt.check_budget()?;
        let result = rt.call_function(f, JsVal::Undefined, &[x.clone(), y.clone()])?;
        let n = rt.number_checked(&result)?;
        Ok(n.partial_cmp(&0.).unwrap_or(std::cmp::Ordering::Equal))
    }
    let n = items.len();
    if n < 2 {
        return Ok(());
    }
    let mut ends = Vec::new();
    let mut start = 0;
    while start < n {
        let mut end = start + 1;
        let mut order = std::cmp::Ordering::Equal;
        // Preserve stability when reversing a descending run with ties.
        let mut equal_start = start;
        while end < n {
            let cmp = compare(rt, f, &items[end - 1], &items[end])?;
            if !cmp.is_eq() {
                if !order.is_eq() && order != cmp {
                    break;
                }
                order = cmp;
                if order.is_gt() && equal_start + 1 < end {
                    items[equal_start..end].reverse();
                }
                equal_start = end;
            }
            end += 1;
        }
        if order.is_gt() {
            items[equal_start..end].reverse();
            items[start..end].reverse();
        }
        ends.push(end);
        start = end;
    }
    if ends.len() <= 1 {
        return Ok(());
    }
    let mut tmp = Vec::with_capacity(n);
    while ends.len() > 1 {
        let mut base = 0;
        let runs = ends.len();
        for i in (0..runs).step_by(2) {
            let mid = ends[i];
            let end = ends.get(i + 1).copied().unwrap_or(mid);
            let (mut left, mut right) = items[base..end].split_at(mid - base);
            while !left.is_empty() && !right.is_empty() {
                if compare(rt, f, &left[0], &right[0])?.is_gt() {
                    tmp.push(right[0].clone());
                    right = &right[1..];
                } else {
                    tmp.push(left[0].clone());
                    left = &left[1..];
                }
            }
            tmp.extend_from_slice(left);
            tmp.extend_from_slice(right);
            ends[i / 2] = end;
            base = end;
        }
        ends.truncate(runs.div_ceil(2));
        std::mem::swap(items, &mut tmp);
        tmp.clear();
    }
    Ok(())
}

pub(super) fn sort(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], copy: bool) -> ValueResult {
    let compare = match args.first() {
        None | Some(JsVal::Undefined) => None,
        Some(&JsVal::Object(f))
            if matches!(
                rt.heap[f.0].kind,
                ObjectKind::Function(_) | ObjectKind::Proxy { .. }
            ) =>
        {
            Some(f)
        }
        _ => {
            return Err(
                rt.throw_str("TypeError: The comparison function must be a function or undefined")
            );
        }
    };
    let this = receiver(rt, this)?;
    let n = length(rt, &this)?;
    let mut items = Vec::with_capacity(n);
    let mut undef = 0;
    for i in 0..n {
        match if copy {
            Some(rt.get_computed(&this, JsVal::Number(i as f64))?)
        } else {
            element(rt, &this, i)?
        } {
            Some(JsVal::Undefined) => undef += 1,
            None if copy => undef += 1,
            None => {}
            Some(v) => items.push(v),
        }
    }
    if let Some(f) = compare {
        sort_by_callback(rt, &mut items, f)?;
    } else {
        let mut pairs = Vec::with_capacity(items.len());
        let mut total = 0usize;
        for item in items {
            let name = rt.checked_text(&item)?;
            total += name.len();
            if total > 32 * 1024 * 1024 {
                return Err(rt.throw_str("RangeError: Array sort size limit"));
            }
            pairs.push((name, item));
        }
        pairs.sort_by(|a, b| a.0.units().cmp(b.0.units()));
        items = pairs.into_iter().map(|(_, v)| v).collect();
    }
    items.resize(items.len() + undef, JsVal::Undefined);
    if copy {
        return Ok(JsVal::Object(rt.alloc_array(items)));
    }
    let kept = items.len();
    for (i, v) in items.into_iter().enumerate() {
        write(rt, &this, i, Some(v))?;
    }
    for i in kept..n {
        write(rt, &this, i, None)?;
    }
    Ok(this)
}
fn install_mutations(rt: &mut JsRuntime) {
    let proto = rt.array_proto;
    rt.set_native_method(proto, "push", push);
    rt.set_native_method(proto, "pop", pop);
    rt.set_native_method(proto, "splice", |rt, t, args| splice(rt, t, args, false));
    rt.set_native_method(proto, "slice", slice);
    rt.set_native_method(proto, "concat", species::concat);
    rt.set_native_method(proto, "reverse", reverse);
    rt.set_native_method(proto, "copyWithin", copy_within);
    rt.set_native_method(proto, "flat", flat);
    rt.set_native_method(proto, "reduce", |rt, t, a| reduce(rt, t, a, false));
    rt.set_native_method(proto, "reduceRight", |rt, t, a| reduce(rt, t, a, true));
    rt.set_native_method(proto, "sort", |rt, t, a| sort(rt, t, a, false));
    rt.set_native_method(proto, "toSorted", |rt, t, a| sort(rt, t, a, true));
    rt.set_native_method(proto, "indexOf", |rt, t, a| search(rt, t, a, false, false));
    rt.set_native_method(proto, "lastIndexOf", |rt, t, a| {
        search(rt, t, a, true, false)
    });
    rt.set_native_method(proto, "includes", |rt, t, a| search(rt, t, a, false, true));
    rt.set_native_method(proto, "shift", |rt, t, _| {
        let obj = receiver(rt, t)?;
        let n = to_length(rt, &obj)?;
        let first = if n > 0 {
            rt.get_prop(&obj, "0")?
        } else {
            JsVal::Undefined
        };
        move_items(rt, &obj, n, 0, n.min(1), &[])?;
        Ok(first)
    });
    rt.set_native_method(proto, "unshift", |rt, t, args| {
        let obj = receiver(rt, t)?;
        let n = to_length(rt, &obj)?;
        move_items(rt, &obj, n, 0, 0, args)?;
        Ok(JsVal::Number((n + args.len()) as f64))
    });
    rt.set_native_method(proto, "toSpliced", |rt, t, args| splice(rt, t, args, true));
    rt.set_native_method(proto, "with", |rt, this, args| {
        let n = length(rt, &this)?;
        let i = rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?;
        let i = if i.is_nan() { 0. } else { i.trunc() };
        let i = if i < 0. { i + n as f64 } else { i };
        if !(0.0..n as f64).contains(&i) {
            return Err(rt.throw_str("RangeError: Invalid array index"));
        }
        let replacement = args.get(1).unwrap_or(&JsVal::Undefined);
        let mut items = Vec::with_capacity(n);
        for index in 0..n {
            // The replaced element is never read, even if it has a getter.
            items.push(if index == i as usize {
                replacement.clone()
            } else {
                rt.get_prop(&this, &index.to_string())?
            });
        }
        Ok(JsVal::Object(rt.alloc_array(items)))
    });
}
