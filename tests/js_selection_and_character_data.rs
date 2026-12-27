//! T-008b: live Selection/Range and CharacterData editing primitives used by
//! VisualEditor and ordinary content editing.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, wrap_dom_node};
use ferrum_net::{HttpClient, Url};

fn runtime(html: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(html),
        Url::parse("https://example.test/app/").unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, source: &str) -> String {
    let value = rt
        .eval_script(source)
        .unwrap_or_else(|e| panic!("JS error: {e}\nSource:\n{source}"));
    rt.val_to_string(&value)
}

fn page() -> JsRuntime {
    runtime(
        r#"<!doctype html><html><body><div id="root">
            <p id="p">Hello <b id="b">world</b>!</p>
            <p id="q">Second <i>line</i></p>
        </div></body></html>"#,
    )
}

#[test]
fn selection_is_live_singleton_and_supports_range_api() {
    let mut rt = page();
    let out = eval(
        &mut rt,
        r#"
        const sel = window.getSelection(), sel2 = document.getSelection();
        const p = document.getElementById('p');
        const text = p.firstChild;
        const out = [];
        out.push(sel === sel2, sel instanceof Selection,
            Object.prototype.toString.call(sel) === '[object Selection]',
            sel.anchorNode === null, sel.anchorOffset, sel.focusNode === null,
            sel.focusOffset, sel.isCollapsed, sel.rangeCount, sel.type, sel.toString());

        sel.selectAllChildren(p);
        out.push(sel.rangeCount, sel.anchorNode === p, sel.anchorOffset,
            sel.focusNode === p, sel.focusOffset, sel.isCollapsed, sel.type, sel.toString());
        const range = sel.getRangeAt(0);
        out.push(range instanceof Range, range === sel.getRangeAt(0),
            range.startContainer === p, range.startOffset,
            range.endContainer === p, range.endOffset, range.toString());

        let names = [];
        try { sel.getRangeAt(1); } catch (e) { names.push(e.name); }
        try { sel.getRangeAt(); } catch (e) { names.push(e.name); }
        out.push(names.join(','));

        sel.collapse(text, 2);
        out.push(sel.anchorNode === text, sel.anchorOffset, sel.focusNode === text,
            sel.focusOffset, sel.isCollapsed, sel.type, sel.rangeCount, sel.toString(),
            range.startContainer === p, range.endOffset);

        sel.setBaseAndExtent(text, 1, text, 5);
        out.push(sel.anchorNode === text, sel.anchorOffset, sel.focusNode === text,
            sel.focusOffset, sel.isCollapsed, sel.type, sel.toString());
        sel.collapseToStart();
        out.push(sel.anchorOffset, sel.focusOffset, sel.isCollapsed, sel.type);
        sel.setBaseAndExtent(text, 1, text, 5);
        sel.collapseToEnd();
        out.push(sel.anchorOffset, sel.focusOffset, sel.isCollapsed, sel.type);

        sel.setBaseAndExtent(text, 5, text, 1);
        out.push(sel.anchorOffset, sel.focusOffset, sel.type, sel.isCollapsed, sel.toString());

        sel.removeAllRanges();
        out.push(sel.rangeCount, sel.anchorNode === null, sel.isCollapsed, sel.type, sel.toString());
        names = [];
        try { sel.collapseToStart(); } catch (e) { names.push(e.name); }
        try { sel.collapseToEnd(); } catch (e) { names.push(e.name); }
        try { sel.getRangeAt(0); } catch (e) { names.push(e.name); }
        out.push(names.join(','));

        sel.collapse(p, 0);
        sel.collapse(null);
        out.push(sel.rangeCount, sel.anchorNode === null);
        sel.collapse(undefined, 0);
        out.push(sel.rangeCount);
        sel.collapse(p, 0);
        sel.setPosition(text, 3);
        out.push(sel.anchorNode === text, sel.anchorOffset, sel.isCollapsed, sel.type);

        sel.setBaseAndExtent(text, 1, text, 1);
        sel.extend(text, 4);
        out.push(sel.anchorNode === text, sel.anchorOffset, sel.focusNode === text,
            sel.focusOffset, sel.type, sel.isCollapsed, sel.toString());
        sel.setBaseAndExtent(text, 4, text, 4);
        sel.extend(text, 1);
        out.push(sel.anchorOffset, sel.focusOffset, sel.type, sel.toString());
        sel.removeAllRanges();
        names = [];
        try { sel.extend(text, 0); } catch (e) { names.push(e.name); }
        out.push(names.join(','));
        const detachedText = document.createTextNode('detached');
        sel.setBaseAndExtent(text, 1, text, 4);
        sel.extend(detachedText, 0);
        out.push(sel.anchorOffset, sel.focusOffset, sel.toString());
        sel.collapse(detachedText, 0);
        out.push(sel.anchorOffset, sel.toString());
        sel.selectAllChildren(document.createElement('div'));
        out.push(sel.anchorOffset, sel.toString());

        sel.removeAllRanges();
        const r = document.createRange();
        r.setStart(text, 1);
        r.setEnd(text, 4);
        sel.addRange(r);
        out.push(sel.rangeCount, sel.getRangeAt(0) === r, sel.anchorOffset,
            sel.focusOffset, sel.toString());
        r.setStart(text, 0);
        out.push(sel.anchorOffset, sel.focusOffset, sel.toString());
        r.setEnd(text, 2);
        out.push(sel.anchorOffset, sel.focusOffset, sel.toString());
        const r2 = document.createRange();
        r2.selectNodeContents(p);
        sel.addRange(r2);
        out.push(sel.rangeCount, sel.toString());
        names = [];
        try { sel.removeRange(r2); } catch (e) { names.push(e.name); }
        out.push(names.join(','));
        sel.removeRange(r);
        out.push(sel.rangeCount, sel.isCollapsed, sel.type);

        const detached = document.createElement('span');
        detached.textContent = 'x';
        const dr = document.createRange();
        dr.selectNodeContents(detached);
        sel.addRange(dr);
        out.push(sel.rangeCount);

        sel.setBaseAndExtent(text, 0, text, 5);
        out.push(sel.containsNode(text), sel.containsNode(text, true),
            sel.containsNode(p), sel.containsNode(p, true),
            sel.containsNode(document.getElementById('b')),
            sel.containsNode(document.getElementById('b'), true),
            sel.containsNode(document.getElementById('q'), true));
        sel.selectAllChildren(p);
        out.push(sel.containsNode(text), sel.containsNode(p),
            sel.containsNode(document.getElementById('b')));

        names = [];
        const doctype = document.doctype;
        try { sel.collapse(doctype, 0); } catch (e) { names.push(e.name); }
        try { sel.selectAllChildren(doctype); } catch (e) { names.push(e.name); }
        try { sel.collapse(text, 100); } catch (e) { names.push(e.name); }
        try { sel.setBaseAndExtent(text, 100, text, 0); } catch (e) { names.push(e.name); }
        try { sel.setBaseAndExtent(text, 0, text, 100); } catch (e) { names.push(e.name); }
        out.push(names.join(','));
        out.push(typeof Object.getOwnPropertyDescriptor(Selection.prototype, 'anchorNode').get,
            typeof Object.getOwnPropertyDescriptor(Selection.prototype, 'isCollapsed').get);
        let ctorErr = '';
        try { new Selection(); } catch (e) { ctorErr = e.name; }
        out.push(ctorErr);
        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            // initial empty selection / singleton
            "true|true|true|true|0|true|0|true|0|None|",
            // selectAllChildren
            "1|true|0|true|3|false|Range|Hello world!",
            // getRangeAt live range
            "true|true|true|0|true|3|Hello world!",
            // getRangeAt errors
            "IndexSizeError,TypeError",
            // collapse caret and previous Range wrapper stays on old range
            "true|2|true|2|true|Caret|1||true|3",
            // setBaseAndExtent forward
            "true|1|true|5|false|Range|ello",
            // collapseToStart
            "1|1|true|Caret",
            // collapseToEnd
            "5|5|true|Caret",
            // reversed direction
            "5|1|Range|false|ello",
            // removeAllRanges
            "0|true|true|None|",
            // empty errors
            "InvalidStateError,InvalidStateError,IndexSizeError",
            // collapse(null) and undefined behave as removeAllRanges
            "0|true",
            "0",
            // setPosition alias
            "true|3|true|Caret",
            // extend forward
            "true|1|true|4|Range|false|ell",
            // extend backward
            "4|1|Range|ell",
            // extend on empty selection
            "InvalidStateError",
            // detached extend/collapse/selectAllChildren abort
            "1|4|ell",
            "1|ell",
            "1|ell",
            // addRange adopts the live Range object
            "1|true|1|4|ell",
            // mutating the shared Range updates the live Selection
            "0|4|Hell",
            "0|2|He",
            // second addRange ignored
            "1|He",
            // removeRange wrong / right
            "NotFoundError",
            "0|true|None",
            // detached addRange aborted
            "0",
            // containsNode whole and partial
            "false|true|false|true|false|false|false",
            // selectAllChildren p contains all descendants
            "true|true|true",
            // collapse/selectAllChildren/setBaseAndExtent exceptions
            "InvalidNodeTypeError,InvalidNodeTypeError,IndexSizeError,IndexSizeError,IndexSizeError",
            // prototype getters & illegal constructor
            "function|function",
            "TypeError",
        ]
        .join("|")
    );
}

