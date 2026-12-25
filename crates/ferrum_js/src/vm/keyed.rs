//! Keyed collections. The hash index uses SameValueZero, and the ordered
//! index carries monotonic positions, so deleting, clearing and inserting
//! while iterating never invalidates a cursor or requires tombstones.
use super::*;
mod sets;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

#[derive(Clone)]
struct Key(JsVal);
impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.0.strict_eq(&other.0)
            || matches!((&self.0,&other.0),
            (JsVal::Number(a),JsVal::Number(b)) if a.is_nan() && b.is_nan())
    }
}
impl Eq for Key {}
impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(&self.0).hash(state);
        match &self.0 {
            JsVal::Object(o) => o.hash(state),
            JsVal::Number(n) if n.is_nan() => f64::NAN.to_bits().hash(state),
            JsVal::Number(n) if *n == 0. => 0u64.hash(state),
            JsVal::Number(n) => n.to_bits().hash(state),
            JsVal::BigInt(n) => n.hash(state),
            JsVal::Str(s) => s.hash(state),
            JsVal::Symbol(s) => s.hash(state),
            JsVal::Bool(b) => b.hash(state),
            _ => {}
        }
    }
}

#[derive(Default, Clone)]
pub struct Table {
    // FxHash avoids SipHash overhead for the very common string-keyed
    // Map/Set lookups. `order` mirrors `entries` in insertion order so
    // iteration never hashes keys; it stores the same (key, value) pair
    // as `entries` to keep updates in both indexes consistent.
    entries: FxHashMap<Key, (u64, JsVal)>,
    order: BTreeMap<u64, (JsVal, JsVal)>,
    next: u64,
}
impl Table {
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&JsVal, &JsVal)> {
        self.order.values().map(|(k, v)| (k, v))
    }
    fn get(&self, key: &JsVal) -> Option<JsVal> {
        self.entries.get(&Key(key.clone())).map(|(_, v)| v.clone())
    }
    fn advance(&self, cursor: u64) -> Option<(u64, JsVal, JsVal)> {
        let (&seq, (k, v)) = self.order.range(cursor..).next()?;
        Some((seq + 1, k.clone(), v.clone()))
    }
    fn remove(&mut self, k: JsVal) -> bool {
        if let Some((seq, _)) = self.entries.remove(&Key(k)) {
            self.order.remove(&seq);
            true
        } else {
            false
        }
    }
    fn insert(&mut self, key: JsVal, value: JsVal) {
        let key = canonical(key);
        let map_key = Key(key.clone());
        if let Some((seq, old)) = self.entries.get_mut(&map_key) {
            *old = value.clone();
            if let Some(entry) = self.order.get_mut(&*seq) {
                entry.1 = value;
            }
            return;
        }
        let seq = self.next;
        self.next += 1;
        self.entries.insert(map_key, (seq, value.clone()));
        self.order.insert(seq, (key, value));
    }
    pub(super) fn prune(&mut self, live: &[bool]) {
        self.entries.retain(|key, (idx, _)| {
            if matches!(key.0,JsVal::Object(o) if !live[o.0]) {
                self.order.remove(idx);
                return false;
            }
            true
        })
    }
}
impl FromIterator<(JsVal, JsVal)> for Table {
    fn from_iter<I: IntoIterator<Item = (JsVal, JsVal)>>(iter: I) -> Self {
        let mut table = Table::default();
        for (k, v) in iter {
            table.insert(k, v);
        }
        table
    }
}
fn canonical(key: JsVal) -> JsVal {
    if matches!(key, JsVal::Number(0.)) {
        JsVal::Number(0.)
    } else {
        key
    }
}
pub(super) fn weak_key(v: &JsVal) -> bool {
    matches!(v, JsVal::Object(_)) || matches!(v,JsVal::Symbol(s) if !s.starts_with("@@global:"))
}

