//! Integration tests for WebExtensions Manifest V3 (`APP-21`), Userscripts
//! (`APP-22`, `P0-12`), and the signed updater & release channels (`APP-14`).

use ferrum_browser::extensions::{
    ExtensionManager, ExtensionManifest, ExtensionPermission, MatchPattern, RunAt,
    UserscriptManager, UserscriptMeta, glob_match, validate_rel_path,
};
use ferrum_browser::updater::{
    ReleaseChannel, SemVer, SignatureAlg, UpdateCheckResult, UpdateManifest, UpdaterConfig,
    evaluate_manifest, load_channel, save_channel, stage_verified_update, verify_package_bytes,
};
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, p256_public_key_from_d, p256_sign_with_d};
use ferrum_net::{HttpClient, Sha2, Url, base64};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn make_rt() -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><html><head></head><body></body></html>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ferrum_ext_upd_{label}_{}_{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn hex_sha256(data: &[u8]) -> String {
    Sha2::Sha256
        .hash(data)
        .into_iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ---------------------------------------------------------------------------
// APP-21: WebExtensions Manifest V3 & MatchPattern
// ---------------------------------------------------------------------------

#[test]
fn mv3_match_patterns_and_path_validation() {
    let p_all = MatchPattern::parse("<all_urls>").unwrap();
    assert!(p_all.matches_url("https://example.com/a/b"));
    assert!(p_all.matches_url("http://localhost:8080/"));
    assert!(!p_all.matches_url("about:settings"));
    assert!(!p_all.matches_url("javascript:alert(1)"));

    let p_sub = MatchPattern::parse("*://*.example.com/docs/*").unwrap();
    assert!(p_sub.matches_url("https://example.com/docs/intro"));
    assert!(p_sub.matches_url("http://api.example.com/docs/v1/ref"));
    assert!(!p_sub.matches_url("https://evil-example.com/docs/intro"));
    assert!(!p_sub.matches_url("https://api.example.com/other"));

    assert!(glob_match("https://*.org/*/page", "https://foo.org/bar/page"));
    assert!(!glob_match("https://*.org/*/page", "https://foo.org/bar/other"));

    assert!(validate_rel_path("content/main.js").is_ok());
    assert!(validate_rel_path("../secret.js").is_err());
    assert!(validate_rel_path("/etc/passwd").is_err());
    assert!(validate_rel_path("C:\\windows\\win.ini").is_err());
}

#[test]
fn mv3_manifest_rejects_mv2_and_traversal() {
    let mv2 = r#"{"manifest_version":2,"name":"Old","version":"1.0"}"#;
    assert!(ExtensionManifest::parse(mv2).is_err());

    let traversal = r#"{
        "manifest_version": 3,
        "name": "Bad",
        "version": "1.0",
        "content_scripts": [{"matches": ["https://example.com/*"], "js": ["../evil.js"]}]
    }"#;
    assert!(ExtensionManifest::parse(traversal).is_err());

    let ok = r#"{
        "manifest_version": 3,
        "name": "Reader",
        "version": "1.2.3",
        "permissions": ["storage", "activeTab"],
        "content_scripts": [{
            "matches": ["https://example.com/*"],
            "exclude_matches": ["https://example.com/admin/*"],
            "js": ["content.js"],
            "css": ["style.css"],
            "run_at": "document_end",
            "all_frames": false
        }]
    }"#;
    let m = ExtensionManifest::parse(ok).unwrap();
    assert_eq!(m.manifest_version, 3);
    assert!(m.has_permission(&ExtensionPermission::Storage));
    assert!(!m.has_permission(&ExtensionPermission::Cookies));
}

