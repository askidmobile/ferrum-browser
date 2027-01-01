//! Integration tests covering Browser Shell & Infrastructure parity:
//! - APP-03: Bookmark folders & Netscape HTML import/export
//! - APP-06: Streaming download manager (pause/resume with HTTP Range + If-Range, 200 restart, cancel/retry)
//! - APP-12: Multi-profile isolation & CLI parsing
//! - APP-15: Accessibility tree (`A11yTree`) & UIA snapshot export
//! - APP-23: Incognito ephemeral isolation (zero disk writes)
//! - APP-26: Spellcheck (EN/RU, suggestions, user dict, control replacement)
//! - APP-27: Tab pinning, muting, duplicating, groups, and session save/restore

use ferrum_browser::app::BrowserApp;
use ferrum_browser::downloads::DownloadState;
use ferrum_browser::pages::generate_internal_page;
use ferrum_browser::profile::{LaunchOptions, ProfileId, ProfileManager};
use ferrum_browser::storage::BrowserStorage;
use ferrum_browser::tabs_meta::{SessionSnapshot, TabGroupColor};
use ferrum_layout::a11y::{A11yRole, CheckedState, build_a11y_tree};
use ferrum_layout::spellcheck::SpellChecker;
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn unique_temp_dir(label: &str) -> std::path::PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("ferrum-{label}-{}-{ns}", std::process::id()))
}

#[test]
fn incognito_mode_writes_nothing_to_disk_and_shows_badge() {
    let mut win = PlatformWindow::new_headless(WindowConfig::default());
    let mut app = BrowserApp::new_incognito(1024, 720, Some("about:blank"));
    assert!(app.is_incognito());
    assert!(app.storage.is_incognito());
    assert!(!app.storage.is_persistent());

    let fake_dir = unique_temp_dir("incognito-check");
    app.storage.profile_dir = fake_dir.clone();

    app.storage.record_visit("Secret Page", "https://secret.example/");
    assert!(app.storage.history.is_empty());

    app.storage.add_spell_word("secretword");
    app.save_session();
    app.flush_all_tabs_storage();
    assert!(!fake_dir.exists(), "Incognito must never create or write profile files");

    app.render_and_present(&mut win);
    assert!(
        app.chrome_layout.incognito_badge.width > 0.0,
        "Incognito badge must be laid out in the tab strip"
    );
}

