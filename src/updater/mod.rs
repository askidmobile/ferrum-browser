//! Signed update manifest verification, SemVer 2.0 comparison, release channel
//! management, and atomic package staging (`APP-14`).
//!
//! Supports both NIST P-256 ECDSA-SHA256 (`ferrum_js::p256_verify`) and RFC 8032
//! Ed25519 (`ed25519_verify`, reusing `ferrum_net::Sha2::Sha512`) — zero external crates.

pub mod ed25519;
pub use ed25519::ed25519_verify;

use ferrum_net::{Sha2, base64};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignatureAlg {
    #[default]
    EcdsaP256,
    Ed25519,
}

impl SignatureAlg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EcdsaP256 => "ecdsa-p256",
            Self::Ed25519 => "ed25519",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ecdsa-p256" | "p256" => Ok(Self::EcdsaP256),
            "ed25519" => Ok(Self::Ed25519),
            other => Err(format!("Unsupported signature algorithm '{other}'")),
        }
    }
}

/// Release track for Ferrum Browser builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Beta,
    Nightly,
}

impl ReleaseChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Nightly => "nightly",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" | "release" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            "nightly" | "canary" => Some(Self::Nightly),
            _ => None,
        }
    }
}

/// SemVer 2.0 version (`major.minor.patch[-prerelease]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub prerelease: Option<String>,
}

impl SemVer {
    pub const fn stable(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
            prerelease: None,
        }
    }

    pub fn current_app() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Self::stable(0, 3, 0))
    }

    pub fn parse(input: &str) -> Result<Self, String> {
        let s = input.trim().strip_prefix('v').unwrap_or(input.trim());
        let without_build = s.split('+').next().unwrap_or(s);
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) => {
                if p.is_empty() {
                    return Err(format!("Empty prerelease in version '{input}'"));
                }
                (c, Some(p.to_owned()))
            }
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts
            .next()
            .ok_or_else(|| format!("Invalid version '{input}'"))?
            .parse::<u32>()
            .map_err(|_| format!("Invalid major version in '{input}'"))?;
        let minor = parts
            .next()
            .ok_or_else(|| format!("Invalid version '{input}'"))?
            .parse::<u32>()
            .map_err(|_| format!("Invalid minor version in '{input}'"))?;
        let patch = parts
            .next()
            .ok_or_else(|| format!("Invalid version '{input}'"))?
            .parse::<u32>()
            .map_err(|_| format!("Invalid patch version in '{input}'"))?;
        if parts.next().is_some() {
            return Err(format!("Too many numeric components in version '{input}'"));
        }
        Ok(Self {
            major,
            minor,
            patch,
            prerelease: pre,
        })
    }

    pub fn to_version_string(&self) -> String {
        match &self.prerelease {
            Some(p) => format!("{}.{}.{}-{p}", self.major, self.minor, self.patch),
            None => format!("{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let base = (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if base != std::cmp::Ordering::Equal {
            return base;
        }
        match (&self.prerelease, &other.prerelease) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => {
                let mut ia = a.split('.');
                let mut ib = b.split('.');
                loop {
                    match (ia.next(), ib.next()) {
                        (None, None) => return std::cmp::Ordering::Equal,
                        (None, Some(_)) => return std::cmp::Ordering::Less,
                        (Some(_), None) => return std::cmp::Ordering::Greater,
                        (Some(pa), Some(pb)) => {
                            let na = pa.parse::<u64>().ok();
                            let nb = pb.parse::<u64>().ok();
                            let ord = match (na, nb) {
                                (Some(x), Some(y)) => x.cmp(&y),
                                (Some(_), None) => std::cmp::Ordering::Less,
                                (None, Some(_)) => std::cmp::Ordering::Greater,
                                (None, None) => pa.cmp(pb),
                            };
                            if ord != std::cmp::Ordering::Equal {
                                return ord;
                            }
                        }
                    }
                }
            }
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateManifest {
    pub channel: ReleaseChannel,
    pub version: SemVer,
    pub url: String,
    pub sha256_hex: String,
    pub size_bytes: u64,
    pub notes: String,
    pub signature_alg: SignatureAlg,
    pub signature_b64: String,
    pub min_current_version: Option<SemVer>,
}

impl UpdateManifest {
    /// Canonical domain-separated message signed by the release authority.
    pub fn canonical_signing_payload(&self) -> Vec<u8> {
        format!(
            "ferrum-update-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.channel.as_str(),
            self.version.to_version_string(),
            self.url,
            self.sha256_hex.to_ascii_lowercase(),
            self.size_bytes,
            self.min_current_version
                .as_ref()
                .map(SemVer::to_version_string)
                .unwrap_or_default(),
            self.signature_alg.as_str()
        )
        .into_bytes()
    }

    pub fn parse_json(json: &str) -> Result<Self, String> {
        let obj = crate::extensions::parse_json_object(json)?;
        let ch_str = obj
            .get("channel")
            .and_then(|v| v.as_str())
            .ok_or_else(|| String::from("Update manifest missing 'channel'"))?;
        let channel = ReleaseChannel::parse(ch_str)
            .ok_or_else(|| format!("Unknown release channel '{ch_str}'"))?;
        let ver_str = obj
            .get("version")
            .and_then(|v| v.as_str())
            .ok_or_else(|| String::from("Update manifest missing 'version'"))?;
        let version = SemVer::parse(ver_str)?;
        let url = obj
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| String::from("Update manifest missing 'url'"))?
            .to_owned();
        if !url.starts_with("https://") {
            return Err(String::from("Update download URL must use https://"));
        }
        let sha256_hex = obj
            .get("sha256")
            .and_then(|v| v.as_str())
            .ok_or_else(|| String::from("Update manifest missing 'sha256'"))?
            .trim()
            .to_ascii_lowercase();
        if sha256_hex.len() != 64 || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(String::from("Update manifest 'sha256' must be 64 hex chars"));
        }
        let size_bytes = obj
            .get("size_bytes")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| String::from("Update manifest missing numeric 'size_bytes'"))?;
        if size_bytes == 0 || size_bytes > 2 * 1024 * 1024 * 1024 {
            return Err(String::from("Update manifest 'size_bytes' out of safe bounds"));
        }
        let notes = obj
            .get("notes")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(4096)
            .collect();
        let signature_alg = match obj.get("signature_alg").and_then(|v| v.as_str()) {
            Some(s) if !s.trim().is_empty() => SignatureAlg::parse(s)?,
            _ => SignatureAlg::EcdsaP256,
        };
        let signature_b64 = obj
            .get("signature")
            .and_then(|v| v.as_str())
            .ok_or_else(|| String::from("Update manifest missing 'signature'"))?
            .trim()
            .to_owned();
        let min_current_version = match obj.get("min_current_version").and_then(|v| v.as_str()) {
            Some(s) if !s.trim().is_empty() => Some(SemVer::parse(s)?),
            _ => None,
        };
        Ok(Self {
            channel,
            version,
            url,
            sha256_hex,
            size_bytes,
            notes,
            signature_alg,
            signature_b64,
            min_current_version,
        })
    }
}

