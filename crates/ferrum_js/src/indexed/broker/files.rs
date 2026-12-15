//! Virtual file systems for origin storage. A whole tree under one
//! (partition, bucket) is committed in one revision. No name supplied by
//! a document or a renderer is ever passed to the operating system.
use super::*;
use ferrum_platform::wire_fields;

/// Disjoint from database, cache and catalog keys.
pub(super) const BIT: u64 = 1 << 62;
const MAX_NODES: usize = 8192;
const MAX_DEPTH: usize = 128;
const MAX_LOCKS: usize = 4096;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::indexed) enum Mode {
    Siloed,
    Exclusive,
    ReadWrite,
    ReadOnly,
    Unsafe,
}
wire_enum!(Mode{0=>Siloed,1=>Exclusive,2=>ReadWrite,3=>ReadOnly,4=>Unsafe});
impl Mode {
    pub(in crate::indexed) fn name(self) -> &'static str {
        match self {
            Self::Siloed => "siloed",
            Self::Exclusive => "exclusive",
            Self::ReadWrite => "readwrite",
            Self::ReadOnly => "read-only",
            Self::Unsafe => "readwrite-unsafe",
        }
    }
    fn shared(self) -> bool {
        matches!(self, Self::Siloed | Self::ReadOnly | Self::Unsafe)
    }
    fn stream(self) -> bool {
        matches!(self, Self::Siloed | Self::Exclusive)
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::indexed) enum Kind {
    Appeared,
    Disappeared,
    Moved,
    Modified,
    Unknown,
}
wire_enum!(Kind{0=>Appeared,1=>Disappeared,2=>Moved,3=>Modified,4=>Unknown});

#[derive(Debug, Clone, PartialEq)]
pub(in crate::indexed) struct Change {
    pub seq: u64,
    pub bucket: u64,
    pub path: String,
    pub directory: bool,
    pub kind: Kind,
    pub from: Option<String>,
}
wire_fields!(Change {
    seq,
    bucket,
    path,
    directory,
    kind,
    from
});

pub(super) struct Inbox {
    pub(super) partition: String,
    events: Vec<Change>,
    bytes: usize,
}
impl Inbox {
    fn push(&mut self, change: &Change) {
        let len = change.path.len() + change.from.as_deref().unwrap_or("").len() + 96;
        if self.bytes + len > 512 * 1024 || self.events.len() >= 1024 {
            self.events.clear();
            self.bytes = 96;
            self.events.push(Change {
                seq: change.seq,
                kind: Kind::Unknown,
                directory: true,
                bucket: 0,
                path: String::new(),
                from: None,
            });
        } else {
            self.events.push(change.clone());
            self.bytes += len;
        }
    }
    pub(super) fn discard(&mut self, id: u64) {
        self.events.retain(|c| c.bucket != id)
    }
}

pub(in crate::indexed) enum Action {
    Get(String, bool, bool),
    List(String),
    Remove(String, bool),
    Move(String, String),
    Read(String),
    Id(String, bool),
    Open(String, u64, Mode, bool),
    Close(u64),
    Commit(u64, Vec<u8>),
    Size(u64),
    Range(u64, u64, usize),
    Write(u64, u64, Vec<u8>),
    Truncate(u64, u64),
    Observe(String, bool),
    Poll,
    Disconnect,
}
wire_enum!(Action{0=>Get(path,dir,create),1=>List(path),2=>Remove(path,recursive),3=>Move(from,to),4=>Read(path),
5=>Id(path,dir),6=>Open(path,id,mode,keep),7=>Close(id),8=>Commit(id,data),9=>Size(id),10=>Range(id,at,len),
11=>Write(id,at,data),12=>Truncate(id,size),13=>Observe(path,dir),14=>Poll,15=>Disconnect});
#[derive(Debug, PartialEq)]
pub(in crate::indexed) enum Answer {
    Done,
    List(Vec<(String, bool)>),
    Id(String),
    Data(Vec<u8>, i64),
    Size(u64),
    Changes(Vec<Change>),
    NotFound,
    TypeMismatch,
    InvalidModification,
    Locked,
    Disallowed,
    InvalidState,
    Quota,
    Error,
}
wire_enum!(Answer{0=>Done,1=>List(names),2=>Id(uuid),3=>Data(bytes,time),4=>Size(len),
5=>NotFound,6=>TypeMismatch,7=>InvalidModification,8=>Locked,9=>Disallowed,10=>InvalidState,11=>Quota,12=>Error,13=>Changes(changes)});

