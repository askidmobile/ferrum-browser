//! WebIDL surface expected by browser environment probes (BotGuard, page feature tests).
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><div id='host'></div>"),
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, script: &str) -> String {
    let value = rt.eval_script(script).unwrap();
    rt.val_to_string(&value)
}

#[test]
fn legacy_mouse_event_defaults_and_enumeration() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e=document.createEvent('MouseEvents');
            var fi=[]; for(var k in e) fi.push(k);
            [
                Object.keys(e).join(','),
                Object.getOwnPropertyNames(e).join(','),
                [e.metaKey,e.altKey,e.ctrlKey,e.shiftKey,e.button,e.buttons,
                 e.clientX,e.clientY,e.pageX,e.relatedTarget,e.isTrusted].join('|'),
                fi.length,
                fi.slice(0,12).join(','),
                fi.indexOf('constructor'),
                fi.indexOf('NONE'),
                Object.prototype.toString.call(e),
                Object.prototype.hasOwnProperty.call(e,'isTrusted'),
                Object.prototype.hasOwnProperty.call(e,'type'),
                Object.getOwnPropertyDescriptor(e,'type')===undefined
            ].join(';')
        "#
        ),
        "isTrusted;isTrusted;false|false|false|false|0|0|0|0|0||false;53;\
         isTrusted,screenX,screenY,clientX,clientY,ctrlKey,shiftKey,altKey,metaKey,button,buttons,relatedTarget;\
         -1;44;[object MouseEvent];true;false;true"
    );
}

#[test]
fn event_prototypes_expose_webidl_enumerable_members() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            [
                Object.keys(MouseEvent.prototype).length,
                Object.keys(MouseEvent.prototype).slice(0,4).join(','),
                Object.keys(MouseEvent.prototype).slice(-2).join(','),
                Object.keys(UIEvent.prototype).join(','),
                Object.keys(Event.prototype).length,
                Object.prototype.propertyIsEnumerable.call(Event.prototype,'constructor'),
                typeof document.createEvent('MouseEvents').getModifierState,
                typeof document.createEvent('KeyboardEvent').initKeyboardEvent,
                Object.prototype.toString.call(document.createEvent('Event')),
                typeof PointerEvent.prototype.getCoalescedEvents,
                typeof PointerEvent.prototype.getPredictedEvents,
                typeof InputEvent.prototype.getTargetRanges
            ].join(';')
        "#
        ),
        "25;screenX,screenY,clientX,clientY;getModifierState,initMouseEvent;\
         view,detail,sourceCapabilities,which,initUIEvent,pseudoTarget;21;false;function;function;[object Event];\
         undefined;undefined;undefined"
    );
}

#[test]
fn dom_interfaces_and_style_properties_match_webidl_surface() {
    let mut rt = runtime();
    assert_eq!(eval(&mut rt, "Object.prototype.toString.call(window)"), "[object Window]");
    assert_eq!(
        eval(&mut rt, "Object.prototype.toString.call(document.createElement('img'))"),
        "[object HTMLImageElement]"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var s=document.createElement('div').style;
            [s.vectorEffect==='',s.positionAnchor==='',s.webkitLineClamp==='',
             s.lineClamp==='',('lineClamp' in s),
             CSS.supports('-webkit-line-clamp','2'),CSS.supports('line-clamp','2'),
             CSS.supports('position-anchor','--tooltip'),CSS.supports('vector-effect','none')].join(',')
        "#
        ),
        "true,true,true,true,true,true,true,false,false"
    );
}

#[test]
fn user_defined_event_properties_remain_reflectable() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e=new Event('test'); e.data=123;
            Object.defineProperty(e,'custom',{value:7,enumerable:false,configurable:true,writable:true});
            var e2=document.createEvent('MouseEvents'); e2.data=5;
            [
                e.data,
                Object.keys(e).includes('data'),
                e.hasOwnProperty('data'),
                Object.getOwnPropertyDescriptor(e,'data').value,
                Object.getOwnPropertyDescriptor(e,'custom').value,
                'custom' in e,
                Object.prototype.hasOwnProperty.call(e,'custom'),
                e2.data,
                Object.keys(e2).includes('data'),
                e2.hasOwnProperty('data')
            ].join('|')
        "#
        ),
        "123|true|true|123|7|true|true|5|true|true"
    );
}

#[test]
fn frozen_and_sealed_events_keep_integrity_during_updates() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e=new Event('x',{cancelable:true});
            Object.freeze(e);
            e.preventDefault();
            var node=document.createElement('div'), seen=false;
            var ev=new Event('test');
            Object.freeze(ev);
            node.addEventListener('test',function(evt){seen=evt.target===node});
            node.dispatchEvent(ev);
            [Object.isFrozen(e),e.defaultPrevented,Object.isFrozen(ev),seen,ev.target===node].join('|')
        "#
        ),
        "true|true|true|true|true"
    );
}

#[test]
fn legacy_initializers_convert_arguments_and_modifiers() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var mv=new MouseEvent('x'), threw=false;
            try{mv.initMouseEvent('x',false,false,null,0,{valueOf:function(){throw new RangeError('x')}})}
            catch(e){threw=e instanceof RangeError}
            var ke=document.createEvent('KeyboardEvent');
            ke.initKeyboardEvent('keydown',true,true,null,'a',0,true,false,true,true);
            var m=new MouseEvent('move',{clientX:42,clientY:17});
            var m2=document.createEvent('MouseEvents');
            m2.initMouseEvent('move',true,true,null,0,5,6,42,17,false,false,false,false,0,null);
            var bad=document.createEvent('MouseEvents'), blocked=false, disp='';
            try{bad.initMouseEvent('go',true,true,null,0,{valueOf:function(){throw new RangeError('coord')}})}
            catch(e){blocked=e instanceof RangeError}
            try{document.body.dispatchEvent(bad)}catch(e){disp=e.name}
            var badk=document.createEvent('KeyboardEvent'), blockedk=false, dispk='';
            try{badk.initKeyboardEvent('keydown',true,true,null,'a',{valueOf:function(){throw new RangeError('loc')}})}
            catch(e){blockedk=e instanceof RangeError}
            try{document.body.dispatchEvent(badk)}catch(e){dispk=e.name}
            var badu=document.createEvent('UIEvent'), blockedu=false, dispu='';
            try{badu.initUIEvent('u',true,true,null,{valueOf:function(){throw new RangeError('detail')}})}
            catch(e){blockedu=e instanceof RangeError}
            try{document.body.dispatchEvent(badu)}catch(e){dispu=e.name}
            var badm=document.createEvent('MessageEvent'), blockedm=false, dispm='';
            try{badm.initMessageEvent('m',true,true,1,{toString:function(){throw new RangeError('origin')}})}
            catch(e){blockedm=e instanceof RangeError}
            try{document.body.dispatchEvent(badm)}catch(e){dispm=e.name}
            var badk2=document.createEvent('KeyboardEvent'), blockedk2=false, dispk2='';
            try{badk2.initKeyboardEvent('keydown',true,true,null,{toString:function(){throw new RangeError('key')}})}
            catch(e){blockedk2=e instanceof RangeError}
            try{document.body.dispatchEvent(badk2)}catch(e){dispk2=e.name}
            [
                threw,ke.ctrlKey,ke.altKey,ke.shiftKey,ke.metaKey,ke.getModifierState('Control'),
                m.x,m.y,m.pageX,m.pageY,m.offsetX,m.offsetY,
                m2.x,m2.y,m2.pageX,m2.offsetX,
                blocked,bad.type,disp,blockedk,badk.type,dispk,blockedu,badu.type,dispu,
                blockedm,badm.type,dispm,blockedk2,badk2.type,dispk2
            ].join('|')
        "#
        ),
        "true|true|false|true|true|true|42|17|42|17|42|17|42|17|42|42|true||InvalidStateError|true||InvalidStateError|true||InvalidStateError|true||InvalidStateError|true||InvalidStateError"
    );
}

