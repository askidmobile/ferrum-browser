//! Selector reuse must respect tree order, lookup roots and live state.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn page() -> JsRuntime {
    let html = format!(
        "<!doctype html><body>{}\
         <section id=a><span id=shared class=card>A</span></section>\
         <section id=b><span id=shared class=card>B</span></section>\
         <input id=check type=checkbox><a id=link href='/visited'>link</a>",
        "<div></div>".repeat(100)
    );
    JsRuntime::new(
        parse_html(&html),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

fn run(rt: &mut JsRuntime, script: &str) -> String {
    let value = rt.eval_script(script).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&value)
}

#[test]
fn id_lookup_tracks_duplicate_order_reparenting_removal_and_replacement() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const left = document.getElementById('a'), right = document.getElementById('b');
            const one = left.firstElementChild, two = right.firstElementChild;
            function first(expected) {
              for (let i=0; i<8; ++i) {
                if (document.getElementById('shared') !== expected ||
                    document.querySelector('#shared') !== expected) return false;
              }
              return true;
            }
            const trace = [first(one), document.querySelectorAll('#shared').length];
            document.body.insertBefore(right, left);
            trace.push(first(two), left.querySelector('#shared') === one);
            two.removeAttribute('id');
            trace.push(first(one));
            one.id = 'other';
            trace.push(first(null));
            two.setAttribute('ID', 'shared');
            trace.push(first(two));
            const fragment = document.createDocumentFragment();
            fragment.appendChild(right);
            trace.push(first(null), fragment.getElementById('shared') === two);
            document.body.appendChild(fragment);
            trace.push(first(two));
            right.innerHTML = '<span id=shared>C</span>';
            trace.push(first(right.firstElementChild), two !== right.firstElementChild);
            trace.join('|')
            "#
        ),
        "true|2|true|true|true|true|true|true|true|true|true|true"
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            "right.remove(); [first(null),document.getElementById('other') === one, other === one].join()"
        ),
        "true,true,true"
    );
}

#[test]
fn snapshots_keep_old_nodes_but_do_not_share_js_objects_or_roots() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const a1 = document.querySelector('#a'), b1 = document.querySelector('#b');
            const first = a1.querySelector('.card');
            const old = document.querySelectorAll('section > .card');
            old.marker = 'only old';
            const next = document.querySelectorAll('section > .card');
            const trace = [old !== next, next.marker === undefined,
                           a1.querySelector(':scope > .card') === first,
                           b1.querySelector(':scope > .card').textContent,
                           document.querySelector(':scope > body') === document.body,
                           document.querySelectorAll(':scope > head, :scope > body').length];
            first.className = 'lost';
            trace.push(old.length, document.querySelectorAll('section > .card').length,
                       a1.querySelector('.card') === null, first.matches('.lost'),
                       first.closest('section') === a1);
            a1.innerHTML = '<span class=card>new</span>';
            trace.push(old[0] === first, old[0].textContent, a1.querySelector('.card').textContent);
            const host = document.createElement('div');
            document.body.appendChild(host);
            const shadow = host.attachShadow({mode:'open'});
            shadow.innerHTML = '<span id=shared class=card>shadow</span>';
            trace.push(shadow.getElementById('shared') === shadow.querySelector('#shared'),
                       shadow.querySelector('.card').textContent,
                       document.querySelector('#shared').textContent,
                       document.querySelectorAll('.card').length);
            trace.join('|')
            "#
        ),
        "true|true|true|B|true|2|2|1|true|true|true|true|A|new|true|shadow|B|2"
    );
}

#[test]
fn ancestor_and_detached_trees_keep_the_first_tree_order_match() {
    let mut rt = page();
    // An ancestor claiming an id already held by its descendant becomes the
    // first match; disconnecting the winner restores the next element.
    assert_eq!(
        run(
            &mut rt,
            r#"
            const host = document.createElement('div');
            host.innerHTML = '<span id=dup></span>';
            document.body.appendChild(host);
            const span = host.firstChild;
            const inside = document.getElementById('dup') === span;
            host.id = 'dup';
            const withHost = document.getElementById('dup') === host &&
                document.querySelector('#dup') === host && dup === host;
            host.remove();
            const detached = document.getElementById('dup') === null;
            document.body.appendChild(host);
            const back = document.getElementById('dup') === host;
            [inside, withHost, detached, back].join('|')
            "#
        ),
        "true|true|true|true"
    );
}

