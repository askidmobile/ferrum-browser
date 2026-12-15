//! For-in enumeration snapshots property names one prototype at a time.
//! The descriptor is consulted only as a key is visited. This lets a loop
//! delete a later key, and lets non-enumerable properties shadow prototypes.
use super::*;
use std::collections::HashSet;
pub(in crate::vm) struct Properties {
    current: Option<ObjId>,
    keys: Option<std::vec::IntoIter<String>>,
    seen: HashSet<String>,
    depth: usize,
}
impl Properties {
    pub(in crate::vm) fn open(rt: &mut JsRuntime, target: &JsVal) -> Result<Self, JsVal> {
        let current = if target.is_nullish() {
            None
        } else {
            let JsVal::Object(id) = array::species::receiver(rt, target.clone())? else {
                unreachable!()
            };
            Some(id)
        };
        Ok(Self {
            current,
            keys: None,
            seen: HashSet::new(),
            depth: 0,
        })
    }
    pub(in crate::vm) fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        if let Some(id) = self.current {
            mark(id)
        }
    }
    pub(in crate::vm) fn next(&mut self, rt: &mut JsRuntime) -> Result<Option<JsVal>, JsVal> {
        while let Some(id) = self.current {
            if self.keys.is_none() {
                if self.depth >= 1024 {
                    return Err(rt.throw_str("RangeError: prototype chain limit"));
                }
                self.depth += 1;
                self.keys = Some(
                    rt.checked_keys(&JsVal::Object(id), false, false)?
                        .into_iter(),
                );
            }
            for key in self.keys.as_mut().unwrap() {
                if self.seen.contains(&key) {
                    continue;
                }
                let Some(slot) = rt.checked_slot(id, &key)? else {
                    continue;
                };
                if self.seen.len() >= 2_000_000 {
                    return Err(rt.throw_str("RangeError: too many properties"));
                }
                let name = slot.enumerable.then(|| symbols::key(&key));
                self.seen.insert(key);
                if name.is_some() {
                    return Ok(name);
                }
            }
            self.current = rt.object_prototype(id)?;
            self.keys = None;
        }
        Ok(None)
    }
}