#[test]
fn explicit_event_property_definitions_are_reflectable() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = new Event('test');
            Object.defineProperty(e,'type',{value:'custom',enumerable:true,writable:true,configurable:true});
            var hidden = new Event('test');
            Object.defineProperty(hidden,'type',{value:'custom'});
            var dispatched = new Event('go');
            Object.defineProperty(dispatched,'target',{value:'seed',enumerable:true,writable:true,configurable:true});
            var node = document.createElement('div');
            node.addEventListener('go',function(){});
            node.dispatchEvent(dispatched);
            [
                e.type,
                Object.keys(e).includes('type'),
                e.hasOwnProperty('type'),
                Object.getOwnPropertyDescriptor(e,'type').value,
                Object.getOwnPropertyDescriptor(e,'type').enumerable,
                Object.getOwnPropertyNames(e).includes('type'),
                hidden.hasOwnProperty('type'),
                Object.getOwnPropertyNames(hidden).includes('type'),
                Object.keys(hidden).includes('type'),
                hidden.bubbles,
                hidden.hasOwnProperty('bubbles'),
                Object.getOwnPropertyDescriptor(hidden,'bubbles')===undefined,
                dispatched.target===node,
                dispatched.hasOwnProperty('target'),
                Object.keys(dispatched).includes('target')
            ].join('|')
        "#
        ),
        "custom|true|true|custom|true|true|true|true|false|false|false|true|true|true|true"
    );
}

#[test]
fn event_subclasses_inherit_interface_initialization() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            class MyMouse extends MouseEvent {}
            var m = new MyMouse('move',{clientX:42,clientY:17});
            class MyPointer extends PointerEvent {}
            var p = new MyPointer('pointermove',{pointerId:7,clientX:35});
            class MyCustom extends CustomEvent {}
            var c = new MyCustom('c',{detail:9});
            [
                m.x,m.y,m.pageX,m.clientX,m.offsetX,
                m.getModifierState('Control'),
                m instanceof MyMouse,m instanceof MouseEvent,
                p.pointerId,p.x,p instanceof PointerEvent,
                c.detail,c.bubbles,c.cancelable
            ].join('|')
        "#
        ),
        "42|17|42|42|42|false|true|true|7|35|true|9|false|false"
    );
}

#[test]
fn frozen_and_sealed_mouse_dispatch_preserves_related_target() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var host = document.createElement('div'), rel = document.createElement('span');
            document.body.appendChild(host);
            host.appendChild(rel);
            host.addEventListener('over',function(){});
            var frozen = new MouseEvent('over',{relatedTarget:rel,cancelable:true});
            Object.freeze(frozen);
            host.dispatchEvent(frozen);
            var sealed = new MouseEvent('over',{relatedTarget:rel});
            Object.seal(sealed);
            host.dispatchEvent(sealed);
            [
                Object.isFrozen(frozen),Object.isSealed(frozen),frozen.relatedTarget===rel,
                Object.isSealed(sealed),Object.isFrozen(sealed),sealed.relatedTarget===rel
            ].join('|')
        "#
        ),
        "true|true|true|true|false|true"
    );
}

#[test]
fn proxied_and_frozen_events_hide_internal_fields() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = new Event('test');
            var p = new Proxy(e,{});
            var keys = Object.getOwnPropertyNames(p);
            var frozen = new Event('test');
            Object.freeze(frozen);
            var p2 = new Proxy(frozen,{
                getOwnPropertyDescriptor:function(t,k){
                    return Reflect.getOwnPropertyDescriptor(t,k);
                }
            });
            var threw = false, desc;
            try{desc = Object.getOwnPropertyDescriptor(p2,'type')}catch(err){threw=true}
            [
                Object.getOwnPropertyDescriptor(e,'type')===undefined,
                Object.getOwnPropertyDescriptor(p,'type')===undefined,
                e.hasOwnProperty('type'),
                Object.prototype.hasOwnProperty.call(p,'type'),
                keys.includes('type'),
                keys.includes('isTrusted'),
                threw,desc===undefined
            ].join('|')
        "#
        ),
        "true|true|false|false|false|true|false|true"
    );
}

#[test]
fn get_modifier_state_converts_argument_and_propagates_errors() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = new MouseEvent('m'), range = false, symbolic = false;
            try{e.getModifierState({toString:function(){throw new RangeError('bad')}})}
            catch(err){range=err instanceof RangeError}
            try{e.getModifierState(Symbol())}catch(err){symbolic=err instanceof TypeError}
            [range,symbolic,e.getModifierState('Control'),e.getModifierState('Foo')].join('|')
        "#
        ),
        "true|true|false|false"
    );
}

#[test]
fn legacy_message_event_ports_default_to_empty_array() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = document.createEvent('MessageEvent');
            e.initMessageEvent('message',false,false,'hello');
            var e2 = document.createEvent('MessageEvent');
            e2.initMessageEvent('message',false,false,'hello','','',null,undefined);
            var m = new MessageEvent('m');
            [
                Array.isArray(e.ports),e.ports.length,
                Array.isArray(e2.ports),e2.ports.length,
                Array.isArray(m.ports),m.ports.length,
                e.ports===e2.ports
            ].join('|')
        "#
        ),
        "true|0|true|0|true|0|false"
    );
}

#[test]
fn non_extensible_event_does_not_expose_hidden_field_definition() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = new Event('x');
            Object.preventExtensions(e);
            var reflected = Reflect.defineProperty(e,'type',{value:'custom',enumerable:true});
            var threw = false;
            try{Object.defineProperty(e,'type',{value:'custom'})}
            catch(err){threw = err instanceof TypeError}
            [
                e.type,reflected,e.hasOwnProperty('type'),
                Object.keys(e).includes('type'),threw
            ].join('|')
        "#
        ),
        "x|false|false|false|true"
    );
}

#[test]
fn proxy_and_target_event_integrity_agree() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = new Event('x'), p = new Proxy(e,{});
            Object.freeze(p);
            var e2 = new Event('x'), p2 = new Proxy(e2,{});
            Object.seal(p2);
            [
                Object.isFrozen(p),Object.isFrozen(e),Object.isSealed(e),
                Object.isSealed(p2),Object.isSealed(e2),Object.isFrozen(e2)
            ].join('|')
        "#
        ),
        "true|true|true|true|true|false"
    );
}

#[test]
fn message_event_ports_sequence_is_converted_and_snapshotted() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var a = new MessageChannel().port1, b = new MessageChannel().port1;
            var input = [a];
            var e = document.createEvent('MessageEvent');
            e.initMessageEvent('message',false,false,'hi','','',null,input);
            input.push(b);
            var fromSet = document.createEvent('MessageEvent');
            fromSet.initMessageEvent('message',false,false,'hi','','',null,new Set([a,b]));
            var threw = false, bad = document.createEvent('MessageEvent');
            var iterable = {};
            iterable[Symbol.iterator] = function(){
                return { next:function(){ throw new RangeError('bad'); } };
            };
            try{bad.initMessageEvent('message',false,false,'hi','','',null,iterable)}
            catch(err){threw = err instanceof RangeError}
            var disp = '';
            try{document.body.dispatchEvent(bad)}catch(err){disp = err.name}
            var nonPort = false, bad2 = document.createEvent('MessageEvent');
            try{bad2.initMessageEvent('message',false,false,'hi','','',null,[1])}
            catch(err){nonPort = err instanceof TypeError}
            var ctorPort = false;
            try{new MessageEvent('m',{ports:[{}]})}catch(err){ctorPort = err instanceof TypeError}
            [
                e.ports.length,e.ports[0]===a,Array.isArray(e.ports),
                fromSet.ports.length,fromSet.ports[0]===a,fromSet.ports[1]===b,
                Array.isArray(fromSet.ports),threw,bad.type,disp,
                nonPort,ctorPort
            ].join('|')
        "#
        ),
        "1|true|true|2|true|true|true|true||InvalidStateError|true|true"
    );
}

