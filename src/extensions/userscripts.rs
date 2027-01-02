//! Userscripts (`*.user.js`) engine supporting Greasemonkey / Tampermonkey
//! `==UserScript==` metadata blocks, `@match`/`@include`/`@exclude`, `@run-at`,
//! `@noframes`, and isolated per-script `GM_*` APIs (`APP-22` / `P0-12`).

use super::manifest::{MatchPattern, RunAt, glob_match};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserscriptMeta {
    pub name: String,
    pub namespace: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub matches: Vec<MatchPattern>,
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
    pub exclude_matches: Vec<MatchPattern>,
    pub run_at: RunAt,
    pub grants: Vec<String>,
    pub noframes: bool,
    pub requires: Vec<String>,
    pub update_url: Option<String>,
    pub download_url: Option<String>,
}

impl UserscriptMeta {
    pub fn parse(source: &str) -> Result<Self, String> {
        let mut in_block = false;
        let mut found_end = false;
        let mut name = None;
        let mut namespace = String::from("default");
        let mut version = String::from("1.0");
        let mut description = String::new();
        let mut author = String::new();
        let mut matches = Vec::new();
        let mut includes = Vec::new();
        let mut excludes = Vec::new();
        let mut exclude_matches = Vec::new();
        let mut run_at = RunAt::DocumentEnd;
        let mut grants = Vec::new();
        let mut noframes = false;
        let mut requires = Vec::new();
        let mut update_url = None;
        let mut download_url = None;

        for line in source.lines() {
            let trimmed = line.trim();
            if trimmed == "// ==UserScript==" {
                in_block = true;
                continue;
            }
            if trimmed == "// ==/UserScript==" {
                found_end = true;
                break;
            }
            if !in_block {
                continue;
            }
            let Some(rest) = trimmed.strip_prefix("//") else {
                continue;
            };
            let rest = rest.trim();
            let Some(after_at) = rest.strip_prefix('@') else {
                continue;
            };
            let (key, val) = match after_at.split_once(char::is_whitespace) {
                Some((k, v)) => (k.trim(), v.trim()),
                None => (after_at.trim(), ""),
            };
            match key {
                "name" if !val.is_empty() => name = Some(val.to_owned()),
                "namespace" if !val.is_empty() => namespace = val.to_owned(),
                "version" if !val.is_empty() => version = val.to_owned(),
                "description" => description = val.to_owned(),
                "author" => author = val.to_owned(),
                "match" if !val.is_empty() => matches.push(MatchPattern::parse(val)?),
                "include" if !val.is_empty() => includes.push(val.to_owned()),
                "exclude" if !val.is_empty() => excludes.push(val.to_owned()),
                "exclude-match" if !val.is_empty() => {
                    exclude_matches.push(MatchPattern::parse(val)?)
                }
                "run-at" | "run_at" if !val.is_empty() => run_at = RunAt::parse(val)?,
                "grant" if !val.is_empty() => grants.push(val.to_owned()),
                "noframes" => noframes = true,
                "require" if !val.is_empty() => requires.push(val.to_owned()),
                "updateURL" | "update-url" if !val.is_empty() => update_url = Some(val.to_owned()),
                "downloadURL" | "download-url" if !val.is_empty() => {
                    download_url = Some(val.to_owned())
                }
                _ => {}
            }
        }

        if !in_block || !found_end {
            return Err(String::from("Missing // ==UserScript== ... // ==/UserScript== metadata block"));
        }
        let name = name.ok_or_else(|| String::from("Userscript missing @name"))?;
        Ok(Self {
            name,
            namespace,
            version,
            description,
            author,
            matches,
            includes,
            excludes,
            exclude_matches,
            run_at,
            grants,
            noframes,
            requires,
            update_url,
            download_url,
        })
    }

    /// Validates that `@updateURL` uses HTTPS without embedded credentials.
    pub fn validated_update_url(&self) -> Result<&str, String> {
        let Some(url) = self.update_url.as_deref() else {
            return Err(String::from("Userscript has no @updateURL"));
        };
        if !url.starts_with("https://") {
            return Err(String::from("Userscript @updateURL must use https://"));
        }
        let after_scheme = &url["https://".len()..];
        let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
        if authority.contains('@') {
            return Err(String::from("Userscript @updateURL must not contain credentials"));
        }
        Ok(url)
    }

    pub fn matches_url(&self, url: &str) -> bool {
        if self.exclude_matches.iter().any(|p| p.matches_url(url)) {
            return false;
        }
        if self.excludes.iter().any(|pat| glob_match(pat, url)) {
            return false;
        }
        self.matches.iter().any(|p| p.matches_url(url))
            || self.includes.iter().any(|pat| glob_match(pat, url))
    }