#[derive(Debug, Clone)]
pub struct UpdaterConfig {
    pub current_version: SemVer,
    pub channel: ReleaseChannel,
    pub pinned_pubkeys_sec1: Vec<Vec<u8>>,
    pub allow_downgrade: bool,
    pub manifest_url: Option<String>,
}

impl Default for UpdaterConfig {
    fn default() -> Self {
        Self {
            current_version: SemVer::current_app(),
            channel: ReleaseChannel::Stable,
            pinned_pubkeys_sec1: Vec::new(),
            allow_downgrade: false,
            manifest_url: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate { current: SemVer },
    UpdateAvailable(UpdateManifest),
    Rejected { reason: String },
}

/// Verifies a manifest signature (ECDSA P-256 or Ed25519) against pinned public keys.
pub fn verify_manifest_signature(
    manifest: &UpdateManifest,
    pinned_pubkeys: &[Vec<u8>],
) -> Result<(), String> {
    if pinned_pubkeys.is_empty() {
        return Err(String::from("No pinned release signing public keys configured"));
    }
    let sig = base64::decode(&manifest.signature_b64)
        .map_err(|_| String::from("Update manifest signature is not valid base64"))?;
    let payload = manifest.canonical_signing_payload();
    let ok = match manifest.signature_alg {
        SignatureAlg::EcdsaP256 => pinned_pubkeys
            .iter()
            .any(|pk| ferrum_js::p256_verify(pk, &payload, &sig)),
        SignatureAlg::Ed25519 => pinned_pubkeys
            .iter()
            .any(|pk| ed25519_verify(pk, &payload, &sig)),
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "Update manifest {} signature verification failed",
            manifest.signature_alg.as_str()
        ))
    }
}

