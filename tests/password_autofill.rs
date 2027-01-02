//! OS-keystore (DPAPI) password manager and origin-scoped autofill tests (APP-20, FORM-19).

use ferrum_browser::storage::passwords::{
    AutofillResult, PasswordStore, autofill_login_form, credential_origin, detect_login_forms,
    extract_submitted_credential,
};
use ferrum_html::parse_html;
use ferrum_net::Url;
use ferrum_platform::keystore::{self, SecretBytes};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_store_path(label: &str) -> std::path::PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ferrum-passwords-{label}-{}-{seq}.tsv",
        std::process::id()
    ))
}

fn url(raw: &str) -> Url {
    Url::parse(raw).unwrap()
}

fn field_value(doc: &ferrum_html::Document, id: &str) -> String {
    let node = doc
        .descendants(doc.root())
        .into_iter()
        .find(|&n| doc.get_attribute(n, "id").as_deref() == Some(id))
        .unwrap();
    doc.as_element(node).unwrap().input_value.clone()
}

#[test]
fn keystore_redacts_debug_and_matches_platform_support() {
    let secret = SecretBytes::from_utf8_string("s3cr3t-value".into());
    assert!(!format!("{secret:?}").contains("s3cr3t"));
    assert!(secret.constant_time_eq(b"s3cr3t-value"));
    assert!(!secret.constant_time_eq(b"s3cr3t-valuE"));

    if keystore::is_supported() {
        let entropy = b"FerrumBrowser.Test.v1\0https://example.com";
        let sealed = keystore::protect(b"hunter2-test", entropy).unwrap();
        assert!(!sealed.windows(7).any(|w| w == b"hunter2"));
        let opened = keystore::unprotect(&sealed, entropy).unwrap();
        assert_eq!(opened.as_slice(), b"hunter2-test");
        assert!(keystore::unprotect(&sealed, b"wrong-entropy").is_err());
        let mut tampered = sealed.clone();
        if let Some(last) = tampered.last_mut() {
            *last ^= 0xFF;
        }
        assert!(keystore::unprotect(&tampered, entropy).is_err());
    } else {
        let err = keystore::protect(b"hunter2-test", b"e").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
    }
}

#[test]
fn origin_normalization_and_login_form_safety_checks() {
    assert_eq!(
        credential_origin(&url("https://Example.COM/login")).as_deref(),
        Some("https://example.com")
    );
    assert_eq!(
        credential_origin(&url("https://example.com:8443/login")).as_deref(),
        Some("https://example.com:8443")
    );
    assert!(
        credential_origin(&Url::parse_web("https://user:pass@example.com/", None).unwrap())
            .is_none()
    );
    assert!(credential_origin(&url("data:text/html,<input type=password>")).is_none());
    assert!(credential_origin(&url("file:///C:/login.html")).is_none());

    let doc = parse_html(
        r#"<!doctype html><html><body>
        <form id="f1" action="https://evil.example/collect">
          <input id="u1" type="email" autocomplete="section-a username">
          <input id="p1" type="password" autocomplete="current-password">
        </form>
        <form id="f2" action="/submit">
          <input id="u2" type="text">
          <input id="p2" type="password">
          <button type="submit" formaction="https://evil.example/steal">Go</button>
        </form>
        <form id="f3" action="/register">
          <input id="u3" type="text">
          <input id="p3" type="password" autocomplete="new-password">
        </form>
        <form id="f4" autocomplete="off">
          <input id="u4" type="text">
          <input id="p4" type="password">
        </form>
        </body></html>"#,
    );
    let forms = detect_login_forms(&doc, &url("https://bank.example/signin"));
    assert_eq!(forms.len(), 4);
    assert!(!forms[0].action_same_origin);
    assert!(!forms[1].action_same_origin);
    assert!(forms[2].action_same_origin && forms[2].is_new_password);
    assert!(forms[3].autocomplete_off);
}