pub(super) struct Lock {
    pub(super) partition: String,
    pub(super) bucket: u64,
    path: String,
    mode: Mode,
}
impl Lock {
    fn in_tree(&self, key: &Name) -> bool {
        self.partition == key.0 && self.bucket == key.2 & !BIT
    }
}
#[derive(Default)]
struct Node {
    directory: bool,
    uuid: String,
    modified: i64,
    data: Vec<u8>,
}
wire_fields!(Node {
    directory,
    uuid,
    modified,
    data
});
type Tree = BTreeMap<String, Node>;

pub(in crate::indexed) fn component(s: &str) -> bool {
    !matches!(s, "" | "." | "..") && !s.contains(['/', '\\', '\0']) && s.len() <= NAME_LIMIT
}
pub(in crate::indexed) fn valid_path(s: &str) -> bool {
    s.is_empty()
        || s.len() <= NAME_LIMIT && s.split('/').count() <= MAX_DEPTH && s.split('/').all(component)
}
pub(in crate::indexed) fn parent(s: &str) -> &str {
    s.rsplit_once('/').map_or("", |p| p.0)
}
pub(in crate::indexed) fn name(s: &str) -> &str {
    s.rsplit('/').next().unwrap()
}
pub(in crate::indexed) fn inside(base: &str, s: &str) -> bool {
    base.is_empty()
        || s == base
        || s.strip_prefix(base)
            .is_some_and(|tail| tail.starts_with('/'))
}
fn locate<'a>(tree: &'a Tree, path: &str, dir: bool) -> Result<&'a Node, Answer> {
    let node = tree.get(path).ok_or(Answer::NotFound)?;
    if node.directory != dir {
        return Err(Answer::TypeMismatch);
    }
    Ok(node)
}

