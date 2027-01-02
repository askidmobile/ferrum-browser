//! OS-keystore-backed password manager and origin-scoped login autofill (APP-20, FORM-19).
//!
//! Security guarantees:
//! - Secrets are sealed exclusively through `ferrum_platform::keystore` (Windows
//!   DPAPI `CryptProtectData`/`CryptUnprotectData` bound to per-credential
//!   `(origin, username)` entropy). Zero plaintext fallback on disk or in RAM.
//! - Exact origin scoping (`scheme://host[:port]`): credentials saved on
//!   `https://` are never filled on `http://`, subdomains, other ports, or
//!   opaque schemes (`data:`, `file:`, `javascript:`, `about:`).
//! - Cross-origin `<form action="...">` and `<button/input formaction="...">`
//!   refuse autofill to prevent credential exfiltration.
//! - Honors `autocomplete="off"` (blocks save and autofill) and
//!   `autocomplete="new-password"` (blocks autofill while still allowing save
//!   prompts for newly created credentials).
//! - Explicit save/update prompt flow: credentials are never persisted silently
//!   without caller acceptance.

use ferrum_html::{Document, Namespace, NodeId};
use ferrum_net::{Url, base64};
use ferrum_platform::keystore::{self, SecretBytes};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_PASSWORD_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 2048;
const MAX_USERNAME_BYTES: usize = 1024;
const MAX_PASSWORD_BYTES: usize = 16 * 1024;
const FILE_HEADER: &str = "# ferrum-passwords-v1\n";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn entry_entropy(origin: &str, username: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(28 + origin.len() + username.len());
    out.extend_from_slice(b"FerrumBrowser.Passwords.v1\0");
    out.extend_from_slice(origin.as_bytes());
    out.push(0);
    out.extend_from_slice(username.as_bytes());
    out
}

/// Returns the canonical `scheme://host[:port]` origin eligible for password
/// storage and autofill, or `None` for opaque schemes, empty hosts, or URLs
/// carrying embedded userinfo credentials.
pub fn credential_origin(url: &Url) -> Option<String> {
    if url.opaque.is_some() || url.host.is_empty() || url.includes_credentials() {
        return None;
    }
    if !matches!(url.scheme.as_str(), "http" | "https") {
        return None;
    }
    Some(url.origin())
}

/// Public metadata for a stored credential (never contains the password).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCredential {
    pub origin: String,
    pub username: String,
    pub action_origin: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub times_used: u64,
}

#[derive(Clone)]
struct StoredEntry {
    meta: SavedCredential,
    sealed_password: Vec<u8>,
}

/// Pending save/update prompt produced when a user submits a login form.
/// Dropping the prompt zeroes the password buffer immediately.
pub struct PasswordPrompt {
    pub origin: String,
    pub action_origin: Option<String>,
    pub username: String,
    password: SecretBytes,
    pub is_update: bool,
}

impl PasswordPrompt {
    pub fn new(
        origin: String,
        action_origin: Option<String>,
        username: String,
        password: SecretBytes,
        is_update: bool,
    ) -> Self {
        Self {
            origin,
            action_origin,
            username,
            password,
            is_update,
        }
    }
}