#[test]
fn selectionchange_is_trusted_task_queued_and_coalesced() {
    let mut rt = page();
    eval(
        &mut rt,
        r#"
        window.__events = [];
        document.addEventListener('selectionchange', e => {
            window.__events.push([e.type, e.isTrusted, e.bubbles, e.cancelable,
                e.target === document].join(':'));
        });
        window.__sel = window.getSelection();
        const p = document.getElementById('p');
        window.__sel.collapse(p, 1);
        window.__sel.removeAllRanges();
        window.__sel.collapse(p, 2);
        "#,
    );
    // Selection API schedules selectionchange as a task, not a microtask:
    // the microtask checkpoint must not deliver it, only a later task does.
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__events.length"), "0");
    assert!(rt.has_pending_selectionchange());
    assert!(rt.tick_timers_and_raf());
    assert_eq!(
        eval(&mut rt, "window.__events.join('|')"),
        "selectionchange:true:false:false:true"
    );
    assert!(!rt.has_pending_selectionchange());
    eval(&mut rt, "window.__events.length = 0");
    eval(
        &mut rt,
        r#"
        (() => {
            const text = document.getElementById('p').firstChild;
            window.__sel.setBaseAndExtent(text, 1, text, 4);
        })();
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__events.length"), "0");
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "window.__events.length"), "1");
    eval(&mut rt, "window.__events.length = 0");

    // CharacterData mutations adjust the selection range and coalesce pending
    // notifications into one event.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const text = document.getElementById('p').firstChild;
                text.insertData(0, 'Z');
                text.appendData('Q');
                return [window.__sel.anchorOffset, window.__sel.focusOffset,
                    window.__sel.toString(), text.data].join('|');
            })();
            "#
        ),
        "2|5|ell|ZHello Q"
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__events.length"), "0");
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "window.__events.length"), "1");
    eval(&mut rt, "window.__events.length = 0");

    // Removing a node containing the selection moves it to the parent boundary
    // and schedules another event.
    eval(
        &mut rt,
        r#"
        (() => {
            const p = document.getElementById('p');
            const b = document.getElementById('b');
            window.__sel.setBaseAndExtent(b.firstChild, 1, b.firstChild, 4);
        })();
        "#,
    );
    rt.tick_timers_and_raf();
    eval(
        &mut rt,
        r#"
        (() => {
            window.__events.length = 0;
            const p = document.getElementById('p');
            p.removeChild(document.getElementById('b'));
        })();
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__events.length"), "0");
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            "(() => { const p = document.getElementById('p'); return [window.__events.length, window.__sel.anchorNode === p, window.__sel.anchorOffset, window.__sel.isCollapsed, window.__sel.toString()].join('|'); })()"
        ),
        "1|true|1|true|"
    );

    // A listener that changes the selection queues another task but never
    // recurses synchronously into the current dispatch.
    eval(
        &mut rt,
        r#"
        (() => {
            window.__events.length = 0;
            window.__nested = false;
            const p = document.getElementById('p');
            document.addEventListener('selectionchange', () => {
                if (!window.__nested) {
                    window.__nested = true;
                    window.__sel.collapse(p.firstChild, 0);
                }
            });
            window.__sel.setBaseAndExtent(p.firstChild, 1, p.firstChild, 2);
        })();
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__events.length"), "0");
    rt.tick_timers_and_raf();
    // Exactly one `selectionchange` per outer tick: the listener's own
    // collapse queues the next task instead of re-entering this tick.
    assert_eq!(eval(&mut rt, "window.__events.length"), "1");
    assert_eq!(eval(&mut rt, "window.__sel.anchorOffset"), "0");
    assert_eq!(eval(&mut rt, "window.__sel.focusOffset"), "0");
    assert_eq!(eval(&mut rt, "window.__sel.isCollapsed"), "true");
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            "[window.__events.length, window.__sel.anchorOffset, window.__sel.focusOffset, window.__sel.isCollapsed].join('|')"
        ),
        "2|0|0|true"
    );

    // Mutating the Range returned by getRangeAt is a Selection boundary change
    // and schedules selectionchange as well.
    eval(
        &mut rt,
        r#"
        (() => {
            window.__events.length = 0;
            const p = document.getElementById('p');
            const live = window.__sel.getRangeAt(0);
            live.setStart(p.firstChild, 1);
        })();
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__events.length"), "0");
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            "[window.__events.length, window.__sel.anchorOffset, window.__sel.focusOffset, window.__sel.isCollapsed].join('|')"
        ),
        "1|1|1|true"
    );
}

