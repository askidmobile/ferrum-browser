//! About page (`about:ferrum`), Help page (`about:help`) and the start page
//! footer: project links, the GitHub issue form, menu entries and shortcuts.
use ferrum_browser::{
    app::BrowserApp,
    pages::{REPOSITORY_URL, VERSION, WEBSITE_URL, generate_internal_page},
    storage::BrowserStorage,
    ui::{ActiveFocus, BrowserCommand, ContextMenuAction, MenuPage},
};
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, ReferrerPolicy, Url, url::percent_decode};
use ferrum_platform::{Key, Modifiers, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

fn page_html(name: &str) -> String {
    let storage = BrowserStorage::in_memory();
    let url = format!("about:{name}");
    generate_internal_page(&url, name, &storage, &HttpClient::new(), false).1
}

/// Decodes one `application/x-www-form-urlencoded` field of a query string.
fn field<'a>(query: &'a str, name: &str) -> String {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| {
            String::from_utf8(percent_decode(&value.replace('+', " "))).unwrap()
        })
        .expect("query field")
}

#[test]
fn help_form_submits_title_and_description_as_github_issue_parameters() {
    let html = page_html("help");
    // A plain GET form: it works with script disabled and sends nothing by itself.
    assert!(!html.contains("<script"), "help form must not depend on script");
    let mut rt = JsRuntime::new(
        parse_html(&html),
        Url::parse("about:help").unwrap(),
        HttpClient::new(),
    );
    assert!(rt
        .eval_script("document.querySelector('form').requestSubmit()")
        .is_ok());
    let req = rt.pending_form.take().expect("the form navigates");
    assert_eq!(req.method, "GET");
    // The internal page address never reaches GitHub as a referrer.
    assert_eq!(req.referrer_policy, Some(ReferrerPolicy::NoReferrer));
    let address = req.url.to_string();
    let (action, query) = address.split_once('?').expect("query");
    assert_eq!(action, format!("{REPOSITORY_URL}/issues/new"));
    assert_eq!(field(query, "title"), "");
    let body = field(query, "body");
    // Form values normalise line endings to CRLF; the text itself is intact.
    let platform = body
        .lines()
        .find_map(|line| line.strip_prefix("- ").filter(|v| !v.starts_with("Ferrum Browser")))
        .expect("platform line")
        .to_owned();
    let template = ferrum_browser::i18n::Language::En
        .strings()
        .help_issue_body(VERSION, &platform, "en")
        .replace('\n', "\r\n");
    assert_eq!(body, template);
    assert!(body.contains(&format!("- Ferrum Browser {VERSION}\r\n")));

    // What the user typed is what GitHub shows in its form.
    assert!(rt
        .eval_script(
            r#"
        document.getElementById('issue-title').value = 'Help page & form';
        document.getElementById('issue-body').value += '\n1. Open about:help';
        document.querySelector('form').requestSubmit();
    "#
        )
        .is_ok());
    let req = rt.pending_form.take().expect("the form navigates");
    let address = req.url.to_string();
    let query = address.split_once('?').expect("query").1;
    assert_eq!(field(query, "title"), "Help page & form");
    assert_eq!(
        field(query, "body"),
        format!("{template}\r\n1. Open about:help")
    );
}

struct Harness {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Harness {
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
        let mut h = Self { app, window };
        h.settle();
        h
    }

    fn settle(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "navigation did not settle (url={})",
                self.app.cur_tab().url
            );
            self.app.tick(&mut self.window);
            if self.app.needs_redraw {
                self.app.render_and_present(&mut self.window);
            }
            if !self.app.cur_tab().is_loading() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn eval(&mut self, script: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().expect("js runtime");
        let val = js.eval_script(script).expect("eval");
        let out = js.val_to_string(&val);
        self.app.tick(&mut self.window);
        out
    }

    fn key(&mut self, key: Key, key_code: u32, modifiers: Modifiers, ch: Option<char>) {
        let code = match key {
            Key::Char(c) => format!("Key{}", c.to_ascii_uppercase()),
            _ => format!("{key:?}"),
        };
        self.app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: code.clone(),
                key_code,
                modifiers,
                repeat: false,
            },
            &mut self.window,
        );
        if let Some(c) = ch {
            self.app
                .handle_event(WindowEvent::CharInput(c), &mut self.window);
        }
        self.app.handle_event(
            WindowEvent::KeyUp {
                key,
                code,
                key_code,
                modifiers,
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
        if self.app.needs_redraw {
            self.app.render_and_present(&mut self.window);
        }
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let key = if c == ' ' { Key::Space } else { Key::Char(c) };
            self.key(
                key,
                c.to_ascii_uppercase() as u32,
                Modifiers::default(),
                Some(c),
            );
        }
    }
}

