//! Multi-profile directory isolation (`browser_data/profiles/<id>/`), profile
//! registry persistence, and CLI launch options (`--profile`, `--incognito`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_PROFILE_ID: &str = "default";
const DATA_DIR: &str = "browser_data";
const PROFILES_DIR: &str = "profiles";
const PROFILES_REGISTRY: &str = "profiles.tsv";

const PROFILE_PALETTE: [[u8; 4]; 6] = [
    [222, 16, 62, 255],
    [37, 99, 235, 255],
    [22, 128, 87, 255],
    [147, 51, 234, 255],
    [217, 119, 6, 255],
    [8, 145, 178, 255],
];

/// Validated filesystem-safe profile identifier (`[a-z0-9_-]{1,48}`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProfileId(String);

impl ProfileId {
    pub fn default_profile() -> Self {
        Self(String::from(DEFAULT_PROFILE_ID))
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.is_empty() || trimmed.len() > 48 {
            return Err(String::from("Profile id must be 1..=48 characters"));
        }
        if !trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return Err(String::from(
                "Profile id may contain only ASCII letters, digits, '-' and '_'",
            ));
        }
        let upper = trimmed.to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return Err(format!("Reserved profile id: {trimmed}"));
        }
        Ok(Self(trimmed))
    }

    /// Derives a safe `ProfileId` slug from a user-visible profile display name.
    pub fn slugify(display_name: &str) -> Result<Self, String> {
        let mut slug = String::new();
        for ch in display_name.chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
            } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !slug.ends_with('-') && !slug.is_empty() {
                slug.push('-');
            }
            if slug.len() >= 48 {
                break;
            }
        }
        let trimmed = slug.trim_matches('-');
        if trimmed.is_empty() {
            Self::parse("profile")
        } else {
            Self::parse(trimmed)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_PROFILE_ID
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInfo {
    pub id: ProfileId,
    pub display_name: String,
    pub color: [u8; 4],
    pub is_default: bool,
}

/// Manages isolated user profiles under `<root>/profiles/<id>/`.
#[derive(Debug, Clone)]
pub struct ProfileManager {
    root: PathBuf,
    profiles: Vec<ProfileInfo>,
}

impl Default for ProfileManager {
    fn default() -> Self {
        Self::load(PathBuf::from(DATA_DIR))
    }
}

impl ProfileManager {
    pub fn load(root: PathBuf) -> Self {
        let mut profiles = Vec::new();
        let reg_path = root.join(PROFILES_REGISTRY);
        if let Ok(raw) = fs::read_to_string(&reg_path) {
            for line in raw.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() >= 2
                    && let Ok(id) = ProfileId::parse(parts[0])
                {
                    let name = parts[1].trim();
                    let color = parts
                        .get(2)
                        .and_then(|c| parse_rgb(c))
                        .unwrap_or(PROFILE_PALETTE[profiles.len() % PROFILE_PALETTE.len()]);
                    if !profiles.iter().any(|p: &ProfileInfo| p.id == id) {
                        profiles.push(ProfileInfo {
                            is_default: id.is_default(),
                            id,
                            display_name: if name.is_empty() {
                                String::from("Profile")
                            } else {
                                name.to_owned()
                            },
                            color,
                        });
                    }
                }
            }
        }
        if !profiles.iter().any(|p| p.id.is_default()) {
            profiles.insert(
                0,
                ProfileInfo {
                    id: ProfileId::default_profile(),
                    display_name: String::from("Default"),
                    color: PROFILE_PALETTE[0],
                    is_default: true,
                },
            );
        }
        Self { root, profiles }
    }

    pub fn in_memory() -> Self {
        Self {
            root: std::env::temp_dir().join("ferrum-in-memory-profiles"),
            profiles: vec![ProfileInfo {
                id: ProfileId::default_profile(),
                display_name: String::from("Default"),
                color: PROFILE_PALETTE[0],
                is_default: true,
            }],
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self) -> &[ProfileInfo] {
        &self.profiles
    }

    pub fn get(&self, id: &ProfileId) -> Option<&ProfileInfo> {
        self.profiles.iter().find(|p| &p.id == id)
    }

    /// Resolves a CLI `--profile` value matching either an exact ID or display name.
    pub fn resolve(&self, name_or_id: &str) -> Result<ProfileInfo, String> {
        let trimmed = name_or_id.trim();
        if let Some(p) = self
            .profiles
            .iter()
            .find(|p| p.id.as_str().eq_ignore_ascii_case(trimmed) || p.display_name.eq_ignore_ascii_case(trimmed))
        {
            return Ok(p.clone());
        }
        let id = ProfileId::parse(trimmed).or_else(|_| ProfileId::slugify(trimmed))?;
        Ok(ProfileInfo {
            is_default: id.is_default(),
            display_name: trimmed.to_owned(),
            color: PROFILE_PALETTE[self.profiles.len() % PROFILE_PALETTE.len()],
            id,
        })
    }

    /// Returns the isolated storage directory for `id`.
    /// For `"default"`, reuses legacy `<root>/` if it already holds `settings.tsv`
    /// and `<root>/profiles/default/` has not been created yet.
    pub fn profile_dir(&self, id: &ProfileId) -> PathBuf {
        let scoped = self.root.join(PROFILES_DIR).join(id.as_str());
        if id.is_default() && !scoped.exists() && self.root.join("settings.tsv").exists() {
            return self.root.clone();
        }
        scoped
    }

    pub fn create_profile(&mut self, display_name: &str) -> Result<ProfileInfo, String> {
        let clean = display_name.trim().replace(['\t', '\r', '\n'], " ");
        if clean.is_empty() {
            return Err(String::from("Profile name cannot be empty"));
        }
        let base_id = ProfileId::slugify(&clean)?;
        let mut candidate = base_id.clone();
        let mut suffix = 2u32;
        while self.profiles.iter().any(|p| p.id == candidate) {
            let raw = format!("{}-{suffix}", base_id.as_str());
            candidate = ProfileId::parse(&raw[..raw.len().min(48)])?;
            suffix += 1;
        }
        let color = PROFILE_PALETTE[self.profiles.len() % PROFILE_PALETTE.len()];
        let info = ProfileInfo {
            id: candidate.clone(),
            display_name: clean,
            color,
            is_default: false,
        };
        let dir = self.profile_dir(&candidate);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        self.profiles.push(info.clone());
        self.save()?;
        Ok(info)
    }

    pub fn ensure_profile(&mut self, name_or_id: &str) -> Result<ProfileInfo, String> {
        let resolved = self.resolve(name_or_id)?;
        if !self.profiles.iter().any(|p| p.id == resolved.id) {
            let dir = self.profile_dir(&resolved.id);
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            self.profiles.push(resolved.clone());
            let _ = self.save();
        }
        Ok(resolved)
    }

    pub fn delete_profile(&mut self, id: &ProfileId) -> Result<(), String> {
        if id.is_default() {
            return Err(String::from("Cannot delete the default profile"));
        }
        let Some(pos) = self.profiles.iter().position(|p| &p.id == id) else {
            return Err(format!("Profile not found: {}", id.as_str()));
        };
        self.profiles.remove(pos);
        self.save()?;
        Ok(())
    }

    pub fn save(&self) -> Result<(), String> {
        fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let mut out = String::new();
        for p in &self.profiles {
            let name = p.display_name.replace(['\t', '\r', '\n'], " ");
            out.push_str(&format!(
                "{}\t{}\t{},{},{}\n",
                p.id.as_str(),
                name,
                p.color[0],
                p.color[1],
                p.color[2]
            ));
        }
        let path = self.root.join(PROFILES_REGISTRY);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = self
            .root
            .join(format!(".profiles.{}.{unique}.tmp", std::process::id()));
        let mut file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
        let res = file
            .write_all(out.as_bytes())
            .and_then(|_| file.flush());
        drop(file);
        res.and_then(|_| fs::rename(&tmp, &path))
            .map_err(|e| {
                let _ = fs::remove_file(&tmp);
                e.to_string()
            })
    }
}

fn parse_rgb(raw: &str) -> Option<[u8; 4]> {
    let mut parts = raw.trim().split(',');
    let r = parts.next()?.parse::<u8>().ok()?;
    let g = parts.next()?.parse::<u8>().ok()?;
    let b = parts.next()?.parse::<u8>().ok()?;
    Some([r, g, b, 255])
}

/// Parsed CLI launch flags for Ferrum Browser.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub url: Option<String>,
    pub profile: Option<String>,
    pub incognito: bool,
    /// Opt-in loopback-only CDP/RDP debug port (`--remote-debugging-port=<port>`).
    pub remote_debugging_port: Option<u16>,
}

