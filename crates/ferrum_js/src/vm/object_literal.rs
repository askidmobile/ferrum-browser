//! Fast paths for repeated object shapes and CopyDataProperties.
//! Cache property names only. Each expression runs in its original
//! environment and every result has independent storage and descriptors.
use super::*;

const SITES: usize = 512;
const KEY_BYTES: usize = 1024;

#[derive(Default)]
pub(super) struct Cache {
    sites: Vec<Site>,
}

#[derive(Default)]
enum Site {
    #[default]
    Empty,
    Seen(usize),
    Ready(usize, Option<Rc<Layout>>),
}

struct Layout {
    keys: Box<[JsString]>,
    shape: u32,
}

#[inline]
fn data_key(prop: &PropDef) -> Option<&str> {
    match prop {
        PropDef::KeyVal {
            key: PropKey::Static(name),
            val,
            kind: MethodKind::Method,
        } if !matches!(val, JsExpr::Function(f) if f.is_method) => Some(name),
        _ => None,
    }
}

impl Layout {
    fn build(rt: &mut JsRuntime, props: &[PropDef]) -> Option<Self> {
        let mut remaining = KEY_BYTES;
        let mut keys = Vec::<JsString>::with_capacity(props.len());
        for prop in props {
            let key = data_key(prop)?;
            remaining = remaining.checked_sub(key.len())?;
            if key.starts_with("@@")
                || key.starts_with('\0')
                || keys.iter().any(|prior| prior.as_ref() == key)
            {
                return None;
            }
            keys.push(JsString::from(key));
        }
        let shape = keys
            .iter()
            .fold(1, |shape, key| rt.transition_shape(shape, key));
        Some(Self {
            keys: keys.into_boxed_slice(),
            shape,
        })
    }

    // The address is only a hint. A short-lived eval can give the same
    // allocation to a new AST with unrelated names or computed keys.
    fn matches(&self, props: &[PropDef]) -> bool {
        self.keys.len() == props.len()
            && self
                .keys
                .iter()
                .zip(props)
                .all(|(key, prop)| data_key(prop) == Some(key.as_ref()))
    }
}

impl JsRuntime {
    fn literal_layout(&mut self, props: &[PropDef]) -> Option<Rc<Layout>> {
        if !(2..=SMALL_OBJECT_LIMIT).contains(&props.len()) || data_key(&props[0]).is_none() {
            return None;
        }
        let addr = props.as_ptr() as usize;
        let hash = (addr as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let index = ((hash >> 32) as usize) & (SITES - 1);
        if self.literal_cache.sites.is_empty() {
            self.literal_cache.sites.resize_with(SITES, Site::default);
        }
        match &self.literal_cache.sites[index] {
            Site::Ready(id, plan) if *id == addr => {
                let plan = plan.as_ref()?;
                if plan.matches(props) {
                    return Some(Rc::clone(plan));
                }
            }
            Site::Seen(id) if *id == addr => {
                let plan = Layout::build(self, props).map(Rc::new);
                self.literal_cache.sites[index] = Site::Ready(addr, plan.clone());
                return plan;
            }
            _ => {}
        }
        // Avoid allocating a plan for one-off literals in large scripts.
        self.literal_cache.sites[index] = Site::Seen(addr);
        None
    }

    #[inline]
    fn literal_field(
        &mut self,
        expr: &JsExpr,
        key: &str,
        env: EnvId,
        this: &JsVal,
    ) -> Result<JsVal, JsVal> {
        // Read constant values directly from the current expression. They
        // still cost the same evaluation step as in the main interpreter.
        let value = match expr {
            JsExpr::Number(n) => JsVal::Number(*n),
            JsExpr::Bool(b) => JsVal::Bool(*b),
            JsExpr::Null => JsVal::Null,
            JsExpr::Undefined => JsVal::Undefined,
            JsExpr::Str(s) => JsVal::Str(s.clone()),
            _ => return self.named_init(expr, key, env, this),
        };
        self.check_budget()?;
        Ok(value)
    }

    pub(super) fn fill_static_literal(
        &mut self,
        target: ObjId,
        props: &[PropDef],
        env: EnvId,
        this: &JsVal,
    ) -> Result<bool, JsVal> {
        let Some(plan) = self.literal_layout(props) else {
            return Ok(false);
        };
        for (prop, key) in props.iter().zip(plan.keys.iter()) {
            let PropDef::KeyVal { val, .. } = prop else {
                unreachable!()
            };
            let value = self.literal_field(val, key, env, this)?;
            self.heap[target.0].put_unique_key_shaped(key.clone(), value, 0);
        }
        self.heap[target.0].props.set_shape(plan.shape);
        Ok(true)
    }

    // Ordinary data properties cannot invoke JS. In this case the source
    // is stable for the whole copy; even frozen descriptors become fresh
    // writable data properties on the result. An empty target can also
    // reuse the source shape if every key is copied.
    fn copy_plain_data(
        &mut self,
        target: ObjId,
        source: ObjId,
        excluded: Option<&dyn Fn(&str) -> bool>,
    ) -> bool {
        if source == target || !self.ordinary_properties(source) {
            return false;
        }
        let from = &self.heap[source.0];
        if !from.props.is_small()
            || from
                .props
                .iter()
                .enumerate()
                .any(|(i, (_, slot))| slot.accessor || slot.order != i as u64)
        {
            return false;
        }
        let count = from.props.len();
        let [dest, from] = self.heap.get_disjoint_mut([target.0, source.0]).unwrap();
        if dest.props.is_empty() {
            dest.props.reserve_small(count);
            let mut shape = if dest.shape_id() == 1 {
                from.shape_id()
            } else {
                0
            };
            for (key, slot) in &from.props {
                if !slot.enumerable || excluded.is_some_and(|f| f(key)) {
                    shape = 0;
                } else {
                    dest.put_unique_key_shaped(key.clone(), slot.value.clone(), 0);
                }
            }
            dest.props.set_shape(shape);
            return true;
        }
        for i in 0..count {
            let (key, slot) = self.heap[source.0].props.small_at(i).unwrap();
            if slot.enumerable && !excluded.is_some_and(|f| f(key)) {
                let (key, value) = (key.clone(), slot.value.clone());
                self.set_prop_raw(target, &key, value);
            }
        }
        true
    }

    pub(super) fn copy_data_properties(
        &mut self,
        target: ObjId,
        source: &JsVal,
        excluded: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<(), JsVal> {
        if let JsVal::Object(id) = source
            && self.copy_plain_data(target, *id, excluded)
        {
            return Ok(());
        }
        // Snapshot the keys, then check each descriptor immediately before
        // reading it. An earlier getter can delete or reveal a later key.
        for key in self.checked_keys(source, false, true)? {
            if excluded.is_some_and(|f| f(&key)) {
                continue;
            }
            if let JsVal::Object(id) = source {
                if !self.checked_slot(*id, &key)?.is_some_and(|s| s.enumerable) {
                    continue;
                }
            } else if key == "length" {
                continue;
            }
            let value = self.get_prop(source, &key)?;
            self.set_prop_raw(target, &key, value);
        }
        Ok(())
    }
}
