//! Small, deterministic DOM fixtures. No page or network access needed.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime(markup: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(markup),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}
fn run(rt: &mut JsRuntime, code: &str) -> String {
    let out = rt.eval_script(code).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&out)
}

#[test]
fn parsed_templates_are_inert_until_materialized() {
    let markup = r#"<!doctype html><head><template id="card"><section><b id="name">Alfa</b><template><i>Beta</i></template></section></template><title>Ready</title></head><body><p>Visible</p></body>"#;
    let mut rt = runtime(markup);
    assert_eq!(
        run(
            &mut rt,
            r#"
        var t=document.querySelector('template'),f=t.content;
        [t instanceof HTMLTemplateElement,t.firstChild===null,f instanceof DocumentFragment,f.ownerDocument!==document,
        f.ownerDocument.defaultView===null,f.firstChild.ownerDocument===f.ownerDocument,
        f.isConnected,f.firstChild.isConnected,document.getElementById('name')===null,
        t.textContent==='',t.innerHTML.includes('Beta'),document.title,document.body.textContent].join('|')
    "#
        ),
        "true|true|true|true|true|true|false|false|true|true|true|Ready|Visible"
    );
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var copy=document.importNode(f,true),child=copy.firstChild;
        document.body.appendChild(copy);
        [copy.firstChild===null,child.isConnected,child.ownerDocument===document,
        f.firstChild!==child,document.getElementById('name').textContent,
        child.querySelector('template').content.firstChild.textContent,document.body.textContent].join('|')
    "#
        ),
        "true|true|true|true|Alfa|Beta|VisibleAlfa"
    );
}
#[test]
fn template_inner_html_clone_adoption_and_cycles() {
    let mut rt = runtime("<!doctype html><body>");
    assert_eq!(
        run(
            &mut rt,
            r#"
       var t=document.createElement('template'),f=t.content;
       t.innerHTML='<span>one</span><template><i>two</i></template>';
       var copy=t.cloneNode(true), error='';
       try{f.firstChild.append(t)}catch(e){error=e.name}
       document.body.appendChild(copy.content);var x=document.adoptNode(f.lastChild);
       [t.content===f,f.firstChild.textContent,copy.content.firstChild===null,x.ownerDocument===document,
        x.content.firstChild.textContent,document.body.textContent,error].join('|')
    "#
        ),
        "true|one|true|true|two|one|HierarchyRequestError"
    );
}

#[test]
fn upgraded_elements_keep_identity_and_run_reactions_in_order() {
    let mut rt = runtime("<!DOCTYPE html><body><x-card color='red'></x-card>");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var card=document.querySelector('x-card'), seen=[],resolved=false;
        var pending=customElements.whenDefined('x-card');
        pending.then(c=>resolved=c===Card);
        class Card extends HTMLElement{
            constructor(){super();this.created=true;seen.push('ctor')}
            connectedCallback(){seen.push('in')}
            disconnectedCallback(){seen.push('out')}
            static get observedAttributes(){return ['color']}
            attributeChangedCallback(k,before,after){seen.push(k+'-'+before+'-'+after)}
            label(){return 'custom'}
        }
        var same=pending===customElements.whenDefined('x-card');
        customElements.define('x-card',Card);
        card.setAttribute('color','blue');
        card.removeAttribute('color');
        card.setAttribute('other','value');
        card.remove();
        document.body.append(card);
        [same,card===document.querySelector('x-card'),card instanceof Card,card instanceof HTMLElement,
        card.created,card.label(),customElements.getName(Card),seen.join(',')].join('|')
    "#
        ),
        "true|true|true|true|true|custom|x-card|ctor,color-null-red,in,color-red-blue,color-blue-null,out,in"
    );
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(run(&mut rt, "resolved"), "true");
    assert_eq!(
        run(
            &mut rt,
            r#"
        seen=[];var a=new Card(), b=document.createElement('x-card');
        var section=document.createElement('section');section.append(a,b);document.body.append(section);
        [a.localName,b instanceof Card,seen.join(',')].join('|')
    "#
        ),
        "x-card|true|ctor,ctor,in,in"
    );
}
#[test]
fn upgrade_a_fragment_and_check_registration_errors() {
    let mut rt = runtime("<!doctype html><body><template><x-box></x-box></template>");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var t=document.querySelector('template'),frag=t.content.cloneNode(true),log=[];
        class Box extends HTMLElement {constructor(){super();log.push('made')}connectedCallback(){log.push('placed')}}
        customElements.define('x-box',Box);
        var inactive=log.length;
        customElements.upgrade(frag);
        var added=log.length;
        document.body.append(frag);
        var errors=[];
        for(let n of ['x-box','x-second','nosplit','bad-Upper','font-face']){try{customElements.define(n,Box)}catch(e){errors.push(e.name)}}
        [inactive,added,log.join(','),errors.join(',')].join('|')
    "#
        ),
        "0|1|made,placed|NotSupportedError,NotSupportedError,SyntaxError,SyntaxError,SyntaxError"
    );
}
#[test]
fn customized_builtin_elements_and_fragment_html() {
    let mut rt = runtime("<body><div id='root'></div>");
    assert_eq!(
        run(
            &mut rt,
            r#"
        class Fancy extends HTMLButtonElement {connectedCallback(){this.textContent='OK'}}
        customElements.define('fancy-btn',Fancy,{extends:'button'});
        var btn=document.createElement('button',{is:'fancy-btn'});
        root.append(btn);var label=btn.textContent;
        root.innerHTML='<button is="fancy-btn">old</button>';
        [btn instanceof Fancy,btn instanceof HTMLButtonElement,label,root.firstChild instanceof Fancy,root.textContent].join('|')
    "#
        ),
        "true|true|OK|true|OK"
    );
}

