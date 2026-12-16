//! ECMAScript function metadata and built-in property attributes.
//! Functions reserve length and name in creation order, but need no
//! property allocation until a script changes one of those descriptors.
use super::*;

fn metadata(v: JsVal, order: u64) -> PropSlot {
    PropSlot {
        enumerable: false,
        writable: false,
        order,
        ..PropSlot::data(v)
    }
}

impl JsRuntime {
    // NamedEvaluation sets the display name without creating an inner
    // lexical binding. An explicit function/class name has its own scope.
    pub(super) fn named_init(
        &mut self,
        expr: &JsExpr,
        name: &str,
        env: EnvId,
        this: &JsVal,
    ) -> Result<JsVal, JsVal> {
        if let JsExpr::Class(class) = expr
            && class.name.is_none()
        {
            return self.eval_class_expr(class, Some(name), env, this);
        }
        let value = self.eval_expr(expr, env, this)?;
        if let JsExpr::Function(f) = expr
            && f.name.is_none()
            && let JsVal::Object(id) = value
        {
            self.name_function(id, name, MethodKind::Method);
        }
        Ok(value)
    }

    pub(super) fn binding_init(
        &mut self,
        expr: &JsExpr,
        pat: &BindingPattern,
        env: EnvId,
        this: &JsVal,
    ) -> Result<JsVal, JsVal> {
        match pat {
            BindingPattern::Ident(name) => self.named_init(expr, if name=="*default*"{"default"}else{name}, env, this),
            _ => self.eval_expr(expr, env, this),
        }
    }

    pub(super) fn name_function(&mut self, id: ObjId, key: &str, kind: MethodKind) {
        let prefix = match kind {
            MethodKind::Method => "",
            MethodKind::Getter => "get ",
            MethodKind::Setter => "set ",
        };
        let name = if key.starts_with("@@") {
            if let Some(description) = symbols::description(key){
                format!("{prefix}[{description}]")
            }else{
                prefix.to_owned()
            }
        } else {
            format!("{prefix}{}",symbols::ordinary(key))
        };
        self.heap[id.0].put("name", metadata(JsVal::str(name), 1));
    }
    pub(crate) fn is_callable(&self, mut id: ObjId) -> bool {
        for _ in 0..128 {
            match self.heap[id.0].kind {
                ObjectKind::RevokedProxy{callable,..}=>return callable,
                ObjectKind::Proxy { target, .. } => id = target,
                ObjectKind::Function(_) => return true,
                _ => return id.is_html_dda(),
            }
        }
        false
    }
    pub(crate) fn is_constructor(&self, mut id: ObjId) -> bool {
        for _ in 0..128 {
            match self.heap[id.0].kind {
                ObjectKind::RevokedProxy{constructible,..}=>return constructible,
                ObjectKind::Proxy { target, .. }
                | ObjectKind::Function(JsFunction::Bound { target, .. }) => id = target,
                _ => return self.heap[id.0].constructible,
            }
        }
        false
    }
    #[inline]
    pub(super) fn function_descriptor(&self, id: ObjId, key: &str) -> Option<PropSlot> {
        let obj = &self.heap[id.0];
        let order = obj.deferred_key(key)?;
        let ObjectKind::Function(f) = &obj.kind else {
            return None;
        };
        let value = if order == 0 {
            let n = match f {
                JsFunction::User { ast, .. } => ast
                    .params
                    .iter()
                    .take_while(|p| !p.is_rest && p.default.is_none())
                    .count(),
                _ => obj.native_length as usize,
            };
            JsVal::Number(n as f64)
        } else {
            JsVal::str(match f {
                JsFunction::User { ast, .. } => ast.name.as_deref().unwrap_or(""),
                JsFunction::Forward(mode) => mode.name(),
                JsFunction::Native { name, .. } => *name,
                JsFunction::WasmExport { export_name, .. } => export_name,
                JsFunction::Bound { .. } => "bound ",
            })
        };
        Some(metadata(value, order))
    }
    pub(super) fn bind_metadata(
        &mut self,
        bound: ObjId,
        target: ObjId,
        argc: usize,
    ) -> Result<(), JsVal> {
        let length = if self.checked_slot(target, "length")?.is_some() {
            match self.get_prop(&JsVal::Object(target), "length")? {
                JsVal::Number(v) if v > 0. => (v.trunc() - argc as f64).max(0.),
                _ => 0.,
            }
        } else {
            0.
        };
        let target = JsVal::Object(target);
        let name = match self.get_prop(&target, "name")? {
            JsVal::Str(name) => format!("bound {name}"),
            _ => "bound ".to_owned(),
        };
        let obj = &mut self.heap[bound.0];
        obj.put("length", metadata(JsVal::Number(length), 0));
        obj.put("name", metadata(JsVal::str(name), 1));
        Ok(())
    }