#[test]
fn menu_f1_and_omnibox_open_the_about_and_help_pages() {
    let none = Modifiers::default();
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let mut h = Harness::open("about:home");
    let s = ferrum_browser::i18n::Language::En.strings();

    // The main menu ends with Help (F1) and About.
    h.key(Key::F10, 121, none, None);
    let menu = h.app.context_menu.take().expect("main menu");
    assert_eq!(menu.page, Some(MenuPage::Main));
    assert_eq!(
        menu.items[menu.items.len() - 2..].to_vec(),
        vec![
            (
                s.help_title.to_owned(),
                ContextMenuAction::Browser(BrowserCommand::Library("about:help"))
            ),
            (
                s.about_title.to_owned(),
                ContextMenuAction::Browser(BrowserCommand::Library("about:ferrum"))
            )
        ]
    );
    h.app.context_menu = Some(menu);
    // Enter on the last row opens About in a new tab.
    h.key(Key::End, 35, none, None);
    assert_eq!(
        h.app.context_menu.as_ref().unwrap().selected,
        Some(menu_items(&h).len() - 1)
    );
    h.key(Key::Enter, 13, none, None);
    h.settle();
    assert!(h.app.context_menu.is_none());
    assert_eq!(h.app.tabs.len(), 2);
    assert_eq!(h.app.cur_tab().url.to_string(), "about:ferrum");
    assert_eq!(h.app.cur_tab().title, "About Ferrum");
    assert_eq!(h.app.window_title(), "About Ferrum — Ferrum Browser");
    assert_eq!(
        h.eval("document.documentElement.lang + '|' + document.documentElement.dir"),
        "en|ltr"
    );
    // Rows lead to the project sites, the license and the Help page; only
    // external ones carry the referrer guard.
    assert_eq!(
        h.eval("[...document.querySelectorAll('main a')].map(a => a.getAttribute('href')).join(';')"),
        format!("{WEBSITE_URL};{REPOSITORY_URL};{REPOSITORY_URL}/blob/HEAD/LICENSE;about:help")
    );
    assert_eq!(
        h.eval("[...document.querySelectorAll('main a[rel~=noreferrer]')].map(a => a.getAttribute('href')).join(';')"),
        format!("{WEBSITE_URL};{REPOSITORY_URL};{REPOSITORY_URL}/blob/HEAD/LICENSE")
    );
    assert_eq!(h.eval("document.querySelector('main .row strong').textContent"), VERSION);

    // F1 opens Help in its own tab.
    h.key(Key::F1, 112, none, None);
    h.settle();
    assert_eq!(h.app.tabs.len(), 3);
    assert_eq!(h.app.cur_tab().url.to_string(), "about:help");
    assert_eq!(h.app.cur_tab().title, "Help");
    assert_eq!(
        h.eval(
            "['issue-title','issue-body'].map(id => document.getElementById(id).name + '=' + document.getElementById(id).tagName).join(',')"
        ),
        "title=INPUT,body=TEXTAREA"
    );
    assert!(h
        .eval("document.getElementById('issue-body').value")
        .contains(&format!("Ferrum Browser {VERSION}")));
    // Modifier chords stay free for the page instead of opening more tabs.
    h.key(Key::F1, 112, ctrl, None);
    h.settle();
    assert_eq!(h.app.tabs.len(), 3);

    // The omnibox offers both pages by address and by name.
    for (typed, expected) in [("about:he", "about:help"), ("about:fer", "about:ferrum")] {
        h.key(Key::Char('l'), 76, ctrl, None);
        h.type_text(typed);
        assert!(
            h.app.suggestions.iter().any(|(_, url)| url == expected),
            "{typed}: {:?}",
            h.app.suggestions
        );
    }
    assert_eq!(h.app.focus, ActiveFocus::Omnibox);
}

fn menu_items(h: &Harness) -> Vec<(String, ContextMenuAction)> {
    h.app.context_menu.as_ref().unwrap().items.clone()
}

#[test]
fn start_page_footer_links_are_real_links_and_internal_ones_stay_internal() {
    let mut h = Harness::open("about:home");
    assert_eq!(
        h.eval(
            "[...document.querySelectorAll('footer a')].map(a => a.textContent + ' ' + a.getAttribute('href')).join(';')"
        ),
        format!(
            "Ferrum Browser {VERSION} about:ferrum;askid.tech {WEBSITE_URL};GitHub {REPOSITORY_URL}"
        )
    );
    assert_eq!(
        h.eval(
            "[...document.querySelectorAll('footer a[rel~=noreferrer]')].map(a => a.getAttribute('href')).join(';')"
        ),
        format!("{WEBSITE_URL};{REPOSITORY_URL}")
    );
    // The footer closes the document and keeps its place at the bottom.
    let footer = h.eval(
        "document.body.lastElementChild.tagName + '|' + document.querySelector('footer').getBoundingClientRect().height",
    );
    let (tag, height) = footer.split_once('|').expect("tag|height");
    assert_eq!(tag, "FOOTER");
    assert_eq!(height.parse::<f32>().unwrap_or(0.), 48.);
}
