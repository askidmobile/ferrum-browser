//! Hierarchical bookmark folders and Netscape Bookmark HTML import/export.
//!
//! Imported URLs are validated strictly through [`super::links::destination`]
//! so untrusted bookmark files can never inject `javascript:`, `data:`, or
//! local `file:` URLs into the browser profile.

use super::{Bookmark, BrowserStorage};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_IMPORT_DEPTH: usize = 32;
const MAX_IMPORT_BOOKMARKS: usize = 10_000;

/// Hierarchical node representing a bookmark folder and its direct bookmarks.
#[derive(Debug, Clone, Default)]
pub struct BookmarkFolderNode {
    pub name: String,
    pub path: String,
    pub bookmarks: Vec<Bookmark>,
    pub children: Vec<BookmarkFolderNode>,
}

/// Normalizes a slash-separated folder path (`" Dev / Rust / "` -> `"Dev/Rust"`).
pub fn normalize_folder_path(raw: &str) -> String {
    raw.split('/')
        .map(str::trim)
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .map(|seg| seg.replace(['\t', '\r', '\n'], " "))
        .collect::<Vec<_>>()
        .join("/")
}

impl BrowserStorage {
    pub fn bookmark_folder(&self, url: &str) -> &str {
        self.bookmark_folders
            .get(url)
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn add_bookmark_in_folder(&mut self, title: &str, url: &str, folder: &str) {
        let clean_title = if title.trim().is_empty() {
            url.trim()
        } else {
            title.trim()
        };
        let norm_folder = normalize_folder_path(folder);
        if !norm_folder.is_empty() && !self.explicit_folders.contains(&norm_folder) {
            self.explicit_folders.push(norm_folder.clone());
        }
        if let Some(existing) = self.bookmarks.iter_mut().find(|b| b.url == url) {
            existing.title = clean_title.to_owned();
        } else {
            self.bookmarks.push(Bookmark {
                title: clean_title.to_owned(),
                url: url.to_owned(),
            });
        }
        if norm_folder.is_empty() {
            self.bookmark_folders.remove(url);
        } else {
            self.bookmark_folders.insert(url.to_owned(), norm_folder);
        }
        self.save_bookmarks();
    }

    pub fn move_bookmark_to_folder(&mut self, url: &str, folder: &str) -> bool {
        if !self.bookmarks.iter().any(|b| b.url == url) {
            return false;
        }
        let norm_folder = normalize_folder_path(folder);
        if norm_folder.is_empty() {
            self.bookmark_folders.remove(url);
        } else {
            if !self.explicit_folders.contains(&norm_folder) {
                self.explicit_folders.push(norm_folder.clone());
            }
            self.bookmark_folders.insert(url.to_owned(), norm_folder);
        }
        self.save_bookmarks();
        true
    }

    pub fn create_bookmark_folder(&mut self, folder: &str) -> bool {
        let norm = normalize_folder_path(folder);
        if norm.is_empty() || self.explicit_folders.contains(&norm) {
            return false;
        }
        self.explicit_folders.push(norm);
        self.save_bookmarks();
        true
    }

    pub fn rename_bookmark_folder(&mut self, old_path: &str, new_path: &str) -> bool {
        let old_norm = normalize_folder_path(old_path);
        let new_norm = normalize_folder_path(new_path);
        if old_norm.is_empty() || new_norm.is_empty() || old_norm == new_norm {
            return false;
        }
        let mut changed = false;
        let prefix = format!("{old_norm}/");
        for val in self.bookmark_folders.values_mut() {
            if *val == old_norm {
                *val = new_norm.clone();
                changed = true;
            } else if let Some(rest) = val.strip_prefix(&prefix) {
                *val = format!("{new_norm}/{rest}");
                changed = true;
            }
        }
        for folder in &mut self.explicit_folders {
            if *folder == old_norm {
                *folder = new_norm.clone();
                changed = true;
            } else if let Some(rest) = folder.strip_prefix(&prefix) {
                *folder = format!("{new_norm}/{rest}");
                changed = true;
            }
        }
        if changed {
            self.save_bookmarks();
        }
        changed
    }

    pub fn delete_bookmark_folder(&mut self, path: &str, remove_bookmarks: bool) -> bool {
        let norm = normalize_folder_path(path);
        if norm.is_empty() {
            return false;
        }
        let prefix = format!("{norm}/");
        let matches = |p: &str| p == norm || p.starts_with(&prefix);
        let before_explicit = self.explicit_folders.len();
        self.explicit_folders.retain(|p| !matches(p));
        let mut changed = self.explicit_folders.len() != before_explicit;
        if remove_bookmarks {
            let urls_to_remove: Vec<String> = self
                .bookmark_folders
                .iter()
                .filter(|(_, p)| matches(p))
                .map(|(u, _)| u.clone())
                .collect();
            if !urls_to_remove.is_empty() {
                self.bookmarks.retain(|b| !urls_to_remove.contains(&b.url));
                for u in urls_to_remove {
                    self.bookmark_folders.remove(&u);
                }
                changed = true;
            }
        } else {
            for p in self.bookmark_folders.values_mut() {
                if matches(p) {
                    p.clear();
                    changed = true;
                }
            }
            self.bookmark_folders.retain(|_, p| !p.is_empty());
        }
        if changed {
            self.save_bookmarks();
        }
        changed
    }

    pub fn list_bookmark_folders(&self) -> Vec<String> {
        let mut set: std::collections::BTreeSet<String> = self
            .explicit_folders
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect();
        for folder in self.bookmark_folders.values() {
            if !folder.is_empty() {
                set.insert(folder.clone());
            }
        }
        set.into_iter().collect()
    }

    /// Builds a deterministic hierarchical tree of folders and bookmarks.
    pub fn bookmark_tree(&self) -> BookmarkFolderNode {
        let mut root = BookmarkFolderNode::default();
        for folder in self.list_bookmark_folders() {
            ensure_tree_node(&mut root, &folder);
        }
        for bm in &self.bookmarks {
            let folder = self.bookmark_folder(&bm.url);
            if folder.is_empty() {
                root.bookmarks.push(bm.clone());
            } else {
                let node = ensure_tree_node(&mut root, folder);
                node.bookmarks.push(bm.clone());
            }
        }
        root
    }

    /// Exports all bookmarks and folders in standard Netscape Bookmark HTML format.
    pub fn export_bookmarks_netscape_html(&self) -> String {
        let tree = self.bookmark_tree();
        let mut out = String::from(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
             <!-- This is an automatically generated file.\n\
                  It will be read and overwritten.\n\
                  DO NOT EDIT! -->\n\
             <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
             <TITLE>Bookmarks</TITLE>\n\
             <H1>Bookmarks</H1>\n\
             <DL><p>\n",
        );
        write_netscape_node(&mut out, &tree, 1);
        out.push_str("</DL><p>\n");
        out
    }

    /// Safely imports bookmarks and folders from Netscape Bookmark HTML format.
    /// Rejects non-web schemes (`javascript:`, `data:`, `file:`) via `links::destination`.
    /// Returns the number of newly added bookmarks.
    pub fn import_bookmarks_netscape_html(&mut self, html: &str) -> usize {
        let mut stack: Vec<String> = Vec::new();
        let mut pending_folder: Option<String> = None;
        let mut added = 0usize;

        let mut pos = 0usize;
        while pos < html.len() && added < MAX_IMPORT_BOOKMARKS {
            let Some(rel_lt) = html[pos..].find('<') else {
                break;
            };
            let tag_start = pos + rel_lt;
            let Some(rel_gt) = html[tag_start..].find('>') else {
                break;
            };
            let tag_end = tag_start + rel_gt;
            let raw_tag = html[tag_start + 1..tag_end].trim();
            pos = tag_end + 1;

            let upper = raw_tag.to_ascii_uppercase();
            if upper.starts_with("DL") && !upper.starts_with("/DL") {
                if let Some(name) = pending_folder.take()
                    && stack.len() < MAX_IMPORT_DEPTH
                {
                    stack.push(name);
                    let path = stack.join("/");
                    if !path.is_empty() && !self.explicit_folders.contains(&path) {
                        self.explicit_folders.push(path);
                    }
                }
            } else if upper.starts_with("/DL") {
                stack.pop();
            } else if upper.starts_with("H3") {
                if let Some(close_rel) = find_closing_tag(&html[pos..], "h3") {
                    let title = unescape_html(&html[pos..pos + close_rel]);
                    let clean = normalize_folder_path(&title.replace('/', " "));
                    if !clean.is_empty() {
                        pending_folder = Some(clean);
                    }
                    if let Some(gt) = html[pos + close_rel..].find('>') {
                        pos = pos + close_rel + gt + 1;
                    }
                }
            } else if upper.starts_with("A ") || upper == "A" {
                if let Some(href_raw) = extract_attr(raw_tag, "href") {
                    let href = unescape_html(&href_raw);
                    if let Some(close_rel) = find_closing_tag(&html[pos..], "a") {
                        let title_raw = unescape_html(&html[pos..pos + close_rel]);
                        if let Some(gt) = html[pos + close_rel..].find('>') {
                            pos = pos + close_rel + gt + 1;
                        }
                        if let Some(valid_url) = super::links::destination(&href) {
                            let url_str = valid_url.to_string();
                            let folder_path = stack.join("/");
                            let title = if title_raw.trim().is_empty() {
                                url_str.clone()
                            } else {
                                title_raw.trim().to_owned()
                            };
                            let exists = self.bookmarks.iter().any(|b| b.url == url_str);
                            if !exists {
                                self.bookmarks.push(Bookmark {
                                    title,
                                    url: url_str.clone(),
                                });
                                if !folder_path.is_empty() {
                                    self.bookmark_folders.insert(url_str, folder_path);
                                }
                                added += 1;
                            }
                        }
                    }
                }
            }
        }

        if added > 0 || !self.explicit_folders.is_empty() {
            self.save_bookmarks();
        }
        added
    }
}

fn ensure_tree_node<'a>(
    root: &'a mut BookmarkFolderNode,
    path: &str,
) -> &'a mut BookmarkFolderNode {
    let mut cur = root;
    let mut acc = String::new();
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(seg);
        let idx = match cur.children.iter().position(|c| c.name == seg) {
            Some(i) => i,
            None => {
                cur.children.push(BookmarkFolderNode {
                    name: seg.to_owned(),
                    path: acc.clone(),
                    bookmarks: Vec::new(),
                    children: Vec::new(),
                });
                cur.children.len() - 1
            }
        };
        cur = &mut cur.children[idx];
    }
    cur
}

