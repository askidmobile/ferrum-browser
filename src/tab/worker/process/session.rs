//! A document process can navigate by index. It never receives URLs or
//! structured state belonging to other documents in this tab.
use super::*;
use ferrum_js::history::MAX_ENTRIES;
use ferrum_net::broker::Network;
use ferrum_platform::{wire_enum, wire_fields};

pub(in crate::tab::worker) struct Navigation {
    pub request: HttpRequest,
    pub push: bool,
    pub traversal: Option<usize>,
    pub version: u64,
    pub blank_creator: Option<crate::tab::BlankCreator>,
}

#[derive(Default)]
pub(in crate::tab::worker) struct Seed {
    pub generation: u64,
    pub group: u64,
    pub count: usize,
    pub cursor: usize,
}
wire_fields!(Seed {
    generation,
    group,
    count,
    cursor
});

pub(in crate::tab) enum History {
    Commit(Url),
    Write(Url, Option<Vec<u8>>, bool),
    Move(usize),
    Scroll(f32, f32),
}
wire_enum!(History {0=>Commit(url),1=>Write(url,state,replace),2=>Move(index),3=>Scroll(x,y)});

type Restored = (usize, u64, Url, Option<Vec<u8>>, Option<(f32, f32)>);
struct Entry {
    group: u64,
    url: Url,
    state: Option<Vec<u8>>,
    scroll: Option<(f32, f32)>,
    blank_creator: Option<crate::tab::BlankCreator>,
}
impl Entry {
    fn new(group: u64, url: Url, blank_creator: Option<crate::tab::BlankCreator>) -> Self {
        Self {
            group,
            url,
            state: None,
            scroll: None,
            blank_creator,
        }
    }
    fn size(&self) -> usize {
        let blank_bytes = self.blank_creator.as_ref().map_or(0, |bc| {
            bc.base_url.as_ref().map_or(0, |u| u.to_string().len())
                + bc.origin.as_ref().map_or(0, String::len)
        });
        self.state.as_ref().map_or(0, Vec::len) + self.url.to_string().len() + blank_bytes
    }
}

