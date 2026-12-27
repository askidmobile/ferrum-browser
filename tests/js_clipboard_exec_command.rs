//! T-008c2: ClipboardEvent/DataTransfer and Document.execCommand support.
mod common;
use ferrum_browser::app::BrowserApp;
use ferrum_browser::storage::BrowserStorage;
use ferrum_html::parse_html;
use ferrum_js::{DomEventInit, JsRuntime, clipboard_copy_event, clipboard_paste_action, dispatch_dom_event};
use ferrum_net::{HttpClient, Url};
use ferrum_platform::ipc::{Peer, Service, Wire};
use ferrum_platform::{Key, Modifiers, PlatformWindow, WindowConfig, WindowEvent};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn runtime_url(html: &str, url: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(html),
        Url::parse(url).unwrap(),
        HttpClient::new(),
    )
}

fn runtime(html: &str) -> JsRuntime {
    runtime_url(html, "https://example.test/app/")
}

fn eval(rt: &mut JsRuntime, source: &str) -> String {
    let value = rt
        .eval_script(source)
        .unwrap_or_else(|e| panic!("JS error: {e}\nSource:\n{source}"));
    rt.val_to_string(&value)
}

fn eval_block(rt: &mut JsRuntime, body: &str) -> String {
    let source = format!("(() => {{
{body}
}})()");
    eval(rt, &source)
}

/// Dispatches a keydown the way the embedder does for real input.
/// `allow_clipboard` mirrors the host-side Permissions-Policy decision.
fn keydown(rt: &mut JsRuntime, key: &str, key_code: u32, allow_clipboard: bool) {
    let target = rt.doc.body().unwrap_or_else(|| rt.doc.root());
    let _ = dispatch_dom_event(
        rt,
        Some(target),
        DomEventInit {
            event_type: "keydown".into(),
            key: key.into(),
            code: format!("Key{}", key.to_ascii_uppercase()),
            key_code,
            ctrl_key: true,
            bubbles: true,
            cancelable: true,
            allow_clipboard,
            ..Default::default()
        },
    );
}

/// Mirrors a trusted Ctrl+<key> shortcut (e.g. Ctrl+V for paste).
fn trusted_keydown(rt: &mut JsRuntime, key: &str, key_code: u32) {
    keydown(rt, key, key_code, true);
}

fn clipboard_client_with(
    read_reply: Option<String>,
    accept_write: bool,
) -> (HttpClient, Arc<Mutex<Vec<Option<String>>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    let mut client = HttpClient::for_renderer(Peer::new(move |kind, bytes| {
        assert!(matches!(kind, Service::Clipboard));
        let (document, text) = <(u64, Option<String>)>::decode(&bytes)?;
        assert_eq!(document, 71);
        log2.lock().unwrap().push(text.clone());
        let answer = match text {
            Some(_) if accept_write => Some(String::new()),
            Some(_) => None,
            None => read_reply.clone(),
        };
        answer.encode()
    }));
    client.renderer.as_mut().unwrap().document = 71;
    (client, log)
}

fn clipboard_client(
    read_reply: Option<String>,
) -> (HttpClient, Arc<Mutex<Vec<Option<String>>>>) {
    clipboard_client_with(read_reply, true)
}

fn install_clipboard_peer(
    rt: &mut JsRuntime,
    read_reply: Option<String>,
) -> Arc<Mutex<Vec<Option<String>>>> {
    install_clipboard_peer_with(rt, read_reply, true)
}

fn install_clipboard_peer_with(
    rt: &mut JsRuntime,
    read_reply: Option<String>,
    accept_write: bool,
) -> Arc<Mutex<Vec<Option<String>>>> {
    let (mut client, log) = clipboard_client_with(read_reply, accept_write);
    rt.http_client.renderer = client.renderer.take();
    log
}

#[test]
fn data_transfer_and_clipboard_event_interfaces() {
    let mut rt = runtime("<!doctype html><body></body>");
    let out = eval(
        &mut rt,
        r#"
        const out = [];
        const dt = new DataTransfer();
        out.push(dt instanceof DataTransfer, Object.prototype.toString.call(dt), typeof DataTransfer);
        let name = '';
        try { DataTransfer(); } catch (e) { name = e.name; }
        out.push(name);
        out.push(dt.dropEffect, dt.effectAllowed, dt.items === dt.items,
                 dt.items instanceof DataTransferItemList, dt.items.length);
        out.push(Array.isArray(dt.types), dt.types.length, Object.isFrozen(dt.types));
        dt.dropEffect = 'copy';
        dt.effectAllowed = 'copyMove';
        out.push(dt.dropEffect, dt.effectAllowed);
        name = '';
        try { dt.dropEffect = 'invalid'; } catch (e) { name = e.name; }
        let enum2 = '';
        try { dt.effectAllowed = 'invalid'; } catch (e) { enum2 = e.name; }
        out.push(name, enum2);

        dt.setData('text/plain', 'hello');
        dt.setData('Text/HTML', '<b>hi</b>');
        dt.setData('url', 'https://example.test/path');
        out.push(dt.getData('text/plain'), dt.getData('text'), dt.getData('TEXT/PLAIN'),
                 dt.getData('text/html'), dt.getData('url'), dt.getData('text/uri-list'),
                 dt.getData('missing'));
        out.push(dt.types.join(','), dt.items.length,
                 dt.items[0] === dt.items.item(0), dt.items[0].kind, dt.items[0].type,
                 dt.items[2].type);
        const iterated = [];
        for (const item of dt.items) iterated.push(item.kind + ':' + item.type);
        out.push(iterated.join('|'));

        let got = 'unset';
        const htmlItem = dt.items[1];
        htmlItem.getAsString(value => { got = value; });
        out.push(got);
        out.push(htmlItem.getAsFile() === null, dt.files instanceof FileList,
                 dt.files === dt.files, dt.files.length);

        const added = dt.items.add('added', 'text/markdown');
        out.push(added instanceof DataTransferItem, added.kind, added.type,
                 dt.items.length, dt.getData('text/markdown'));
        name = '';
        try { dt.items.add('x', ''); } catch (e) { name = e.name; }
        out.push(name);
        name = '';
        try { dt.items.remove(99); } catch (e) { name = e.name; }
        out.push(name);

        dt.items.remove(0);
        out.push(dt.items.length, dt.getData('text/plain'));
        dt.setData('text/markdown', '');
        out.push(dt.items.length, dt.getData('text/markdown'));
        dt.clearData('text/html');
        out.push(dt.types.join(','));
        dt.clearData();
        out.push(dt.items.length, dt.types.length, dt.getData('text/uri-list'));

        const copyEvent = new ClipboardEvent('copy');
        out.push(copyEvent instanceof Event, copyEvent instanceof ClipboardEvent,
                 copyEvent.type, copyEvent.clipboardData === null,
                 Object.prototype.toString.call(copyEvent));
        const pasteEvent = new ClipboardEvent('paste', {
            clipboardData: dt, bubbles: true, cancelable: true, composed: true
        });
        out.push(pasteEvent.clipboardData === dt, pasteEvent.bubbles,
                 pasteEvent.cancelable, pasteEvent.composed, pasteEvent.isTrusted);
        name = '';
        try { new ClipboardEvent('copy', { clipboardData: {} }); } catch (e) { name = e.name; }
        out.push(name);

        const inputEvent = new InputEvent('input', {
            inputType: 'insertFromPaste', data: 'x', dataTransfer: dt
        });
        out.push(inputEvent instanceof InputEvent, inputEvent.inputType,
                 inputEvent.data, inputEvent.dataTransfer === dt);
        name = '';
        try { new InputEvent('input', { dataTransfer: {} }); } catch (e) { name = e.name; }
        out.push(name);
        out.join('|');
        "#,
    );
    assert_eq!(
        out,
        [
            "true|[object DataTransfer]|function",
            "TypeError",
            "none|uninitialized|true|true|0",
            "true|0|true",
            "copy|copyMove",
            "TypeError|TypeError",
            "hello|hello|hello|<b>hi</b>|https://example.test/path|https://example.test/path|",
            "text/plain,text/html,text/uri-list|3|true|string|text/plain|text/uri-list",
            "string:text/plain|string:text/html|string:text/uri-list",
            "unset",
            "true|true|true|0",
            "true|string|text/markdown|4|added",
            "TypeError",
            "IndexSizeError",
            "3|",
            "2|",
            "text/uri-list",
            "0|0|",
            "true|true|copy|true|[object ClipboardEvent]",
            "true|true|true|true|false",
            "TypeError",
            "true|insertFromPaste|x|true",
            "TypeError",
        ]
        .join("|")
    );
    assert_eq!(eval(&mut rt, "got"), "<b>hi</b>");
}