#[test]
fn legacy_event_numeric_arguments_use_webidl_integer_conversion() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = document.createEvent('MouseEvents');
            e.initMouseEvent('move',false,false,null,1.9,2147483648,-1.5,1.9,Infinity,false,false,false,false,32768,null);
            var ui = document.createEvent('UIEvent');
            ui.initUIEvent('u',false,false,null,4294967297.9);
            var k = document.createEvent('KeyboardEvent');
            k.initKeyboardEvent('k',false,false,null,'a',-1);
            var threw = false, m = document.createEvent('MouseEvents');
            try{m.initMouseEvent('m',false,false,null,0,{valueOf:function(){throw new RangeError('x')}})}
            catch(err){threw = err instanceof RangeError}
            [
                e.detail,e.screenX,e.screenY,e.clientX,e.clientY,e.x,e.button,
                ui.detail,k.location,threw
            ].join('|')
        "#
        ),
        "1|-2147483648|-1|1|0|1|-32768|1|4294967295|true"
    );
}

#[test]
fn legacy_initializers_enforce_interface_brands_before_conversion() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var base = new Event('x'), converted = false, wrong = false;
            try{MouseEvent.prototype.initMouseEvent.call(base,'changed',false,false,null,{valueOf:function(){converted=true;return 0}})}
            catch(err){wrong = err instanceof TypeError && /Illegal invocation/.test(err.message)}
            var nonEvent = false;
            try{KeyboardEvent.prototype.initKeyboardEvent.call({},'k')}catch(err){nonEvent = err instanceof TypeError}
            var wrongKeyboard = false;
            try{KeyboardEvent.prototype.initKeyboardEvent.call(new MouseEvent('m'),'k')}catch(err){wrongKeyboard = err instanceof TypeError}
            var wrongMessage = false;
            try{MessageEvent.prototype.initMessageEvent.call(new Event('e'),'m')}catch(err){wrongMessage = err instanceof TypeError}
            var wrongCustom = false;
            try{CustomEvent.prototype.initCustomEvent.call(new Event('e'),'c')}catch(err){wrongCustom = err instanceof TypeError}
            var wrongUi = false;
            try{UIEvent.prototype.initUIEvent.call(new Event('e'),'u')}catch(err){wrongUi = err instanceof TypeError}
            var wrongInitEvent = false;
            try{Event.prototype.initEvent.call({},'e')}catch(err){wrongInitEvent = err instanceof TypeError}
            class MyMouse extends MouseEvent {}
            var sub = new MyMouse('m');
            sub.initMouseEvent('changed',false,false,null,0,0,0,5,6);
            [
                wrong,converted,base.type,nonEvent,wrongKeyboard,wrongMessage,
                wrongCustom,wrongUi,wrongInitEvent,sub.type,sub.clientX===5
            ].join('|')
        "#
        ),
        "true|false|x|true|true|true|true|true|true|changed|true"
    );
}

#[test]
fn message_event_ports_validate_items_before_advancing_iterator() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var returned = false;
            var iterable = {};
            iterable[Symbol.iterator] = function(){
                var step = 0;
                return {
                    next:function(){
                        step++;
                        if(step===1) return {value:1,done:false};
                        throw new RangeError('late');
                    },
                    return:function(){returned=true;return {done:true};}
                };
            };
            var e = document.createEvent('MessageEvent'), typeName = '';
            try{e.initMessageEvent('message',false,false,'hi','','',null,iterable)}
            catch(err){typeName = err.name}
            var ctorType = '', ctorReturned = false;
            var iterable2 = {};
            iterable2[Symbol.iterator] = function(){
                return {
                    next:function(){return {value:{},done:false};},
                    return:function(){ctorReturned=true;return {done:true};}
                };
            };
            try{new MessageEvent('m',{ports:iterable2})}catch(err){ctorType = err.name}
            [e.type,typeName,returned,ctorType,ctorReturned].join('|')
        "#
        ),
        "|TypeError|true|TypeError|true"
    );
}

#[test]
fn event_brands_survive_prototype_changes() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = new Event('x');
            Object.setPrototypeOf(e,null);
            Event.prototype.initEvent.call(e,'y');
            var base = new Event('x');
            Object.setPrototypeOf(base,MouseEvent.prototype);
            var wrong = false;
            try{MouseEvent.prototype.initMouseEvent.call(base,'m')}
            catch(err){wrong = err instanceof TypeError}
            [e.type,wrong,base.type].join('|')
        "#
        ),
        "y|true|x"
    );
}

#[test]
fn get_modifier_state_validates_receiver_brand() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var converted = false, objConverted = false, wrong = false;
            try{
                MouseEvent.prototype.getModifierState.call({ctrlKey:123},{toString:function(){converted=true;return 'Control'}});
            }catch(err){wrong = err instanceof TypeError}
            var wrongKeyboard = false;
            try{
                MouseEvent.prototype.getModifierState.call(new KeyboardEvent('k'),{toString:function(){objConverted=true;return 'Control'}});
            }catch(err){wrongKeyboard = err instanceof TypeError}
            var wrongEvent = false;
            try{MouseEvent.prototype.getModifierState.call(new Event('e'),'Control')}
            catch(err){wrongEvent = err instanceof TypeError}
            var wrongNull = false;
            try{MouseEvent.prototype.getModifierState.call(null,'Control')}
            catch(err){wrongNull = err instanceof TypeError}
            var wrongReverse = false;
            try{KeyboardEvent.prototype.getModifierState.call(new MouseEvent('m'),'Control')}
            catch(err){wrongReverse = err instanceof TypeError}
            var m = new MouseEvent('m',{ctrlKey:true});
            var k = new KeyboardEvent('k',{altKey:true});
            [
                wrong,converted,wrongKeyboard,objConverted,
                wrongEvent,wrongNull,wrongReverse,
                m.getModifierState('Control'),k.getModifierState('Alt')
            ].join('|')
        "#
        ),
        "true|false|true|false|true|true|true|true|true"
    );
}

#[test]
fn deleting_hidden_event_fields_does_not_erase_state() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var e = new Event('x');
            var deleted = Reflect.deleteProperty(e,'type');
            var p = new Proxy(new Event('p'),{});
            var deletedProxy = Reflect.deleteProperty(p,'type');
            var f = new Event('f');
            Object.freeze(f);
            var frozenDeleted = Reflect.deleteProperty(f,'type');
            var fp = new Proxy(new Event('fp'),{});
            Object.freeze(fp);
            var proxyFrozenDeleted = Reflect.deleteProperty(fp,'type');
            var exposed = new Event('ex');
            Object.defineProperty(exposed,'custom',{value:1,enumerable:true,configurable:true});
            var exposedDeleted = Reflect.deleteProperty(exposed,'custom');
            [
                deleted,e.type,deletedProxy,p.type,frozenDeleted,f.type,
                proxyFrozenDeleted,fp.type,exposedDeleted,
                exposed.hasOwnProperty('custom')
            ].join('|')
        "#
        ),
        "true|x|true|p|true|f|true|fp|true|false"
    );
}

#[test]
fn media_brand_checks_and_v8_error_messages() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var brand='no', read='', write='', del='', radix='';
            try{HTMLMediaElement.prototype.canPlayType.call({},'video/mp4')}
            catch(e){brand=(e instanceof TypeError)&&/Illegal invocation/.test(e.message)}
            try{null.x}catch(e){read=e.message}
            try{(undefined).x=1}catch(e){write=e.message}
            try{delete null.x}catch(e){del=e.message}
            try{(1).toString(0)}catch(e){radix=e.message}
            [brand,read,write,del,radix].join('|')
        "#
        ),
        "true|Cannot read properties of null (reading 'x')|\
         Cannot set properties of undefined (setting 'x')|\
         Cannot convert undefined or null to object|\
         toString() radix argument must be between 2 and 36"
    );
}