#[test]
fn bulk_clear_retargets_remaining_duplicate_ids() {
    let mut rt = page();
    // Clearing a container with duplicate-id children must retarget the
    // index once, keeping the next tree-order winner and empty results.
    assert_eq!(
        run(
            &mut rt,
            r#"
            const box = document.createElement('div');
            document.body.appendChild(box);
            box.innerHTML = '<i id=dup>1</i><i id=dup>2</i><i id=dup>3</i>';
            const firstText = document.getElementById('dup').textContent;
            box.innerHTML = '';
            const empty = document.getElementById('dup') === null;
            box.innerHTML = '<i id=dup>9</i>';
            const refilled = document.getElementById('dup').textContent;
            box.innerHTML = '<i id=dup>a</i><i id=dup>b</i>';
            const winnerA = document.getElementById('dup').textContent;
            box.firstChild.remove();
            const winnerB = document.getElementById('dup').textContent;
            box.remove();
            const gone = document.getElementById('dup') === null;
            [firstText, empty, refilled, winnerA, winnerB, gone].join('|')
            "#
        ),
        "1|true|9|a|b|true"
    );
}

#[test]
fn dynamic_matching_rechecks_state_without_a_tree_mutation() {
    let mut rt = page();
    let check = rt.doc.get_element_by_id("check").unwrap();
    let link = rt.doc.get_element_by_id("link").unwrap();
    let initial = rt.doc.dirty_generation;
    let probe = r#"
       [document.querySelectorAll('input:is(:focus,:hover)').length,
        document.querySelectorAll('input:checked').length,
        document.querySelector('input:focus') !== null,
        document.querySelector('#check').matches(':hover'),
        document.querySelector('a:visited') === null,
        document.querySelector('a:link') !== null].join('|')
    "#;
    assert_eq!(run(&mut rt, probe), "0|0|false|false|true|true");
    rt.focused_node = Some(check);
    rt.view.sources.interaction.hovered.insert(check);
    rt.view
        .sources
        .interaction
        .visited_hrefs
        .insert("/visited".into());
    rt.doc.as_element_mut(check).unwrap().checked = true;
    assert_eq!(run(&mut rt, probe), "1|1|true|true|true|true");
    rt.focused_node = Some(link);
    rt.view.sources.interaction.hovered.clear();
    rt.doc.as_element_mut(check).unwrap().checked = false;
    assert_eq!(run(&mut rt, probe), "0|0|false|false|true|true");
    assert_eq!(rt.doc.dirty_generation, initial);
}

#[test]
fn selector_arguments_run_before_lookup_and_propagate_exceptions() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            let calls=0, errors=0;
            const box = document.querySelector('#a');
            const key = {toString(){calls++; box.innerHTML='<i class=card>'+calls+'</i>'; return '.card'}};
            const first = box.querySelector(key);
            const second = box.querySelector(key);
            const boom = {[Symbol.toPrimitive]() { throw 3 }};
            for (const [obj, method] of [[document,'getElementById'],[document,'querySelector'],
                                         [box,'querySelectorAll'],[box,'matches'],[box,'closest']]) {
              try { obj[method]() } catch (e) { if (e instanceof TypeError) errors++ }
              try { obj[method](Symbol()) } catch (e) { if (e instanceof TypeError) errors++ }
              try { obj[method](boom) } catch (e) { if (e === 3) errors++ }
            }
            let syntax;
            try { document.querySelector('[') } catch (e) { syntax=e.name }
            [first.textContent,second.textContent,calls,errors,syntax].join('|')
            "#
        ),
        "1|2|2|15|SyntaxError"
    );
}

#[test]
fn remove_attribute_node_requires_identity_and_preserves_the_detached_value() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const a=document.getElementById('a'), b=document.getElementById('b');
            a.setAttribute('data-x','first');
            const old=a.getAttributeNode('DATA-X'), errors=[];
            const observer=new MutationObserver(()=>{});
            observer.observe(a,{attributes:true,attributeOldValue:true});
            const removed=a.removeAttributeNode(old);
            const record=observer.takeRecords();
            a.setAttribute('data-x','second');
            for(const fn of [()=>a.removeAttributeNode(old),()=>a.removeAttributeNode(b.getAttributeNode('id')),
                             ()=>a.removeAttributeNode({}),()=>a.removeAttributeNode()]) {
              try{fn()}catch(e){errors.push(e.name)}
            }
            [removed===old,removed.ownerElement===null,removed.value,
             record.length,record[0].oldValue,a.getAttribute('data-x'),
             a.removeAttributeNode.length,errors.join()].join('|')
            "#
        ),
        "true|true|first|1|first|second|1|NotFoundError,NotFoundError,TypeError,TypeError"
    );
}

