//! Schema edits have a synchronous view for script and an ordered operation
//! for the transaction. Building an index behind pending writes can still
//! discover a duplicate and roll back the entire upgrade.
use super::*;
use schema::{Index, Store};

pub(super) enum Pending {
    Request(Work),
    Create(Store),
    Drop(u64),
    Index(u64, Index),
    DropIndex(u64, u64),
}
impl Pending {
    pub fn apply(self, db: &mut Database) -> Result<(), &'static str> {
        match self {
            Pending::Create(s) => db.add_store(s),
            Pending::Drop(id) => db.drop_store(id),
            Pending::Index(id, i) => db.add_index(id, i)?,
            Pending::DropIndex(id, i) => db.drop_index(id, i),
            Pending::Request(_) => unreachable!(),
        }
        Ok(())
    }
}
fn edit(rt: &mut JsRuntime, db: ObjId) -> Result<ObjId, JsVal> {
    let Some(c) = rt.indexed.connections.get(&db) else {
        return Err(illegal(rt));
    };
    let Some(tx) = c.upgrade else {
        return Err(error(rt, "InvalidStateError"));
    };
    let t = &rt.indexed.transactions[&tx];
    if !t.active || !t.alive() {
        return Err(error(rt, "TransactionInactiveError"));
    }
    if t.queue.len() >= 32768 {
        return Err(error(rt, "QuotaExceededError"));
    }
    Ok(tx)
}
pub(super) fn create(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let db = receiver(rt, this)?;
    let name = name(rt, &args[0])?;
    let options = arg(args, 1);
    let auto = option(rt, options, "autoIncrement")?.to_bool();
    let field = option(rt, options, "keyPath")?;
    let tx = edit(rt, db)?;
    let path = Path::parse(rt, &field, true)?;
    edit(rt, db)?;
    let t = rt.indexed.transactions.get_mut(&tx).unwrap();
    if t.schema.find(&name).is_some() {
        return Err(error(rt, "ConstraintError"));
    }
    if auto && !path.generated() {
        return Err(error(rt, "InvalidAccessError"));
    }
    if t.schema.stores.len() >= 1024 {
        return Err(error(rt, "QuotaExceededError"));
    }
    let id = t.schema.allocate();
    let s = Store {
        id,
        name,
        path,
        auto,
        indexes: Vec::new(),
    };
    t.schema.stores.push(s.clone());
    t.queue.push_back(Pending::Create(s));
    handles::refresh_schema(rt, tx);
    handles::source(rt, tx, id, None)
}
pub(super) fn remove(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let db = receiver(rt, this)?;
    let name = name(rt, &args[0])?;
    let tx = edit(rt, db)?;
    let t = rt.indexed.transactions.get_mut(&tx).unwrap();
    let Some(id) = t.schema.find(&name) else {
        return Err(error(rt, "NotFoundError"));
    };
    t.schema.stores.retain(|s| s.id != id);
    t.queue.push_back(Pending::Drop(id));
    handles::refresh_schema(rt, tx);
    Ok(JsVal::Undefined)
}
fn versionchange(rt: &mut JsRuntime, s: &Source) -> Result<(), JsVal> {
    let t = &rt.indexed.transactions[&s.tx];
    if t.mode != Mode::Upgrade || !s.exists(t) {
        return Err(error(rt, "InvalidStateError"));
    }
    if !t.active || !t.alive() {
        return Err(error(rt, "TransactionInactiveError"));
    }
    edit(rt, t.db).map(|_| ())
}
fn index(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let n = name(rt, &args[0])?;
    let s = handles::resolve(rt, this, false)?;
    let t = &rt.indexed.transactions[&s.tx];
    if !s.exists(t) || !t.alive() {
        return Err(error(rt, "InvalidStateError"));
    }
    let Some(i) = t
        .store(s.store)
        .and_then(|o| o.indexes.iter().find(|i| i.name == n))
    else {
        return Err(error(rt, "NotFoundError"));
    };
    handles::source(rt, s.tx, s.store, Some(i.id))
}
fn create_index(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 2)?;
    let s = handles::resolve(rt, this, false)?;
    let name = name(rt, &args[0])?;
    let path = Path::parse(rt, &args[1], false);
    let opts = arg(args, 2);
    let multi = option(rt, opts, "multiEntry")?.to_bool();
    let unique = option(rt, opts, "unique")?.to_bool();
    versionchange(rt, &s)?;
    let t = rt.indexed.transactions.get_mut(&s.tx).unwrap();
    let indexes = &t.schema.store(s.store).unwrap().indexes;
    if indexes.iter().any(|i| i.name == name) {
        return Err(error(rt, "ConstraintError"));
    }
    if indexes.len() >= 128 {
        return Err(error(rt, "QuotaExceededError"));
    }
    let path = path?;
    if multi && matches!(path, Path::Compound(_)) {
        return Err(error(rt, "InvalidAccessError"));
    }
    let id = t.schema.allocate();
    let index = Index {
        id,
        name,
        path,
        multi,
        unique,
    };
    t.schema
        .store_mut(s.store)
        .unwrap()
        .indexes
        .push(index.clone());
    t.queue.push_back(Pending::Index(s.store, index));
    handles::refresh_schema(rt, s.tx);
    handles::source(rt, s.tx, s.store, Some(id))
}
fn remove_index(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let n = name(rt, &args[0])?;
    let s = handles::resolve(rt, this, false)?;
    versionchange(rt, &s)?;
    let t = rt.indexed.transactions.get_mut(&s.tx).unwrap();
    let indexes = &mut t.schema.store_mut(s.store).unwrap().indexes;
    let Some(pos) = indexes.iter().position(|i| i.name == n) else {
        return Err(error(rt, "NotFoundError"));
    };
    let id = indexes.remove(pos).id;
    t.queue.push_back(Pending::DropIndex(s.store, id));
    handles::refresh_schema(rt, s.tx);
    Ok(JsVal::Undefined)
}
fn rename(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(src) = rt.indexed.sources.get(&id).cloned() else {
        return Err(illegal(rt));
    };
    let n = name(rt, arg(a, 0))?;
    versionchange(rt, &src)?;
    let schema = &mut rt.indexed.transactions.get_mut(&src.tx).unwrap().schema;
    if let Some(index) = src.index {
        let indexes = &mut schema.store_mut(src.store).unwrap().indexes;
        if indexes.iter().any(|i| i.id != index && i.name == n) {
            return Err(error(rt, "ConstraintError"));
        }
        indexes.iter_mut().find(|i| i.id == index).unwrap().name = n;
    } else {
        if schema.find(&n).is_some_and(|id| id != src.store) {
            return Err(error(rt, "ConstraintError"));
        }
        schema.store_mut(src.store).unwrap().name = n;
    }
    handles::refresh_schema(rt, src.tx);
    Ok(JsVal::Undefined)
}
fn get(rt: &mut JsRuntime, this: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(s) = rt.indexed.sources.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(match k {
        "name" => symbols::key(&s.name),
        "keyPath" => s.key_path.clone(),
        "autoIncrement" => JsVal::Bool(s.auto),
        "unique" => JsVal::Bool(s.unique),
        "multiEntry" => JsVal::Bool(s.multi),
        "transaction" => JsVal::Object(s.tx),
        "objectStore" => object(s.owner),
        _ => object(s.names),
    })
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, store) = interface(rt, "IDBObjectStore", false);
    let (_, index_proto) = interface(rt, "IDBIndex", false);
    getters!(rt, store, get, "autoIncrement", "indexNames", "transaction");
    getters!(rt, index_proto, get, "unique", "multiEntry", "objectStore");
    rt.set_native_method(store, "index", index);
    rt.set_native_method(store, "createIndex", create_index);
    rt.set_native_method(store, "deleteIndex", remove_index);
    rt.set_native_method(store, "put", |rt, t, a| requests::put(rt, t, a, false));
    rt.set_native_method(store, "add", |rt, t, a| requests::put(rt, t, a, true));
    rt.set_native_method(store, "delete", requests::remove);
    rt.set_native_method(store, "clear", requests::clear);
    for p in [store, index_proto] {
        getters!(rt, p, get, "name", "keyPath");
        let f = rt.alloc_native_fn("set name", rename);
        rt.heap[f.0].constructible = false;
        rt.heap[p.0].accessor("name", f, false, false);
        requests::install(rt, p);
    }
}