#[test]
fn media_query_observers_follow_viewport_and_detach() {
    let mut rt = runtime("<body>");
    rt.viewport_size = (880., 700.);
    assert_eq!(
        run(
            &mut rt,
            r#"
        var q=matchMedia('screen and (min-width: 800px)'), out=[];
        function change(e){out.push([e.matches,e instanceof MediaQueryListEvent,e.target===q].join(','))}
        q.addListener(change);q.addEventListener('change',change);
        [q.matches,q instanceof MediaQueryList,q instanceof EventTarget,matchMedia("русский").matches].join('|')
    "#
        ),
        "true|true|true|false"
    );
    rt.tick_timers_and_raf();
    rt.viewport_size = (740., 900.);
    rt.tick_timers_and_raf();
    assert_eq!(
        run(
            &mut rt,
            "q.removeListener(change);[q.matches,out.join(';')].join('|')"
        ),
        "false|false,true,true"
    );
    rt.viewport_size = (1080., 900.);
    rt.tick_timers_and_raf();
    assert_eq!(run(&mut rt, "[q.matches,out.length].join('|')"), "true|1");
}
#[test]
fn prototype_accessors_use_the_ordinary_dom_tree() {
    let mut rt = runtime("<body><b></b> gap <i></i></body>");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var b=Object.getOwnPropertyDescriptor(Node.prototype,'firstChild').get.call(document.body);
        Object.getOwnPropertyDescriptor(Element.prototype,'className').set.call(b,'ok');
        var list=document.createDocumentFragment(), node=document.createElement('div');
        list.append(node);
        [document.body.childElementCount,b.className,b.nextElementSibling.localName,node.parentNode===list,node.parentElement===null].join('|')
    "#
        ),
        "2|ok|i|true|true"
    );
}