#[test]
fn trusted_copy_cut_paste_events_and_defaults() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <input id="field" value="original">
        <div id="editor" contenteditable="true">Hello world</div>
        </body>"#,
    );
    eval(
        &mut rt,
        r#"
        window.log = [];
        window.field = document.getElementById('field');
        window.editor = document.getElementById('editor');
        field.addEventListener('copy', e => {
            log.push('copy:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain') + ':' + e.clipboardData.types.join(','));
        });
        field.addEventListener('cut', e => {
            log.push('cut:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain'));
        });
        editor.addEventListener('paste', e => {
            log.push('paste:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain'));
        }, { once: true });
        field.focus();
        field.setSelectionRange(0, 3);
        "#,
    );
    let copy = clipboard_copy_event(&mut rt, false, "");
    assert!(copy.handled && !copy.prevented && !copy.modified);
    assert_eq!(copy.plain, "ori");
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "copy:true:ori:text/plain"
    );

    // A copy handler can replace the payload; preventDefault cancels the default.
    eval(
        &mut rt,
        r#"
        log = [];
        field.addEventListener('copy', e => {
            e.clipboardData.setData('text/plain', 'CUSTOM');
            e.preventDefault();
        }, { once: true });
        "#,
    );
    let copy = clipboard_copy_event(&mut rt, false, "");
    assert!(copy.handled && copy.prevented && copy.modified);
    assert_eq!(copy.plain, "CUSTOM");

    // Cut with a handler writing its own format keeps the input intact.
    eval(
        &mut rt,
        r#"
        log = [];
        field.addEventListener('cut', e => {
            e.clipboardData.setData('text/plain', 'CUT!');
            e.preventDefault();
        }, { once: true });
        "#,
    );
    let cut = clipboard_copy_event(&mut rt, true, "");
    assert!(cut.handled && cut.prevented && cut.modified && cut.editable);
    assert_eq!(cut.plain, "CUT!");
    assert_eq!(eval(&mut rt, "field.value"), "original");

    // Default cut deletes the selection and fires beforeinput/input.
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(1, 3);
        field.addEventListener('beforeinput', e => log.push('before:' + e.inputType + ':' + e.data + ':' + !!e.dataTransfer), { once: true });
        field.addEventListener('input', e => log.push('input:' + e.inputType + ':' + e.data + ':' + !!e.dataTransfer), { once: true });
        "#,
    );
    let cut = clipboard_copy_event(&mut rt, true, "");
    assert!(cut.handled && !cut.prevented && cut.editable);
    assert_eq!(cut.plain, "bc");
    assert!(ferrum_js::clipboard_default_cut(&mut rt));
    assert_eq!(eval(&mut rt, "field.value"), "adef");
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "cut:true:bc|before:deleteByCut:null:true|input:deleteByCut:null:true"
    );

    // A canceled beforeinput aborts the default cut/delete.
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(1, 3);
        field.addEventListener('beforeinput', e => {
            log.push('before:' + e.inputType);
            if (e.inputType === 'deleteByCut') e.preventDefault();
        }, { once: true });
        "#,
    );
    assert!(!ferrum_js::clipboard_default_cut(&mut rt));
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(eval(&mut rt, "log.join('|')"), "before:deleteByCut");

    // Default paste into contenteditable Selection inserts text/plain,
    // updates the selection and reports InputEvent.dataTransfer.
    eval(
        &mut rt,
        r#"
        log = [];
        editor.focus();
        editor.textContent = 'Hello world';
        const text = editor.firstChild;
        const sel = getSelection();
        sel.setBaseAndExtent(text, 6, text, 11);
        editor.addEventListener('beforeinput', e => {
            log.push('before:' + e.inputType + ':' + e.data + ':' +
                (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null'));
        }, { once: true });
        editor.addEventListener('input', e => {
            log.push('input:' + e.inputType + ':' + e.data + ':' +
                (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null'));
        }, { once: true });
        "#,
    );
    let paste = clipboard_paste_action(&mut rt, "there", None);
    assert!(paste.handled && !paste.prevented && paste.inserted);
    assert_eq!(eval(&mut rt, "editor.textContent"), "Hello there");
    assert_eq!(
        eval(&mut rt, "getSelection().anchorOffset + ':' + getSelection().isCollapsed"),
        "11:true"
    );
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "paste:true:there|before:insertFromPaste:there:there|input:insertFromPaste:there:there"
    );

    // Paste event handler cancels the default insertion.
    eval(
        &mut rt,
        r#"
        log = [];
        editor.addEventListener('paste', e => {
            log.push('paste:' + e.isTrusted + ':' + e.clipboardData.types.join(','));
            e.clipboardData.setData('text/plain', 'blocked'); // read-only: no-op
            e.preventDefault();
        }, { once: true });
        "#,
    );
    let paste = clipboard_paste_action(&mut rt, "ignored", None);
    assert!(paste.handled && paste.prevented && !paste.inserted);
    assert_eq!(eval(&mut rt, "editor.textContent"), "Hello there");
    assert_eq!(eval(&mut rt, "log.join('|')"), "paste:true:text/plain");

    // Canceled beforeinput blocks paste default insertion.
    eval(
        &mut rt,
        r#"
        log = [];
        editor.addEventListener('beforeinput', e => {
            log.push('before:' + e.inputType);
            if (e.inputType === 'insertFromPaste') e.preventDefault();
        }, { once: true });
        "#,
    );
    let paste = clipboard_paste_action(&mut rt, "blocked", None);
    assert!(!paste.inserted);
    assert_eq!(eval(&mut rt, "editor.textContent"), "Hello there");
    assert_eq!(eval(&mut rt, "log.join('|')"), "before:insertFromPaste");

    // Default paste into an input field goes through beforeinput/input too.
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = 'ab';
        field.focus();
        field.setSelectionRange(1, 1);
        field.addEventListener('beforeinput', e => log.push(e.inputType + ':' + e.data + ':' + e.dataTransfer.getData('text/plain')));
        field.addEventListener('input', e => log.push(e.inputType + ':' + e.data + ':' + e.dataTransfer.getData('text/plain')));
        "#,
    );
    let paste = clipboard_paste_action(&mut rt, "XY", None);
    assert!(paste.handled && !paste.prevented && paste.inserted);
    assert_eq!(eval(&mut rt, "field.value"), "aXYb");
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "insertFromPaste:XY:XY|insertFromPaste:XY:XY"
    );
}