#[test]
fn webidl_performance_tojson_and_brands() {
    let mut rt = runtime();
    rt.record_paint();
    let resp = ferrum_net::HttpResponse {
        final_url: Url::parse("https://event.test/app.js").unwrap(),
        version: Some(ferrum_net::HttpVersion::Http11),
        status: 200,
        reason: "OK".into(),
        headers: vec![("content-type".into(), "application/javascript".into())],
        body: b"console.log(1);".to_vec(),
        encoded_body_size: 15,
        duration_ms: 12,
        timing: ferrum_net::NetworkTiming::default(),
        from_cache: false,
        origin_tainted: false,
        tls_info: None,
        csp: None,
        nosniff: false,
    };
    rt.record_resource("https://event.test/app.js", &resp, "script");
    assert_eq!(
        eval(
            &mut rt,
            r#"
            function checkDesc(proto) {
                var d = Object.getOwnPropertyDescriptor(proto, 'toJSON');
                if (!d || typeof d.value !== 'function') return false;
                var nonCtor = false;
                try { new d.value(); } catch (e) { nonCtor = e instanceof TypeError; }
                return d.writable === true && d.enumerable === true && d.configurable === true
                    && d.value.name === 'toJSON' && d.value.length === 0 && nonCtor;
            }
            function rejects(fn, recv) {
                try { fn.call(recv); return false; }
                catch (e) { return e instanceof TypeError && /Illegal invocation/.test(e.message); }
            }
            function illegalCtor(C) {
                try { new C(); return false; }
                catch (e) { return e instanceof TypeError; }
            }

            var mark = performance.mark('m1', { startTime: 5, detail: { secret: 42 } });
            mark.expando = 99;
            var measure = performance.measure('ms1', { start: 5, duration: 7, detail: { tag: 'x' } });
            var nav = performance.getEntriesByType('navigation')[0];
            var res = performance.getEntriesByType('resource')[0];
            var paint = performance.getEntriesByType('paint')[0];

            var perfJson = performance.toJSON();
            var perfStr = JSON.parse(JSON.stringify(performance));
            var timingJson = performance.timing.toJSON();
            var timingStr = JSON.parse(JSON.stringify(performance.timing));
            var navObjJson = performance.navigation.toJSON();
            var markJson = mark.toJSON();
            var measureJson = measure.toJSON();
            var resJson = res.toJSON();
            var navJson = nav.toJSON();
            var paintJson = paint.toJSON();

            var descsOk = [
                Performance.prototype,
                PerformanceTiming.prototype,
                PerformanceNavigation.prototype,
                PerformanceEntry.prototype,
                PerformanceResourceTiming.prototype,
                PerformanceNavigationTiming.prototype,
                PerformancePaintTiming.prototype
            ].every(checkDesc);

            var brandsOk = [
                rejects(Performance.prototype.toJSON, {}),
                rejects(Performance.prototype.toJSON, null),
                rejects(Performance.prototype.toJSON, performance.timing),
                rejects(PerformanceTiming.prototype.toJSON, {}),
                rejects(PerformanceTiming.prototype.toJSON, performance),
                rejects(PerformanceTiming.prototype.toJSON, Object.create(PerformanceTiming.prototype)),
                rejects(PerformanceNavigation.prototype.toJSON, {}),
                rejects(PerformanceNavigation.prototype.toJSON, performance),
                rejects(PerformanceEntry.prototype.toJSON, {}),
                rejects(PerformanceEntry.prototype.toJSON, Object.create(PerformanceEntry.prototype)),
                rejects(PerformanceResourceTiming.prototype.toJSON, mark),
                rejects(PerformanceResourceTiming.prototype.toJSON, paint),
                rejects(PerformanceNavigationTiming.prototype.toJSON, res),
                rejects(PerformanceNavigationTiming.prototype.toJSON, mark),
                rejects(PerformancePaintTiming.prototype.toJSON, mark),
                rejects(PerformancePaintTiming.prototype.toJSON, res)
            ].every(Boolean);

            var ctorsOk = [
                Performance, PerformanceTiming, PerformanceNavigation,
                PerformanceEntry, PerformanceResourceTiming,
                PerformanceNavigationTiming, PerformancePaintTiming
            ].every(illegalCtor);

            [
                performance instanceof Performance,
                performance instanceof EventTarget,
                Object.prototype.toString.call(performance),
                performance.timing instanceof PerformanceTiming,
                Object.prototype.toString.call(performance.timing),
                performance.navigation instanceof PerformanceNavigation,
                Object.prototype.toString.call(performance.navigation),
                [
                    PerformanceNavigation.TYPE_NAVIGATE,
                    PerformanceNavigation.TYPE_RELOAD,
                    PerformanceNavigation.TYPE_BACK_FORWARD,
                    PerformanceNavigation.TYPE_RESERVED
                ].join(','),
                Object.getPrototypeOf(perfJson) === Object.prototype,
                Object.keys(perfJson).join(','),
                perfStr.timeOrigin === performance.timeOrigin,
                typeof perfStr.timing.navigationStart === 'number',
                perfStr.navigation.type === 0 && perfStr.navigation.redirectCount === 0,
                Object.keys(timingJson).length,
                Object.keys(timingStr).length,
                JSON.stringify(performance.navigation),
                Object.prototype.hasOwnProperty.call(PerformanceMark.prototype, 'toJSON'),
                Object.prototype.hasOwnProperty.call(PerformanceMeasure.prototype, 'toJSON'),
                Object.keys(markJson).join(','),
                JSON.stringify(mark),
                Object.keys(measureJson).join(','),
                JSON.stringify(measure),
                Object.keys(PerformanceEntry.prototype.toJSON.call(nav)).join(','),
                Object.keys(PerformanceResourceTiming.prototype.toJSON.call(nav)).length,
                Object.keys(resJson).length,
                resJson.initiatorType,
                resJson.workerStart,
                JSON.parse(JSON.stringify(res)).responseStatus,
                Object.keys(navJson).length,
                navJson.type,
                JSON.parse(JSON.stringify(nav)).initiatorType,
                Object.keys(paintJson).join(','),
                JSON.parse(JSON.stringify(paint)).name,
                descsOk,
                brandsOk,
                ctorsOk
            ].join('|')
        "#
        ),
        "true|true|[object Performance]|true|[object PerformanceTiming]|true|[object PerformanceNavigation]|\
         0,1,2,255|true|timeOrigin,timing,navigation|true|true|true|21|21|\
         {\"type\":0,\"redirectCount\":0}|false|false|\
         name,entryType,startTime,duration|{\"name\":\"m1\",\"entryType\":\"mark\",\"startTime\":5,\"duration\":0}|\
         name,entryType,startTime,duration|{\"name\":\"ms1\",\"entryType\":\"measure\",\"startTime\":5,\"duration\":7}|\
         name,entryType,startTime,duration|23|23|script|0|200|33|navigate|navigation|\
         name,entryType,startTime,duration|first-paint|true|true|true"
    );
}