#[test]
fn stale_and_reused_dom_slots_do_not_alias_selection_or_character_data() {
    let mut rt = runtime("<!doctype html><html><body></body></html>");
    let body = rt.doc.body().unwrap();
    let old = rt.doc.create_text("old");
    let stale = wrap_dom_node(&mut rt, old);
    assert_eq!(rt.doc.free_subtree(old), vec![old]);
    let fresh = rt.doc.create_text("fresh");
    assert_eq!(fresh.slot(), old.slot());
    assert_ne!(fresh, old);
    assert!(!rt.doc.contains(old));
    rt.doc.append_child(body, fresh);
    rt.set_global("staleNode", stale);
    let fresh_wrapper = wrap_dom_node(&mut rt, fresh);
    rt.set_global("freshNode", fresh_wrapper);
    let out = eval(
        &mut rt,
        r#"
        (() => {
            const sel = window.getSelection();
            const out = [];
            const names = [];
            try { sel.collapse(staleNode, 0); } catch (e) { names.push(e.name); }
            try { sel.containsNode(staleNode); } catch (e) { names.push(e.name); }
            try { sel.extend(staleNode, 0); } catch (e) { names.push(e.name); }
            try { sel.selectAllChildren(staleNode); } catch (e) { names.push(e.name); }
            try { staleNode.appendData('x'); } catch (e) { names.push(e.name); }
            try { staleNode.splitText(0); } catch (e) { names.push(e.name); }
            try { staleNode.normalize(); } catch (e) { names.push(e.name); }
            out.push(names.join(','));
            sel.setBaseAndExtent(freshNode, 0, freshNode, 5);
            out.push(sel.rangeCount, sel.anchorNode === freshNode, sel.toString(),
                freshNode.data, staleNode === freshNode);
            return out.join('|');
        })();
        "#,
    );
    assert_eq!(
        out,
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError|1|true|fresh|fresh|false"
    );
    rt.drain_microtasks();
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            "[window.getSelection().toString(), freshNode.data, staleNode === freshNode].join('|')"
        ),
        "fresh|fresh|false"
    );
    assert!(rt.doc.contains(fresh));
}

#[test]
fn gc_resets_stale_range_slots_without_aliasing_reused_nodes() {
    let mut rt = runtime("<!doctype html><html><body><p id='p'>keep</p></body></html>");
    let junk = rt.doc.create_text("junk");
    let junk_wrapper = wrap_dom_node(&mut rt, junk);
    rt.set_global("junkNode", junk_wrapper);
    eval(
        &mut rt,
        r#"
        (() => {
            window.__staleRange = document.createRange();
            window.__staleRange.selectNodeContents(junkNode);
        })();
        "#,
    );
    assert_eq!(rt.doc.free_subtree(junk), vec![junk]);
    let reuse = rt.doc.create_text("fresh");
    assert_eq!(reuse.slot(), junk.slot());
    assert_ne!(reuse, junk);
    let p = rt.doc.get_element_by_id("p").unwrap();
    rt.doc.append_child(p, reuse);
    let reuse_wrapper = wrap_dom_node(&mut rt, reuse);
    rt.set_global("freshNode", reuse_wrapper);
    rt.collect_garbage();
    assert!(!rt.doc.contains(junk));
    assert!(rt.doc.contains(reuse));
    for range in &rt.ranges {
        assert!(
            rt.doc.contains(range.start_container) && rt.doc.contains(range.end_container),
            "stale NodeId left in rt.ranges: {:?} -> {:?}",
            range.start_container,
            range.end_container
        );
    }
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const r = window.__staleRange;
                return [r.startContainer === document, r.endContainer === document,
                    r.toString(), freshNode.data, r.startContainer === freshNode].join('|');
            })();
            "#
        ),
        "true|true||fresh|false"
    );
}

#[test]
fn gc_clears_stale_selection_and_range_references() {
    let mut rt = runtime("<!doctype html><html><body><p id='p'>keep</p></body></html>");
    eval(
        &mut rt,
        r#"
        (() => {
            window.__sel = window.getSelection();
            const p = document.getElementById('p');
            window.__sel.selectAllChildren(p);
            window.__oldRange = window.__sel.getRangeAt(0);
        })();
        "#,
    );
    let p = rt.doc.get_element_by_id("p").unwrap();
    // Simulate an untracked teardown freeing the selected subtree's arena slots.
    rt.doc.detach(p);
    let freed = rt.doc.free_subtree(p);
    assert!(!freed.is_empty());
    assert!(!rt.doc.contains(p));
    let reuse = rt.doc.create_text("fresh");
    assert!(freed.iter().any(|id| id.slot() == reuse.slot()));
    rt.collect_garbage();
    for range in &rt.ranges {
        assert!(
            rt.doc.contains(range.start_container) && rt.doc.contains(range.end_container),
            "stale NodeId left in rt.ranges: {:?} -> {:?}",
            range.start_container,
            range.end_container
        );
    }
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => [
                window.__sel.rangeCount,
                window.__sel.anchorNode === null,
                window.__sel.type,
                window.__oldRange.startContainer === document,
                window.__oldRange.endContainer === document,
                window.__oldRange.toString(),
            ].join('|'))();
            "#
        ),
        "0|true|None|true|true|"
    );
}

#[test]
fn selection_singleton_and_range_survive_garbage_collection() {
    let mut rt = page();
    eval(
        &mut rt,
        r#"
        (() => {
            const p = document.getElementById('p');
            window.getSelection().setBaseAndExtent(p.firstChild, 1, p.firstChild, 4);
        })();
        "#,
    );
    rt.drain_microtasks();
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => {
                const s = window.getSelection();
                return [s === document.getSelection(), s.rangeCount, s.anchorOffset,
                    s.focusOffset, s.toString(), s.getRangeAt(0) instanceof Range].join('|');
            })();
            "#
        ),
        "true|1|1|4|ell|true"
    );
    rt.collect_garbage();
    assert_eq!(
        eval(&mut rt, "window.getSelection().toString()"),
        "ell"
    );
}