#[test]
fn exec_command_editing_and_query_commands() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <input id="field" value="abcd">
        <textarea id="area">ab</textarea>
        <div id="ce" contenteditable="true">Hello world</div>
        <div id="blocks" contenteditable="true"><p id="p">Hello world</p></div>
        </body>"#,
    );
    assert_eq!(
        eval_block(
            &mut rt,
            r#"
            const out = [];
            const supported = ['insertText', 'insertLineBreak', 'insertParagraph', 'delete',
                'selectAll', 'copy', 'cut', 'paste'];
            out.push(supported.every(c => document.queryCommandSupported(c)),
                     document.queryCommandSupported('INSERTTEXT'),
                     ['bold', 'styleWithCSS', 'defaultParagraphSeparator', 'formatBlock', 'undo', 'createLink']
                        .map(c => document.queryCommandSupported(c)).join(','));
            let err = '';
            try { document.queryCommandSupported(); } catch (e) { err = e.name; }
            let illegal = '';
            try { Document.prototype.execCommand.call({}, 'insertText', false, 'x'); } catch (e) { illegal = e.name; }
            out.push(err, illegal);
            out.push(document.queryCommandEnabled('insertText'),
                     document.queryCommandEnabled('copy'),
                     document.queryCommandEnabled('selectAll'),
                     document.queryCommandState('insertText'),
                     document.queryCommandValue('insertText'));
            return out.join('|');
            "#,
        ),
        "true|true|false,false,false,false,false,false|TypeError|TypeError|false|false|true|false|"
    );

    // insertText in input, queries and beforeinput cancellation.
    assert_eq!(
        eval_block(
            &mut rt,
            r#"
            const out = [];
            const field = document.getElementById('field');
            const log = [];
            field.addEventListener('beforeinput', e => {
                log.push('b:' + e.inputType + ':' + e.data + ':' + !!e.dataTransfer);
                if (e.data === 'NO') e.preventDefault();
            });
            field.addEventListener('input', e => {
                log.push('i:' + e.inputType + ':' + e.data + ':' + !!e.dataTransfer);
            });
            field.focus();
            field.setSelectionRange(1, 3);
            out.push(document.queryCommandEnabled('insertText'),
                     document.queryCommandEnabled('copy'),
                     document.queryCommandEnabled('cut'),
                     document.queryCommandEnabled('paste'));
            out.push(document.execCommand('insertText', false, 'X'));
            out.push(field.value, field.selectionStart, field.selectionEnd);
            out.push(document.execCommand('insertText', false, 'NO'));
            out.push(field.value);
            out.push(log.join('|'));
            return out.join(';');
            "#,
        ),
        "true;true;true;true;true;aXd;2;2;false;aXd;b:insertText:X:false|i:insertText:X:false|b:insertText:NO:false"
    );

    // insertText in contenteditable with live Selection.
    assert_eq!(
        eval_block(
            &mut rt,
            r#"
            const out = [];
            const ce = document.getElementById('ce');
            const log = [];
            ce.addEventListener('beforeinput', e => log.push('b:' + e.inputType + ':' + e.data));
            ce.addEventListener('input', e => log.push('i:' + e.inputType + ':' + e.data));
            ce.focus();
            var text = ce.firstChild;
            const sel = getSelection();
            sel.setBaseAndExtent(text, 6, text, 11);
            out.push(document.execCommand('insertText', false, 'there'));
            out.push(ce.textContent, sel.isCollapsed, sel.anchorNode === ce.firstChild, sel.anchorOffset);
            out.push(document.execCommand('insertText'));
            out.push(ce.textContent);
            out.push(log.join('|'));
            return out.join(';');
            "#,
        ),
        "true;Hello there;true;true;11;true;Hello there;b:insertText:there|i:insertText:there|b:insertText:|i:insertText:"
    );

    // delete on selection and on collapsed caret.
    assert_eq!(
        eval_block(
            &mut rt,
            r#"
            const out = [];
            const ce = document.getElementById('ce');
            const log = [];
            ce.addEventListener('beforeinput', e => log.push('b:' + e.inputType + ':' + e.data));
            ce.addEventListener('input', e => log.push('i:' + e.inputType + ':' + e.data));
            ce.textContent = 'Hello world';
            ce.focus();
            var text = ce.firstChild;
            const sel = getSelection();
            sel.setBaseAndExtent(text, 5, text, 11);
            out.push(document.execCommand('delete'));
            out.push(ce.textContent, sel.isCollapsed, sel.anchorOffset);
            out.push(document.execCommand('delete'));
            out.push(ce.textContent, sel.anchorOffset);
            out.push(log.join('|'));
            return out.join(';');
            "#,
        ),
        "true;Hello;true;5;true;Hell;4;b:deleteContentBackward:null|i:deleteContentBackward:null|b:deleteContentBackward:null|i:deleteContentBackward:null"
    );

    // selectAll in input and contenteditable.
    assert_eq!(
        eval_block(
            &mut rt,
            r#"
            const out = [];
            const field = document.getElementById('field');
            field.value = 'abc';
            field.focus();
            field.setSelectionRange(1, 1);
            out.push(document.execCommand('selectAll'), field.selectionStart, field.selectionEnd);
            const ce = document.getElementById('ce');
            ce.textContent = 'Hello';
            ce.focus();
            out.push(document.execCommand('selectAll'));
            const sel = getSelection();
            out.push(sel.toString(), sel.anchorNode === ce, sel.anchorOffset, sel.focusOffset);
            return out.join(';');
            "#,
        ),
        "true;0;3;true;Hello;true;0;1"
    );

    // insertLineBreak / insertParagraph in textarea and contenteditable blocks.
    assert_eq!(
        eval_block(
            &mut rt,
            r#"
            const out = [];
            const area = document.getElementById('area');
            const alog = [];
            area.addEventListener('beforeinput', e => alog.push('b:' + e.inputType + ':' + e.data));
            area.addEventListener('input', e => alog.push('i:' + e.inputType + ':' + e.data));
            area.focus();
            area.setSelectionRange(1, 1);
            out.push(document.execCommand('insertLineBreak'), JSON.stringify(area.value));
            area.setSelectionRange(3, 3);
            out.push(document.execCommand('insertParagraph'), JSON.stringify(area.value));
            out.push(alog.join('|'));

            const ce = document.getElementById('ce');
            const clog = [];
            ce.addEventListener('beforeinput', e => clog.push(e.inputType));
            ce.addEventListener('input', e => clog.push(e.inputType));
            ce.textContent = 'ab';
            ce.focus();
            let sel = getSelection();
            sel.setBaseAndExtent(ce.firstChild, 1, ce.firstChild, 1);
            out.push(document.execCommand('insertLineBreak'));
            out.push(ce.innerHTML, ce.firstChild.textContent, ce.firstChild.nextSibling.tagName);

            const blocks = document.getElementById('blocks');
            blocks.addEventListener('beforeinput', e => clog.push(e.inputType));
            blocks.addEventListener('input', e => clog.push(e.inputType));
            const p = document.getElementById('p');
            p.textContent = 'Hello world';
            blocks.focus();
            sel = getSelection();
            sel.setBaseAndExtent(p.firstChild, 5, p.firstChild, 5);
            out.push(document.execCommand('insertParagraph'));
            out.push(blocks.children.length, blocks.children[0].textContent,
                     blocks.children[1].textContent, blocks.children[1].tagName);
            out.push(clog.join('|'));
            return out.join(';');
            "#,
        ),
        "true;\"a\\nb\";true;\"a\\nb\\n\";b:insertLineBreak:null|i:insertLineBreak:null|b:insertParagraph:null|i:insertParagraph:null;true;a<br>b;a;BR;true;2;Hello; world;P;insertLineBreak|insertLineBreak|insertParagraph|insertParagraph"
    );
}

#[test]
fn exec_command_copy_cut_paste_use_authorized_clipboard_ipc() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <input id="field" value="hello world">
        </body>"#,
    );
    let writes = install_clipboard_peer(&mut rt, Some("PASTED".to_owned()));
    eval(
        &mut rt,
        r#"
        window.log = [];
        window.field = document.getElementById('field');
        field.addEventListener('copy', e => log.push('copy:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain')));
        field.addEventListener('cut', e => log.push('cut:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain')));
        field.addEventListener('paste', e => log.push('paste:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain')));
        field.addEventListener('beforeinput', e => log.push('b:' + e.inputType + ':' + e.data + ':' + (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null')));
        field.addEventListener('input', e => log.push('i:' + e.inputType + ':' + e.data + ':' + (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null')));
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'v') window.lastPaste = document.execCommand('paste');
        });
        "#,
    );

    // Without activation or a trusted shortcut the commands are refused.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            field.focus();
            field.setSelectionRange(0, 5);
            document.execCommand('copy') + '|' + document.execCommand('cut') + '|' + document.execCommand('paste');
            "#,
        ),
        "false|false|false"
    );
    assert!(writes.lock().unwrap().is_empty());

    // A click's transient activation permits one write and is spent by it.
    rt.note_user_input();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            field.setSelectionRange(0, 5);
            const copy = document.execCommand('copy');
            const second = document.execCommand('copy');
            copy + '|' + second + '|' + field.value;
            "#,
        ),
        "true|false|hello world"
    );
    assert_eq!(*writes.lock().unwrap(), vec![Some("hello".to_owned())]);

    // A fresh click activation still does not authorize reading: paste is
    // refused until the trusted paste shortcut is dispatched.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('paste')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "hello world");
    assert_eq!(writes.lock().unwrap().len(), 1);

    // Trusted Ctrl+V authorizes one synchronous paste which reads the
    // clipboard IPC and inserts text with beforeinput/input.
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = '';
        field.focus();
        field.setSelectionRange(0, 0);
        window.lastPaste = null;
        "#,
    );
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "lastPaste"), "true");
    assert_eq!(eval(&mut rt, "field.value"), "PASTED");
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "paste:true:PASTED|b:insertFromPaste:PASTED:PASTED|i:insertFromPaste:PASTED:PASTED"
    );
    assert_eq!(writes.lock().unwrap().last().unwrap(), &None);
    // The paste grant is one-shot.
    assert_eq!(eval(&mut rt, "document.execCommand('paste')"), "false");

    // A copy handler may replace the clipboard payload.
    rt.note_user_input();
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('copy', e => {
            log.push('custom');
            e.clipboardData.setData('text/plain', 'CUSTOM');
            e.preventDefault();
        }, { once: true });
        "#,
    );
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "true");
    assert_eq!(writes.lock().unwrap().last().unwrap().as_deref(), Some("CUSTOM"));

    // Cut writes the payload and only then deletes the selection.
    rt.note_user_input();
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        "#,
    );
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "true");
    assert_eq!(eval(&mut rt, "field.value"), "def");
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "cut:true:abc|b:deleteByCut:null:abc|i:deleteByCut:null:abc"
    );
    assert_eq!(writes.lock().unwrap().last().unwrap().as_deref(), Some("abc"));

    // Canceled paste event leaves the field untouched.
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = '';
        field.focus();
        field.setSelectionRange(0, 0);
        window.lastPaste = null;
        field.addEventListener('paste', e => {
            log.push('blocked');
            e.preventDefault();
        }, { once: true });
        "#,
    );
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "lastPaste"), "true");
    assert_eq!(eval(&mut rt, "field.value"), "");
    assert_eq!(eval(&mut rt, "log.join('|')"), "paste:true:PASTED|blocked");

    // navigator.clipboard remains gated by its trusted keydown shortcut.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            let state = 'pending';
            navigator.clipboard.writeText('x').then(() => state = 'ok', e => state = e.name);
            state;
            "#,
        ),
        "pending"
    );
    assert_eq!(eval(&mut rt, "state"), "NotAllowedError");

    // Ctrl+C + writeText + execCommand('copy') must not issue a second IPC
    // write; the pending writeText promise is rejected with NotAllowedError.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        window.pendingState = 'pending';
        window.copyResults = [];
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'c') {
            e.preventDefault();
            navigator.clipboard.writeText('PENDING').then(
              () => pendingState = 'ok',
              err => pendingState = err.name
            );
            copyResults.push(document.execCommand('copy'));
            copyResults.push(document.execCommand('copy'));
          }
        }, { once: true });
        "#,
    );
    let before_pending = writes.lock().unwrap().len();
    trusted_keydown(&mut rt, "c", 67);
    // `finish` rejects the pending promise once the keydown dispatch returns.
    assert_eq!(eval(&mut rt, "pendingState"), "NotAllowedError");
    assert_eq!(eval(&mut rt, "copyResults.join('|')"), "true|false");
    assert_eq!(writes.lock().unwrap().len(), before_pending + 1);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );

    // Same direction check for execCommand('copy') followed by a pending
    // writeText without changing the grant: only the execCommand write occurs.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        window.pendingState = 'pending';
        window.copyResult = null;
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'c') {
            copyResult = document.execCommand('copy');
            navigator.clipboard.writeText('LATE').then(
              () => pendingState = 'ok',
              err => pendingState = err.name
            );
          }
        }, { once: true });
        "#,
    );
    let before_late = writes.lock().unwrap().len();
    trusted_keydown(&mut rt, "c", 67);
    assert_eq!(eval(&mut rt, "copyResult"), "true");
    assert_eq!(eval(&mut rt, "pendingState"), "NotAllowedError");
    assert_eq!(writes.lock().unwrap().len(), before_late + 1);
}