#[test]
fn prompt_persistence_origin_scoping_and_autofill_flow() {
    if !PasswordStore::is_keystore_supported() {
        let store = PasswordStore::in_memory();
        let err = store
            .add_or_update(&url("https://example.com"), "alice", b"pw", None)
            .unwrap_err();
        assert!(err.contains("Keystore protect failed"));
        return;
    }

    let path = temp_store_path("flow");
    let _ = std::fs::remove_file(&path);
    let secret_pw = "Tr0ub4dor&3-Ferrum!";
    let origin_url = url("https://app.example/login");

    // 1. Extract prompt on submit, accept, suppress duplicate prompt, detect update.
    let store = PasswordStore::load_from_or_empty(path.clone());
    let mut submit_doc = parse_html(&format!(
        r#"<!doctype html><html><body>
        <form id="login" action="/auth">
          <input id="user" type="email" value="alice@app.example">
          <input id="pass" type="password" value="{secret_pw}">
        </form></body></html>"#
    ));
    let form_node = detect_login_forms(&submit_doc, &origin_url)[0].form_node;
    let prompt = extract_submitted_credential(&submit_doc, form_node, &origin_url, &store).unwrap();
    assert!(!prompt.is_update);
    assert!(!format!("{prompt:?}").contains(secret_pw));
    store.accept_prompt(prompt).unwrap();
    assert!(extract_submitted_credential(&submit_doc, form_node, &origin_url, &store).is_none());

    // Raw file on disk must never contain the plaintext password.
    let raw_bytes = std::fs::read(&path).unwrap();
    assert!(!raw_bytes.windows(secret_pw.len()).any(|w| w == secret_pw.as_bytes()));

    // Update prompt when password changes.
    let pass_node = submit_doc
        .descendants(submit_doc.root())
        .into_iter()
        .find(|&n| submit_doc.get_attribute(n, "id").as_deref() == Some("pass"))
        .unwrap();
    let updated_pw = "Rotated-Pass#2027";
    submit_doc.as_element_mut(pass_node).unwrap().input_value = updated_pw.into();
    let update_prompt =
        extract_submitted_credential(&submit_doc, form_node, &origin_url, &store).unwrap();
    assert!(update_prompt.is_update);
    store.accept_prompt(update_prompt).unwrap();

    // 2. Reload from disk in a fresh store; metadata never leaks secrets.
    let reloaded = PasswordStore::load_from_or_empty(path.clone());
    let all = reloaded.list_all();
    assert_eq!(all.len(), 1);
    assert!(!format!("{all:?}").contains(updated_pw));
    assert_eq!(
        reloaded
            .reveal_password(&origin_url, "alice@app.example")
            .unwrap()
            .as_str()
            .unwrap(),
        updated_pw
    );

    // 3. Exact origin matching: refuse HTTP downgrade, subdomain, other port.
    let mut blank_doc = parse_html(
        r#"<!doctype html><html><body>
        <form action="/session">
          <input id="u" type="email" autocomplete="username">
          <input id="p" type="password" autocomplete="current-password">
        </form></body></html>"#,
    );
    assert_eq!(
        autofill_login_form(&mut blank_doc, &url("http://app.example/login"), &reloaded, None),
        AutofillResult::NoCredentials
    );
    assert_eq!(
        autofill_login_form(
            &mut blank_doc,
            &url("https://sub.app.example/login"),
            &reloaded,
            None
        ),
        AutofillResult::NoCredentials
    );
    assert_eq!(
        autofill_login_form(
            &mut blank_doc,
            &url("https://app.example:8443/login"),
            &reloaded,
            None
        ),
        AutofillResult::NoCredentials
    );
    assert_eq!(
        autofill_login_form(&mut blank_doc, &url("data:text/html,x"), &reloaded, None),
        AutofillResult::BlockedInsecureOrigin
    );
    assert_eq!(field_value(&blank_doc, "u"), "");
    assert_eq!(field_value(&blank_doc, "p"), "");

    // Same-origin autofill succeeds.
    assert_eq!(
        autofill_login_form(&mut blank_doc, &origin_url, &reloaded, None),
        AutofillResult::Filled {
            origin: "https://app.example".into(),
            username: "alice@app.example".into(),
            username_filled: true,
            password_filled: true,
        }
    );
    assert_eq!(field_value(&blank_doc, "u"), "alice@app.example");
    assert_eq!(field_value(&blank_doc, "p"), updated_pw);

    // 4. Cross-origin action / autocomplete=off / new-password / readonly checks.
    let mut evil_doc = parse_html(
        r#"<!doctype html><html><body>
        <form action="https://attacker.example/hook">
          <input id="u" type="text"><input id="p" type="password">
        </form></body></html>"#,
    );
    assert_eq!(
        autofill_login_form(&mut evil_doc, &origin_url, &reloaded, None),
        AutofillResult::BlockedCrossOriginAction
    );
    assert_eq!(field_value(&evil_doc, "p"), "");

    let mut formaction_doc = parse_html(
        r#"<!doctype html><html><body>
        <form action="/ok">
          <input id="u" type="text"><input id="p" type="password">
          <button type="submit" formaction="https://attacker.example/hook">Send</button>
        </form></body></html>"#,
    );
    assert_eq!(
        autofill_login_form(&mut formaction_doc, &origin_url, &reloaded, None),
        AutofillResult::BlockedCrossOriginAction
    );
    assert_eq!(field_value(&formaction_doc, "p"), "");

    let mut off_doc = parse_html(
        r#"<!doctype html><html><body>
        <form autocomplete="off">
          <input id="u" type="text"><input id="p" type="password">
        </form></body></html>"#,
    );
    assert_eq!(
        autofill_login_form(&mut off_doc, &origin_url, &reloaded, None),
        AutofillResult::BlockedAutocompleteOff
    );
    let off_form = off_doc
        .descendants(off_doc.root())
        .into_iter()
        .find(|&n| off_doc.as_element(n).is_some_and(|e| e.tag_name == "form"))
        .unwrap();
    assert!(extract_submitted_credential(&off_doc, off_form, &origin_url, &reloaded).is_none());

    let mut new_pw_doc = parse_html(
        r#"<!doctype html><html><body>
        <form action="/signup">
          <input id="u" type="text"><input id="p" type="password" autocomplete="new-password">
        </form></body></html>"#,
    );
    assert_eq!(
        autofill_login_form(&mut new_pw_doc, &origin_url, &reloaded, None),
        AutofillResult::BlockedNewPasswordForm
    );

    let mut ro_doc = parse_html(
        r#"<!doctype html><html><body>
        <form action="/ok">
          <input id="u" type="text" readonly><input id="p" type="password">
        </form></body></html>"#,
    );
    assert_eq!(
        autofill_login_form(&mut ro_doc, &origin_url, &reloaded, None),
        AutofillResult::Filled {
            origin: "https://app.example".into(),
            username: "alice@app.example".into(),
            username_filled: false,
            password_filled: true,
        }
    );
    assert_eq!(field_value(&ro_doc, "u"), "");
    assert_eq!(field_value(&ro_doc, "p"), updated_pw);

    // 5. Multiple accounts require explicit selection.
    reloaded
        .add_or_update(&origin_url, "bob@app.example", b"Bob-Secret!", None)
        .unwrap();
    let mut multi_doc = parse_html(
        r#"<!doctype html><html><body>
        <form action="/session">
          <input id="u" type="email"><input id="p" type="password">
        </form></body></html>"#,
    );
    assert_eq!(
        autofill_login_form(&mut multi_doc, &origin_url, &reloaded, None),
        AutofillResult::AmbiguousAccount { count: 2 }
    );
    assert_eq!(
        autofill_login_form(
            &mut multi_doc,
            &origin_url,
            &reloaded,
            Some("bob@app.example")
        ),
        AutofillResult::Filled {
            origin: "https://app.example".into(),
            username: "bob@app.example".into(),
            username_filled: true,
            password_filled: true,
        }
    );
    assert_eq!(field_value(&multi_doc, "u"), "bob@app.example");
    assert_eq!(field_value(&multi_doc, "p"), "Bob-Secret!");

    // 6. Removal & clear.
    assert!(reloaded.remove("https://app.example", "alice@app.example"));
    assert_eq!(reloaded.remove_origin("https://app.example"), 1);
    assert!(reloaded.list_all().is_empty());
    reloaded.clear_all().unwrap();
    let _ = std::fs::remove_file(&path);
}