impl fmt::Debug for PasswordPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordPrompt")
            .field("origin", &self.origin)
            .field("action_origin", &self.action_origin)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("is_update", &self.is_update)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFormFields {
    pub form_node: NodeId,
    pub username_node: Option<NodeId>,
    pub password_node: NodeId,
    pub action_origin: Option<String>,
    pub action_same_origin: bool,
    pub autocomplete_off: bool,
    pub is_new_password: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutofillResult {
    Filled {
        origin: String,
        username: String,
        username_filled: bool,
        password_filled: bool,
    },
    NoCredentials,
    AmbiguousAccount {
        count: usize,
    },
    NoLoginForm,
    BlockedInsecureOrigin,
    BlockedCrossOriginAction,
    BlockedAutocompleteOff,
    BlockedNewPasswordForm,
    KeystoreError(String),
}

#[derive(Default)]
struct StoreInner {
    path: Option<PathBuf>,
    entries: Vec<StoredEntry>,
}

/// Thread-safe, origin-scoped password store backed by the OS keystore.
#[derive(Clone, Default)]
pub struct PasswordStore {
    inner: Arc<Mutex<StoreInner>>,
}

impl PasswordStore {
    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn is_keystore_supported() -> bool {
        keystore::is_supported()
    }

    /// Loads encrypted entries from `path` (or starts empty if the file does
    /// not yet exist) and attaches `path` for atomic saves.
    pub fn load_from_or_empty(path: PathBuf) -> Self {
        let store = Self::default();
        let _ = store.load_from(path);
        store
    }

    pub fn load_from(&self, path: PathBuf) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.path = Some(path.clone());
        if !path.exists() {
            return Ok(());
        }
        let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
        if meta.len() > MAX_PASSWORD_FILE_BYTES {
            return Err("Password store file exceeds 4 MiB limit".into());
        }
        let content = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut entries = Vec::new();
        for line in content.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                break;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            let [
                "CRED",
                origin_b64,
                user_b64,
                action_b64,
                sealed_b64,
                created_s,
                updated_s,
                used_s,
            ] = cols.as_slice()
            else {
                continue;
            };
            let (Ok(origin_bytes), Ok(user_bytes), Ok(action_bytes), Ok(sealed_password)) = (
                base64::decode(origin_b64),
                base64::decode(user_b64),
                base64::decode(action_b64),
                base64::decode(sealed_b64),
            ) else {
                continue;
            };
            let (Ok(origin), Ok(username), Ok(action_raw)) = (
                String::from_utf8(origin_bytes),
                String::from_utf8(user_bytes),
                String::from_utf8(action_bytes),
            ) else {
                continue;
            };
            if sealed_password.is_empty()
                || sealed_password.len() > keystore::MAX_CIPHERTEXT_BYTES
                || username.len() > MAX_USERNAME_BYTES
            {
                continue;
            }
            let Ok(parsed_origin) = Url::parse_web(&origin, None) else {
                continue;
            };
            let Some(canon_origin) = credential_origin(&parsed_origin) else {
                continue;
            };
            if canon_origin != origin {
                continue;
            }
            let action_origin = if action_raw.is_empty() {
                None
            } else {
                Some(action_raw)
            };
            if entries
                .iter()
                .any(|e: &StoredEntry| e.meta.origin == origin && e.meta.username == username)
            {
                continue;
            }
            entries.push(StoredEntry {
                meta: SavedCredential {
                    origin,
                    username,
                    action_origin,
                    created_at_ms: created_s.parse().unwrap_or(0),
                    updated_at_ms: updated_s.parse().unwrap_or(0),
                    times_used: used_s.parse().unwrap_or(0),
                },
                sealed_password,
            });
        }
        inner.entries = entries;
        Ok(())
    }

    pub fn save(&self) -> Result<(), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path) = inner.path.as_deref() else {
            return Ok(());
        };
        write_entries_atomic(path, &inner.entries)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        write_entries_atomic(path, &inner.entries)
    }

    /// Encrypts and saves a credential for an exact `http`/`https` origin.
    /// Fails explicitly if the OS keystore is unavailable — never stores plaintext.
    pub fn add_or_update(
        &self,
        page_url: &Url,
        username: &str,
        password: &[u8],
        action_origin: Option<String>,
    ) -> Result<(), String> {
        let origin = credential_origin(page_url)
            .ok_or_else(|| "Only http/https origins without credentials can save passwords".to_owned())?;
        self.add_or_update_origin(&origin, username, password, action_origin)
    }

    fn add_or_update_origin(
        &self,
        origin: &str,
        username: &str,
        password: &[u8],
        action_origin: Option<String>,
    ) -> Result<(), String> {
        if username.len() > MAX_USERNAME_BYTES {
            return Err("Username exceeds maximum length".into());
        }
        if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
            return Err("Password length out of allowed range".into());
        }
        let entropy = entry_entropy(origin, username);
        let sealed_password =
            keystore::protect(password, &entropy).map_err(|e| format!("Keystore protect failed: {e}"))?;
        let now = now_epoch_ms();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = inner
            .entries
            .iter_mut()
            .find(|e| e.meta.origin == origin && e.meta.username == username)
        {
            existing.sealed_password = sealed_password;
            existing.meta.action_origin = action_origin;
            existing.meta.updated_at_ms = now;
        } else {
            if inner.entries.len() >= MAX_ENTRIES {
                return Err("Password store entry limit reached".into());
            }
            inner.entries.push(StoredEntry {
                meta: SavedCredential {
                    origin: origin.to_owned(),
                    username: username.to_owned(),
                    action_origin,
                    created_at_ms: now,
                    updated_at_ms: now,
                    times_used: 0,
                },
                sealed_password,
            });
        }
        if let Some(path) = inner.path.clone() {
            write_entries_atomic(&path, &inner.entries)?;
        }
        Ok(())
    }

    /// Commits a user-accepted [`PasswordPrompt`] into the store.
    pub fn accept_prompt(&self, prompt: PasswordPrompt) -> Result<(), String> {
        let parsed = Url::parse_web(&prompt.origin, None)
            .map_err(|_| "Invalid prompt origin".to_owned())?;
        let canon = credential_origin(&parsed)
            .ok_or_else(|| "Insecure or opaque prompt origin".to_owned())?;
        if canon != prompt.origin {
            return Err("Non-canonical prompt origin".into());
        }
        self.add_or_update_origin(
            &canon,
            &prompt.username,
            prompt.password.as_slice(),
            prompt.action_origin.clone(),
        )
    }

    /// Explicitly discards a save/update prompt, wiping its secret buffer.
    pub fn dismiss_prompt(&self, prompt: PasswordPrompt) {
        drop(prompt);
    }

    pub fn list_for_origin(&self, page_url: &Url) -> Vec<SavedCredential> {
        let Some(origin) = credential_origin(page_url) else {
            return Vec::new();
        };
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .entries
            .iter()
            .filter(|e| e.meta.origin == origin)
            .map(|e| e.meta.clone())
            .collect()
    }

    pub fn list_all(&self) -> Vec<SavedCredential> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entries.iter().map(|e| e.meta.clone()).collect()
    }

    pub fn has_entry(&self, origin: &str, username: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .entries
            .iter()
            .any(|e| e.meta.origin == origin && e.meta.username == username)
    }

    fn matches_existing_password(&self, origin: &str, username: &str, password: &[u8]) -> bool {
        let sealed = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner
                .entries
                .iter()
                .find(|e| e.meta.origin == origin && e.meta.username == username)
                .map(|e| e.sealed_password.clone())
        };
        let Some(sealed) = sealed else {
            return false;
        };
        let entropy = entry_entropy(origin, username);
        keystore::unprotect(&sealed, &entropy)
            .is_ok_and(|existing| existing.constant_time_eq(password))
    }

    /// Decrypts the password for an exact origin and username into a
    /// zero-on-drop [`SecretBytes`] buffer.
    pub fn reveal_password(&self, page_url: &Url, username: &str) -> Result<SecretBytes, String> {
        let origin = credential_origin(page_url)
            .ok_or_else(|| "Origin is not eligible for saved passwords".to_owned())?;
        let sealed = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner
                .entries
                .iter()
                .find(|e| e.meta.origin == origin && e.meta.username == username)
                .map(|e| e.sealed_password.clone())
                .ok_or_else(|| "Credential not found for origin".to_owned())?
        };
        let entropy = entry_entropy(&origin, username);
        keystore::unprotect(&sealed, &entropy)
            .map_err(|e| format!("Keystore unprotect failed: {e}"))
    }

    fn record_use(&self, origin: &str, username: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inner
            .entries
            .iter_mut()
            .find(|e| e.meta.origin == origin && e.meta.username == username)
        {
            entry.meta.times_used = entry.meta.times_used.saturating_add(1);
            entry.meta.updated_at_ms = now_epoch_ms();
            if let Some(path) = inner.path.clone() {
                let _ = write_entries_atomic(&path, &inner.entries);
            }
        }
    }

    pub fn remove(&self, origin: &str, username: &str) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = inner.entries.len();
        inner
            .entries
            .retain(|e| !(e.meta.origin == origin && e.meta.username == username));
        let changed = inner.entries.len() != before;
        if changed && let Some(path) = inner.path.clone() {
            let _ = write_entries_atomic(&path, &inner.entries);
        }
        changed
    }

    pub fn remove_origin(&self, origin: &str) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = inner.entries.len();
        inner.entries.retain(|e| e.meta.origin != origin);
        let removed = before - inner.entries.len();
        if removed > 0 && let Some(path) = inner.path.clone() {
            let _ = write_entries_atomic(&path, &inner.entries);
        }
        removed
    }

    pub fn clear_all(&self) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entries.clear();
        if let Some(path) = inner.path.clone() {
            write_entries_atomic(&path, &inner.entries)?;
        }
        Ok(())
    }
}