#[test]
fn exec_command_clipboard_requires_secure_context() {
    let mut rt = runtime_url(
        "<!doctype html><body><input id=field value=abc></body>",
        "http://example.test/",
    );
    let writes = install_clipboard_peer(&mut rt, Some("read".to_owned()));
    rt.note_user_input();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            const field = document.getElementById('field');
            field.focus();
            field.setSelectionRange(0, 2);
            document.execCommand('copy') + '|' + document.execCommand('cut') + '|' + document.execCommand('paste');
            "#,
        ),
        "false|false|false"
    );
    assert_eq!(eval(&mut rt, "field.value"), "abc");
    assert!(writes.lock().unwrap().is_empty());
    assert_eq!(eval(&mut rt, "isSecureContext"), "false");
}

#[test]
fn exec_command_paste_requires_trusted_paste_gesture_not_click_or_timer() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <input id="field" value="">
        </body>"#,
    );
    let requests = install_clipboard_peer(&mut rt, Some("SECRET".to_owned()));
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 0);
        window.results = [];
        document.addEventListener('keydown', e => {
          if (!e.ctrlKey) return;
          if (e.key === 'v') results.push('v:' + document.execCommand('paste'));
          if (e.key === 'c') results.push('c:' + document.execCommand('paste'));
        });
        "#,
    );

    // No gesture at all: refused without touching the clipboard IPC.
    assert_eq!(eval(&mut rt, "document.execCommand('paste')"), "false");
    assert!(requests.lock().unwrap().is_empty());

    // A click's transient activation is not a paste gesture.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('paste')"), "false");
    // Nor is a timer callback running inside that activation window.
    eval(
        &mut rt,
        r#"
        window.timerResult = 'pending';
        setTimeout(() => { window.timerResult = document.execCommand('paste'); }, 0);
        "#,
    );
    let _ = rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "window.timerResult"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "");
    assert!(requests.lock().unwrap().is_empty());

    // A script-dispatched keydown is untrusted and grants nothing.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            results = [];
            document.dispatchEvent(new KeyboardEvent('keydown', {
              key: 'v', ctrlKey: true, bubbles: true, cancelable: true
            }));
            results.join('|');
            "#,
        ),
        "v:false"
    );
    assert!(requests.lock().unwrap().is_empty());

    // A trusted copy shortcut is the wrong direction for reading.
    eval(&mut rt, "results = []");
    trusted_keydown(&mut rt, "c", 67);
    assert_eq!(eval(&mut rt, "results.join('|')"), "c:false");
    assert!(requests.lock().unwrap().is_empty());

    // Only the trusted paste shortcut authorizes a single synchronous read.
    eval(&mut rt, "results = []");
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "results.join('|')"), "v:true");
    assert_eq!(eval(&mut rt, "field.value"), "SECRET");
    assert_eq!(*requests.lock().unwrap(), vec![None::<String>]);
    assert_eq!(eval(&mut rt, "document.execCommand('paste')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "SECRET");
}

#[test]
fn exec_command_paste_denied_by_clipboard_policy_and_opaque_frame() {
    use ferrum_js::fullscreen::PermissionsPolicy;

    // Cross-origin iframe without `allow`: default allowlist `self` denies clipboard.
    let parent = PermissionsPolicy::default();
    let cross = PermissionsPolicy::inherit_for_iframe(
        &parent,
        "https://app.example",
        None,
        false,
        Some("https://ads.example"),
        "https://ads.example",
        false,
    );
    assert!(!cross.allows_self("clipboard-read", "https://ads.example"));
    assert!(!cross.allows_self("clipboard-write", "https://ads.example"));
    // Same-origin child keeps the default self allowance.
    let same = PermissionsPolicy::inherit_for_iframe(
        &parent,
        "https://app.example",
        None,
        false,
        None,
        "https://app.example",
        false,
    );
    assert!(same.allows_self("clipboard-read", "https://app.example"));
    assert!(same.allows_self("clipboard-write", "https://app.example"));
    // Container `allow` delegates the feature explicitly (`'src'` default).
    let delegated = PermissionsPolicy::inherit_for_iframe(
        &parent,
        "https://app.example",
        Some("clipboard-read"),
        false,
        Some("https://ads.example"),
        "https://ads.example",
        false,
    );
    assert!(delegated.allows_self("clipboard-read", "https://ads.example"));

    // A runtime restricted by the document policy refuses even a trusted
    // shortcut, and never calls the clipboard IPC for a denied read.
    let mut rt = runtime_url(
        r#"<!doctype html><body><input id="field" value="abc"></body>"#,
        "https://ads.example/frame",
    );
    let requests = install_clipboard_peer(&mut rt, Some("SECRET".to_owned()));
    rt.restrict_clipboard(false, false);
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 2);
        window.pasteResult = null;
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'v') window.pasteResult = document.execCommand('paste');
        });
        "#,
    );
    rt.note_user_input();
    assert_eq!(
        eval(
            &mut rt,
            "document.execCommand('copy') + '|' + document.execCommand('cut') + '|' + document.execCommand('paste')",
        ),
        "false|false|false"
    );
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "window.pasteResult"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abc");
    assert!(requests.lock().unwrap().is_empty());

    // An opaque frame (sandboxed / cross-origin realm model) is also refused.
    let mut rt = runtime(
        r#"<!doctype html><body><input id="field" value="abc"></body>"#,
    );
    let requests = install_clipboard_peer(&mut rt, Some("SECRET".to_owned()));
    rt.frames.opaque = true;
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 2);
        window.pasteResult = null;
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'v') window.pasteResult = document.execCommand('paste');
        });
        "#,
    );
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "window.pasteResult"), "false");
    assert!(requests.lock().unwrap().is_empty());
}

#[test]
fn exec_command_write_consumes_transient_activation() {
    let mut rt = runtime(
        r#"<!doctype html><body><input id="field" value="abcdef"></body>"#,
    );
    let writes = install_clipboard_peer(&mut rt, Some(String::new()));
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 3);
        "#,
    );

    // No activation: refused.
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "false");
    assert!(writes.lock().unwrap().is_empty());

    // One transient activation authorizes one write, then is spent.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "true");
    assert_eq!(*writes.lock().unwrap(), vec![Some("abc".to_owned())]);
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "false");
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(writes.lock().unwrap().len(), 1);

    // A new gesture allows one more write.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "true");
    assert_eq!(writes.lock().unwrap().len(), 2);

    // A trusted Ctrl+C grant is likewise one-shot.
    eval(
        &mut rt,
        r#"
        window.copyResults = [];
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'c') {
            copyResults.push(document.execCommand('copy'));
            copyResults.push(document.execCommand('copy'));
          }
        });
        field.setSelectionRange(0, 3);
        "#,
    );
    trusted_keydown(&mut rt, "c", 67);
    assert_eq!(eval(&mut rt, "copyResults.join('|')"), "true|false");
    assert_eq!(writes.lock().unwrap().len(), 3);

    // An unsuccessful copy (no selection) must not spend the transient
    // activation: the following successful copy can still write once.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(2, 2);
        window.emptyCopy = null;
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "false");
    assert_eq!(writes.lock().unwrap().len(), 3);
    assert_eq!(
        eval(
            &mut rt,
            r#"
            field.setSelectionRange(0, 3);
            field.value.slice(0, 3);
            document.execCommand('copy');
            "#,
        ),
        "true"
    );
    assert_eq!(writes.lock().unwrap().len(), 4);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );

    // Transient activation is not spent by an unsuccessful cut either.
    rt.note_user_input();
    eval(&mut rt, "field.setSelectionRange(2, 2);");
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(writes.lock().unwrap().len(), 4);
}

#[test]
fn clipboard_handler_spending_transient_activation_blocks_later_write() {
    let mut rt = runtime(
        r#"<!doctype html><body><input id="field" value="abcdef"></body>"#,
    );
    let writes = install_clipboard_peer(&mut rt, Some(String::new()));
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 3);
        window.copyActivationAfter = null;
        window.cutActivationAfter = null;
        field.addEventListener('copy', e => {
            document.body.requestFullscreen();
            copyActivationAfter = navigator.userActivation.isActive;
        }, { once: true });
        field.addEventListener('cut', e => {
            document.body.requestFullscreen();
            cutActivationAfter = navigator.userActivation.isActive;
        }, { once: true });
        "#,
    );

    // `execCommand('copy')` is authorized only by transient activation; its
    // handler spends that activation via requestFullscreen(). The write must
    // not use the already-consumed grant.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "false");
    assert_eq!(eval(&mut rt, "copyActivationAfter"), "false");
    assert!(writes.lock().unwrap().is_empty());
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");

    // Same for cut: the handler spends activation after the copy event was
    // dispatched, so neither the IPC write nor the deletion may happen.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "cutActivationAfter"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert!(writes.lock().unwrap().is_empty());

    // A fresh gesture still authorizes its own one-shot write.
    eval(&mut rt, "field.focus(); field.setSelectionRange(0, 3);");
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "true");
    assert_eq!(writes.lock().unwrap().len(), 1);

    // A trusted shortcut is not spent by a handler consuming transient
    // activation: the captured Shortcut grant stays valid and the write is
    // still performed with the shortcut grant.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        window.trustedCopy = null;
        field.addEventListener('copy', e => {
            document.body.requestFullscreen();
        }, { once: true });
        document.addEventListener('keydown', e => {
            if (e.ctrlKey && e.key === 'c') {
                trustedCopy = document.execCommand('copy');
            }
        }, { once: true });
        "#,
    );
    rt.note_user_input();
    trusted_keydown(&mut rt, "c", 67);
    assert_eq!(eval(&mut rt, "trustedCopy"), "true");
    assert_eq!(writes.lock().unwrap().len(), 2);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );
}

