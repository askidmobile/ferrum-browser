//! The window owns the profile and is its only history/bookmark writer.
//! Page threads share live web storage and channels but take a consistent
//! read-only copy of the internal-page data only when opening an about: URL.
use super::*;
use std::sync::{Arc, Mutex};

const MAX_CHANGES: usize = 1024;
#[derive(Default, Clone)]
pub(super) struct Profile(Arc<Mutex<Shared>>);

#[derive(Default)]
struct Shared {
    pages: Option<Arc<Pages>>,
    updates: Vec<Update>,
}

struct Pages {
    bookmarks: Vec<Bookmark>,
    bookmark_folders: HashMap<String, String>,
    explicit_folders: Vec<String>,
    history: Vec<HistoryItem>,
    downloads: Vec<DownloadItem>,
    download_tasks: Vec<crate::downloads::DownloadTask>,
    settings: BrowserSettings,
}
pub(super) enum Update {
    Visit(String, String),
    Download(DownloadItem),
}

impl BrowserStorage {
    pub(crate) fn for_tab(&self) -> Self {
        self.publish(true);
        // Spelled out instead of `..Self::in_memory()`: the spread would
        // allocate a throwaway processed-cache scope for every tab.
        Self {
            settings: self.settings.clone(),
            channels: self.channels.clone(),
            origin_storage: self.origin_storage.clone(),
            passwords: self.passwords.clone(),
            shared: self.shared.clone(),
            persistent: self.persistent,
            replica: true,
            resource_cache_scope: self.resource_cache_scope,
            ephemeral_scope_base: self.ephemeral_scope_base,
            ephemeral_owner: self.ephemeral_owner,
            profile_id: self.profile_id.clone(),
            profile_dir: self.profile_dir.clone(),
            incognito: self.incognito,
            bookmarks: super::default_bookmarks(BrowserSettings::default().language),
            bookmark_folders: HashMap::new(),
            explicit_folders: Vec::new(),
            history: Vec::new(),
            downloads: Vec::new(),
            download_tasks: Vec::new(),
            spell_user_words: self.spell_user_words.clone(),
            next_visit: 1,
        }
    }
    pub(super) fn publish(&self, initialize: bool) {
        if self.replica {
            return;
        }
        let mut shared = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if shared.pages.is_some() == initialize {
            return;
        }
        shared.pages = Some(Arc::new(Pages {
            bookmarks: self.bookmarks.clone(),
            bookmark_folders: self.bookmark_folders.clone(),
            explicit_folders: self.explicit_folders.clone(),
            history: self.history.clone(),
            downloads: self.downloads.clone(),
            download_tasks: self.download_tasks.clone(),
            settings: self.settings.clone(),
        }));
    }
    pub(crate) fn refresh_internal_pages(&mut self) {
        if !self.replica {
            return;
        }
        let pages = self
            .shared
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pages
            .clone();
        if let Some(pages) = pages {
            self.bookmarks.clone_from(&pages.bookmarks);
            self.bookmark_folders.clone_from(&pages.bookmark_folders);
            self.explicit_folders.clone_from(&pages.explicit_folders);
            self.history.clone_from(&pages.history);
            self.downloads.clone_from(&pages.downloads);
            self.download_tasks.clone_from(&pages.download_tasks);
            self.settings.clone_from(&pages.settings);
        }
    }
    pub(super) fn update_owner(&self, update: Update) {
        let mut shared = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if shared.updates.len() >= MAX_CHANGES {
            // Discard old visits before losing completed downloads.
            if let Some(i) = shared
                .updates
                .iter()
                .position(|u| matches!(u, Update::Visit(..)))
            {
                shared.updates.remove(i);
            } else if matches!(update, Update::Visit(..)) {
                return;
            } else {
                shared.updates.remove(0);
            }
        }
        shared.updates.push(update);
    }
    pub(crate) fn merge_tab_updates(&mut self) {
        if self.replica {
            return;
        }
        let updates = std::mem::take(
            &mut self
                .shared
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .updates,
        );
        let (mut history, mut downloads) = (false, false);
        for change in updates {
            match change {
                Update::Visit(title, url) => {
                    self.add_visit(&title, &url);
                    history = true;
                }
                Update::Download(item) => {
                    self.downloads.push(item);
                    downloads = true;
                }
            }
        }
        if history {
            self.save_history();
        }
        if downloads {
            self.save_downloads();
        }
    }
}
