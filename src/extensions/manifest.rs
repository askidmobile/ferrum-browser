//! WebExtensions Manifest V3 (`manifest_version: 3`) parser, validator,
//! and Chrome-specification URL `MatchPattern` matcher (`APP-21` / `P0-12`).

use super::{JsonVal, parse_json_object};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum RunAt {
    DocumentStart,
    #[default]
    DocumentEnd,
    DocumentIdle,
}

impl RunAt {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "document_start" | "document-start" => Ok(Self::DocumentStart),
            "document_end" | "document-end" => Ok(Self::DocumentEnd),
            "document_idle" | "document-idle" => Ok(Self::DocumentIdle),
            other => Err(format!("Unknown run_at value '{other}'")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DocumentStart => "document_start",
            Self::DocumentEnd => "document_end",
            Self::DocumentIdle => "document_idle",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionPermission {
    Storage,
    Tabs,
    ActiveTab,
    Scripting,
    Alarms,
    ContextMenus,
    Notifications,
    Cookies,
    WebRequest,
    UnlimitedStorage,
    Other(String),
}

impl ExtensionPermission {
    pub fn parse(s: &str) -> Self {
        match s {
            "storage" => Self::Storage,
            "tabs" => Self::Tabs,
            "activeTab" => Self::ActiveTab,
            "scripting" => Self::Scripting,
            "alarms" => Self::Alarms,
            "contextMenus" => Self::ContextMenus,
            "notifications" => Self::Notifications,
            "cookies" => Self::Cookies,
            "webRequest" => Self::WebRequest,
            "unlimitedStorage" => Self::UnlimitedStorage,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Storage => "storage",
            Self::Tabs => "tabs",
            Self::ActiveTab => "activeTab",
            Self::Scripting => "scripting",
            Self::Alarms => "alarms",
            Self::ContextMenus => "contextMenus",
            Self::Notifications => "notifications",
            Self::Cookies => "cookies",
            Self::WebRequest => "webRequest",
            Self::UnlimitedStorage => "unlimitedStorage",
            Self::Other(s) => s.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchScheme {
    Http,
    Https,
    HttpOrHttps,
    File,
    AllUrls,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchHost {
    Any,
    Exact(String),
    SubdomainWildcard(String), // stores "example.com" for "*.example.com"
}

/// Chrome WebExtension Match Pattern (`<all_urls>` or `scheme://host/path`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchPattern {
    pub raw: String,
    pub scheme: MatchScheme,
    pub host: MatchHost,
    pub path_pattern: String,
}

impl MatchPattern {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s == "<all_urls>" {
            return Ok(Self {
                raw: s.to_owned(),
                scheme: MatchScheme::AllUrls,
                host: MatchHost::Any,
                path_pattern: String::from("*"),
            });
        }
        let (scheme_str, rest) = s
            .split_once("://")
            .ok_or_else(|| format!("Invalid match pattern '{s}': missing '://'"))?;
        let scheme = match scheme_str {
            "http" => MatchScheme::Http,
            "https" => MatchScheme::Https,
            "*" => MatchScheme::HttpOrHttps,
            "file" => MatchScheme::File,
            other => return Err(format!("Unsupported match pattern scheme '{other}'")),
        };
        let (host_str, path_str) = match rest.split_once('/') {
            Some((h, p)) => (h, format!("/{p}")),
            None => return Err(format!("Invalid match pattern '{s}': missing path '/'")),
        };
        let host = if scheme == MatchScheme::File {
            MatchHost::Any
        } else if host_str == "*" {
            MatchHost::Any
        } else if let Some(suffix) = host_str.strip_prefix("*.") {
            if suffix.is_empty() || suffix.contains('*') {
                return Err(format!("Invalid wildcard host in pattern '{s}'"));
            }
            MatchHost::SubdomainWildcard(suffix.to_ascii_lowercase())
        } else if host_str.is_empty() || host_str.contains('*') {
            return Err(format!("Invalid host in pattern '{s}'"));
        } else {
            MatchHost::Exact(host_str.to_ascii_lowercase())
        };
        Ok(Self {
            raw: s.to_owned(),
            scheme,
            host,
            path_pattern: path_str,
        })
    }

    /// Checks whether a URL string matches this pattern (never matches `about:`/`chrome:`/`javascript:`).
    pub fn matches_url(&self, url: &str) -> bool {
        let Some((scheme_raw, after)) = url.split_once("://") else {
            return false;
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        let scheme_ok = match self.scheme {
            MatchScheme::AllUrls => matches!(scheme.as_str(), "http" | "https" | "file"),
            MatchScheme::HttpOrHttps => matches!(scheme.as_str(), "http" | "https"),
            MatchScheme::Http => scheme == "http",
            MatchScheme::Https => scheme == "https",
            MatchScheme::File => scheme == "file",
        };
        if !scheme_ok {
            return false;
        }
        let (host_port, path_and_query) = match after.split_once('/') {
            Some((h, p)) => (h, format!("/{p}")),
            None => (after, String::from("/")),
        };
        let host_clean = host_port
            .split_once('#')
            .map(|(h, _)| h)
            .unwrap_or(host_port)
            .split_once(':')
            .map(|(h, _)| h)
            .unwrap_or(host_port)
            .to_ascii_lowercase();
        let path_only = path_and_query
            .split_once('#')
            .map(|(p, _)| p)
            .unwrap_or(&path_and_query);

        let host_ok = match &self.host {
            MatchHost::Any => true,
            MatchHost::Exact(h) => host_clean == *h,
            MatchHost::SubdomainWildcard(suffix) => {
                host_clean == *suffix || host_clean.ends_with(&format!(".{suffix}"))
            }
        };
        if !host_ok {
            return false;
        }
        glob_match(&self.path_pattern, path_only)
    }
}

/// Simple iterative `*`-wildcard matcher safe against catastrophic backtracking.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentScriptEntry {
    pub matches: Vec<MatchPattern>,
    pub exclude_matches: Vec<MatchPattern>,
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub run_at: RunAt,
    pub all_frames: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionManifest {
    pub manifest_version: u32,
    pub name: String,
    pub version: String,
    pub description: String,
    pub permissions: Vec<ExtensionPermission>,
    pub host_permissions: Vec<MatchPattern>,
    pub content_scripts: Vec<ContentScriptEntry>,
    pub background_service_worker: Option<String>,
    pub action_default_title: Option<String>,
    pub action_default_popup: Option<String>,
    pub web_accessible_resources: Vec<String>,
}

impl ExtensionManifest {
    pub fn parse(json: &str) -> Result<Self, String> {
        let obj = parse_json_object(json)?;
        let mv = obj
            .get("manifest_version")
            .and_then(JsonVal::as_u64)
            .ok_or_else(|| String::from("manifest.json missing numeric 'manifest_version'"))?
            as u32;
        if mv != 3 {
            return Err(format!(
                "Only Manifest V3 is supported (got manifest_version={mv})"
            ));
        }
        let name = obj
            .get("name")
            .and_then(JsonVal::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| String::from("manifest.json missing non-empty 'name'"))?
            .to_owned();
        let version = obj
            .get("version")
            .and_then(JsonVal::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| String::from("manifest.json missing non-empty 'version'"))?
            .to_owned();
        let description = obj
            .get("description")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();

        let permissions = read_string_array(&obj, "permissions")
            .into_iter()
            .map(|s| ExtensionPermission::parse(&s))
            .collect();

        let mut host_permissions = Vec::new();
        for p in read_string_array(&obj, "host_permissions") {
            host_permissions.push(MatchPattern::parse(&p)?);
        }

        let mut content_scripts = Vec::new();
        if let Some(JsonVal::Array(arr)) = obj.get("content_scripts") {
            for item in arr {
                let JsonVal::Object(cs) = item else {
                    return Err(String::from("content_scripts entry must be an object"));
                };
                let mut matches = Vec::new();
                for m in read_string_array(cs, "matches") {
                    matches.push(MatchPattern::parse(&m)?);
                }
                if matches.is_empty() {
                    return Err(String::from("content_scripts entry requires non-empty 'matches'"));
                }
                let mut exclude_matches = Vec::new();
                for m in read_string_array(cs, "exclude_matches") {
                    exclude_matches.push(MatchPattern::parse(&m)?);
                }
                let js = read_string_array(cs, "js");
                for p in &js {
                    validate_rel_path(p)?;
                }
                let css = read_string_array(cs, "css");
                for p in &css {
                    validate_rel_path(p)?;
                }
                let run_at = match cs.get("run_at").and_then(JsonVal::as_str) {
                    Some(s) => RunAt::parse(s)?,
                    None => RunAt::DocumentIdle,
                };
                let all_frames = cs.get("all_frames").and_then(JsonVal::as_bool).unwrap_or(false);
                content_scripts.push(ContentScriptEntry {
                    matches,
                    exclude_matches,
                    js,
                    css,
                    run_at,
                    all_frames,
                });
            }
        }

        let background_service_worker = match obj.get("background") {
            Some(JsonVal::Object(bg)) => match bg.get("service_worker").and_then(JsonVal::as_str) {
                Some(sw) => {
                    validate_rel_path(sw)?;
                    Some(sw.to_owned())
                }
                None => None,
            },
            _ => None,
        };

        let (action_default_title, action_default_popup) = match obj.get("action") {
            Some(JsonVal::Object(act)) => {
                let title = act.get("default_title").and_then(JsonVal::as_str).map(str::to_owned);
                let popup = match act.get("default_popup").and_then(JsonVal::as_str) {
                    Some(p) => {
                        validate_rel_path(p)?;
                        Some(p.to_owned())
                    }
                    None => None,
                };
                (title, popup)
            }
            _ => (None, None),
        };

        let mut web_accessible_resources = Vec::new();
        if let Some(JsonVal::Array(arr)) = obj.get("web_accessible_resources") {
            for item in arr {
                if let JsonVal::Object(entry) = item {
                    for res in read_string_array(entry, "resources") {
                        web_accessible_resources.push(res);
                    }
                }
            }
        }

        Ok(Self {
            manifest_version: mv,
            name,
            version,
            description,
            permissions,
            host_permissions,
            content_scripts,
            background_service_worker,
            action_default_title,
            action_default_popup,
            web_accessible_resources,
        })
    }

    pub fn has_permission(&self, perm: &ExtensionPermission) -> bool {
        self.permissions.contains(perm)
    }
}

/// Rejects absolute paths, drive prefixes, backslashes, and `..` traversal.
pub fn validate_rel_path(rel: &str) -> Result<(), String> {
    let trimmed = rel.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains(':')
        || trimmed.contains('\0')
    {
        return Err(format!("Unsafe extension resource path '{rel}'"));
    }
    for comp in trimmed.split(['/', '\\']) {
        if comp == ".." {
            return Err(format!("Path traversal blocked in extension path '{rel}'"));
        }
    }
    Ok(())
}

fn read_string_array(obj: &BTreeMap<String, JsonVal>, key: &str) -> Vec<String> {
    match obj.get(key) {
        Some(JsonVal::Array(arr)) => arr
            .iter()
            .filter_map(JsonVal::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}