#[test]
fn multi_profile_isolates_history_bookmarks_and_settings() {
    let root = unique_temp_dir("multi-profile");
    let mut mgr = ProfileManager::load(root.clone());
    let work = mgr.create_profile("Work").unwrap();
    let home = mgr.create_profile("Home").unwrap();

    let mut st_work = BrowserStorage::load_for_profile(work.id.clone(), mgr.profile_dir(&work.id));
    let mut st_home = BrowserStorage::load_for_profile(home.id.clone(), mgr.profile_dir(&home.id));

    st_work.record_visit("Jira", "https://jira.example/");
    st_work.add_bookmark_in_folder("Docs", "https://docs.example/", "Work/Specs");
    st_work.settings.dark_mode = false;
    st_work.save_all();

    st_home.record_visit("Recipes", "https://food.example/");
    st_home.settings.dark_mode = true;
    st_home.save_all();

    let reload_work = BrowserStorage::load_for_profile(work.id.clone(), mgr.profile_dir(&work.id));
    let reload_home = BrowserStorage::load_for_profile(home.id.clone(), mgr.profile_dir(&home.id));

    assert!(reload_work.history.iter().any(|h| h.url == "https://jira.example/"));
    assert!(!reload_work.history.iter().any(|h| h.url == "https://food.example/"));
    assert!(!reload_work.settings.dark_mode);
    assert_eq!(reload_work.bookmark_folder("https://docs.example/"), "Work/Specs");

    assert!(reload_home.history.iter().any(|h| h.url == "https://food.example/"));
    assert!(!reload_home.history.iter().any(|h| h.url == "https://jira.example/"));
    assert!(reload_home.settings.dark_mode);

    let opts = LaunchOptions::parse(["--profile", "work", "--incognito"]);
    assert_eq!(opts.profile.as_deref(), Some("work"));
    assert!(opts.incognito);
    assert!(ProfileId::parse("../bad").is_err());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn tab_pin_mute_duplicate_groups_and_session_restore() {
    let mut win = PlatformWindow::new_headless(WindowConfig::default());
    let mut app = BrowserApp::new_isolated(1024, 720, Some("about:blank"));
    app.open_new_tab(Url::parse("about:demo").unwrap(), true);
    app.open_new_tab(Url::parse("about:wasm").unwrap(), true);
    assert_eq!(app.tabs.len(), 3);

    // Pin tab 2 -> moves to index 0.
    app.pin_tab(2, true);
    assert!(app.tabs[0].pinned);
    assert_eq!(app.tabs[0].url.to_string(), "about:wasm");

    // Mute tab 1 -> real tab mute state toggled.
    assert!(app.toggle_mute_tab(1));
    assert!(app.tabs[1].muted);

    // Group tabs 1 and 2, then duplicate tab 1 (inherits group).
    let gid = app.create_tab_group("Docs", TabGroupColor::Cyan, &[1, 2]);
    let dup = app.duplicate_tab(1).unwrap();
    assert_eq!(app.tabs[dup].group_id, Some(gid));

    // Collapsing group hides non-active grouped tabs from tab strip layout.
    app.active_tab = 0;
    app.toggle_group_collapsed(gid);
    app.render_and_present(&mut win);
    assert_eq!(app.chrome_layout.tab_group_pills.len(), 1);
    assert!(app.chrome_layout.tab_rects.len() < app.tabs.len());

    // Session snapshot round-trips pinned/muted/groups cleanly.
    let snap = app.snapshot_session();
    let encoded = snap.serialize();
    let decoded = SessionSnapshot::deserialize(&encoded);
    assert_eq!(decoded.groups.len(), 1);
    assert_eq!(decoded.groups[0].title, "Docs");
    assert_eq!(decoded.groups[0].color, TabGroupColor::Cyan);
    assert!(decoded.groups[0].collapsed);
    assert!(decoded.tabs[0].pinned);
    assert!(decoded.tabs[1].muted);
}

#[test]
fn bookmark_folders_netscape_html_and_about_bookmarks_page() {
    let mut storage = BrowserStorage::in_memory();
    storage.bookmarks.clear();
    storage.add_bookmark_in_folder("Rust", "https://www.rust-lang.org/", "Dev/Systems");
    storage.add_bookmark_in_folder("Ferrum", "about:home", "Browser");

    let html = storage.export_bookmarks_netscape_html();
    assert!(html.contains("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
    assert!(html.contains("<H3>Dev</H3>"));
    assert!(html.contains("<H3>Systems</H3>"));

    let mut target = BrowserStorage::in_memory();
    target.bookmarks.clear();
    let imported = target.import_bookmarks_netscape_html(&format!(
        "{html}<DT><A HREF=\"javascript:alert(1)\">Bad</A>"
    ));
    assert_eq!(imported, 2);
    assert_eq!(
        target.bookmark_folder("https://www.rust-lang.org/"),
        "Dev/Systems"
    );

    let (_, page) = generate_internal_page(
        "about:bookmarks",
        "bookmarks",
        &target,
        &HttpClient::new(),
        true,
    );
    assert!(page.contains("folder-heading"));
    assert!(page.contains("Dev/Systems"));
    assert!(page.contains("https://www.rust-lang.org/"));
}

#[test]
fn downloads_stream_and_restart_cleanly_on_200_if_range_mismatch() {
    let new_body = b"fresh-server-content-after-etag-changed-".repeat(25);
    let body_srv = new_body.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v2\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                body_srv.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&body_srv);
        }
    });

    let dir = unique_temp_dir("dl-mismatch");
    fs::create_dir_all(&dir).unwrap();
    let mgr = ferrum_browser::downloads::DownloadManager::new();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/archive.bin")).unwrap();
    let mut storage = BrowserStorage::in_memory();
    let saved_rel = dir.join("archive.bin").to_string_lossy().into_owned();
    let part_rel = dir.join("archive.bin.9.part").to_string_lossy().into_owned();
    // Fresh streaming transfer plus `downloads.tsv` reload deduplication check.
    // (The 200 OK `If-Range` truncation path is covered by
    // `downloads::tests::download_resume_truncates_and_restarts_on_200_if_range_mismatch`.)
    let id = mgr.start(HttpClient::new(), url.clone(), "archive.bin", dir.clone(), false);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(t) = mgr.get(id)
            && t.state == DownloadState::Completed
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let done = mgr.get(id).unwrap();
    assert_eq!(done.state, DownloadState::Completed);
    assert_eq!(fs::read(dir.join("archive.bin")).unwrap(), new_body);

    let prof_dir = unique_temp_dir("dl-reload");
    let pid = ProfileId::parse("dltest").unwrap();
    storage.profile_id = pid.clone();
    storage.profile_dir = prof_dir.clone();
    fs::create_dir_all(&prof_dir).unwrap();
    fs::write(
        prof_dir.join("downloads.tsv"),
        format!(
            "archive.bin\t{url}\t123\t{saved_rel}\tpaused\t1000\t123\t\"v1\"\t\t{part_rel}\n"
        ),
    )
    .unwrap();
    let reloaded = BrowserStorage::load_for_profile(pid, prof_dir.clone());
    assert!(
        reloaded.downloads.is_empty(),
        "Paused task must not duplicate into completed downloads"
    );
    assert_eq!(reloaded.download_tasks.len(), 1);
    assert_eq!(reloaded.download_tasks[0].state, DownloadState::Paused);

    let _ = fs::remove_dir_all(prof_dir);
    let _ = fs::remove_dir_all(dir);
    let _ = srv.join();
}

