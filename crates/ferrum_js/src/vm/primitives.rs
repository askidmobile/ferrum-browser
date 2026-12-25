//! Primitive wrapper objects use internal data, independent of the user
//! visible prototype. This is important for Reflect.construct and subclasses.
use super::*;

pub(super) fn unwrap(rt: &mut JsRuntime, value: JsVal, kind: &str) -> Result<JsVal, JsVal> {
    let inner = match value {
        JsVal::Object(id) => match &rt.heap[id.0].kind {
            ObjectKind::Boxed(x) => x.clone(),
            _ => JsVal::Undefined,
        },
        v => v,
    };
    match (&inner, kind) {
        (JsVal::Bool(_), "Boolean")
        | (JsVal::Number(_), "Number")
        | (JsVal::BigInt(_), "BigInt")
        | (JsVal::Str(_), "String")
        | (JsVal::Symbol(_), "Symbol") => Ok(inner),
        _ => Err(rt.throw_str(format!(
            "TypeError: {kind} method called with an incompatible receiver"
        ))),
    }
}
pub(super) fn number(rt: &mut JsRuntime, this: JsVal) -> Result<f64, JsVal> {
    Ok(unwrap(rt, this, "Number")?.to_number())
}
pub(super) fn object(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(v) = args.first() else {
        return Ok(JsVal::Object(rt.alloc_plain_obj()));
    };
    Ok(match v{
        JsVal::Object(_)=>v.clone(),
        JsVal::Null|JsVal::Undefined=>JsVal::Object(rt.alloc_plain_obj()),
        _=>JsVal::Object(rt.box_primitive(v.clone()))
    })
}

impl JsRuntime {
    pub(crate) fn box_primitive(&mut self,v:JsVal)->ObjId{
        let proto=match v{
            JsVal::BigInt(_)=>self.bigint_proto,
            JsVal::Number(_)=>self.number_proto,
            JsVal::Bool(_)=>self.boolean_proto,
            JsVal::Str(_)=>self.string_proto,
            JsVal::Symbol(_)=>self.symbol_proto,
            _=>self.object_proto
        };
        self.alloc_obj(Some(proto),ObjectKind::Boxed(v))
    }

    pub(super) fn prototype_from_target(
        &mut self,
        target: ObjId,
        fallback: ObjId,
    ) -> Result<ObjId, JsVal> {
        match self.get_prop(&JsVal::Object(target), "prototype")? {
            JsVal::Object(p) => Ok(p),
            _ => {
                // GetFunctionRealm checks for a revoked proxy *after* reading
                // newTarget.prototype. A getter may just have revoked it.
                let mut id = target;
                loop {
                    match &self.heap[id.0].kind {
                        ObjectKind::RevokedProxy { .. } => return Err(self.revoked()),
                        ObjectKind::Function(JsFunction::Bound(b)) => id = b.target,
                        ObjectKind::Proxy { target, .. } => id = *target,
                        _ => break,
                    }
                }
                let target_realm = self.heap[id.0].realm;
                if target_realm != self.realms.current {
                    return Ok(self.map_fallback_proto(fallback, target_realm));
                }
                Ok(fallback)
            }
        }
    }