#[test]
fn webidl_geometry_tojson_domquad_and_brands() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            function checkDesc(proto) {
                var d = Object.getOwnPropertyDescriptor(proto, 'toJSON');
                if (!d || typeof d.value !== 'function') return false;
                var nonCtor = false;
                try { new d.value(); } catch (e) { nonCtor = e instanceof TypeError; }
                return d.writable === true && d.enumerable === true && d.configurable === true
                    && d.value.name === 'toJSON' && d.value.length === 0 && nonCtor;
            }
            function rejects(fn, recv) {
                try { fn.call(recv); return false; }
                catch (e) { return e instanceof TypeError && /Illegal invocation/.test(e.message); }
            }

            var rect = new DOMRect(10, 20, -4, 30);
            var roRect = new DOMRectReadOnly(1, 2, 3, 4);
            var hostRect = document.getElementById('host').getBoundingClientRect();
            var pt = new DOMPoint(1, 2, 3, 4);
            var roPt = new DOMPointReadOnly(5, 6);
            var mat = new DOMMatrix([1, 0, 0, 1, 10, 20]);
            var roMat = new DOMMatrixReadOnly();
            var quad = new DOMQuad({ x: 1, y: 2 }, { x: 11, y: 2 }, { x: 11, y: 7 }, { x: 1, y: 7 });
            var fromRectQuad = DOMQuad.fromRect({ x: 5, y: 10, width: 20, height: 30 });
            var fromQuadCopy = DOMQuad.fromQuad(quad);
            var bounds = quad.getBounds();

            var descsOk = [
                DOMRectReadOnly.prototype,
                DOMPointReadOnly.prototype,
                DOMMatrixReadOnly.prototype,
                DOMQuad.prototype
            ].every(checkDesc);

            var brandsOk = [
                rejects(DOMRectReadOnly.prototype.toJSON, {}),
                rejects(DOMRectReadOnly.prototype.toJSON, null),
                rejects(DOMRectReadOnly.prototype.toJSON, pt),
                rejects(DOMRectReadOnly.prototype.toJSON, mat),
                rejects(DOMPointReadOnly.prototype.toJSON, {}),
                rejects(DOMPointReadOnly.prototype.toJSON, rect),
                rejects(DOMPointReadOnly.prototype.toJSON, quad),
                rejects(DOMMatrixReadOnly.prototype.toJSON, {}),
                rejects(DOMMatrixReadOnly.prototype.toJSON, rect),
                rejects(DOMMatrixReadOnly.prototype.toJSON, pt),
                rejects(DOMQuad.prototype.toJSON, {}),
                rejects(DOMQuad.prototype.toJSON, rect),
                rejects(DOMQuad.prototype.getBounds, {})
            ].every(Boolean);

            var matJson = mat.toJSON();
            var roMatStr = JSON.parse(JSON.stringify(roMat));
            var hostJson = hostRect.toJSON();
            var hostStr = JSON.parse(JSON.stringify(hostRect));
            var quadStr = JSON.stringify(quad);

            quad.p1.x = -5;
            var mutatedBounds = quad.getBounds();
            var mutatedQuadStr = JSON.parse(JSON.stringify(quad));
            var nanBounds = new DOMQuad({ x: NaN, y: 2 }).getBounds();
            var protoGetterRejects = rejects(Object.getOwnPropertyDescriptor(DOMQuad.prototype, 'p1').get, {});
            var quadRequiresNew = false;
            try { DOMQuad(); } catch (e) { quadRequiresNew = e instanceof TypeError; }

            var detachedRect = new DOMRect(2, 3, 4, 5);
            Object.setPrototypeOf(detachedRect, null);
            var detachedRectOk = DOMRectReadOnly.prototype.toJSON.call(detachedRect).right === 6;

            [
                Object.prototype.hasOwnProperty.call(DOMRect.prototype, 'toJSON'),
                Object.prototype.hasOwnProperty.call(DOMPoint.prototype, 'toJSON'),
                Object.prototype.hasOwnProperty.call(DOMMatrix.prototype, 'toJSON'),
                Object.keys(rect.toJSON()).join(','),
                JSON.stringify(rect),
                JSON.stringify(roRect),
                hostRect instanceof DOMRect,
                hostJson.x === hostRect.x && hostJson.width === hostRect.width && hostStr.right === hostRect.right && hostJson.width > 0,
                JSON.stringify(pt),
                JSON.stringify(roPt),
                Object.keys(matJson).slice(0, 6).join(','),
                Object.keys(matJson).slice(-2).join(','),
                Object.keys(matJson).length,
                matJson.e === 10 && matJson.f === 20 && matJson.m41 === 10 && matJson.m42 === 20 && matJson.is2D === true && matJson.isIdentity === false,
                roMatStr.is2D === true && roMatStr.isIdentity === true && roMatStr.a === 1 && roMatStr.m44 === 1,
                quad instanceof DOMQuad,
                Object.prototype.toString.call(quad),
                quad.p1 === quad.p1 && quad.p1 instanceof DOMPoint,
                JSON.stringify(bounds),
                quadStr,
                mutatedBounds.left === -5 && mutatedBounds.width === 16 && mutatedQuadStr.p1.x === -5,
                Number.isNaN(nanBounds.x) && Number.isNaN(nanBounds.width),
                JSON.stringify(fromRectQuad.p3),
                fromQuadCopy !== quad && fromQuadCopy.p2.x === 11 && fromQuadCopy.p4.y === 7,
                protoGetterRejects,
                quadRequiresNew,
                detachedRectOk,
                descsOk,
                brandsOk
            ].join('|')
        "#
        ),
        "false|false|false|x,y,width,height,top,right,bottom,left|\
         {\"x\":10,\"y\":20,\"width\":-4,\"height\":30,\"top\":20,\"right\":10,\"bottom\":50,\"left\":6}|\
         {\"x\":1,\"y\":2,\"width\":3,\"height\":4,\"top\":2,\"right\":4,\"bottom\":6,\"left\":1}|\
         true|true|\
         {\"x\":1,\"y\":2,\"z\":3,\"w\":4}|{\"x\":5,\"y\":6,\"z\":0,\"w\":1}|\
         a,b,c,d,e,f|is2D,isIdentity|24|true|true|true|[object DOMQuad]|true|\
         {\"x\":1,\"y\":2,\"width\":10,\"height\":5,\"top\":2,\"right\":11,\"bottom\":7,\"left\":1}|\
         {\"p1\":{\"x\":1,\"y\":2,\"z\":0,\"w\":1},\"p2\":{\"x\":11,\"y\":2,\"z\":0,\"w\":1},\"p3\":{\"x\":11,\"y\":7,\"z\":0,\"w\":1},\"p4\":{\"x\":1,\"y\":7,\"z\":0,\"w\":1}}|\
         true|true|\
         {\"x\":25,\"y\":40,\"z\":0,\"w\":1}|true|true|true|true|true|true"
    );
}

#[test]
fn webidl_url_uadata_trusted_tojson_and_non_standard_omissions() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            function checkDesc(proto) {
                var d = Object.getOwnPropertyDescriptor(proto, 'toJSON');
                if (!d || typeof d.value !== 'function') return false;
                var nonCtor = false;
                try { new d.value(); } catch (e) { nonCtor = e instanceof TypeError; }
                return d.writable === true && d.enumerable === true && d.configurable === true
                    && d.value.name === 'toJSON' && d.value.length === 0 && nonCtor;
            }
            function rejects(fn, recv) {
                try { fn.call(recv); return false; }
                catch (e) { return e instanceof TypeError && /Illegal invocation/.test(e.message); }
            }

            var u = new URL('https://example.test/path?q=1#frag');
            var uad = navigator.userAgentData;
            var uadJson = uad.toJSON();
            uadJson.brands.push({ brand: 'Mutated', version: '0' });
            var uadJson2 = uad.toJSON();

            var pol = trustedTypes.createPolicy('json-test', {
                createHTML: function(s) { return s; },
                createScript: function(s) { return s; },
                createScriptURL: function(s) { return s; }
            });
            var th = pol.createHTML('<b>ok</b>');
            var ts = pol.createScript('1+1');
            var tu = pol.createScriptURL('https://example.test/s.js');

            var uadCtorThrows = false;
            try { new NavigatorUAData(); } catch (e) { uadCtorThrows = e instanceof TypeError; }

            var descsOk = [
                URL.prototype,
                NavigatorUAData.prototype,
                TrustedHTML.prototype,
                TrustedScript.prototype,
                TrustedScriptURL.prototype
            ].every(checkDesc);

            var brandsOk = [
                rejects(URL.prototype.toJSON, {}),
                rejects(URL.prototype.toJSON, null),
                rejects(NavigatorUAData.prototype.toJSON, {}),
                rejects(NavigatorUAData.prototype.toJSON, navigator),
                rejects(TrustedHTML.prototype.toJSON, {}),
                rejects(TrustedHTML.prototype.toJSON, ts),
                rejects(TrustedScript.prototype.toJSON, th),
                rejects(TrustedScriptURL.prototype.toJSON, th)
            ].every(Boolean);

            var nonStandardAbsent = [
                DOMException.prototype.toJSON,
                Storage.prototype.toJSON,
                localStorage.toJSON,
                screen.toJSON,
                Navigator.prototype.toJSON,
                navigator.toJSON,
                Event.prototype.toJSON,
                URLSearchParams.prototype.toJSON,
                Headers.prototype.toJSON,
                AbortSignal.prototype.toJSON,
                BigInt.prototype.toJSON,
                Error.prototype.toJSON,
                RegExp.prototype.toJSON
            ].every(function(v) { return v === undefined; });

            var jsBuiltinsOk =
                typeof Date.prototype.toJSON === 'function'
                && Date.prototype.toJSON.length === 1
                && Date.prototype.toJSON.name === 'toJSON'
                && new Date(0).toJSON() === '1970-01-01T00:00:00.000Z'
                && typeof Temporal.Instant.prototype.toJSON === 'function'
                && Temporal.Instant.prototype.toJSON.length === 0
                && typeof Temporal.PlainDate.prototype.toJSON === 'function'
                && typeof Temporal.Duration.prototype.toJSON === 'function';

            [
                u.toJSON(),
                JSON.stringify(u),
                uad instanceof NavigatorUAData,
                Object.prototype.toString.call(uad),
                uadCtorThrows,
                Object.keys(uadJson2).join(','),
                uad.brands.length === 2 && uadJson2.brands.length === 2,
                uadJson2.mobile,
                uadJson2.platform,
                JSON.stringify(uad) === JSON.stringify(uadJson2),
                th.toJSON(),
                JSON.stringify(th),
                ts.toJSON(),
                JSON.stringify(tu),
                descsOk,
                brandsOk,
                nonStandardAbsent,
                jsBuiltinsOk
            ].join('|')
        "#
        ),
        "https://example.test/path?q=1#frag|\"https://example.test/path?q=1#frag\"|\
         true|[object NavigatorUAData]|true|brands,mobile,platform|true|false|Windows|true|\
         <b>ok</b>|\"<b>ok</b>\"|1+1|\"https://example.test/s.js\"|true|true|true|true"
    );
}

