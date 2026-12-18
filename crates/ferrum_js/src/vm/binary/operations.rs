//! TypedArray-specific methods. Neither ordinary length properties nor
//! indexed prototype values can substitute for the internal array length.
use super::*;

type ResultVal = Result<JsVal, JsVal>;

pub(super) fn read(_: &JsRuntime, kind: TypedKind, view: &BufferView, i: usize) -> JsVal {
    view.buffer.indexed(kind,view.byte_offset,view.byte_length,i)
}
pub(super) fn put(
    rt: &mut JsRuntime,
    kind: TypedKind,
    view: &BufferView,
    i: usize,
    v: &JsVal,
) -> Result<(), JsVal> {
    rt.require_mutable(&view.buffer)?;
    let bytes = kind.encode(rt, v)?;
    if rt
        .view_bytes(view)
        .is_some_and(|n| i < n / kind.bytes_per_element())
    {
        view.buffer.store(kind,view.byte_offset,i,&bytes);
    }
    Ok(())
}

fn callback(rt: &mut JsRuntime, args: &[JsVal]) -> Result<ObjId, JsVal> {
    match args.first() {
        Some(&JsVal::Object(f)) if rt.is_callable(f) => Ok(f),
        _ => Err(rt.throw_str("TypeError: expected a callback")),
    }
}
fn species(rt: &mut JsRuntime, this: &JsVal, kind: TypedKind, args: &[JsVal]) -> ResultVal {
    let result = if let Some(ctor) = rt.species_constructor(this)? {
        rt.construct_object(ctor, args)?
    } else {
        construct_ta(rt, kind, args)?
    };
    let (result_kind, dest, _, len) = typed(rt, &result)?;
    if args.len()==1 {rt.require_mutable(&dest)?;}
    if kind.is_big() != result_kind.is_big() {
        return Err(rt.throw_str("TypeError: species has a different content type"));
    }
    if let [JsVal::Number(count)] = args
        && len < *count as usize
    {
        return Err(rt.throw_str("TypeError: species result too short"));
    }
    Ok(result)
}

fn subarray(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (kind, view) = descriptor(rt, &this)?;
    let len = rt.view_bytes(&view).unwrap_or(0) / kind.bytes_per_element();
    let r = bounds(rt, args, len)?;
    let offset = view.byte_offset + r.start * kind.bytes_per_element();
    let buffer = rt.alloc_obj(None, ObjectKind::ArrayBuffer(view.buffer.clone()));
    let track = view.byte_length.is_none() && matches!(args.get(1), None | Some(JsVal::Undefined));
    let a = [
        JsVal::Object(buffer),
        JsVal::Number(offset as f64),
        JsVal::Number(r.len() as f64),
    ];
    species(rt, &this, kind, &a[..if track { 2 } else { 3 }])
}
fn slice(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (kind, b, off, len) = typed(rt, &this)?;
    let range = bounds(rt, args, len)?;
    let result = species(rt, &this, kind, &[JsVal::Number(range.len() as f64)])?;
    if range.is_empty() {
        return Ok(result);
    }
    let available = typed(rt, &this)?.3;
    let count = range.end.min(available).saturating_sub(range.start);
    if count == 0 {
        return Ok(result);
    }
    let width = kind.bytes_per_element();
    let start = off + width * range.start;
    let (dst_type, dst, base, _) = typed(rt, &result)?;
    if kind == dst_type || kind.is_big() {
        if dst.aliases(&b) {
            // The species constructor can return a view of the same store.
            // Unlike set(), slice() copies overlapping bytes forwards.
            if b.is_shared(){
                for i in 0..count*width {
                    let mut value=[0];
                    b.read(start+i,&mut value);
                    b.write(base+i,&value);
                }
            }else{
                let mut raw=b.local_mut();
                for i in 0..count*width {raw[base+i]=raw[start+i];}
            }
        } else if b.is_shared(){
            dst.write(base,&b.copy(start..start+count*width));
        } else {
            dst.write(base,&b.borrow()[start..start+count*width]);
        }
    } else if !dst.aliases(&b) && !b.is_shared() && !dst.is_shared() {
        let src_bytes = b.borrow();
        let src_slice = &src_bytes[start..start + count * width];
        let dst_end = base + count * dst_type.bytes_per_element();
        dst.edit(base..dst_end, |out| {
            convert_number_elements(kind, src_slice, dst_type, out);
        });
    } else {
        for i in 0..count {
            let mut source=[0;8];
            b.read(start+i*width,&mut source[..width]);
            let n=kind.read_elem(&source,0,0);
            let mut raw=[0;8];
            dst_type.write_elem(&mut raw,0,0,n);
            dst.store(dst_type,base,i,&raw);
        }
    }
    Ok(result)
}