#[test]
fn mv3_extension_manager_loads_persists_and_executes_isolated_bridge() {
    let root = temp_dir("mv3_mgr");
    let ext_dir = root.join("sample-ext");
    fs::create_dir_all(&ext_dir).unwrap();
    fs::write(
        ext_dir.join("manifest.json"),
        r#"{
            "manifest_version": 3,
            "name": "Sample Ext",
            "version": "2.0.0",
            "permissions": ["storage"],
            "content_scripts": [{
                "matches": ["https://example.org/*"],
                "exclude_matches": ["https://example.org/skip*"],
                "js": ["content.js"],
                "css": ["theme.css"],
                "run_at": "document_end"
            }]
        }"#,
    )
    .unwrap();
    fs::write(ext_dir.join("theme.css"), "body { color: #112233; }").unwrap();
    fs::write(
        ext_dir.join("content.js"),
        "window.__extInfo = chrome.runtime.id + '|' + chrome.runtime.getManifest().version; chrome.storage.local.get('k').then(v => { window.__extVal = v.k; });",
    )
    .unwrap();

    let mut mgr = ExtensionManager::load_from_dir(&root);
    assert_eq!(mgr.extensions.len(), 1);
    assert!(mgr.storage_set("sample-ext", "k", "saved-value"));

    // Reload from disk to confirm atomic persistence.
    let mgr2 = ExtensionManager::load_from_dir(&root);
    assert_eq!(mgr2.storage_get("sample-ext", "k"), Some("saved-value"));

    let hits = mgr2.collect_scripts_for_url("https://example.org/home", RunAt::DocumentEnd, false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].css.len(), 1);
    assert!(mgr2.collect_scripts_for_url("https://example.org/skip-me", RunAt::DocumentEnd, false).is_empty());
    assert!(mgr2.collect_scripts_for_url("https://example.org/home", RunAt::DocumentEnd, true).is_empty());

    let mut rt = make_rt();
    let _ = rt.eval_script(&hits[0].js[0]).unwrap();
    let info = rt.eval_script("window.__extInfo").unwrap();
    assert_eq!(rt.format_console_val(&info, 0), "sample-ext|2.0.0");

    // Disable persists across reload.
    let mut mgr3 = mgr2;
    assert!(mgr3.set_enabled("sample-ext", false));
    let mgr4 = ExtensionManager::load_from_dir(&root);
    assert!(mgr4.collect_scripts_for_url("https://example.org/home", RunAt::DocumentEnd, false).is_empty());

    let _ = fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// APP-22: Userscripts & GM_* Storage Isolation
// ---------------------------------------------------------------------------