#[test]
fn exec_command_clipboard_grants_follow_direction_and_mixed_shortcuts() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <input id="field" value="abcdef">
        </body>"#,
    );
    let writes = install_clipboard_peer(&mut rt, Some("PASTED".to_owned()));
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        window.copyResult = null;
        window.pasteResult = null;
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'v') {
            copyResult = document.execCommand('copy');
            pasteResult = document.execCommand('paste');
          }
        }, { once: true });
        "#,
    );

    // Ctrl+V with transient activation: execCommand('copy') consumes only the
    // transient grant (the Ctrl+V read shortcut must stay intact), then
    // execCommand('paste') spends the read shortcut. Both operations succeed
    // with their own direction's IPC request.
    rt.note_user_input();
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "copyResult"), "true");
    assert_eq!(eval(&mut rt, "pasteResult"), "true");
    assert_eq!(eval(&mut rt, "field.value"), "PASTEDdef");
    let requests = writes.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], Some("abc".to_owned()));
    assert_eq!(requests[1], None);

    // Ctrl+C followed by execCommand('paste') inside the same handler: the
    // write grant is spent by copy; paste has no read grant, so it returns
    // false without issuing a clipboard read.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        window.copyResult = null;
        window.pasteResult = null;
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'c') {
            copyResult = document.execCommand('copy');
            pasteResult = document.execCommand('paste');
          }
        }, { once: true });
        "#,
    );
    trusted_keydown(&mut rt, "c", 67);
    assert_eq!(eval(&mut rt, "copyResult"), "true");
    assert_eq!(eval(&mut rt, "pasteResult"), "false");
    assert_eq!(writes.lock().unwrap().len(), 3);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");

    // A pending navigator.clipboard.writeText shares the one-shot write grant:
    // execCommand('copy') rejects it and suppresses finish's second IPC write.
    eval(
        &mut rt,
        r#"
        window.pendingState = 'pending';
        window.cmdResult = null;
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'c') {
            navigator.clipboard.writeText('PENDING').then(
              () => pendingState = 'ok',
              err => pendingState = err.name
            );
            cmdResult = document.execCommand('copy');
          }
        }, { once: true });
        "#,
    );
    trusted_keydown(&mut rt, "c", 67);
    assert_eq!(eval(&mut rt, "cmdResult"), "true");
    assert_eq!(eval(&mut rt, "pendingState"), "NotAllowedError");
    assert_eq!(writes.lock().unwrap().len(), 4);

    // A pending readText shares the one-shot read grant: execCommand('paste')
    // consumes it, rejecting the pending promise without a second IPC read.
    eval(
        &mut rt,
        r#"
        field.value = '';
        field.focus();
        field.setSelectionRange(0, 0);
        window.pendingState = 'pending';
        window.cmdResult = null;
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'v') {
            navigator.clipboard.readText().then(
              v => pendingState = 'ok:' + v,
              err => pendingState = err.name
            );
            cmdResult = document.execCommand('paste');
          }
        }, { once: true });
        "#,
    );
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "cmdResult"), "true");
    assert_eq!(eval(&mut rt, "pendingState"), "NotAllowedError");
    assert_eq!(eval(&mut rt, "field.value"), "PASTED");
    assert_eq!(writes.lock().unwrap().len(), 5);
    assert_eq!(writes.lock().unwrap().last().unwrap(), &None);
}

#[test]
fn exec_command_cut_keeps_selection_when_write_fails_or_nothing_to_write() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <input id="field" value="abcdef">
        <div id="ce" contenteditable="true"><img id="pic" alt="pic"></div>
        </body>"#,
    );
    // The host rejects clipboard writes.
    let requests = install_clipboard_peer_with(&mut rt, None, false);
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        window.ce = document.getElementById('ce');
        field.focus();
        field.setSelectionRange(0, 3);
        "#,
    );

    // Text selection: the failed write leaves the input intact.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(eval(&mut rt, "field.selectionStart + ':' + field.selectionEnd"), "0:3");
    assert_eq!(*requests.lock().unwrap(), vec![Some("abc".to_owned())]);
    let after_failed_write = requests.lock().unwrap().len();

    // `<img>`-only selection has no text payload: nothing is written or cut.
    eval(
        &mut rt,
        r#"
        ce.focus();
        getSelection().setBaseAndExtent(ce, 0, ce, 1);
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "document.getElementById('pic') !== null"), "true");
    assert_eq!(requests.lock().unwrap().len(), after_failed_write);

    // Direct default cut on an image selection also refuses to delete.
    assert!(!ferrum_js::clipboard_default_cut(&mut rt));
    assert_eq!(eval(&mut rt, "document.getElementById('pic') !== null"), "true");

    // Empty selection: nothing to write, nothing to delete.
    eval(
        &mut rt,
        r#"
        getSelection().collapse(ce, 0);
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "document.getElementById('pic') !== null"), "true");
    assert_eq!(requests.lock().unwrap().len(), after_failed_write);
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
}

#[test]
fn exec_command_cut_reports_false_when_default_deletion_is_canceled_or_moved() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <input id="field" value="abcdef">
        <div id="ce" contenteditable="true">Hello world</div>
        </body>"#,
    );
    let writes = install_clipboard_peer(&mut rt, Some(String::new()));
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        window.ce = document.getElementById('ce');
        field.focus();
        field.setSelectionRange(0, 3);
        "#,
    );

    // beforeinput cancels the default deleteByCut: clipboard write succeeds,
    // but execCommand('cut') reports false and keeps content/selection.
    eval(
        &mut rt,
        r#"
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') e.preventDefault();
        }, { once: true });
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(eval(&mut rt, "field.selectionStart + ':' + field.selectionEnd"), "0:3");
    assert_eq!(*writes.lock().unwrap(), vec![Some("abc".to_owned())]);
    // The clipboard write succeeded, so transient activation was spent even
    // though the deletion was canceled and `execCommand('cut')` is false.
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "false");
    assert_eq!(writes.lock().unwrap().len(), 1);

    // cut event handler shifts/collapses the selection without preventDefault:
    // clipboard write succeeds, default cut cannot remove a collapsed range.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('cut', () => field.setSelectionRange(0, 0), { once: true });
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(writes.lock().unwrap().len(), 2);
    assert_eq!(writes.lock().unwrap().last().unwrap().as_deref(), Some("abc"));

    // beforeinput handler collapses the selection to a nonzero offset without
    // canceling the event: the copied text is `abc`, so the default cut must
    // not expand the collapsed caret backward and delete `d`.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') field.setSelectionRange(4, 4);
        }, { once: true });
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(eval(&mut rt, "field.selectionStart + ':' + field.selectionEnd"), "4:4");
    assert_eq!(writes.lock().unwrap().len(), 3);
    assert_eq!(writes.lock().unwrap().last().unwrap().as_deref(), Some("abc"));

    // Contenteditable selection with canceled beforeinput keeps content and
    // reports false after the write.
    eval(
        &mut rt,
        r#"
        ce.focus();
        var text = ce.firstChild;
        getSelection().setBaseAndExtent(text, 0, text, 5);
        ce.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') e.preventDefault();
        }, { once: true });
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('cut')"), "false");
    assert_eq!(eval(&mut rt, "ce.textContent"), "Hello world");
    assert_eq!(
        eval(&mut rt, "getSelection().toString()"),
        "Hello"
    );
    assert_eq!(writes.lock().unwrap().len(), 4);

    // The same contract holds for a trusted Ctrl+X shortcut: the successful
    // write spends the shortcut grant even though the canceled deletion makes
    // `execCommand('cut')` return false, so an immediate retry fails without
    // another IPC write.
    eval(
        &mut rt,
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        window.trustedCut = null;
        window.trustedRetry = null;
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') e.preventDefault();
        }, { once: true });
        document.addEventListener('keydown', e => {
            if (e.ctrlKey && e.key === 'x') {
                trustedCut = document.execCommand('cut');
                trustedRetry = document.execCommand('cut');
            }
        }, { once: true });
        "#,
    );
    trusted_keydown(&mut rt, "x", 88);
    assert_eq!(eval(&mut rt, "trustedCut"), "false");
    assert_eq!(eval(&mut rt, "trustedRetry"), "false");
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(writes.lock().unwrap().len(), 5);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );
}