fn set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (kind, view) = descriptor(rt, &this)?;
    rt.require_mutable(&view.buffer)?;
    let offset = rt
        .number_checked(args.get(1).unwrap_or(&JsVal::Undefined))?
        .trunc();
    if offset < 0. {
        return Err(rt.throw_str("RangeError: negative typed array offset"));
    }
    let at = offset as usize;
    let len = typed(rt, &this)?.3;
    let src = args.first().unwrap_or(&JsVal::Undefined);
    if let JsVal::Object(id) = src
        && matches!(rt.heap[id.0].kind, ObjectKind::TypedArray { .. })
    {
        typed(rt, src)?;
        if at > len {
            return Err(rt.throw_str("RangeError: typed array offset out of bounds"));
        }
        copy_elements(
            rt,
            kind,
            &view.buffer,
            view.byte_offset + at * kind.bytes_per_element(),
            src,
            len - at,
        )?;
    } else {
        let n = rt.get_prop(src, "length")?;
        let count = rt.number_checked(&n)?.trunc().max(0.) as usize;
        if at > len || count > len - at {
            return Err(rt.throw_str("RangeError: source exceeds destination"));
        }
        for i in 0..count {
            rt.check_budget()?;
            let v = rt.get_prop(src, &i.to_string())?;
            put(rt, kind, &view, at + i, &v)?;
        }
    }
    Ok(JsVal::Undefined)
}

fn fill(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (kind, b, off, len) = typed(rt, &this)?;
    rt.require_mutable(&b)?;
    let val = kind.encode(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    let r = bounds(rt, args.get(1..).unwrap_or_default(), len)?;
    let end = r.end.min(typed(rt, &this)?.3);
    if r.start < end {
        let width=kind.bytes_per_element();
        b.edit(off+r.start*width..off+end*width,|data|{
            if width==1 { data.fill(val[0]); }
            else{for chunk in data.chunks_exact_mut(width){chunk.copy_from_slice(&val[..width]);}}
        });
    }
    Ok(this)
}

fn copy_within(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    let (kind, b, off, len) = typed(rt, &t)?;
    rt.require_mutable(&b)?;
    let to = relative(rt, a.first(), len, 0)?;
    let r = bounds(rt, a.get(1..).unwrap_or_default(), len)?;
    let count = r.len().min(len - to);
    if count != 0 {
        let current = typed(rt, &t)?.3;
        let available = count.min(current.saturating_sub(to.max(r.start)));
        if available != 0 {
            let size = kind.bytes_per_element();
            let start = off + r.start * size;
            b.copy_within(start..start + available * size, off + to * size);
        }
    }
    Ok(t)
}

fn mapped(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], filter: bool) -> ResultVal {
    let (kind, view) = descriptor(rt, &t)?;
    let len = typed(rt, &t)?.3;
    let cb = callback(rt, args)?;
    let context = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    if !filter {
        let result = species(rt, &t, kind, &[JsVal::Number(len as f64)])?;
        let (dst_kind, dst) = descriptor(rt, &result)?;
        for i in 0..len {
            rt.check_budget()?;
            let value = read(rt, kind, &view, i);
            let v = rt.call_function(
                cb,
                context.clone(),
                &[value, JsVal::Number(i as f64), t.clone()],
            )?;
            put(rt, dst_kind, &dst, i, &v)?;
        }
        return Ok(result);
    }
    let mut kept = Vec::new();
    for i in 0..len {
        rt.check_budget()?;
        let value = read(rt, kind, &view, i);
        if rt
            .call_function(
                cb,
                context.clone(),
                &[value.clone(), JsVal::Number(i as f64), t.clone()],
            )?
            .to_bool()
        {
            if kept.len() >= 2_000_000 {
                return Err(rt.throw_str("RangeError: filter result limit"));
            }
            kept.push(value);
        }
    }
    let result = species(rt, &t, kind, &[JsVal::Number(kept.len() as f64)])?;
    let (dst_kind, dst) = descriptor(rt, &result)?;
    for (i, v) in kept.iter().enumerate() {
        put(rt, dst_kind, &dst, i, v)?;
    }
    Ok(result)
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    ForEach,
    Any,
    Every,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
    Reduce,
    ReduceRight,
}