#[test]
fn text_range_carets_and_utf16_endpoints_follow_actual_glyph_advances() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            document.body.innerHTML='<p style="font:20px Arial;white-space:pre">Wi🌠e\u0301Z</p>';
            const text=document.querySelector('p').firstChild, r=new Range();
            function at(a,b){ r.setStart(text,a); r.setEnd(text,b); return r.getBoundingClientRect() }
            const w=at(0,1), thin=at(1,2), caret=at(1,1), emoji=at(2,4), accent=at(4,6);
            const all=at(0,7), parts=r.getClientRects();
            [r instanceof Range, r.cloneRange() instanceof Range, all instanceof DOMRect,
             parts instanceof DOMRectList, !Array.isArray(parts), parts.length, parts.item(0)===parts[0],
             parts.item(10)===null, Array.from(parts).length,
             w.width>thin.width, thin.width>0, caret.width===0, caret.height>0,
             Math.abs(caret.left-w.right)<0.01, all.width>w.width,
             emoji.width===at(2,3).width, emoji.width===at(3,4).width,
             accent.width===at(4,5).width, accent.width===at(5,6).width].join('|')
            "#
        ),
        "true|true|true|true|true|1|true|true|1|true|true|true|true|true|true|true|true|true|true"
    );
}

#[test]
fn multiline_ranges_use_client_coordinates_and_snapshot_prior_rects() {
    let mut rt = page();
    run(
        &mut rt,
        r#"
        document.body.innerHTML='<div style="height:1800px"><div id="scroller" style="position:absolute;left:20px;top:40px;width:220px;height:35px;overflow:auto"><div id="block" style="white-space:pre;line-height:30px;font-size:16px">alpha beta\ngamma delta\nomega</div><div style="height:250px"></div></div><div id="pin" style="position:fixed;top:200px;left:20px">fixed</div></div>';
        const text=document.getElementById('block').firstChild;
        const r=document.createRange(), fixed=document.createRange();
        r.selectNodeContents(text);
        fixed.selectNodeContents(document.getElementById('pin'));
        const old=r.getClientRects(), oldRect=r.getBoundingClientRect(), oldPin=fixed.getBoundingClientRect();
        "#,
    );
    let id = rt.doc.get_element_by_id("scroller").unwrap();
    rt.scroll_pos = (0., 11.);
    rt.view.offsets.insert(id, 13.);
    assert_eq!(
        run(
            &mut rt,
            r#"
            const after=r.getClientRects(), box=r.getBoundingClientRect();
            const near=(a,b)=>Math.abs(a-b)<0.05;
            [old.length, after.length, old[0].height>0,
             near(old[1].top-old[0].top,30), near(old[2].top-old[1].top,30),
             near(oldRect.top,old[0].top), near(oldRect.bottom,old[2].bottom),
             near(old[0].top-after[0].top,24), near(box.left,oldRect.left),
             near(box.height,oldRect.height), near(oldPin.top,fixed.getBoundingClientRect().top)].join('|')
            "#
        ),
        "3|3|true|true|true|true|true|true|true|true|true"
    );
}

#[test]
fn ranges_cover_selected_nodes_in_order_and_skip_detached_or_hidden_text() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            document.body.innerHTML='<div><span>first</span><span>second</span></div><p style="display:none">hidden</p><div style="transform:scale(2)">first</div>';
            const [a,b]=document.querySelectorAll('span'), r=document.createRange();
            r.setStart(a.firstChild,1);r.setEnd(b.firstChild,3);
            const parts=r.getClientRects();
            r.selectNode(a);
            const selected=r.getClientRects();
            r.selectNodeContents(a);
            const width=r.getBoundingClientRect().width;
            r.selectNodeContents(document.querySelectorAll('div')[1]);
            const scaled=r.getBoundingClientRect().width;
            r.selectNodeContents(document.querySelector('p'));
            const hidden=r.getClientRects();
            r.selectNodeContents(document.createTextNode('detached'));
            const z=r.getBoundingClientRect();
            [parts.length,parts[0].left<parts[1].left,selected.length>=2,width>0,
             Math.abs(scaled-2*width)<0.1,hidden.length,r.getClientRects().length,z.x,z.y,z.width,z.height].join('|')
            "#
        ),
        "2|true|true|true|true|0|0|0|0|0|0"
    );
}