#[test]
fn webidl_structured_clone_domquad_and_non_serializable_interfaces() {
    let mut rt = runtime();
    rt.record_paint();
    let resp = ferrum_net::HttpResponse {
        final_url: Url::parse("https://event.test/app.js").unwrap(),
        version: Some(ferrum_net::HttpVersion::Http11),
        status: 200,
        reason: "OK".into(),
        headers: vec![("content-type".into(), "application/javascript".into())],
        body: b"console.log(1);".to_vec(),
        encoded_body_size: 15,
        duration_ms: 12,
        timing: ferrum_net::NetworkTiming::default(),
        from_cache: false,
        origin_tainted: false,
        tls_info: None,
        csp: None,
        nosniff: false,
    };
    rt.record_resource("https://event.test/app.js", &resp, "script");
    assert_eq!(
        eval(
            &mut rt,
            r#"
            function rejectsClone(v) {
                try { structuredClone(v); return false; }
                catch (e) { return e instanceof DOMException && e.name === 'DataCloneError'; }
            }

            // W3C Geometry 1 §5: DOMQuad is [Serializable] with sub-serialization of p1..p4
            var quad = new DOMQuad({ x: 1, y: 2, z: 3, w: 4 }, { x: 11, y: 2 }, { x: 11, y: 7 }, { x: 1, y: 7 });
            quad.p1.x = -3;
            var clonedQuad = structuredClone(quad);
            var pair = structuredClone({ q: quad, p: quad.p1 });
            clonedQuad.p2.y = 99;

            var quadCloneOk = clonedQuad instanceof DOMQuad
                && clonedQuad !== quad
                && clonedQuad.p1 instanceof DOMPoint
                && clonedQuad.p1 !== quad.p1
                && clonedQuad.p1.x === -3
                && clonedQuad.p1.z === 3
                && clonedQuad.p1.w === 4
                && quad.p2.y === 2
                && clonedQuad.getBounds().left === -3
                && pair.q instanceof DOMQuad
                && pair.p === pair.q.p1
                && pair.p !== quad.p1
                && JSON.stringify(pair.q) === JSON.stringify(quad);

            // HTML §2.7.3 + Performance Timeline / User Timing / UA-CH: non-[Serializable] interfaces reject structuredClone
            var mark = performance.mark('clone-m', { startTime: 5, detail: { ok: true } });
            var measure = performance.measure('clone-ms', { start: 5, duration: 3 });
            var res = performance.getEntriesByType('resource')[0];
            var nav = performance.getEntriesByType('navigation')[0];
            var paint = performance.getEntriesByType('paint')[0];

            var nonSerializableOk = [
                performance,
                performance.timing,
                performance.navigation,
                mark,
                measure,
                res,
                nav,
                paint,
                navigator.userAgentData
            ].every(rejectsClone);

            // Plain objects produced by toJSON() are structured-cloneable
            var markCopy = structuredClone(mark.toJSON());
            var timingCopy = structuredClone(performance.timing.toJSON());
            var resCopy = structuredClone(res.toJSON());
            var uadCopy = structuredClone(navigator.userAgentData.toJSON());
            var toJsonCloneOk = markCopy.name === 'clone-m'
                && markCopy.entryType === 'mark'
                && typeof timingCopy.navigationStart === 'number'
                && resCopy.initiatorType === 'script'
                && uadCopy.platform === navigator.userAgentData.platform
                && uadCopy.brands.length === navigator.userAgentData.brands.length;

            [quadCloneOk, nonSerializableOk, toJsonCloneOk].join('|')
        "#
        ),
        "true|true|true"
    );
}