#[test]
fn editing_and_clipboard_helpers_do_not_leak_temporary_ranges() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <div id="ce" contenteditable="true"><p id="p">Hello <b id="b">big</b> world</p></div>
        </body>"#,
    );
    eval(
        &mut rt,
        r#"
        window.ce = document.getElementById('ce');
        ce.focus();
        var text = document.querySelector('p').firstChild;
        getSelection().setBaseAndExtent(text, 5, text, 5);
        "#,
    );
    let baseline = rt.ranges.len();
    assert_eq!(eval(&mut rt, "document.execCommand('insertParagraph')"), "true");
    assert_eq!(
        rt.ranges.len(),
        baseline,
        "split_block_tail left temporary RangeState entries in rt.ranges"
    );
    for _ in 0..3 {
        let _ = eval(&mut rt, "document.execCommand('insertParagraph')");
        assert_eq!(
            rt.ranges.len(),
            baseline,
            "split_block_tail left temporary RangeState entries in rt.ranges"
        );
    }

    eval(
        &mut rt,
        r#"
        ce.innerHTML = 'Hello <b id="b">big</b> world';
        ce.focus();
        var t = ce.firstChild;
        var bt = ce.querySelector('b').firstChild;
        getSelection().setBaseAndExtent(t, 2, bt, 2);
        "#,
    );
    let before_copy = rt.ranges.len();
    for _ in 0..4 {
        let copy = clipboard_copy_event(&mut rt, false, "");
        assert!(copy.handled && !copy.prevented);
        assert_eq!(copy.plain, "llo bi");
        assert!(copy.html.is_some());
    }
    assert_eq!(
        rt.ranges.len(),
        before_copy,
        "clone_range_fragment left temporary RangeState entries in rt.ranges"
    );
}

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn new(html: &str) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        Self::open(&url)
    }

    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
        let mut page = Self { app, window };
        page.load();
        page
    }

    fn load(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "navigation did not settle"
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

    fn eval(&mut self, expression: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = js.eval_script(expression).unwrap();
        let result = js.val_to_string(&value);
        self.app.tick(&mut self.window);
        result
    }

    fn key(&mut self, key: Key, key_code: u32, mods: Modifiers) {
        let code = match key {
            Key::Char(c) => format!("Key{}", c.to_ascii_uppercase()),
            _ => format!("{key:?}"),
        };
        self.app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: code.clone(),
                key_code,
                modifiers: mods,
                repeat: false,
            },
            &mut self.window,
        );
        self.app.handle_event(
            WindowEvent::KeyUp {
                key,
                code,
                key_code,
                modifiers: mods,
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }
}

#[test]
fn keyboard_clipboard_events_reach_page_handlers_and_use_existing_ipc() {
    let mut page = Page::new(
        r#"<!doctype html><body>
        <input id="field" value="hello">
        <div id="ce" contenteditable="true">Hello world</div>
        <script>
          window.log = [];
          window.field = document.getElementById('field');
          window.ce = document.getElementById('ce');
          for (const type of ['copy', 'cut', 'paste']) {
            field.addEventListener(type, e => {
              log.push(type + ':' + e.isTrusted + ':' + e.clipboardData.getData('text/plain'));
            });
          }
          field.addEventListener('beforeinput', e => {
            log.push('b:' + e.inputType + ':' + e.data + ':' +
              (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null'));
          });
          field.addEventListener('input', e => {
            log.push('i:' + e.inputType + ':' + e.data + ':' +
              (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null'));
          });
          ce.addEventListener('paste', e => {
            log.push('ce-paste:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain'));
          });
        </script>
        </body>"#,
    );
    let (mut client, writes) = clipboard_client(Some("PASTED".to_owned()));
    let renderer = client.renderer.take().unwrap();
    let tab = page.app.cur_tab_mut();
    tab.http.renderer = Some(renderer.clone());
    tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);

    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    page.eval("field.focus(); field.setSelectionRange(0, 5); log = [];");
    page.key(Key::Char('c'), 67, ctrl);
    assert_eq!(page.eval("log.join('|')"), "copy:true:hello");
    assert_eq!(*writes.lock().unwrap(), vec![Some("hello".to_owned())]);

    // Handler-provided format + preventDefault replaces the default copy.
    page.eval(
        r#"
        log = [];
        field.addEventListener('copy', e => {
            e.clipboardData.setData('text/plain', 'CUSTOM');
            e.preventDefault();
        }, { once: true });
        field.setSelectionRange(0, 5);
        "#,
    );
    page.key(Key::Char('c'), 67, ctrl);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("CUSTOM")
    );
    assert_eq!(page.eval("log.join('|')"), "copy:true:hello");

    // Preventing cut keeps the input text.
    page.eval(
        r#"
        log = [];
        field.addEventListener('cut', e => {
            e.clipboardData.setData('text/plain', 'CUT!');
            e.preventDefault();
        }, { once: true });
        field.setSelectionRange(0, 5);
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("field.value"), "hello");
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("CUT!")
    );
    assert_eq!(page.eval("log.join('|')"), "cut:true:hello");

    // Default cut deletes and fires beforeinput/input with dataTransfer.
    page.eval("log = []; field.value = 'abcdef'; field.focus(); field.setSelectionRange(0, 3);");
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("field.value"), "def");
    assert_eq!(
        page.eval("log.join('|')"),
        "cut:true:abc|b:deleteByCut:null:abc|i:deleteByCut:null:abc"
    );

    // Default paste reads the clipboard and updates the field.
    page.eval("log = []; field.value = ''; field.focus(); field.setSelectionRange(0, 0);");
    page.key(Key::Char('v'), 86, ctrl);
    assert_eq!(page.eval("field.value"), "PASTED");
    assert_eq!(
        page.eval("log.join('|')"),
        "paste:true:PASTED|b:insertFromPaste:PASTED:PASTED|i:insertFromPaste:PASTED:PASTED"
    );

    // Contenteditable Selection copy and paste go through the same events.
    page.eval(
        r#"
        log = [];
        ce.focus();
        ce.addEventListener('copy', e => {
            log.push('ce-copy:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain'));
        }, { once: true });
        var text = ce.firstChild;
        getSelection().setBaseAndExtent(text, 0, text, 5);
        "#,
    );
    page.key(Key::Char('c'), 67, ctrl);
    assert_eq!(page.eval("log.join('|')"), "ce-copy:true:Hello");
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("Hello")
    );
    page.eval(
        r#"
        log = [];
        ce.focus();
        var text = ce.firstChild;
        getSelection().setBaseAndExtent(text, 6, text, 11);
        "#,
    );
    page.key(Key::Char('v'), 86, ctrl);
    assert_eq!(page.eval("ce.textContent"), "Hello PASTED");
    assert_eq!(page.eval("log.join('|')"), "ce-paste:true:PASTED");
}

#[test]
fn keyboard_cut_keeps_content_when_clipboard_write_fails_or_only_image() {
    let mut page = Page::new(
        r#"<!doctype html><body>
        <input id="field" value="hello">
        <div id="ce" contenteditable="true"><img id="pic" alt="pic"></div>
        <div id="textce" contenteditable="true">Hello world</div>
        </body>"#,
    );
    // The host rejects every clipboard write.
    let (mut client, requests) = clipboard_client_with(Some(String::new()), false);
    let renderer = client.renderer.take().unwrap();
    let tab = page.app.cur_tab_mut();
    tab.http.renderer = Some(renderer.clone());
    tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };

    // Ctrl+X with a rejected write leaves the input untouched.
    page.eval(
        "var f = document.getElementById('field'); f.focus(); f.setSelectionRange(0, 3);",
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("document.getElementById('field').value"), "hello");
    assert_eq!(requests.lock().unwrap().len(), 1);

    // Ctrl+X on an `<img>`-only selection has nothing to write, so the
    // element stays and no clipboard IPC is attempted.
    page.eval(
        r#"
        var ce = document.getElementById('ce');
        ce.focus();
        getSelection().setBaseAndExtent(ce, 0, ce, 1);
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("document.getElementById('pic') !== null"), "true");
    assert_eq!(requests.lock().unwrap().len(), 1);

    // Contenteditable text selection + rejected write: content and selection
    // stay intact with a single clipboard IPC attempt.
    page.eval(
        r#"
        var textce = document.getElementById('textce');
        textce.focus();
        var t = textce.firstChild;
        getSelection().setBaseAndExtent(t, 0, t, 5);
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("document.getElementById('textce').textContent"), "Hello world");
    assert_eq!(
        page.eval("getSelection().toString() + ':' + getSelection().anchorOffset + ':' + getSelection().focusOffset"),
        "Hello:0:5"
    );
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[test]
fn exec_command_clipboard_commands_are_not_reentrant() {
    let mut rt = runtime(
        r#"<!doctype html><body><input id="field" value="abcdef"></body>"#,
    );
    let writes = install_clipboard_peer(&mut rt, Some("PASTED".to_owned()));
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 3);
        window.innerCopy = null;
        window.innerCut = null;
        field.addEventListener('copy', e => {
          innerCopy = document.execCommand('copy');
          innerCut = document.execCommand('cut');
        }, { once: true });
        "#,
    );
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "true");
    assert_eq!(eval(&mut rt, "innerCopy + '|' + innerCut"), "false|false");
    // Only the outer command wrote to the clipboard; the reentrant calls were
    // refused before any second IPC request.
    assert_eq!(*writes.lock().unwrap(), vec![Some("abc".to_owned())]);
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");

    // Trusted Ctrl+C grant: a copy handler that reenters execCommand sees
    // false and the single granted IPC write is still the only one.
    eval(
        &mut rt,
        r#"
        field.focus();
        field.setSelectionRange(0, 3);
        window.outerCopy = null;
        window.innerCopy = null;
        window.innerCut = null;
        field.addEventListener('copy', e => {
          innerCopy = document.execCommand('copy');
          innerCut = document.execCommand('cut');
        }, { once: true });
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'c') {
            outerCopy = document.execCommand('copy');
          }
        }, { once: true });
        "#,
    );
    trusted_keydown(&mut rt, "c", 67);
    assert_eq!(
        eval(&mut rt, "outerCopy + '|' + innerCopy + '|' + innerCut"),
        "true|false|false"
    );
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");
    assert_eq!(writes.lock().unwrap().len(), 2);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );

    // Paste handler reentrancy: one read, inner execCommand('paste') is false.
    eval(
        &mut rt,
        r#"
        field.value = '';
        field.focus();
        field.setSelectionRange(0, 0);
        window.innerPaste = null;
        document.addEventListener('keydown', e => {
          if (e.ctrlKey && e.key === 'v') {
            field.addEventListener('paste', e => {
              innerPaste = document.execCommand('paste');
            }, { once: true });
            window.outerPaste = document.execCommand('paste');
          }
        }, { once: true });
        "#,
    );
    trusted_keydown(&mut rt, "v", 86);
    assert_eq!(eval(&mut rt, "outerPaste + '|' + innerPaste"), "true|false");
    assert_eq!(eval(&mut rt, "field.value"), "PASTED");
    assert_eq!(writes.lock().unwrap().len(), 3);
    assert_eq!(writes.lock().unwrap().last().unwrap(), &None);
}