#[test]
fn soft_wrapping_and_collapsed_spaces_follow_the_painted_fragments() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            document.body.innerHTML='<div style="width:65px;font-size:16px">alpha beta gamma delta</div><div style="width:400px">one   two three</div>';
            const [wrap,wide]=document.querySelectorAll('div'), r=document.createRange();
            r.selectNodeContents(wrap);
            const lines=r.getClientRects();
            r.selectNodeContents(wide);
            const flat=r.getClientRects();
            r.setStart(wide.firstChild,3);r.setEnd(wide.firstChild,6);
            const space=r.getBoundingClientRect();
            [lines.length>1,lines[0].top<lines[1].top,flat.length,[...flat].length,
             space.width>0,space.left>flat[0].left,space.right<flat[0].right].join('|')
            "#
        ),
        "true|true|1|1|true|true|true"
    );
}

#[test]
fn history_handler_detection_and_dispatch_agree_before_and_after_assignment() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const changes=[];
            const native=('onhashchange' in window) && ('onpopstate' in window) &&
                         window.onhashchange===null && window.onpopstate===null;
            window.onpopstate=e=>changes.push(e instanceof PopStateEvent, e.state === null);
            window.onhashchange=e=>changes.push(e instanceof HashChangeEvent, e.oldURL, e.newURL);
            native
            "#
        ),
        "true"
    );
    rt.traverse_history(
        Url::parse("https://test.example/#part").unwrap(),
        2,
        1,
        None,
        true,
    );
    assert_eq!(
        run(&mut rt, "window.onhashchange=null;changes.join('|')"),
        "true|true|true|https://test.example/|https://test.example/#part"
    );
    rt.traverse_history(
        Url::parse("https://test.example/").unwrap(),
        2,
        0,
        None,
        false,
    );
    assert_eq!(run(&mut rt, "changes.length"), "5");
}

#[test]
fn detached_subtrees_remain_reachable_through_snapshots_ranges_and_ancestors() {
    let mut rt = page();
    run(
        &mut rt,
        r#"
        let log=[], list, container, range=document.createRange();
        function tracked(){log.push(this.marker)}
        (function(){
          document.body.innerHTML='<div><i class="saved"></i></div><p><b></b></p><em>text</em>';
          list=document.querySelectorAll('.saved');
          container=document.querySelector('p');
          for (const [n,t] of [[list[0],'list'],[container.firstChild,'child'],[document.querySelector('em'),'range']]){
            n.marker=t; n.addEventListener('saved',tracked);
          }
          const em=document.querySelector('em');
          em.remove();
          range.selectNodeContents(em.firstChild);
          document.body.innerHTML='<div><i class="saved"></i></div>';
        })()
        "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
            for(const node of [list[0],container.firstChild,range.startContainer.parentNode]) {
              node.dispatchEvent(new Event('saved'));
            }
            [log.join(),list[0]!==document.querySelector('.saved'),
             document.querySelector('.saved').marker===undefined].join('|')
            "#
        ),
        "list,child,range|true|true"
    );
}

#[test]
fn cached_dom_views_retain_identity_only_while_the_owner_is_reachable() {
    let mut rt = page();
    run(
        &mut rt,
        r#"
        const saved = document.createElement('main');
        saved.className = 'card';
        const identities = new WeakMap();
        function views(node) {
            return [node.children, node.childNodes, node.classList, node.style,
                    node.attributes, node.getAttributeNode('class')];
        }
        views(saved).forEach((view, i) => identities.set(view, i));
        (function(){
            const dead = document.createElement('aside');
            dead.className = 'gone';
            views(dead).forEach(view => identities.set(view, dead));
        })()
        "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            "views(saved).map(view => identities.get(view)).join()"
        ),
        "0,1,2,3,4,5"
    );
    assert!(
        !rt.dom_wrappers
            .keys()
            .any(|&id| { rt.doc.as_element(id).is_some_and(|e| e.has_class("gone")) })
    );
}

