//! IDB keys use a heterogeneous total order. In particular, compare text by
//! UTF-16 code units and binary keys by bytes within the view, not the whole
//! backing buffer. Neither the JS objects nor pointers into them are retained.
use super::*;
use ferrum_platform::ipc::{self, Decoder, Encoder, Wire};
use std::{cmp::Ordering, collections::HashSet, rc::Rc};

const MAX_NESTING: usize = 64;
const MAX_ITEMS: usize = 65_536;
const MAX_KEY: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Number(f64);
impl Eq for Number {}
impl PartialOrd for Number {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Number {
    fn cmp(&self, o: &Self) -> Ordering {
        self.0.total_cmp(&o.0)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub(crate) enum Key {
    Number(Number),
    Date(Number),
    Text(Rc<[u16]>),
    Binary(Rc<[u8]>),
    Array(Rc<[Key]>),
}
impl Key {
    pub(crate) fn number(n: f64) -> Option<Self> {
        if n.is_nan() {
            None
        } else {
            Some(Self::Number(Number(if n == 0. { 0. } else { n })))
        }
    }
    pub(crate) fn date(n: f64) -> Option<Self> {
        if n.abs() <= 8.64e15 && n.fract() == 0. {
            Some(Self::Date(Number(if n == 0. { 0. } else { n })))
        } else {
            None
        }
    }
    pub(crate) fn text(units: impl IntoIterator<Item = u16>) -> Self {
        Self::Text(units.into_iter().collect::<Vec<_>>().into())
    }
    pub(crate) fn numeric(&self) -> Option<f64> {
        if let Self::Number(n) = self {
            Some(n.0)
        } else {
            None
        }
    }
    pub(crate) fn size(&self) -> usize {
        match self {
            Self::Number(_) | Self::Date(_) => 9,
            Self::Text(s) => 5 + 2 * s.len(),
            Self::Binary(b) => 5 + b.len(),
            Self::Array(a) => 5 + a.iter().map(Self::size).sum::<usize>(),
        }
    }
    pub(super) fn js(&self, rt: &mut JsRuntime) -> JsVal {
        match self {
            Self::Number(v) => JsVal::Number(v.0),
            Self::Date(v) => JsVal::Object(
                rt.alloc_obj(crate::events::prototype(rt, "Date"), ObjectKind::Date(v.0)),
            ),
            Self::Text(s) => JsVal::Str(JsString::from_units(s)),
            Self::Binary(b) => crate::blob::buffer(rt, b.to_vec()),
            Self::Array(items) => {
                let list = items.iter().map(|k| k.js(rt)).collect();
                JsVal::Object(rt.alloc_array(list))
            }
        }
    }
    fn read_part(input: &mut Decoder<'_>, depth: usize, budget: &mut usize) -> ipc::Result<Self> {
        if depth > MAX_NESTING || *budget == 0 {
            return Err(ipc::invalid());
        }
        *budget -= 1;
        match input.read::<u8>()? {
            1 => Self::number(input.read()?).ok_or_else(ipc::invalid),
            2 => Self::date(input.read()?).ok_or_else(ipc::invalid),
            3 => {
                let bytes = input.blob(MAX_KEY)?;
                if bytes.len() % 2 != 0 {
                    return Err(ipc::invalid());
                }
                Ok(Self::text(
                    bytes
                        .chunks_exact(2)
                        .map(|b| u16::from_le_bytes([b[0], b[1]])),
                ))
            }
            4 => Ok(Self::Binary(input.blob(MAX_KEY)?.into())),
            5 => {
                let n = input.read::<u32>()? as usize;
                if n > *budget {
                    return Err(ipc::invalid());
                }
                let mut list = Vec::new();
                for _ in 0..n {
                    list.push(Self::read_part(input, depth + 1, budget)?);
                }
                Ok(Self::Array(list.into()))
            }
            _ => Err(ipc::invalid()),
        }
    }
}
impl Wire for Key {
    fn write(&self, out: &mut Encoder) -> ipc::Result<()> {
        match self {
            Self::Number(n) => {
                1u8.write(out)?;
                n.0.write(out)
            }
            Self::Date(n) => {
                2u8.write(out)?;
                n.0.write(out)
            }
            Self::Text(text) => {
                3u8.write(out)?;
                ((text.len() * 2) as u32).write(out)?;
                for u in text.iter() {
                    u.write(out)?
                }
                Ok(())
            }
            Self::Binary(b) => {
                4u8.write(out)?;
                out.blob(b)
            }
            Self::Array(items) => {
                5u8.write(out)?;
                (items.len() as u32).write(out)?;
                for key in items.iter() {
                    key.write(out)?
                }
                Ok(())
            }
        }
    }
    fn read(input: &mut Decoder<'_>) -> ipc::Result<Self> {
        let mut budget = MAX_ITEMS;
        let k = Self::read_part(input, 0, &mut budget)?;
        if k.size() > MAX_KEY {
            return Err(ipc::invalid());
        }
        Ok(k)
    }
}
struct Conversion {
    seen: HashSet<ObjId>,
    items: usize,
    left: usize,
}
impl Conversion {
    fn consume(&mut self, rt: &mut JsRuntime, size: usize) -> Result<(), JsVal> {
        self.left = self
            .left
            .checked_sub(size)
            .ok_or_else(|| error(rt, "DataError"))?;
        Ok(())
    }
    fn parse(&mut self, rt: &mut JsRuntime, value: &JsVal, depth: usize) -> Result<Key, JsVal> {
        if depth > MAX_NESTING || self.items == 0 || ferrum_platform::stack_is_low() {
            return Err(error(rt, "DataError"));
        }
        self.items -= 1;
        self.consume(rt, 5)?;
        match value {
            JsVal::Number(v) => Key::number(*v),
            JsVal::Str(s) => {
                self.consume(rt, 2 * s.utf16_len())?;
                Some(Key::text(s.units()))
            }
            JsVal::Object(o) => match &rt.heap[o.0].kind {
                ObjectKind::Date(t) => Key::date(*t),
                ObjectKind::ArrayBuffer(b) if !b.is_shared() && !rt.buffer_limits(b).detached => {
                    if b.len() > self.left {
                        return Err(error(rt, "DataError"));
                    }
                    self.left -= b.len();
                    Some(Key::Binary((&b.borrow()[..]).into()))
                }
                ObjectKind::TypedArray { view, .. } | ObjectKind::DataView { view }
                    if !view.buffer.is_shared() =>
                {
                    let Some(mut n) = rt.view_bytes(view) else {
                        return Err(error(rt, "DataError"));
                    };
                    if let ObjectKind::TypedArray { kind, .. } = rt.heap[o.0].kind {
                        n -= n % kind.bytes_per_element();
                    }
                    if n > self.left {
                        return Err(error(rt, "DataError"));
                    }
                    self.left -= n;
                    Some(Key::Binary(
                        (&view.buffer.borrow()[view.byte_offset..view.byte_offset + n]).into(),
                    ))
                }
                ObjectKind::Array(a) => {
                    let len = a.len().max(rt.heap[o.0].sparse_len() as usize);
                    if len > self.items || !self.seen.insert(*o) {
                        return Err(error(rt, "DataError"));
                    }
                    let mut keys = Vec::with_capacity(len);
                    for i in 0..len {
                        let k = i.to_string();
                        if rt.own_slot(*o, &k).is_none() {
                            return Err(error(rt, "DataError"));
                        }
                        let v = rt.get_prop(value, &k)?;
                        keys.push(self.parse(rt, &v, depth + 1)?);
                    }
                    Some(Key::Array(keys.into()))
                }
                _ => None,
            },
            _ => None,
        }
        .ok_or_else(|| error(rt, "DataError"))
    }
}
pub(super) fn convert(rt: &mut JsRuntime, v: &JsVal) -> Result<Key, JsVal> {
    let key = Conversion {
        seen: HashSet::new(),
        items: MAX_ITEMS,
        left: MAX_KEY,
    }
    .parse(rt, v, 0)?;
    if key.size() > MAX_KEY {
        return Err(error(rt, "DataError"));
    }
    Ok(key)
}

#[derive(Clone, Default, Debug)]
pub(super) struct Range {
    pub lower: Option<Key>,
    pub upper: Option<Key>,
    pub lower_open: bool,
    pub upper_open: bool,
}
impl Range {
    pub fn contains(&self, k: &Key) -> bool {
        self.lower
            .as_ref()
            .is_none_or(|l| k > l || k == l && !self.lower_open)
            && self
                .upper
                .as_ref()
                .is_none_or(|u| k < u || k == u && !self.upper_open)
    }
    pub fn only(key: Key) -> Self {
        Self {
            lower: Some(key.clone()),
            upper: Some(key),
            ..Self::default()
        }
    }
    pub fn query(rt: &mut JsRuntime, v: &JsVal, required: bool) -> Result<Self, JsVal> {
        if !required && v.is_nullish() {
            return Ok(Self::default());
        }
        if let JsVal::Object(o) = v
            && let Some(range) = rt.indexed.ranges.get(o)
        {
            return Ok(range.clone());
        }
        Ok(Self::only(convert(rt, v)?))
    }
    fn create(self, rt: &mut JsRuntime) -> ResultVal {
        if let (Some(l), Some(u)) = (&self.lower, &self.upper)
            && (l > u || l == u && (self.lower_open || self.upper_open))
        {
            return Err(error(rt, "DataError"));
        }
        let id = instance(rt, "IDBKeyRange");
        rt.indexed.ranges.insert(id, self);
        Ok(JsVal::Object(id))
    }
}
pub(super) fn cmp(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    if rt.indexed.buckets.factory(rt, &this).is_none() {
        return Err(illegal(rt));
    }
    required(rt, args, 2)?;
    let a = convert(rt, &args[0])?;
    let b = convert(rt, &args[1])?;
    Ok(JsVal::Number(match a.cmp(&b) {
        Ordering::Less => -1.,
        Ordering::Equal => 0.,
        Ordering::Greater => 1.,
    }))
}
fn get(rt: &mut JsRuntime, this: JsVal, field: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(range) = rt.indexed.ranges.get(&id) else {
        return Err(illegal(rt));
    };
    let key = match field {
        "lower" => range.lower.clone(),
        "upper" => range.upper.clone(),
        "lowerOpen" => return Ok(JsVal::Bool(range.lower_open)),
        _ => return Ok(JsVal::Bool(range.upper_open)),
    };
    Ok(key.map_or(JsVal::Undefined, |k| k.js(rt)))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (ctor, p) = interface(rt, "IDBKeyRange", false);
    getters!(rt, p, get, "lower", "upper", "lowerOpen", "upperOpen");
    rt.set_native_method(ctor, "only", |rt, _, a| {
        required(rt, a, 1)?;
        Range::only(convert(rt, &a[0])?).create(rt)
    });
    rt.set_native_method(ctor, "bound", |rt, _, a| {
        required(rt, a, 2)?;
        Range {
            lower: Some(convert(rt, &a[0])?),
            upper: Some(convert(rt, &a[1])?),
            lower_open: arg(a, 2).to_bool(),
            upper_open: arg(a, 3).to_bool(),
        }
        .create(rt)
    });
    rt.set_native_method(ctor, "lowerBound", |rt, _, a| {
        required(rt, a, 1)?;
        Range {
            lower: Some(convert(rt, &a[0])?),
            lower_open: arg(a, 1).to_bool(),
            upper_open: true,
            ..Default::default()
        }
        .create(rt)
    });
    rt.set_native_method(ctor, "upperBound", |rt, _, a| {
        required(rt, a, 1)?;
        Range {
            upper: Some(convert(rt, &a[0])?),
            upper_open: arg(a, 1).to_bool(),
            lower_open: true,
            ..Default::default()
        }
        .create(rt)
    });
    rt.set_native_method(p, "includes", |rt, this, args| {
        let id = receiver(rt, this)?;
        required(rt, args, 1)?;
        let key = convert(rt, &args[0])?;
        let Some(range) = rt.indexed.ranges.get(&id) else {
            return Err(illegal(rt));
        };
        Ok(JsVal::Bool(range.contains(&key)))
    });
}
