//! Sandboxed local profile storage inside `./browser_data/`:
//! bookmarks, history, settings, per-origin `localStorage`, and safe downloads.
//! Strictly confined inside the project directory.

pub(crate) mod links;
pub mod passwords;
mod preferences;
mod shared;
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
    pub history: Vec<HistoryItem>,
    pub downloads: Vec<DownloadItem>,
    pub settings: BrowserSettings,
    pub origin_storage: ferrum_js::StorageNamespace,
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

    /// No profile reads or writes. Explicit file downloads still use create_new
    /// in the temporary directory, never the user's downloads directory.
    pub fn in_memory() -> Self {
        let settings = BrowserSettings::default();
        Self {
            bookmarks: default_bookmarks(settings.language),
            history: Vec::new(),
            downloads: Vec::new(),
            settings,
            origin_storage: Default::default(),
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
        let _ = fs::create_dir_all(DATA_DIR);

        let (settings, persist_detected_language) = preferences::resolve_initial_settings(
            load_tsv_lines("settings.tsv"),
            &ferrum_platform::locale::preferred_languages(),
        );

        let bookmarks = load_tsv_lines("bookmarks.tsv")
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|mut parts| {
                        if parts.len() >= 2 {
                            let url = parts.remove(1);
                            let title = parts.remove(0);
                            Some(Bookmark { title, url })
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| default_bookmarks(settings.language));

        let mut next_visit = 1u64;
        let history = load_tsv_lines("history.tsv")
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

        let downloads = load_tsv_lines("downloads.tsv")
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|parts| {
                        if parts.len() >= 4 {
                            Some(DownloadItem {
                                filename: parts[0].clone(),
                                url: parts[1].clone(),
                                size_bytes: parts[2].parse().unwrap_or(0),
                                saved_rel_path: parts[3].clone(),
                            })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut origin_storage: HashMap<String, HashMap<String, String>> = HashMap::new();
        if let Some(rows) = load_tsv_lines("local_storage.tsv") {
            for parts in rows {
                if let Some((origin, key, value)) = parse_storage_row(parts) {
                    origin_storage.entry(origin).or_default().insert(key, value);
                }
            }
        }

        let storage = Self {
            channels: Default::default(),
            persistent: true,
            replica: false,
            shared: Default::default(),
            resource_cache_scope: next_resource_cache_scope(),
            ephemeral_scope_base: 0,
            ephemeral_owner: 0,
            bookmarks,
            history,
            downloads,
            settings,
            origin_storage:ferrum_js::StorageNamespace::from_serialized(origin_storage)
                .with_indexed_db(Self::data_dir().join("indexeddb")),
            passwords: passwords::PasswordStore::load_from_or_empty(
                Self::data_dir().join("passwords.tsv"),
            ),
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
        let _=Self::flush_namespace(&self.origin_storage,self.persistent);
    }

    /// The background task needs only this shared namespace. Never copy
    /// history, bookmarks or the active tab into the disk worker.
    pub(crate) fn local_data_cleanup(&self)->impl FnOnce(&ferrum_net::SiteDataScope)->bool + Send + 'static {
        let data=self.origin_storage.clone();
        let persistent=self.persistent;
        move |scope|{
            let cleared=data.clear_persistent_scope(scope);
            Self::flush_namespace(&data,persistent) && cleared
        }
    }
    fn flush_namespace(data:&ferrum_js::StorageNamespace,persistent:bool)->bool {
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
            replace_profile_file("local_storage.tsv", out.as_bytes()).is_ok()
        })
    }

    /// Saves a downloaded attachment safely inside `./browser_data/downloads/` with path sanitization.
    pub fn save_download(&mut self, raw_filename: &str, url: &str, bytes: &[u8]) -> Option<DownloadItem> {
        let safe_name = sanitize_filename(raw_filename);
        let dl_dir = if self.persistent {
            Self::data_dir().join("downloads")
        } else {
            std::env::temp_dir().join("ferrum-test-downloads")
        };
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
            let rel = if self.persistent {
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
        if url.starts_with("view-source:") {
            return;
        }
        if self.replica {
            self.update_owner(shared::Update::Visit(title.to_owned(),url.to_owned()));
            return;
        }
        self.add_visit(title,url);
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
        self.flush_local_storage();
        self.save_bookmarks();
        self.save_history();
        self.save_downloads();
        self.save_settings();
    }

    pub fn save_bookmarks(&self) {
        self.publish(false);
        if !self.persistent {
            return;
        }
        let mut out = String::new();
        for b in &self.bookmarks {
            out.push_str(&sanitize_tsv(&b.title));
            out.push('\t');
            out.push_str(&sanitize_tsv(&b.url));
            out.push('\n');
        }
        let _ = replace_profile_file("bookmarks.tsv", out.as_bytes());
    }

    pub fn save_history(&self) {
        self.publish(false);
        if !self.persistent {
            return;
        }
        let mut out = String::new();
        for h in &self.history {
            out.push_str(&sanitize_tsv(&h.title));
            out.push('\t');
            out.push_str(&sanitize_tsv(&h.url));
            out.push('\n');
        }
        let _ = replace_profile_file("history.tsv", out.as_bytes());
    }

    pub fn save_downloads(&self) {
        self.publish(false);
        if !self.persistent {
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
        let _ = replace_profile_file("downloads.tsv", out.as_bytes());
    }

    pub fn save_settings(&self) -> bool {
        self.publish(false);
        !self.persistent || replace_profile_file("settings.tsv", self.settings.serialize().as_bytes()).is_ok()
    }

    pub fn save_passwords(&self) -> Result<(), String> {
        if !self.persistent {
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

fn data_file(name: &str) -> PathBuf {
    let mut p = PathBuf::from(DATA_DIR);
    p.push(name);
    p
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

fn replace_profile_file(name: &'static str, bytes: &[u8]) -> std::io::Result<()> {
    // An interrupted write must not truncate the last complete profile.
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos();
    let tmp = data_file(&format!(".{name}.{}.{unique}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(bytes).and_then(|_| file.flush());
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, data_file(name)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn sanitize_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn load_tsv_lines(name: &str) -> Option<Vec<Vec<String>>> {
    let content = fs::read_to_string(data_file(name)).ok()?;
    Some(
        content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect(),
    )
}