#[test]
fn open_root_and_slottables_have_distinct_dom_trees() {
    let mut rt = runtime(
        "<!doctype html><body><div id=host>Hello<b slot=title>Bird</b><!--ignore--><i>Seed</i></div>",
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
       var root=host.attachShadow({mode:'open'});root.innerHTML='<section><slot name="title"></slot><slot></slot><slot name="title"><u>Fail</u></slot><span id="hiddenId"></span></section>';
       var head=root.querySelector('slot'), main=head.nextElementSibling, extra=main.nextElementSibling;
       var bird=document.querySelector('b'), inner=root.getElementById('hiddenId');
       [host.shadowRoot===root,root.host===host,root.mode,root instanceof ShadowRoot,root instanceof DocumentFragment,
        inner.isConnected,inner.getRootNode()===root,inner.getRootNode({composed:true})===document,
        !host.contains(inner),document.getElementById('hiddenId')===null,typeof window.hiddenId,
        head instanceof HTMLSlotElement,head.name,bird.slot,bird.assignedSlot===head,host.firstChild.assignedSlot===main,
        head.assignedNodes()[0]===bird,main.assignedElements().length,main.assignedNodes().length,
        extra.assignedNodes().length,extra.assignedNodes({flatten:true})[0].textContent].join('|')
    "#
        ),
        "true|true|open|true|true|true|true|true|true|true|undefined|true|title|title|true|true|true|1|2|0|Fail"
    );
    rt.tick_timers_and_raf();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var updates=0;root.addEventListener('slotchange',function(e){updates++});
        bird.slot='foo';bird.slot='';bird.slot='';
        [bird.assignedSlot===main,main.assignedElements().length,head.assignedNodes().length].join('|')
    "#
        ),
        "true|2|0"
    );
    rt.tick_timers_and_raf();
    assert_eq!(run(&mut rt, "updates"), "2");
}
#[test]
fn closed_root_hides_event_path_and_projects_the_host() {
    let mut rt = runtime("<!doctype html><body><div id=host><b></b></div>");
    assert_eq!(
        run(
            &mut rt,
            r#"
       var root=host.attachShadow({mode:'closed'});root.innerHTML='<button>press</button><slot></slot>';
       var btn=root.firstChild,seen=[];
       root.addEventListener('custom',e=>seen.push('inner'+(e.target===btn && e.composedPath()[0]===btn)));
       host.addEventListener('custom',e=>seen.push('host'+e.eventPhase+(e.target===host)));
       document.addEventListener('custom',e=>seen.push('outer'+(e.target===host && e.composedPath()[0]===host)));
       var a=new Event('custom',{bubbles:true}),b=new Event('custom',{bubbles:true,composed:true});
       btn.dispatchEvent(a);btn.dispatchEvent(b);
       var error='';try{host.attachShadow({mode:'closed'})}catch(e){error=e.name}
       [host.shadowRoot===null,host.firstChild.assignedSlot===null,a.target===null,b.target===host,
        b.composedPath().length,seen.join(','),error].join('|')
    "#
        ),
        "true|true|true|true|0|innertrue,innertrue,host2true,outertrue|NotSupportedError"
    );
}
#[test]
fn manual_assignment_reorders_items_and_light_events_follow_the_slot() {
    let mut rt = runtime("<body><div id=host><b>A</b><b>B</b></div>");
    assert_eq!(
        run(
            &mut rt,
            r#"
       var root=host.attachShadow({mode:'open',slotAssignment:'manual'});
       root.innerHTML='<slot></slot><slot></slot>';
       var s=root.firstChild,t=root.lastChild,a=host.firstChild,b=host.lastChild;
       s.assign(b,a,b);var before=s.assignedNodes().map(x=>x.textContent).join('');
       t.assign(a);var seen=[];
       root.addEventListener('light',e=>seen.push(e.target===a && e.composedPath()[1]===t));
       document.addEventListener('light',e=>seen.push(e.target===a));
       a.dispatchEvent(new Event('light',{bubbles:true}));
       [root.slotAssignment,before,s.assignedNodes().length,t.assignedNodes().length,seen.join(',')].join('|')
    "#
        ),
        "manual|BA|1|1|true,true"
    );
}