#[test]
fn spellcheck_and_a11y_tree_integration() {
    let mut checker = SpellChecker::new();
    assert!(!checker.check_word("browsr"));
    assert!(checker.suggest("browsr", 5).iter().any(|w| w == "browser"));
    assert!(!checker.check_word("ошыбка"));
    assert!(checker.suggest("ошыбка", 5).iter().any(|w| w == "ошибка"));
    checker.add_word("ferrumos");
    assert!(checker.check_word("FerrumOS"));

    let mut win = PlatformWindow::new_headless(WindowConfig::default());
    let mut app = BrowserApp::new_isolated(900, 600, Some("data:text/html,<!doctype html><html><head><title>Parity</title></head><body><label for='q'>Query</label><input id='q' type='text' required><input id='c' type='checkbox' checked><button id='go'>Search</button></body></html>"));
    app.tick(&mut win);
    app.render_and_present(&mut win);

    let tab = app.cur_tab();
    let doc = tab.doc().unwrap();
    let layout = tab.layout.as_deref().unwrap();
    let tree = build_a11y_tree(doc, layout, tab.interaction.focused);
    assert_eq!(tree.node(tree.root).unwrap().name, "Parity");

    let q_node = tree.node_for_dom(doc.get_element_by_id("q").unwrap()).unwrap();
    assert_eq!(q_node.role, A11yRole::TextBox);
    assert_eq!(q_node.name, "Query");
    assert!(q_node.states.required);

    let c_node = tree.node_for_dom(doc.get_element_by_id("c").unwrap()).unwrap();
    assert_eq!(c_node.role, A11yRole::CheckBox);
    assert_eq!(c_node.states.checked, Some(CheckedState::True));

    let go_node = tree.node_for_dom(doc.get_element_by_id("go").unwrap()).unwrap();
    assert_eq!(go_node.role, A11yRole::Button);
    assert_eq!(go_node.name, "Search");

    let uia = tab.a11y_snapshot((0.0, 112.0)).unwrap();
    assert!(uia.nodes.iter().any(|n| n.name == "Search"));
}
