//! JavaScript arrays have a uint32 length independent of allocated storage.
//! Dense prefixes use the usual vector. Distant indices use ordinary
//! property slots until writes reach them. Gaps never require a bitmap.
use super::*;

fn invalid(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("RangeError: Invalid array length")
}
pub(in crate::vm) fn construct(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ValueResult {
    if let [JsVal::Number(n)] = args {
        if (*n as u32) as f64 != *n {
            return Err(invalid(rt));
        }
        let id = rt.alloc_array(Vec::new());
        rt.heap[id.0].set_sparse_len(*n as u32);
        Ok(JsVal::Object(id))
    } else {
        Ok(JsVal::Object(rt.alloc_array(args.to_vec())))
    }
}

// ArraySetLength performs both ToUint32 and ToNumber. User code may
// execute twice, change the array, or throw during either conversion.
fn converted(rt: &mut JsRuntime, v: &JsVal) -> Result<u32, JsVal> {
    let first = rt.number_checked(v)?;
    let n = first.trunc().rem_euclid(4294967296.) as u32;
    if rt.number_checked(v)? != n as f64 {
        return Err(invalid(rt));
    }
    Ok(n)
}
pub(in crate::vm) fn define_length(
    rt: &mut JsRuntime,
    id: ObjId,
    desc: &descriptor::Descriptor,
) -> Result<bool, JsVal> {
    let mut d = desc.clone();
    if let Some(value) = &d.value {
        d.value = Some(JsVal::Number(converted(rt, value)? as f64));
    }
    let previous = rt.own_slot(id, "length");
    let Some(slot) = d.merge(previous.as_ref(), false) else {
        return Ok(false);
    };
    let JsVal::Number(n) = slot.value else {
        return Ok(false);
    };
    let ok = resize_to(&mut rt.heap[id.0], n as usize);
    rt.heap[id.0].length_readonly = !slot.writable;
    Ok(ok)
}

pub(in crate::vm) fn assign_length(
    rt: &mut JsRuntime,
    id: ObjId,
    v: &JsVal,
) -> Result<bool, JsVal> {
    let n = converted(rt, v)?;
    let o = &mut rt.heap[id.0];
    if o.length_readonly {
        return Ok(false);
    }
    Ok(resize_to(o, n as usize))
}

pub(in crate::vm) fn resize_to(o: &mut JsObject, requested: usize) -> bool {
    let items_len = match &o.kind {
        ObjectKind::Array(items) => items.len(),
        _ => return false,
    };
    let old = items_len.max(o.sparse_len() as usize);
    let mut end = requested;
    if requested < old {
        // Conceptually delete from the highest index down. If an index
        // cannot be removed the new length is exactly that index plus one.
        if o.sealed_elements {
            let holes = o.array_holes();
            if let Some(i) = (requested..items_len)
                .rev()
                .find(|i| holes.binary_search(i).is_err())
            {
                end = i + 1
            }
        }
        for (key, slot) in &o.props {
            if !slot.configurable
                && let Some(i) = index(key)
                && i >= end
            {
                end = i + 1
            }
        }
        o.props.retain(|key, _| index(key).is_none_or(|i| i < end));
        if let Some(s) = o.sparse.as_deref_mut() {
            let keep = s.holes.partition_point(|&i| i < end);
            s.holes.truncate(keep);
        }
        if let ObjectKind::Array(items) = &mut o.kind {
            items.truncate(end);
        }
    }
    let final_len = match &o.kind {
        ObjectKind::Array(items) => items.len(),
        _ => 0,
    };
    o.set_sparse_len(if end > final_len { end as u32 } else { 0 });
    end == requested
}

pub(in crate::vm) fn set_index(
    rt: &mut JsRuntime,
    id: ObjId,
    key: &str,
    value: &JsVal,
) -> Result<bool, JsVal> {
    let Some(i) = index(key) else {
        return Ok(false);
    };
    let o = &mut rt.heap[id.0];
    let cur_len = match &o.kind {
        ObjectKind::Array(items) => items.len(),
        _ => return Ok(false),
    };
    if i >= cur_len {
        if i >= MAX_ELEMENTS || i - cur_len > 64 || i > cur_len && !o.props.is_empty() {
            if o.props.len() >= MAX_ELEMENTS && !o.props.contains_key(key) {
                return Err(rt.throw_str("RangeError: array element limit exceeded"));
            }
            let next_sparse = o.sparse_len().max(i as u32 + 1);
            o.set_sparse_len(next_sparse);
            if !o.props.contains_key(key) {
                o.put(key, PropSlot::data(value.clone()))
            }
            return Ok(true);
        }
        if cur_len < i {
            o.array_holes_mut().extend(cur_len..i);
        }
        if let ObjectKind::Array(items) = &mut o.kind {
            if i == cur_len {
                items.push_value(value.clone());
            } else {
                items.resize(i + 1, JsVal::Undefined);
                items.set_value(i, value.clone());
            }
        }
        if i + 1 >= o.sparse_len() as usize {
            o.set_sparse_len(0);
        }
        return Ok(true);
    }
    if let Some(s) = o.sparse.as_deref_mut()
        && let Ok(at) = s.holes.binary_search(&i)
    {
        s.holes.remove(at);
        if s.len == 0 && s.holes.is_empty() {
            o.sparse = None;
        }
    }
    if let ObjectKind::Array(items) = &mut o.kind {
        items.set_value(i, value.clone());
    }
    Ok(true)
}