#[test]
fn scoped_styles_keep_inner_cascade_local_and_inherit_through_slots() {
    let mut rt = runtime(
        r#"<!doctype html><style>
        #host {display:block; width:310px}
        #host::part(badge){width:55px}
        .box {display:block; width:99px}
        #host .box {width:100px}
        b {display:block}
    </style><body class="theme"><div id="host" class="on"><b>OK</b><em slot="missing">unassigned</em></div><div class="box" id="outside"></div>"#,
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        var root=host.attachShadow({mode:'open'});
        root.innerHTML='<style>:host(.on){display:flex; width:22px;height:120px}:host > .box{display:block;width:220px}:host-context(.theme) .box{height:50px}slot{font-size:19px}slot::slotted(b){width:80px}i{display:block;width:12px}</style><div class="box"><slot></slot></div><i part="badge"></i>';
        var inner=root.querySelector('.box'),light=host.firstChild,icon=root.lastChild;
        [host.offsetWidth,host.offsetHeight,inner.offsetWidth,inner.offsetHeight,
        light.offsetWidth,getComputedStyle(light).fontSize,host.lastChild.offsetWidth,icon.offsetWidth,outside.offsetWidth,
        document.querySelector(':host')===null].join('|')
    "#
        ),
        "310|120|220|50|80|19px|0|55|99|true"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
       host.className='';
       light.slot='missing';
       [host.offsetWidth,host.offsetHeight,light.offsetWidth,inner.offsetWidth,icon.offsetWidth].join('|')
    "#
        ),
        "310|50|0|220|55"
    );
}
#[test]
fn multiple_shadow_roots_do_not_share_rules_with_each_other_or_document() {
    let mut rt = runtime("<body><div id=left></div><div id=right></div><div id=third></div>");
    assert_eq!(
        run(
            &mut rt,
            r#"
       var a=left.attachShadow({mode:'closed'}), b=right.attachShadow({mode:'open'});
       a.innerHTML='<style>div{width:41px}:host{height:70px!important}</style><div></div>';
       b.innerHTML='<style>div{width:89px}</style><div></div>';
       third.style.width='128px'; left.style.cssText='height:10px!important';
       [a.lastChild.offsetWidth,b.lastChild.offsetWidth,third.offsetWidth,left.offsetHeight].join('|')
    "#
        ),
        "41|89|128|70"
    );
}

#[test]
fn declarative_shadow_is_opt_in_for_parsing_serialization_and_cloning() {
    let mut rt = runtime(
        r#"<!doctype html><body><section id=host><template shadowrootmode="open" shadowrootclonable shadowrootserializable><strong>Inside</strong><slot></slot></template><b>Outside</b></section>"#,
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
       var root=host.shadowRoot,clone=host.cloneNode(true);
       var full=host.getHTML({serializableShadowRoots:true}), dest=document.createElement('aside');
       dest.innerHTML=full;
       var inert=dest.shadowRoot===null && dest.firstChild.shadowRootMode==='open';
       dest.setHTMLUnsafe(full);
       [root.clonable,root.serializable,host.innerHTML,clone.shadowRoot.firstChild.textContent,
       clone.shadowRoot!==root,host.getHTML()===host.innerHTML,full.includes('Inside'),inert,
       dest.shadowRoot.firstChild.textContent,host.attachShadow({mode:'open'})===root,root.firstChild===null].join('|')
    "#
        ),
        "true|true|<b>Outside</b>|Inside|true|true|true|true|Inside|true|true"
    );
}
#[test]
fn removed_or_retargeted_stylesheet_does_not_apply_to_another_tree() {
    let mut rt = runtime(
        r#"<head><link rel="stylesheet" href="style.css"></head><body><div id="sample"></div><div id="host"></div></body>"#,
    );
    let link = rt.doc.get_elements_by_tag_name(rt.doc.root(), "link")[0];
    let mut sheet = ferrum_css::parse_stylesheet("div{width:71px}");
    sheet.owner = Some((link, String::from("style.css")));
    rt.view.sources.external.push((1, std::rc::Rc::new(sheet)));
    assert_eq!(
        run(
            &mut rt,
            r#"
       var link=document.querySelector('link'),start=sample.offsetWidth;
       link.setAttribute('href','new.css');var changed=sample.offsetWidth;
       link.setAttribute('href','style.css');
       var root=host.attachShadow({mode:'open'});root.append(link,document.createElement('div'));
       var moved=sample.offsetWidth===changed && root.lastChild.offsetWidth===71;
       link.remove();
       [start,changed!==71,moved,root.lastChild.offsetWidth!==71].join('|')
    "#
        ),
        "71|true|true|true"
    );
}

