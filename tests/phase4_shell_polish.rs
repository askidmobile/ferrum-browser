//! Phase 4 integration tests (`APP-11` live CDP bridge, `APP-14` updater
//! download/stage verification, `APP-20`/`FORM-19` inline prompt & profile
//! autocomplete, `APP-21` background<->content MV3 bus & profile-scoped storage,
//! `APP-22` userscript `@updateURL` HTTPS validation).

use ferrum_browser::extensions::{
    ExtensionBackgroundBus, ExtensionManager, UserscriptManager, UserscriptMeta,
};
use ferrum_browser::remote_debug::{
    CdpCommand, DebugTargetInfo, LiveDebugBridge, LiveDebugHandler, process_cdp_message,
};
use ferrum_browser::storage::passwords::ProfileAutofillData;
use ferrum_browser::updater::{
    ReleaseChannel, SemVer, SignatureAlg, UpdateManifest, UpdaterConfig,
    download_and_stage_update, stage_verified_update, verify_staged_package,
};
use ferrum_js::p256_sign_with_d;
use ferrum_net::{HttpClient, Sha2, base64};
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("ferrum_p4_{label}_{}_{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn live_cdp_bridge_routes_commands_and_replies() {
    let bridge = LiveDebugBridge::new();
    bridge.update_targets(
        vec![DebugTargetInfo {
            id: String::from("tab-42"),
            title: String::from("Live Tab"),
            url: String::from("https://example.test/live"),
        }],
        vec![(String::from("https://example.test/live"), String::from("Live Tab"))],
        String::from(r#"{"nodes":[{"role":"button","name":"OK"}]}"#),
        String::from(r#"{"root":{"nodeId":1}}"#),
    );

    let bg = bridge.clone();
    let worker = thread::spawn(move || {
        for _ in 0..40 {
            let cmds = bg.drain_commands();
            if let Some(cmd) = cmds.into_iter().next() {
                match cmd {
                    CdpCommand::RuntimeEvaluate { id, expression } => {
                        bg.complete_command(id, Ok(format!(r#"{{"result":{{"value":"eval:{expression}"}}}}"#)));
                        return;
                    }
                    other => bg.complete_command(other.id(), Err((-32601, String::from("unexpected")))),
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
    });

    let mut handler = LiveDebugHandler { bridge: bridge.clone() };
    let tgt = process_cdp_message(r#"{"id":1,"method":"Target.getTargets"}"#, &mut handler);
    assert!(tgt.contains("tab-42") && tgt.contains("Live Tab"));

    let eval = process_cdp_message(
        r#"{"id":2,"method":"Runtime.evaluate","params":{"expression":"2+2"}}"#,
        &mut handler,
    );
    assert!(eval.contains("eval:2+2"), "eval={eval}");

    let blocked_nav = process_cdp_message(
        r#"{"id":3,"method":"Page.navigate","params":{"url":"javascript:alert(1)"}}"#,
        &mut handler,
    );
    assert!(blocked_nav.contains("-32602"), "must reject javascript: nav: {blocked_nav}");
    worker.join().unwrap();
}

#[test]
fn mv3_background_bus_and_profile_scoped_storage_isolation() {
    let mut bus = ExtensionBackgroundBus::new();
    assert!(bus.dispatch("ext-a", "{}").unwrap_err().contains("Receiving end does not exist"));
    bus.register("ext-a", |_id, msg| Ok(format!("ack:{msg}")));
    assert_eq!(bus.dispatch("ext-a", "hello").unwrap(), "ack:hello");
    assert!(bus.dispatch("ext-b", "hello").is_err(), "bus must isolate per extension id");

    let p1 = temp_dir("prof1");
    let p2 = temp_dir("prof2");
    for root in [&p1, &p2] {
        let dir = root.join("extensions").join("note-ext");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Notes","version":"1.0","permissions":["storage"]}"#,
        )
        .unwrap();
    }
    let mut m1 = ExtensionManager::load_for_profile(&p1);
    assert_eq!(m1.sync_storage_from_js("note-ext", r#"{"k":"profile1"}"#).unwrap(), 1);
    let m1_reloaded = ExtensionManager::load_for_profile(&p1);
    let m2 = ExtensionManager::load_for_profile(&p2);
    assert_eq!(m1_reloaded.storage_get("note-ext", "k"), Some("profile1"));
    assert_eq!(m2.storage_get("note-ext", "k"), None, "chrome.storage.local must stay isolated per profile");
    let _ = fs::remove_dir_all(&p1);
    let _ = fs::remove_dir_all(&p2);
}

#[test]
fn userscript_update_url_enforces_https_and_no_credentials() {
    let ok = "// ==UserScript==\n// @name Upd\n// @version 1.0\n// @updateURL https://scripts.example/upd.meta.js\n// ==/UserScript==\n";
    let http = "// ==UserScript==\n// @name Bad\n// @version 1.0\n// @updateURL http://scripts.example/upd.meta.js\n// ==/UserScript==\n";
    let creds = "// ==UserScript==\n// @name Bad2\n// @version 1.0\n// @updateURL https://user:pass@scripts.example/upd.meta.js\n// ==/UserScript==\n";
    assert!(UserscriptMeta::parse(ok).unwrap().validated_update_url().is_ok());
    assert!(UserscriptMeta::parse(http).unwrap().validated_update_url().is_err());
    assert!(UserscriptMeta::parse(creds).unwrap().validated_update_url().is_err());
    let _ = UserscriptManager::new();
}

#[test]
fn updater_rejects_http_download_and_verifies_staged_package() {
    let http = HttpClient::new();
    let cfg = UpdaterConfig::default();
    let staging = temp_dir("upd_stage");
    assert!(download_and_stage_update(&cfg, "http://insecure.invalid/m.json", &http, &staging).is_err());

    let priv_d = [
        0x31, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
        0x10, 0x30,
    ];
    let payload = b"VERIFIED_STAGE_PAYLOAD";
    let sha_hex: String = Sha2::Sha256.hash(payload).into_iter().map(|b| format!("{b:02x}")).collect();
    let mut manifest = UpdateManifest {
        channel: ReleaseChannel::Stable,
        version: SemVer::stable(0, 5, 0),
        url: String::from("https://updates.ferrum.invalid/0.5.0.pkg"),
        sha256_hex: sha_hex,
        size_bytes: payload.len() as u64,
        notes: String::new(),
        signature_alg: SignatureAlg::EcdsaP256,
        signature_b64: String::new(),
        min_current_version: None,
    };
    let (pub_sec1, sig_raw) = p256_sign_with_d(&priv_d, &manifest.canonical_signing_payload()).unwrap();
    manifest.signature_b64 = base64::encode(&sig_raw);

    let staged = stage_verified_update(&manifest, &[pub_sec1.clone()], payload, &staging).unwrap();
    assert!(verify_staged_package(&manifest, &[pub_sec1.clone()], &staged).is_ok());

    fs::write(&staged, b"TAMPERED_STAGE_PAYLOAD").unwrap();
    assert!(verify_staged_package(&manifest, &[pub_sec1], &staged).is_err());
    let _ = fs::remove_dir_all(&staging);
}

#[test]
fn profile_autofill_data_persists_atomically_without_secrets() {
    let dir = temp_dir("autofill");
    let path = dir.join("autofill.tsv");
    let data = ProfileAutofillData {
        full_name: String::from("Ivan Petrov"),
        email: String::from("ivan@example.test"),
        tel: String::from("+7-900-000-0000"),
        street_address: String::from("Lenina 1"),
        postal_code: String::from("101000"),
        city: String::from("Moscow"),
        country: String::from("RU"),
    };
    data.save(&path).unwrap();
    let loaded = ProfileAutofillData::load(&path);
    assert_eq!(loaded, data);
    assert_eq!(loaded.value_for_autocomplete("email"), Some("ivan@example.test"));
    assert_eq!(loaded.value_for_autocomplete("current-password"), None);
    let _ = fs::remove_dir_all(&dir);
}
