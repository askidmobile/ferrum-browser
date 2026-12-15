use super::*;
use ferrum_platform::{wire_enum, wire_fields};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Path {
    Absent,
    Single(Vec<String>),
    Compound(Vec<Vec<String>>),
}
wire_enum!(Path {0=>Absent,1=>Single(keys),2=>Compound(items)});
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .enumerate()
            .all(|(i, c)| crate::regexp::identifier_char(c, i == 0))
}
fn split(rt: &mut JsRuntime, v: &JsVal) -> Result<Vec<String>, JsVal> {
    let path = rt.checked_text(v)?;
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let parts: Vec<_> = path.split('.').collect();
    if path.len() > broker::NAME_LIMIT || parts.len() > 128 || !parts.iter().all(|p| valid(p)) {
        return Err(error(rt, "SyntaxError"));
    }
    Ok(parts.into_iter().map(str::to_owned).collect())
}
impl Path {
    pub(super) fn parse(rt: &mut JsRuntime, v: &JsVal, optional: bool) -> Result<Self, JsVal> {
        if optional && v.is_nullish() {
            return Ok(Self::Absent);
        }
        if matches!(v, JsVal::Object(_))
            && matches!(rt.get_prop(v, "@@iterator")?, JsVal::Object(_))
        {
            let items = rt.iterable_to_vec(v)?;
            if items.is_empty() || items.len() > 256 {
                return Err(error(rt, "SyntaxError"));
            }
            let mut parts = Vec::new();
            for value in items {
                // Recursive key-path sequences are not the empty string key
                // path. Reject cycles without recursing on the native stack.
                if matches!((&value,v),(JsVal::Object(a),JsVal::Object(b)) if a==b) {
                    return Err(rt.throw_str("RangeError: cyclic key path sequence"));
                }
                parts.push(split(rt, &value)?)
            }
            return Ok(Self::Compound(parts));
        }
        Ok(Self::Single(split(rt, v)?))
    }
    pub(super) fn js(&self, rt: &mut JsRuntime) -> JsVal {
        match self {
            Self::Absent => JsVal::Null,
            Self::Single(parts) => JsVal::str(parts.join(".")),
            Self::Compound(paths) => JsVal::Object(
                rt.alloc_array(
                    paths
                        .iter()
                        .map(|parts| JsVal::str(parts.join(".")))
                        .collect(),
                ),
            ),
        }
    }
    pub(super) fn generated(&self) -> bool {
        matches!(self, Self::Absent) || matches!(self,Self::Single(v) if !v.is_empty())
    }
    fn valid(&self) -> bool {
        let check = |path: &Vec<String>| {
            path.len() <= 128
                && path
                    .iter()
                    .all(|s| valid(s) && s.len() <= broker::NAME_LIMIT)
        };
        match self {
            Self::Absent => true,
            Self::Single(path) => check(path),
            Self::Compound(paths) => {
                !paths.is_empty() && paths.len() <= 256 && paths.iter().all(check)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Index {
    pub id: u64,
    pub name: String,
    pub path: Path,
    pub unique: bool,
    pub multi: bool,
}
#[derive(Clone, Debug)]
pub(super) struct Store {
    pub id: u64,
    pub name: String,
    pub path: Path,
    pub auto: bool,
    pub indexes: Vec<Index>,
}
#[derive(Clone, Debug, Default)]
pub(super) struct Schema {
    pub next: u64,
    pub stores: Vec<Store>,
}
wire_fields!(Index {
    id,
    name,
    path,
    unique,
    multi
});
wire_fields!(Store {
    id,
    name,
    path,
    auto,
    indexes
});
wire_fields!(Schema { next, stores });
impl Schema {
    pub fn allocate(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    pub fn find(&self, name: &str) -> Option<u64> {
        self.stores.iter().find(|s| s.name == name).map(|s| s.id)
    }
    pub fn store(&self, id: u64) -> Option<&Store> {
        self.stores.iter().find(|s| s.id == id)
    }
    pub fn store_mut(&mut self, id: u64) -> Option<&mut Store> {
        self.stores.iter_mut().find(|s| s.id == id)
    }
    pub fn valid(&self) -> bool {
        use std::collections::HashSet;
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        if self.stores.len() > 1024 || self.next > u32::MAX as u64 {
            return false;
        }
        for s in &self.stores {
            if s.id == 0
                || s.id > self.next
                || !ids.insert(s.id)
                || !names.insert(&s.name)
                || s.name.len() > broker::NAME_LIMIT
                || !s.path.valid()
                || s.auto && !s.path.generated()
                || s.indexes.len() > 128
            {
                return false;
            }
            let mut index_names = HashSet::new();
            for i in &s.indexes {
                if i.id == 0
                    || i.id > self.next
                    || !ids.insert(i.id)
                    || !index_names.insert(&i.name)
                    || i.name.len() > broker::NAME_LIMIT
                    || !i.path.valid()
                    || matches!(i.path, Path::Absent)
                    || i.multi && matches!(i.path, Path::Compound(_))
                {
                    return false;
                }
            }
        }
        true
    }
}
impl Store {
    pub fn index(&self, id: u64) -> Option<&Index> {
        self.indexes.iter().find(|i| i.id == id)
    }
}