/// Parses, verifies signature, validates HTTPS/channel/version policy.
pub fn evaluate_manifest(config: &UpdaterConfig, manifest_json: &str) -> UpdateCheckResult {
    let manifest = match UpdateManifest::parse_json(manifest_json) {
        Ok(m) => m,
        Err(reason) => return UpdateCheckResult::Rejected { reason },
    };
    if manifest.channel != config.channel {
        return UpdateCheckResult::Rejected {
            reason: format!(
                "Channel mismatch: expected '{}', got '{}'",
                config.channel.as_str(),
                manifest.channel.as_str()
            ),
        };
    }
    if let Err(reason) = verify_manifest_signature(&manifest, &config.pinned_pubkeys_sec1) {
        return UpdateCheckResult::Rejected { reason };
    }
    if let Some(ref min_ver) = manifest.min_current_version
        && config.current_version < *min_ver
    {
        return UpdateCheckResult::Rejected {
            reason: format!(
                "Current version {} is below required minimum {}",
                config.current_version.to_version_string(),
                min_ver.to_version_string()
            ),
        };
    }
    if !config.allow_downgrade && manifest.version < config.current_version {
        return UpdateCheckResult::Rejected {
            reason: format!(
                "Downgrade refused: {} < {}",
                manifest.version.to_version_string(),
                config.current_version.to_version_string()
            ),
        };
    }
    if manifest.version == config.current_version {
        return UpdateCheckResult::UpToDate {
            current: config.current_version.clone(),
        };
    }
    UpdateCheckResult::UpdateAvailable(manifest)
}

/// Verifies exact package size and SHA-256 digest using constant-time compare.
pub fn verify_package_bytes(manifest: &UpdateManifest, data: &[u8]) -> Result<(), String> {
    if (data.len() as u64) != manifest.size_bytes {
        return Err(format!(
            "Update package size mismatch: expected {}, got {}",
            manifest.size_bytes,
            data.len()
        ));
    }
    let expected = decode_hex_32(&manifest.sha256_hex)?;
    let actual = Sha2::Sha256.hash(data);
    if actual.len() != expected.len() || !ct_eq_bytes(&actual, &expected) {
        return Err(String::from("Update package SHA-256 digest mismatch"));
    }
    Ok(())
}

/// Verifies signature + SHA-256 + size before atomically staging the package
/// in `staging_dir` (never modifies the running executable directly).
pub fn stage_verified_update(
    manifest: &UpdateManifest,
    pinned_pubkeys_sec1: &[Vec<u8>],
    data: &[u8],
    staging_dir: &Path,
) -> Result<PathBuf, String> {
    verify_manifest_signature(manifest, pinned_pubkeys_sec1)?;
    verify_package_bytes(manifest, data)?;
    fs::create_dir_all(staging_dir)
        .map_err(|e| format!("Failed to create staging dir: {e}"))?;
    let ver = manifest.version.to_version_string();
    let final_name = format!("ferrum-{}-{ver}.pkg", manifest.channel.as_str());
    let final_path = staging_dir.join(&final_name);
    let tmp_path = staging_dir.join(format!("{final_name}.tmp"));
    fs::write(&tmp_path, data).map_err(|e| format!("Failed to write staged update: {e}"))?;
    fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed to finalize staged update: {e}")
    })?;
    Ok(final_path)
}

/// Fetches a signed update manifest over HTTPS, verifies its signature and
/// policy, downloads the update package over HTTPS, checks size + SHA-256, and
/// stages it atomically into `staging_dir`. Returns honest errors on any
/// network, TLS, signature, downgrade, or digest failure.
pub fn download_and_stage_update(
    config: &UpdaterConfig,
    manifest_url: &str,
    http: &ferrum_net::HttpClient,
    staging_dir: &Path,
) -> Result<(UpdateCheckResult, Option<PathBuf>), String> {
    if !manifest_url.starts_with("https://") {
        return Err(String::from("Update manifest URL must use https://"));
    }
    let m_url = ferrum_net::Url::parse(manifest_url)
        .map_err(|e| format!("Invalid manifest URL: {e}"))?;
    let m_resp = http.fetch_url(&m_url)?;
    if !(200..300).contains(&m_resp.status) {
        return Err(format!("Manifest fetch failed with HTTP {}", m_resp.status));
    }
    let check = evaluate_manifest(config, &m_resp.text());
    match &check {
        UpdateCheckResult::UpdateAvailable(manifest) => {
            if !manifest.url.starts_with("https://") {
                return Err(String::from("Update package URL must use https://"));
            }
            let p_url = ferrum_net::Url::parse(&manifest.url)
                .map_err(|e| format!("Invalid package URL: {e}"))?;
            let p_resp = http.fetch_url(&p_url)?;
            if !(200..300).contains(&p_resp.status) {
                return Err(format!("Package download failed with HTTP {}", p_resp.status));
            }
            let staged = stage_verified_update(
                manifest,
                &config.pinned_pubkeys_sec1,
                &p_resp.body,
                staging_dir,
            )?;
            Ok((check, Some(staged)))
        }
        _ => Ok((check, None)),
    }
}