fn write_netscape_node(out: &mut String, node: &BookmarkFolderNode, depth: usize) {
    let indent = "    ".repeat(depth);
    for bm in &node.bookmarks {
        let _ = writeln!(
            out,
            "{indent}<DT><A HREF=\"{}\">{}</A>",
            escape_attr(&bm.url),
            escape_attr(&bm.title)
        );
    }
    let mut sorted: BTreeMap<&str, &BookmarkFolderNode> = BTreeMap::new();
    for child in &node.children {
        sorted.insert(child.name.as_str(), child);
    }
    for (_, child) in sorted {
        let _ = writeln!(out, "{indent}<DT><H3>{}</H3>", escape_attr(&child.name));
        let _ = writeln!(out, "{indent}<DL><p>");
        write_netscape_node(out, child, depth + 1);
        let _ = writeln!(out, "{indent}</DL><p>");
    }
}

fn find_closing_tag(slice: &str, tag: &str) -> Option<usize> {
    let needle = format!("</{tag}");
    let lower = slice.to_ascii_lowercase();
    lower.find(&needle)
}

fn extract_attr(raw_tag: &str, attr_name: &str) -> Option<String> {
    let lower = raw_tag.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let idx = lower.find(&needle)?;
    let rest = raw_tag[idx + needle.len()..].trim_start();
    if let Some(after) = rest.strip_prefix('"') {
        let end = after.find('"')?;
        Some(after[..end].to_owned())
    } else if let Some(after) = rest.strip_prefix('\'') {
        let end = after.find('\'')?;
        Some(after[..end].to_owned())
    } else {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        Some(rest[..end].to_owned())
    }
}

fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_html(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmark_folders_and_netscape_html_round_trip_filters_unsafe_urls() {
        let mut st = BrowserStorage::in_memory();
        st.bookmarks.clear();
        st.add_bookmark_in_folder("Rust Book", "https://doc.rust-lang.org/", "Dev/Rust");
        st.add_bookmark_in_folder("MDN", "https://developer.mozilla.org/", "Dev/Web");
        st.add_bookmark_in_folder("Root", "https://example.com/", "");
        st.create_bookmark_folder("Empty Folder");

        let html = st.export_bookmarks_netscape_html();
        assert!(html.contains("NETSCAPE-Bookmark-file-1"));
        assert!(html.contains("<H3>Dev</H3>"));
        assert!(html.contains("<H3>Rust</H3>"));
        assert!(html.contains("https://doc.rust-lang.org/"));

        let mut target = BrowserStorage::in_memory();
        target.bookmarks.clear();
        let injected = format!(
            "{html}\n<DT><A HREF=\"javascript:alert(1)\">Evil</A>\n"
        );
        let imported = target.import_bookmarks_netscape_html(&injected);
        assert_eq!(imported, 3);
        assert_eq!(target.bookmark_folder("https://doc.rust-lang.org/"), "Dev/Rust");
        assert_eq!(target.bookmark_folder("https://developer.mozilla.org/"), "Dev/Web");
        assert_eq!(target.bookmark_folder("https://example.com/"), "");
        assert!(!target.bookmarks.iter().any(|b| b.url.starts_with("javascript:")));

        assert!(target.rename_bookmark_folder("Dev", "Engineering"));
        assert_eq!(
            target.bookmark_folder("https://doc.rust-lang.org/"),
            "Engineering/Rust"
        );
        assert!(target.delete_bookmark_folder("Engineering/Web", true));
        assert!(!target.bookmarks.iter().any(|b| b.url == "https://developer.mozilla.org/"));
    }
}