    fn builtin_object(&self, id: ObjId, key: &str) -> Option<ObjId> {
        match self.heap[id.0].props.get(key)?.value {
            JsVal::Object(o) => Some(o),
            _ => None,
        }
    }

    fn lengths(&mut self, owner: ObjId, n: u8, names: &str) {
        for key in names.split_ascii_whitespace() {
            if let Some(id) = self.builtin_object(owner, key)
                && matches!(
                    self.heap[id.0].kind,
                    ObjectKind::Function(JsFunction::Native { .. })
                )
            {
                self.heap[id.0].native_length = n;
            }
        }
    }
    fn standard_attributes(&mut self, owner: ObjId) {
        self.heap[owner.0]
            .props
            .for_each_mut(|s| s.enumerable = false);
        if let Some(tag) = self.heap[owner.0].props.get_mut("@@toStringTag") {
            tag.writable = false;
        }
    }
    fn constants(&mut self, id: ObjId, names: &str) {
        for key in names.split_ascii_whitespace() {
            if let Some(prop) = self.heap[id.0].props.get_mut(key) {
                prop.enumerable = false;
                prop.configurable = false;
                prop.writable = false;
            }
        }
    }
    pub(super) fn initialize_intrinsics(&mut self) {
        let global = self.global_obj;
        self.standard_attributes(global);
        for id in [self.array_iterator_proto,self.string_iterator_proto,
            self.dom_interfaces["Map Iterator"],self.dom_interfaces["Set Iterator"]] {
            self.standard_attributes(id);
        }
        self.constants(global, "Infinity NaN undefined");
        self.lengths(global,1,"Object Function Boolean Error EvalError RangeError ReferenceError SyntaxError TypeError URIError Number BigInt Array String ArrayBuffer SharedArrayBuffer DataView Promise WeakRef FinalizationRegistry eval isFinite isNaN parseFloat decodeURI decodeURIComponent encodeURI encodeURIComponent escape unescape");
        self.lengths(global, 2, "parseInt RegExp Proxy AggregateError");
        self.lengths(global, 3, "SuppressedError");
        self.lengths(global, 7, "Date");
        if let Some(proxy)=self.builtin_object(global,"Proxy"){self.lengths(proxy,2,"revocable");}
        let setup = |name: &str, rt: &mut Self| {
            let ctor = rt.builtin_object(global, name)?;
            rt.standard_attributes(ctor);
            let proto = rt.builtin_object(ctor, "prototype");
            if let Some(proto) = proto {
                rt.standard_attributes(proto);
                rt.constants(ctor, "prototype");
            }
            Some((ctor, proto))
        };
        for name in [
            "Object",
            "Function",
            "Array",
            "String",
            "Number",
            "Boolean",
            "Symbol",
            "BigInt",
            "Date",
            "RegExp",
            "Map",
            "Set",
            "Iterator",
            "WeakMap",
            "WeakSet",
            "WeakRef",
            "FinalizationRegistry",
            "Promise",
            "ArrayBuffer",
            "SharedArrayBuffer",
            "DataView",
            "Error",
            "EvalError",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "TypeError",
            "URIError",
            "AggregateError",
            "SuppressedError",
            "DisposableStack",
            "AsyncDisposableStack",
            "JSON",
            "Math",
            "Reflect",
            "Proxy",
        ] {
            let Some((c, proto)) = setup(name, self) else {
                continue;
            };
            let p = proto.unwrap_or(c);
            match name {
                "Object" => {
                    self.lengths(c,1,"keys entries values getOwnPropertyNames getOwnPropertySymbols getOwnPropertyDescriptors getPrototypeOf freeze seal preventExtensions isFrozen isSealed isExtensible fromEntries");
                    self.lengths(c,2,"assign create defineProperties getOwnPropertyDescriptor hasOwn is setPrototypeOf groupBy");
                    self.lengths(c, 3, "defineProperty");
                    self.lengths(p,1,"hasOwnProperty isPrototypeOf propertyIsEnumerable __lookupGetter__ __lookupSetter__");
                    self.lengths(p,2,"__defineGetter__ __defineSetter__");
                }
                "Function" => {
                    self.lengths(p, 1, "bind call");
                    self.lengths(p, 2, "apply");
                }
                "Array" => {
                    self.lengths(c, 1, "isArray from fromAsync");
                    self.collection_lengths(p);
                }
                "String" => {
                    self.lengths(c, 1, "fromCharCode fromCodePoint raw");
                    self.lengths(p,1,"at charAt charCodeAt codePointAt concat endsWith includes indexOf lastIndexOf localeCompare match matchAll padEnd padStart repeat search startsWith");
                    self.lengths(p, 2, "replace replaceAll slice split substr substring");
                }
                "BigInt" => {
                    self.lengths(c, 2, "asUintN asIntN");
                }
                "Number" => {
                    self.constants(c,"EPSILON MAX_SAFE_INTEGER MIN_SAFE_INTEGER MAX_VALUE MIN_VALUE NaN POSITIVE_INFINITY NEGATIVE_INFINITY");
                    self.lengths(c, 1, "isFinite isInteger isNaN isSafeInteger parseFloat");
                    self.lengths(c, 2, "parseInt");
                    self.lengths(p, 1, "toExponential toFixed toPrecision toString");
                }
                "Symbol" => {
                    self.constants(c,"asyncDispose dispose asyncIterator hasInstance isConcatSpreadable iterator match matchAll replace search species split toPrimitive toStringTag unscopables");
                    self.lengths(c, 1, "for keyFor");
                }
                "Date" => {
                    self.lengths(c, 1, "parse");
                    self.lengths(c, 7, "UTC");
                    self.lengths(p,1,"toJSON setDate setUTCDate setYear setTime setMilliseconds setUTCMilliseconds");
                    self.lengths(p, 2, "setSeconds setUTCSeconds setMonth setUTCMonth");
                    self.lengths(p, 3, "setFullYear setUTCFullYear setMinutes setUTCMinutes");
                    self.lengths(p, 4, "setHours setUTCHours");
                }
                "RegExp" => {
                    self.lengths(c,1,"escape");
                    self.lengths(p, 1, "exec test @@match @@search @@matchAll");
                    self.lengths(p, 2, "compile @@replace @@split");
                }
                "Map" | "Set" | "WeakMap" | "WeakSet" => {
                    self.lengths(c, 2, "groupBy");
                    self.lengths(p,1,"get has delete add forEach union intersection difference symmetricDifference isSubsetOf isSupersetOf isDisjointFrom");
                    self.lengths(p, 2, "set getOrInsert getOrInsertComputed");
                }
                "WeakRef" => {
                    self.lengths(p, 0, "deref");
                }
                "FinalizationRegistry" => {
                    self.lengths(p, 2, "register");
                    self.lengths(p, 1, "unregister");
                }
                "Iterator" => {
                    self.lengths(c,1,"from zip zipKeyed");
                    self.lengths(p,1,"chunks drop every filter find flatMap forEach includes join map reduce some take windows");
                }
                "Promise" => {
                    self.lengths(c, 1, "resolve reject all allKeyed allSettled allSettledKeyed race any try");
                    self.lengths(p, 1, "catch finally");
                    self.lengths(p, 2, "then");
                }
                "SharedArrayBuffer" => {
                    self.lengths(p, 1, "grow");
                    self.lengths(p, 2, "slice");
                }
                "ArrayBuffer" => {
                    self.lengths(c, 1, "isView");
                    self.lengths(p, 1, "resize");
                    self.lengths(p, 2, "slice");
                }
                "DataView" => {
                    self.lengths(p,1,"getUint8 getInt8 getUint16 getInt16 getUint32 getInt32 getFloat32 getFloat64 getFloat16 getBigInt64 getBigUint64");
                    self.lengths(p,2,"setUint8 setInt8 setUint16 setInt16 setUint32 setInt32 setFloat32 setFloat64 setFloat16 setBigInt64 setBigUint64");
                }
                "JSON" => {
                    self.lengths(c, 1, "isRawJSON rawJSON");
                    self.lengths(c, 2, "parse");
                    self.lengths(c, 3, "stringify");
                }
                "Reflect" => {
                    self.lengths(
                        c,
                        1,
                        "getPrototypeOf isExtensible ownKeys preventExtensions",
                    );
                    self.lengths(
                        c,
                        2,
                        "construct deleteProperty get getOwnPropertyDescriptor has setPrototypeOf",
                    );
                    self.lengths(c, 3, "apply defineProperty set");
                }
                "Math" => {
                    self.constants(c, "E LN10 LN2 LOG10E LOG2E PI SQRT1_2 SQRT2");
                    self.lengths(c,1,"abs acos acosh asin asinh atan atanh cbrt ceil clz32 cos cosh exp expm1 f16round floor fround log log1p log2 log10 round sign sin sinh sqrt sumPrecise tan tanh trunc");
                    self.lengths(c, 2, "atan2 hypot imul max min pow");
                    let functions: Vec<_> = self.heap[c.0]
                        .props
                        .values()
                        .filter_map(|v| {
                            if let JsVal::Object(id) = v.value {
                                Some(id)
                            } else {
                                None
                            }
                        })
                        .collect();
                    for id in functions {
                        self.heap[id.0].constructible = false;
                    }
                }
                _ => {}
            }
        }
        if let Some(base)=self.builtin_object(self.typed_array_proto,"constructor"){
            self.standard_attributes(base);
            self.constants(base,"prototype");
            self.lengths(base,1,"from");
        }
        self.standard_attributes(self.typed_array_proto);
        self.collection_lengths(self.typed_array_proto);
        for name in [
            "Int8Array",
            "Int16Array",
            "Int32Array",
            "Uint8Array",
            "Uint8ClampedArray",
            "Uint16Array",
            "Uint32Array",
            "Float32Array",
            "Float64Array",
            "Float16Array",
            "BigInt64Array",
            "BigUint64Array",
        ] {
            let Some((c, Some(p))) = setup(name, self) else {
                continue;
            };
            self.heap[c.0].native_length = 3;
            self.constants(p, "BYTES_PER_ELEMENT");
            self.constants(c, "BYTES_PER_ELEMENT");
            self.lengths(c, 1, "from");
        }
    }
    fn collection_lengths(&mut self, p: ObjId) {
        self.lengths(p,1,"at concat every fill filter find findIndex findLast findLastIndex flatMap forEach includes indexOf join lastIndexOf map push reduce reduceRight set some sort toSorted unshift");
        self.lengths(p, 2, "copyWithin slice splice subarray toSpliced with");
    }
}