/// Re-verifies signature, exact size, and SHA-256 digest of a staged package
/// before applying an update.
pub fn verify_staged_package(
    manifest: &UpdateManifest,
    pinned_pubkeys: &[Vec<u8>],
    staged_path: &Path,
) -> Result<(), String> {
    verify_manifest_signature(manifest, pinned_pubkeys)?;
    let bytes = fs::read(staged_path)
        .map_err(|e| format!("Failed to read staged update package: {e}"))?;
    verify_package_bytes(manifest, &bytes)
}

/// Reads persisted release channel (`update_channel.txt`) from `data_dir`.
pub fn load_channel(data_dir: &Path) -> ReleaseChannel {
    fs::read_to_string(data_dir.join("update_channel.txt"))
        .ok()
        .and_then(|s| ReleaseChannel::parse(&s))
        .unwrap_or_default()
}

/// Atomically persists the chosen release channel into `data_dir`.
pub fn save_channel(data_dir: &Path, channel: ReleaseChannel) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|e| format!("Failed to create data dir: {e}"))?;
    let path = data_dir.join("update_channel.txt");
    let tmp = data_dir.join("update_channel.txt.tmp");
    fs::write(&tmp, channel.as_str()).map_err(|e| format!("Failed to write channel: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to save channel: {e}")
    })
}

pub fn format_updates_page(data_dir: &Path, dark_mode: bool) -> (String, String) {
    let channel = load_channel(data_dir);
    let ver = SemVer::current_app().to_version_string();
    let bg = if dark_mode { "#101114" } else { "#f3f4f6" };
    let fg = if dark_mode { "#f5f6f8" } else { "#111827" };
    let muted = if dark_mode { "#aeb3bd" } else { "#4b5563" };
    let card = if dark_mode { "#1d1f24" } else { "#ffffff" };
    let border = if dark_mode { "#343946" } else { "#d1d5db" };
    let mut channels_html = String::new();
    for ch in [ReleaseChannel::Stable, ReleaseChannel::Beta, ReleaseChannel::Nightly] {
        let active = if ch == channel {
            " style=\"font-weight:700;border-color:#de103e\""
        } else {
            ""
        };
        channels_html.push_str(&format!(
            r#"<a class="ch" href="about:updates?channel={}"{active}>{}</a> "#,
            ch.as_str(),
            ch.as_str()
        ));
    }
    let html = format!(
        r#"<!doctype html><html lang="ru"><meta charset="utf-8"><title>Обновления — Ferrum</title>
<style>body{{margin:8% auto;max-width:640px;padding:24px;background:{bg};color:{fg};font:15px/1.6 system-ui,sans-serif;}}
.card{{background:{card};border:1px solid {border};border-radius:10px;padding:18px;}}
.muted{{color:{muted};}}code{{background:rgba(128,128,128,.15);padding:2px 6px;border-radius:4px;}}
a.ch{{display:inline-block;padding:4px 10px;border:1px solid {border};border-radius:6px;color:{fg};text-decoration:none;margin-right:6px;}}</style>
<div class="card"><h1>Обновления Ferrum Browser</h1>
<p>Текущая версия: <strong>{ver}</strong></p>
<p>Канал обновлений: <code>{ch}</code></p>
<p>{channels_html}</p>
<p class="muted">Поддерживается проверка подписей Ed25519 (RFC 8032) и ECDSA P-256 (SHA-256) с защитой от отката, проверкой HTTPS и атомарной подготовкой пакетов. Удалённый сервер автообновлений не настроен — пакеты принимаются только при явной передаче подписанного манифеста с закреплённым ключом.</p>
<p><a href="about:home">На главную</a></p></div></html>"#,
        ver = crate::pages::escape_html(&ver),
        ch = channel.as_str(),
    );
    (String::from("Обновления — Ferrum"), html)
}

fn decode_hex_32(s: &str) -> Result<[u8; 32], String> {
    if s.len() != 64 {
        return Err(String::from("SHA-256 hex digest must be 64 characters"));
    }
    let mut out = [0u8; 32];
    let bytes = s.as_bytes();
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2]).ok_or_else(|| String::from("Invalid hex digit"))?;
        let lo = hex_nibble(bytes[i * 2 + 1]).ok_or_else(|| String::from("Invalid hex digit"))?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// Keep import referenced if unused warning appears on certain configs.
#[allow(dead_code)]
fn _unused_map_check(_: BTreeMap<String, String>) {}
