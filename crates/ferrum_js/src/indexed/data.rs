//! A transaction pins one committed revision. Unchanged tables and record
//! payloads are shared. Abort drops the private copies, including key generators.
use super::{
    broker::DATABASE_LIMIT,
    key::{Key, Range},
    schema::{Index, Schema, Store},
};
use crate::structured::Snapshot;
use ferrum_platform::ipc::{Decoder, Encoder, Wire};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    rc::Rc,
};

pub(super) const VALUE_LIMIT: usize = 16 * 1024 * 1024;
pub(super) const QUOTA: &str = "QuotaExceededError";
pub(super) const UNKNOWN: &str = "UnknownError";
const GENERATOR_LIMIT: u64 = 1 << 53;
const MAX_RECORDS: usize = 131_072;
const MAX_INDEX_ENTRIES: usize = 262_144;
type Failure = &'static str;

#[derive(Clone, Default)]
pub(super) struct Database {
    pub schema: Schema,
    tables: BTreeMap<u64, Rc<Table>>,
    encoded_len: usize,
    patches: usize,
}
#[derive(Clone)]
struct Row {
    packet: Rc<[u8]>,
    keys: Vec<(u64, Vec<Key>)>,
}
impl Row {
    fn size(&self, pk: &Key) -> usize {
        self.packet.len()
            + pk.size()
            + 32
            + self
                .keys
                .iter()
                .flat_map(|(_, keys)| keys)
                .map(|k| k.size() + 32)
                .sum::<usize>()
    }
}
type Entries = BTreeMap<Key, BTreeSet<Key>>;
#[derive(Clone)]
pub(super) struct Table {
    next: u64,
    rows: BTreeMap<Key, Row>,
    indexes: BTreeMap<u64, Entries>,
    size: usize,
    entries: usize,
    // Only append new rows. Replacements, deletes and schema changes
    // produce a compact image, so deleted values are not journaled.
    inserted: BTreeSet<Key>,
    compact: bool,
}
impl Table {
    fn new() -> Self {
        Self {
            next: 1,
            rows: BTreeMap::new(),
            indexes: BTreeMap::new(),
            size: 0,
            entries: 0,
            inserted: BTreeSet::new(),
            compact: false,
        }
    }
    fn check(&self, index: &Index, pk: &Key, keys: &[Key]) -> Result<(), Failure> {
        if index.unique
            && let Some(entries) = self.indexes.get(&index.id)
            && keys.iter().any(|key| {
                entries
                    .get(key)
                    .is_some_and(|p| p.len() > 1 || !p.contains(pk))
            })
        {
            return Err("ConstraintError");
        }
        Ok(())
    }
    fn add_keys(&mut self, index: u64, pk: &Key, keys: &[Key]) {
        let entries = self.indexes.entry(index).or_default();
        for k in keys {
            entries.entry(k.clone()).or_default().insert(pk.clone());
            self.entries += 1;
        }
    }
    fn remove(&mut self, pk: &Key) {
        if let Some(row) = self.rows.remove(pk) {
            self.size -= row.size(pk);
            for (id, keys) in row.keys {
                if let Some(map) = self.indexes.get_mut(&id) {
                    for k in keys {
                        if let Some(set) = map.get_mut(&k) {
                            if set.remove(pk) {
                                self.entries -= 1;
                            }
                            if set.is_empty() {
                                map.remove(&k);
                            }
                        }
                    }
                }
            }
        }
    }
    fn insert(
        &mut self,
        s: &Store,
        pk: Key,
        clone: &Snapshot,
        packet: Rc<[u8]>,
    ) -> Result<(), Failure> {
        if self.rows.len() >= MAX_RECORDS && !self.rows.contains_key(&pk) {
            return Err(QUOTA);
        }
        let mut row = Row {
            packet,
            keys: Vec::new(),
        };
        let mut count = 0;
        let mut consumed = 0;
        // Validate every index before changing the old record. A canceled
        // ConstraintError must leave the original row and all indexes intact.
        for index in &s.indexes {
            let keys = clone
                .index_keys(&index.path, index.multi)
                .map_err(|_| QUOTA)?;
            self.check(index, &pk, &keys)?;
            count += keys.len();
            consumed += keys.iter().map(Key::size).sum::<usize>();
            if count > MAX_INDEX_ENTRIES || consumed > DATABASE_LIMIT {
                return Err(QUOTA);
            }
            if !keys.is_empty() {
                row.keys.push((index.id, keys));
            }
        }
        let old = self.rows.get(&pk);
        let size = self.size - old.map_or(0, |r| r.size(&pk)) + row.size(&pk);
        let removed = old.map_or(0, |r| r.keys.iter().map(|(_, k)| k.len()).sum::<usize>());
        if size > DATABASE_LIMIT || self.entries - removed + count > MAX_INDEX_ENTRIES {
            return Err(QUOTA);
        }
        self.remove(&pk);
        for (id, keys) in &row.keys {
            self.add_keys(*id, &pk, keys);
        }
        self.size = size;
        self.rows.insert(pk, row);
        Ok(())
    }
    fn index(&mut self, index: &Index) -> Result<(), Failure> {
        let primary: Vec<_> = self.rows.keys().cloned().collect();
        for pk in primary {
            let value = read(&self.rows[&pk].packet)?;
            let keys = value
                .index_keys(&index.path, index.multi)
                .map_err(|_| QUOTA)?;
            if !keys.is_empty() {
                self.check(index, &pk, &keys)?;
                self.size += keys.iter().map(|k| k.size() + 32).sum::<usize>();
                if self.size > DATABASE_LIMIT || self.entries + keys.len() > MAX_INDEX_ENTRIES {
                    return Err(QUOTA);
                }
                self.add_keys(index.id, &pk, &keys);
                self.rows.get_mut(&pk).unwrap().keys.push((index.id, keys));
            }
        }
        Ok(())
    }
    fn drop_index(&mut self, id: u64) {
        self.indexes.remove(&id);
        for r in self.rows.values_mut() {
            if let Some(i) = r.keys.iter().position(|(n, _)| *n == id) {
                let (_, keys) = r.keys.remove(i);
                self.entries -= keys.len();
                self.size -= keys.iter().map(|k| k.size() + 32).sum::<usize>();
            }
        }
    }
    pub fn put(
        &mut self,
        s: &Store,
        key: Option<Key>,
        mut snapshot: Snapshot,
        add: bool,
    ) -> Result<Key, Failure> {
        let mut next = self.next;
        let pk = if let Some(pk) = key {
            if add && self.rows.contains_key(&pk) {
                return Err("ConstraintError");
            }
            if s.auto
                && let Some(n) = pk.numeric()
                && n >= next as f64
            {
                next = (n as u64).min(GENERATOR_LIMIT) + 1;
            }
            pk
        } else {
            if !s.auto {
                return Err("DataError");
            }
            if next > GENERATOR_LIMIT {
                return Err("ConstraintError");
            }
            if !snapshot.inject(&s.path, Some(next)) {
                return Err("DataError");
            }
            let key = Key::number(next as f64).unwrap();
            next += 1;
            key
        };
        let bytes = snapshot.to_packet().map_err(|_| QUOTA)?;
        if bytes.len() > VALUE_LIMIT {
            return Err(QUOTA);
        }
        // The persistent representation must pass the same bounded decoder
        // used on reopen. Avoid committing graphs that cannot be read back.
        read(&bytes).map_err(|_| QUOTA)?;
        let replacing = self.rows.contains_key(&pk);
        self.insert(s, pk.clone(), &snapshot, bytes.into())?;
        self.compact |= replacing;
        self.inserted.insert(pk.clone());
        self.next = next;
        Ok(pk)
    }
    pub fn clear(&mut self) {
        *self = Self {
            next: self.next,
            compact: true,
            ..Self::new()
        };
    }
    pub fn delete(&mut self, range: &Range) {
        let keys: Vec<_> = self
            .rows
            .range(range.bounds())
            .map(|(pk, _)| pk.clone())
            .collect();
        for pk in keys {
            self.compact = true;
            self.remove(&pk);
        }
    }
}
pub(super) fn read(bytes: &[u8]) -> Result<Snapshot, Failure> {
    Snapshot::from_packet(bytes, VALUE_LIMIT).map_err(|_| UNKNOWN)
}
impl Database {
    pub fn rebase(&mut self, scope: &[u64], bytes: &[u8]) -> Result<(), Failure> {
        let mut fresh = Self::decode(bytes)?;
        for &id in scope {
            let mine = self.tables.get(&id).ok_or(UNKNOWN)?;
            *fresh.tables.get_mut(&id).ok_or(UNKNOWN)? = mine.clone();
        }
        *self = fresh;
        Ok(())
    }
    pub fn metadata(schema: Schema) -> Self {
        Self {
            schema,
            ..Default::default()
        }
    }
    pub fn add_store(&mut self, s: Store) {
        self.tables.insert(s.id, Rc::new(Table::new()));
        self.schema.stores.push(s);
    }
    pub fn drop_store(&mut self, id: u64) {
        self.schema.stores.retain(|s| s.id != id);
        self.tables.remove(&id);
    }
    pub fn add_index(&mut self, id: u64, index: Index) -> Result<(), Failure> {
        self.table_mut(id)?.index(&index)?;
        self.schema
            .store_mut(id)
            .ok_or(UNKNOWN)?
            .indexes
            .push(index);
        Ok(())
    }
    pub fn drop_index(&mut self, id: u64, index: u64) {
        if let Ok(t) = self.table_mut(id) {
            t.drop_index(index);
        }
        if let Some(store) = self.schema.store_mut(id) {
            store.indexes.retain(|i| i.id != index);
        }
    }
    pub fn table(&self, id: u64) -> Result<&Table, Failure> {
        self.tables
            .get(&id)
            .map(|t| t.as_ref())
            .ok_or("InvalidStateError")
    }
    pub fn table_mut(&mut self, id: u64) -> Result<&mut Table, Failure> {
        self.tables
            .get_mut(&id)
            .map(Rc::make_mut)
            .ok_or("InvalidStateError")
    }
    pub fn size(&self) -> usize {
        self.tables.values().map(|t| t.size).sum()
    }
    pub fn publish(&self, upgrade: bool) -> Result<(Vec<u8>, bool), Failure> {
        if self.size() > DATABASE_LIMIT {
            return Err(QUOTA);
        }
        if !upgrade
            && self.encoded_len > 0
            && self.patches < super::disk::MAX_PATCHES
            && self.tables.values().all(|t| !t.compact)
        {
            let mut out = Encoder::default();
            let n = self
                .tables
                .values()
                .filter(|t| !t.inserted.is_empty())
                .count();
            n.write(&mut out).map_err(|_| QUOTA)?;
            for (id, t) in &self.tables {
                if t.inserted.is_empty() {
                    continue;
                }
                (*id, t.next, t.inserted.len())
                    .write(&mut out)
                    .map_err(|_| QUOTA)?;
                for k in &t.inserted {
                    k.write(&mut out).map_err(|_| QUOTA)?;
                    out.blob(&t.rows.get(k).ok_or(UNKNOWN)?.packet)
                        .map_err(|_| QUOTA)?;
                }
            }
            let patch = out.finish();
            if self.encoded_len + patch.len() <= DATABASE_LIMIT {
                return Ok((patch, true));
            }
        }
        Ok((self.encode()?, false))
    }
    pub fn published(&mut self, len: usize, appended: bool) {
        if appended {
            self.patches += 1;
            self.encoded_len += len;
        } else {
            self.patches = 0;
            self.encoded_len = len;
        }
        for t in self.tables.values_mut() {
            if t.compact || !t.inserted.is_empty() {
                let t = Rc::make_mut(t);
                t.compact = false;
                t.inserted.clear();
            }
        }
    }
    fn encode(&self) -> Result<Vec<u8>, Failure> {
        let mut out = Encoder::default();
        if self.size() > DATABASE_LIMIT || !self.schema.valid() {
            return Err(QUOTA);
        }
        out.reserve((self.size() + 1024).min(DATABASE_LIMIT))
            .map_err(|_| QUOTA)?;
        self.schema.write(&mut out).map_err(|_| QUOTA)?;
        for store in &self.schema.stores {
            let t = self.table(store.id)?;
            (t.next, t.rows.len()).write(&mut out).map_err(|_| QUOTA)?;
            for (key, row) in &t.rows {
                key.write(&mut out).map_err(|_| QUOTA)?;
                out.blob(&row.packet).map_err(|_| QUOTA)?;
            }
        }
        let bytes = out.finish();
        if bytes.len() > DATABASE_LIMIT {
            return Err(QUOTA);
        }
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, Failure> {
        if bytes.len() > DATABASE_LIMIT {
            return Err(QUOTA);
        }
        let mut input = Decoder::new(bytes).map_err(|_| UNKNOWN)?;
        let schema = Schema::read(&mut input).map_err(|_| UNKNOWN)?;
        if !schema.valid() {
            return Err(UNKNOWN);
        }
        let mut tables = BTreeMap::new();
        let mut size = 0;
        for s in &schema.stores {
            let mut table = Table::new();
            let (next, n) = <(u64, usize)>::read(&mut input).map_err(|_| UNKNOWN)?;
            if next == 0 || next > GENERATOR_LIMIT + 1 || n > MAX_RECORDS {
                return Err(UNKNOWN);
            }
            table.next = next;
            for _ in 0..n {
                let pk = Key::read(&mut input).map_err(|_| UNKNOWN)?;
                let packet = input.blob(VALUE_LIMIT).map_err(|_| UNKNOWN)?;
                let value = read(packet)?;
                if table.rows.contains_key(&pk) {
                    return Err(UNKNOWN);
                }
                table.insert(s, pk, &value, packet.into())?;
                if size + table.size > DATABASE_LIMIT {
                    return Err(QUOTA);
                }
            }
            size += table.size;
            tables.insert(s.id, Rc::new(table));
        }
        let mut patches = 0;
        while !input.is_empty() {
            patches += 1;
            if patches > super::disk::MAX_PATCHES {
                return Err(UNKNOWN);
            }
            let changed = usize::read(&mut input).map_err(|_| UNKNOWN)?;
            if changed > tables.len() {
                return Err(UNKNOWN);
            }
            let mut previous = None;
            for _ in 0..changed {
                let (id, next, n) = <(u64, u64, usize)>::read(&mut input).map_err(|_| UNKNOWN)?;
                if previous.is_some_and(|last| id <= last) {
                    return Err(UNKNOWN);
                }
                previous = Some(id);
                let store = schema.store(id).ok_or(UNKNOWN)?;
                let table = Rc::make_mut(tables.get_mut(&id).ok_or(UNKNOWN)?);
                if next < table.next
                    || next > GENERATOR_LIMIT + 1
                    || n > MAX_RECORDS - table.rows.len()
                {
                    return Err(UNKNOWN);
                }
                table.next = next;
                size -= table.size;
                for _ in 0..n {
                    let pk = Key::read(&mut input).map_err(|_| UNKNOWN)?;
                    if table.rows.contains_key(&pk) {
                        return Err(UNKNOWN);
                    }
                    let packet = input.blob(VALUE_LIMIT).map_err(|_| UNKNOWN)?;
                    let value = read(packet)?;
                    table.insert(store, pk, &value, packet.into())?;
                    if size + table.size > DATABASE_LIMIT {
                        return Err(QUOTA);
                    }
                }
                size += table.size;
            }
        }
        input.end().map_err(|_| UNKNOWN)?;
        Ok(Self {
            schema,
            tables,
            encoded_len: bytes.len(),
            patches,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Direction {
    #[default]
    Next,
    NextUnique,
    Prev,
    PrevUnique,
}
impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::NextUnique => "nextunique",
            Self::Prev => "prev",
            Self::PrevUnique => "prevunique",
        }
    }
    pub fn reverse(self) -> bool {
        matches!(self, Self::Prev | Self::PrevUnique)
    }
    pub fn unique(self) -> bool {
        matches!(self, Self::NextUnique | Self::PrevUnique)
    }
}
#[derive(Clone)]
pub(super) struct Hit {
    pub key: Key,
    pub pk: Key,
    pub packet: Rc<[u8]>,
}
#[derive(Clone)]
pub(super) struct Seek {
    pub key: Key,
    pub pk: Option<Key>,
    pub after: bool,
}
impl Range {
    fn bounds(&self) -> (Bound<&Key>, Bound<&Key>) {
        let bound = |open, k| {
            if open {
                Bound::Excluded(k)
            } else {
                Bound::Included(k)
            }
        };
        (
            self.lower
                .as_ref()
                .map_or(Bound::Unbounded, |k| bound(self.lower_open, k)),
            self.upper
                .as_ref()
                .map_or(Bound::Unbounded, |k| bound(self.upper_open, k)),
        )
    }
    fn clip(&mut self, seek: &Seek, rev: bool, unique: bool) -> bool {
        let open = seek.after && (unique || seek.pk.is_none());
        if rev {
            if self
                .upper
                .as_ref()
                .is_none_or(|k| &seek.key < k || open && &seek.key == k)
            {
                self.upper = Some(seek.key.clone());
                self.upper_open = open;
            }
        } else if self
            .lower
            .as_ref()
            .is_none_or(|k| &seek.key > k || open && &seek.key == k)
        {
            self.lower = Some(seek.key.clone());
            self.lower_open = open;
        }
        !matches!((&self.lower,&self.upper),(Some(l),Some(u)) if l>u || l==u&&(self.lower_open||self.upper_open))
    }
}
fn ordered<T>(
    items: impl DoubleEndedIterator<Item = T>,
    reverse: bool,
    f: impl FnMut(T) -> bool,
) -> bool {
    if reverse {
        items.rev().all(f)
    } else {
        items.into_iter().all(f)
    }
}
impl Table {
    fn visit(
        &self,
        index: Option<u64>,
        query: &Range,
        direction: Direction,
        seek: Option<&Seek>,
        mut take: impl FnMut(&Key, &Key) -> bool,
    ) {
        let rev = direction.reverse();
        let mut span = query.clone();
        if let Some(pos) = seek
            && !span.clip(pos, rev, direction.unique() || index.is_none())
        {
            return;
        }
        if let Some(id) = index {
            let Some(entries) = self.indexes.get(&id) else {
                return;
            };
            ordered(entries.range(span.bounds()), rev, |(key, set)| {
                if direction.unique() {
                    // prevunique reverses the index keys, not the choice of
                    // primary key within a duplicate group.
                    return set.first().is_none_or(|pk| take(key, pk));
                }
                let mut bounds = (Bound::Unbounded, Bound::Unbounded);
                if let Some(pos) = seek
                    && &pos.key == key
                    && let Some(pk) = pos.pk.as_ref()
                {
                    let from = if pos.after {
                        Bound::Excluded(pk)
                    } else {
                        Bound::Included(pk)
                    };
                    if rev {
                        bounds.1 = from
                    } else {
                        bounds.0 = from
                    }
                }
                ordered(set.range(bounds), rev, |pk| take(key, pk))
            });
        } else {
            ordered(self.rows.range(span.bounds()), rev, |(pk, _)| take(pk, pk));
        }
    }
    pub fn count(&self, index: Option<u64>, query: &Range) -> usize {
        let mut n = 0;
        self.visit(index, query, Direction::Next, None, |_, _| {
            n += 1;
            true
        });
        n
    }
    pub fn select(
        &self,
        index: Option<u64>,
        range: &Range,
        dir: Direction,
        seek: Option<&Seek>,
        mut skip: usize,
        limit: usize,
        values: bool,
    ) -> Result<Vec<Hit>, Failure> {
        let mut result = Vec::new();
        let mut bytes = 0;
        self.visit(index, range, dir, seek, |key, pk| {
            if skip != 0 {
                skip -= 1;
                return true;
            }
            let Some(row) = self.rows.get(pk) else {
                return false;
            };
            bytes += key.size() + pk.size() + if values { row.packet.len() } else { 0 };
            if bytes > 2 * DATABASE_LIMIT {
                return false;
            }
            result.push(Hit {
                key: key.clone(),
                pk: pk.clone(),
                packet: row.packet.clone(),
            });
            result.len() < limit
        });
        if bytes > 2 * DATABASE_LIMIT {
            return Err(QUOTA);
        }
        Ok(result)
    }
}
