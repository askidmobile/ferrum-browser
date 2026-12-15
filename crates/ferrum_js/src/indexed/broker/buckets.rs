//! Bucket metadata lives in the profile, not in the page. A bucket handle
//! refers to a generation, so recreation never revives previously issued
//! handles, even when the database and bucket names are reused.
use super::*;
use ferrum_platform::wire_fields;

pub(super) const CATALOG: u64 = u64::MAX;
const PER_SITE: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::indexed) struct Settings {
    pub quota: usize,
    pub expires: Option<f64>,
    pub strict: bool,
}
wire_fields!(Settings {
    quota,
    expires,
    strict
});
#[derive(Clone, Debug, PartialEq)]
pub(in crate::indexed) struct Info {
    pub id: u64,
    pub usage: usize,
    pub settings: Settings,
}
wire_fields!(Info {
    id,
    usage,
    settings
});

pub(in crate::indexed) enum Control {
    Keys,
    Open(String, Settings),
    Remove(String),
    Stat(u64),
    Expire(u64, f64),
}
wire_enum!(Control{0=>Keys,1=>Open(name,options),2=>Remove(name),3=>Stat(id),4=>Expire(id,time)});

pub(in crate::indexed) fn valid(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with(['-', '_'])
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.
}
impl Settings {
    pub(super) fn validate(&self) -> bool {
        self.quota > 0 && self.quota <= ORIGIN_LIMIT && self.expires.is_none_or(|t| t.is_finite())
    }
    pub(super) fn default_limits() -> Self {
        Self {
            quota: ORIGIN_LIMIT,
            expires: None,
            strict: false,
        }
    }
}

impl Pool {
    pub(super) fn details(&self, partition: &str, id: u64) -> Option<(&Name, &Settings)> {
        if matches!(id, 0 | CATALOG) {
            return None;
        }
        self.entries.iter().find_map(|(key, e)| {
            if key.2 == CATALOG && e.version == id && key.0 == partition {
                Some((key, e.settings.as_ref()?))
            } else {
                None
            }
        })
    }
    fn estimate(&self, partition: &str, id: u64) -> Reply {
        let settings = if id == 0 {
            Settings::default_limits()
        } else if let Some((_, s)) = self.details(partition, id) {
            s.clone()
        } else {
            return Reply::Closed;
        };
        let usage = self
            .accounted()
            .filter(|((p, _, b), _)| {
                p == partition && *b != CATALOG && (id == 0 || id == (*b & !TAGS))
            })
            .map(|(_, e)| e.bytes)
            .sum();
        Reply::Details(Info {
            id,
            usage,
            settings,
        })
    }
    fn upsert(&mut self, key: Name, mut options: Settings) -> Reply {
        let fresh = !self.entries.contains_key(&key);
        if fresh
            && (self.entries.len() >= MAX_FILES
                || self
                    .entries
                    .keys()
                    .filter(|k| k.0 == key.0 && k.2 == CATALOG)
                    .count()
                    >= PER_SITE)
        {
            return Reply::Quota;
        }
        let mut record = self.entries.remove(&key).unwrap_or_default();
        let generation = if fresh { self.next() } else { record.version };
        if generation >= files::BIT - 1 {
            return Reply::Quota;
        }
        // On reopen, only the expiration may change. The durability and
        // quota established at creation belong to the bucket.
        if let Some(prior) = &record.settings {
            options.quota = prior.quota;
            options.strict = prior.strict;
            if prior == &options {
                self.entries.insert(key.clone(), record);
                return self.estimate(&key.0, generation);
            }
        } else if !fresh {
            self.entries.insert(key, record);
            return Reply::Error;
        }
        let reply = if let Ok(data) = options.encode() {
            self.save(&key, &mut record, generation, data)
        } else {
            Reply::Error
        };
        if !matches!(reply, Reply::Done(_)) {
            if !fresh {
                self.entries.insert(key, record);
            }
            return reply;
        }
        record.settings = Some(options);
        self.entries.insert(key.clone(), record);
        self.estimate(&key.0, generation)
    }
    fn drop_entry(&mut self, key: &Name) -> bool {
        let Some(mut e) = self.entries.remove(key) else {
            return true;
        };
        if !matches!(self.save(key, &mut e, 0, Vec::new()), Reply::Done(_)) {
            self.entries.insert(key.clone(), e);
            return false;
        }
        true
    }
    fn remove_bucket(&mut self, key: &Name) -> bool {
        let Some(id) = self.entries.get(key).map(|e| e.version) else {
            return true;
        };
        if id == 0 || id == CATALOG || !self.drop_entry(key) {
            return false;
        }
        for watcher in self.watchers.values_mut().filter(|w| w.partition == key.0) {
            watcher.discard(id)
        }
        self.file_locks
            .retain(|_, l| l.partition != key.0 || l.bucket != id);
        self.unlinked
            .retain(|_, (k, _)| k.0 != key.0 || (k.2 & !TAGS) != id);
        let databases = self
            .entries
            .keys()
            .filter(|k| k.0 == key.0 && k.2 != CATALOG && (k.2 & !TAGS) == id)
            .cloned()
            .collect::<Vec<_>>();
        let mut ok = true;
        for db in databases {
            ok &= self.drop_entry(&db);
        }
        ok
    }
    pub(super) fn expire(&mut self, partition: &str) -> bool {
        let time = now();
        let expired = self
            .entries
            .iter()
            .filter(|(key, e)| {
                key.2 == CATALOG
                    && key.0 == partition
                    && e.settings
                        .as_ref()
                        .and_then(|s| s.expires)
                        .is_some_and(|t| t <= time)
            })
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        let mut ok = true;
        for key in expired {
            ok &= self.remove_bucket(&key);
        }
        ok
    }
    pub(super) fn control(&mut self, partition: &str, op: Control) -> Reply {
        if !self.expire(partition) {
            return Reply::Error;
        }
        match op {
            Control::Keys => Reply::Names(
                self.entries
                    .iter()
                    .filter(|(k, e)| k.2 == CATALOG && k.0 == partition && e.settings.is_some())
                    .map(|(k, _)| k.1.clone())
                    .collect(),
            ),
            Control::Open(name, settings) => {
                if !valid(&name)
                    || !settings.validate()
                    || settings.expires.is_some_and(|t| t <= now())
                {
                    return Reply::Error;
                }
                self.upsert((partition.to_owned(), name, CATALOG), settings)
            }
            Control::Remove(name) => {
                if !valid(&name) {
                    return Reply::Error;
                }
                if self.remove_bucket(&(partition.to_owned(), name, CATALOG)) {
                    Reply::Done(0)
                } else {
                    Reply::Error
                }
            }
            Control::Stat(id) => self.estimate(partition, id),
            Control::Expire(id, time) => {
                let Some((k, s)) = self.details(partition, id) else {
                    return Reply::Closed;
                };
                if !time.is_finite() || time <= now() {
                    return Reply::Error;
                }
                let key = k.clone();
                let mut options = s.clone();
                options.expires = Some(time);
                self.upsert(key, options)
            }
        }
    }
}
