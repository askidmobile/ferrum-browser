//! Keyset cursors seek in the transaction's live table. Deletion, insertion
//! and index updates are observed even while a request object is reused.
use super::*;

pub(super) fn open(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], values: bool) -> ResultVal {
    let source = receiver(rt, this)?;
    let direction = requests::direction(rt, arg(args, 1))?;
    let s = requests::resolve(rt, source)?;
    let range = Range::query(rt, arg(args, 0), false)?;
    handles::active(rt, &s, false)?;
    let cursor = instance(
        rt,
        if values {
            "IDBCursorWithValue"
        } else {
            "IDBCursor"
        },
    );
    let JsVal::Object(request) = requests::queue(
        rt,
        &s,
        source,
        None,
        Action::Iterate {
            cursor,
            seek: None,
            skip: 0,
        },
    )?
    else {
        unreachable!()
    };
    rt.indexed.cursors.insert(
        cursor,
        Cursor {
            source,
            request,
            range,
            direction,
            values,
            position: None,
            ready: false,
            key: JsVal::Undefined,
            primary: JsVal::Undefined,
            value: JsVal::Undefined,
        },
    );
    Ok(JsVal::Object(request))
}
pub(super) fn execute(
    rt: &mut JsRuntime,
    tx: ObjId,
    id: ObjId,
    store: u64,
    index: Option<u64>,
    seek: Option<Seek>,
    skip: usize,
) -> ResultVal {
    let c = &rt.indexed.cursors[&id];
    let db = rt.indexed.transactions[&tx].image.as_ref().unwrap();
    let hit = db
        .table(store)
        .and_then(|t| {
            t.select(
                index,
                &c.range,
                c.direction,
                seek.as_ref(),
                skip,
                1,
                c.values,
            )
        })
        .map_err(|e| error(rt, e))?
        .pop();
    let Some(hit) = hit else {
        let c = rt.indexed.cursors.get_mut(&id).unwrap();
        c.position = None;
        c.ready = false;
        c.key = JsVal::Undefined;
        c.primary = JsVal::Undefined;
        c.value = JsVal::Undefined;
        return Ok(JsVal::Null);
    };
    let value = if rt.indexed.cursors[&id].values {
        requests::restore(rt, &hit.packet)?
    } else {
        JsVal::Undefined
    };
    let key = hit.key.js(rt);
    let pk = hit.pk.js(rt);
    let c = rt.indexed.cursors.get_mut(&id).unwrap();
    c.key = key;
    c.primary = pk;
    c.value = value;
    c.position = Some((hit.key, hit.pk));
    c.ready = true;
    Ok(JsVal::Object(id))
}
fn checked(rt: &mut JsRuntime, id: ObjId, write: bool) -> Result<Source, JsVal> {
    let Some(c) = rt.indexed.cursors.get(&id) else {
        return Err(illegal(rt));
    };
    let src = rt.indexed.sources[&c.source].clone();
    let (ready, values) = (c.ready, c.values);
    let t = &rt.indexed.transactions[&src.tx];
    if !t.active || !t.alive() {
        return Err(error(rt, "TransactionInactiveError"));
    }
    handles::active(rt, &src, write)?;
    if !ready || write && !values {
        return Err(error(rt, "InvalidStateError"));
    }
    Ok(src)
}
enum Move {
    Next,
    Advance,
    Primary,
}
fn step(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], how: Move) -> ResultVal {
    let id = receiver(rt, this)?;
    let skip = if matches!(how, Move::Advance) {
        required(rt, args, 1)?;
        let count = unsigned(rt, &args[0], 4294967296.)?;
        if count == 0 {
            return Err(rt.throw_str("TypeError: advance count must be positive"));
        }
        count as usize - 1
    } else {
        0
    };
    if matches!(how, Move::Primary) {
        required(rt, args, 2)?;
        if let Some(c) = rt.indexed.cursors.get(&id) {
            let src = &rt.indexed.sources[&c.source];
            let t = &rt.indexed.transactions[&src.tx];
            if !t.active || !t.alive() {
                return Err(error(rt, "TransactionInactiveError"));
            }
            if !src.exists(t) {
                return Err(error(rt, "InvalidStateError"));
            }
            if src.index.is_none() || c.direction.unique() {
                return Err(error(rt, "InvalidAccessError"));
            }
        }
    }
    let s = checked(rt, id, false)?;
    let c = &rt.indexed.cursors[&id];
    let (source, request, dir) = (c.source, c.request, c.direction);
    let (key, pk) = c.position.clone().unwrap();
    let forward = |ok: std::cmp::Ordering| {
        if dir.reverse() {
            ok.is_lt()
        } else {
            ok.is_gt()
        }
    };
    let seek = match how {
        Move::Next if !matches!(arg(args, 0), JsVal::Undefined) => {
            let k = key::convert(rt, &args[0])?;
            if !forward(k.cmp(&key)) {
                return Err(error(rt, "DataError"));
            }
            Seek {
                key: k,
                pk: None,
                after: false,
            }
        }
        Move::Primary => {
            let k = key::convert(rt, &args[0])?;
            let p = key::convert(rt, &args[1])?;
            if !forward(k.cmp(&key).then_with(|| p.cmp(&pk))) {
                return Err(error(rt, "DataError"));
            }
            Seek {
                key: k,
                pk: Some(p),
                after: false,
            }
        }
        _ => Seek {
            key,
            pk: Some(pk),
            after: true,
        },
    };
    checked(rt, id, false)?;
    requests::queue(
        rt,
        &s,
        source,
        Some(request),
        Action::Iterate {
            cursor: id,
            seek: Some(seek),
            skip,
        },
    )?;
    rt.indexed.cursors.get_mut(&id).unwrap().ready = false;
    Ok(JsVal::Undefined)
}
fn update(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let id = receiver(rt, this)?;
    let src = checked(rt, id, true)?;
    let pk = rt.indexed.cursors[&id].position.as_ref().unwrap().1.clone();
    requests::update(rt, &src, id, pk, &args[0])
}
fn remove(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let id = receiver(rt, this)?;
    let src = checked(rt, id, true)?;
    let pk = rt.indexed.cursors[&id].position.as_ref().unwrap().1.clone();
    requests::queue(rt, &src, id, None, Action::Delete(Range::only(pk)))
}
fn get(rt: &mut JsRuntime, this: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(c) = rt.indexed.cursors.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(match k {
        "source" => JsVal::Object(c.source),
        "request" => JsVal::Object(c.request),
        "direction" => JsVal::str(c.direction.as_str()),
        "key" => c.key.clone(),
        "primaryKey" => c.primary.clone(),
        _ => c.value.clone(),
    })
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, p) = interface(rt, "IDBCursor", false);
    let (_, v) = interface(rt, "IDBCursorWithValue", false);
    rt.heap[v.0].set_proto(Some(p));
    getters!(
        rt,
        p,
        get,
        "key",
        "primaryKey",
        "source",
        "request",
        "direction"
    );
    getters!(rt, v, get, "value");
    rt.set_native_method(p, "continue", |rt, t, a| step(rt, t, a, Move::Next));
    rt.set_native_method(p, "continuePrimaryKey", |rt, t, a| {
        step(rt, t, a, Move::Primary)
    });
    rt.set_native_method(p, "advance", |rt, t, a| step(rt, t, a, Move::Advance));
    rt.set_native_method(p, "update", update);
    rt.set_native_method(p, "delete", remove);
    let (_, record) = interface(rt, "IDBRecord", false);
    getters!(rt, record, record_get, "key", "primaryKey", "value");
}

fn record_get(rt: &mut JsRuntime, this: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(values) = rt.indexed.records.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(values[match k {
        "key" => 0,
        "primaryKey" => 1,
        _ => 2,
    }]
    .clone())
}
