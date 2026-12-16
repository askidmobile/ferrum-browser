//! IndexedDB key extraction acts on the structured clone, never on the
//! original object. A getter runs during capture and cannot run again on
//! index creation or when a different tab receives a committed database.
use super::*;
use crate::indexed::{key::Key, schema::Path};
use crate::value::JsString;
use std::collections::{BTreeSet, HashSet};

const KEY_BYTES: usize = 1 << 20;
const KEY_ITEMS: usize = 65_536;
enum Part<'a> {
    Value(&'a Value),
    Computed(Key),
}
struct Walk<'a> {
    clone: &'a Snapshot,
    seen: HashSet<usize>,
    left: usize,
    items: usize,
}
impl<'a> Walk<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        Self {
            clone: snapshot,
            seen: HashSet::new(),
            left: KEY_BYTES,
            items: KEY_ITEMS,
        }
    }
    fn lookup(&self, path: &[String]) -> Option<Part<'a>> {
        let mut value = Part::Value(&self.clone.root);
        for name in path {
            let k = name.as_str();
            value = match value {
                Part::Computed(Key::Text(s)) if k == "length" => num(s.len()),
                Part::Value(Value::Text(s)) if k == "length" => num(JsString::utf16_len_str(s)),
                Part::Value(Value::Units(s)) if k == "length" => num(s.len()),
                Part::Value(Value::Ref(i)) => match self.clone.objects.get(*i)? {
                    Node::Array(len, _) if k == "length" => num(*len),
                    Node::Record(fields) | Node::Array(_, fields) => {
                        Part::Value(&fields.iter().find(|(n, _)| n == name)?.1)
                    }
                    Node::File(bytes, mime, file) => match k {
                        "size" => num(bytes.len()),
                        "type" => Part::Computed(Key::text(mime.encode_utf16())),
                        "name" => Part::Computed(Key::text(file.as_ref()?.0.encode_utf16())),
                        "lastModified" => Part::Computed(Key::number(file.as_ref()?.1 as f64)?),
                        "lastModifiedDate" => Part::Computed(Key::date(file.as_ref()?.1 as f64)?),
                        _ => return None,
                    },
                    _ => return None,
                },
                _ => return None,
            };
        }
        Some(value)
    }
    fn make(&mut self, v: &Value, depth: usize) -> Option<Key> {
        if depth > 64 || ferrum_platform::stack_is_low() {
            return None;
        }
        self.items = self.items.checked_sub(1)?;
        self.left = self.left.checked_sub(5)?;
        match v {
            Value::Number(n) => Key::number(*n),
            Value::Text(s) => {
                // Every UTF-16 code unit takes at most 3 UTF-8 bytes; reject
                // obviously oversized keys before scanning or allocating.
                if (s.len() / 3).saturating_mul(2) > self.left {
                    return None;
                }
                let units = JsString::utf16_len_str(s);
                self.left = self.left.checked_sub(units.checked_mul(2)?)?;
                let mut buf = Vec::with_capacity(units);
                if units == s.len() {
                    buf.extend(s.bytes().map(u16::from));
                } else {
                    buf.extend(s.encode_utf16());
                }
                Some(Key::Text(buf.into()))
            }
            Value::Units(s) => {
                self.left = self.left.checked_sub(s.len() * 2)?;
                Some(Key::text(s.iter().copied()))
            }
            Value::Ref(i) => match self.clone.objects.get(*i)? {
                Node::Date(n) => Key::date(*n),
                Node::Bytes(b) => self.binary(*b, 0, None, 1),
                Node::Typed(b, kind, off, len) => {
                    self.binary(*b, *off, *len, kind.bytes_per_element())
                }
                Node::View(b, off, len) => self.binary(*b, *off, *len, 1),
                Node::Array(n, fields) => {
                    if *n > self.items || *n > fields.len() || !self.seen.insert(*i) {
                        return None;
                    }
                    let mut values = Vec::with_capacity(*n);
                    for (idx, (k, item)) in fields.iter().take(*n).enumerate() {
                        if idx.to_string() != *k {
                            return None;
                        }
                        values.push(self.make(item, depth + 1)?);
                    }
                    Some(Key::Array(values.into()))
                }
                _ => None,
            },
            _ => None,
        }
    }
    fn binary(&mut self, id: usize, off: usize, len: Option<usize>, width: usize) -> Option<Key> {
        let view = self.clone.buffers.get(id)?.0.get(off..)?;
        let n = len.unwrap_or(view.len());
        let n = n - n % width;
        self.left = self.left.checked_sub(n)?;
        Some(Key::Binary(view.get(..n)?.into()))
    }
    fn get(&mut self, path: &[String]) -> Result<Option<Key>, ()> {
        let Some(v) = self.lookup(path) else {
            return Ok(None);
        };
        let key = match v {
            Part::Value(v) => self.make(v, 0).ok_or(())?,
            Part::Computed(k) => k,
        };
        if key.size() > KEY_BYTES {
            return Err(());
        }
        Ok(Some(key))
    }
}
fn num(n: usize) -> Part<'static> {
    Part::Computed(Key::number(n as f64).unwrap())
}
impl Snapshot {
    pub(crate) fn extract(&self, path: &Path) -> Result<Option<Key>, ()> {
        match path {
            Path::Absent => Ok(None),
            Path::Single(parts) => Walk::new(self).get(parts),
            Path::Compound(paths) => {
                let mut walk = Walk::new(self);
                let mut keys = Vec::new();
                let mut remaining = KEY_BYTES - 5;
                for path in paths {
                    walk.seen.clear();
                    let Some(k) = walk.get(path)? else {
                        return Ok(None);
                    };
                    remaining = remaining.checked_sub(k.size()).ok_or(())?;
                    keys.push(k);
                }
                Ok(Some(Key::Array(keys.into())))
            }
        }
    }
    pub(crate) fn index_keys(&self, path: &Path, multi: bool) -> Result<Vec<Key>, ()> {
        if multi
            && let Path::Single(parts) = path
            && let Some(Part::Value(Value::Ref(i))) = Walk::new(self).lookup(parts)
            && let Some(Node::Array(len, fields)) = self.objects.get(*i)
        {
            let mut keys = BTreeSet::new();
            let mut remaining = KEY_BYTES;
            let mut walk = Walk::new(self);
            for (k, item) in fields {
                if k.parse::<usize>().is_ok_and(|i| i < *len) {
                    // Each element is converted separately. Invalid subkeys
                    // are skipped and duplicates only create one index entry.
                    walk.seen.clear();
                    if let Some(key) = walk.make(item, 0) {
                        remaining = remaining.checked_sub(key.size()).ok_or(())?;
                        keys.insert(key);
                    }
                    if walk.items == 0 {
                        return Err(());
                    }
                }
            }
            return Ok(keys.into_iter().collect());
        }
        Ok(self.extract(path).ok().flatten().into_iter().collect())
    }
    /// Check injectability synchronously. A generated key is assigned when
    /// the queued operation executes, after any earlier adds in the transaction.
    pub(crate) fn inject(&mut self, path: &Path, number: Option<u64>) -> bool {
        let Path::Single(parts) = path else {
            return matches!(path, Path::Absent);
        };
        if parts.is_empty() {
            return false;
        }
        let Value::Ref(mut id) = self.root else {
            return false;
        };
        for (i, name) in parts.iter().enumerate() {
            let next = self.objects.len();
            let fields = match self.objects.get_mut(id) {
                Some(Node::Record(fields) | Node::Array(_, fields)) => fields,
                _ => return false,
            };
            if i + 1 == parts.len() {
                if fields.iter().any(|(k, _)| k == name) {
                    return false;
                }
                if let Some(n) = number {
                    fields.push((name.clone(), Value::Number(n as f64)))
                }
                return true;
            }
            if let Some((_, v)) = fields.iter().find(|(k, _)| k == name) {
                let Value::Ref(child) = v else { return false };
                id = *child;
            } else if number.is_some() {
                fields.push((name.clone(), Value::Ref(next)));
                self.objects.push(Node::Record(Vec::new()));
                id = next;
            } else {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_text(s: impl Into<String>) -> Snapshot {
        Snapshot {
            root: Value::Text(s.into()),
            objects: Vec::new(),
            buffers: Vec::new(),
            shared: HashMap::new(),
            modules: Vec::new(),
            size: 0,
        }
    }

    #[test]
    fn text_key_length_and_budget_enforcement_use_utf16_units() {
        // `.length` keyPath lookup on Value::Text counts UTF-16 code units
        let length_path = Path::Single(vec!["length".to_owned()]);
        for s in ["", "ascii_text", "café", "€中\u{FFFD}", "a😀🪐b"] {
            let snap = snapshot_text(s);
            let key = snap.extract(&length_path).unwrap().unwrap();
            assert_eq!(key.numeric(), Some(s.encode_utf16().count() as f64));
        }

        // Exact KEY_BYTES budget boundary: Walk::make reserves 5 bytes header,
        // then 2 bytes per UTF-16 code unit, so max text key is (KEY_BYTES - 5) / 2 = 524_285 units.
        let max_units = (KEY_BYTES - 5) / 2;
        let root_path = Path::Single(Vec::new());

        // Pure ASCII at exact limit vs 1 unit over
        let ok_ascii = snapshot_text("a".repeat(max_units));
        let key = ok_ascii.extract(&root_path).unwrap().unwrap();
        assert_eq!(key.size(), 5 + 2 * max_units);
        let over_ascii = snapshot_text("a".repeat(max_units + 1));
        assert!(over_ascii.extract(&root_path).is_err());

        // 3-byte BMP at exact limit (byte len = 3 * max_units > KEY_BYTES,
        // UTF-16 size = 5 + 2 * max_units <= KEY_BYTES -> MUST succeed!)
        let ok_bmp3 = snapshot_text("€".repeat(max_units));
        let key = ok_bmp3.extract(&root_path).unwrap().unwrap();
        assert_eq!(key.size(), 5 + 2 * max_units);
        let over_bmp3 = snapshot_text("€".repeat(max_units + 1));
        assert!(over_bmp3.extract(&root_path).is_err());

        // 4-byte astral (2 UTF-16 units per 4 UTF-8 bytes) at exact limit vs over
        let astral_pairs = max_units / 2;
        let mut exact_astral = "😀".repeat(astral_pairs);
        if max_units % 2 == 1 {
            exact_astral.push('a');
        }
        assert_eq!(exact_astral.encode_utf16().count(), max_units);
        let key = snapshot_text(exact_astral).extract(&root_path).unwrap().unwrap();
        assert_eq!(key.size(), 5 + 2 * max_units);
        let over_astral = snapshot_text("😀".repeat(astral_pairs + 1));
        assert!(over_astral.extract(&root_path).is_err());

        // Array of two strings whose combined UTF-16 bytes exceed KEY_BYTES
        let half = (KEY_BYTES / 4) + 16;
        let arr_snap = Snapshot {
            root: Value::Ref(0),
            objects: vec![Node::Array(
                2,
                vec![
                    ("0".to_owned(), Value::Text("é".repeat(half))),
                    ("1".to_owned(), Value::Text("€".repeat(half))),
                ],
            )],
            buffers: Vec::new(),
            shared: HashMap::new(),
            modules: Vec::new(),
            size: 0,
        };
        assert!(arr_snap.extract(&root_path).is_err());
    }
}