#[test]
fn inert_templates_and_the_owner_document_are_reachable_after_collection() {
    let mut rt = page();
    run(
        &mut rt,
        r#"
        const holder = document.createElement('section');
        let removed;
        (function(){
          const template = document.createElement('template');
          template.innerHTML = '<template><strong>nested</strong></template>';
          template.content.firstChild.content.firstChild.marker = 'nested';
          holder.appendChild(template);
          document.body.innerHTML = '<template><span>connected</span></template>';
          document.body.firstChild.content.firstChild.marker = 'connected';
          const other = new DOMParser().parseFromString('<p></p><b></b>', 'text/html');
          other.querySelector('p').marker = 'retained';
          removed = other.querySelector('b');
          removed.remove();
        })()
        "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const content = document.body.firstChild.content;
            [holder.firstChild.content.firstChild.content.firstChild.marker,
             content.firstChild.marker, content.firstChild.isConnected,
             removed.ownerDocument.querySelector('p').marker].join('|')
            "#,
        ),
        "nested|connected|false|retained"
    );
}

#[test]
fn inner_html_replacements_batch_records_and_do_not_alias_previous_rows() {
    let mut rt = page();
    run(
        &mut rt,
        r#"
        const mount=document.createElement('main');
        document.body.appendChild(mount);
        const html='<div><input class=row type=checkbox value=initial></div>'.repeat(100);
        mount.innerHTML=html;
        const before=mount.querySelectorAll('input');
        before[88].checked=true;
        before[88].value='changed';
        before[88].setAttribute('class','changed');
        const observer=new MutationObserver(()=>{});
        observer.observe(mount,{childList:true,subtree:true});
        mount.innerHTML=html;
        const records=observer.takeRecords();
        const after=mount.querySelectorAll('input');
        "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
            [records.length, records[0].removedNodes.length, records[0].addedNodes.length,
             records[0].removedNodes[88].firstChild===before[88],
             before[88]!==after[88], before[88].checked, before[88].value,
             before[87].value,after[88].value,after[88].checked,after[88].className].join('|')
            "#
        ),
        "1|100|100|true|true|true|changed|initial|initial|false|row"
    );
}

#[test]
fn property_misses_do_not_hide_late_descriptors_proxies_or_named_controls() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const target=document.createElement('div'), proto=Object.getPrototypeOf(target);
            const key='applicationCacheKey1234567890123456789012345';
            const read=()=>target[key], out=[read()===undefined];
            Object.defineProperty(proto,key,{get(){return this===target?12:0},configurable:true});
            out.push(read());
            delete proto[key];
            out.push(read()===undefined);
            target[key]=22;
            out.push(read());
            delete target[key];
            Object.setPrototypeOf(target,new Proxy({},{get(t,k){return k===key?31:undefined}}));
            out.push(read());
            const form=document.createElement('form');
            document.body.appendChild(form);
            form.innerHTML='<input name="'+key+'">';
            out.push(form[key]===form.firstElementChild);
            out.join('|')
            "#
        ),
        "true|12|true|22|31|true"
    );
}

#[test]
fn parser_documents_are_inert_and_live_lengths_follow_adoption_during_a_loop() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const root=document.createElement('main');
            document.body.appendChild(root);
            const parsed=new DOMParser().parseFromString('<!doctype html><title>x</title><textarea>seed</textarea><script>window.accidental=1</script><ul>'+'<li>text</li>'.repeat(50)+'</ul>','text/html');
            const items=parsed.querySelectorAll('li');
            const initial=items[0].ownerDocument===parsed;
            root.replaceChildren(...parsed.body.childNodes);
            const live=root.getElementsByTagName('li');
            let count=0;
            for(let i=0;i<live.length;i++) {
              count++;
              if(i===12) for(let j=0;j<30;j++) root.lastElementChild.lastElementChild.remove();
            }
            [initial,items[0].ownerDocument===document,parsed.body.childNodes.length,
             items.length,live.length,count,root.firstElementChild.value,
             typeof window.accidental,document.querySelectorAll('li').length].join('|')
            "#
        ),
        "true|true|0|50|20|20|seed|undefined|20"
    );
}