#[test]
fn css_supports_compat_mode_svg_dompoint_and_discrete_display_transitions() {
    // 1. CSS.supports() + getComputedStyle.transitionBehavior
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var d = document.getElementById('host');
            d.style.transitionBehavior = 'allow-discrete';
            [
                CSS.supports('display', 'flex !important'),
                CSS.supports('display', 'flex !important extra'),
                CSS.supports('(display: /* c */ flex)'),
                CSS.supports('transition-behavior', 'allow-discrete'),
                CSS.supports('transition-behavior', 'bogus'),
                CSS.supports('not (position-anchor: --a)'),
                CSS.supports('(position-anchor: --a)'),
                CSS.supports('not display: flex'),
                CSS.supports('(display: flex) and color: red'),
                CSS.supports('display: flex'),
                'transitionBehavior' in getComputedStyle(d)
            ].join(',')
        "#
        ),
        "true,false,true,true,false,true,false,false,false,true,true"
    );

    // 2. document.compatMode across standards, quirks, HTML 4.01, DOMParser, about:blank iframe, createHTMLDocument, standalone SVG
    assert_eq!(
        eval(
            &mut rt,
            r#"
            var p = new DOMParser();
            var f = document.createElement('iframe');
            document.body.appendChild(f);
            [
                document.compatMode,
                f.contentDocument.compatMode,
                p.parseFromString('<div>hi</div>', 'text/html').compatMode,
                p.parseFromString('<!DOCTYPE html><div>hi</div>', 'text/html').compatMode,
                p.parseFromString('<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN"><div></div>', 'text/html').compatMode,
                p.parseFromString('<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN" "http://www.w3.org/TR/html4/loose.dtd"><div></div>', 'text/html').compatMode,
                p.parseFromString('<svg xmlns="http://www.w3.org/2000/svg"></svg>', 'image/svg+xml').compatMode,
                document.implementation.createHTMLDocument('t').compatMode
            ].join(',')
        "#
        ),
        "CSS1Compat,CSS1Compat,BackCompat,CSS1Compat,BackCompat,CSS1Compat,CSS1Compat,CSS1Compat"
    );

    let mut quirks_rt = JsRuntime::new(
        parse_html("<div>quirks</div>"),
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    );
    assert_eq!(eval(&mut quirks_rt, "document.compatMode"), "BackCompat");

    let mut svg_rt = JsRuntime::new(
        parse_html(r#"<svg xmlns="http://www.w3.org/2000/svg"><text id="t" x="10" y="20"><tspan id="s">abc</tspan><tspan id="d" dx="5" dy="4">de</tspan><tspan id="c" x="99" y="88" style="display:contents">xy</tspan></text></svg>"#),
        Url::parse("https://event.test/icon.svg").unwrap(),
        HttpClient::new(),
    );
    let svg_styles = ferrum_css::compute_styles(
        &svg_rt.doc,
        &[],
        ferrum_css::MediaViewport {
            width: 800.,
            height: 600.,
            dark_mode: false,
            reduced_motion: false,
        },
        &ferrum_css::InteractionState::default(),
    );
    svg_rt.view.styles = svg_styles.into();
    assert_eq!(eval(&mut svg_rt, "document.compatMode"), "CSS1Compat");
    let mut xml_svg_doc = ferrum_html::Document::new();
    let svg_root = xml_svg_doc.create_element("svg", ferrum_html::Namespace::Svg, Vec::new());
    xml_svg_doc.append_child(xml_svg_doc.root(), svg_root);
    let mut xml_svg_rt = JsRuntime::new(
        xml_svg_doc,
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    );
    assert_eq!(eval(&mut xml_svg_rt, "document.compatMode"), "CSS1Compat");

    // 3. SVGTextContentElement.getStartPositionOfChar returns resolved DOMPoint coordinates
    //    (inheriting <text> x/y, advancing across spans + dx/dy, ignoring x/y on display:contents).
    assert_eq!(
        eval(
            &mut svg_rt,
            r#"
            var t = document.getElementById('t');
            var s = document.getElementById('s');
            var d = document.getElementById('d');
            var c = document.getElementById('c');
            var ptT0 = t.getStartPositionOfChar({ valueOf: function() { return 0; } });
            var ptS0 = s.getStartPositionOfChar(0);
            var ptS1 = s.getStartPositionOfChar(1);
            var ptD0 = d.getStartPositionOfChar(0);
            var ptT3 = t.getStartPositionOfChar(3);
            var ptC0 = c.getStartPositionOfChar(0);
            var ptD1 = d.getStartPositionOfChar(1);
            var threwNoArg = false;
            try { t.getStartPositionOfChar(); } catch (e) { threwNoArg = e instanceof TypeError; }
            var threwBadThis = false;
            try { t.getStartPositionOfChar.call({}, 0); } catch (e) { threwBadThis = e instanceof TypeError; }
            [
                ptT0 instanceof DOMPoint,
                ptS0 instanceof DOMPoint,
                ptS0.x === 10 && ptS0.y === 20 && ptS0.z === 0 && ptS0.w === 1,
                ptS1.x > ptS0.x && ptS1.y === 20,
                Math.abs(ptD0.x - ptT3.x) < 0.01 && ptD0.y === 24 && ptD0.x > ptS1.x + 5,
                ptC0 instanceof DOMPoint && ptC0.x > ptD1.x && ptC0.x < 90 && ptC0.y === 24,
                t.getNumberOfChars() === 7 && s.getNumberOfChars() === 3 && c.getNumberOfChars() === 2,
                threwNoArg,
                threwBadThis
            ].join(',')
        "#
        ),
        "true,true,true,true,true,true,true,true,true"
    );

    // 4. Discrete display: block -> none transitions: concurrent opacity fade-out, last-wins override,
    //    descendant style restoration while visible, and no re-trigger after end.
    let mut tr_rt = JsRuntime::new(
        parse_html("<!doctype html><div id='a' style='display:block;opacity:1;transition:opacity 1s, display 1s allow-discrete'><p id='child' style='color:rgb(1, 2, 3)'>hi</p></div><div id='b' style='display:block;transition:all 1s allow-discrete, display 1s normal'></div>"),
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    );
    let vp = ferrum_css::MediaViewport {
        width: 800.,
        height: 600.,
        dark_mode: false,
        reduced_motion: false,
    };
    let initial = ferrum_css::compute_styles(&tr_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    tr_rt.view.styles = initial.into();
    eval(&mut tr_rt, "document.getElementById('a').style.display = 'none'; document.getElementById('a').style.opacity = '0'; document.getElementById('b').style.display = 'none';");
    let mut next = ferrum_css::compute_styles(&tr_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    let child_id = tr_rt.doc.get_element_by_id("child").unwrap();
    assert!(!next.contains_key(&child_id), "cascade omits descendants of display:none before animation sampling");
    tr_rt.sample_animations(&mut next, &[]);
    let a_id = tr_rt.doc.get_element_by_id("a").unwrap();
    let b_id = tr_rt.doc.get_element_by_id("b").unwrap();
    assert_eq!(next[&a_id].display, ferrum_css::Display::Block);
    assert_eq!(
        next.get(&child_id).map(|s| (s.display, s.color)),
        Some((ferrum_css::Display::Block, ferrum_css::CssColor::rgb(1, 2, 3))),
        "exit transition keeping #a visible must restore #child's computed style"
    );
    assert_eq!(next[&b_id].display, ferrum_css::Display::None);
    assert_eq!(
        eval(&mut tr_rt, "document.getElementById('a').getAnimations().map(function(x){return x.transitionProperty;}).sort().join(',')"),
        "display,opacity"
    );
    assert_eq!(
        eval(&mut tr_rt, "document.getElementById('b').getAnimations().length"),
        "0"
    );
    // Finish the transitions and confirm display:none does not re-trigger an infinite loop.
    eval(&mut tr_rt, "document.getElementById('a').getAnimations().forEach(function(x){ x.finish(); });");
    tr_rt.view.styles = next.clone().into();
    let mut after_finish = ferrum_css::compute_styles(&tr_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    tr_rt.sample_animations(&mut after_finish, &[]);
    assert_eq!(after_finish[&a_id].display, ferrum_css::Display::None);
    tr_rt.view.styles = after_finish.clone().into();
    let mut after_second = ferrum_css::compute_styles(&tr_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    tr_rt.sample_animations(&mut after_second, &[]);
    assert_eq!(after_second[&a_id].display, ferrum_css::Display::None);
    assert_eq!(
        eval(&mut tr_rt, "document.getElementById('a').getAnimations().length"),
        "0"
    );

    // 5. Animating a flex container to `display: block` must recompute child box adjustments
    //    (un-blockifying `<span>` children back to `inline` in both styles and layout).
    let mut anim_rt = JsRuntime::new(
        parse_html("<!doctype html><div id='flex' style='display:flex'><span id='s1'>A</span><span id='s2'>B</span></div>"),
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    );
    let flex_id = anim_rt.doc.get_element_by_id("flex").unwrap();
    let s1_id = anim_rt.doc.get_element_by_id("s1").unwrap();
    let s2_id = anim_rt.doc.get_element_by_id("s2").unwrap();
    let flex_init = ferrum_css::compute_styles(&anim_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    assert_eq!(flex_init[&s1_id].display, ferrum_css::Display::Block);
    assert_eq!(flex_init[&s2_id].display, ferrum_css::Display::Block);
    anim_rt.view.styles = flex_init.into();
    // Seed initial clean layout generation so the post-animate read exercises stale display animation detection.
    assert_eq!(
        eval(&mut anim_rt, "getComputedStyle(document.getElementById('s1')).display"),
        "block"
    );
    eval(&mut anim_rt, "document.getElementById('flex').animate([{display:'block'},{display:'block'}], {duration:1000, fill:'forwards'});");
    assert_eq!(
        eval(&mut anim_rt, "getComputedStyle(document.getElementById('flex')).display + ',' + getComputedStyle(document.getElementById('s1')).display + ',' + getComputedStyle(document.getElementById('s2')).display"),
        "block,inline,inline"
    );
    let mut anim_styles = ferrum_css::compute_styles(&anim_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    anim_rt.sample_animations(&mut anim_styles, &[]);
    assert_eq!(anim_styles[&flex_id].display, ferrum_css::Display::Block);
    assert_eq!(
        anim_styles[&s1_id].display,
        ferrum_css::Display::Inline,
        "child span must un-blockify to inline when parent flex animates to block"
    );
    assert_eq!(anim_styles[&s2_id].display, ferrum_css::Display::Inline);
    // `animation_sample()` must yield `None` when `display` is animated so `Tab` runs full subtree adjustment.
    assert!(anim_rt.animation_sample().is_none());

    // 6. Revealing a `display: none` ancestor via Web Animation must sample active animations
    //    on newly materialized descendants (even nested revealed subtrees that lacked initial styles).
    let mut rev_rt = JsRuntime::new(
        parse_html(
            "<!doctype html><div id='outer' style='display:none'><div id='mid' style='display:none'><div id='leaf' style='opacity:1'>hi</div></div><div id='child' style='opacity:1'>ok</div></div>",
        ),
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    );
    let outer_id = rev_rt.doc.get_element_by_id("outer").unwrap();
    let mid_id = rev_rt.doc.get_element_by_id("mid").unwrap();
    let child_id = rev_rt.doc.get_element_by_id("child").unwrap();
    let leaf_id = rev_rt.doc.get_element_by_id("leaf").unwrap();
    let rev_init = ferrum_css::compute_styles(&rev_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    assert_eq!(rev_init[&outer_id].display, ferrum_css::Display::None);
    assert!(!rev_init.contains_key(&child_id), "initial display:none cascade omits descendant");
    assert!(!rev_init.contains_key(&leaf_id), "initial display:none cascade omits grandchild");
    rev_rt.view.styles = rev_init.into();
    eval(
        &mut rev_rt,
        "document.getElementById('outer').animate([{display:'block'},{display:'block'}], {duration:1000, fill:'forwards'});
         document.getElementById('child').animate([{opacity:0.25},{opacity:0.25}], {duration:1000, fill:'forwards'});
         document.getElementById('mid').animate([{display:'block'},{display:'block'}], {duration:1000, fill:'forwards'});
         document.getElementById('leaf').animate([{opacity:0.4},{opacity:0.4}], {duration:1000, fill:'forwards'});",
    );
    let mut rev_styles = ferrum_css::compute_styles(&rev_rt.doc, &[], vp, &ferrum_css::InteractionState::default());
    rev_rt.sample_animations(&mut rev_styles, &[]);
    assert_eq!(rev_styles[&outer_id].display, ferrum_css::Display::Block);
    assert_eq!(rev_styles[&mid_id].display, ferrum_css::Display::Block);
    assert!(
        (rev_styles[&child_id].opacity - 0.25).abs() < 0.01,
        "newly materialized child animation must be sampled, got opacity={}",
        rev_styles[&child_id].opacity
    );
    assert!(
        (rev_styles[&leaf_id].opacity - 0.4).abs() < 0.01,
        "nested newly materialized leaf animation must be sampled, got opacity={}",
        rev_styles[&leaf_id].opacity
    );
    assert_eq!(
        eval(&mut rev_rt, "getComputedStyle(document.getElementById('child')).opacity + ',' + getComputedStyle(document.getElementById('leaf')).opacity"),
        "0.25,0.4"
    );

    // 7. CSS animations on an element and its descendants must remain active throughout
    //    a discrete `display` exit transition (`allow-discrete`) and only cancel once
    //    the exit transition finishes and the subtree actually becomes `display: none`.
    let exit_css = r#"
        @keyframes pulse { from { opacity: 0.4; } to { opacity: 0.4; } }
        @keyframes fadechild { from { opacity: 0.3; } to { opacity: 0.3; } }
        @keyframes fadeleaf { from { opacity: 0.2; } to { opacity: 0.2; } }
        #parent {
            display: block;
            transition: display 1s allow-discrete;
            animation: pulse 2s infinite;
        }
        #parent.gone { display: none; }
        #desc { animation: fadechild 2s infinite; }
        #desc.hide { display: none; }
        #leaf { animation: fadeleaf 2s infinite; }
    "#;
    let exit_sheet = std::rc::Rc::new(ferrum_css::parse_stylesheet(exit_css));
    let mut exit_rt = JsRuntime::new(
        parse_html(&format!(
            "<!doctype html><style>{exit_css}</style><div id='parent'><div id='desc'><span id='leaf'>hi</span></div></div>"
        )),
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    );
    let p_id = exit_rt.doc.get_element_by_id("parent").unwrap();
    let d_id = exit_rt.doc.get_element_by_id("desc").unwrap();
    let l_id = exit_rt.doc.get_element_by_id("leaf").unwrap();
    let sheets = [exit_sheet.clone()];
    let mut s0 = ferrum_css::compute_styles(
        &exit_rt.doc,
        &[(*exit_sheet).clone()],
        vp,
        &ferrum_css::InteractionState::default(),
    );
    exit_rt.sample_animations(&mut s0, &sheets);
    assert!((s0[&p_id].opacity - 0.4).abs() < 0.01);
    assert!((s0[&d_id].opacity - 0.3).abs() < 0.01);
    assert!((s0[&l_id].opacity - 0.2).abs() < 0.01);
    exit_rt.view.styles = s0.into();

    // Switch `#parent` to `display: none` with `transition: display 1s allow-discrete`.
    eval(&mut exit_rt, "document.getElementById('parent').className = 'gone';");
    let mut s1 = ferrum_css::compute_styles(
        &exit_rt.doc,
        &[(*exit_sheet).clone()],
        vp,
        &ferrum_css::InteractionState::default(),
    );
    assert_eq!(s1[&p_id].display, ferrum_css::Display::None);
    assert!(!s1.contains_key(&d_id));
    assert!(!s1.contains_key(&l_id));
    exit_rt.sample_animations(&mut s1, &sheets);
    assert_eq!(s1[&p_id].display, ferrum_css::Display::Block, "exit transition keeps parent visible");
    assert!(
        (s1[&p_id].opacity - 0.4).abs() < 0.01,
        "parent CSS animation must NOT snap back during display exit transition, got {}",
        s1[&p_id].opacity
    );
    assert!(
        (s1[&d_id].opacity - 0.3).abs() < 0.01,
        "descendant CSS animation must stay active during parent display exit transition, got {}",
        s1[&d_id].opacity
    );
    assert!(
        (s1[&l_id].opacity - 0.2).abs() < 0.01,
        "grandchild CSS animation must stay active during parent display exit transition, got {}",
        s1[&l_id].opacity
    );
    exit_rt.view.styles = s1.into();
    assert_eq!(
        eval(
            &mut exit_rt,
            "document.getElementById('parent').getAnimations().length + ',' + document.getElementById('desc').getAnimations().length + ',' + document.getElementById('leaf').getAnimations().length"
        ),
        "2,1,1"
    );
    assert_eq!(
        eval(
            &mut exit_rt,
            "getComputedStyle(document.getElementById('parent')).display + ',' + getComputedStyle(document.getElementById('parent')).opacity + ',' + getComputedStyle(document.getElementById('desc')).opacity + ',' + getComputedStyle(document.getElementById('leaf')).opacity"
        ),
        "block,0.4,0.3,0.2"
    );

    // If descendant explicitly hides itself without allow-discrete while parent is still exiting,
    // descendant and grandchild CSS animations cancel immediately while parent's stays active.
    eval(&mut exit_rt, "document.getElementById('desc').className = 'hide';");
    assert_eq!(
        eval(
            &mut exit_rt,
            "document.getElementById('parent').getAnimations().length + ',' + document.getElementById('desc').getAnimations().length + ',' + document.getElementById('leaf').getAnimations().length"
        ),
        "2,0,0"
    );
    assert_eq!(
        eval(
            &mut exit_rt,
            "getComputedStyle(document.getElementById('parent')).opacity + ',' + getComputedStyle(document.getElementById('desc')).display"
        ),
        "0.4,none"
    );

    // Restore `#desc`, then finish `#parent`'s display exit transition: all CSS animations cancel cleanly.
    eval(&mut exit_rt, "document.getElementById('desc').className = '';");
    assert_eq!(
        eval(
            &mut exit_rt,
            "getComputedStyle(document.getElementById('desc')).opacity + ',' + getComputedStyle(document.getElementById('leaf')).opacity"
        ),
        "0.3,0.2"
    );
    eval(
        &mut exit_rt,
        "document.getElementById('parent').getAnimations().filter(a => a.transitionProperty === 'display').forEach(a => a.finish());",
    );
    assert_eq!(
        eval(
            &mut exit_rt,
            "getComputedStyle(document.getElementById('parent')).display + ',' + document.getElementById('parent').getAnimations().length + ',' + document.getElementById('desc').getAnimations().length + ',' + document.getElementById('leaf').getAnimations().length"
        ),
        "none,0,0,0"
    );
}
