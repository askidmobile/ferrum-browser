//! Live lists and per-transaction object identity.
use super::*;
use crate::value::PropSlot;

pub(super) fn list(rt: &mut JsRuntime, names: impl Iterator<Item = String>) -> ObjId {
    let id = instance(rt, "DOMStringList");
    refresh(rt, id, names);
    id
}
pub(super) fn refresh(rt: &mut JsRuntime, id: ObjId, names: impl Iterator<Item = String>) {
    let mut values: Vec<_> = names
        .filter_map(|s| match symbols::key(&s) {
            JsVal::Str(s) => Some(s),
            _ => None,
        })
        .collect();
    values.sort_by(|a, b| a.units().cmp(b.units()));
    let values: Vec<_> = values.into_iter().map(JsVal::Str).collect();
    let old = rt.indexed.lists.get(&id).map_or(0, Vec::len);
    let target = &mut rt.heap[id.0];
    for i in values.len()..old {
        target.props.remove(&i.to_string());
    }
    for (i, v) in values.iter().enumerate() {
        target.put(
            &i.to_string(),
            PropSlot {
                writable: false,
                ..PropSlot::data(v.clone())
            },
        )
    }
    rt.indexed.lists.insert(id, values);
}
pub(super) fn refresh_schema(rt: &mut JsRuntime, tx: ObjId) {
    let t = &rt.indexed.transactions[&tx];
    let c = &rt.indexed.connections[&t.db];
    let (db_names, tx_names) = (c.names, t.names);
    let schema = t.schema();
    let names: Vec<_> = schema.stores.iter().map(|s| s.name.clone()).collect();
    let handles: Vec<_> = t
        .sources
        .values()
        .filter_map(|o| {
            let src = rt.indexed.sources.get(o)?;
            let Some(store) = schema.store(src.store) else {
                return Some((*o, src.name.clone(), src.names.map(|n| (n, Vec::new()))));
            };
            let title = if let Some(i) = src.index {
                store.index(i)?.name.clone()
            } else {
                store.name.clone()
            };
            let indexes = src.names.map(|n| {
                (
                    n,
                    store
                        .indexes
                        .iter()
                        .map(|i| i.name.clone())
                        .collect::<Vec<_>>(),
                )
            });
            Some((*o, title, indexes))
        })
        .collect();
    refresh(rt, db_names, names.iter().cloned());
    refresh(rt, tx_names, names.into_iter());
    for (o, title, indexes) in handles {
        rt.indexed.sources.get_mut(&o).unwrap().name = title;
        if let Some((n, items)) = indexes {
            refresh(rt, n, items.into_iter());
        }
    }
}

pub(super) fn source(rt: &mut JsRuntime, tx: ObjId, store: u64, index: Option<u64>) -> ResultVal {
    let t = &rt.indexed.transactions[&tx];
    if !t.alive() {
        return Err(error(rt, "InvalidStateError"));
    }
    let Some(s) = t.store(store) else {
        return Err(error(rt, "NotFoundError"));
    };
    if t.mode != Mode::Upgrade && !t.scope.contains(&store) {
        return Err(error(rt, "NotFoundError"));
    }
    if let Some(o) = t.sources.get(&(store, index)) {
        return Ok(JsVal::Object(*o));
    }
    let mut value = Source {
        tx,
        store,
        index,
        owner: None,
        name: s.name.clone(),
        key_path: JsVal::Null,
        names: None,
        auto: s.auto,
        unique: false,
        multi: false,
    };
    let id = if let Some(i) = index {
        let Some(meta) = s.index(i).cloned() else {
            return Err(error(rt, "NotFoundError"));
        };
        value.name = meta.name;
        value.unique = meta.unique;
        value.multi = meta.multi;
        value.key_path = meta.path.js(rt);
        if let JsVal::Object(owner) = source(rt, tx, store, None)? {
            value.owner = Some(owner);
        }
        instance(rt, "IDBIndex")
    } else {
        let names: Vec<_> = s.indexes.iter().map(|i| i.name.clone()).collect();
        let path = s.path.clone();
        value.names = Some(list(rt, names.into_iter()));
        value.key_path = path.js(rt);
        instance(rt, "IDBObjectStore")
    };
    rt.indexed.sources.insert(id, value);
    rt.indexed
        .transactions
        .get_mut(&tx)
        .unwrap()
        .sources
        .insert((store, index), id);
    Ok(JsVal::Object(id))
}
pub(super) fn resolve(rt: &mut JsRuntime, this: JsVal, index: bool) -> Result<Source, JsVal> {
    let id = receiver(rt, this)?;
    if let Some(s) = rt.indexed.sources.get(&id)
        && s.index.is_some() == index
    {
        Ok(s.clone())
    } else {
        Err(illegal(rt))
    }
}
pub(super) fn active(rt: &mut JsRuntime, src: &Source, write: bool) -> Result<(), JsVal> {
    let t = &rt.indexed.transactions[&src.tx];
    if !src.exists(t) {
        return Err(error(rt, "InvalidStateError"));
    }
    if !t.active || !t.alive() {
        return Err(error(rt, "TransactionInactiveError"));
    }
    if write && t.mode == Mode::Read {
        return Err(error(rt, "ReadOnlyError"));
    }
    Ok(())
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, p) = interface(rt, "DOMStringList", false);
    rt.native_getter(p, "length", "get length", |rt, this, _| {
        let o = receiver(rt, this)?;
        let Some(items) = rt.indexed.lists.get(&o) else {
            return Err(illegal(rt));
        };
        Ok(JsVal::Number(items.len() as f64))
    });
    rt.set_native_method(p, "contains", |rt, this, a| {
        let o = receiver(rt, this)?;
        required(rt, a, 1)?;
        let name = rt.checked_text(&a[0])?;
        let Some(items) = rt.indexed.lists.get(&o) else {
            return Err(illegal(rt));
        };
        Ok(JsVal::Bool(
            items.iter().any(|v| matches!(v,JsVal::Str(s) if s==&name)),
        ))
    });
    rt.set_native_method(p, "item", |rt, this, a| {
        let o = receiver(rt, this)?;
        required(rt, a, 1)?;
        let idx = rt.number_checked(&a[0])?.trunc().rem_euclid(4294967296.) as usize;
        let Some(items) = rt.indexed.lists.get(&o) else {
            return Err(illegal(rt));
        };
        Ok(items.get(idx).cloned().unwrap_or(JsVal::Null))
    });
    let f = rt.heap[rt.array_proto.0].props["@@iterator"].value.clone();
    rt.set_hidden(p, "@@iterator", f);
}
