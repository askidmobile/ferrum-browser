//! Bytecode field and lexical-reference sites. Never keep a live object or
//! an environment ID in code shared between calls, closures and realms.
use super::*;
use std::sync::atomic::AtomicU32;

#[derive(Debug)]
pub(super) struct Outer {
    name: JsString,
    // Depth in the closure chain and index in that environment, plus one.
    hint: AtomicU32,
    // Cached own data property of the realm global object.
    global: GlobalIc,
}

impl Outer {
    pub(super) fn new(name: &str) -> Self {
        Self {
            name: JsString::from(name),
            hint: AtomicU32::new(0),
            global: GlobalIc::new(),
        }
    }

    pub(super) fn load(&self, rt: &mut JsRuntime, start: EnvId) -> Result<JsVal, JsVal> {
        let key = &*self.name;
        if rt.envs[start.0].with_active {
            return rt.lookup_ident(start, key);
        }
        let hint = self.hint.load(Ordering::Relaxed);
        let mut current = Some(start);
        let mut depth = 0u32;
        while let Some(id) = current {
            let scope = &rt.envs[id.0];
            if scope.with_object {
                break;
            }
            // Validate each nearer scope. Direct eval in the owner can add
            // a shadow between invocations of the very same closure.
            if hint != 0
                && depth == hint >> 16
                && let Some((k, entry)) = scope
                    .bindings
                    .small_at((hint as u16).wrapping_sub(1) as usize)
                && k.as_ref() == key
                && !entry.uninitialized
            {
                return Ok(entry.val.clone());
            }
            if let Some((slot, entry)) = scope.bindings.get_with_index(key) {
                if entry.uninitialized {
                    break;
                }
                if depth < u16::MAX as u32
                    && let Some(slot) = slot.filter(|i| *i < u16::MAX as usize)
                {
                    self.hint
                        .store((depth << 16) | (slot as u32 + 1), Ordering::Relaxed);
                }
                return Ok(entry.val.clone());
            }
            if rt.modules.alias(id, key) {
                break;
            }
            current = scope.parent;
            depth += 1;
        }
        if current.is_some() {
            // A `with` object, module alias or TDZ hit interrupted the walk;
            // the general lookup owns those semantics.
            return rt.lookup_ident(start, key);
        }
        if let Some(value) = rt.global_ic_get(&self.global, key) {
            return Ok(value);
        }
        let result = rt.lookup_ident_missed_env(key, false);
        if result.is_ok() {
            rt.global_ic_store(&self.global, key);
        }
        result
    }
}

#[derive(Debug)]
pub(super) struct Field {
    pub(super) key: JsString,
    first: MemberIc,
    second: MemberIc,
}

impl Field {
    pub(super) fn new(key: &str) -> Box<Self> {
        Box::new(Self {
            key: JsString::from(key),
            first: MemberIc::new(),
            second: MemberIc::new(),
        })
    }

    // Two stable shapes can alternate without evicting each other. The
    // normal property helpers still verify the key and current descriptor.
    #[inline]
    fn cache(&self, shape: u32) -> (&MemberIc, u64) {
        let hint = self.first.load();
        if shape != 0 && hint != 0 && (hint >> 32) as u32 != shape {
            (&self.second, self.second.load())
        } else {
            (&self.first, hint)
        }
    }

    #[inline]
    pub(super) fn get(&self, rt: &mut JsRuntime, obj: &JsVal) -> Result<JsVal, JsVal> {
        // Keep the common own-data read outside the full primitive, DOM and
        // prototype dispatcher. A slot hint never substitutes for checking
        // the current key and descriptor, even for the same numeric shape.
        if let JsVal::Object(id) = obj
            && rt.ordinary_properties(*id)
        {
            let object = &rt.heap[id.0];
            let (cache, hint) = self.cache(object.shape_id());
            if (hint >> 16) as u16 == rt.runtime_id
                && let Some((name, slot)) = object.props.small_at(hint as u16 as usize)
                && **name == *self.key
                && !slot.accessor
            {
                return Ok(slot.value.clone());
            }
            return rt.get_member_ic(obj, &self.key, cache);
        }
        rt.get_member_ic(obj, &self.key, &self.first)
    }

