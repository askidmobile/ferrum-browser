//! Per-profile coordinator. A renderer receives a connection in one storage
//! partition. Its opaque requests cannot choose an origin or a file path.
//! Readers share a revision. No write can overtake an earlier transaction.
//! Dropping the process or its realm releases every outstanding lease.
use super::disk::Directory;
use crate::storage::partition_key;
use ferrum_net::{
    SiteDataScope, Url,
    broker::{Network, Renderer},
};
use ferrum_platform::{
    ipc::{self, Service, Wire},
    wire_enum,
};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const NAME_LIMIT: usize = 8192;
pub(super) const DATABASE_LIMIT: usize = 32 * 1024 * 1024;
pub(super) const MAX_FILES: usize = 4096;
pub(super) const ORIGIN_LIMIT: usize = 64 * 1024 * 1024;
const PROFILE_LIMIT: usize = 512 * 1024 * 1024;
const MAX_PENDING: usize = 1024;
pub(super) type Name = (String, String, u64);
type Ticket = (u64, u64);

pub(super) mod buckets;
pub(super) mod cache;
pub(super) mod files;
const TAGS: u64 = cache::BIT | files::BIT;
pub(super) const BUCKET_MASK: u64 = !TAGS;
use buckets::{CATALOG, Control, Info, Settings};
pub(super) enum Op {
    Control(Control),
    Cache(cache::Action),
    File(files::Action),
    List,
    Open(u64, Option<u64>),
    FinishUpgrade(u64, Option<Vec<u8>>),
    Poll(u64),
    Close(u64),
    Start(u64, u64, bool, u64, Vec<u64>),
    Finish(u64, Option<Vec<u8>>),
    Append(u64, Vec<u8>),
}
wire_enum!(Op {0=>List,1=>Open(ticket,version),2=>FinishUpgrade(ticket,data),3=>Poll(connection),
    4=>Close(connection),5=>Start(ticket,connection,write,revision,scope),6=>Finish(ticket,data),7=>Append(ticket,data),8=>Control(op),9=>Cache(op),10=>File(op)});
#[derive(Debug, PartialEq)]
pub(super) enum Reply {
    Details(Info),
    File(files::Answer),
    Names(Vec<String>),
    List(Vec<(String, u64)>),
    Opened(u64, u64, Vec<u8>),
    Upgrade(u64, u64, Vec<u8>),
    Wait,
    Blocked(u64),
    Change(Option<u64>),
    Done(u64),
    Ready(u64, Option<Vec<u8>>),
    Closed,
    Quota,
    Version,
    Error,
}
wire_enum!(Reply {0=>List(data),1=>Opened(version,revision,bytes),2=>Upgrade(old,new,bytes),
    3=>Wait,4=>Blocked(old),5=>Change(new),6=>Done(version),7=>Ready(revision,image),
    8=>Closed,9=>Quota,10=>Version,11=>Error,12=>Details(info),13=>Names(list),14=>File(answer)});

