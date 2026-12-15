//! Opaque Cache API records. The profile selects the storage key; a
//! renderer can only list or update cache generations in its own partition.
//! Revision checks keep simultaneous edits from silently overwriting data.
use super::*;
pub(super) const BIT: u64 = 1 << 63;
pub(in crate::indexed) enum Action {
    Names,
    Open(String),
    Delete(String),
    Read(u64),
    Write(u64, u64, Vec<u8>),
    Release(u64),
}
wire_enum!(Action{0=>Names,1=>Open(name),2=>Delete(name),3=>Read(id),4=>Write(id,revision,bytes),5=>Release(id)});

impl Pool {
    pub(super) fn cache(&mut self, owner: u64, partition: &str, bucket: u64, op: Action) -> Reply {
        let tag = BIT | bucket;
        let scoped = |key: &Name| key.0 == partition && key.2 == tag;
        let find = |id: u64| {
            self.entries
                .iter()
                .find(|(k, e)| scoped(k) && e.version == id)
        };
        let lease = (owner, 0);
        if let Action::Read(id) | Action::Write(id, _, _) | Action::Release(id) = &op
            && self.unlinked.contains_key(id)
        {
            let id = *id;
            let (key, mut entry) = self.unlinked.remove(&id).unwrap();
            let reply = if !scoped(&key) || !entry.clients.contains_key(&lease) {
                Reply::Closed
            } else {
                match op {
                    Action::Read(_) => Reply::Ready(entry.revision, Some(entry.memory.clone())),
                    Action::Release(_) => {
                        entry.clients.remove(&lease);
                        Reply::Done(0)
                    }
                    Action::Write(_, rev, bytes) => {
                        if rev != entry.revision {
                            Reply::Wait
                        } else if let Err(e) = self.check_size(&key, id, bytes.len()) {
                            e
                        } else {
                            entry.bytes = bytes.len();
                            entry.memory = bytes;
                            entry.revision = self.next();
                            Reply::Done(entry.revision)
                        }
                    }
                    _ => unreachable!(),
                }
            };
            if !entry.clients.is_empty() {
                self.unlinked.insert(id, (key, entry));
            }
            return reply;
        }
        match op {
            Action::Release(id) => {
                if let Some((_, e)) = self
                    .entries
                    .iter_mut()
                    .find(|(k, e)| scoped(k) && e.version == id)
                {
                    e.clients.remove(&lease);
                }
                Reply::Done(0)
            }
            Action::Names => {
                let mut names: Vec<_> = self
                    .entries
                    .iter()
                    .filter(|(k, _)| scoped(k))
                    .map(|(k, e)| (k.1.clone(), e.version))
                    .collect();
                names.sort_unstable_by_key(|(_, id)| *id);
                Reply::List(names)
            }
            Action::Open(name) => {
                if name.len() > NAME_LIMIT {
                    return Reply::Quota;
                }
                let key = (partition.to_owned(), name, tag);
                if let Some(e) = self.entries.get_mut(&key) {
                    e.clients.insert(lease, None);
                    return Reply::Done(e.version);
                }
                if self.entries.len() + self.unlinked.len() >= MAX_FILES
                    || self.accounted().filter(|(k, _)| k.0 == partition).count() >= 256
                {
                    return Reply::Quota;
                }
                let mut e = Entry::default();
                e.clients.insert(lease, None);
                let id = self.next();
                match self.save(&key, &mut e, id, Vec::new()) {
                    Reply::Done(_) => {
                        self.entries.insert(key, e);
                        Reply::Done(id)
                    }
                    other => other,
                }
            }
            Action::Delete(name) => {
                let k = (partition.to_owned(), name, tag);
                let Some(mut e) = self.entries.remove(&k) else {
                    return Reply::Done(0);
                };
                let retained = if !e.clients.is_empty() {
                    let Ok(memory) = e.image(&self.dir, &k) else {
                        self.entries.insert(k, e);
                        return Reply::Error;
                    };
                    Some(Entry {
                        version: e.version,
                        revision: e.revision,
                        bytes: memory.len(),
                        memory,
                        ..Default::default()
                    })
                } else {
                    None
                };
                match self.save(&k, &mut e, 0, vec![]) {
                    Reply::Done(_) => {
                        if let Some(mut record) = retained {
                            record.clients = e.clients;
                            self.unlinked.insert(record.version, (k, record));
                        }
                        Reply::Done(1)
                    }
                    reply => {
                        self.entries.insert(k, e);
                        reply
                    }
                }
            }
            Action::Read(id) => {
                let Some((key, e)) = find(id) else {
                    return Reply::Closed;
                };
                match e.image(&self.dir, key) {
                    Ok(data) => Reply::Ready(e.revision, Some(data)),
                    Err(_) => Reply::Error,
                }
            }
            Action::Write(id, rev, bytes) => {
                let Some((k, e)) = find(id) else {
                    return Reply::Closed;
                };
                if rev != e.revision {
                    return Reply::Wait;
                }
                let key = k.clone();
                let mut entry = self.entries.remove(&key).unwrap();
                let reply = self.save(&key, &mut entry, id, bytes);
                self.entries.insert(key, entry);
                reply
            }
        }
    }
}