fn fresh(directory: bool) -> Result<Node, Answer> {
    let mut id = [0u8; 16];
    ferrum_platform::secure_random(&mut id).map_err(|_| Answer::Error)?;
    id[6] = id[6] & 15 | 0x40;
    id[8] = id[8] & 63 | 0x80;
    let value = u128::from_be_bytes(id);
    let hex = format!("{value:032x}");
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    Ok(Node {
        directory,
        uuid,
        modified: crate::blob::now(),
        data: Vec::new(),
    })
}
impl Pool {
    fn tree(&self, k: &Name) -> Result<Tree, Answer> {
        let Some(e) = self.entries.get(k) else {
            return Ok(Tree::from([(String::new(), fresh(true)?)]));
        };
        let data = e.image(&self.dir, k).map_err(|_| Answer::Error)?;
        if data.len() > DATABASE_LIMIT {
            return Err(Answer::Error);
        }
        let rows = Vec::<(String, Node)>::decode(&data).map_err(|_| Answer::Error)?;
        let mut tree = Tree::new();
        if rows.len() > MAX_NODES {
            return Err(Answer::Error);
        }
        for (path, node) in rows {
            if !valid_path(&path)
                || node.uuid.len() != 36
                || node.directory && !node.data.is_empty()
                || !path.is_empty() && locate(&tree, parent(&path), true).is_err()
                || tree.insert(path, node).is_some()
            {
                return Err(Answer::Error);
            }
        }
        locate(&tree, "", true).map_err(|_| Answer::Error)?;
        Ok(tree)
    }
    fn save_tree(&mut self, k: &Name, tree: Tree) -> Result<Answer, Answer> {
        if tree.len() > MAX_NODES
            || !self.entries.contains_key(k) && self.entries.len() >= MAX_FILES
        {
            return Err(Answer::Quota);
        }
        let rows: Vec<_> = tree.into_iter().collect();
        let data = rows.encode().map_err(|_| Answer::Quota)?;
        let mut entry = self.entries.remove(k).unwrap_or_default();
        let reply = self.save(k, &mut entry, 1, data);
        if entry.version != 0 {
            self.entries.insert(k.clone(), entry);
        }
        match reply {
            Reply::Done(_) => Ok(Answer::Done),
            Reply::Quota => Err(Answer::Quota),
            _ => Err(Answer::Error),
        }
    }
    pub(super) fn file_operation(
        &mut self,
        owner: u64,
        partition: &str,
        bucket: u64,
        op: Action,
    ) -> Result<Answer, Answer> {
        let key = (partition.to_owned(), String::new(), bucket | BIT);
        if let Action::Close(ticket) = op {
            if self
                .file_locks
                .get(&(owner, ticket))
                .is_some_and(|l| l.in_tree(&key))
            {
                self.file_locks.remove(&(owner, ticket));
            }
            return Ok(Answer::Done);
        }
        if let Action::Poll = op {
            let Some(i) = self.watchers.get_mut(&owner) else {
                return Err(Answer::InvalidState);
            };
            i.bytes = 0;
            return Ok(Answer::Changes(std::mem::take(&mut i.events)));
        }
        if let Action::Disconnect = op {
            self.watchers.remove(&owner);
            return Ok(Answer::Done);
        }
        let mut change = None;
        let mut tree = self.tree(&key)?;
        let locked = |p: &str| {
            self.file_locks
                .values()
                .any(|l| l.in_tree(&key) && inside(p, &l.path))
        };
        match op {
            Action::Observe(path, directory) => {
                locate(&tree, &path, directory)?;
                if self.watchers.len() >= 128 && !self.watchers.contains_key(&owner) {
                    return Err(Answer::Quota);
                }
                self.watchers.entry(owner).or_insert_with(|| Inbox {
                    partition: partition.to_string(),
                    events: vec![],
                    bytes: 0,
                });
                return Ok(Answer::Size(self.next()));
            }
            Action::Poll | Action::Disconnect => unreachable!(),
            Action::Get(path, dir, create) => {
                if !valid_path(&path) {
                    return Err(Answer::Error);
                }
                if tree.contains_key(&path) {
                    locate(&tree, &path, dir)?;
                    if self.entries.contains_key(&key) {
                        return Ok(Answer::Done);
                    }
                } else {
                    if !create {
                        return Err(Answer::NotFound);
                    }
                    locate(&tree, parent(&path), true)?;
                    change = Some((Kind::Appeared, path.clone(), dir, None));
                    tree.insert(path, fresh(dir)?);
                }
            }
            Action::List(path) => {
                locate(&tree, &path, true)?;
                let names = tree
                    .iter()
                    .filter(|(k, _)| !k.is_empty() && parent(k) == path)
                    .map(|(k, n)| (name(k).to_owned(), n.directory))
                    .collect();
                return Ok(Answer::List(names));
            }
            Action::Remove(path, recursive) => {
                if !tree.contains_key(&path) {
                    return Err(Answer::NotFound);
                }
                if locked(&path) {
                    return Err(Answer::Locked);
                }
                if !recursive && !path.is_empty() && tree.keys().any(|k| parent(k) == path) {
                    return Err(Answer::InvalidModification);
                }
                change = Some((Kind::Disappeared, path.clone(), tree[&path].directory, None));
                tree.retain(|k, _| k.is_empty() || !inside(&path, k));
            }
            Action::Move(from, to) => {
                locate(&tree, &from, false)?;
                if !valid_path(&to) || to.is_empty() {
                    return Err(Answer::Error);
                }
                locate(&tree, parent(&to), true)?;
                if locked(&from) || locked(&to) || tree.get(&to).is_some_and(|n| n.directory) {
                    return Err(Answer::Locked);
                }
                let node = tree.remove(&from).unwrap();
                change = Some((Kind::Moved, to.clone(), false, Some(from)));
                tree.insert(to, node);
            }
            Action::Read(path) => {
                let n = locate(&tree, &path, false)?;
                return Ok(Answer::Data(n.data.clone(), n.modified));
            }
            Action::Id(path, dir) => {
                return Ok(Answer::Id(locate(&tree, &path, dir)?.uuid.clone()));
            }
            Action::Open(path, ticket, mode, keep) => {
                let file = locate(&tree, &path, false)?;
                if self.file_locks.len() >= MAX_LOCKS {
                    return Err(Answer::Quota);
                }
                if self.file_locks.contains_key(&(owner, ticket))
                    || self.file_locks.values().any(|l| {
                        l.in_tree(&key) && l.path == path && (l.mode != mode || !mode.shared())
                    })
                {
                    return Err(Answer::Locked);
                }
                self.file_locks.insert(
                    (owner, ticket),
                    Lock {
                        partition: key.0,
                        bucket,
                        path,
                        mode,
                    },
                );
                return Ok(Answer::Data(
                    if keep { file.data.clone() } else { Vec::new() },
                    file.modified,
                ));
            }
            Action::Close(_) => unreachable!(),
            Action::Commit(ticket, _)
            | Action::Write(ticket, _, _)
            | Action::Truncate(ticket, _)
            | Action::Size(ticket)
            | Action::Range(ticket, _, _) => {
                let lock = self
                    .file_locks
                    .get(&(owner, ticket))
                    .filter(|l| l.in_tree(&key))
                    .ok_or(Answer::InvalidState)?;
                if lock.mode.stream() != matches!(op, Action::Commit(..)) {
                    return Err(Answer::InvalidState);
                }
                let file = tree.get_mut(&lock.path).ok_or(Answer::NotFound)?;
                let len = file.data.len();
                match op {
                    Action::Size(_) => return Ok(Answer::Size(len as u64)),
                    Action::Range(_, pos, n) => {
                        let at = (pos.min(len as u64)) as usize;
                        return Ok(Answer::Data(
                            file.data[at..at + n.min(len - at)].to_vec(),
                            file.modified,
                        ));
                    }
                    _ if lock.mode == Mode::ReadOnly => return Err(Answer::Disallowed),
                    Action::Commit(_, data) => {
                        if data.len() > DATABASE_LIMIT {
                            return Err(Answer::Quota);
                        }
                        file.data = data
                    }
                    Action::Truncate(_, n) => {
                        if n > DATABASE_LIMIT as u64 {
                            return Err(Answer::Quota);
                        }
                        file.data.resize(n as usize, 0)
                    }
                    Action::Write(_, pos, data) => {
                        let end = pos.saturating_add(data.len() as u64);
                        if end > DATABASE_LIMIT as u64 {
                            return Err(Answer::Quota);
                        }
                        if end > len as u64 {
                            file.data.resize(end as usize, 0)
                        }
                        file.data[pos as usize..end as usize].copy_from_slice(&data)
                    }
                    _ => return Err(Answer::Error),
                }
                file.modified = crate::blob::now();
                change = Some((Kind::Modified, lock.path.clone(), false, None));
            }
        }
        let answer = self.save_tree(&key, tree)?;
        if let Some((kind, path, directory, from)) = change
            && !self.watchers.is_empty()
        {
            let event = Change {
                seq: self.next(),
                bucket,
                kind,
                path,
                directory,
                from,
            };
            for inbox in self
                .watchers
                .values_mut()
                .filter(|m| m.partition == partition)
            {
                inbox.push(&event);
            }
        }
        Ok(answer)
    }
}