fn visit(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], op: Op) -> ResultVal {
    use Op::*;
    let (kind, view) = descriptor(rt, &this)?;
    let len = typed(rt, &this)?.3;
    let f = callback(rt, args)?;
    let backward = matches!(op, FindLast | FindLastIndex | ReduceRight);
    let reduce = matches!(op, Reduce | ReduceRight);
    let mut state = args.get(1).cloned();
    for k in 0..len {
        rt.check_budget()?;
        let i = if backward { len - 1 - k } else { k };
        let value = read(rt, kind, &view, i);
        let index = JsVal::Number(i as f64);
        if reduce {
            state = Some(if let Some(acc) = state.take() {
                rt.call_function(f, JsVal::Undefined, &[acc, value, index, this.clone()])?
            } else {
                value
            });
            continue;
        }
        let test = rt
            .call_function(
                f,
                state.clone().unwrap_or(JsVal::Undefined),
                &[value.clone(), index.clone(), this.clone()],
            )?
            .to_bool();
        match op {
            Find | FindLast if test => return Ok(value),
            FindIndex | FindLastIndex if test => return Ok(index),
            Any if test => return Ok(JsVal::Bool(true)),
            Every if !test => return Ok(JsVal::Bool(false)),
            _ => {}
        }
    }
    Ok(match op {
        FindIndex | FindLastIndex => JsVal::Number(-1.),
        Any | Every => JsVal::Bool(op == Every),
        Reduce | ReduceRight => {
            return state
                .ok_or_else(|| rt.throw_str("TypeError: empty reduce with no initial value"));
        }
        _ => JsVal::Undefined,
    })
}

