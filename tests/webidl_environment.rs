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