#[test]
fn userscripts_parse_filter_isolate_gm_storage_and_inject() {
    let dir = temp_dir("userscripts");
    let script_a = "\
// ==UserScript==
// @name         Helper A
// @namespace    https://ferrum.test/a
// @version      0.9
// @match        https://site.test/*
// @exclude      https://site.test/private/*
// @run-at       document-end
// @grant        GM_getValue
// @grant        GM_setValue
// @grant        GM_info
// @grant        GM_addStyle
// @noframes
// ==/UserScript==
window.__usRes = GM_info.script.name + ':' + GM_getValue('token', 'missing');
GM_addStyle('div { display: block; }');
";
    let script_none = "\
// ==UserScript==
// @name         Plain Script
// @namespace    https://ferrum.test/plain
// @include      https://site.test/*
// @grant        none
// ==/UserScript==
window.__plainHasGm = typeof GM_getValue;
";
    fs::write(dir.join("helper_a.user.js"), script_a).unwrap();
    fs::write(dir.join("plain.user.js"), script_none).unwrap();

    let meta = UserscriptMeta::parse(script_a).unwrap();
    assert!(meta.noframes);
    assert!(meta.has_grant("GM_getValue"));
    assert!(meta.matches_url("https://site.test/page"));
    assert!(!meta.matches_url("https://site.test/private/secret"));

    let mut mgr = UserscriptManager::load_from_dir(&dir);
    assert_eq!(mgr.scripts.len(), 2);
    let id_a = mgr.scripts.iter().find(|s| s.meta.name == "Helper A").unwrap().id.clone();
    mgr.gm_set_value(&id_a, "token", "abc123");

    let mgr2 = UserscriptManager::load_from_dir(&dir);
    assert_eq!(mgr2.gm_get_value(&id_a, "token"), Some("abc123"));
    assert_eq!(mgr2.gm_list_values(&id_a), vec![String::from("token")]);

    let sub_hits = mgr2.collect_for_url("https://site.test/page", RunAt::DocumentEnd, true);
    assert_eq!(sub_hits.len(), 1, "@noframes script must not run in subframe");

    let top_hits = mgr2.collect_for_url("https://site.test/page", RunAt::DocumentEnd, false);
    assert_eq!(top_hits.len(), 2);

    let mut rt = make_rt();
    let _ = rt.eval_script(
        "if (!document.documentElement) { const h = document.createElement('html'); h.appendChild(document.createElement('head')); document.appendChild(h); }",
    );
    for (_, code) in &top_hits {
        let _ = rt.eval_script(code).unwrap();
    }
    let us_res = rt.eval_script("window.__usRes").unwrap();
    let plain_gm = rt.eval_script("window.__plainHasGm").unwrap();
    assert_eq!(rt.format_console_val(&us_res, 0), "Helper A:abc123");
    assert_eq!(rt.format_console_val(&plain_gm, 0), "undefined");
    assert_eq!(rt.eval_script("document.getElementsByTagName('style').length").unwrap().to_number(), 1.0);

    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// APP-14: Signed Updater, SemVer 2.0, Release Channels & Atomic Staging
// ---------------------------------------------------------------------------

#[test]
fn semver_ordering_and_channel_persistence() {
    let v1 = SemVer::parse("0.3.0").unwrap();
    let v2 = SemVer::parse("0.3.1").unwrap();
    let v3_beta = SemVer::parse("0.4.0-beta.1").unwrap();
    let v3 = SemVer::parse("0.4.0").unwrap();
    assert!(v1 < v2);
    assert!(v2 < v3_beta);
    assert!(v3_beta < v3);
    assert!(SemVer::parse("1.2").is_err());

    let dir = temp_dir("channel");
    assert_eq!(load_channel(&dir), ReleaseChannel::Stable);
    save_channel(&dir, ReleaseChannel::Beta).unwrap();
    assert_eq!(load_channel(&dir), ReleaseChannel::Beta);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn updater_verifies_ecdsa_p256_signatures_sha256_and_stages_atomically() {
    let priv_d = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
        0x10, 0x20,
    ];
    let other_d = [
        0x21, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
        0x10, 0x21,
    ];
    let other_pub = p256_public_key_from_d(&other_d).unwrap();

    let payload = b"FERRUM_SIGNED_UPDATE_PACKAGE_BYTES_V040";
    let sha_hex = hex_sha256(payload);
    let unsigned = UpdateManifest {
        channel: ReleaseChannel::Stable,
        version: SemVer::stable(0, 4, 0),
        url: String::from("https://updates.ferrum.invalid/ferrum-0.4.0.pkg"),
        sha256_hex: sha_hex.clone(),
        size_bytes: payload.len() as u64,
        notes: String::from("Release 0.4.0"),
        signature_alg: SignatureAlg::EcdsaP256,
        signature_b64: String::new(),
        min_current_version: Some(SemVer::stable(0, 3, 0)),
    };
    let (pub_sec1, sig_raw) = p256_sign_with_d(&priv_d, &unsigned.canonical_signing_payload()).unwrap();
    let sig_b64 = base64::encode(&sig_raw);

    let json = format!(
        r#"{{"channel":"stable","version":"0.4.0","url":"https://updates.ferrum.invalid/ferrum-0.4.0.pkg","sha256":"{sha_hex}","size_bytes":{},"notes":"Release 0.4.0","signature":"{sig_b64}","min_current_version":"0.3.0"}}"#,
        payload.len()
    );
    let cfg = UpdaterConfig {
        current_version: SemVer::stable(0, 3, 0),
        channel: ReleaseChannel::Stable,
        pinned_pubkeys_sec1: vec![pub_sec1.clone()],
        allow_downgrade: false,
        manifest_url: None,
    };

    let UpdateCheckResult::UpdateAvailable(manifest) = evaluate_manifest(&cfg, &json) else {
        panic!("expected valid signed manifest to be accepted");
    };

    // Wrong pinned key rejected.
    let bad_key_cfg = UpdaterConfig {
        pinned_pubkeys_sec1: vec![other_pub],
        ..cfg.clone()
    };
    assert!(matches!(evaluate_manifest(&bad_key_cfg, &json), UpdateCheckResult::Rejected { .. }));

    // Tampered manifest rejected.
    let tampered = json.replace("0.4.0", "0.4.1");
    assert!(matches!(evaluate_manifest(&cfg, &tampered), UpdateCheckResult::Rejected { .. }));

    // Tampered/stripped min_current_version rejected (must be covered by signature).
    let lowered_min = json.replace("\"min_current_version\":\"0.3.0\"", "\"min_current_version\":\"0.1.0\"");
    assert!(matches!(evaluate_manifest(&cfg, &lowered_min), UpdateCheckResult::Rejected { .. }));
    let stripped_min = json.replace(",\"min_current_version\":\"0.3.0\"", "");
    assert!(matches!(evaluate_manifest(&cfg, &stripped_min), UpdateCheckResult::Rejected { .. }));

    // Plain HTTP rejected.
    let http_json = json.replace("https://", "http://");
    assert!(matches!(evaluate_manifest(&cfg, &http_json), UpdateCheckResult::Rejected { .. }));

    // Channel mismatch rejected.
    let beta_cfg = UpdaterConfig {
        channel: ReleaseChannel::Beta,
        ..cfg.clone()
    };
    assert!(matches!(evaluate_manifest(&beta_cfg, &json), UpdateCheckResult::Rejected { .. }));

    // Downgrade rejected.
    let newer_cfg = UpdaterConfig {
        current_version: SemVer::stable(0, 5, 0),
        ..cfg.clone()
    };
    assert!(matches!(evaluate_manifest(&newer_cfg, &json), UpdateCheckResult::Rejected { .. }));

    // Corrupted payload bytes rejected by SHA-256.
    let mut bad_payload = payload.to_vec();
    bad_payload[0] ^= 0xFF;
    assert!(verify_package_bytes(&manifest, &bad_payload).is_err());

    // Valid payload stages atomically.
    let staging = temp_dir("staging");
    let staged_path = stage_verified_update(&manifest, &[pub_sec1], payload, &staging).unwrap();
    assert_eq!(fs::read(&staged_path).unwrap(), payload);
    let _ = fs::remove_dir_all(&staging);
}
