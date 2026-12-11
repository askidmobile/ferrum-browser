//! Sandboxed local profile storage inside `./browser_data/`:
//! bookmarks, history, settings, per-origin `localStorage`, and safe downloads.
//! Strictly confined inside the project directory.

use ferrum_net::sanitize_filename;
use std::collections::HashMap;
use std::fs;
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

#[derive(Debug, Clone)]
pub struct BrowserSettings {
    pub dark_mode: bool,
    pub home_url: String,
    pub search_template: String,
    pub js_enabled: bool,
    pub default_zoom: f32,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            dark_mode: true,
            home_url: String::from("about:home"),
            search_template: String::from("https://html.duckduckgo.com/html/?q={query}"),
            js_enabled: true,
            default_zoom: 1.0,
        }
    }
}

pub struct BrowserStorage {
    pub bookmarks: Vec<Bookmark>,
    pub history: Vec<HistoryItem>,
    pub downloads: Vec<DownloadItem>,
    pub settings: BrowserSettings,
    pub origin_storage: HashMap<String, HashMap<String, String>>,
    next_visit: u64,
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

    pub fn load() -> Self {
        let _ = fs::create_dir_all(DATA_DIR);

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
            .filter(|v| !v.is_empty())
            .unwrap_or_else(default_bookmarks);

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
                if parts.len() >= 3 {
                    origin_storage
                        .entry(parts[0].clone())
                        .or_default()
                        .insert(parts[1].clone(), parts[2].clone());
                }
            }
        }

        let mut settings = BrowserSettings::default();
        if let Some(rows) = load_tsv_lines("settings.tsv") {
            for parts in rows {
                if parts.len() >= 2 {
                    match parts[0].as_str() {
                        "dark_mode" => settings.dark_mode = parts[1] == "true",
                        "home_url" => settings.home_url = parts[1].clone(),
                        "search_template" => settings.search_template = parts[1].clone(),
                        "js_enabled" => settings.js_enabled = parts[1] == "true",
                        "default_zoom" => {
                            if let Ok(z) = parts[1].parse::<f32>() {
                                settings.default_zoom = z.clamp(0.5, 3.0);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let storage = Self {
            bookmarks,
            history,
            downloads,
            settings,
            origin_storage,
            next_visit,
        };
        storage.save_all();
        storage
    }

    pub fn load_origin_local_storage(&self, origin: &str) -> HashMap<String, String> {
        self.origin_storage.get(origin).cloned().unwrap_or_default()
    }

    pub fn save_origin_local_storage(&mut self, origin: &str, data: &HashMap<String, String>) {
        if data.is_empty() {
            self.origin_storage.remove(origin);
        } else {
            self.origin_storage.insert(origin.to_owned(), data.clone());
        }
        let mut out = String::new();
        for (orig, kv) in &self.origin_storage {
            for (k, v) in kv {
                out.push_str(&format!(
                    "{}\t{}\t{}\n",
                    sanitize_tsv(orig),
                    sanitize_tsv(k),
                    sanitize_tsv(v)
                ));
            }
        }
        let _ = fs::write(data_file("local_storage.tsv"), out);
    }

    /// Saves a downloaded attachment safely inside `./browser_data/downloads/` with path sanitization.
    pub fn save_download(&mut self, raw_filename: &str, url: &str, bytes: &[u8]) -> Option<DownloadItem> {
        let safe_name = sanitize_filename(raw_filename);
        let dl_dir = Self::data_dir().join("downloads");
        let _ = fs::create_dir_all(&dl_dir);

        let mut target = dl_dir.join(&safe_name);
        let mut final_name = safe_name.clone();
        let mut counter = 1u32;
        while target.exists() && counter < 999 {
            final_name = format!("{counter}_{safe_name}");
            target = dl_dir.join(&final_name);
            counter += 1;
        }

        if fs::write(&target, bytes).is_ok() {
            let rel = format!("browser_data/downloads/{final_name}");
            let rec = DownloadItem {
                filename: final_name,
                url: url.to_owned(),
                size_bytes: bytes.len(),
                saved_rel_path: rel,
            };
            self.downloads.push(rec.clone());
            self.save_downloads();
            Some(rec)
        } else {
            None
        }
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
        if self.history.last().map(|h| h.url.as_str()) == Some(url) {
            if let Some(last) = self.history.last_mut()
                && !title.is_empty()
            {
                last.title = title.to_owned();
            }
            self.save_history();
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
        self.save_history();
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.save_history();
    }

    pub fn save_all(&self) {
        self.save_bookmarks();
        self.save_history();
        self.save_downloads();
        self.save_settings();
    }

    pub fn save_bookmarks(&self) {
        let mut out = String::new();
        for b in &self.bookmarks {
            out.push_str(&sanitize_tsv(&b.title));
            out.push('\t');
            out.push_str(&sanitize_tsv(&b.url));
            out.push('\n');
        }
        let _ = fs::write(data_file("bookmarks.tsv"), out);
    }

    pub fn save_history(&self) {
        let mut out = String::new();
        for h in &self.history {
            out.push_str(&sanitize_tsv(&h.title));
            out.push('\t');
            out.push_str(&sanitize_tsv(&h.url));
            out.push('\n');
        }
        let _ = fs::write(data_file("history.tsv"), out);
    }

    pub fn save_downloads(&self) {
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
        let _ = fs::write(data_file("downloads.tsv"), out);
    }

    pub fn save_settings(&self) {
        let out = format!(
            "dark_mode\t{}\nhome_url\t{}\nsearch_template\t{}\njs_enabled\t{}\ndefault_zoom\t{}\n",
            self.settings.dark_mode,
            sanitize_tsv(&self.settings.home_url),
            sanitize_tsv(&self.settings.search_template),
            self.settings.js_enabled,
            self.settings.default_zoom
        );
        let _ = fs::write(data_file("settings.tsv"), out);
    }
}

fn default_bookmarks() -> Vec<Bookmark> {
    vec![
        Bookmark {
            title: String::from("Главная"),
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