#[test]
fn ordinary_element_data_and_custom_accessors_are_javascript_values() {
    let mut rt = runtime("<body><div id='host'></div><x-info></x-info><object></object>");
    assert_eq!(
        run(
            &mut rt,
            r#"
      var data={page:'watch'}, initial=host.data;host.data=data;
      class Info extends HTMLElement{
        get data(){return this.saved}
        set data(d){this.saved=d;this.textContent=this.data.page}
      }
      customElements.define('x-info',Info);
      var info=document.querySelector('x-info');info.data=data;
      var obj=document.querySelector('object');
      [typeof initial,host.data===data,host.nodeValue===null,info.data===data,info.textContent,
      document.createTextNode('test').data,obj.data].join('|')
    "#
        ),
        "undefined|true|true|true|watch|test|"
    );
}
#[test]
fn responsive_player_uses_the_parent_width_and_stretched_absolute_box() {
    let mut rt = runtime(
        r#"<!doctype html><style>
        #outer{width:min(90%, 840px);--x:4;--y:3}
        #ratio{position:relative;padding-top:calc(var(--y)/var(--x)*100%)}
        #stretched{position:absolute;top:0;left:0;right:0;bottom:0}
        #inside{height:100%;width:100%}
    </style><body><div id="wrap" style="width:1000px"><div id="outer"><div id="ratio"><div id="stretched"><div id="inside"></div></div></div></div></div>"#,
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
       var size=()=>[outer.offsetWidth,ratio.offsetHeight,stretched.offsetHeight,inside.clientHeight].join(',');
       var a=size();wrap.style.width='400px';[a,size()].join('|')
    "#
        ),
        "840,630,630,630|360,270,270,270"
    );
}

#[test]
fn hidden_reflects_on_html_elements_and_updates_layout() {
    let mut rt = runtime(
        "<body><section id=box style='height:112px;width:224px;'><span>Wait</span></section>",
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
      var target=document.querySelector('#box');
      var values=['hidden' in target, target.hidden,target.offsetWidth];
      target.hidden=true;
      values.push(target.hidden,target.getAttribute('hidden')==='',target.offsetWidth);
      target.hidden=false;
      values.push(target.hidden, target.hasAttribute('hidden'),target.offsetWidth);
      target.setAttribute('hidden','false');
      values.push(target.hidden);
      target.hidden='UNTIL-Found';
      values.push(target.hidden,target.getAttribute('hidden'));
      target.hidden=0;
      values.push(target.hasAttribute('hidden'));
      values.join('|')
    "#
        ),
        "true|false|224|true|true|0|false|false|224|true|until-found|until-found|false"
    );
}
#[test]
fn first_measurement_of_a_popover_reflects_changed_position() {
    let mut rt = runtime(
        "<body><div style='height:965px'></div><div id=stage><span><x-dialog style='display:flex;width:300px;padding:24px;height:342px' hidden></x-dialog></span></div>",
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
      var stage=document.querySelector('#stage'),box=document.querySelector('x-dialog');
      box.hidden=false;
      var first=box.getBoundingClientRect();
      box.style.position='fixed';box.style.top='0px';box.style.left='0px';
      box.style.boxSizing='border-box';
      var rect=box.getBoundingClientRect();
      [first.top>=965,rect.left,rect.top,rect.width,rect.height].join('|')
    "#
        ),
        "true|0|0|300|342"
    );
}

#[test]
fn script_overrides_can_delegate_to_web_idl_descriptors() {
    let mut rt = runtime("<body><div id=box>original</div>");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var original=Object.getOwnPropertyDescriptor(Node.prototype,'textContent');
        var fragment=document.createDocumentFragment(), box=document.querySelector('#box');
        var special=Object.create(DocumentFragment.prototype);
        Object.defineProperty(special,'textContent',{
            get(){return 'read '+original.get.call(this.host)},
            set(text){original.set.call(this.host,text.toUpperCase())}
        });
        Object.setPrototypeOf(fragment,special);
        fragment.host=box;
        var outer={root:fragment};
        var proto={};
        for(let name of ['innerHTML','textContent']){
            Object.defineProperty(proto,name,{get(){return this.root[name]},set(v){this.root[name]=v}});
        }
        Object.setPrototypeOf(outer,proto);
        outer.textContent='hello';
        [outer.textContent,box.textContent,fragment.childNodes.length].join('|')
    "#
        ),
        "read HELLO|HELLO|0"
    );
}

