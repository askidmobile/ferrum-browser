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
        rt.heap[id.0].sparse_len = *n as u32;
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

fn resize_to(o: &mut JsObject, requested: usize) -> bool {
    let ObjectKind::Array(items) = &mut o.kind else {
        return false;
    };
    let old = items.len().max(o.sparse_len as usize);
    let mut end = requested;
    if requested < old {
        // Conceptually delete from the highest index down. If an index
        // cannot be removed the new length is exactly that index plus one.
        if o.sealed_elements
            && let Some(i) = (requested..items.len())
                .rev()
                .find(|i| o.array_holes.binary_search(i).is_err())
        {
            end = i + 1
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
        o.array_holes
            .truncate(o.array_holes.partition_point(|&i| i < end));
        items.truncate(end);
    }
    o.sparse_len = if end > items.len() { end as u32 } else { 0 };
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
    let ObjectKind::Array(items) = &mut o.kind else {
        return Ok(false);
    };
    if i >= items.len() {
        if i >= MAX_ELEMENTS || i - items.len() > 64 || i > items.len() && !o.props.is_empty() {
            if o.props.len() >= MAX_ELEMENTS && !o.props.contains_key(key) {
                return Err(rt.throw_str("RangeError: array element limit exceeded"));
            }
            o.sparse_len = o.sparse_len.max(i as u32 + 1);
            if !o.props.contains_key(key) {
                o.put(key, PropSlot::data(value.clone()))
            }
            return Ok(true);
        }
        o.array_holes.extend(items.len()..i);
        items.resize(i + 1, JsVal::Undefined);
        if items.len() >= o.sparse_len as usize {
            o.sparse_len = 0
        }
    } else if let Ok(at) = o.array_holes.binary_search(&i) {
        o.array_holes.remove(at);
    }
    items[i] = value.clone();
    Ok(true)
}