fn integer(rt: &mut JsRuntime, arg: Option<&JsVal>) -> Result<f64, JsVal> {
    let n = rt.number_checked(arg.unwrap_or(&JsVal::Undefined))?;
    Ok(if n.is_nan() { 0. } else { n.trunc() })
}
fn position(rt: &mut JsRuntime, len: usize, args: &[JsVal]) -> Result<f64, JsVal> {
    let k = integer(rt, args.first())?;
    Ok(if k < 0. { (len as f64) + k } else { k })
}
fn at(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> ResultVal {
    let (kind, view) = descriptor(rt, &t)?;
    let n = typed(rt, &t)?.3;
    let i = position(rt, n, args)?;
    Ok(if i >= 0. && i < n as f64 {
        read(rt, kind, &view, i as usize)
    } else {
        JsVal::Undefined
    })
}
fn with(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> ResultVal {
    let (kind, view) = descriptor(rt, &t)?;
    let n = typed(rt, &t)?.3;
    let i = position(rt, n, args)?;
    let value = kind.encode(rt, args.get(1).unwrap_or(&JsVal::Undefined))?;
    if i < 0. || dimensions(rt, &t)?.2 <= i as usize {
        return Err(rt.throw_str("RangeError: invalid replacement index"));
    }
    let width = kind.bytes_per_element();
    let mut bytes = allocate_bytes(rt, n * width)?;
    let current = dimensions(rt, &t)?.2.min(n);
    bytes[..current * width].copy_from_slice(
        &view.buffer.borrow()[view.byte_offset..view.byte_offset + current * width],
    );
    if current < n {
        let empty = kind.encode(rt, &JsVal::Undefined)?;
        for k in current..n {
            kind.store(&mut bytes, 0, k, &empty);
        }
    }
    if (i as usize) < n {
        kind.store(&mut bytes, 0, i as usize, &value);
    }
    Ok(wrap(rt, kind, bytes.into(), 0, n))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchTarget {
    Byte(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    ZeroF16,
    NanF16,
    ZeroF32,
    NanF32,
    ZeroF64,
    NanF64,
}

#[inline]
fn classify_number_search(kind: TypedKind, v: f64, includes: bool) -> Option<SearchTarget> {
    use TypedKind::*;
    match kind {
        Int8 => {
            let t = v as i8;
            ((t as f64) == v).then_some(SearchTarget::Byte(t as u8))
        }
        Uint8 | Uint8Clamped => {
            let t = v as u8;
            ((t as f64) == v).then_some(SearchTarget::Byte(t))
        }
        Int16 => {
            let t = v as i16;
            ((t as f64) == v).then_some(SearchTarget::U16(t as u16))
        }
        Uint16 => {
            let t = v as u16;
            ((t as f64) == v).then_some(SearchTarget::U16(t))
        }
        Int32 => {
            let t = v as i32;
            ((t as f64) == v).then_some(SearchTarget::U32(t as u32))
        }
        Uint32 => {
            let t = v as u32;
            ((t as f64) == v).then_some(SearchTarget::U32(t))
        }
        Float16 => {
            if v.is_nan() {
                includes.then_some(SearchTarget::NanF16)
            } else if v == 0.0 {
                Some(SearchTarget::ZeroF16)
            } else {
                let bits = crate::value::float16::bits(v);
                (crate::value::float16::number(bits) == v).then_some(SearchTarget::U16(bits))
            }
        }
        Float32 => {
            if v.is_nan() {
                includes.then_some(SearchTarget::NanF32)
            } else if v == 0.0 {
                Some(SearchTarget::ZeroF32)
            } else {
                let f = v as f32;
                ((f as f64) == v).then_some(SearchTarget::U32(f.to_bits()))
            }
        }
        Float64 => {
            if v.is_nan() {
                includes.then_some(SearchTarget::NanF64)
            } else if v == 0.0 {
                Some(SearchTarget::ZeroF64)
            } else {
                Some(SearchTarget::U64(v.to_bits()))
            }
        }
        BigInt64 | BigUint64 => None,
    }
}

#[inline(never)]
fn find_first_u8(bytes: &[u8], needle: u8) -> Option<usize> {
    let splat = u64::from_ne_bytes([needle; 8]);
    let (words, tail) = bytes.as_chunks::<8>();
    for (i, &w) in words.iter().enumerate() {
        let x = u64::from_le_bytes(w) ^ splat;
        let has_zero = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        if has_zero != 0 {
            return Some(i * 8 + (has_zero.trailing_zeros() as usize >> 3));
        }
    }
    let base = words.len() * 8;
    tail.iter().position(|&b| b == needle).map(|j| base + j)
}

#[inline(never)]
fn find_last_u8(bytes: &[u8], needle: u8) -> Option<usize> {
    let splat = u64::from_ne_bytes([needle; 8]);
    let (words, tail) = bytes.as_chunks::<8>();
    let base = words.len() * 8;
    if let Some(j) = tail.iter().rposition(|&b| b == needle) {
        return Some(base + j);
    }
    for (i, &w) in words.iter().enumerate().rev() {
        let x = u64::from_le_bytes(w) ^ splat;
        // Borrow-free per-byte zero detection so leading_zeros finds the exact highest byte.
        let has_zero = !(((x & 0x7F7F_7F7F_7F7F_7F7F).wrapping_add(0x7F7F_7F7F_7F7F_7F7F))
            | x
            | 0x7F7F_7F7F_7F7F_7F7F);
        if has_zero != 0 {
            return Some(i * 8 + 7 - (has_zero.leading_zeros() as usize >> 3));
        }
    }
    None
}

#[inline(never)]
fn find_first_u16(bytes: &[u8], needle: u16) -> Option<usize> {
    let splat = (needle as u64) * 0x0001_0001_0001_0001;
    let (words, tail) = bytes.as_chunks::<8>();
    for (i, &w) in words.iter().enumerate() {
        let x = u64::from_le_bytes(w) ^ splat;
        let has_zero = x.wrapping_sub(0x0001_0001_0001_0001) & !x & 0x8000_8000_8000_8000;
        if has_zero != 0 {
            return Some(i * 4 + (has_zero.trailing_zeros() as usize >> 4));
        }
    }
    let base = words.len() * 4;
    let (rem, _) = tail.as_chunks::<2>();
    rem.iter()
        .position(|&c| u16::from_le_bytes(c) == needle)
        .map(|j| base + j)
}

#[inline(never)]
fn find_last_u16(bytes: &[u8], needle: u16) -> Option<usize> {
    let splat = (needle as u64) * 0x0001_0001_0001_0001;
    let (words, tail) = bytes.as_chunks::<8>();
    let base = words.len() * 4;
    let (rem, _) = tail.as_chunks::<2>();
    if let Some(j) = rem.iter().rposition(|&c| u16::from_le_bytes(c) == needle) {
        return Some(base + j);
    }
    for (i, &w) in words.iter().enumerate().rev() {
        let x = u64::from_le_bytes(w) ^ splat;
        let has_zero = !(((x & 0x7FFF_7FFF_7FFF_7FFF).wrapping_add(0x7FFF_7FFF_7FFF_7FFF))
            | x
            | 0x7FFF_7FFF_7FFF_7FFF);
        if has_zero != 0 {
            return Some(i * 4 + 3 - (has_zero.leading_zeros() as usize >> 4));
        }
    }
    None
}

#[inline(never)]
fn find_zero_f16(bytes: &[u8], reverse: bool) -> Option<usize> {
    let (words, tail) = bytes.as_chunks::<8>();
    let base = words.len() * 4;
    let (rem, _) = tail.as_chunks::<2>();
    if reverse {
        if let Some(j) = rem
            .iter()
            .rposition(|&c| (u16::from_le_bytes(c) & 0x7FFF) == 0)
        {
            return Some(base + j);
        }
        for (i, &w) in words.iter().enumerate().rev() {
            let x = u64::from_le_bytes(w) & 0x7FFF_7FFF_7FFF_7FFF;
            let has_zero = !(x.wrapping_add(0x7FFF_7FFF_7FFF_7FFF) | 0x7FFF_7FFF_7FFF_7FFF);
            if has_zero != 0 {
                return Some(i * 4 + 3 - (has_zero.leading_zeros() as usize >> 4));
            }
        }
        None
    } else {
        for (i, &w) in words.iter().enumerate() {
            let x = u64::from_le_bytes(w) & 0x7FFF_7FFF_7FFF_7FFF;
            let has_zero = x.wrapping_sub(0x0001_0001_0001_0001) & !x & 0x8000_8000_8000_8000;
            if has_zero != 0 {
                return Some(i * 4 + (has_zero.trailing_zeros() as usize >> 4));
            }
        }
        rem.iter()
            .position(|&c| (u16::from_le_bytes(c) & 0x7FFF) == 0)
            .map(|j| base + j)
    }
}

#[inline(never)]
fn find_nan_f16(bytes: &[u8], reverse: bool) -> Option<usize> {
    let (words, tail) = bytes.as_chunks::<8>();
    let base = words.len() * 4;
    let (rem, _) = tail.as_chunks::<2>();
    if reverse {
        if let Some(j) = rem
            .iter()
            .rposition(|&c| (u16::from_le_bytes(c) & 0x7FFF) > 0x7C00)
        {
            return Some(base + j);
        }
        for (i, &w) in words.iter().enumerate().rev() {
            let x = u64::from_le_bytes(w) & 0x7FFF_7FFF_7FFF_7FFF;
            let has_nan = x.wrapping_add(0x03FF_03FF_03FF_03FF) & 0x8000_8000_8000_8000;
            if has_nan != 0 {
                return Some(i * 4 + 3 - (has_nan.leading_zeros() as usize >> 4));
            }
        }
        None
    } else {
        for (i, &w) in words.iter().enumerate() {
            let x = u64::from_le_bytes(w) & 0x7FFF_7FFF_7FFF_7FFF;
            let has_nan = x.wrapping_add(0x03FF_03FF_03FF_03FF) & 0x8000_8000_8000_8000;
            if has_nan != 0 {
                return Some(i * 4 + (has_nan.trailing_zeros() as usize >> 4));
            }
        }
        rem.iter()
            .position(|&c| (u16::from_le_bytes(c) & 0x7FFF) > 0x7C00)
            .map(|j| base + j)
    }
}

#[inline(never)]
fn find_first_u32(bytes: &[u8], needle: u32) -> Option<usize> {
    let splat = (needle as u64) | ((needle as u64) << 32);
    let (words, tail) = bytes.as_chunks::<8>();
    for (i, &w) in words.iter().enumerate() {
        let x = u64::from_le_bytes(w) ^ splat;
        if (x as u32) == 0 {
            return Some(i * 2);
        }
        if (x >> 32) == 0 {
            return Some(i * 2 + 1);
        }
    }
    let base = words.len() * 2;
    let (rem, _) = tail.as_chunks::<4>();
    rem.iter()
        .position(|&c| u32::from_le_bytes(c) == needle)
        .map(|j| base + j)
}

#[inline(never)]
fn find_last_u32(bytes: &[u8], needle: u32) -> Option<usize> {
    let splat = (needle as u64) | ((needle as u64) << 32);
    let (words, tail) = bytes.as_chunks::<8>();
    let base = words.len() * 2;
    let (rem, _) = tail.as_chunks::<4>();
    if let Some(j) = rem.iter().rposition(|&c| u32::from_le_bytes(c) == needle) {
        return Some(base + j);
    }
    for (i, &w) in words.iter().enumerate().rev() {
        let x = u64::from_le_bytes(w) ^ splat;
        if (x >> 32) == 0 {
            return Some(i * 2 + 1);
        }
        if (x as u32) == 0 {
            return Some(i * 2);
        }
    }
    None
}

#[inline(never)]
fn find_zero_f32(bytes: &[u8], reverse: bool) -> Option<usize> {
    let (words, tail) = bytes.as_chunks::<8>();
    let base = words.len() * 2;
    let (rem, _) = tail.as_chunks::<4>();
    if reverse {
        if let Some(j) = rem
            .iter()
            .rposition(|&c| (u32::from_le_bytes(c) & 0x7FFF_FFFF) == 0)
        {
            return Some(base + j);
        }
        for (i, &w) in words.iter().enumerate().rev() {
            let x = u64::from_le_bytes(w) & 0x7FFF_FFFF_7FFF_FFFF;
            if (x >> 32) == 0 {
                return Some(i * 2 + 1);
            }
            if (x as u32) == 0 {
                return Some(i * 2);
            }
        }
        None
    } else {
        for (i, &w) in words.iter().enumerate() {
            let x = u64::from_le_bytes(w) & 0x7FFF_FFFF_7FFF_FFFF;
            if (x as u32) == 0 {
                return Some(i * 2);
            }
            if (x >> 32) == 0 {
                return Some(i * 2 + 1);
            }
        }
        rem.iter()
            .position(|&c| (u32::from_le_bytes(c) & 0x7FFF_FFFF) == 0)
            .map(|j| base + j)
    }
}

#[inline(never)]
fn find_nan_f32(bytes: &[u8], reverse: bool) -> Option<usize> {
    let (words, tail) = bytes.as_chunks::<8>();
    let base = words.len() * 2;
    let (rem, _) = tail.as_chunks::<4>();
    if reverse {
        if let Some(j) = rem
            .iter()
            .rposition(|&c| (u32::from_le_bytes(c) & 0x7FFF_FFFF) > 0x7F80_0000)
        {
            return Some(base + j);
        }
        for (i, &w) in words.iter().enumerate().rev() {
            let x = u64::from_le_bytes(w) & 0x7FFF_FFFF_7FFF_FFFF;
            let has_nan = x.wrapping_add(0x007F_FFFF_007F_FFFF) & 0x8000_0000_8000_0000;
            if has_nan != 0 {
                return Some(i * 2 + 1 - (has_nan.leading_zeros() as usize >> 5));
            }
        }
        None
    } else {
        for (i, &w) in words.iter().enumerate() {
            let x = u64::from_le_bytes(w) & 0x7FFF_FFFF_7FFF_FFFF;
            let has_nan = x.wrapping_add(0x007F_FFFF_007F_FFFF) & 0x8000_0000_8000_0000;
            if has_nan != 0 {
                return Some(i * 2 + (has_nan.trailing_zeros() as usize >> 5));
            }
        }
        rem.iter()
            .position(|&c| (u32::from_le_bytes(c) & 0x7FFF_FFFF) > 0x7F80_0000)
            .map(|j| base + j)
    }
}

#[inline(never)]
fn find_u64_matching(bytes: &[u8], reverse: bool, pred: impl Fn(u64) -> bool) -> Option<usize> {
    let (elems, rem) = bytes.as_chunks::<8>();
    debug_assert!(rem.is_empty());
    if reverse {
        elems.iter().rposition(|&c| pred(u64::from_le_bytes(c)))
    } else {
        elems.iter().position(|&c| pred(u64::from_le_bytes(c)))
    }
}

fn search_target(slice: &[u8], target: SearchTarget, reverse: bool) -> Option<usize> {
    match target {
        SearchTarget::Byte(needle) => {
            if reverse {
                find_last_u8(slice, needle)
            } else {
                find_first_u8(slice, needle)
            }
        }
        SearchTarget::U16(needle) => {
            if reverse {
                find_last_u16(slice, needle)
            } else {
                find_first_u16(slice, needle)
            }
        }
        SearchTarget::U32(needle) => {
            if reverse {
                find_last_u32(slice, needle)
            } else {
                find_first_u32(slice, needle)
            }
        }
        SearchTarget::U64(needle) => find_u64_matching(slice, reverse, |w| w == needle),
        SearchTarget::ZeroF16 => find_zero_f16(slice, reverse),
        SearchTarget::NanF16 => find_nan_f16(slice, reverse),
        SearchTarget::ZeroF32 => find_zero_f32(slice, reverse),
        SearchTarget::NanF32 => find_nan_f32(slice, reverse),
        SearchTarget::ZeroF64 => {
            find_u64_matching(slice, reverse, |w| (w & 0x7FFF_FFFF_FFFF_FFFF) == 0)
        }
        SearchTarget::NanF64 => find_u64_matching(slice, reverse, |w| {
            (w & 0x7FFF_FFFF_FFFF_FFFF) > 0x7FF0_0000_0000_0000
        }),
    }
}

#[cfg(test)]
pub(super) fn search_number_slice(
    kind: TypedKind,
    slice: &[u8],
    value: f64,
    reverse: bool,
    includes: bool,
) -> Option<usize> {
    let target = classify_number_search(kind, value, includes)?;
    search_target(slice, target, reverse)
}

#[cfg(test)]
pub(super) fn search_u64_slice(slice: &[u8], needle: u64, reverse: bool) -> Option<usize> {
    search_target(slice, SearchTarget::U64(needle), reverse)
}

#[cfg(test)]
pub(super) fn search_number_slice_reference(
    kind: TypedKind,
    slice: &[u8],
    value: f64,
    reverse: bool,
    includes: bool,
) -> Option<usize> {
    let count = slice.len() / kind.bytes_per_element();
    for k in 0..count {
        let i = if reverse { count - 1 - k } else { k };
        let n = kind.read_elem(slice, 0, i);
        if n == value || (includes && value.is_nan() && n.is_nan()) {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
pub(super) fn search_u64_slice_reference(slice: &[u8], needle: u64, reverse: bool) -> Option<usize> {
    let count = slice.len() / 8;
    for k in 0..count {
        let i = if reverse { count - 1 - k } else { k };
        let at = i * 8;
        if u64::from_le_bytes(slice[at..at + 8].try_into().unwrap()) == needle {
            return Some(i);
        }
    }
    None
}

fn search(
    rt: &mut JsRuntime,
    t: JsVal,
    args: &[JsVal],
    reverse: bool,
    includes: bool,
) -> ResultVal {
    let (kind, view) = descriptor(rt, &t)?;
    let n = typed(rt, &t)?.3;
    let missing = if includes {
        JsVal::Bool(false)
    } else {
        JsVal::Number(-1.)
    };
    if n == 0 {
        return Ok(missing);
    }
    let value = args.first().unwrap_or(&JsVal::Undefined);
    let start = if args.len() < 2 && reverse {
        n as f64 - 1.
    } else {
        integer(rt, args.get(1))?
    };
    let index = if start < 0. { start + n as f64 } else { start };
    if reverse && index < 0. || !reverse && index >= n as f64 {
        return Ok(missing);
    }
    let first = (index as usize).min(n - 1);
    let live = dimensions(rt, &t)?.2;
    if includes && matches!(value, JsVal::Undefined) && live < n {
        return Ok(JsVal::Bool(true));
    }
    let target = match (kind.is_big(), value) {
        (false, JsVal::Number(v)) => match classify_number_search(kind, *v, includes) {
            Some(target) => target,
            None => return Ok(missing),
        },
        (true, JsVal::BigInt(v)) => {
            if v.bits() > 64 || v.truncate(64, kind == TypedKind::BigInt64).as_ref() != Ok(v) {
                return Ok(missing);
            }
            SearchTarget::U64(v.modulo64())
        }
        _ => return Ok(missing),
    };
    let (lo, hi) = if reverse {
        (0, (first + 1).min(live))
    } else {
        (first, n.min(live))
    };
    if lo >= hi {
        return Ok(missing);
    }
    let bpe = kind.bytes_per_element();
    let b = view.buffer.borrow();
    let max_elems = b.len().saturating_sub(view.byte_offset) / bpe;
    let hi = hi.min(max_elems);
    if lo >= hi {
        return Ok(missing);
    }
    let slice = &b[view.byte_offset + lo * bpe..view.byte_offset + hi * bpe];
    if let Some(rel) = search_target(slice, target, reverse) {
        return Ok(if includes {
            JsVal::Bool(true)
        } else {
            JsVal::Number((lo + rel) as f64)
        });
    }
    Ok(missing)
}

fn locale(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    let len = typed(rt, &t)?.3;
    array::join::indexed(rt, t, len, JsString::from(","), Some(a))
}

pub(super) fn install(rt: &mut JsRuntime, id: ObjId) {
    rt.set_native_method(id, "set", set);
    rt.set_native_method(id, "subarray", subarray);
    rt.set_native_method(id, "slice", slice);
    rt.set_native_method(id, "fill", fill);
    rt.set_native_method(id, "copyWithin", copy_within);
    rt.set_native_method(id, "with", with);
    rt.set_native_method(id, "at", at);
    rt.set_native_method(id, "toLocaleString", locale);
    rt.set_native_method(id, "map", |rt, t, a| mapped(rt, t, a, false));
    rt.set_native_method(id, "filter", |rt, t, a| mapped(rt, t, a, true));
    rt.set_native_method(id, "indexOf", |rt, t, a| search(rt, t, a, false, false));
    rt.set_native_method(id, "lastIndexOf", |rt, t, a| search(rt, t, a, true, false));
    rt.set_native_method(id, "includes", |rt, t, a| search(rt, t, a, false, true));
    macro_rules! visitors{
        ($($name:literal=>$op:ident),+$(,)?)=>{$(
            rt.set_native_method(id,$name,|rt,t,a|visit(rt,t,a,Op::$op));
        )+};
    }
    visitors!("forEach"=>ForEach,"every"=>Every,"some"=>Any,"find"=>Find,"findIndex"=>FindIndex,
       "findLast"=>FindLast,"findLastIndex"=>FindLastIndex,"reduce"=>Reduce,"reduceRight"=>ReduceRight);
    for (name, f) in [
        ("keys", (|rt, t, _| iter(rt, t, 0)) as NativeFn),
        ("values", |rt, t, _| iter(rt, t, 1)),
        ("entries", |rt, t, _| iter(rt, t, 2)),
    ] {
        rt.set_native_method(id, name, f);
    }
    let values = rt.heap[id.0].props["values"].value.clone();
    rt.set_hidden(id, "@@iterator", values);
    let stringify = rt.heap[rt.array_proto.0].props["toString"].value.clone();
    rt.set_hidden(id, "toString", stringify);
}
fn iter(rt: &mut JsRuntime, t: JsVal, mode: u8) -> ResultVal {
    typed(rt, &t)?;
    iteration::array_iter(rt, t, mode)
}
