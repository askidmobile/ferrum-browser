//! Exercise persistence in separate test processes. Never change the working
//! directory of a test runner that may be running other tests in parallel.

use ferrum_browser::{i18n::Language, storage::BrowserStorage};
use std::{
    fs,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn reload_storage_in_a_fresh_process() {
    const ORIGIN: &str = "https://store.example";
    const KEY: &str = "key\twith\r\nseparators";
    let value = "abc\t\r\n\u{1f3af}\0".repeat(100_000);
    let phase = "FERRUM_TEST_STORAGE_CHILD";
    if let Ok(phase) = std::env::var(phase) {
        assert!(
            std::env::current_dir()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("ferrum-storage-test-")
        );
        let mut storage = BrowserStorage::load();
        let lookup = "https://search.example/index?q={query}";
        if phase == "write" {
            let detected_file = fs::read_to_string("browser_data/settings.tsv").unwrap();
            assert!(
                detected_file.lines().any(|line| {
                    line.strip_prefix("language\t")
                        .and_then(Language::from_tag)
                        .is_some()
                }),
                "first-run load must persist detected language in settings.tsv: {detected_file:?}"
            );
            assert!(storage.settings.show_bookmark_bar);
            storage.settings.search_template = lookup.into();
            storage.settings.show_bookmark_bar = false;
            storage.settings.js_enabled = false;
            storage.settings.default_zoom = 1.25;
            storage.settings.language = Language::RoMd;
            assert!(storage.save_settings());
            storage.settings.dark_mode = false;
            assert!(storage.save_settings());
        } else {
            assert_eq!(storage.settings.search_template, lookup);
            assert!(!storage.settings.show_bookmark_bar);
            assert!(!storage.settings.dark_mode && !storage.settings.js_enabled);
            assert_eq!(storage.settings.default_zoom, 1.25);
            assert_eq!(storage.settings.language, Language::RoMd);
        }
        let mut local = storage.load_origin_local_storage(ORIGIN);
        let other = "https://unrelated.example";
        if phase == "verify-clear" {
            assert!(local.is_empty());
            assert_eq!(storage.load_origin_local_storage(other)["retained"], "yes");
            return;
        }
        assert_eq!(local.get("legacy").map(String::as_str), Some("unchanged"));
        assert!(
            storage
                .load_origin_local_storage("https://different.example")
                .is_empty()
        );
        if phase == "write" {
            local.insert(KEY.into(), value.clone());
            storage.save_origin_local_storage(ORIGIN, &local);
            local.insert("empty".into(), String::new());
            storage.save_origin_local_storage(ORIGIN, &local);
        }
        // Ordinary strings that resemble internal property encodings must
        // not collide with unpaired UTF-16 units in the serialized profile.
        let url = ferrum_net::Url::parse(ORIGIN).unwrap();
        let mut rt = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<body>"),
            url.clone(),
            ferrum_net::HttpClient::new(),
        );
        rt.connect_storage(&storage.origin_storage, &Default::default(), &url);
        let check = rt
            .eval_script(
                r#"
            const s=localStorage;
            [s["\0u\0d800"],s["@@method"],s.legacy].join()
        "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&check),
            "legacy-literal,legacy-at,unchanged"
        );
        if phase == "write" {
            rt.eval_script(
                r#"
                s["\ud800"]="\udfff";
                s.setItem("\ufffd","normal");
                s["\ud800Y"]="\u0000u\u0000d800";
                s["\0@@iterator"]="@@iterator";
            "#,
            )
            .unwrap();
            storage.flush_local_storage();
        } else {
            let values = rt
                .eval_script(
                    r#"
                [s.getItem("\ud800")==="\udfff",s["\ufffd"],s.getItem("\ud800Y")==="\0u\0d800",
                    s["\0@@iterator"],s["\0u\0d800"]].join()
            "#,
                )
                .unwrap();
            assert_eq!(
                rt.val_to_string(&values),
                "true,normal,true,@@iterator,legacy-literal"
            );
            assert_eq!(local.get(KEY).map(|v| v == &value), Some(true));
            assert_eq!(local.get("empty").map(String::as_str), Some(""));
            storage.save_origin_local_storage(other, &[("retained".into(), "yes".into())].into());
            let scope =
                ferrum_net::SiteDataScope::site(&ferrum_net::Url::parse(ORIGIN).unwrap()).unwrap();
            storage.origin_storage.clear_persistent_scope(&scope);
            storage.flush_local_storage();
        }
        return;
    }
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ferrum-storage-test-{}-{id}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let profile = dir.join("browser_data");
    fs::create_dir(&profile).unwrap();
    let file = profile.join("local_storage.tsv");
    let legacy = format!(
        "{ORIGIN}\tlegacy\tunchanged\n{ORIGIN}\t@@method\tlegacy-at\n{}\t{}\t{}\tbase64-v1\n",
        ferrum_net::base64::encode(ORIGIN.as_bytes()),
        ferrum_net::base64::encode(b"\0u\0d800"),
        ferrum_net::base64::encode(b"legacy-literal")
    );
    fs::write(&file, legacy).unwrap();
    for op in ["write", "read", "verify-clear"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .current_dir(&dir)
            .args([
                "--exact",
                "reload_storage_in_a_fresh_process",
                "--nocapture",
            ])
            .env(phase, op)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
    fs::remove_file(file).unwrap();
    fs::remove_file(profile.join("settings.tsv")).unwrap();
    fs::remove_dir(profile).unwrap();
    fs::remove_dir(dir).unwrap();
}