#[test]
fn character_data_methods_adjust_live_ranges_and_notify_observers() {
    let mut rt = runtime("<!doctype html><html><body><div id='host'></div></body></html>");
    let out = eval(
        &mut rt,
        r#"
        const host = document.getElementById('host');
        const t = document.createTextNode('hello world');
        host.appendChild(t);
        const out = [];
        out.push(t.length, t.data, t instanceof Text, t instanceof CharacterData,
            t.nodeType, t.nodeName);
        out.push(t.substringData(0, 5), t.substringData(6, 100), t.substringData(11, 0),
            t.substringData(5, 1));
        let names = [];
        try { t.substringData(12, 0); } catch (e) { names.push(e.name); }
        try { t.substringData(-1, 0); } catch (e) { names.push(e.name); }
        try { t.insertData(12, 'x'); } catch (e) { names.push(e.name); }
        try { t.deleteData(12, 0); } catch (e) { names.push(e.name); }
        try { t.replaceData(12, 0, 'x'); } catch (e) { names.push(e.name); }
        out.push(names.join(','));

        const r = document.createRange();
        r.setStart(t, 2);
        r.setEnd(t, 6);
        t.appendData('!!');
        out.push(t.data, r.startOffset, r.endOffset);
        t.insertData(0, 'XX');
        out.push(t.data, r.startOffset, r.endOffset);
        t.deleteData(2, 5);
        out.push(t.data, r.startOffset, r.endOffset);
        r.setStart(t, 2);
        r.setEnd(t, 3);
        t.replaceData(4, 4, 'OR');
        out.push(t.data, r.startOffset, r.endOffset, r.toString());

        const t2 = document.createTextNode('abcdef');
        host.appendChild(t2);
        const r2 = document.createRange();
        r2.setStart(t2, 1);
        r2.setEnd(t2, 5);
        t2.replaceData(2, 2, 'ZZZ');
        out.push(t2.data, r2.startOffset, r2.endOffset, r2.toString());

        const c = document.createComment('comment');
        host.appendChild(c);
        c.appendData('!');
        c.insertData(0, '>');
        c.deleteData(1, 1);
        out.push(c.data, c.length, c.substringData(0, 4));

        window.__records = [];
        const obs = new MutationObserver(records => {
            for (const r of records)
                window.__records.push([r.type, r.target.nodeType, r.oldValue].join(':'));
        });
        obs.observe(host, {childList: true, characterData: true,
            characterDataOldValue: true, subtree: true});
        t2.appendData('?');
        t2.data = 'xy';
        t2.textContent = 'xyz';
        t2.nodeValue = null;
        out.push(t2.data, t2.length);
        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            "11|hello world|true|true|3|#text",
            "hello|world|| ",
            "IndexSizeError,IndexSizeError,IndexSizeError,IndexSizeError,IndexSizeError",
            "hello world!!|2|6",
            "XXhello world!!|4|8",
            "XX world!!|2|3",
            "XX wOR!!|2|3| ",
            "abZZZef|1|6|bZZZe",
            ">omment!|8|>omm",
            "|0",
        ]
        .join("|")
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__records.join('|')"),
        [
            // append '?' oldValue "abZZZef"
            "characterData:3:abZZZef",
            // data = 'xy' oldValue "abZZZef?"
            "characterData:3:abZZZef?",
            // textContent = 'xyz' oldValue "xy"
            "characterData:3:xy",
            // nodeValue = null oldValue "xyz"
            "characterData:3:xyz",
        ]
        .join("|")
    );
}

#[test]
fn split_text_and_normalize_update_live_structure_and_observers() {
    let mut rt = runtime("<!doctype html><html><body><div id='host'></div></body></html>");
    let out = eval(
        &mut rt,
        r#"
        const host = document.getElementById('host');
        const out = [];
        const normalizedDocument = document.normalize();
        window.__records = [];
        const obs = new MutationObserver(records => {
            for (const r of records) {
                window.__records.push([r.type, r.target.nodeName, r.oldValue,
                    r.addedNodes.length, r.removedNodes.length].join(':'));
            }
        });

        const p = document.createElement('p');
        host.appendChild(p);
        const text = document.createTextNode('helloworld');
        p.appendChild(text);
        obs.observe(p, {childList: true, characterData: true,
            characterDataOldValue: true, subtree: true});
        const range = document.createRange();
        range.setStart(text, 2);
        range.setEnd(text, 7);
        const parentRange = document.createRange();
        parentRange.setStart(p, 1);
        parentRange.setEnd(p, 1);
        const right = text.splitText(5);
        out.push(text.data, right.data, right instanceof Text,
            right.previousSibling === text, text.nextSibling === right,
            p.childNodes.length, p.textContent,
            range.startContainer === text, range.startOffset,
            range.endContainer === right, range.endOffset, range.toString(),
            parentRange.startOffset, parentRange.endOffset);
        let names = [];
        try { text.splitText(100); } catch (e) { names.push(e.name); }
        try { text.splitText(); } catch (e) { names.push(e.name); }
        out.push(names.join(','));
        const detached = document.createTextNode('xy');
        const detachedRight = detached.splitText(1);
        out.push(detached.data, detachedRight.data,
            detached.parentNode === null, detachedRight.parentNode === null);

        const div = document.createElement('div');
        host.appendChild(div);
        const x = document.createTextNode('ab');
        const y = document.createTextNode('cd');
        div.append(x, y);
        obs.observe(div, {childList: true, characterData: true,
            characterDataOldValue: true, subtree: true});
        const r1 = document.createRange();
        r1.setStart(x, 1);
        r1.setEnd(x, 2);
        const r2 = document.createRange();
        r2.setStart(y, 0);
        r2.setEnd(y, 1);
        div.normalize();
        // normalize merges into the *first* Text node and keeps live ranges
        // attached to it.
        out.push(div.childNodes.length, div.firstChild === x, x.data,
            y.parentNode === null,
            r1.startContainer === x, r1.startOffset, r1.endOffset,
            r2.startContainer === x, r2.startOffset, r2.endOffset, r2.toString());

        const eHost = document.createElement('section');
        host.appendChild(eHost);
        const keep = document.createTextNode('keep');
        const empty = document.createTextNode('');
        eHost.append(empty, keep);
        obs.observe(eHost, {childList: true, characterData: true,
            characterDataOldValue: true, subtree: true});
        const re = document.createRange();
        re.setStart(empty, 0);
        re.setEnd(empty, 0);
        eHost.normalize();
        out.push(eHost.childNodes.length, eHost.firstChild === keep,
            empty.parentNode === null, re.startContainer === eHost,
            re.startOffset, re.collapsed);

        const nested = document.createElement('div');
        const span = document.createElement('span');
        const n1 = document.createTextNode('one');
        const n2 = document.createTextNode('two');
        span.append(n1, n2);
        nested.append(span);
        host.appendChild(nested);
        obs.observe(nested, {childList: true, characterData: true,
            characterDataOldValue: true, subtree: true});
        nested.normalize();
        out.push(span.childNodes.length, span.textContent,
            span.firstChild === n1, normalizedDocument === undefined);
        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            "hello|world|true|true|true|2|helloworld|true|2|true|2|llowo|2|2",
            "IndexSizeError,TypeError",
            "x|y|true|true",
            "1|true|abcd|true|true|1|2|true|2|3|c",
            "1|true|true|true|0|true",
            "1|onetwo|true|true",
        ]
        .join("|")
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__records.join('|')"),
        [
            // splitText: insert new node first, then replace data on original
            "childList:P::1:0",
            "characterData:#text:helloworld:0:0",
            // normalize div: append y into x, remove y
            "characterData:#text:ab:0:0",
            "childList:DIV::0:1",
            // normalize eHost: remove empty text
            "childList:SECTION::0:1",
            // nested normalize: merge n2 into n1, remove n2
            "characterData:#text:one:0:0",
            "childList:SPAN::0:1",
        ]
        .join("|")
    );
}