type ResultValue = Result<JsVal, JsVal>;
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Map,
    Set,
    WeakMap,
    WeakSet,
}
impl Kind {
    fn weak(self) -> bool {
        matches!(self, Self::WeakMap | Self::WeakSet)
    }
    fn set(self) -> bool {
        matches!(self, Self::Set | Self::WeakSet)
    }
    fn name(self) -> &'static str {
        match self {
            Self::Map => "Map",
            Self::Set => "Set",
            Self::WeakMap => "WeakMap",
            Self::WeakSet => "WeakSet",
        }
    }
    fn table(self, kind: &ObjectKind) -> Option<&Table> {
        match (self, kind) {
            (Self::Map, ObjectKind::Map(t))
            | (Self::Set, ObjectKind::Set(t))
            | (Self::WeakMap, ObjectKind::WeakMap(t))
            | (Self::WeakSet, ObjectKind::WeakSet(t)) => Some(t),
            _ => None,
        }
    }
    fn receiver(self, rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
        if let JsVal::Object(o) = *this
            && self.table(&rt.heap[o.0].kind).is_some()
        {
            return Ok(o);
        }
        Err(rt.throw_str(format!("TypeError: Incompatible {} receiver", self.name())))
    }
}
fn function(rt: &mut JsRuntime, v: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = v
        && rt.is_callable(id)
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: function required"))
}
fn construct(rt: &mut JsRuntime, target: JsVal, a: &[JsVal], kind: Kind) -> ResultValue {
    let fallback = rt.dom_interfaces[kind.name()];
    let proto = if let JsVal::Object(t) = target {
        rt.prototype_from_target(t, fallback)?
    } else {
        fallback
    };
    let boxed = Box::default();
    let payload = match kind {
        Kind::Map => ObjectKind::Map(boxed),
        Kind::Set => ObjectKind::Set(boxed),
        Kind::WeakMap => ObjectKind::WeakMap(boxed),
        Kind::WeakSet => ObjectKind::WeakSet(boxed),
    };
    let out = JsVal::Object(rt.alloc_obj(Some(proto), payload));
    if let Some(source) = a.first().filter(|v| !v.is_nullish()) {
        let method = rt.get_prop(&out, if kind.set() { "add" } else { "set" })?;
        let adder = function(rt, method)?;
        iteration::each(rt, source, |rt, item, _| {
            if kind.set() {
                rt.call_function(adder, out.clone(), &[item])?;
            } else {
                if !matches!(item, JsVal::Object(_)) {
                    return Err(rt.throw_str("TypeError: expected a key/value pair"));
                }
                let key = rt.get_prop(&item, "0")?;
                let value = rt.get_prop(&item, "1")?;
                rt.call_function(adder, out.clone(), &[key, value])?;
            }
            Ok(())
        })?;
    }
    Ok(out)
}
fn get_or_insert(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    kind: Kind,
    computed: bool,
) -> ResultValue {
    let id = kind.receiver(rt, &this)?;
    let key = canonical(args.first().cloned().unwrap_or(JsVal::Undefined));
    if kind.weak() && !weak_key(&key) {
        return Err(rt.throw_str("TypeError: invalid weak key"));
    }
    let second = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let cb = if computed {
        Some(function(rt, second.clone())?)
    } else {
        None
    };
    if let Some(found) = kind.table(&rt.heap[id.0].kind).unwrap().get(&key) {
        return Ok(found);
    }
    // A callback can populate this key itself. In that case overwrite
    // the value in place, preserving its new insertion position.
    let value = if let Some(cb) = cb {
        rt.call_function(cb, JsVal::Undefined, std::slice::from_ref(&key))?
    } else {
        second
    };
    match &mut rt.heap[id.0].kind {
        ObjectKind::Map(t) | ObjectKind::WeakMap(t) => t.insert(key, value.clone()),
        _ => unreachable!(),
    }
    Ok(value)
}
fn group_by(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultValue {
    let source = args.first().unwrap_or(&JsVal::Undefined);
    if source.is_nullish() {
        return Err(rt.throw_str("TypeError: iterable required"));
    }
    let cb = function(rt, args.get(1).cloned().unwrap_or(JsVal::Undefined))?;
    let mut groups = Table::default();
    iteration::each(rt, source, |rt, value, index| {
        let key = rt.call_function(
            cb,
            JsVal::Undefined,
            &[value.clone(), JsVal::Number(index as f64)],
        )?;
        if let Some(JsVal::Object(array)) = groups.get(&key) {
            let ObjectKind::Array(items) = &mut rt.heap[array.0].kind else {
                unreachable!()
            };
            items.push_value(value);
        } else {
            groups.insert(key, JsVal::Object(rt.alloc_array(vec![value])));
        }
        Ok(())
    })?;
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.map_proto),
        ObjectKind::Map(Box::new(groups)),
    )))
}
enum Op {
    Set,
    Get,
    Has,
    Delete,
    Clear,
    ForEach,
    Iter(u8),
}
fn operation(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], kind: Kind, op: Op) -> ResultValue {
    let id = kind.receiver(rt, &this)?;
    let k = a.first().cloned().unwrap_or(JsVal::Undefined);
    let t = match &mut rt.heap[id.0].kind {
        ObjectKind::Map(t)
        | ObjectKind::Set(t)
        | ObjectKind::WeakMap(t)
        | ObjectKind::WeakSet(t) => t,
        _ => unreachable!(),
    };
    match op {
        Op::Set => {
            if kind.weak() && !weak_key(&k) {
                return Err(rt.throw_str("TypeError: invalid weak key"));
            }
            let v = if kind.set() {
                canonical(k.clone())
            } else {
                a.get(1).cloned().unwrap_or(JsVal::Undefined)
            };
            t.insert(k, v);
            Ok(this)
        }
        Op::Get => Ok(t.get(&k).unwrap_or(JsVal::Undefined)),
        Op::Has => Ok(JsVal::Bool(t.entries.contains_key(&Key(k)))),
        Op::Delete => Ok(JsVal::Bool(t.remove(k))),
        Op::Clear => {
            t.entries.clear();
            t.order.clear();
            Ok(JsVal::Undefined)
        }
        Op::Iter(mode) => {
            let p = rt.dom_interfaces[if kind.set() {
                "Set Iterator"
            } else {
                "Map Iterator"
            }];
            Ok(JsVal::Object(rt.alloc_obj(
                Some(p),
                ObjectKind::KeyIter {
                    source: Some(id),
                    cursor: 0,
                    mode,
                },
            )))
        }
        Op::ForEach => {
            let cb = function(rt, k)?;
            let context = a.get(1).cloned().unwrap_or(JsVal::Undefined);
            let mut cursor = 0;
            while let Some((next, k, v)) = kind
                .table(&rt.heap[id.0].kind)
                .and_then(|t| t.advance(cursor))
            {
                cursor = next;
                rt.check_budget()?;
                rt.call_function(cb, context.clone(), &[v, k, this.clone()])?;
            }
            Ok(JsVal::Undefined)
        }
    }
}
fn next(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultValue {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: invalid iterator"));
    };
    let ObjectKind::KeyIter {
        source,
        cursor,
        mode,
    } = rt.heap[id.0].kind
    else {
        return Err(rt.throw_str("TypeError: invalid iterator"));
    };
    let pair = source.and_then(|o| match &rt.heap[o.0].kind {
        ObjectKind::Map(t) | ObjectKind::Set(t) => t.advance(cursor),
        _ => None,
    });
    let done = pair.is_none();
    let value = if let Some((cursor, k, v)) = pair {
        rt.heap[id.0].kind = ObjectKind::KeyIter {
            source,
            cursor,
            mode,
        };
        match mode {
            0 => k,
            1 => v,
            _ => JsVal::Object(rt.alloc_array(vec![k, v])),
        }
    } else {
        rt.heap[id.0].kind = ObjectKind::KeyIter {
            source: None,
            cursor,
            mode,
        };
        JsVal::Undefined
    };
    let out = rt.alloc_plain_obj();
    rt.set_prop_raw(out, "value", value);
    rt.set_prop_raw(out, "done", JsVal::Bool(done));
    Ok(JsVal::Object(out))
}
pub(super) fn install(rt: &mut JsRuntime) {
    macro_rules! add {
        ($kind:expr,$proto:expr) => {{
            let p = $proto;
            let name = $kind.name();
            rt.dom_interfaces.insert(name, p);
            let ctor = rt.alloc_native_fn(name, |rt, t, a| construct(rt, t, a, $kind));
            rt.set_hidden(ctor, "prototype", JsVal::Object(p));
            rt.set_hidden(p, "constructor", JsVal::Object(ctor));
            rt.set_hidden(p, "@@toStringTag", JsVal::str(name));
            rt.set_global(name, JsVal::Object(ctor));
            rt.set_native_method(p, "has", |rt, t, a| operation(rt, t, a, $kind, Op::Has));
            rt.set_native_method(p, "delete", |rt, t, a| {
                operation(rt, t, a, $kind, Op::Delete)
            });
            if $kind.set() {
                rt.set_native_method(p, "add", |rt, t, a| operation(rt, t, a, $kind, Op::Set));
            } else {
                rt.set_native_method(p, "set", |rt, t, a| operation(rt, t, a, $kind, Op::Set));
                rt.set_native_method(p, "get", |rt, t, a| operation(rt, t, a, $kind, Op::Get));
                rt.set_native_method(p, "getOrInsert", |rt, t, a| {
                    get_or_insert(rt, t, a, $kind, false)
                });
                rt.set_native_method(p, "getOrInsertComputed", |rt, t, a| {
                    get_or_insert(rt, t, a, $kind, true)
                });
            }
            if !$kind.weak() {
                rt.native_getter(ctor, "@@species", "get [Symbol.species]", |_, this, _| {
                    Ok(this)
                });
                if $kind.set() {
                    sets::install(rt, p);
                } else {
                    rt.set_native_method(ctor, "groupBy", group_by);
                }
                rt.set_native_method(p, "clear", |rt, t, a| operation(rt, t, a, $kind, Op::Clear));
                rt.set_native_method(p, "forEach", |rt, t, a| {
                    operation(rt, t, a, $kind, Op::ForEach)
                });
                rt.set_native_method(p, "entries", |rt, t, a| {
                    operation(rt, t, a, $kind, Op::Iter(2))
                });
                rt.set_native_method(p, "values", |rt, t, a| {
                    operation(rt, t, a, $kind, Op::Iter(1))
                });
                if $kind.set() {
                    let values = rt.heap[p.0].props["values"].value.clone();
                    rt.set_hidden(p, "keys", values);
                } else {
                    rt.set_native_method(p, "keys", |rt, t, a| {
                        operation(rt, t, a, $kind, Op::Iter(0))
                    });
                }
                let iterator = rt.heap[p.0].props[if $kind.set() { "values" } else { "entries" }]
                    .value
                    .clone();
                rt.set_hidden(p, "@@iterator", iterator);
                let proto = rt.alloc_obj(Some(rt.iterator_prototype()),ObjectKind::Ordinary);
                let tag = if $kind.set() {
                    "Set Iterator"
                } else {
                    "Map Iterator"
                };
                rt.dom_interfaces.insert(tag, proto);
                rt.set_hidden(proto, "@@toStringTag", JsVal::str(tag));
                rt.set_native_method(proto, "next", next);
            }
        }};
    }
    rt.native_getter(rt.map_proto, "size", "get size", |rt, t, _| {
        if let JsVal::Object(id) = t
            && let ObjectKind::Map(entries) = &rt.heap[id.0].kind
        {
            return Ok(JsVal::Number(entries.len() as f64));
        }
        Err(rt.throw_str("TypeError: expected Map"))
    });
    rt.native_getter(rt.set_proto, "size", "get size", |rt, t, _| {
        if let JsVal::Object(id) = t
            && let ObjectKind::Set(entries) = &rt.heap[id.0].kind
        {
            return Ok(JsVal::Number(entries.len() as f64));
        }
        Err(rt.throw_str("TypeError: expected Set"))
    });
    add!(Kind::Map, rt.map_proto);
    add!(Kind::Set, rt.set_proto);
    add!(Kind::WeakMap, rt.alloc_plain_obj());
    add!(Kind::WeakSet, rt.alloc_plain_obj());
}