impl LaunchOptions {
    pub fn parse<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut opts = Self::default();
        let mut iter = args.into_iter().map(Into::into);
        while let Some(arg) = iter.next() {
            if arg == "--incognito" || arg == "--private" {
                opts.incognito = true;
            } else if arg == "--profile" {
                if let Some(val) = iter.next() {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        opts.profile = Some(trimmed.to_owned());
                    }
                }
            } else if let Some(val) = arg.strip_prefix("--profile=") {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    opts.profile = Some(trimmed.to_owned());
                }
            } else if arg == "--remote-debugging-port" {
                if let Some(val) = iter.next()
                    && let Ok(port) = val.trim().parse::<u16>()
                {
                    opts.remote_debugging_port = Some(port);
                }
            } else if let Some(val) = arg.strip_prefix("--remote-debugging-port=") {
                if let Ok(port) = val.trim().parse::<u16>() {
                    opts.remote_debugging_port = Some(port);
                }
            } else if !arg.starts_with("--") && opts.url.is_none() && !arg.trim().is_empty() {
                opts.url = Some(arg);
            }
        }
        opts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_id_validation_and_cli_parsing() {
        assert!(ProfileId::parse("work").is_ok());
        assert!(ProfileId::parse("dev_2026-main").is_ok());
        assert!(ProfileId::parse("../escape").is_err());
        assert!(ProfileId::parse("a/b").is_err());
        assert!(ProfileId::parse("CON").is_err());
        assert!(ProfileId::parse("").is_err());
        assert_eq!(ProfileId::slugify("My Work Profile!").unwrap().as_str(), "my-work-profile");

        let opts = LaunchOptions::parse(["--profile", "work", "--incognito", "https://example.com/"]);
        assert_eq!(opts.profile.as_deref(), Some("work"));
        assert!(opts.incognito);
        assert_eq!(opts.url.as_deref(), Some("https://example.com/"));

        let opts2 = LaunchOptions::parse(["--profile=personal", "--private"]);
        assert_eq!(opts2.profile.as_deref(), Some("personal"));
        assert!(opts2.incognito);
        assert!(opts2.url.is_none());
    }

    #[test]
    fn profile_manager_isolates_directories_and_persists_registry() {
        let root = std::env::temp_dir().join(format!(
            "ferrum-profile-mgr-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut mgr = ProfileManager::load(root.clone());
        let work = mgr.create_profile("Work").unwrap();
        let personal = mgr.create_profile("Personal").unwrap();
        assert_ne!(mgr.profile_dir(&work.id), mgr.profile_dir(&personal.id));
        assert!(mgr.delete_profile(&ProfileId::default_profile()).is_err());

        let reloaded = ProfileManager::load(root.clone());
        assert_eq!(reloaded.list().len(), 3);
        assert!(reloaded.get(&work.id).is_some());
        assert!(reloaded.get(&personal.id).is_some());
        let _ = fs::remove_dir_all(root);
    }
}
