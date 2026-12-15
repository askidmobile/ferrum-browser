//! Mapped and unmapped arguments objects (ECMA-262 10.4.4).
//! For simple non-strict parameter lists, keep a reference to the environment
//! instead of copying values back on return. It can outlive the call and can
//! be observed by a closure while the function is suspended.
use super::*;

const THROWER: &str = "%ThrowTypeError%";
const VALUES: &str = "%Array.prototype.values%";

fn restricted(rt: &mut JsRuntime, id: ObjId, key: &str, configurable: bool) {
    let throw = rt.dom_interfaces[THROWER];
    let mut slot = PropSlot::data(JsVal::Undefined);
    slot.accessor = true;
    slot.enumerable = false;
    slot.writable = false;
    slot.configurable = configurable;
    slot.set_getter(Some(throw));
    slot.set_setter(Some(throw));
    rt.heap[id.0].put(key, slot);
}
pub(super) fn install(rt: &mut JsRuntime) {
    let f = rt.alloc_native_fn("", |rt, _, _| {
        Err(rt.throw_str("TypeError: restricted function property"))
    });
    rt.heap[f.0].constructible = false;
    for key in ["length", "name"] {
        if let Some(mut slot) = rt.function_descriptor(f, key) {
            slot.configurable = false;
            slot.writable = false;
            rt.heap[f.0].put(key, slot);
        }
    }
    rt.heap[f.0].extensible = false;
    rt.dom_interfaces.insert(THROWER.into(), f);
    if let JsVal::Object(id) = rt.heap[rt.array_proto.0].props["values"].value {
        rt.dom_interfaces.insert(VALUES.into(), id);
    }
    for key in ["caller", "arguments"] {
        restricted(rt, rt.function_proto, key, true);
    }
}

impl JsRuntime {
    // We don't expose the legacy call stack extension. Ordinary non-strict
    // functions may test for it without gaining access to caller frames.
    pub(super) fn no_legacy_caller(&self, receiver: &JsVal, getter: ObjId) -> bool {
        matches!(receiver,JsVal::Object(id)
            if self.heap[id.0].constructible
            && matches!(&self.heap[id.0].kind,ObjectKind::Function(JsFunction::User{ast,..}) if !ast.strict)
            && self.dom_interfaces.get(THROWER)==Some(&getter))
    }
    pub(super) fn arguments_object(
        &mut self,
        function: ObjId,
        ast: &FunctionAst,
        env: EnvId,
        args: &[JsVal],
    ) -> ObjId {
        let mapped = !ast.strict
            && ast.params.iter().all(|param| {
                !param.is_rest
                    && param.default.is_none()
                    && matches!(param.pattern, BindingPattern::Ident(_))
            });
        let mut names = Vec::new();
        let mut owner = None;
        if mapped && !args.is_empty() && !ast.params.is_empty() {
            names.resize(ast.params.len().min(args.len()), None);
            let mut seen = std::collections::HashSet::new();
            for (i, param) in ast.params.iter().enumerate().rev() {
                let BindingPattern::Ident(name) = &param.pattern else {
                    unreachable!()
                };
                if seen.insert(name) && i < names.len() {
                    names[i] = Some(JsString::from(name.as_str()));
                    owner = Some(env);
                }
            }
            if owner.is_some() {
                self.retain_scope(env);
            }
        }
        let obj = self.alloc_obj(
            Some(self.object_proto),
            ObjectKind::Arguments {
                owner,
                names: names.into_boxed_slice(),
            },
        );
        for (i, value) in args.iter().enumerate() {
            self.heap[obj.0].put(&i.to_string(), PropSlot::data(value.clone()));
        }
        self.set_hidden(obj, "length", JsVal::Number(args.len() as f64));
        self.set_hidden(
            obj,
            "@@iterator",
            JsVal::Object(self.dom_interfaces[VALUES]),
        );
        if mapped {
            self.set_hidden(obj, "callee", JsVal::Object(function));
        } else {
            restricted(self, obj, "callee", false);
        }
        obj
    }
    pub(super) fn mapped_value(&self, id: ObjId, k: &str) -> Option<JsVal> {
        let ObjectKind::Arguments {
            owner: Some(env),
            names,
        } = &self.heap[id.0].kind
        else {
            return None;
        };
        let name = names.get(array::index(k)?)?.as_ref()?;
        Some(self.envs[env.0].bindings.get(name.as_ref())?.val.clone())
    }
    pub(crate) fn update_mapping(
        &mut self,
        id: ObjId,
        k: &str,
        value: Option<&JsVal>,
        detach: bool,
    ) {
        let ObjectKind::Arguments {
            owner: Some(env),
            names,
        } = &mut self.heap[id.0].kind
        else {
            return;
        };
        if let Some(i) = array::index(k)
            && let Some(entry) = names.get_mut(i)
            && let Some(name) = entry.as_ref()
        {
            if let Some(value) = value
                && let Some(binding) = self.envs[env.0].bindings.get_mut(name.as_ref())
            {
                binding.val = value.clone();
            }
            if detach {
                *entry = None;
            }
        }
    }
}