#[test]
fn html5_bogus_comments_work_in_lit_template_tree_walker_inner_html_and_dom_parser() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const tpl = document.createElement('template');
            tpl.innerHTML = '<!--?lit$1$--><?lit$2$><div id="a"><?lit$3$><span>ok</span><!foo bar></div><?>';
            const direct = Array.from(tpl.content.childNodes, n =>
                n.nodeType === 8 ? 'C:' + n.data : 'E:' + n.tagName + '#' + n.id
            );

            // Lit 3.3.3 clones template.content and walks with SHOW_ELEMENT | SHOW_COMMENT (129).
            const cloned = document.importNode(tpl.content, true);
            const walker = document.createTreeWalker(
                cloned,
                NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_COMMENT
            );
            const walked = [];
            while (walker.nextNode()) {
                const n = walker.currentNode;
                walked.push(n.nodeType === 8 ? 'C:' + n.data : 'E:' + n.tagName);
            }

            const host = document.createElement('section');
            host.innerHTML = '<?xml version="1.0"?><?lit$9$><em id="b"></em><!baz>';
            const hostNodes = Array.from(host.childNodes, n =>
                n.nodeType === 8 ? 'C:' + n.data : 'E:' + n.tagName
            );

            const parsed = new DOMParser().parseFromString(
                '<!doctype html><body><!--?lit$1$--><?lit$2$><div id="a"></div><!tail></body>',
                'text/html'
            );
            const parsedNodes = Array.from(parsed.body.childNodes, n =>
                n.nodeType === 8 ? 'C:' + n.data : 'E:' + n.tagName
            );

            [direct.join(','), walked.join(','), hostNodes.join(','), parsedNodes.join(',')].join('|')
            "#
        ),
        "C:?lit$1$,C:?lit$2$,E:DIV#a,C:?|C:?lit$1$,C:?lit$2$,E:DIV,C:?lit$3$,E:SPAN,C:foo bar,C:?|C:?xml version=\"1.0\"?,C:?lit$9$,E:EM,C:baz|C:?lit$1$,C:?lit$2$,E:DIV,C:tail"
    );
}

#[test]
fn location_hash_updates_synchronously_and_performance_measure_names_missing_mark() {
    let mut rt = page();
    assert_eq!(
        run(
            &mut rt,
            r#"
            const events = [];
            window.addEventListener('hashchange', e => {
              events.push((e instanceof HashChangeEvent) + ':' + e.oldURL + '->' + e.newURL);
            });
            location.hash = '#alpha';
            const a = location.hash + '|' + history.length + '|' + events.length;
            location.href = 'https://test.example/#beta';
            const b = location.hash + '|' + history.length + '|' + events.length;
            location.replace('#gamma');
            const c = location.hash + '|' + history.length + '|' + events.length;
            let markErr = '';
            try {
              performance.measure('m', 'missing-start');
            } catch (e) {
              markErr = [e instanceof DOMException, e.name, e.code, e.message].join('|');
            }
            [a, b, c, markErr].join('||')
            "#
        ),
        "#alpha|2|0||#beta|3|0||#gamma|3|0||true|SyntaxError|12|The mark 'missing-start' does not exist."
    );
    assert!(rt.pending_navigation.is_none());
    assert!(rt.tick_timers_and_raf());
    assert_eq!(
        run(&mut rt, "events.join('|')"),
        "true:https://test.example/->https://test.example/#alpha|true:https://test.example/#alpha->https://test.example/#beta|true:https://test.example/#beta->https://test.example/#gamma"
    );
    // Navigating to the same document without a fragment must still schedule a full reload/navigation.
    run(&mut rt, "location.href = 'https://test.example/'");
    assert_eq!(rt.pending_navigation.as_deref(), Some("https://test.example/"));
    // Setting `location.hash` to the ALREADY active fragment (no-op per HTML §7.7.4 step 7)
    // must NOT cancel a pending navigation or emit extra history/hashchange entries.
    run(&mut rt, "location.hash = '#gamma'");
    assert_eq!(rt.pending_navigation.as_deref(), Some("https://test.example/"));
    assert_eq!(run(&mut rt, "history.length"), "3");
    // Assigning a Symbol to `location.hash` must propagate TypeError via checked ToString.
    assert_eq!(
        run(&mut rt, "(() => { try { location.hash = Symbol('x'); return 'ok'; } catch (e) { return e.name; } })()"),
        "TypeError"
    );
}