    pub fn has_grant(&self, grant: &str) -> bool {
        if self.grants.iter().any(|g| g == "none") && self.grants.len() == 1 {
            return false;
        }
        self.grants.iter().any(|g| g == grant)
    }

    pub fn storage_key(&self) -> String {
        let raw = format!("{}__{}", self.namespace, self.name);
        raw.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .take(80)
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct LoadedUserscript {
    pub id: String,
    pub meta: UserscriptMeta,
    pub source: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UserscriptManager {
    pub scripts: Vec<LoadedUserscript>,
    stores: BTreeMap<String, BTreeMap<String, String>>,
    storage_dir: Option<PathBuf>,
}

impl UserscriptManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads userscripts scoped to a profile directory (`<profile_dir>/userscripts/`).
    pub fn load_for_profile(profile_dir: &Path) -> Self {
        Self::load_from_dir(&profile_dir.join("userscripts"))
    }

    /// Checks a userscript's HTTPS `@updateURL` over the real `HttpClient`,
    /// returning `Ok(Some(new_version))` when a newer metadata block is served.
    pub fn check_remote_update(
        meta: &UserscriptMeta,
        http: &ferrum_net::HttpClient,
    ) -> Result<Option<String>, String> {
        let raw_url = meta.validated_update_url()?;
        let url = ferrum_net::Url::parse(raw_url)
            .map_err(|e| format!("Invalid @updateURL: {e}"))?;
        let resp = http.fetch_url(&url)?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("@updateURL returned HTTP {}", resp.status));
        }
        let remote = UserscriptMeta::parse(&resp.text())?;
        if remote.version != meta.version {
            Ok(Some(remote.version))
        } else {
            Ok(None)
        }
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        let mut mgr = Self {
            scripts: Vec::new(),
            stores: BTreeMap::new(),
            storage_dir: Some(dir.to_path_buf()),
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return mgr;
        };
        let disabled: std::collections::HashSet<String> = fs::read_to_string(dir.join("disabled.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !fname.ends_with(".user.js") {
                continue;
            }
            let Ok(src) = fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(meta) = UserscriptMeta::parse(&src) {
                let id = meta.storage_key();
                let enabled = !disabled.contains(&id);
                mgr.load_script_store(&id);
                mgr.scripts.push(LoadedUserscript {
                    id,
                    meta,
                    source: src,
                    enabled,
                });
            }
        }
        mgr.scripts.sort_by(|a, b| a.id.cmp(&b.id));
        mgr
    }

    pub fn register_source(&mut self, source: &str) -> Result<String, String> {
        let meta = UserscriptMeta::parse(source)?;
        let id = meta.storage_key();
        if let Some(existing) = self.scripts.iter_mut().find(|s| s.id == id) {
            existing.meta = meta;
            existing.source = source.to_owned();
            existing.enabled = true;
        } else {
            self.scripts.push(LoadedUserscript {
                id: id.clone(),
                meta,
                source: source.to_owned(),
                enabled: true,
            });
        }
        Ok(id)
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let Some(script) = self.scripts.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        script.enabled = enabled;
        if let Some(dir) = &self.storage_dir {
            let _ = fs::create_dir_all(dir);
            let disabled_lines: Vec<&str> = self
                .scripts
                .iter()
                .filter(|s| !s.enabled)
                .map(|s| s.id.as_str())
                .collect();
            let tmp = dir.join("disabled.txt.tmp");
            let final_path = dir.join("disabled.txt");
            if fs::write(&tmp, disabled_lines.join("\n")).is_ok() {
                let _ = fs::rename(&tmp, &final_path);
            }
        }
        true
    }

    pub fn gm_get_value(&self, script_id: &str, key: &str) -> Option<&str> {
        self.stores.get(script_id).and_then(|m| m.get(key).map(String::as_str))
    }

    pub fn gm_set_value(&mut self, script_id: &str, key: &str, value: &str) {
        self.stores
            .entry(script_id.to_owned())
            .or_default()
            .insert(key.to_owned(), value.to_owned());
        self.persist_script_store(script_id);
    }

    pub fn gm_delete_value(&mut self, script_id: &str, key: &str) -> bool {
        let removed = self
            .stores
            .get_mut(script_id)
            .is_some_and(|m| m.remove(key).is_some());
        if removed {
            self.persist_script_store(script_id);
        }
        removed
    }