#[derive(Default)]
struct Entry {
    version: u64,
    revision: u64,
    bytes: usize,
    memory: Vec<u8>,
    settings: Option<Settings>,
    clients: BTreeMap<Ticket, Option<Ticket>>,
    pending: VecDeque<Opening>,
    transactions: VecDeque<Lease>,
}
struct Opening {
    key: Ticket,
    version: Option<u64>,
    started: bool,
}
struct Lease {
    key: Ticket,
    connection: Ticket,
    write: bool,
    scope: Vec<u64>,
    revision: u64,
    started: bool,
}
impl Entry {
    fn used(&self) -> bool {
        self.version != 0 || !self.pending.is_empty() || !self.clients.is_empty()
    }
    fn image(&self, dir: &Option<Directory>, key: &Name) -> ipc::Result<Vec<u8>> {
        if self.version == 0 {
            Ok(Vec::new())
        } else if let Some(dir) = dir {
            dir.load(key, self.revision)
        } else {
            Ok(self.memory.clone())
        }
    }
}
#[derive(Default)]
struct Pool {
    dir: Option<Directory>,
    next: u64,
    failed: bool,
    entries: BTreeMap<Name, Entry>,
    file_locks: BTreeMap<Ticket, files::Lock>,
    watchers: BTreeMap<u64, files::Inbox>,
    // Deleted via CacheStorage.delete, still held open by web pages.
    // No disk backing, and never visible to a newly attached client.
    unlinked: BTreeMap<u64, (Name, Entry)>,
}
impl Pool {
    fn next(&mut self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        self.next = self.next.saturating_add(1).max(now);
        self.next
    }
    fn accounted(&self) -> impl Iterator<Item = (&Name, &Entry)> {
        self.entries
            .iter()
            .chain(self.unlinked.values().map(|(k, e)| (k, e)))
    }
    fn check_size(&self, key: &Name, version: u64, size: usize) -> Result<(), Reply> {
        let mut local = size;
        let mut total = size;
        for (name, entry) in self.accounted() {
            if name.0 == key.0 {
                local += entry.bytes;
            }
            total += entry.bytes;
        }
        if version != 0 {
            if size > DATABASE_LIMIT || local > ORIGIN_LIMIT || total > PROFILE_LIMIT {
                return Err(Reply::Quota);
            }
            let scope = key.2 & !TAGS;
            if key.2 != CATALOG && scope != 0 {
                let Some((_, settings)) = self.details(&key.0, scope) else {
                    return Err(Reply::Closed);
                };
                let used = self
                    .accounted()
                    .filter(|(k, _)| k.0 == key.0 && k.2 != CATALOG && k.2 & !TAGS == scope)
                    .map(|(_, e)| e.bytes)
                    .sum::<usize>();
                if size.saturating_add(used) > settings.quota {
                    return Err(Reply::Quota);
                }
            }
        }
        Ok(())
    }
    fn save(&mut self, key: &Name, e: &mut Entry, version: u64, bytes: Vec<u8>) -> Reply {
        self.publish(key, e, version, bytes, false)
    }
    fn publish(
        &mut self,
        key: &Name,
        e: &mut Entry,
        version: u64,
        bytes: Vec<u8>,
        append: bool,
    ) -> Reply {
        let size = if version == 0 {
            0
        } else if append {
            bytes.len().saturating_add(e.bytes)
        } else {
            bytes.len()
        };
        if let Err(e) = self.check_size(key, version, size) {
            return e;
        }
        let revision = self.next();
        if let Some(dir) = &self.dir {
            let result = if append {
                dir.append(key, e.revision, revision, &bytes)
            } else {
                dir.update(key, e.revision, version, revision, &bytes)
            };
            if result.is_err() {
                return Reply::Error;
            }
        } else if append {
            if e.memory.try_reserve(bytes.len()).is_err() {
                return Reply::Quota;
            }
            e.memory.extend_from_slice(&bytes);
        } else {
            e.memory = bytes;
        }
        e.bytes = size;
        e.version = version;
        e.revision = revision;
        Reply::Done(revision)
    }
    fn command(&mut self, owner: u64, partition: &str, name: &str, bucket: u64, op: Op) -> Reply {
        if self.failed || partition.len() > NAME_LIMIT || bucket & TAGS != 0 {
            return Reply::Error;
        }
        if let Op::Control(command) = op {
            if bucket != 0 {
                return Reply::Closed;
            }
            return self.control(partition, command);
        }
        if bucket != 0 && (!self.expire(partition) || self.details(partition, bucket).is_none()) {
            return Reply::Closed;
        }
        if let Op::File(action) = op {
            return Reply::File(
                self.file_operation(owner, partition, bucket, action)
                    .unwrap_or_else(|e| e),
            );
        }
        if let Op::Cache(action) = op {
            return self.cache(owner, partition, bucket, action);
        }
        if matches!(op, Op::List) {
            return Reply::List(
                self.entries
                    .iter()
                    .filter(|((p, _, b), e)| p == partition && *b == bucket && e.version != 0)
                    .map(|((_, n, _), e)| (n.clone(), e.version))
                    .collect(),
            );
        }
        if name.len() > NAME_LIMIT || partition.len() > NAME_LIMIT {
            return Reply::Quota;
        }
        let key = (partition.to_string(), name.to_string(), bucket);
        let mut entry = if let Some(entry) = self.entries.remove(&key) {
            entry
        } else if !matches!(op, Op::Open(..)) {
            return Reply::Closed;
        } else if self.entries.len() >= MAX_FILES
            || self
                .entries
                .keys()
                .filter(|(p, _, _)| p == partition)
                .count()
                >= 256
        {
            return Reply::Quota;
        } else {
            Entry::default()
        };
        let answer = self.apply(&key, &mut entry, owner, op);
        if entry.used() {
            self.entries.insert(key, entry);
        }
        answer
    }
    fn apply(&mut self, key: &Name, e: &mut Entry, owner: u64, op: Op) -> Reply {
        let append = matches!(&op, Op::Append(..));
        let op = match op {
            Op::Append(id, bytes) => Op::Finish(id, Some(bytes)),
            other => other,
        };
        match op {
            Op::File(..) | Op::Cache(..) | Op::Control(..) | Op::Append(..) | Op::List => {
                unreachable!()
            }
            Op::Open(id, v) => {
                let t = (owner, id);
                if e.clients.contains_key(&t) {
                    return Reply::Error;
                }
                if !e.pending.iter().any(|o| o.key == t) {
                    if e.pending.len() >= MAX_PENDING || e.clients.len() >= MAX_PENDING {
                        return Reply::Quota;
                    }
                    e.pending.push_back(Opening {
                        key: t,
                        version: v,
                        started: false,
                    });
                }
                let head = e.pending.front().unwrap();
                if head.key != t {
                    return Reply::Wait;
                }
                if head.started || head.version != v {
                    return Reply::Error;
                }
                let requested = v.map(|v| if v == 0 { e.version.max(1) } else { v });
                let prior = e.version;
                if requested.is_some_and(|v| v < prior) {
                    e.pending.pop_front();
                    return Reply::Version;
                }
                if requested != Some(prior) && !e.clients.is_empty() {
                    return if e.clients.values().all(|n| *n == Some(t)) {
                        Reply::Blocked(prior)
                    } else {
                        Reply::Wait
                    };
                }
                if requested.is_none() {
                    e.pending.pop_front();
                    return match self.save(key, e, 0, Vec::new()) {
                        Reply::Done(_) => Reply::Done(prior),
                        err => err,
                    };
                }
                let Ok(data) = e.image(&self.dir, key) else {
                    e.pending.pop_front();
                    return Reply::Error;
                };
                if requested == Some(prior) {
                    e.pending.pop_front();
                    e.clients.insert(t, None);
                    Reply::Opened(prior, e.revision, data)
                } else {
                    e.pending.front_mut().unwrap().started = true;
                    Reply::Upgrade(prior, requested.unwrap(), data)
                }
            }
            Op::FinishUpgrade(id, data) => {
                let t = (owner, id);
                if !e
                    .pending
                    .front()
                    .is_some_and(|head| head.key == t && head.started)
                {
                    return Reply::Closed;
                }
                let requested = e
                    .pending
                    .pop_front()
                    .unwrap()
                    .version
                    .unwrap_or_default()
                    .max(1);
                let Some(bytes) = data else {
                    return Reply::Done(0);
                };
                let reply = self.save(key, e, requested, bytes);
                if matches!(reply, Reply::Done(_)) {
                    e.clients.insert(t, None);
                }
                reply
            }
            Op::Poll(id) => {
                let Some(notified) = e.clients.get_mut(&(owner, id)) else {
                    return Reply::Closed;
                };
                if let Some(head) = e.pending.front()
                    && *notified != Some(head.key)
                    && !matches!(head.version,Some(n) if n<=e.version)
                {
                    *notified = Some(head.key);
                    return Reply::Change(head.version);
                }
                Reply::Wait
            }
            Op::Close(id) => {
                let t = (owner, id);
                e.clients.remove(&t);
                e.pending.retain(|o| o.key != t);
                e.transactions.retain(|tx| tx.connection != t);
                Reply::Done(0)
            }
            Op::Start(id, connection, write, revision, mut scope) => {
                if scope.is_empty() || scope.len() > 1024 {
                    return Reply::Error;
                }
                scope.sort_unstable();
                scope.dedup();
                let t = (owner, id);
                let connection = (owner, connection);
                if !e.clients.contains_key(&connection) {
                    return Reply::Closed;
                }
                let pos = if let Some(pos) = e.transactions.iter().position(|x| x.key == t) {
                    pos
                } else {
                    if e.transactions.len() >= MAX_PENDING {
                        return Reply::Quota;
                    }
                    e.transactions.push_back(Lease {
                        key: t,
                        connection,
                        write,
                        scope: scope.clone(),
                        revision: 0,
                        started: false,
                    });
                    e.transactions.len() - 1
                };
                let tx = &e.transactions[pos];
                if tx.connection != connection
                    || tx.write != write
                    || tx.scope != scope
                    || tx.started
                {
                    return Reply::Error;
                }
                if e.transactions.iter().take(pos).any(|old| {
                    (write || old.write)
                        && old.scope.iter().any(|id| scope.binary_search(id).is_ok())
                }) {
                    return Reply::Wait;
                }
                let data = if revision == e.revision {
                    None
                } else {
                    match e.image(&self.dir, key) {
                        Ok(data) => Some(data),
                        Err(_) => {
                            e.transactions.remove(pos);
                            return Reply::Error;
                        }
                    }
                };
                e.transactions[pos].revision = e.revision;
                e.transactions[pos].started = true;
                Reply::Ready(e.revision, data)
            }
            Op::Finish(id, data) => {
                let t = (owner, id);
                let Some(pos) = e.transactions.iter().position(|x| x.key == t) else {
                    return Reply::Closed;
                };
                // A disjoint writer can publish while this transaction is
                // active. Keep our lease, refresh its unmodified tables and
                // retry the atomic publish on the current revision.
                let active = &e.transactions[pos];
                if data.is_some() && active.started && active.write && active.revision != e.revision
                {
                    return match e.image(&self.dir, key) {
                        Ok(image) => {
                            e.transactions[pos].revision = e.revision;
                            Reply::Ready(e.revision, Some(image))
                        }
                        Err(_) => {
                            e.transactions.remove(pos);
                            Reply::Error
                        }
                    };
                }
                let lease = e.transactions.remove(pos).unwrap();
                if let Some(bytes) = data {
                    if !lease.started || !lease.write {
                        return Reply::Error;
                    }
                    self.publish(key, e, e.version, bytes, append)
                } else {
                    Reply::Done(e.revision)
                }
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Profile(Arc<Mutex<Pool>>);
impl Profile {
    pub(crate) fn disk(path: PathBuf) -> Self {
        let dir = Directory::new(path);
        let mut pool = Pool::default();
        match dir.list() {
            Ok(headers) => {
                for h in headers {
                    pool.next = pool.next.max(h.revision);
                    // Decode only host-authored bucket descriptors at startup.
                    // Database and Cache API records always stay opaque.
                    let settings = if h.key.2 == CATALOG
                        && buckets::valid(&h.key.1)
                        && h.len <= 128
                        && h.version < files::BIT - 1
                    {
                        dir.load(&h.key, h.revision)
                            .ok()
                            .and_then(|data| Settings::decode(&data).ok())
                            .filter(Settings::validate)
                    } else {
                        None
                    };
                    pool.entries.insert(
                        h.key,
                        Entry {
                            version: h.version,
                            revision: h.revision,
                            bytes: h.len,
                            settings,
                            ..Default::default()
                        },
                    );
                }
            }
            Err(_) => pool.failed = true,
        }
        pool.dir = Some(dir);
        let origins: std::collections::BTreeSet<_> = pool
            .entries
            .keys()
            .filter(|k| k.2 == CATALOG)
            .map(|k| k.0.clone())
            .collect();
        for origin in origins {
            pool.expire(&origin);
        }
        Self(Arc::new(Mutex::new(pool)))
    }
    pub(crate) fn site_usage(&self, scope: &SiteDataScope) -> (usize, usize, usize) {
        let pool = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut databases = 0;
        let mut caches = 0;
        let mut files = 0;
        for ((partition, _, tag), entry) in pool.accounted() {
            if *tag == CATALOG || !scope.matches_storage(partition) {
                continue;
            }
            if *tag & files::BIT != 0 {
                files += entry.bytes;
            } else if *tag & cache::BIT == 0 {
                databases += entry.bytes;
            } else {
                caches += entry.bytes;
            }
        }
        (databases, caches, files)
    }
    pub(crate) fn clear(&self, scope: &SiteDataScope) -> bool {
        let mut pool = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut success = !pool.failed;
        pool.watchers
            .retain(|_, w| !scope.matches_storage(&w.partition));
        pool.file_locks
            .retain(|_, l| !scope.matches_storage(&l.partition));
        pool.unlinked
            .retain(|_, (k, _)| !scope.matches_storage(&k.0));
        let keys: Vec<_> = pool
            .entries
            .keys()
            .filter(|(p, _, _)| scope.matches_storage(p))
            .cloned()
            .collect();
        for key in keys {
            let mut e = pool.entries.remove(&key).unwrap();
            if !matches!(pool.save(&key, &mut e, 0, Vec::new()), Reply::Done(_)) {
                success = false;
                pool.entries.insert(key, e);
            }
        }
        success
    }
    fn attach(&self, partition: String) -> Local {
        let owner = self.0.lock().unwrap_or_else(|e| e.into_inner()).next();
        Local {
            profile: self.clone(),
            partition,
            owner,
        }
    }
}

pub(super) struct Local {
    profile: Profile,
    partition: String,
    owner: u64,
}
impl Local {
    fn run(&self, name: &str, bucket: u64, op: Op) -> Reply {
        self.profile.0.lock().map_or(Reply::Error, |mut pool| {
            pool.command(self.owner, &self.partition, name, bucket, op)
        })
    }
}
impl Drop for Local {
    fn drop(&mut self) {
        let mut state = self.profile.0.lock().unwrap_or_else(|e| e.into_inner());
        state
            .file_locks
            .retain(|(owner, _), _| *owner != self.owner);
        state.watchers.remove(&self.owner);
        state.unlinked.retain(|_, (_, e)| {
            e.clients.remove(&(self.owner, 0));
            !e.clients.is_empty()
        });
        state.entries.retain(|(p, _, _), e| {
            if p == &self.partition {
                e.clients.retain(|(o, _), _| *o != self.owner);
                e.pending.retain(|o| o.key.0 != self.owner);
                e.transactions.retain(|t| t.key.0 != self.owner);
            }
            e.used()
        });
    }
}

enum Command {
    Connect(Url),
    Send(u64, String, u64, Op),
    Disconnect(u64),
}
wire_enum!(Command {0=>Connect(url),1=>Send(id,name,bucket,op),2=>Disconnect(id)});
#[derive(Default)]
pub(crate) struct Broker {
    clients: BTreeMap<u64, Local>,
}
impl Broker {
    pub(crate) fn reset(&mut self) {
        self.clients.clear();
    }
    pub(crate) fn handle(
        &mut self,
        profile: &Profile,
        net: &Network,
        bytes: &[u8],
    ) -> ipc::Result<Vec<u8>> {
        let (document, command) = <(u64, Command)>::decode(bytes)?;
        if document != net.document {
            return Reply::Closed.encode();
        }
        let reply = match command {
            Command::Connect(url) => {
                let top = net.top();
                if !net.permits(&url)
                    || self.clients.len() >= 128
                    || !matches!(url.scheme.as_str(), "http" | "https")
                    || !matches!(top.scheme.as_str(), "http" | "https")
                {
                    return Reply::Closed.encode();
                }
                let local = profile.attach(partition_key(&top, &url));
                let id = local.owner;
                self.clients.insert(id, local);
                Reply::Done(id)
            }
            Command::Send(id, name, bucket, op) => self
                .clients
                .get(&id)
                .map_or(Reply::Closed, |c| c.run(&name, bucket, op)),
            Command::Disconnect(id) => {
                self.clients.remove(&id);
                Reply::Done(0)
            }
        };
        reply.encode()
    }
}

pub(super) enum Client {
    Direct(Local),
    Remote(Renderer, u64),
}
impl Client {
    pub(super) fn connect(
        profile: &Profile,
        partition: String,
        remote: Option<&Renderer>,
        url: &Url,
    ) -> Option<Self> {
        if let Some(host) = remote {
            let Reply::Done(id) = host
                .peer
                .request(
                    Service::Indexed,
                    &(host.document, Command::Connect(url.clone())),
                )
                .ok()?
            else {
                return None;
            };
            Some(Client::Remote(host.clone(), id))
        } else {
            Some(Client::Direct(profile.attach(partition)))
        }
    }
    pub(super) fn send(&self, name: &str, op: Op) -> Reply {
        self.issue(name, 0, op)
    }
    pub(super) fn issue(&self, name: &str, bucket: u64, op: Op) -> Reply {
        match self {
            Client::Direct(local) => local.run(name, bucket, op),
            Client::Remote(host, id) => host
                .peer
                .request(
                    Service::Indexed,
                    &(
                        host.document,
                        Command::Send(*id, name.to_owned(), bucket, op),
                    ),
                )
                .unwrap_or(Reply::Error),
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        if let Client::Remote(host, id) = self {
            let _ = host
                .peer
                .request::<Reply>(Service::Indexed, &(host.document, Command::Disconnect(*id)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn client(profile: &Profile, origin: &str) -> Client {
        Client::connect(
            profile,
            origin.to_owned(),
            None,
            &Url::parse(origin).unwrap(),
        )
        .unwrap()
    }
    const A: &str = "https://one.example";
    const B: &str = "https://two.example";
    fn initialize(c: &Client, name: &str) {
        assert_eq!(
            c.send(name, Op::Open(1, Some(2))),
            Reply::Upgrade(0, 2, vec![])
        );
        assert!(matches!(
            c.send(name, Op::FinishUpgrade(1, Some(vec![3, 4]))),
            Reply::Done(_)
        ));
    }
    #[test]
    fn lease_order_rollback_and_version_change() {
        let p = Profile::default();
        let a = client(&p, A);
        initialize(&a, "x");
        let b = client(&p, A);
        let Reply::Opened(2, rev, bytes) = b.send("x", Op::Open(1, Some(0))) else {
            panic!()
        };
        assert_eq!(bytes, [3, 4]);
        assert_eq!(
            a.send("x", Op::Start(2, 1, true, rev, vec![1])),
            Reply::Ready(rev, None)
        );
        assert_eq!(
            b.send("x", Op::Start(2, 1, true, rev, vec![1])),
            Reply::Wait
        );
        assert_eq!(
            a.send("x", Op::Start(3, 1, false, rev, vec![1])),
            Reply::Wait
        );
        let Reply::Done(fresh) = a.send("x", Op::Finish(2, Some(vec![8]))) else {
            panic!()
        };
        assert_eq!(
            b.send("x", Op::Start(2, 1, true, rev, vec![1])),
            Reply::Ready(fresh, Some(vec![8]))
        );
        drop(b); // abandoned lease must not block another renderer
        assert_eq!(
            a.send("x", Op::Start(3, 1, false, rev, vec![1])),
            Reply::Ready(fresh, Some(vec![8]))
        );
        assert_eq!(a.send("x", Op::Finish(3, Some(vec![99]))), Reply::Error);
        assert_eq!(a.send("x", Op::Open(4, Some(1))), Reply::Version);
        let c = client(&p, A);
        assert_eq!(c.send("x", Op::Open(5, Some(3))), Reply::Wait);
        assert_eq!(a.send("x", Op::Poll(1)), Reply::Change(Some(3)));
        assert_eq!(a.send("x", Op::Poll(1)), Reply::Wait);
        assert_eq!(c.send("x", Op::Open(5, Some(3))), Reply::Blocked(2));
        drop(a);
        assert_eq!(
            c.send("x", Op::Open(5, Some(3))),
            Reply::Upgrade(2, 3, vec![8])
        );
        c.send("x", Op::FinishUpgrade(5, None));
        assert_eq!(c.send("", Op::List), Reply::List(vec![("x".into(), 2)]));
        assert_eq!(c.send("x", Op::Open(6, None)), Reply::Done(2));
        assert_eq!(c.send("", Op::List), Reply::List(vec![]));
    }
    #[test]
    fn opaque_catalog_checks_revision_integrity_and_partition_on_restart() {
        let root = std::env::temp_dir().join(format!(
            "ferrum-indexed-{}-{}",
            std::process::id(),
            Pool::default().next()
        ));
        let name = "../../not/a/path:con";
        let first = Profile::disk(root.clone());
        initialize(&client(&first, A), name);
        let stale = Profile::disk(root.clone());
        let p = Profile::disk(root.clone());
        let a = client(&p, A);
        let b = client(&p, B);
        assert_eq!(b.send("", Op::List), Reply::List(vec![]));
        let Reply::Opened(2, rev, image) = a.send(name, Op::Open(1, Some(0))) else {
            panic!()
        };
        assert_eq!(image, [3, 4]);
        a.send(name, Op::Start(2, 1, true, rev, vec![1]));
        assert!(matches!(
            a.send(name, Op::Finish(2, Some(vec![7]))),
            Reply::Done(_)
        ));
        assert_eq!(
            client(&stale, A).send(name, Op::Open(1, Some(0))),
            Reply::Error
        );
        initialize(&b, name);
        let scope = SiteDataScope::site(&Url::parse(A).unwrap()).unwrap();
        assert_eq!(p.site_usage(&scope).0, 1);
        assert!(p.clear(&scope));
        assert_eq!(a.send(name, Op::Poll(1)), Reply::Closed);
        assert_eq!(p.site_usage(&scope).0, 0);
        let db = root
            .read_dir()
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().is_some_and(|e| e == "fdb"))
            .unwrap();
        let mut contents = fs::read(&db).unwrap();
        *contents.last_mut().unwrap() ^= 1;
        fs::write(&db, contents).unwrap();
        assert_eq!(
            client(&Profile::disk(root.clone()), B).send(name, Op::Open(1, Some(0))),
            Reply::Error
        );
        assert!(p.clear(&SiteDataScope::all()));
        fs::remove_file(root.join(".writer")).unwrap();
        fs::remove_dir(&root).unwrap();
    }
}