#[test]
fn document_all_is_falsey_but_not_nullish() {
    let mut rt = runtime("<html><head></head><body><div></div></body></html>");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var all=document.all;
        [typeof all,!!all,all==null,undefined==all,all===null,undefined===all,
        (all??42)===all,all?.length,Boolean(all),all===document.all,
        'all' in document,all instanceof HTMLAllCollection, all instanceof HTMLCollection,
        Object.prototype.toString.call(all), String(all),Boolean(document.images)].join('|')
    "#
        ),
        "undefined|false|true|true|false|false|true|4|false|true|true|true|false|[object HTMLAllCollection]|[object HTMLAllCollection]|true"
    );
}

#[test]
fn document_all_callable_named_results_are_live() {
    let mut rt = runtime(
        "<html><head></head><body><div name=x id=01></div><img name=target><button id=target></button><svg><a name=x id=vector></a></svg></body></html>",
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
        var all=document.all, pair=all('target'), named=all.target;
        var before=[all()===null,all.item()===null,all(0)===document.documentElement,all.item('01').id,
        'target' in all, 'x' in all, all.x===undefined,all('x')===null,all.namedItem('')===null,
        all.namedItem('vector').id, pair instanceof HTMLCollection, pair.length,pair.item(0).tagName];
        pair[1].remove();
        before.concat([all['target']===pair[0],named.length,pair.length,all.length,all[99]===undefined,all(99)===null]).join('|')
    "#
        ),
        "true|true|true|01|true|false|true|true|true|vector|true|2|IMG|true|1|1|7|true|true"
    );
}

#[test]
fn adjacent_insertion_moves_live_nodes_and_preserves_inert_markup() {
    let mut rt = runtime("<!doctype html><body><div id='base'>B</div><p>P</p></body>");
    assert_eq!(
        run(
            &mut rt,
            r#"
      var b=document.getElementById('base'), p=document.querySelector('p'), ran=0;
      let obs=new MutationObserver(()=>{});
      obs.observe(document.body,{childList:true,subtree:true});
      let result=b.insertAdjacentElement('beForeBegin',p);
      let txt=b.insertAdjacentText('afterbegin','<A>');
      b.insertAdjacentHTML('BEFOREEND','<i>C</i><em>D</em>');
      let tail=document.createElement('div');tail.textContent='E';
      b.insertAdjacentElement('afterend',tail);
      let records=obs.takeRecords();
      b.insertAdjacentHTML('afterend', '<script>ran++</script>');
      let script=b.nextSibling;
      script.remove();document.body.append(script);script.remove();
      [p===result,txt===undefined,b.childNodes.length,b.firstChild.nodeType,
        document.body.textContent,records.map(r=>r.addedNodes.length).join(','),ran].join('|')
    "#
        ),
        "true|true|4|3|P<A>BCDE|0,1,1,2,1|0"
    );
}

#[test]
fn adjacent_insertion_validates_before_mutating() {
    let mut rt = runtime("<!doctype html><body><div id='root'>unchanged</div></body>");
    assert_eq!(
        run(
            &mut rt,
            r#"
       let target=document.body.firstChild, orphan=document.createElement('span');
       function error(f){try {f();return 'ok'}catch(e){return e.name}}
       [orphan.insertAdjacentElement('afterend',target)===null,
        error(()=>orphan.insertAdjacentHTML('beforebegin','<b>test</b>')),
        error(()=>target.insertAdjacentText('inside','X')),
        error(()=>target.insertAdjacentElement('afterbegin',document.body)),
        error(()=>target.insertAdjacentElement('afterend',document.createTextNode('abc'))),
        error(()=>target.insertAdjacentText('beforeend',Symbol())),
        error(()=>target.insertAdjacentHTML('beforeend')),
        document.body.textContent].join('|')
    "#
        ),
        "true|NoModificationAllowedError|SyntaxError|HierarchyRequestError|TypeError|TypeError|TypeError|unchanged"
    );
}