#[test]
fn keyboard_cut_focused_text_control_reports_write_and_cancel_failures() {
    let mut page = Page::new(
        r#"<!doctype html><body>
        <input id="field" value="abcdef">
        <textarea id="area">abcdef</textarea>
        </body>"#,
    );
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    // Reject every clipboard write.
    let (mut client, requests) = clipboard_client_with(None, false);
    let renderer = client.renderer.take().unwrap();
    {
        let tab = page.app.cur_tab_mut();
        tab.http.renderer = Some(renderer.clone());
        tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    }
    let mut storage = BrowserStorage::in_memory();
    page.eval("field.focus(); field.setSelectionRange(0, 3);");
    let handled = page.app.cur_tab_mut().handle_key_down(
        Key::Char('x'),
        "KeyX",
        88,
        ctrl,
        false,
        &mut storage,
    );
    assert!(!handled, "failed clipboard write must report Ctrl+X unhandled");
    assert_eq!(page.eval("field.value"), "abcdef");
    assert_eq!(page.eval("field.selectionStart + ':' + field.selectionEnd"), "0:3");
    assert_eq!(requests.lock().unwrap().len(), 1);
    // Same contract in a textarea.
    page.eval("area.focus(); area.setSelectionRange(1, 4);");
    let handled = page.app.cur_tab_mut().handle_key_down(
        Key::Char('x'),
        "KeyX",
        88,
        ctrl,
        false,
        &mut storage,
    );
    assert!(!handled, "failed write in textarea must report Ctrl+X unhandled");
    assert_eq!(page.eval("area.value"), "abcdef");
    assert_eq!(requests.lock().unwrap().len(), 2);

    // Accepting host: the write succeeds, but `beforeinput` cancels the
    // default deleteByCut, so Ctrl+X still reports false and keeps content.
    let (mut client, writes) = clipboard_client(Some(String::new()));
    let renderer = client.renderer.take().unwrap();
    {
        let tab = page.app.cur_tab_mut();
        tab.http.renderer = Some(renderer.clone());
        tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    }
    page.eval(
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') e.preventDefault();
        }, { once: true });
        "#,
    );
    let handled = page.app.cur_tab_mut().handle_key_down(
        Key::Char('x'),
        "KeyX",
        88,
        ctrl,
        false,
        &mut storage,
    );
    assert!(!handled, "canceled default cut must report Ctrl+X unhandled");
    assert_eq!(page.eval("field.value"), "abcdef");
    assert_eq!(page.eval("field.selectionStart + ':' + field.selectionEnd"), "0:3");
    assert_eq!(*writes.lock().unwrap(), vec![Some("abc".to_owned())]);

    // A `beforeinput` handler that collapses the selection to a nonzero
    // offset without canceling must not let Ctrl+X delete the character
    // before the new caret (the copied text was `abc`, not `d`).
    page.eval(
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') field.setSelectionRange(4, 4);
        }, { once: true });
        "#,
    );
    let handled = page.app.cur_tab_mut().handle_key_down(
        Key::Char('x'),
        "KeyX",
        88,
        ctrl,
        false,
        &mut storage,
    );
    assert!(!handled, "collapsed selection after beforeinput must report Ctrl+X unhandled");
    assert_eq!(page.eval("field.value"), "abcdef");
    assert_eq!(page.eval("field.selectionStart + ':' + field.selectionEnd"), "4:4");
    assert_eq!(writes.lock().unwrap().len(), 2);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );
}

#[test]
fn keyboard_native_cut_failure_preserves_transient_activation() {
    let (base, server) = common::server(1, |_| {
        common::response(
            "200 OK",
            "Content-Type: text/html\r\n",
            "<!doctype html><body><input id='field' value='abcdef'></body>",
        )
    });
    let mut page = Page::open(&base);
    server.join().unwrap();
    let (mut client, writes) = clipboard_client(Some(String::new()));
    let renderer = client.renderer.take().unwrap();
    {
        let tab = page.app.cur_tab_mut();
        tab.http.renderer = Some(renderer.clone());
        tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    }
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    page.eval(
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') e.preventDefault();
        }, { once: true });
        "#,
    );
    {
        let js = page.app.cur_tab_mut().js.as_mut().unwrap();
        js.note_user_input();
    }
    let mut storage = BrowserStorage::in_memory();
    let handled = page.app.cur_tab_mut().handle_key_down(
        Key::Char('x'),
        "KeyX",
        88,
        ctrl,
        false,
        &mut storage,
    );
    assert!(!handled);
    // A failed native cut does not spend the page's transient activation: the
    // write it already performed came from the host shortcut path.
    assert_eq!(page.eval("document.execCommand('copy')"), "true");
    assert_eq!(
        *writes.lock().unwrap(),
        vec![Some("abc".to_owned()), Some("abc".to_owned())]
    );
}

#[test]
fn keyboard_cut_canceled_by_beforeinput_keeps_content_and_selection() {
    let mut page = Page::new(
        r#"<!doctype html><body>
        <div id="ce" contenteditable="true">Hello world</div>
        </body>"#,
    );
    let (mut client, writes) = clipboard_client(Some(String::new()));
    let renderer = client.renderer.take().unwrap();
    let tab = page.app.cur_tab_mut();
    tab.http.renderer = Some(renderer.clone());
    tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    page.eval(
        r#"
        var ce = document.getElementById('ce');
        ce.focus();
        var t = ce.firstChild;
        getSelection().setBaseAndExtent(t, 0, t, 5);
        ce.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') e.preventDefault();
        });
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("ce.textContent"), "Hello world");
    assert_eq!(page.eval("getSelection().toString()"), "Hello");
    assert_eq!(*writes.lock().unwrap(), vec![Some("Hello".to_owned())]);
}

#[test]
fn selection_html_copy_cross_node_editing_and_design_mode() {
    let mut rt = runtime(
        r#"<!doctype html><body>
        <div id="ce" contenteditable="true">Hello <b id="b">big</b> world</div>
        <div id="dm"></div>
        </body>"#,
    );
    eval(
        &mut rt,
        r#"
        window.log = [];
        window.ce = document.getElementById('ce');
        const ce = window.ce;
        ce.addEventListener('copy', e => {
            log.push('copy:' + e.isTrusted + ':' +
                e.clipboardData.getData('text/html') + ':' + e.clipboardData.types.join(','));
        });
        ce.focus();
        var text = ce.firstChild;
        var bold = document.getElementById('b').firstChild;
        getSelection().setBaseAndExtent(text, 2, bold, 2);
        "#,
    );
    let copy = clipboard_copy_event(&mut rt, false, "");
    assert!(copy.handled && !copy.prevented);
    assert_eq!(copy.plain, "llo bi");
    assert_eq!(copy.html.as_deref(), Some("llo <b id=\"b\">bi</b>"));
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "copy:true:llo <b id=\"b\">bi</b>:text/plain,text/html"
    );

    // Cross-node deletion collapses the selection between the split text
    // nodes and removes fully/partially contained inline markup.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var text = ce.firstChild;
            var bold = document.getElementById('b').firstChild;
            var sel = getSelection();
            sel.setBaseAndExtent(text, 2, bold, 2);
            const ok = document.execCommand('delete');
            ok + '|' + ce.textContent + '|' + sel.isCollapsed + '|' + (sel.anchorNode === ce) + '|' + sel.anchorOffset;
            "#,
        ),
        "true|Heg world|true|true|1"
    );

    // Cross-node paste replaces the selected markup with text/plain.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            ce.innerHTML = 'Hello <b>big</b> world';
            ce.focus();
            var t = ce.firstChild;
            var bt = ce.querySelector('b').firstChild;
            getSelection().setBaseAndExtent(t, 2, bt, 2);
            'ok';
            "#,
        ),
        "ok"
    );
    let paste = clipboard_paste_action(&mut rt, "X", None);
    assert!(paste.handled && !paste.prevented && paste.inserted);
    assert_eq!(eval(&mut rt, "ce.textContent"), "HeXg world");

    // Default cut of a contenteditable Selection fires beforeinput/input and
    // removes the selected text.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            ce.innerHTML = 'Hello world';
            ce.focus();
            var t2 = ce.firstChild;
            getSelection().setBaseAndExtent(t2, 0, t2, 5);
            window.cutlog = [];
            ce.addEventListener('beforeinput', e => cutlog.push('b:' + e.inputType), { once: true });
            ce.addEventListener('input', e => cutlog.push('i:' + e.inputType), { once: true });
            'ok';
            "#,
        ),
        "ok"
    );
    let cut = clipboard_copy_event(&mut rt, true, "");
    assert!(cut.handled && !cut.prevented && cut.editable);
    assert_eq!(cut.plain, "Hello");
    assert!(ferrum_js::clipboard_default_cut(&mut rt));
    assert_eq!(eval(&mut rt, "ce.textContent"), " world");
    assert_eq!(
        eval(&mut rt, "cutlog.join('|')"),
        "b:deleteByCut|i:deleteByCut"
    );

    // designMode makes the document editable and routes commands to it.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var out = [];
            ce.contentEditable = 'false';
            ce.blur();
            document.designMode = 'on';
            var dm = document.getElementById('dm');
            dm.textContent = 'abc';
            var sel = getSelection();
            sel.setBaseAndExtent(dm.firstChild, 1, dm.firstChild, 1);
            out.push(document.queryCommandEnabled('insertText'));
            out.push(document.execCommand('insertText', false, 'X'));
            out.push(dm.textContent, sel.isCollapsed, sel.anchorOffset);
            document.designMode = 'off';
            out.push(document.queryCommandEnabled('insertText'));
            out.join(';');
            "#,
        ),
        "true;true;aXbc;true;2;false"
    );
}