#[test]
fn normalize_preserves_first_node_moves_ranges_and_skips_cdata_and_self() {
    let mut rt = runtime("<!doctype html><html><body></body></html>");
    let out = eval(
        &mut rt,
        r#"
        const out = [];

        // Ranges in a merged right-hand node move to the first node at
        // previous_len + offset; ranges at (parent, node index) become
        // (previous, previous_len).
        const df = document.createDocumentFragment();
        const t1 = document.createTextNode('Hello, world');
        df.appendChild(t1);
        t1.splitText(5);
        const r = document.createRange();
        r.selectNode(t1);
        df.normalize();
        out.push(df.childNodes.length, df.firstChild === t1, t1.data, r.toString());

        const df2 = document.createDocumentFragment();
        const s1 = document.createTextNode('Hello, world');
        df2.appendChild(s1);
        const s2 = s1.splitText(7);
        const r2 = document.createRange();
        r2.selectNode(s2);
        df2.normalize();
        out.push(df2.childNodes.length, df2.firstChild === s1, s1.data,
            r2.startContainer === s1, r2.startOffset, r2.toString());

        // A Text node's normalize() only processes its descendants, so it
        // never removes itself.
        const holder = document.createElement('div');
        const loneEmpty = document.createTextNode('');
        holder.appendChild(loneEmpty);
        loneEmpty.normalize();
        out.push(holder.childNodes.length, holder.firstChild === loneEmpty);
        holder.normalize();
        out.push(holder.childNodes.length);

        // normalize() skips CDATASection nodes: they are neither merged with
        // Text nor removed when empty.
        const xml = new Document();
        const root = xml.createElement('div');
        const a = xml.createTextNode('a');
        const c0 = xml.createCDATASection('');
        const b = xml.createTextNode('b');
        const c1 = xml.createCDATASection('x');
        const empty = xml.createTextNode('');
        const e = xml.createTextNode('e');
        root.append(a, c0, b, c1, empty, e);
        root.normalize();
        out.push(root.childNodes.length, root.childNodes[0] === a,
            root.childNodes[1] === c0, root.childNodes[2] === b,
            root.childNodes[3] === c1, root.childNodes[4] === e,
            a.data, c0.data, b.data, c1.data, e.data, empty.parentNode === null);

        // Empty Text nodes are removed anywhere in the subtree, including
        // between non-empty ones, without touching their neighbours' data.
        const div = document.createElement('div');
        const x = div.appendChild(document.createTextNode(''));
        const y = div.appendChild(document.createTextNode('a'));
        const z = div.appendChild(document.createTextNode(''));
        div.normalize();
        out.push(div.childNodes.length, div.firstChild === y, x.parentNode === null,
            z.parentNode === null, y.data);

        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            "1|true|Hello, world|Hello",
            "1|true|Hello, world|true|7|world",
            "1|true",
            "0",
            "5|true|true|true|true|true|a||b|x|e|true",
            "1|true|true|true|a",
        ]
        .join("|")
    );
}

#[test]
fn repeated_get_range_at_and_collapse_bounds_and_reclaims_range_slots() {
    let mut rt = page();
    let script = r#"
        (() => {
            const sel = window.getSelection();
            const text = document.getElementById('p').firstChild;
            for (let i = 0; i < 64; i++) {
                sel.collapse(text, i % 5);
                sel.getRangeAt(0);
            }
            return sel.rangeCount;
        })();
    "#;
    assert_eq!(eval(&mut rt, script), "1");
    let peak = rt.ranges.len();
    rt.collect_garbage();
    let after_gc = rt.ranges.len();
    // Only the selection's own live range slot survives compaction.
    assert_eq!(
        after_gc, 1,
        "rt.ranges kept {after_gc} slots (peak {peak}) after GC; expected exactly the selection's range"
    );
    for _ in 0..8 {
        eval(&mut rt, script);
        rt.collect_garbage();
        assert_eq!(
            rt.ranges.len(),
            1,
            "rt.ranges grew after repeated collapse/getRangeAt cycles"
        );
    }
    for range in &rt.ranges {
        assert!(
            rt.doc.contains(range.start_container) && rt.doc.contains(range.end_container),
            "stale NodeId left in rt.ranges: {:?} -> {:?}",
            range.start_container,
            range.end_container
        );
    }
    // A Range wrapper still held by script keeps its own live range across
    // GC and selection changes.
    eval(
        &mut rt,
        r#"
        (() => {
            const sel = window.getSelection();
            const text = document.getElementById('p').firstChild;
            sel.collapse(text, 1);
            window.__held = sel.getRangeAt(0);
            sel.collapse(text, 4);
        })();
        "#,
    );
    rt.collect_garbage();
    // One slot for the held Range wrapper plus the selection's own range.
    assert_eq!(rt.ranges.len(), 2);
    assert_eq!(
        eval(
            &mut rt,
            r#"
            (() => [
                window.__held.startContainer === document.getElementById('p').firstChild,
                window.__held.startOffset, window.__held.endOffset,
                window.getSelection().anchorOffset,
            ].join('|'))();
            "#
        ),
        "true|1|1|4"
    );
}

#[test]
fn select_all_children_and_point_predicates_follow_spec() {
    let mut rt = page();
    let out = eval(
        &mut rt,
        r#"
        const p = document.getElementById('p');
        const text = p.firstChild;
        const sel = window.getSelection();
        const out = [];
        sel.selectAllChildren(text);
        out.push(sel.rangeCount, sel.anchorNode === text, sel.anchorOffset,
            sel.focusNode === text, sel.focusOffset, sel.isCollapsed, sel.toString());
        sel.selectAllChildren(p);
        out.push(sel.anchorOffset, sel.focusOffset);
        const r = document.createRange();
        r.setStart(text, 1);
        r.setEnd(text, 4);
        const names = [];
        try { r.isPointInRange(document.doctype, 0); } catch (e) { names.push(e.name); }
        try { r.comparePoint(document.doctype, 100); } catch (e) { names.push(e.name); }
        out.push(names.join(','));
        const detached = document.createTextNode('x');
        out.push(r.isPointInRange(detached, 100));
        let cmp = '';
        try { r.comparePoint(detached, 100); } catch (e) { cmp = e.name; }
        out.push(cmp);
        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            "1|true|0|true|0|true|",
            "0|3",
            "InvalidNodeTypeError,InvalidNodeTypeError",
            "false",
            "WrongDocumentError",
        ]
        .join("|")
    );
}

