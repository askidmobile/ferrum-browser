//! T-008c2: ClipboardEvent/DataTransfer and Document.execCommand support.
use ferrum_browser::app::BrowserApp;
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, clipboard_copy_event, clipboard_paste_action};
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

fn clipboard_client(
    read_reply: Option<String>,
) -> (HttpClient, Arc<Mutex<Vec<Option<String>>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    let mut client = HttpClient::for_renderer(Peer::new(move |kind, bytes| {
        assert!(matches!(kind, Service::Clipboard));
        let (document, text) = <(u64, Option<String>)>::decode(&bytes)?;
        assert_eq!(document, 71);
        log2.lock().unwrap().push(text.clone());
        let answer = match text {
            Some(_) => Some(String::new()),
            None => read_reply.clone(),
        };
        answer.encode()
    }));
    client.renderer.as_mut().unwrap().document = 71;
    (client, log)
}

fn install_clipboard_peer(
    rt: &mut JsRuntime,
    read_reply: Option<String>,
) -> Arc<Mutex<Vec<Option<String>>>> {
    let (mut client, log) = clipboard_client(read_reply);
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
        <script>
          window.log = [];
          window.field = document.getElementById('field');
          field.addEventListener('copy', e => log.push('copy:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain')));
          field.addEventListener('cut', e => log.push('cut:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain')));
          field.addEventListener('paste', e => log.push('paste:' + e.isTrusted + ':' + e.clipboardData.getData('text/plain')));
          field.addEventListener('beforeinput', e => log.push('b:' + e.inputType + ':' + e.data + ':' + (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null')));
          field.addEventListener('input', e => log.push('i:' + e.inputType + ':' + e.data + ':' + (e.dataTransfer ? e.dataTransfer.getData('text/plain') : 'null')));
        </script>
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
        "#,
    );

    // Without transient activation/secure shortcut the command is refused.
    assert_eq!(
        eval(
            &mut rt,
            r#"
            field.focus();
            field.setSelectionRange(0, 5);
            document.execCommand('copy') + '|' + document.execCommand('paste');
            "#,
        ),
        "false|false"
    );
    assert!(writes.lock().unwrap().is_empty());

    rt.note_user_input();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            field.setSelectionRange(0, 5);
            const copy = document.execCommand('copy');
            field.setSelectionRange(0, 5);
            copy + '|' + field.value;
            "#,
        ),
        "true|hello world"
    );
    assert_eq!(*writes.lock().unwrap(), vec![Some("hello".to_owned())]);

    // Paste reads the clipboard IPC and inserts text with beforeinput/input.
    eval(
        &mut rt,
        r#"
        log = [];
        field.value = '';
        field.focus();
        field.setSelectionRange(0, 0);
        "#,
    );
    assert_eq!(eval(&mut rt, "document.execCommand('paste')"), "true");
    assert_eq!(eval(&mut rt, "field.value"), "PASTED");
    assert_eq!(
        eval(&mut rt, "log.join('|')"),
        "paste:true:PASTED|b:insertFromPaste:PASTED:PASTED|i:insertFromPaste:PASTED:PASTED"
    );
    assert_eq!(writes.lock().unwrap().last().unwrap(), &None);

    // A copy handler may replace the clipboard payload.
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

    // Cut deletes the selection after a non-canceled cut event.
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
        field.addEventListener('paste', e => {
            log.push('blocked');
            e.preventDefault();
        }, { once: true });
        "#,
    );
    assert_eq!(eval(&mut rt, "document.execCommand('paste')"), "true");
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

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn new(html: &str) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(&url));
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