    fn map_fallback_proto(&mut self, fallback: ObjId, target_realm: u16) -> ObjId {
        if target_realm == self.realms.current {
            return fallback;
        }
        enum IntrinsicKey {
            Object,
            Function,
            Array,
            String,
            Number,
            BigInt,
            Boolean,
            Symbol,
            Promise,
            RegExp,
            TypedArray,
            DataView,
            Map,
            Set,
            Dom,
            Canvas2d,
            Webgl,
            StringIterator,
            ArrayIterator,
            Error(usize),
            Interface(&'static str),
        }
        let key = if fallback == self.object_proto {
            Some(IntrinsicKey::Object)
        } else if fallback == self.function_proto {
            Some(IntrinsicKey::Function)
        } else if fallback == self.array_proto {
            Some(IntrinsicKey::Array)
        } else if fallback == self.string_proto {
            Some(IntrinsicKey::String)
        } else if fallback == self.number_proto {
            Some(IntrinsicKey::Number)
        } else if fallback == self.bigint_proto {
            Some(IntrinsicKey::BigInt)
        } else if fallback == self.boolean_proto {
            Some(IntrinsicKey::Boolean)
        } else if fallback == self.symbol_proto {
            Some(IntrinsicKey::Symbol)
        } else if fallback == self.promise_proto {
            Some(IntrinsicKey::Promise)
        } else if fallback == self.regexp_proto {
            Some(IntrinsicKey::RegExp)
        } else if fallback == self.typed_array_proto {
            Some(IntrinsicKey::TypedArray)
        } else if fallback == self.dataview_proto {
            Some(IntrinsicKey::DataView)
        } else if fallback == self.map_proto {
            Some(IntrinsicKey::Map)
        } else if fallback == self.set_proto {
            Some(IntrinsicKey::Set)
        } else if fallback == self.dom_proto {
            Some(IntrinsicKey::Dom)
        } else if fallback == self.canvas2d_proto {
            Some(IntrinsicKey::Canvas2d)
        } else if fallback == self.webgl_proto {
            Some(IntrinsicKey::Webgl)
        } else if fallback == self.string_iterator_proto {
            Some(IntrinsicKey::StringIterator)
        } else if fallback == self.array_iterator_proto {
            Some(IntrinsicKey::ArrayIterator)
        } else if let Some(idx) = self.error_prototypes.iter().position(|&p| p == fallback) {
            Some(IntrinsicKey::Error(idx))
        } else {
            self.dom_interfaces
                .iter()
                .find_map(|(&name, &p)| (p == fallback).then_some(IntrinsicKey::Interface(name)))
        };
        let Some(key) = key else {
            return fallback;
        };
        self.with_realm(target_realm, |rt| match key {
            IntrinsicKey::Object => rt.object_proto,
            IntrinsicKey::Function => rt.function_proto,
            IntrinsicKey::Array => rt.array_proto,
            IntrinsicKey::String => rt.string_proto,
            IntrinsicKey::Number => rt.number_proto,
            IntrinsicKey::BigInt => rt.bigint_proto,
            IntrinsicKey::Boolean => rt.boolean_proto,
            IntrinsicKey::Symbol => rt.symbol_proto,
            IntrinsicKey::Promise => rt.promise_proto,
            IntrinsicKey::RegExp => rt.regexp_proto,
            IntrinsicKey::TypedArray => rt.typed_array_proto,
            IntrinsicKey::DataView => rt.dataview_proto,
            IntrinsicKey::Map => rt.map_proto,
            IntrinsicKey::Set => rt.set_proto,
            IntrinsicKey::Dom => rt.dom_proto,
            IntrinsicKey::Canvas2d => rt.canvas2d_proto,
            IntrinsicKey::Webgl => rt.webgl_proto,
            IntrinsicKey::StringIterator => rt.string_iterator_proto,
            IntrinsicKey::ArrayIterator => rt.array_iterator_proto,
            IntrinsicKey::Error(i) => rt.error_prototypes[i],
            IntrinsicKey::Interface(name) => {
                rt.dom_interfaces.get(name).copied().unwrap_or(fallback)
            }
        })
    }

    pub(super) fn construct_with_target(
        &mut self,
        ctor: ObjId,
        args: &[JsVal],
        target: ObjId,
    ) -> Result<JsVal, JsVal> {
        if !self.is_constructor(ctor) || !self.is_constructor(target) {
            return Err(self.throw_str("TypeError: newTarget is not a constructor"));
        }
        match self.heap[ctor.0].kind{
            ObjectKind::Proxy{target:base,handler}=>return self.proxy_construct(base,handler,args,target),
            ObjectKind::RevokedProxy{..}=>return Err(self.revoked()),
            _=>{}
        }
        if let ObjectKind::Function(JsFunction::Bound(b)) = &self.heap[ctor.0].kind {
            let underlying = b.target;
            let mut bound_args = b.bound_args.clone();
            if ferrum_platform::stack_is_low() {
                return Err(self.throw_str("RangeError: constructor nesting limit"));
            }
            bound_args.extend_from_slice(args);
            return self.construct_with_target(
                underlying,
                &bound_args,
                if target == ctor { underlying } else { target },
            );
        }
        let target_realm = self.heap[target.0].realm;
        if let Some(result) = self.with_realm(target_realm, |rt| {
            rt.custom
                .defined(target)
                .then(|| crate::components::construct(rt, ctor, target, args))
                .flatten()
        }) {
            return result;
        }
        let ctor_realm = self.heap[ctor.0].realm;
        let saved_realm = self.realms.current;
        let saved_caller = self.realms.caller;
        self.realms.caller = saved_realm;
        if saved_realm != ctor_realm {
            self.switch_realm(ctor_realm);
        }
        let outcome = self.construct_with_target_in_realm(ctor, args, target);
        if self.realms.current != saved_realm {
            self.switch_realm(saved_realm);
        }
        self.realms.caller = saved_caller;
        outcome
    }

    fn construct_with_target_in_realm(
        &mut self,
        ctor: ObjId,
        args: &[JsVal],
        target: ObjId,
    ) -> Result<JsVal, JsVal> {
        if matches!(&self.heap[ctor.0].kind,ObjectKind::Function(JsFunction::User{ast,..}) if ast.constructor==Some(ClassConstructor::Derived))
        {
            return self.invoke(ctor, JsVal::Undefined, args, Some(target));
        }
        // Buffer and DataView validation precedes newTarget.prototype.
        // Some intrinsics must know newTarget before the first observable
        // operation on the result (e.g. reading a subclass' add/set).
        let mut fallback=self.object_proto;
        let mut boxed = None;
        if let ObjectKind::Function(JsFunction::Native{name,func})=self.heap[ctor.0].kind{
            // Wrapper constructors convert their argument before reading
            // newTarget.prototype. Only a direct call to String(symbol)
            // returns a description; construction uses ordinary ToString.
            if matches!(name, "Boolean" | "Number" | "String") {
                fallback = match name {
                    "String" => self.string_proto,
                    "Number" => self.number_proto,
                    _ => self.boolean_proto,
                };
                if name == "String" && matches!(args.first(), Some(JsVal::Symbol(_))) {
                    return Err(self.throw_str("TypeError: Cannot convert a Symbol value to a string"));
                }
                boxed = Some(func(self, JsVal::Undefined, args)?);
            }
            if ctor == self.regexp_ctor {
                return patterns::construct_with_target(self, args, target);
            }
            if matches!(
                name,
                "Function" | "GeneratorFunction" | "AsyncFunction" | "AsyncGeneratorFunction"
            ) {
                let (asynchronous, generator) = match name {
                    "Function" => (false, false),
                    "GeneratorFunction" => (false, true),
                    "AsyncFunction" => (true, false),
                    _ => (true, true),
                };
                return coroutine::generator::dynamic_with_target(
                    self,
                    args,
                    asynchronous,
                    generator,
                    Some(target),
                );
            }
            if crate::temporal::constructor_name(name) || matches!(name,"DataView"|"ArrayBuffer"|"SharedArrayBuffer"|"Promise"|"Map"|"Set"|"WeakMap"|"WeakSet"|"Iterator"){
                return self.invoke(ctor,JsVal::Object(target),args,Some(target));
            }
            if (crate::streams::constructor(name) || matches!(name,"AsyncDisposableStack"|"DisposableStack"|"WeakRef"|"FinalizationRegistry"|"Date"|"NumberFormat"|"Locale"|"PluralRules"|"ListFormat"|"RelativeTimeFormat"|"DateTimeFormat"|"Collator"|"Segmenter"|"DisplayNames"|"DurationFormat"))
                && let Some(&proto)=self.dom_interfaces.get(name) {
                fallback=proto;
            }
            if let Some(proto)=crate::errors::intrinsic(self,name) {
                fallback=proto;
            }
            if name == "Array" {
                fallback = self.array_proto;
            }
            if name!="Array" && name.ends_with("Array") && let Some(&p)=self.dom_interfaces.get(name){
                fallback=p;
                if !matches!(args.first(),None|Some(JsVal::Object(_))){
                    binary::index(self,args.first(),9_007_199_254_740_991u64 as usize)?;
                }
            }
        }
        let proto = self.prototype_from_target(target, fallback)?;
        if let Some(primitive) = boxed {
            return Ok(JsVal::Object(
                self.alloc_obj(Some(proto), ObjectKind::Boxed(primitive)),
            ));
        }
        if let ObjectKind::Function(JsFunction::Native { name, .. }) = self.heap[ctor.0].kind {
            if ctor != target && name == "Object" {
                return Ok(JsVal::Object(
                    self.alloc_obj(Some(proto), ObjectKind::Ordinary),
                ));
            }
            if matches!(name, "Symbol" | "BigInt") {
                return Err(self.throw_str(format!("TypeError: {name} is not a constructor")));
            }
        }
        let inst = self.alloc_obj(Some(proto), ObjectKind::Ordinary);
        let ret = self.invoke(ctor, JsVal::Object(inst), args, Some(target))?;
        // These intrinsic constructors allocate fresh, branded objects.
        // Preserve those internal slots but apply newTarget.prototype.
        if ctor != target
            && let JsVal::Object(id) = ret
            && let ObjectKind::Function(JsFunction::Native { name, .. }) = self.heap[ctor.0].kind
            && (crate::streams::constructor(name) || matches!(self.heap[id.0].kind, ObjectKind::Intl(_)) || matches!(
                name,
                "Date"
                    | "Function"
                    | "WeakRef"
                    | "FinalizationRegistry"
                    | "RegExp"
                    | "URL"
                    | "URLSearchParams"
                    | "Blob"
                | "Request" | "Response" | "Headers"
                    | "File"
                    | "DOMException"
                    | "TextDecoder"
                    | "TextEncoder"
            ) || name.ends_with("Array")
                || name.ends_with("Error"))
        {
            self.heap[id.0].set_proto(Some(proto));
        }
        Ok(if matches!(ret, JsVal::Object(_)) {
            ret
        } else {
            JsVal::Object(inst)
        })
    }
}