#[test]
fn range_point_and_node_predicates_follow_dom_semantics() {
    let mut rt = page();
    let out = eval(
        &mut rt,
        r#"
        const p = document.getElementById('p');
        const text = p.firstChild;
        const b = document.getElementById('b');
        const bt = b.firstChild;
        const q = document.getElementById('q');
        const r = document.createRange();
        r.setStart(text, 1);
        r.setEnd(text, 4);
        const out = [];
        out.push(r.comparePoint(text, 0), r.comparePoint(text, 1),
            r.comparePoint(text, 2), r.comparePoint(text, 4),
            r.comparePoint(text, 6), r.comparePoint(b, 0),
            r.comparePoint(q, 0));
        const detached = document.createTextNode('detached');
        let names = [];
        try { r.comparePoint(detached, 0); } catch (e) { names.push(e.name); }
        try { r.comparePoint(document.doctype, 0); } catch (e) { names.push(e.name); }
        try { r.comparePoint(text, 100); } catch (e) { names.push(e.name); }
        out.push(names.join(','));

        out.push(r.isPointInRange(text, 0), r.isPointInRange(text, 1),
            r.isPointInRange(text, 2), r.isPointInRange(text, 4),
            r.isPointInRange(text, 6), r.isPointInRange(b, 0),
            r.isPointInRange(q, 0), r.isPointInRange(detached, 0));
        names = [];
        try { r.isPointInRange(text, 100); } catch (e) { names.push(e.name); }
        out.push(names.join(','));

        out.push(r.intersectsNode(text), r.intersectsNode(p),
            r.intersectsNode(b), r.intersectsNode(q),
            r.intersectsNode(detached), r.intersectsNode(document));

        r.setStart(text, 2);
        r.setEnd(bt, 2);
        out.push(r.intersectsNode(text), r.intersectsNode(b),
            r.intersectsNode(p), r.intersectsNode(q));
        r.collapse(true);
        out.push(r.intersectsNode(text), r.intersectsNode(p),
            r.intersectsNode(b), r.intersectsNode(q));
        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            "-1|0|0|0|1|1|1",
            "WrongDocumentError,InvalidNodeTypeError,IndexSizeError",
            "false|true|true|true|false|false|false|false",
            "IndexSizeError",
            "true|true|false|false|false|true",
            "true|true|true|false",
            "true|true|false|false",
        ]
        .join("|")
    );
}

#[test]
fn visual_editor_article_copy_contract_flow() {
    let mut rt = runtime(
        r#"<!doctype html><html><body>
            <article id="article">
                <p id="first">Hello world</p>
                <p id="second">Second line</p>
            </article>
        </body></html>"#,
    );
    let out = eval(
        &mut rt,
        r#"
        const sel = window.getSelection();
        const first = document.getElementById('first');
        const text = first.firstChild;
        const out = [];
        window.__changes = 0;
        document.addEventListener('selectionchange', () => window.__changes++);

        sel.setBaseAndExtent(text, 0, text, 5);
        const range = sel.getRangeAt(0).cloneRange();
        out.push(sel.toString(), range.toString(), range instanceof Range,
            range.intersectsNode(text), range.comparePoint(text, 0),
            range.comparePoint(text, 5), range.isPointInRange(text, 2));

        // ArticleCopyHandler-style marker insertion at the range end.
        const marker = document.createElement('span');
        marker.id = 'marker';
        marker.textContent = '[X]';
        range.collapse(false);
        range.insertNode(marker);
        out.push(first.contains(marker), first.textContent, sel.toString(),
            sel.anchorNode === text, sel.anchorOffset, sel.focusOffset);

        // CharacterData edit from the editor while the selection stays live.
        text.appendData('!');
        out.push(text.data, sel.toString());
        sel.setBaseAndExtent(text, 0, text, 6);
        out.push(sel.toString(), sel.anchorOffset, sel.focusOffset, sel.type);
        const selected = sel.getRangeAt(0);
        out.push(selected.startContainer === text, selected.endOffset);
        sel.collapse(text, 6);
        out.push(sel.isCollapsed, sel.type, sel.anchorOffset);
        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            "Hello|Hello|true|true|0|0|true",
            "true|Hello[X] world|Hello|true|0|5",
            "Hello!|Hello",
            "Hello!|0|6|Range",
            "true|6",
            "true|Caret|6",
        ]
        .join("|")
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__changes"), "0");
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "window.__changes"), "1");
}

#[test]
fn selection_and_character_data_stay_isolated_between_realms() {
    let mut rt = runtime(
        r#"<!doctype html><html><body><div id="main">main text</div>
           <iframe id="f"></iframe></body></html>"#,
    );
    rt.connect_initial_blank_iframes();
    let out = eval(
        &mut rt,
        r#"
        const f = document.getElementById('f');
        const w = f.contentWindow, d = f.contentDocument;
        const mainSel = window.getSelection(), childSel = d.getSelection();
        const out = [];
        out.push(mainSel === document.getSelection(), childSel === w.getSelection(),
            mainSel !== childSel, mainSel instanceof Selection,
            childSel instanceof w.Selection, !(childSel instanceof Selection),
            Selection !== w.Selection, Selection.prototype !== w.Selection.prototype);

        w.eval(`
            window.__text = document.createTextNode('child');
            document.body.appendChild(window.__text);
            window.__split = window.__text.splitText(2);
            window.getSelection().setBaseAndExtent(window.__text, 0, window.__text, 2);
        `);
        mainSel.setBaseAndExtent(document.getElementById('main').firstChild, 1,
            document.getElementById('main').firstChild, 4);
        out.push(mainSel.rangeCount, childSel.rangeCount,
            mainSel.toString(), childSel.toString(),
            mainSel.anchorNode !== w.__text, childSel.anchorNode === w.__text,
            w.__text.data, w.__split.data,
            w.__text instanceof w.Text, w.__text instanceof Text);
        window.__mainSel = mainSel;
        window.__childSel = childSel;
        window.__childDoc = d;
        window.__childWindow = w;
        out.join('|');
        "#
    );
    assert_eq!(
        out,
        [
            "true|true|true|true|true|true|true|true",
            "1|1|ain|ch|true|true|ch|ild|true|false",
        ]
        .join("|")
    );
    // Flush the selectionchange tasks queued by the setup script before
    // attaching listeners for the child-document change below. One document
    // is delivered per tick, so drain the queue explicitly.
    for _ in 0..4 {
        if !rt.has_pending_selectionchange() {
            break;
        }
        assert!(rt.tick_timers_and_raf());
    }
    assert!(!rt.has_pending_selectionchange());
    eval(
        &mut rt,
        r#"
        window.__events = [];
        document.addEventListener('selectionchange', () => window.__events.push('main'));
        window.__childDoc.addEventListener('selectionchange',
            () => window.__events.push('child'));
        window.__childDoc.addEventListener('selectionchange', e =>
            window.__events.push(e.isTrusted + ':' + (e.target === window.__childDoc)));
        window.__childSel.collapse(window.__childWindow.__text, 0);
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__events.length"), "0");
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            "[window.__events.join('|'), window.__mainSel.anchorOffset, window.__mainSel.focusOffset, window.__childSel.anchorOffset].join('#')"
        ),
        "child|true:true#1#4#0"
    );
}