    pub fn gm_list_values(&self, script_id: &str) -> Vec<String> {
        self.stores
            .get(script_id)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns wrapped isolated JavaScript payloads matching `(url, run_at, is_subframe)`.
    pub fn collect_for_url(&self, url: &str, run_at: RunAt, is_subframe: bool) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for s in &self.scripts {
            if !s.enabled || s.meta.run_at != run_at {
                continue;
            }
            if is_subframe && s.meta.noframes {
                continue;
            }
            if !s.meta.matches_url(url) {
                continue;
            }
            let wrapped = wrap_userscript(s, self.stores.get(&s.id));
            out.push((s.id.clone(), wrapped));
        }
        out
    }

    fn load_script_store(&mut self, script_id: &str) {
        let Some(dir) = &self.storage_dir else {
            return;
        };
        let path = dir.join(format!("{script_id}.gm.tsv"));
        let Ok(content) = fs::read_to_string(path) else {
            return;
        };
        let mut map = BTreeMap::new();
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('\t') {
                map.insert(unescape_tsv(k), unescape_tsv(v));
            }
        }
        self.stores.insert(script_id.to_owned(), map);
    }

    fn persist_script_store(&self, script_id: &str) {
        let Some(dir) = &self.storage_dir else {
            return;
        };
        let _ = fs::create_dir_all(dir);
        let path = dir.join(format!("{script_id}.gm.tsv"));
        let tmp = dir.join(format!("{script_id}.gm.tsv.tmp"));
        let mut out = String::new();
        if let Some(map) = self.stores.get(script_id) {
            for (k, v) in map {
                out.push_str(&escape_tsv(k));
                out.push('\t');
                out.push_str(&escape_tsv(v));
                out.push('\n');
            }
        }
        if fs::write(&tmp, out).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn wrap_userscript(script: &LoadedUserscript, store: Option<&BTreeMap<String, String>>) -> String {
    let m = &script.meta;
    if m.grants.len() == 1 && m.grants[0] == "none" {
        return format!("(function() {{\n'use strict';\n{}\n}})();", script.source);
    }
    let mut prelude = String::from("(function() {\n'use strict';\n");
    if m.has_grant("GM_info") || m.has_grant("GM.info") {
        prelude.push_str(&format!(
            "const GM_info = {{ script: {{ name: {}, namespace: {}, version: {} }} }};\n",
            js_quote(&m.name),
            js_quote(&m.namespace),
            js_quote(&m.version),
        ));
    }
    let wants_store = m.has_grant("GM_getValue")
        || m.has_grant("GM_setValue")
        || m.has_grant("GM_deleteValue")
        || m.has_grant("GM_listValues")
        || m.has_grant("GM.getValue")
        || m.has_grant("GM.setValue");
    if wants_store {
        prelude.push_str("const __gmStore = Object.create(null);\n");
        if let Some(map) = store {
            for (k, v) in map {
                prelude.push_str(&format!(
                    "__gmStore[{}] = {};\n",
                    js_quote(k),
                    js_quote(v)
                ));
            }
        }
        if m.has_grant("GM_getValue") {
            prelude.push_str(
                "function GM_getValue(k, d) { return Object.prototype.hasOwnProperty.call(__gmStore, k) ? __gmStore[k] : d; }\n",
            );
        }
        if m.has_grant("GM_setValue") {
            prelude.push_str("function GM_setValue(k, v) { __gmStore[String(k)] = String(v); }\n");
        }
        if m.has_grant("GM_deleteValue") {
            prelude.push_str("function GM_deleteValue(k) { delete __gmStore[String(k)]; }\n");
        }
        if m.has_grant("GM_listValues") {
            prelude.push_str("function GM_listValues() { return Object.keys(__gmStore); }\n");
        }
        if m.has_grant("GM.getValue") || m.has_grant("GM.setValue") {
            prelude.push_str(
                "const GM = { getValue: (k, d) => Promise.resolve(Object.prototype.hasOwnProperty.call(__gmStore, k) ? __gmStore[k] : d), setValue: (k, v) => { __gmStore[String(k)] = String(v); return Promise.resolve(); } };\n",
            );
        }
    }
    if m.has_grant("GM_addStyle") {
        prelude.push_str(
            "function GM_addStyle(css) { const s = document.createElement('style'); s.textContent = String(css); (document.head || document.documentElement).appendChild(s); return s; }\n",
        );
    }
    prelude.push_str(&script.source);
    prelude.push_str("\n})();");
    prelude
}

fn js_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn escape_tsv(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}
