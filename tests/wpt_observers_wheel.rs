//! Integration tests for wheel listener fast-path, scrollable sub-containers,
//! iframe wheel routing, and ResizeObserver/IntersectionObserver scroll behavior.
use ferrum_browser::app::BrowserApp;
use ferrum_layout::Rect;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};

fn data_url(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

fn load_app(html: &str) -> (BrowserApp, PlatformWindow, Rect) {
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(800, 600, Some(&data_url(html)));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        app.tick(&mut win);
        app.render_and_present(&mut win);
        if !app.cur_tab().is_loading() && app.cur_tab().js.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..4 {
        app.tick(&mut win);
        app.render_and_present(&mut win);
    }
    let vp = Rect {
        x: 0.0,
        y: 0.0,
        width: app.cur_tab().viewport_w,
        height: app.cur_tab().viewport_h,
    };
    (app, win, vp)
}

#[test]
fn wheel_without_listeners_scrolls_subcontainer_and_page() {
    let html = r#"<!doctype html><html><body style="margin:0">
        <div id="box" style="width:300px;height:150px;overflow-y:auto">
            <div style="height:400px">inner</div>
        </div>
        <div style="height:2000px">outer</div>
    </body></html>"#;
    let (mut app, mut win, vp) = load_app(html);
    assert!(!app.cur_tab_mut().js.as_mut().unwrap().has_wheel_listener());

    // Wheel inside sub-container scrolls the sub-container first, leaving page at y=0.
    app.cur_tab_mut().scroll_at(vp, 100.0, 80.0, 0.0, 120.0);
    app.tick(&mut win);
    let box_id = app.cur_tab().js.as_ref().unwrap().doc.get_element_by_id("box").unwrap();
    let box_y = app.cur_tab().elem_scroll_y.get(&box_id).copied().unwrap_or(0.0);
    assert!(box_y >= 100.0, "sub-container should scroll, got {box_y}");
    assert!(
        app.cur_tab().scroll_y < 1.0,
        "page should not scroll yet, got {}",
        app.cur_tab().scroll_y
    );

    // Wheel outside sub-container scrolls the outer page.
    app.cur_tab_mut().scroll_at(vp, 500.0, 300.0, 0.0, 180.0);
    app.tick(&mut win);
    assert!(
        app.cur_tab().scroll_y >= 150.0,
        "page should scroll without wheel listeners, got {}",
        app.cur_tab().scroll_y
    );
}

#[test]
fn wheel_with_listeners_dispatches_and_respects_prevent_default() {
    let html = r#"<!doctype html><html><body style="margin:0">
        <div id="passive_box" style="width:300px;height:150px;overflow-y:auto">
            <div style="height:500px">scrollable</div>
        </div>
        <div id="cancel_attr" onwheel="event.preventDefault(); window.__attrHits = (window.__attrHits || 0) + 1;"
             style="width:300px;height:120px">cancel by attr</div>
        <div style="height:2000px">outer</div>
        <script>
            window.__events = [];
            window.__block = false;
            document.getElementById('passive_box').addEventListener('wheel', e => {
                window.__events.push(e.deltaY);
                if (window.__block) e.preventDefault();
            });
        </script>
    </body></html>"#;
    let (mut app, mut win, vp) = load_app(html);
    assert!(app.cur_tab_mut().js.as_mut().unwrap().has_wheel_listener());

    // Non-canceling wheel listener: fires event AND scrolls sub-container via shared PlacedView.
    app.cur_tab_mut().scroll_at(vp, 100.0, 60.0, 0.0, 90.0);
    app.tick(&mut win);
    let box_id = app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .doc
        .get_element_by_id("passive_box")
        .unwrap();
    let box_y = app.cur_tab().elem_scroll_y.get(&box_id).copied().unwrap_or(0.0);
    assert!(
        box_y >= 80.0,
        "non-prevented wheel should scroll sub-container, got {box_y}"
    );
    let seen = {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        let v = js.eval_script("window.__events.join(',')").unwrap();
        js.val_to_string(&v)
    };
    assert_eq!(seen, "90");

    // Canceling wheel listener prevents scrolling.
    app.cur_tab_mut()
        .js
        .as_mut()
        .unwrap()
        .eval_script("window.__block = true;")
        .unwrap();
    let before = app.cur_tab().elem_scroll_y.get(&box_id).copied().unwrap_or(0.0);
    app.cur_tab_mut().scroll_at(vp, 100.0, 60.0, 0.0, 90.0);
    app.tick(&mut win);
    let after = app.cur_tab().elem_scroll_y.get(&box_id).copied().unwrap_or(0.0);
    assert!(
        (after - before).abs() < 0.1,
        "preventDefault must block sub-container scroll"
    );

    // Inline HTML `onwheel` attribute also cancels page scrolling.
    let page_before = app.cur_tab().scroll_y;
    app.cur_tab_mut().scroll_at(vp, 100.0, 200.0, 0.0, 140.0);
    app.tick(&mut win);
    assert!(
        (app.cur_tab().scroll_y - page_before).abs() < 0.1,
        "onwheel attribute preventDefault must block page scroll"
    );
    let attr_hits = {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        let v = js.eval_script("String(window.__attrHits || 0)").unwrap();
        js.val_to_string(&v)
    };
    assert_eq!(attr_hits, "1");
}

#[test]
fn wheel_routes_into_iframe_with_and_without_listeners() {
    let html = r#"<!doctype html><html><body style="margin:0">
        <iframe id="f1" style="width:300px;height:200px;border:0"
                srcdoc="<!doctype html><html><body style='margin:0'><div style='height:1000px'>child</div></body></html>"></iframe>
        <iframe id="f2" style="width:300px;height:200px;border:0"
                srcdoc="<!doctype html><html><body style='margin:0'><div style='height:1000px'>child</div><script>window.addEventListener('wheel', e => { window.__w = (window.__w||0)+1; e.preventDefault(); }, { passive: false });</script></body></html>"></iframe>
        <div style="height:2000px">parent</div>
    </body></html>"#;
    let (mut app, mut win, vp) = load_app(html);

    // Wheel over iframe #f1 (no wheel listeners): scrolls iframe, not parent.
    let parent_before = app.cur_tab().scroll_y;
    app.cur_tab_mut().scroll_at(vp, 100.0, 100.0, 0.0, 120.0);
    app.tick(&mut win);
    assert!(
        (app.cur_tab().scroll_y - parent_before).abs() < 0.1,
        "parent should not scroll while iframe #f1 consumes wheel"
    );

    // Wheel over iframe #f2 (cancels wheel): neither iframe nor parent scrolls.
    let parent_before2 = app.cur_tab().scroll_y;
    app.cur_tab_mut().scroll_at(vp, 400.0, 100.0, 0.0, 120.0);
    app.tick(&mut win);
    assert!(
        (app.cur_tab().scroll_y - parent_before2).abs() < 0.1,
        "parent must not scroll when iframe #f2 calls preventDefault"
    );
}