#[test]
fn selectionchange_runs_after_microtasks_once_per_tick_and_coalesces_other_documents() {
    let mut rt = runtime(
        r#"<!doctype html><html><body><div id="main">main text</div>
           <iframe id="f"></iframe></body></html>"#,
    );
    rt.connect_initial_blank_iframes();
    eval(
        &mut rt,
        r#"
        window.__log = [];
        const f = document.getElementById('f');
        window.__w = f.contentWindow;
        window.__d = f.contentDocument;
        window.__mainSel = window.getSelection();
        window.__childSel = window.__d.getSelection();
        window.__mainText = document.getElementById('main').firstChild;
        window.__w.eval(`
            window.__t1 = document.createTextNode('aa');
            window.__t2 = document.createTextNode('bb');
            document.body.appendChild(window.__t1);
            document.body.appendChild(window.__t2);
        `);
        window.__childSel.setBaseAndExtent(window.__w.__t1, 0, window.__w.__t1, 1);
        window.__mainSel.collapse(window.__mainText, 1);
        "#,
    );
    // Flush the selectionchange tasks queued by the setup script.
    for _ in 0..4 {
        if !rt.has_pending_selectionchange() {
            break;
        }
        rt.tick_timers_and_raf();
    }
    assert!(!rt.has_pending_selectionchange());

    // Queue [main, child] selectionchange tasks in that order. The main
    // listener changes the child selection while the child event is still
    // waiting in the queue: the change must coalesce into the one queued child
    // event instead of producing a second event. Pending mutation-observer and
    // Promise microtasks run before the first task of the tick.
    eval(
        &mut rt,
        r#"
        window.__log.length = 0;
        window.__childEvents = 0;
        window.__childOffsets = [];
        window.__obs = new MutationObserver(() => window.__log.push('observer'));
        window.__obs.observe(document.getElementById('main'),
            {characterData: true, subtree: true, childList: true});
        window.__childListener = () => {
            window.__childEvents++;
            window.__log.push('child');
            window.__childOffsets.push(
                window.__childSel.anchorOffset + ':' + window.__childSel.focusOffset);
        };
        window.__d.addEventListener('selectionchange', window.__childListener);
        window.__mainListener = () => {
            window.__log.push('main');
            window.__childSel.setBaseAndExtent(window.__w.__t1, 0, window.__w.__t2, 2);
        };
        document.addEventListener('selectionchange', window.__mainListener);
        window.__mainSel.collapse(window.__mainText, 2);
        window.__mainText.appendData('!');
        Promise.resolve().then(() => window.__log.push('promise'));
        window.__childSel.setBaseAndExtent(window.__w.__t1, 0, window.__w.__t2, 1);
        "#,
    );
    // The script's own microtask checkpoint already ran observer + promise.
    assert_eq!(
        eval(&mut rt, "[window.__log.join('|'), window.__childEvents].join('#')"),
        "observer|promise#0"
    );
    // Tick 1 drains the checkpoint and delivers only the main document's task.
    assert!(rt.tick_timers_and_raf());
    assert_eq!(
        eval(
            &mut rt,
            "[window.__log.join('|'), window.__childEvents].join('#')"
        ),
        "observer|promise|main#0"
    );
    assert!(rt.has_pending_selectionchange());
    // Tick 2 delivers the child's single coalesced event with the listener's
    // latest selection offsets (0:2), and nothing is left queued.
    assert!(rt.tick_timers_and_raf());
    assert_eq!(
        eval(
            &mut rt,
            "[window.__log.join('|'), window.__childEvents, window.__childOffsets.join(','), window.__childSel.anchorOffset, window.__childSel.focusOffset].join('#')"
        ),
        "observer|promise|main|child#1#0:2#0#2"
    );
    assert!(!rt.has_pending_selectionchange());
    eval(
        &mut rt,
        "document.removeEventListener('selectionchange', window.__mainListener); window.__obs.disconnect();",
    );

    // Ordering vs microtasks and timers: a timer callback queues a MutationObserver
    // record, a Promise job, and a selection change. Its microtask checkpoint
    // runs observer + promise before the tick's post-checkpoint selectionchange
    // task, whose listener's own microtasks run before the tick returns.
    eval(
        &mut rt,
        r#"
        window.__order = [];
        window.__obs2 = new MutationObserver(() => window.__order.push('observer'));
        window.__obs2.observe(document.getElementById('main'),
            {characterData: true, subtree: true, childList: true});
        window.__selListener = () => {
            window.__order.push('selectionchange');
            Promise.resolve().then(() => window.__order.push('post-promise'));
        };
        document.addEventListener('selectionchange', window.__selListener);
        setTimeout(() => {
            window.__order.push('timer');
            window.__mainText.appendData('x');
            Promise.resolve().then(() => window.__order.push('promise'));
            window.__mainSel.collapse(window.__mainText, 0);
        }, 0);
        "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "window.__order.join('|')"),
        "timer|observer|promise|selectionchange|post-promise"
    );
    eval(
        &mut rt,
        r#"
        document.removeEventListener('selectionchange', window.__selListener);
        window.__d.removeEventListener('selectionchange', window.__childListener);
        window.__obs2.disconnect();
        "#,
    );
}

#[test]
fn normalize_merges_three_consecutive_texts_in_tree_order() {
    let mut rt = runtime("<!doctype html><html><body><div id='host'></div></body></html>");
    let out = eval(
        &mut rt,
        r#"
        const host = document.getElementById('host');
        const out = [];
        const a = document.createTextNode('a');
        const b = document.createTextNode('b');
        const c = document.createTextNode('c');
        const d = document.createTextNode('d');
        host.append(a, b, c, d);
        window.__nrecords = [];
        const obs = new MutationObserver(records => {
            for (const r of records)
                window.__nrecords.push([r.type, r.target.nodeName, r.oldValue,
                    r.addedNodes.length, r.removedNodes.length].join(':'));
        });
        obs.observe(host, {childList: true, characterData: true,
            characterDataOldValue: true, subtree: true});
        const r1 = document.createRange();
        r1.setStart(b, 0); r1.setEnd(b, 1);
        const r2 = document.createRange();
        r2.setStart(c, 0); r2.setEnd(c, 1);
        const r3 = document.createRange();
        r3.setStart(d, 0); r3.setEnd(d, 1);
        const rb = document.createRange();
        rb.setStart(host, 1); rb.setEnd(host, 1);
        host.normalize();
        out.push(host.childNodes.length, host.firstChild === a, a.data,
            b.parentNode === null, c.parentNode === null, d.parentNode === null,
            r1.startContainer === a, r1.startOffset, r1.endContainer === a, r1.endOffset,
            r2.startContainer === a, r2.startOffset, r2.endContainer === a, r2.endOffset,
            r3.startContainer === a, r3.startOffset, r3.endContainer === a, r3.endOffset,
            rb.startContainer === a, rb.startOffset, rb.endOffset);
        out.join('|');
        "#,
    );
    assert_eq!(
        out,
        "1|true|abcd|true|true|true|true|1|true|2|true|2|true|3|true|3|true|4|true|1|1"
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__nrecords.join('|')"),
        [
            "characterData:#text:a:0:0",
            "childList:DIV::0:1",
            "characterData:#text:ab:0:0",
            "childList:DIV::0:1",
            "characterData:#text:abc:0:0",
            "childList:DIV::0:1",
        ]
        .join("|")
    );
}