#[test]
fn native_cut_rejects_collapsed_or_shifted_selection_after_beforeinput() {
    let mut page = Page::new(
        r#"<!doctype html><body>
        <input id="field" value="abcdef">
        <textarea id="area">abcdef</textarea>
        </body>"#,
    );
    let (mut client, writes) = clipboard_client(Some(String::new()));
    let renderer = client.renderer.take().unwrap();
    {
        let tab = page.app.cur_tab_mut();
        tab.http.renderer = Some(renderer.clone());
        tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    }
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    // A handler that collapses the selection to a nonzero offset without
    // canceling must not let Ctrl+X expand backward and delete the character
    // before the new caret (the copied text was `abc`, not `d`).
    page.eval(
        r#"
        window.field = document.getElementById('field');
        window.area = document.getElementById('area');
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') field.setSelectionRange(4, 4);
        }, { once: true });
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("field.value"), "abcdef");
    assert_eq!(page.eval("field.selectionStart + ':' + field.selectionEnd"), "4:4");
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(writes.lock().unwrap()[0].as_deref(), Some("abc"));

    // A handler that moves the selection to another non-collapsed range must
    // not delete text beyond the copied range either.
    page.eval(
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        field.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') field.setSelectionRange(2, 5);
        }, { once: true });
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("field.value"), "abcdef");
    assert_eq!(page.eval("field.selectionStart + ':' + field.selectionEnd"), "2:5");
    assert_eq!(writes.lock().unwrap().len(), 2);
    assert_eq!(writes.lock().unwrap()[1].as_deref(), Some("abc"));

    // Same refusal for a textarea.
    page.eval(
        r#"
        area.value = 'abcdef';
        area.focus();
        area.setSelectionRange(0, 3);
        area.addEventListener('beforeinput', e => {
            if (e.inputType === 'deleteByCut') area.setSelectionRange(1, 4);
        }, { once: true });
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("area.value"), "abcdef");
    assert_eq!(writes.lock().unwrap().len(), 3);
    assert_eq!(writes.lock().unwrap()[2].as_deref(), Some("abc"));
}

#[test]
fn exec_command_copy_popup_handler_spending_activation_blocks_write() {
    let mut rt = runtime(
        r#"<!doctype html><body><input id="field" value="abcdef"></body>"#,
    );
    let writes = install_clipboard_peer(&mut rt, Some(String::new()));
    eval(
        &mut rt,
        r#"
        window.field = document.getElementById('field');
        field.focus();
        field.setSelectionRange(0, 3);
        window.activationAfter = null;
        field.addEventListener('copy', e => {
            window.open('https://example.test/popup', '_blank');
            activationAfter = navigator.userActivation.isActive;
        }, { once: true });
        "#,
    );
    // `execCommand('copy')` authorized only by transient activation; the copy
    // handler opens a popup, spending that activation. The captured transient
    // grant must not authorize the clipboard IPC write.
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "false");
    assert_eq!(eval(&mut rt, "activationAfter"), "false");
    assert!(writes.lock().unwrap().is_empty());
    assert_eq!(eval(&mut rt, "field.value"), "abcdef");

    // A fresh gesture still authorizes its own one-shot write.
    eval(&mut rt, "field.focus(); field.setSelectionRange(0, 3);");
    rt.note_user_input();
    assert_eq!(eval(&mut rt, "document.execCommand('copy')"), "true");
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(
        writes.lock().unwrap().last().unwrap().as_deref(),
        Some("abc")
    );
}

#[test]
fn native_cut_handler_running_in_child_iframe_links_runtime() {
    let (base, server) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "", "");
        }
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body>
        <input id="field" value="abcdef">
        <iframe id="child" srcdoc="<!doctype html><body><script>
          window.calls = 0;
          window.ping = function() { window.calls++; return true; };
        </script></body>"></iframe>
        </body>"#,
        )
    });
    let mut page = Page::open(&base);
    server.join().unwrap();
    let (mut client, writes) = clipboard_client(Some(String::new()));
    let renderer = client.renderer.take().unwrap();
    {
        let tab = page.app.cur_tab_mut();
        tab.http.renderer = Some(renderer.clone());
        tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    }
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    page.eval(
        r#"
        window.field = document.getElementById('field');
        window.child = document.getElementById('child');
        field.focus();
        field.setSelectionRange(0, 3);
        window.beforeinputChildCalls = null;
        field.addEventListener('beforeinput', e => {
            if (e.inputType !== 'deleteByCut') return;
            const pinged = child.contentWindow.ping();
            beforeinputChildCalls = child.contentWindow.calls;
            // The handler calls the child before deciding whether to cancel.
            if (pinged) e.preventDefault();
        }, { once: true });
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("beforeinputChildCalls"), "1");
    assert_eq!(page.eval("field.value"), "abcdef");
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(writes.lock().unwrap()[0].as_deref(), Some("abc"));

    // Default deletion that is not canceled also runs the `input` handler with
    // the child runtime linked.
    page.eval(
        r#"
        field.value = 'abcdef';
        field.focus();
        field.setSelectionRange(0, 3);
        window.beforeinputChildCalls = null;
        window.inputChildCalls = null;
        field.addEventListener('beforeinput', e => {
            if (e.inputType !== 'deleteByCut') return;
            child.contentWindow.ping();
            beforeinputChildCalls = child.contentWindow.calls;
        }, { once: true });
        field.addEventListener('input', e => {
            if (e.inputType !== 'deleteByCut') return;
            child.contentWindow.ping();
            inputChildCalls = child.contentWindow.calls;
        }, { once: true });
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    assert_eq!(page.eval("field.value"), "def");
    assert_eq!(page.eval("beforeinputChildCalls"), "2");
    assert_eq!(page.eval("inputChildCalls"), "3");
    assert_eq!(writes.lock().unwrap().len(), 2);
}

#[test]
fn native_cut_handler_focusing_another_control_keeps_original_target() {
    let (base, server) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "", "");
        }
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><body>
            <input id="first" value="abcdef">
            <input id="second" value="ghijkl">
            </body>"#,
        )
    });
    let mut page = Page::open(&base);
    server.join().unwrap();
    let (mut client, writes) = clipboard_client(Some(String::new()));
    let renderer = client.renderer.take().unwrap();
    {
        let tab = page.app.cur_tab_mut();
        tab.http.renderer = Some(renderer.clone());
        tab.js.as_mut().unwrap().http_client.renderer = Some(renderer);
    }
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    page.eval(
        r#"
        window.first = document.getElementById('first');
        window.second = document.getElementById('second');
        first.focus();
        first.setSelectionRange(0, 3);
        first.addEventListener('cut', e => {
            second.focus();
            second.setSelectionRange(1, 4);
        }, { once: true });
        "#,
    );
    page.key(Key::Char('x'), 88, ctrl);
    // Clipboard holds the original input's selection, but the default deletion
    // must not remove the second control's selection or the original text.
    assert_eq!(page.eval("first.value"), "abcdef");
    assert_eq!(page.eval("second.value"), "ghijkl");
    assert_eq!(
        page.eval("second.selectionStart + ':' + second.selectionEnd"),
        "1:4"
    );
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(writes.lock().unwrap()[0].as_deref(), Some("abc"));

    // Same refusal through execCommand('cut').
    page.eval(
        r#"
        first.value = 'abcdef';
        second.value = 'ghijkl';
        first.focus();
        first.setSelectionRange(0, 3);
        first.addEventListener('cut', e => {
            second.focus();
            second.setSelectionRange(1, 4);
        }, { once: true });
        "#,
    );
    {
        let js = page.app.cur_tab_mut().js.as_mut().unwrap();
        js.note_user_input();
    }
    assert_eq!(page.eval("document.execCommand('cut')"), "false");
    assert_eq!(page.eval("first.value"), "abcdef");
    assert_eq!(page.eval("second.value"), "ghijkl");
    assert_eq!(
        page.eval("second.selectionStart + ':' + second.selectionEnd"),
        "1:4"
    );
    assert_eq!(writes.lock().unwrap().len(), 2);
    assert_eq!(writes.lock().unwrap()[1].as_deref(), Some("abc"));
}