    pub(super) fn put(
        &self,
        rt: &mut JsRuntime,
        obj: &JsVal,
        v: JsVal,
        strict: bool,
    ) -> Result<(), JsVal> {
        let cache = match obj {
            JsVal::Object(id) if rt.ordinary_properties(*id) => {
                self.cache(rt.heap[id.0].shape_id()).0
            }
            _ => &self.first,
        };
        rt.set_member_ic(obj, &self.key, v, strict, cache)
    }
}

#[derive(Debug)]
pub(super) struct Returned {
    functions: Box<[Arc<FunctionAst>]>,
    cells: Box<[(JsString, u8)]>,
    tuple: bool,
}

impl Returned {
    pub(super) fn storage_bytes(&self) -> usize {
        std::mem::size_of_val(self)
            + std::mem::size_of_val(&*self.functions)
            + std::mem::size_of_val(&*self.cells)
    }

    // A terminal return is the point at which an activation cannot make
    // another access. Only this case can transfer slots to shared cells
    // without requiring a write barrier for live frame locals.
    pub(super) fn plan(expr: &JsExpr, names: &[(&str, u8)]) -> Option<Box<Self>> {
        let mut defs = Vec::new();
        let tuple = match expr {
            JsExpr::Function(ast) => {
                defs.push(ast.clone());
                false
            }
            JsExpr::Array(items) if !items.is_empty() && items.len() <= 8 => {
                for item in items {
                    let ArrayElem::Single(JsExpr::Function(ast)) = item else {
                        return None;
                    };
                    defs.push(ast.clone());
                }
                true
            }
            _ => return None,
        };
        let mut cells = Vec::<(JsString, u8)>::new();
        for ast in &defs {
            let src = ast.source.as_ref()?;
            if ast.name.is_some()
                || ast.is_method
                || src.needs_target
                || src.needs_arguments
                || src.may_eval
                || src.as_str().contains("super")
                || src.as_str().contains('#')
            {
                return None;
            }
            // The complete source includes nested arrows and template
            // substitutions. Without escapes or eval this conservative token
            // superset can only retain extra names, never miss a capture.
            let source = src.as_str();
            for &(name, slot) in names.iter().rev() {
                if cells.iter().any(|(n, _)| &**n == name) {
                    continue;
                }
                let used = if name.is_ascii() {
                    source
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
                        .any(|word| word == name)
                } else {
                    source.contains(name)
                };
                if used {
                    cells.push((JsString::from(name), slot));
                }
            }
        }
        Some(Box::new(Self {
            functions: defs.into_boxed_slice(),
            cells: cells.into_boxed_slice(),
            tuple,
        }))
    }

    pub(super) fn create(
        &self,
        rt: &mut JsRuntime,
        parent: EnvId,
        this: &JsVal,
        frame: &[JsVal],
        tdz: u64,
        p: &Program,
    ) -> Result<JsVal, JsVal> {
        if self.tuple {
            rt.check_budget()?;
        }
        let env = if self.cells.is_empty() {
            parent
        } else {
            let env = rt.alloc_env(Some(parent), true);
            let scope = &mut rt.envs[env.0];
            scope.bindings.reserve_small(self.cells.len());
            for (name, slot) in &self.cells {
                let constant = p.constants.iter().any(|(i, _)| i == slot);
                scope.bindings.insert_unique_shaped(
                    name.clone(),
                    EnvEntry {
                        val: frame[*slot as usize].clone(),
                        is_const: constant,
                        lexical: true,
                        uninitialized: tdz & (1u64 << slot) != 0,
                        readonly_silent: false,
                        deletable: false,
                    },
                    0,
                );
            }
            env
        };
        let mut tuple = Vec::new();
        for ast in &self.functions {
            rt.check_budget()?;
            let lex = ast.is_arrow.then(|| this.clone());
            let value = rt.instantiate_user_fn(ast.clone(), env, lex, None);
            if !self.tuple {
                return Ok(value);
            }
            tuple.push(value);
        }
        Ok(JsVal::Object(rt.alloc_array(tuple)))
    }
}