#[derive(Default)]
pub(super) struct Ledger {
    entries: Vec<Entry>,
    cursor: usize,
    generation: u64,
    committed: bool,
}
impl Ledger {
    fn write(&mut self, entry: Entry, replace: bool) {
        if replace && !self.entries.is_empty() {
            self.entries[self.cursor] = entry;
        } else {
            self.entries.truncate(self.cursor + 1);
            self.entries.push(entry);
            if self.entries.len() > MAX_ENTRIES {
                self.entries.remove(0);
            }
            self.cursor = self.entries.len() - 1;
        }
    }
    pub fn start(&mut self, next: &mut Navigation, tab: u32) -> Seed {
        self.generation += 1;
        let same = self
            .entries
            .get(self.cursor)
            .is_some_and(|e| e.url == next.request.url);
        if let Some(index) = next.traversal {
            self.cursor = index;
            if next.blank_creator.is_none() {
                next.blank_creator = self.entries[self.cursor].blank_creator.clone();
            }
        } else if !same {
            self.write(
                Entry::new(
                    self.generation,
                    next.request.url.clone(),
                    next.blank_creator.clone(),
                ),
                !next.push,
            );
        } else if next.push {
            self.write(
                Entry::new(
                    self.generation,
                    next.request.url.clone(),
                    next.blank_creator.clone(),
                ),
                true,
            );
        } else if let Some(cur) = self.entries.get_mut(self.cursor) {
            if next.blank_creator.is_some() {
                cur.blank_creator = next.blank_creator.clone();
            } else if cur.blank_creator.is_some() {
                next.blank_creator = cur.blank_creator.clone();
            }
        }
        self.committed = false;
        // Top-level addresses can be very large data URLs. Retire old
        // entries before seeding the new process, keeping indices aligned.
        let mut used: usize = self.entries.iter().map(Entry::size).sum();
        while used > 48 * 1024 * 1024 && self.entries.len() > 1 {
            let idx = if self.cursor == 0 {
                self.entries.len() - 1
            } else {
                self.cursor -= 1;
                0
            };
            used -= self.entries.remove(idx).size();
        }
        let group = self.entries[self.cursor].group;
        next.request
            .bind_history(tab, group, next.traversal.is_some());
        Seed {
            generation: self.generation,
            group,
            count: self.entries.len(),
            cursor: self.cursor,
        }
    }
    pub fn address(&self) -> &Url {
        &self.entries[self.cursor].url
    }
    pub fn status(&mut self, status: &mut Status) {
        status.back = self.cursor > 0;
        status.forward = self.cursor + 1 < self.entries.len();
        let cur = self.entries.get(self.cursor);
        status.back_same_doc = self.committed
            && self.cursor > 0
            && cur
                .zip(self.entries.get(self.cursor - 1))
                .is_some_and(|(c, prev)| {
                    prev.group == c.group && permissions::same_page(&prev.url, &c.url)
                });
        status.forward_same_doc = self.committed
            && cur
                .zip(self.entries.get(self.cursor.saturating_add(1)))
                .is_some_and(|(c, next)| {
                    next.group == c.group && permissions::same_page(&next.url, &c.url)
                });
        if self.committed
            && status.url == *self.address()
            && status.height.is_some()
            && (0.1..=10.).contains(&status.zoom)
        {
            self.entries[self.cursor].scroll =
                Some((status.scroll.0 / status.zoom, status.scroll.1 / status.zoom));
        }
    }
    pub fn handle(
        &mut self,
        bytes: &[u8],
        net: &Network,
        version: u64,
    ) -> io::Result<(Vec<u8>, Option<Navigation>)> {
        let action = History::decode(bytes)?;
        let current = &self.entries[self.cursor];
        let group = current.group;
        match action {
            History::Commit(url) => {
                if self.committed || url != net.top() {
                    return Vec::<Restored>::new().encode().map(|v| (v, None));
                }
                self.committed = true;
                let allowed = net.permits(&url);
                if !permissions::same_page(&url, &current.url) {
                    self.entries[self.cursor] = Entry::new(self.generation, url.clone(), None);
                } else {
                    self.entries[self.cursor].url = url.clone();
                }
                // A failed HTTP load must not recover a previous page's state.
                let mut result: Vec<Restored> = Vec::new();
                let group = self.entries[self.cursor].group;
                let mut bytes = 0;
                if allowed {
                    for (i, entry) in self.entries.iter().enumerate() {
                        if entry.group == group && permissions::same_page(&entry.url, &url) {
                            bytes += entry.size();
                            if bytes > 60 * 1024 * 1024 {
                                break;
                            }
                            result.push((
                                i,
                                group,
                                entry.url.clone(),
                                entry.state.clone(),
                                entry.scroll,
                            ));
                        }
                    }
                }
                return Ok((result.encode()?, None));
            }
            History::Write(url, state, replace) => {
                if !self.committed
                    || !permissions::same_page(&url, &net.top())
                    || state.as_ref().is_some_and(|s| s.len() > 4 * 1024 * 1024)
                {
                    return Err(ipc::invalid());
                }
                let mut entry = Entry::new(group, url, current.blank_creator.clone());
                entry.state = state;
                // Limit retained serialized graph data, even if a script
                // updates session history once per frame indefinitely.
                if self.entries.iter().map(Entry::size).sum::<usize>() + entry.size()
                    > 56 * 1024 * 1024
                {
                    return Err(ipc::invalid());
                }
                self.write(entry, replace);
            }
            History::Move(index) => {
                let target = self.entries.get(index).ok_or_else(ipc::invalid)?;
                if target.group != group
                    || !self.committed
                    || !permissions::same_page(&target.url, &net.top())
                {
                    return Ok((
                        Vec::new(),
                        Some(Navigation {
                            request: HttpRequest::get(target.url.clone()),
                            push: false,
                            traversal: Some(index),
                            version,
                            blank_creator: target.blank_creator.clone(),
                        }),
                    ));
                }
                self.cursor = index;
            }
            History::Scroll(x, y) => {
                if self.committed {
                    self.entries[self.cursor].scroll = Some((x, y));
                }
            }
        }
        Ok((true.encode()?, None))
    }
}
