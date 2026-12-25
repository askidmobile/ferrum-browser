//! ArraySpeciesCreate + CreateDataPropertyOrThrow. The result of a custom
//! constructor can be observable before the operation returns. Invoke its
//! property definitions immediately, in index order, including for proxies.
use super::*;

pub(in crate::vm) fn receiver(rt: &mut JsRuntime, value: JsVal) -> ValueResult {
    if value.is_nullish() {
        return Err(rt.throw_str("TypeError: invalid array receiver"));
    }
    if matches!(value, JsVal::Object(_)) {
        return Ok(value);
    }
    primitives::object(rt, JsVal::Undefined, &[value])
}

pub(in crate::vm) fn get_species(_: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    Ok(this)
}

// The intrinsic getter just returns Array. Verify the two live descriptors
// on every call: callbacks can replace either property between operations.
// Never bypass an own constructor, a proxy or a user-defined accessor.
fn default_species(rt: &JsRuntime, source: &JsVal) -> bool {
    let JsVal::Object(id) = source else {
        return false;
    };
    let o = &rt.heap[id.0];
    if !matches!(o.kind, ObjectKind::Array(_))
        || o.proto() != Some(rt.array_proto)
        || o.props.contains_key("constructor")
    {
        return false;
    }
    let Some(slot) = rt.heap[rt.array_proto.0].props.get("constructor") else {
        return false;
    };
    let JsVal::Object(ctor) = slot.value else {
        return false;
    };
    let c = &rt.heap[ctor.0];
    if slot.accessor
        || !matches!(c.kind, ObjectKind::Function(JsFunction::Native { func, .. })
            if std::ptr::fn_addr_eq(func, super::construct as NativeFn))
    {
        return false;
    }
    let Some(getter) = c
        .props
        .get("@@species")
        .filter(|s| s.accessor)
        .and_then(PropSlot::getter)
    else {
        return false;
    };
    matches!(rt.heap[getter.0].kind, ObjectKind::Function(JsFunction::Native { func, .. })
        if std::ptr::fn_addr_eq(func, get_species as NativeFn))
}

fn construct(rt: &mut JsRuntime, ctor: ObjId, n: usize) -> Result<Option<ObjId>, JsVal> {
    if matches!(
        rt.heap[ctor.0].kind,
        ObjectKind::Function(JsFunction::Native { name: "Array", .. })
    ) {
        return Ok(None);
    }
    let output = rt.construct_object(ctor, &[JsVal::Number(n as f64)])?;
    let JsVal::Object(id) = output else {
        return Err(rt.throw_str("TypeError: invalid species result"));
    };
    Ok(Some(id))
}

pub(super) struct Output {
    custom: Option<ObjId>,
    cursor: usize,
    items: Vec<JsVal>,
    holes: Vec<usize>,
}
impl Output {
    pub fn empty() -> Self {
        Self::initial(None)
    }
    fn initial(custom: Option<ObjId>) -> Self {
        Self {
            custom,
            cursor: 0,
            items: Vec::new(),
            holes: Vec::new(),
        }
    }
    pub fn new(rt: &mut JsRuntime, source: &JsVal, n: usize) -> Result<Self, JsVal> {
        if !default_species(rt, source)
            && rt.array_brand(source)?
            && let Some(c) = rt.species_constructor(source)?
        {
            return Ok(Self::initial(construct(rt, c, n)?));
        }
        Ok(Self::initial(None))
    }
    pub fn local(&self) -> bool {
        self.custom.is_none()
    }
    pub fn add(&mut self, rt: &mut JsRuntime, value: Option<JsVal>) -> Result<(), JsVal> {
        if self.cursor >= MAX_ELEMENTS {
            return Err(rt.throw_str("RangeError: array element limit exceeded"));
        }
        if let Some(id) = self.custom {
            if let Some(value) = value {
                let property = descriptor::Descriptor::data(value, true);
                if !rt.checked_define(id, &self.cursor.to_string(), &property)? {
                    return Err(rt.throw_str("TypeError: cannot create array property"));
                }
            }
        } else if let Some(value) = value {
            self.items.push(value)
        } else {
            self.holes.push(self.cursor);
            self.items.push(JsVal::Undefined)
        }
        self.cursor += 1;
        Ok(())
    }
    pub fn finish(self, rt: &mut JsRuntime, set_length: bool) -> ValueResult {
        if let Some(id) = self.custom {
            if set_length {
                resize(rt, &JsVal::Object(id), self.cursor)?
            }
            Ok(JsVal::Object(id))
        } else {
            Ok(sparse(rt, self.items, self.holes))
        }
    }
    pub fn copy(
        &mut self,
        rt: &mut JsRuntime,
        source: &JsVal,
        start: usize,
        end: usize,
    ) -> Result<(), JsVal> {
        if start >= end {
            return Ok(());
        }
        if self.cursor + (end - start) > 9_007_199_254_740_991 {
            return Err(rt.throw_str("TypeError: index exceeds the safe integer limit"));
        }
        if self.local()
            && let Some(id) = plain_search(rt, source, end)
        {
            let o = &rt.heap[id.0];
            let ObjectKind::Array(a) = &o.kind else {
                unreachable!()
            };
            if self.cursor + end - start > MAX_ELEMENTS {
                return Err(rt.throw_str("RangeError: array element limit exceeded"));
            }
            let holes = o.array_holes();
            let left = holes.partition_point(|&v| v < start);
            let right = holes.partition_point(|&v| v < end);
            self.holes.extend(
                holes[left..right]
                    .iter()
                    .map(|i| self.cursor + (*i - start)),
            );
            self.items.extend((start..end).map(|i| a.get(i).unwrap()));
            self.cursor += end - start;
            return Ok(());
        }
        for i in start..end {
            if i % 128 == 0 {
                rt.check_budget()?
            }
            let value = element(rt, source, i)?;
            self.add(rt, value)?
        }
        Ok(())
    }
}

pub(super) fn concat(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> ValueResult {
    let obj = receiver(rt, t)?;
    let mut output = Output::new(rt, &obj, 0)?;
    for item in std::iter::once(&obj).chain(args) {
        let spread = if matches!(item, JsVal::Object(_)) {
            let explicit = rt.get_prop(item, "@@isConcatSpreadable")?;
            if matches!(explicit, JsVal::Undefined) {
                rt.array_brand(item)?
            } else {
                explicit.to_bool()
            }
        } else {
            false
        };
        if spread {
            let len = to_length(rt, item)?;
            output.copy(rt, item, 0, len)?;
        } else {
            output.add(rt, Some(item.clone()))?
        }
    }
    output.finish(rt, true)
}

pub(in crate::vm) fn of(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> ValueResult {
    if let JsVal::Object(ctor) = t
        && rt.is_constructor(ctor)
        && let Some(id) = construct(rt, ctor, args.len())?
    {
        let mut out = Output::initial(Some(id));
        for value in args {
            out.add(rt, Some(value.clone()))?
        }
        out.finish(rt, true)
    } else {
        Ok(JsVal::Object(rt.alloc_array(args.to_vec())))
    }
}