#[test]
fn normalize_empty_text_between_non_empty_moves_boundary_ranges() {
    let mut rt = runtime("<!doctype html><html><body><div id='host'></div></body></html>");
    let out = eval(
        &mut rt,
        r#"
        const host = document.getElementById('host');
        const div = document.createElement('div');
        host.appendChild(div);
        const a = document.createTextNode('a');
        const empty = document.createTextNode('');
        const b = document.createTextNode('b');
        div.append(a, empty, b);
        const rBefore = document.createRange();
        rBefore.setStart(div, 1); rBefore.setEnd(div, 1);
        const rAfter = document.createRange();
        rAfter.setStart(div, 2); rAfter.setEnd(div, 2);
        const rInsideEmpty = document.createRange();
        rInsideEmpty.setStart(empty, 0); rInsideEmpty.setEnd(empty, 0);
        div.normalize();
        [
            div.childNodes.length, div.firstChild === a, a.data, empty.parentNode === null,
            rBefore.startContainer === a, rBefore.startOffset, rBefore.endOffset,
            rAfter.startContainer === a, rAfter.startOffset, rAfter.endOffset,
            rInsideEmpty.startContainer === a, rInsideEmpty.startOffset, rInsideEmpty.endOffset,
        ].join('|');
        "#,
    );
    assert_eq!(out, "1|true|ab|true|true|1|1|true|1|1|true|1|1");
}

#[test]
fn split_text_on_cdata_section_creates_text_and_moves_ranges() {
    let mut rt = runtime("<!doctype html><html><body></body></html>");
    let out = eval(
        &mut rt,
        r#"
        const xml = new Document();
        const root = xml.createElement('div');
        xml.appendChild(root);
        const c = xml.createCDATASection('abcd');
        root.appendChild(c);
        const r = xml.createRange();
        r.setStart(c, 3); r.setEnd(c, 4);
        const l = xml.createRange();
        l.setStart(c, 1); l.setEnd(c, 2);
        const right = c.splitText(2);
        [
            c.nodeType, c.data,
            right.nodeType, right.data,
            right instanceof Text,
            root.childNodes.length, root.firstChild === c, root.childNodes[1] === right,
            r.startContainer === right, r.startOffset, r.endOffset, r.toString(),
            l.startContainer === c, l.startOffset, l.endOffset, l.toString(),
        ].join('|');
        "#,
    );
    assert_eq!(
        out,
        "4|ab|3|cd|true|2|true|true|true|1|2|d|true|1|2|b"
    );
}

#[test]
fn range_point_predicates_check_tree_before_doctype() {
    let mut rt = page();
    let out = eval(
        &mut rt,
        r#"
        const p = document.getElementById('p');
        const text = p.firstChild;
        const r = document.createRange();
        r.setStart(text, 1);
        r.setEnd(text, 4);
        const other = document.implementation.createHTMLDocument('other');
        let cmp = '';
        try { r.comparePoint(other.doctype, 0); } catch (e) { cmp = e.name; }
        let inRange = '';
        try { inRange = 'ok:' + r.isPointInRange(other.doctype, 0); }
        catch (e) { inRange = e.name; }
        [other.doctype !== null, cmp, inRange].join('|');
        "#,
    );
    assert_eq!(out, "true|WrongDocumentError|ok:false");
}

#[test]
fn mirrored_iframe_normalize_remaps_child_ranges_in_one_turn() {
    use ferrum_js::frames;
    use std::cell::RefCell;
    use std::rc::Rc;

    let url = Url::parse("https://example.test/app/").unwrap();
    let mut parent = runtime(
        "<!doctype html><html><body><iframe id='f'></iframe></body></html>",
    );
    let frame = parent.doc.get_element_by_id("f").unwrap();
    let mut child = JsRuntime::new(
        parse_html("<!doctype html><html><body><div id='host'>ab</div></body></html>"),
        url.clone(),
        HttpClient::new(),
    );
    let out = child
        .eval_script(
            r#"
            (() => {
                const host = document.getElementById('host');
                const first = host.firstChild;
                const second = document.createTextNode('cd');
                host.appendChild(second);
                window.__first = first;
                window.__second = second;
                window.__inside = document.createRange();
                window.__inside.setStart(second, 1);
                window.__inside.setEnd(second, 2);
                window.__boundary = document.createRange();
                window.__boundary.setStart(host, 1);
                window.__boundary.setEnd(host, 1);
                return [host.childNodes.length, first.data, second.data].join('|');
            })();
            "#,
        )
        .unwrap();
    assert_eq!(child.val_to_string(&out), "2|ab|cd");
    let cell = Rc::new(RefCell::new(child));
    {
        let child_ref = cell.borrow();
        frames::set_document_with_base(&mut parent, frame, Some((&child_ref.doc, &url, &url)));
    }
    let handle = Rc::downgrade(&cell);
    assert!(frames::link_child(&mut parent, frame, &handle));
    let parent_out = eval(
        &mut parent,
        r#"
        (() => {
            const w = document.getElementById('f').contentWindow;
            const doc = w.document;
            const host = doc.getElementById('host');
            host.normalize();
            return [host.childNodes.length, host.firstChild.data, doc.body.textContent].join('|');
        })();
        "#,
    );
    assert_eq!(parent_out, "1|abcd|abcd");
    let child_out = {
        let mut child = cell.borrow_mut();
        let out = child
            .eval_script(
                r#"
                [
                    window.__first.data,
                    window.__second.parentNode === null,
                    window.__inside.startContainer === window.__first,
                    window.__inside.startOffset,
                    window.__inside.endOffset,
                    window.__boundary.startContainer === window.__first,
                    window.__boundary.startOffset,
                    window.__boundary.endOffset,
                ].join('|')
                "#,
            )
            .unwrap();
        child.val_to_string(&out)
    };
    assert_eq!(child_out, "abcd|true|true|3|4|true|2|2");
}
