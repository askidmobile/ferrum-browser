//! Sandboxed local profile storage inside `./browser_data/`:
//! bookmarks, history, settings, per-origin `localStorage`, and safe downloads.
//! Strictly confined inside the project directory.

pub(crate) mod bookmarks;
pub(crate) mod links;
pub mod passwords;
mod preferences;
mod shared;
pub use bookmarks::BookmarkFolderNode;
pub(crate) use preferences::{ENGINES, engine_display_name};
use crate::i18n::Language;
use ferrum_net::sanitize_filename;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

const DATA_DIR: &str = "browser_data";

#[derive(Debug, Clone)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct HistoryItem {
    pub title: String,
    pub url: String,
    pub visit_index: u64,
}

#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub filename: String,
    pub url: String,
    pub size_bytes: usize,
    pub saved_rel_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReducedMotionPreference {
    #[default]
    Auto,
    Off,
    Reduce,
}

impl ReducedMotionPreference {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Off, Self::Reduce];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::Reduce => "reduce",
        }
    }

    pub fn from_setting(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            "reduce" => Some(Self::Reduce),
            _ => None,
        }
    }

    pub const fn resolve(self, os_reduced_motion: Option<bool>) -> bool {
        match self {
            Self::Auto => match os_reduced_motion {
                Some(v) => v,
                None => false,
            },
            Self::Off => false,
            Self::Reduce => true,
        }
    }

    pub fn is_effective_reduced(self) -> bool {
        match self {
            Self::Auto => ferrum_platform::reduced_motion().unwrap_or(false),
            Self::Off => false,
            Self::Reduce => true,
        }
    }

    pub const fn label(self, s: &'static crate::i18n::Strings) -> &'static str {
        match self {
            Self::Auto => s.reduced_motion_auto,
            Self::Off => s.reduced_motion_off,
            Self::Reduce => s.reduced_motion_reduce,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BrowserSettings {
    pub dark_mode: bool,
    pub show_bookmark_bar: bool,
    pub custom_search_template: Option<String>,
    pub home_url: String,
    pub search_template: String,
    pub js_enabled: bool,
    pub default_zoom: f32,
    pub language: Language,
    pub reduced_motion: ReducedMotionPreference,
    /// Opt in to pointer effects on the start page while other pages follow the OS.
    pub allow_home_motion: bool,
    /// Show tabs in a collapsible left sidebar instead of the horizontal top strip.
    pub vertical_tabs: bool,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            dark_mode: true,
            show_bookmark_bar: true,
            custom_search_template: None,
            home_url: String::from("about:home"),
            search_template: ENGINES[0].1.to_owned(),
            js_enabled: true,
            default_zoom: 1.0,
            language: Language::En,
            reduced_motion: ReducedMotionPreference::Auto,
            allow_home_motion: false,
            vertical_tabs: false,
        }
    }
}

impl BrowserSettings {
    pub fn home_motion_override(&self) -> bool {
        self.reduced_motion == ReducedMotionPreference::Auto && self.allow_home_motion
    }

    pub fn effective_reduced_motion(&self) -> bool {
        self.reduced_motion.is_effective_reduced()
    }
}

static NEXT_RESOURCE_CACHE_SCOPE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

fn next_resource_cache_scope() -> u64 {
    NEXT_RESOURCE_CACHE_SCOPE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub struct BrowserStorage {
    pub channels: ferrum_js::channels::Bus,
    pub bookmarks: Vec<Bookmark>,
    pub bookmark_folders: HashMap<String, String>,
    pub explicit_folders: Vec<String>,
    pub history: Vec<HistoryItem>,
    pub downloads: Vec<DownloadItem>,
    pub download_tasks: Vec<crate::downloads::DownloadTask>,
    pub spell_user_words: std::collections::HashSet<String>,
    pub settings: BrowserSettings,
    pub origin_storage: ferrum_js::StorageNamespace,
    pub profile_id: crate::profile::ProfileId,
    pub profile_dir: PathBuf,
    pub incognito: bool,
    pub passwords: passwords::PasswordStore,
    next_visit: u64,
    persistent: bool,
    replica: bool,
    shared: shared::Profile,
    /// Isolates processed-resource cache entries between profiles/sessions.
    pub(crate) resource_cache_scope: u64,
    /// Host-issued ephemeral base range for the owning tab (0 in the UI
    /// process until a tab is created; set for the renderer's tab copy).
    pub(crate) ephemeral_scope_base: u64,
    /// UI-process token owning this tab's ephemeral cache ranges.
    pub(crate) ephemeral_owner: u64,
}

impl Default for BrowserStorage {
    fn default() -> Self {
        Self::load()
    }
}

impl BrowserStorage {
    pub fn data_dir() -> PathBuf {
        let p = PathBuf::from(DATA_DIR);
        let _ = fs::create_dir_all(&p);
        p
    }

    /// Profile-scoped id used to isolate processed-resource caches between
    /// separate browser sessions/profiles in one process.
    pub fn resource_cache_scope(&self) -> u64 {
        self.resource_cache_scope
    }

    pub fn is_incognito(&self) -> bool {
        self.incognito
    }

    pub fn is_persistent(&self) -> bool {
        self.persistent && !self.incognito
    }

    pub fn downloads_dir(&self) -> PathBuf {
        if self.is_persistent() {
            self.profile_dir.join("downloads")
        } else {
            std::env::temp_dir().join("ferrum-test-downloads")
        }
    }

    /// Strictly ephemeral incognito storage: zero reads or writes to disk for
    /// cookies, HTTP cache, localStorage, IndexedDB, OPFS, history, bookmarks,
    /// downloads, session snapshots, or spellcheck user dictionary.
    pub fn incognito() -> Self {
        let mut st = Self::in_memory();
        st.incognito = true;
        st
    }

    /// No profile reads or writes. Explicit file downloads still use create_new
    /// in the temporary directory, never the user's downloads directory.
    pub fn in_memory() -> Self {
        let settings = BrowserSettings::default();
        Self {
            bookmarks: default_bookmarks(settings.language),
            bookmark_folders: HashMap::new(),
            explicit_folders: Vec::new(),
            history: Vec::new(),
            downloads: Vec::new(),
            download_tasks: Vec::new(),
            spell_user_words: std::collections::HashSet::new(),
            settings,
            origin_storage: Default::default(),
            profile_id: crate::profile::ProfileId::default_profile(),
            profile_dir: PathBuf::from(DATA_DIR),
            incognito: false,
            passwords: passwords::PasswordStore::in_memory(),
            next_visit: 1,
            channels: Default::default(),
            persistent: false,
            replica: false,
            shared: Default::default(),
            resource_cache_scope: next_resource_cache_scope(),
            ephemeral_scope_base: 0,
            ephemeral_owner: 0,
        }
    }

    pub fn load() -> Self {
        Self::load_for_profile(
            crate::profile::ProfileId::default_profile(),
            PathBuf::from(DATA_DIR),
        )
    }

    pub fn load_for_profile(
        profile_id: crate::profile::ProfileId,
        profile_dir: PathBuf,
    ) -> Self {
        let _ = fs::create_dir_all(&profile_dir);

        let (settings, persist_detected_language) = preferences::resolve_initial_settings(
            load_tsv_lines_in(&profile_dir, "settings.tsv"),
            &ferrum_platform::locale::preferred_languages(),
        );

        let mut bookmark_folders: HashMap<String, String> = HashMap::new();
        let mut explicit_folders: Vec<String> = Vec::new();
        let bookmarks = load_tsv_lines_in(&profile_dir, "bookmarks.tsv")
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|mut parts| {
                        if parts.len() >= 2 && parts[0] == "__FOLDER__" {
                            let folder = bookmarks::normalize_folder_path(&parts[1]);
                            if !folder.is_empty() && !explicit_folders.contains(&folder) {
                                explicit_folders.push(folder);
                            }
                            return None;
                        }
                        if parts.len() >= 2 {
                            let folder = if parts.len() >= 3 {
                                bookmarks::normalize_folder_path(&parts.remove(2))
                            } else {
                                String::new()
                            };
                            let url = parts.remove(1);
                            let title = parts.remove(0);
                            if !folder.is_empty() {
                                if !explicit_folders.contains(&folder) {
                                    explicit_folders.push(folder.clone());
                                }
                                bookmark_folders.insert(url.clone(), folder);
                            }
                            Some(Bookmark { title, url })
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| default_bookmarks(settings.language));

        let mut next_visit = 1u64;
        let history = load_tsv_lines_in(&profile_dir, "history.tsv")
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|mut parts| {
                        if parts.len() >= 2 {
                            let url = parts.remove(1);
                            let title = parts.remove(0);
                            let idx = next_visit;
                            next_visit += 1;
                            Some(HistoryItem {
                                title,
                                url,
                                visit_index: idx,
                            })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut download_tasks = Vec::new();
        let mut next_dl_id = 1u64;
        let downloads = load_tsv_lines_in(&profile_dir, "downloads.tsv")
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|parts| {
                        if parts.len() >= 4 {
                            let filename = parts[0].clone();
                            let url = parts[1].clone();
                            let size_bytes = parts[2].parse().unwrap_or(0);
                            let saved_rel_path = parts[3].clone();
                            if parts.len() >= 6 {
                                let state = crate::downloads::DownloadState::from_str(&parts[4]);
                                let total_bytes = parts[5].parse::<u64>().ok();
                                let received_bytes = parts
                                    .get(6)
                                    .and_then(|s| s.parse::<u64>().ok())
                                    .unwrap_or(size_bytes as u64);
                                let etag = parts.get(7).filter(|s| !s.is_empty()).cloned();
                                let last_modified = parts.get(8).filter(|s| !s.is_empty()).cloned();
                                let part_rel_path = parts.get(9).cloned().unwrap_or_default();
                                download_tasks.push(crate::downloads::DownloadTask {
                                    id: next_dl_id,
                                    filename: filename.clone(),
                                    url: url.clone(),
                                    saved_rel_path: saved_rel_path.clone(),
                                    part_rel_path,
                                    received_bytes,
                                    total_bytes,
                                    speed_bps: 0,
                                    eta_secs: None,
                                    etag,
                                    last_modified,
                                    accept_ranges: false,
                                    state,
                                    error: None,
                                    started_at_ms: 0,
                                    completed_at_ms: None,
                                });
                                next_dl_id += 1;
                                if state != crate::downloads::DownloadState::Completed {
                                    return None;
                                }
                            }
                            Some(DownloadItem {
                                filename,
                                url,
                                size_bytes,
                                saved_rel_path,
                            })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let spell_user_words: std::collections::HashSet<String> =
            load_tsv_lines_in(&profile_dir, "spell_dict.tsv")
                .map(|rows| {
                    rows.into_iter()
                        .filter_map(|parts| parts.into_iter().next())
                        .map(|w| w.trim().to_lowercase())
                        .filter(|w| !w.is_empty())
                        .collect()
                })
                .unwrap_or_default();
        ferrum_layout::spellcheck::set_global_user_words(spell_user_words.clone());

        let mut origin_storage: HashMap<String, HashMap<String, String>> = HashMap::new();
        if let Some(rows) = load_tsv_lines_in(&profile_dir, "local_storage.tsv") {
            for parts in rows {
                if let Some((origin, key, value)) = parse_storage_row(parts) {
                    origin_storage.entry(origin).or_default().insert(key, value);
                }
            }
        }

        let indexed_dir = profile_dir.join("indexeddb");
        let storage = Self {
            channels: Default::default(),
            persistent: true,
            replica: false,
            shared: Default::default(),
            resource_cache_scope: next_resource_cache_scope(),
            ephemeral_scope_base: 0,
            ephemeral_owner: 0,
            bookmarks,
            bookmark_folders,
            explicit_folders,
            history,
            downloads,
            download_tasks,
            spell_user_words,
            settings,
            origin_storage: ferrum_js::StorageNamespace::from_serialized(origin_storage)
                .with_indexed_db(indexed_dir),
            passwords: passwords::PasswordStore::load_from_or_empty(
                profile_dir.join("passwords.tsv"),
            ),
            profile_id,
            profile_dir,
            incognito: false,
            next_visit,
        };
        if persist_detected_language {
            let _ = storage.save_settings();
        }
        storage
    }

    pub fn load_origin_local_storage(&self, origin: &str) -> HashMap<String, String> {
        self.origin_storage.snapshot(origin)
    }

    pub fn save_origin_local_storage(&mut self, origin: &str, data: &HashMap<String, String>) {
        self.origin_storage.replace(origin,data.clone());
        self.flush_local_storage();
    }

    pub fn flush_local_storage(&self) {
        let _ = Self::flush_namespace(&self.origin_storage, self.is_persistent(), &self.profile_dir);
    }

    /// The background task needs only this shared namespace. Never copy
    /// history, bookmarks or the active tab into the disk worker.
    pub(crate) fn local_data_cleanup(&self)->impl FnOnce(&ferrum_net::SiteDataScope)->bool + Send + 'static {
        let data=self.origin_storage.clone();
        let persistent=self.is_persistent();
        let dir=self.profile_dir.clone();
        move |scope|{
            let cleared=data.clear_persistent_scope(scope);
            Self::flush_namespace(&data,persistent,&dir) && cleared
        }
    }
    fn flush_namespace(data:&ferrum_js::StorageNamespace,persistent:bool,dir:&std::path::Path)->bool {
        data.flush(|namespace| {
            if !persistent {return true;}
            let mut out = String::new();
            namespace.for_each_serialized(|orig,k,v|{
                if [orig, k, v].iter().any(|s| s.contains(['\t', '\r', '\n', '\0'])) {
                    for field in [orig, k, v] {
                        out.push_str(&ferrum_net::base64::encode(field.as_bytes()));
                        out.push('\t');
                    }
                    let encoded = k.starts_with('\0') || v.starts_with('\0');
                    out.push_str(if encoded {"dom-v2\n"} else {"base64-v1\n"});
                } else {
                    out.push_str(orig);
                    out.push('\t');
                    out.push_str(k);
                    out.push('\t');
                    out.push_str(v);
                    out.push('\n');
                }
            });
            replace_profile_file_in(dir, "local_storage.tsv", out.as_bytes()).is_ok()
        })
    }

    /// Saves a downloaded attachment safely inside the profile downloads directory with path sanitization.
    pub fn save_download(&mut self, raw_filename: &str, url: &str, bytes: &[u8]) -> Option<DownloadItem> {
        let safe_name = sanitize_filename(raw_filename);
        let dl_dir = self.downloads_dir();
        fs::create_dir_all(&dl_dir).ok()?;
        for index in 0..1000 {
            let final_name = if index == 0 {
                safe_name.clone()
            } else {
                format!("{index}_{safe_name}")
            };
            let target = dl_dir.join(&final_name);
            let mut file = match fs::File::create_new(&target) {
                Ok(file) => file,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            };
            if ferrum_platform::files::mark_download(&target)
                .and_then(|_| file.write_all(bytes))
                .and_then(|_| file.flush()).is_err() {
                drop(file);
                let _ = fs::remove_file(&target);
                return None;
            }
            let rel = if self.is_persistent() {
                format!("browser_data/downloads/{final_name}")
            } else {
                target.to_string_lossy().into_owned()
            };
            let rec = DownloadItem {
                filename: final_name,
                url: url.to_owned(),
                size_bytes: bytes.len(),
                saved_rel_path: rel,
            };
            if self.replica {
                self.update_owner(shared::Update::Download(rec.clone()));
            } else {
                self.downloads.push(rec.clone());
                self.save_downloads();
            }
            return Some(rec);
        }
        None
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    pub fn toggle_bookmark(&mut self, title: &str, url: &str) -> bool {
        if let Some(pos) = self.bookmarks.iter().position(|b| b.url == url) {
            self.bookmarks.remove(pos);
            self.save_bookmarks();
            false
        } else {
            let clean_title = if title.trim().is_empty() { url } else { title.trim() };
            self.bookmarks.push(Bookmark {
                title: clean_title.to_owned(),
                url: url.to_owned(),
            });
            self.save_bookmarks();
            true
        }
    }

    pub fn record_visit(&mut self, title: &str, url: &str) {
        if self.incognito || url.starts_with("view-source:") {
            return;
        }
        if self.replica {
            self.update_owner(shared::Update::Visit(title.to_owned(), url.to_owned()));
            return;
        }
        self.add_visit(title, url);
        self.save_history();
    }

    fn add_visit(&mut self, title: &str, url: &str) {
        if self.history.last().map(|h| h.url.as_str()) == Some(url) {
            if let Some(last) = self.history.last_mut()
                && !title.is_empty()
            {
                last.title = title.to_owned();
            }
            return;
        }
        let idx = self.next_visit;
        self.next_visit += 1;
        self.history.push(HistoryItem {
            title: if title.is_empty() {
                url.to_owned()
            } else {
                title.to_owned()
            },
            url: url.to_owned(),
            visit_index: idx,
        });
        if self.history.len() > 400 {
            let excess = self.history.len() - 400;
            self.history.drain(0..excess);
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.save_history();
    }

    pub fn save_all(&self) {
        if !self.is_persistent() {
            return;
        }
        self.flush_local_storage();
        self.save_bookmarks();
        self.save_history();
        self.save_downloads();
        self.save_settings();
        self.save_spell_dict();
    }

    pub fn add_spell_word(&mut self, word: &str) {
        let norm = word.trim().to_lowercase();
        if norm.is_empty() {
            return;
        }
        self.spell_user_words.insert(norm.clone());
        ferrum_layout::spellcheck::add_global_user_word(&norm);
        self.save_spell_dict();
    }

    pub fn save_spell_dict(&self) {
        if !self.is_persistent() {
            return;
        }
        let mut words: Vec<&String> = self.spell_user_words.iter().collect();
        words.sort();
        let mut out = String::new();
        for w in words {
            out.push_str(&sanitize_tsv(w));
            out.push('\n');
        }
        let _ = replace_profile_file_in(&self.profile_dir, "spell_dict.tsv", out.as_bytes());
    }

    pub fn save_session(&self, snap: &crate::tabs_meta::SessionSnapshot) {
        if !self.is_persistent() {
            return;
        }
        let _ = replace_profile_file_in(&self.profile_dir, "session.tsv", snap.serialize().as_bytes());
    }

    pub fn load_session(&self) -> crate::tabs_meta::SessionSnapshot {
        if !self.is_persistent() {
            return crate::tabs_meta::SessionSnapshot::default();
        }
        fs::read_to_string(self.profile_dir.join("session.tsv"))
            .map(|raw| crate::tabs_meta::SessionSnapshot::deserialize(&raw))
            .unwrap_or_default()
    }

    pub fn save_bookmarks(&self) {
        self.publish(false);
        if !self.is_persistent() {
            return;
        }
        let mut out = String::new();
        for f in &self.explicit_folders {
            let clean = bookmarks::normalize_folder_path(f);
            if !clean.is_empty() {
                out.push_str("__FOLDER__\t");
                out.push_str(&sanitize_tsv(&clean));
                out.push('\n');
            }
        }
        for b in &self.bookmarks {
            out.push_str(&sanitize_tsv(&b.title));
            out.push('\t');
            out.push_str(&sanitize_tsv(&b.url));
            if let Some(folder) = self.bookmark_folders.get(&b.url)
                && !folder.is_empty()
            {
                out.push('\t');
                out.push_str(&sanitize_tsv(folder));
            }
            out.push('\n');
        }
        let _ = replace_profile_file_in(&self.profile_dir, "bookmarks.tsv", out.as_bytes());
    }

    pub fn save_history(&self) {
        self.publish(false);
        if !self.is_persistent() {
            return;
        }
        let mut out = String::new();
        for h in &self.history {
            out.push_str(&sanitize_tsv(&h.title));
            out.push('\t');
            out.push_str(&sanitize_tsv(&h.url));
            out.push('\n');
        }
        let _ = replace_profile_file_in(&self.profile_dir, "history.tsv", out.as_bytes());
    }

    pub fn save_downloads(&self) {
        self.publish(false);
        if !self.is_persistent() {
            return;
        }
        let mut out = String::new();
        for d in &self.downloads {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\n",
                sanitize_tsv(&d.filename),
                sanitize_tsv(&d.url),
                d.size_bytes,
                sanitize_tsv(&d.saved_rel_path)
            ));
        }
        for t in &self.download_tasks {
            if t.state == crate::downloads::DownloadState::Completed
                && self.downloads.iter().any(|d| d.url == t.url && d.filename == t.filename)
            {
                continue;
            }
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                sanitize_tsv(&t.filename),
                sanitize_tsv(&t.url),
                t.received_bytes,
                sanitize_tsv(&t.saved_rel_path),
                t.state.as_str(),
                t.total_bytes.map(|v| v.to_string()).unwrap_or_default(),
                t.received_bytes,
                sanitize_tsv(t.etag.as_deref().unwrap_or("")),
                sanitize_tsv(t.last_modified.as_deref().unwrap_or("")),
                sanitize_tsv(&t.part_rel_path),
            ));
        }
        let _ = replace_profile_file_in(&self.profile_dir, "downloads.tsv", out.as_bytes());
    }

    pub fn save_settings(&self) -> bool {
        self.publish(false);
        !self.is_persistent()
            || replace_profile_file_in(
                &self.profile_dir,
                "settings.tsv",
                self.settings.serialize().as_bytes(),
            )
            .is_ok()
    }

    pub fn save_passwords(&self) -> Result<(), String> {
        if !self.is_persistent() {
            return Ok(());
        }
        self.passwords.save()
    }
}

fn default_bookmarks(lang: Language) -> Vec<Bookmark> {
    vec![
        Bookmark {
            title: lang.strings().default_bookmark_home.to_owned(),
            url: String::from("about:home"),
        },
        Bookmark {
            title: String::from("WebGL 3D Studio"),
            url: String::from("about:webgl"),
        },
        Bookmark {
            title: String::from("WebAssembly Lab"),
            url: String::from("about:wasm"),
        },
        Bookmark {
            title: String::from("HTML5/CSS3/JS Demo"),
            url: String::from("about:demo"),
        },
        Bookmark {
            title: String::from("Example.com"),
            url: String::from("https://example.com/"),
        },
        Bookmark {
            title: String::from("Hacker News"),
            url: String::from("https://news.ycombinator.com/"),
        },
        Bookmark {
            title: String::from("Wikipedia Rust"),
            url: String::from("https://en.wikipedia.org/wiki/Rust_(programming_language)"),
        },
    ]
}

// Preserve ordinary legacy rows. A fourth field is unambiguous because
// the previous writer replaced tabs and line endings with spaces.
fn parse_storage_row(mut parts: Vec<String>) -> Option<(String, String, String)> {
    let encoded = parts.len() == 4 && parts[3] == "dom-v2";
    if encoded || parts.len() == 4 && parts[3] == "base64-v1" {
        parts.pop();
        for part in &mut parts {
            *part = String::from_utf8(ferrum_net::base64::decode(part).ok()?).ok()?;
        }
    }
    let [origin, key, value]: [String; 3] = parts.try_into().ok()?;
    if encoded {
        Some((origin, key, value))
    } else {
        let escape = ferrum_js::StorageNamespace::encode_legacy_field;
        Some((origin, escape(key), escape(value)))
    }
}

fn replace_profile_file_in(dir: &std::path::Path, name: &'static str, bytes: &[u8]) -> std::io::Result<()> {
    let _ = fs::create_dir_all(dir);
    // An interrupted write must not truncate the last complete profile.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = dir.join(format!(".{name}.{}.{unique}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(bytes).and_then(|_| file.flush());
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, dir.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn sanitize_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn load_tsv_lines_in(dir: &std::path::Path, name: &str) -> Option<Vec<Vec<String>>> {
    let content = fs::read_to_string(dir.join(name)).ok()?;
    Some(
        content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect(),
    )
}