fn write_entries_atomic(path: &Path, entries: &[StoredEntry]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut out = String::from(FILE_HEADER);
    for entry in entries {
        let action = entry.meta.action_origin.as_deref().unwrap_or("");
        out.push_str(&format!(
            "CRED\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            base64::encode_with_options(entry.meta.origin.as_bytes(), true, true),
            base64::encode_with_options(entry.meta.username.as_bytes(), true, true),
            base64::encode_with_options(action.as_bytes(), true, true),
            base64::encode_with_options(&entry.sealed_password, true, true),
            entry.meta.created_at_ms,
            entry.meta.updated_at_ms,
            entry.meta.times_used,
        ));
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let unique = now_epoch_ms();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("passwords.tsv");
    let tmp = path.with_file_name(format!(".{file_name}.{}.{unique}.{seq}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let res = file
        .write_all(out.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let res = res.and_then(|()| fs::rename(&tmp, path));
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(())
}

fn has_autocomplete_token(doc: &Document, node: NodeId, target: &str) -> bool {
    doc.get_attribute(node, "autocomplete")
        .is_some_and(|raw| {
            raw.split_ascii_whitespace()
                .any(|tok| tok.eq_ignore_ascii_case(target))
        })
}

fn is_html_tag(doc: &Document, node: NodeId, tag: &str) -> bool {
    doc.as_element(node)
        .is_some_and(|el| el.namespace == Namespace::Html && el.tag_name == tag)
}

fn input_type(doc: &Document, node: NodeId) -> String {
    doc.get_attribute(node, "type")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "text".into())
}

fn belongs_directly_to_form(doc: &Document, form_node: NodeId, node: NodeId) -> bool {
    let mut cur = doc.nodes[node.0].parent;
    while let Some(parent) = cur {
        if parent == form_node {
            return true;
        }
        if is_html_tag(doc, parent, "form") {
            return false;
        }
        cur = doc.nodes[parent.0].parent;
    }
    false
}

fn check_form_action_same_origin(
    doc: &Document,
    form_node: NodeId,
    page_url: &Url,
    page_origin: &str,
) -> (bool, Option<String>) {
    let form_action = doc.get_attribute(form_node, "action").unwrap_or_default();
    let trimmed = form_action.trim();
    let (mut ok, mut resolved_origin) = if trimmed.is_empty() {
        (true, Some(page_origin.to_owned()))
    } else {
        match Url::parse_web(trimmed, Some(page_url)) {
            Ok(url) => {
                let origin = credential_origin(&url);
                (origin.as_deref() == Some(page_origin), origin)
            }
            Err(_) => (false, None),
        }
    };
    if !ok {
        return (false, resolved_origin);
    }
    // Also reject cross-origin `formaction` on submit buttons/inputs inside the form.
    for node in doc.descendants(form_node) {
        if node == form_node || !belongs_directly_to_form(doc, form_node, node) {
            continue;
        }
        let is_submit = is_html_tag(doc, node, "button")
            || (is_html_tag(doc, node, "input")
                && matches!(input_type(doc, node).as_str(), "submit" | "image"));
        if !is_submit {
            continue;
        }
        let Some(raw) = doc.get_attribute(node, "formaction") else {
            continue;
        };
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        match Url::parse_web(raw, Some(page_url)) {
            Ok(url) => {
                let origin = credential_origin(&url);
                if origin.as_deref() != Some(page_origin) {
                    ok = false;
                    resolved_origin = origin;
                    break;
                }
            }
            Err(_) => {
                ok = false;
                resolved_origin = None;
                break;
            }
        }
    }
    (ok, resolved_origin)
}

fn find_username_field(
    doc: &Document,
    candidates: &[NodeId],
    password_pos: usize,
) -> Option<NodeId> {
    // Prefer an explicit `autocomplete="username"` field before the password field.
    for &node in candidates[..password_pos].iter().rev() {
        if is_username_candidate(doc, node) && has_autocomplete_token(doc, node, "username") {
            return Some(node);
        }
    }
    // Otherwise pick the closest preceding email/text/tel input.
    for &node in candidates[..password_pos].iter().rev() {
        if is_username_candidate(doc, node) {
            return Some(node);
        }
    }
    None
}

fn is_username_candidate(doc: &Document, node: NodeId) -> bool {
    if !is_html_tag(doc, node, "input") || doc.get_attribute(node, "disabled").is_some() {
        return false;
    }
    matches!(input_type(doc, node).as_str(), "text" | "email" | "tel")
}

/// Detects HTML login/registration forms in `doc` and classifies their
/// origin/action safety and `autocomplete` hints.
pub fn detect_login_forms(doc: &Document, page_url: &Url) -> Vec<LoginFormFields> {
    let page_origin = credential_origin(page_url);
    let mut forms = Vec::new();
    for node in doc.descendants(doc.root()) {
        if !is_html_tag(doc, node, "form") {
            continue;
        }
        let controls: Vec<NodeId> = doc
            .descendants(node)
            .into_iter()
            .filter(|&id| {
                id != node
                    && is_html_tag(doc, id, "input")
                    && belongs_directly_to_form(doc, node, id)
            })
            .collect();
        let Some(pw_pos) = controls.iter().position(|&id| {
            input_type(doc, id) == "password" && doc.get_attribute(id, "disabled").is_none()
        }) else {
            continue;
        };
        let password_node = controls[pw_pos];
        let username_node = find_username_field(doc, &controls, pw_pos);
        let form_off = has_autocomplete_token(doc, node, "off");
        let pw_off = has_autocomplete_token(doc, password_node, "off");
        let is_new_password = has_autocomplete_token(doc, password_node, "new-password");
        let (action_same_origin, action_origin) = match page_origin.as_deref() {
            Some(origin) => check_form_action_same_origin(doc, node, page_url, origin),
            None => (false, None),
        };
        forms.push(LoginFormFields {
            form_node: node,
            username_node,
            password_node,
            action_origin,
            action_same_origin,
            autocomplete_off: form_off || pw_off,
            is_new_password,
        });
    }
    forms
}

/// Extracts a save/update [`PasswordPrompt`] from a submitted form when it is
/// eligible for storage and differs from any already-saved credential.
pub fn extract_submitted_credential(
    doc: &Document,
    form_node: NodeId,
    page_url: &Url,
    store: &PasswordStore,
) -> Option<PasswordPrompt> {
    let origin = credential_origin(page_url)?;
    if !is_html_tag(doc, form_node, "form") || has_autocomplete_token(doc, form_node, "off") {
        return None;
    }
    let controls: Vec<NodeId> = doc
        .descendants(form_node)
        .into_iter()
        .filter(|&id| {
            id != form_node
                && is_html_tag(doc, id, "input")
                && belongs_directly_to_form(doc, form_node, id)
        })
        .collect();
    let pw_pos = controls.iter().position(|&id| {
        input_type(doc, id) == "password"
            && doc.get_attribute(id, "disabled").is_none()
            && !has_autocomplete_token(doc, id, "off")
    })?;
    let password_node = controls[pw_pos];
    let pw_str = doc.as_element(password_node)?.input_value.clone();
    if pw_str.is_empty() || pw_str.len() > MAX_PASSWORD_BYTES {
        return None;
    }
    let username = find_username_field(doc, &controls, pw_pos)
        .and_then(|u| doc.as_element(u).map(|el| el.input_value.clone()))
        .unwrap_or_default();
    if username.len() > MAX_USERNAME_BYTES {
        return None;
    }
    if store.matches_existing_password(&origin, &username, pw_str.as_bytes()) {
        return None;
    }
    let is_update = store.has_entry(&origin, &username);
    let (_, action_origin) = check_form_action_same_origin(doc, form_node, page_url, &origin);
    Some(PasswordPrompt::new(
        origin,
        action_origin,
        username,
        SecretBytes::from_utf8_string(pw_str),
        is_update,
    ))
}

fn is_fillable_input(doc: &Document, node: NodeId) -> bool {
    doc.as_element(node).is_some()
        && doc.get_attribute(node, "disabled").is_none()
        && doc.get_attribute(node, "readonly").is_none()
}

/// Attempts exact-origin autofill of the first eligible login form in `doc`.
/// When multiple accounts exist for the origin, `selected_username` must be
/// provided or [`AutofillResult::AmbiguousAccount`] is returned.
pub fn autofill_login_form(
    doc: &mut Document,
    page_url: &Url,
    store: &PasswordStore,
    selected_username: Option<&str>,
) -> AutofillResult {
    let Some(origin) = credential_origin(page_url) else {
        return AutofillResult::BlockedInsecureOrigin;
    };
    let forms = detect_login_forms(doc, page_url);
    let Some(form) = forms.first() else {
        return AutofillResult::NoLoginForm;
    };
    if !form.action_same_origin {
        return AutofillResult::BlockedCrossOriginAction;
    }
    if form.autocomplete_off {
        return AutofillResult::BlockedAutocompleteOff;
    }
    if form.is_new_password {
        return AutofillResult::BlockedNewPasswordForm;
    }
    let matches = store.list_for_origin(page_url);
    if matches.is_empty() {
        return AutofillResult::NoCredentials;
    }
    let chosen = match selected_username {
        Some(name) => match matches.iter().find(|c| c.username == name) {
            Some(c) => c.clone(),
            None => return AutofillResult::NoCredentials,
        },
        None if matches.len() == 1 => matches[0].clone(),
        None => {
            return AutofillResult::AmbiguousAccount {
                count: matches.len(),
            };
        }
    };
    let secret = match store.reveal_password(page_url, &chosen.username) {
        Ok(s) => s,
        Err(err) => return AutofillResult::KeystoreError(err),
    };
    let Ok(pw_text) = secret.as_str() else {
        return AutofillResult::KeystoreError("Stored password is not valid UTF-8".into());
    };
    let mut username_filled = false;
    if let Some(user_node) = form.username_node
        && is_fillable_input(doc, user_node)
        && !has_autocomplete_token(doc, user_node, "off")
    {
        if let Some(el) = doc.as_element_mut(user_node) {
            el.input_value = chosen.username.clone();
            el.dirty_value = true;
            username_filled = true;
        }
        if username_filled {
            doc.mark_tree_mutated(user_node);
        }
    }
    let mut password_filled = false;
    if is_fillable_input(doc, form.password_node) {
        if let Some(el) = doc.as_element_mut(form.password_node) {
            el.input_value = pw_text.to_owned();
            el.dirty_value = true;
            password_filled = true;
        }
        if password_filled {
            doc.mark_tree_mutated(form.password_node);
        }
    }
    if username_filled || password_filled {
        store.record_use(&origin, &chosen.username);
    }
    AutofillResult::Filled {
        origin,
        username: chosen.username,
        username_filled,
        password_filled,
    }
}

/// Non-sensitive profile autofill contact data (never stores passwords or card CVVs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileAutofillData {
    pub full_name: String,
    pub email: String,
    pub tel: String,
    pub street_address: String,
    pub postal_code: String,
    pub city: String,
    pub country: String,
}

impl ProfileAutofillData {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut out = Self::default();
        for line in raw.lines() {
            let Some((k, v)) = line.split_once('\t') else { continue };
            match k {
                "name" => out.full_name = v.to_owned(),
                "email" => out.email = v.to_owned(),
                "tel" => out.tel = v.to_owned(),
                "street-address" => out.street_address = v.to_owned(),
                "postal-code" => out.postal_code = v.to_owned(),
                "city" => out.city = v.to_owned(),
                "country" => out.country = v.to_owned(),
                _ => {}
            }
        }
        out
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
        let body = format!(
            "name\t{}\nemail\t{}\ntel\t{}\nstreet-address\t{}\npostal-code\t{}\ncity\t{}\ncountry\t{}\n",
            clean(&self.full_name),
            clean(&self.email),
            clean(&self.tel),
            clean(&self.street_address),
            clean(&self.postal_code),
            clean(&self.city),
            clean(&self.country),
        );
        let tmp = path.with_extension("tsv.tmp");
        fs::write(&tmp, body).map_err(|e| format!("Failed to write autofill.tsv: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Failed to finalize autofill.tsv: {e}")
        })
    }

    pub fn value_for_autocomplete(&self, token: &str) -> Option<&str> {
        let val = match token.trim().to_ascii_lowercase().as_str() {
            "name" => &self.full_name,
            "email" => &self.email,
            "tel" => &self.tel,
            "street-address" => &self.street_address,
            "postal-code" => &self.postal_code,
            "address-level2" | "city" => &self.city,
            "country" | "country-name" => &self.country,
            _ => return None,
        };
        (!val.is_empty()).then_some(val.as_str())
    }
}
