//! Built-in binary data objects. The backing store is shared with WebAssembly,
//! canvas, Blob, structured clone and the network bindings.

use super::*;
mod operations;
mod codec;
#[cfg(test)]
mod tests;
pub(super) use crate::value::Storage;
pub(super) type Buffers = HashMap<*const (), ObjId>;
pub(super) const MAX_BYTES: usize = 64 * 1024 * 1024;

impl TypedKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Uint8 => "Uint8Array",
            Self::Int8 => "Int8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Uint16 => "Uint16Array",
            Self::Int16 => "Int16Array",
            Self::Uint32 => "Uint32Array",
            Self::Int32 => "Int32Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
            Self::Float16 => "Float16Array",
            Self::BigInt64 => "BigInt64Array",
            Self::BigUint64 => "BigUint64Array",
        }
    }
    pub(super) fn encode(self, rt: &mut JsRuntime, v: &JsVal) -> Result<[u8; 8], JsVal> {
        if self.is_big() {
            return Ok(rt.to_bigint(v, false)?.modulo64().to_le_bytes());
        }
        let n = rt.number_checked(v)?;
        let mut bytes = [0u8; 8];
        self.write_elem(&mut bytes, 0, 0, n);
        Ok(bytes)
    }
    pub(super) fn store(self, dst: &mut [u8], base: usize, i: usize, bytes: &[u8; 8]) {
        let width = self.bytes_per_element();
        let at = base + i * width;
        dst[at..at + width].copy_from_slice(&bytes[..width]);
    }
}
fn number(rt: &mut JsRuntime, v: &JsVal) -> Result<f64, JsVal> {
    rt.number_checked(v)
}
pub(super) fn index(rt: &mut JsRuntime, v: Option<&JsVal>, limit: usize) -> Result<usize, JsVal> {
    let Some(v) = v else { return Ok(0) };
    let n = number(rt, v)?.trunc();
    if n < 0. || n > limit as f64 {
        return Err(rt.throw_str("RangeError: buffer index or length out of range"));
    }
    Ok(n as usize)
}
pub(super) fn relative(
    rt: &mut JsRuntime,
    v: Option<&JsVal>,
    len: usize,
    default: usize,
) -> Result<usize, JsVal> {
    let Some(v) = v.filter(|v| !matches!(v, JsVal::Undefined)) else {
        return Ok(default);
    };
    let n = number(rt, v)?.trunc();
    Ok(if n < 0. {
        (len as f64 + n).max(0.) as usize
    } else {
        (n as usize).min(len)
    })
}
pub(super) fn bounds(
    rt: &mut JsRuntime,
    args: &[JsVal],
    len: usize,
) -> Result<std::ops::Range<usize>, JsVal> {
    let start = relative(rt, args.first(), len, 0)?;
    let end = relative(rt, args.get(1), len, len)?.max(start);
    Ok(start..end)
}
pub(super) fn allocate_bytes(rt: &mut JsRuntime, size: usize) -> Result<Vec<u8>, JsVal> {
    let mut bytes = Vec::new();
    if size > MAX_BYTES || bytes.try_reserve_exact(size).is_err() {
        return Err(rt.throw_str("RangeError: maximum ArrayBuffer size exceeded"));
    }
    bytes.resize(size, 0);
    Ok(bytes)
}
// CanonicalNumericIndexString also reserves -0, NaN, fractions,
// infinities, negative values and integers outside the array-index range.
pub(super) fn numeric_key(key:&str)->bool{array::index(key).is_some()||non_index_number(key)}
pub(super) fn non_index_number(key: &str) -> bool {
    if matches!(key, "-0" | "NaN" | "Infinity" | "-Infinity") {
        return true;
    }
    matches!(key.as_bytes().first(), Some(b'-' | b'0'..=b'9'))
        && key.len() <= 26
        && key
            .parse::<f64>()
            .ok()
            .is_some_and(|v| format_js_number(v) == key)
}

fn typed(rt: &mut JsRuntime, this: &JsVal) -> Result<(TypedKind, Storage, usize, usize), JsVal> {
    if let JsVal::Object(id) = this
        && let Some(v) = rt.typed_info(*id)
    {
        return Ok(v);
    }
    Err(rt.throw_str("TypeError: incompatible or out-of-bounds typed array"))
}
fn descriptor(rt: &mut JsRuntime, this: &JsVal) -> Result<(TypedKind, BufferView), JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::TypedArray { kind, view } = &rt.heap[id.0].kind
    {
        return Ok((*kind, view.clone()));
    }
    Err(rt.throw_str("TypeError: expected typed array"))
}
fn dimensions(rt: &mut JsRuntime, t: &JsVal) -> Result<(usize, usize, usize), JsVal> {
    let (kind, view) = descriptor(rt, t)?;
    let Some(size) = rt.view_bytes(&view) else {
        return Ok((0, 0, 0));
    };
    let width = kind.bytes_per_element();
    Ok((view.byte_offset, size / width * width, size / width))
}
fn wrap_view(rt: &mut JsRuntime, kind: TypedKind, view: BufferView) -> JsVal {
    JsVal::Object(rt.alloc_obj(
        Some(rt.typed_array_proto),
        ObjectKind::TypedArray { kind, view },
    ))
}
fn wrap(
    rt: &mut JsRuntime,
    kind: TypedKind,
    buffer: Storage,
    byte_offset: usize,
    len: usize,
) -> JsVal {
    wrap_view(
        rt,
        kind,
        BufferView {
            buffer,
            byte_offset,
            byte_length: Some(len * kind.bytes_per_element()),
        },
    )
}
fn array_buffer_view(
    rt: &mut JsRuntime,
    buffer: Storage,
    args: &[JsVal],
    width: usize,
    data_view: bool,
) -> Result<BufferView, JsVal> {
    let byte_offset = index(rt, args.get(1), 9_007_199_254_740_991u64 as usize)?;
    if !byte_offset.is_multiple_of(width) {
        return Err(rt.throw_str("RangeError: misaligned byteOffset"));
    }
    let initial_len=buffer.len();
    if data_view {
        if rt.buffer_limits(&buffer).detached {
            return Err(rt.throw_str("TypeError: detached ArrayBuffer"));
        }
        if byte_offset > buffer.len() {
            return Err(rt.throw_str("RangeError: DataView offset out of bounds"));
        }
    }
    let fixed = if let Some(v) = args.get(2).filter(|v| !matches!(v, JsVal::Undefined)) {
        Some(index(rt, Some(v), 9_007_199_254_740_991u64 as usize)?)
    } else {
        None
    };
    let limits = rt.buffer_limits(&buffer);
    if !data_view && limits.detached {
        return Err(rt.throw_str("TypeError: detached ArrayBuffer"));
    }
    let total = if data_view{initial_len}else{buffer.len()};
    let Some(available) = total.checked_sub(byte_offset) else {
        return Err(rt.throw_str("RangeError: byteOffset out of bounds"));
    };
    let byte_length = match fixed {
        Some(n) if n <= available / width => Some(n * width),
        Some(_) => return Err(rt.throw_str("RangeError: length out of bounds")),
        None if limits.maximum.is_some() => None,
        None if available.is_multiple_of(width) => Some(available),
        None => return Err(rt.throw_str("RangeError: misaligned byteLength")),
    };
    Ok(BufferView {
        buffer,
        byte_offset,
        byte_length,
    })
}

#[inline]
fn same_byte_layout(src: TypedKind, dst: TypedKind) -> bool {
    src == dst
        || (src.is_big() && dst.is_big())
        || matches!(
            (src, dst),
            (TypedKind::Int8, TypedKind::Uint8)
                | (TypedKind::Uint8, TypedKind::Int8 | TypedKind::Uint8Clamped)
                | (TypedKind::Uint8Clamped, TypedKind::Uint8 | TypedKind::Int8)
                | (TypedKind::Int16, TypedKind::Uint16)
                | (TypedKind::Uint16, TypedKind::Int16)
                | (TypedKind::Int32, TypedKind::Uint32)
                | (TypedKind::Uint32, TypedKind::Int32)
        )
}

#[inline]
fn clamp_f64_to_u8(val: f64) -> u8 {
    // IEEE-754 round-ties-to-even in [0, 255]: clamp NaN/negative to +0.0 and
    // >=255/+Inf to 255.0, then add 2^52 so hardware addition rounds ties to
    // even with the exact integer in the low 8 mantissa bits.
    let c = if val > 0.0 { val } else { 0.0 };
    let c = if c < 255.0 { c } else { 255.0 };
    (c + 4503599627370496.0_f64).to_bits() as u8
}

#[inline]
fn clamp_f32_to_u8(val: f32) -> u8 {
    // Every finite f32 has the exact same real value as `val as f64`, so
    // binary32 ties-to-even via +2^23 matches binary64 ties-to-even exactly.
    let c = if val > 0.0 { val } else { 0.0 };
    let c = if c < 255.0 { c } else { 255.0 };
    (c + 8388608.0_f32).to_bits() as u8
}

#[inline]
fn f16_to_int_bits(raw: u16) -> u32 {
    let n = crate::value::float16::number(raw);
    if n.is_finite() {
        n as i32 as u32
    } else {
        0
    }
}

#[inline(never)]
fn map_chunks<const SW: usize, const DW: usize>(
    src: &[u8],
    dst: &mut [u8],
    f: impl Fn([u8; SW]) -> [u8; DW],
) {
    let (src_elems, srem) = src.as_chunks::<SW>();
    let (dst_elems, drem) = dst.as_chunks_mut::<DW>();
    debug_assert!(srem.is_empty() && drem.is_empty());
    assert_eq!(src_elems.len(), dst_elems.len());
    for (&s, d) in src_elems.iter().zip(dst_elems.iter_mut()) {
        *d = f(s);
    }
}

#[cold]
#[inline(never)]
fn integer_bits_cold(n: f64) -> u32 {
    crate::value::integer_bits(n)
}

#[inline(never)]
fn convert_f64_to_int<const DW: usize>(
    src: &[u8],
    dst: &mut [u8],
    pack: impl Fn(u32) -> [u8; DW],
) {
    let (src_elems, srem) = src.as_chunks::<8>();
    let (dst_elems, drem) = dst.as_chunks_mut::<DW>();
    debug_assert!(srem.is_empty() && drem.is_empty());
    assert_eq!(src_elems.len(), dst_elems.len());
    let (src_blocks, src_tail) = src_elems.as_chunks::<8>();
    let (dst_blocks, dst_tail) = dst_elems.as_chunks_mut::<8>();
    for (sb, db) in src_blocks.iter().zip(dst_blocks.iter_mut()) {
        let mut vals = [0.0f64; 8];
        let mut all_fast = true;
        for i in 0..8 {
            let x = f64::from_le_bytes(sb[i]);
            vals[i] = x;
            all_fast &= (x >= -2147483648.0) & (x < 2147483648.0);
        }
        if all_fast {
            for i in 0..8 {
                db[i] = pack(vals[i] as i32 as u32);
            }
        } else {
            for i in 0..8 {
                db[i] = pack(integer_bits_cold(vals[i]));
            }
        }
    }
    for (s, d) in src_tail.iter().zip(dst_tail.iter_mut()) {
        *d = pack(integer_bits_cold(f64::from_le_bytes(*s)));
    }
}

#[inline(never)]
fn convert_f32_to_int<const DW: usize>(
    src: &[u8],
    dst: &mut [u8],
    pack: impl Fn(u32) -> [u8; DW],
) {
    let (src_elems, srem) = src.as_chunks::<4>();
    let (dst_elems, drem) = dst.as_chunks_mut::<DW>();
    debug_assert!(srem.is_empty() && drem.is_empty());
    assert_eq!(src_elems.len(), dst_elems.len());
    let (src_blocks, src_tail) = src_elems.as_chunks::<8>();
    let (dst_blocks, dst_tail) = dst_elems.as_chunks_mut::<8>();
    for (sb, db) in src_blocks.iter().zip(dst_blocks.iter_mut()) {
        let mut vals = [0.0f32; 8];
        let mut all_fast = true;
        for i in 0..8 {
            let x = f32::from_le_bytes(sb[i]);
            vals[i] = x;
            all_fast &= (x >= -2147483648.0_f32) & (x < 2147483648.0_f32);
        }
        if all_fast {
            for i in 0..8 {
                db[i] = pack(vals[i] as i32 as u32);
            }
        } else {
            for i in 0..8 {
                db[i] = pack(integer_bits_cold(vals[i] as f64));
            }
        }
    }
    for (s, d) in src_tail.iter().zip(dst_tail.iter_mut()) {
        *d = pack(integer_bits_cold(f32::from_le_bytes(*s) as f64));
    }
}

/// Convert non-overlapping Number TypedArray element slices with `(src_kind, dst_kind)`
/// hoisted outside the element loop. Matches `read_elem`/`write_elem` bit-for-bit.
pub(super) fn convert_number_elements(
    src_kind: TypedKind,
    src: &[u8],
    dst_kind: TypedKind,
    dst: &mut [u8],
) {
    use TypedKind::*;
    debug_assert!(!src_kind.is_big() && !dst_kind.is_big());
    if src.is_empty() {
        debug_assert!(dst.is_empty());
        return;
    }
    if same_byte_layout(src_kind, dst_kind) {
        dst.copy_from_slice(src);
        return;
    }
    match (src_kind, dst_kind) {
        // Int8 source
        (Int8, Uint8Clamped) => map_chunks::<1, 1>(src, dst, |[s]| [(s as i8).max(0) as u8]),
        (Int8, Int16 | Uint16) => map_chunks::<1, 2>(src, dst, |[s]| (s as i8 as i16).to_le_bytes()),
        (Int8, Int32 | Uint32) => map_chunks::<1, 4>(src, dst, |[s]| (s as i8 as i32).to_le_bytes()),
        (Int8, Float16) => {
            map_chunks::<1, 2>(src, dst, |[s]| crate::value::float16::bits((s as i8) as f64).to_le_bytes())
        }
        (Int8, Float32) => map_chunks::<1, 4>(src, dst, |[s]| ((s as i8) as f32).to_le_bytes()),
        (Int8, Float64) => map_chunks::<1, 8>(src, dst, |[s]| ((s as i8) as f64).to_le_bytes()),

        // Uint8 / Uint8Clamped source
        (Uint8 | Uint8Clamped, Int16 | Uint16) => {
            map_chunks::<1, 2>(src, dst, |[s]| (s as u16).to_le_bytes())
        }
        (Uint8 | Uint8Clamped, Int32 | Uint32) => {
            map_chunks::<1, 4>(src, dst, |[s]| (s as u32).to_le_bytes())
        }
        (Uint8 | Uint8Clamped, Float16) => {
            map_chunks::<1, 2>(src, dst, |[s]| crate::value::float16::bits(s as f64).to_le_bytes())
        }
        (Uint8 | Uint8Clamped, Float32) => {
            map_chunks::<1, 4>(src, dst, |[s]| (s as f32).to_le_bytes())
        }
        (Uint8 | Uint8Clamped, Float64) => {
            map_chunks::<1, 8>(src, dst, |[s]| (s as f64).to_le_bytes())
        }

        // Int16 / Uint16 narrowing to 8-bit wrapping integers
        (Int16 | Uint16, Int8 | Uint8) => map_chunks::<2, 1>(src, dst, |s| [s[0]]),

        // Int16 source
        (Int16, Uint8Clamped) => {
            map_chunks::<2, 1>(src, dst, |s| [i16::from_le_bytes(s).clamp(0, 255) as u8])
        }
        (Int16, Int32 | Uint32) => {
            map_chunks::<2, 4>(src, dst, |s| (i16::from_le_bytes(s) as i32).to_le_bytes())
        }
        (Int16, Float16) => map_chunks::<2, 2>(src, dst, |s| {
            crate::value::float16::bits(i16::from_le_bytes(s) as f64).to_le_bytes()
        }),
        (Int16, Float32) => {
            map_chunks::<2, 4>(src, dst, |s| (i16::from_le_bytes(s) as f32).to_le_bytes())
        }
        (Int16, Float64) => {
            map_chunks::<2, 8>(src, dst, |s| (i16::from_le_bytes(s) as f64).to_le_bytes())
        }

        // Uint16 source
        (Uint16, Uint8Clamped) => {
            map_chunks::<2, 1>(src, dst, |s| [u16::from_le_bytes(s).min(255) as u8])
        }
        (Uint16, Int32 | Uint32) => {
            map_chunks::<2, 4>(src, dst, |s| (u16::from_le_bytes(s) as u32).to_le_bytes())
        }
        (Uint16, Float16) => map_chunks::<2, 2>(src, dst, |s| {
            crate::value::float16::bits(u16::from_le_bytes(s) as f64).to_le_bytes()
        }),
        (Uint16, Float32) => {
            map_chunks::<2, 4>(src, dst, |s| (u16::from_le_bytes(s) as f32).to_le_bytes())
        }
        (Uint16, Float64) => {
            map_chunks::<2, 8>(src, dst, |s| (u16::from_le_bytes(s) as f64).to_le_bytes())
        }

        // Int32 / Uint32 narrowing to 8-bit or 16-bit wrapping integers
        (Int32 | Uint32, Int8 | Uint8) => map_chunks::<4, 1>(src, dst, |s| [s[0]]),
        (Int32 | Uint32, Int16 | Uint16) => map_chunks::<4, 2>(src, dst, |s| [s[0], s[1]]),

        // Int32 source
        (Int32, Uint8Clamped) => {
            map_chunks::<4, 1>(src, dst, |s| [i32::from_le_bytes(s).clamp(0, 255) as u8])
        }
        (Int32, Float16) => map_chunks::<4, 2>(src, dst, |s| {
            crate::value::float16::bits(i32::from_le_bytes(s) as f64).to_le_bytes()
        }),
        (Int32, Float32) => {
            map_chunks::<4, 4>(src, dst, |s| (i32::from_le_bytes(s) as f32).to_le_bytes())
        }
        (Int32, Float64) => {
            map_chunks::<4, 8>(src, dst, |s| (i32::from_le_bytes(s) as f64).to_le_bytes())
        }

        // Uint32 source
        (Uint32, Uint8Clamped) => {
            map_chunks::<4, 1>(src, dst, |s| [u32::from_le_bytes(s).min(255) as u8])
        }
        (Uint32, Float16) => map_chunks::<4, 2>(src, dst, |s| {
            crate::value::float16::bits(u32::from_le_bytes(s) as f64).to_le_bytes()
        }),
        (Uint32, Float32) => {
            map_chunks::<4, 4>(src, dst, |s| (u32::from_le_bytes(s) as f32).to_le_bytes())
        }
        (Uint32, Float64) => {
            map_chunks::<4, 8>(src, dst, |s| (u32::from_le_bytes(s) as f64).to_le_bytes())
        }

        // Float16 source
        (Float16, Int8 | Uint8) => {
            map_chunks::<2, 1>(src, dst, |s| [f16_to_int_bits(u16::from_le_bytes(s)) as u8])
        }
        (Float16, Uint8Clamped) => map_chunks::<2, 1>(src, dst, |s| {
            [clamp_f64_to_u8(crate::value::float16::number(u16::from_le_bytes(s)))]
        }),
        (Float16, Int16 | Uint16) => map_chunks::<2, 2>(src, dst, |s| {
            (f16_to_int_bits(u16::from_le_bytes(s)) as u16).to_le_bytes()
        }),
        (Float16, Int32 | Uint32) => map_chunks::<2, 4>(src, dst, |s| {
            f16_to_int_bits(u16::from_le_bytes(s)).to_le_bytes()
        }),
        (Float16, Float32) => map_chunks::<2, 4>(src, dst, |s| {
            (crate::value::float16::number(u16::from_le_bytes(s)) as f32).to_le_bytes()
        }),
        (Float16, Float64) => map_chunks::<2, 8>(src, dst, |s| {
            crate::value::float16::number(u16::from_le_bytes(s)).to_le_bytes()
        }),

        // Float32 source
        (Float32, Int8 | Uint8) => convert_f32_to_int::<1>(src, dst, |bits| [bits as u8]),
        (Float32, Uint8Clamped) => {
            map_chunks::<4, 1>(src, dst, |s| [clamp_f32_to_u8(f32::from_le_bytes(s))])
        }
        (Float32, Int16 | Uint16) => {
            convert_f32_to_int::<2>(src, dst, |bits| (bits as u16).to_le_bytes())
        }
        (Float32, Int32 | Uint32) => convert_f32_to_int::<4>(src, dst, u32::to_le_bytes),
        (Float32, Float16) => map_chunks::<4, 2>(src, dst, |s| {
            crate::value::float16::bits(f32::from_le_bytes(s) as f64).to_le_bytes()
        }),
        (Float32, Float64) => {
            map_chunks::<4, 8>(src, dst, |s| (f32::from_le_bytes(s) as f64).to_le_bytes())
        }

        // Float64 source
        (Float64, Int8 | Uint8) => convert_f64_to_int::<1>(src, dst, |bits| [bits as u8]),
        (Float64, Uint8Clamped) => {
            map_chunks::<8, 1>(src, dst, |s| [clamp_f64_to_u8(f64::from_le_bytes(s))])
        }
        (Float64, Int16 | Uint16) => {
            convert_f64_to_int::<2>(src, dst, |bits| (bits as u16).to_le_bytes())
        }
        (Float64, Int32 | Uint32) => convert_f64_to_int::<4>(src, dst, u32::to_le_bytes),
        (Float64, Float16) => map_chunks::<8, 2>(src, dst, |s| {
            crate::value::float16::bits(f64::from_le_bytes(s)).to_le_bytes()
        }),
        (Float64, Float32) => {
            map_chunks::<8, 4>(src, dst, |s| (f64::from_le_bytes(s) as f32).to_le_bytes())
        }

        _ => unreachable!("same_byte_layout and BigInt guard handle all remaining pairs"),
    }
}

#[cfg(test)]
pub(super) fn convert_number_elements_reference(
    src_kind: TypedKind,
    src: &[u8],
    dst_kind: TypedKind,
    dst: &mut [u8],
) {
    let length = src.len() / src_kind.bytes_per_element();
    assert_eq!(dst.len(), length * dst_kind.bytes_per_element());
    for i in 0..length {
        dst_kind.write_elem(dst, 0, i, src_kind.read_elem(src, 0, i));
    }
}

fn copy_elements(
    rt: &mut JsRuntime,
    kind: TypedKind,
    buffer: &Storage,
    off: usize,
    src: &JsVal,
    available: usize,
) -> Result<(), JsVal> {
    let (sk, sb, so, length) = typed(rt, src)?;
    if length > available {
        return Err(rt.throw_str("RangeError: source exceeds the destination"));
    }
    let size = sk.bytes_per_element() * length;
    if sk.is_big() != kind.is_big() {
        return Err(rt.throw_str("TypeError: Cannot mix BigInt and Number typed arrays"));
    }
    if same_byte_layout(sk, kind) {
        if sb.aliases(buffer) {
            buffer.copy_within(so..so + size, off);
        } else if sb.is_shared() {
            buffer.write(off, &sb.copy(so..so + size));
        } else {
            buffer.write(off, &sb.borrow()[so..so + size]);
        }
    } else {
        let convert = |src: &[u8]| {
            let end = off + length * kind.bytes_per_element();
            buffer.edit(off..end, |dst| {
                convert_number_elements(sk, src, kind, dst);
            });
        };
        if sb.aliases(buffer) || sb.is_shared() {
            convert(&sb.copy(so..so + size))
        } else {
            convert(&sb.borrow()[so..so + size]);
        }
    }
    Ok(())
}

fn from_values(rt: &mut JsRuntime, kind: TypedKind, vals: &[JsVal]) -> Result<JsVal, JsVal> {
    let len = vals.len();
    let mut raw = allocate_bytes(rt, len.saturating_mul(kind.bytes_per_element()))?;
    for (i, v) in vals.iter().enumerate() {
        kind.store(&mut raw, 0, i, &kind.encode(rt, v)?)
    }
    Ok(wrap(rt, kind, raw.into(), 0, len))
}
fn construct_ta(rt: &mut JsRuntime, kind: TypedKind, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let bpe = kind.bytes_per_element();
    if let Some(src @ JsVal::Object(oid)) = args.first() {
        match &rt.heap[oid.0].kind {
            ObjectKind::ArrayBuffer(buf) => {
                let view = array_buffer_view(rt, buf.clone(), args, bpe, false)?;
                return Ok(wrap_view(rt, kind, view));
            }
            ObjectKind::TypedArray { .. } => {
                let len = typed(rt, src)?.3;
                let buffer: Storage = (allocate_bytes(rt, len.saturating_mul(bpe))?).into();
                copy_elements(rt, kind, &buffer, 0, src, len)?;
                return Ok(wrap(rt, kind, buffer, 0, len));
            }
            _ => {
                let method = rt.get_prop(src, "@@iterator")?;
                if !method.is_nullish() {
                    let values = iteration::Record::using(rt, src, method)?.rest(rt)?;
                    return from_values(rt, kind, &values);
                }
                let len = array::length(rt, src)?;
                let mut raw = allocate_bytes(rt, len.saturating_mul(bpe))?;
                for i in 0..len {
                    let v = rt.get_prop(src, &i.to_string())?;
                    let bytes = kind.encode(rt, &v)?;
                    kind.store(&mut raw, 0, i, &bytes);
                }
                return Ok(wrap(rt, kind, raw.into(), 0, len));
            }
        }
    }
    let len = index(rt, args.first(), MAX_BYTES / bpe)?;
    let raw = allocate_bytes(rt, len * bpe)?;
    Ok(wrap(rt, kind, raw.into(), 0, len))
}

pub(super) fn typed_length(rt:&mut JsRuntime,t:JsVal,_:&[JsVal])->Result<JsVal,JsVal>{
    Ok(JsVal::Number(dimensions(rt,&t)?.2 as f64))
}

impl JsRuntime {
    pub(super) fn install_binary_and_typed_arrays(&mut self) {
        let ab_ctor = buffers::install(self);
        buffers::install_shared(self);

        let tap = self.typed_array_proto;
        self.native_getter(tap, "length", "get length",typed_length);
        self.native_getter(tap, "byteLength", "get byteLength", |rt, t, _| {
            Ok(JsVal::Number(dimensions(rt, &t)?.1 as f64))
        });
        self.native_getter(tap, "byteOffset", "get byteOffset", |rt, t, _| {
            Ok(JsVal::Number(dimensions(rt, &t)?.0 as f64))
        });
        self.native_getter(tap, "buffer", "get buffer", |rt, t, _| {
            let buffer = descriptor(rt, &t)?.1.buffer;
            Ok(JsVal::Object(
                rt.alloc_obj(None, ObjectKind::ArrayBuffer(buffer)),
            ))
        });
        self.native_getter(
            tap,
            "@@toStringTag",
            "get [Symbol.toStringTag]",
            |rt, t, _| {
                if let JsVal::Object(id) = t
                    && let ObjectKind::TypedArray { kind, .. } = &rt.heap[id.0].kind
                {
                    return Ok(JsVal::str(kind.name()));
                }
                Ok(JsVal::Undefined)
            },
        );
        operations::install(self, tap);
        self.set_native_method(tap, "sort", |rt, t, args| sort(rt, t, args, false));
        self.set_native_method(tap, "toSorted", |rt, t, args| sort(rt, t, args, true));
        self.set_native_method(tap, "reverse", |rt, t, _| reverse(rt, t, false));
        self.set_native_method(tap, "toReversed", |rt, t, _| reverse(rt, t, true));
        self.set_native_method(tap, "join", join);
        // Concrete constructors inherit the generic static methods and
        // species accessor from the shared %TypedArray% constructor.
        let base = self.alloc_native_fn("TypedArray", |rt, _, _| {
            Err(rt.throw_str("TypeError: abstract TypedArray constructor"))
        });
        self.set_hidden(tap, "constructor", JsVal::Object(base));
        self.set_hidden(base, "prototype", JsVal::Object(tap));
        self.set_native_method(base, "from", typed_from);
        self.set_native_method(base, "of", typed_of);
        self.native_getter(base, "@@species", "get [Symbol.species]", |_, t, _| Ok(t));
        self.native_getter(ab_ctor, "@@species", "get [Symbol.species]", |_, t, _| {
            Ok(t)
        });
        macro_rules! constructors{
            ($($kind:ident),+$(,)?)=>{$({
                let kind=TypedKind::$kind;
                let name=kind.name();
                let ctor=self.alloc_native_fn(name,|rt,_,args| construct_ta(rt,TypedKind::$kind,args));
                self.heap[ctor.0].proto=Some(base);
                let proto=self.alloc_obj(Some(tap),ObjectKind::Ordinary);
                self.dom_interfaces.insert(name,proto);
                self.set_hidden(ctor,"prototype",JsVal::Object(proto));
                self.set_hidden(proto,"constructor",JsVal::Object(ctor));
                for o in [ctor,proto]{
                    self.set_hidden(o,"BYTES_PER_ELEMENT",JsVal::Number(kind.bytes_per_element() as f64));
                }
                self.set_global(name,JsVal::Object(ctor));
            })+};
        }
        constructors!(
            Int8,
            Uint8,
            Uint8Clamped,
            Int16,
            Uint16,
            Int32,
            Uint32,
            Float16,
            Float32,
            Float64,
            BigInt64,
            BigUint64
        );

        codec::install(self);

        // `DataView`
        let dvp = self.dataview_proto;
        self.set_hidden(dvp, "@@toStringTag", JsVal::str("DataView"));
        self.native_getter(dvp, "byteLength", "get byteLength", |rt, t, _| {
            let view = data_descriptor(rt, &t)?;
            Ok(JsVal::Number(rt.view_bytes(&view).unwrap_or(0) as f64))
        });
        self.native_getter(dvp, "byteOffset", "get byteOffset", |rt, t, _| {
            let view = data_descriptor(rt, &t)?;
            Ok(JsVal::Number(if rt.view_bytes(&view).is_some() {view.byte_offset as f64}else{0.}))
        });
        self.native_getter(dvp, "buffer", "get buffer", |rt, t, _| {
            let view = data_descriptor(rt, &t)?;
            Ok(JsVal::Object(
                rt.alloc_obj(None, ObjectKind::ArrayBuffer(view.buffer)),
            ))
        });
        macro_rules! methods{
            ($($kind:ident),+$(,)?)=>{$(
                self.set_native_method(dvp,concat!("get",stringify!($kind)),|rt,t,a|access(rt,t,a,TypedKind::$kind,false));
                self.set_native_method(dvp,concat!("set",stringify!($kind)),|rt,t,a|access(rt,t,a,TypedKind::$kind,true));
            )+};
        }
        methods!(
            Uint8, Int8, Uint16, Int16, Uint32, Int32, Float16, Float32, Float64, BigInt64,
            BigUint64
        );
        let dv_ctor = self.alloc_native_fn("DataView", |rt, target, args| {
            let Some(JsVal::Object(ab_id)) = args.first() else {
                return Err(rt.throw_str("TypeError: DataView requires an ArrayBuffer"));
            };
            let ObjectKind::ArrayBuffer(buf) = rt.heap[ab_id.0].kind.clone() else {
                return Err(rt.throw_str("TypeError: DataView first argument must be ArrayBuffer"));
            };
            let view=array_buffer_view(rt,buf,args,1,true)?;
            let proto = if let JsVal::Object(t) = target {
                rt.prototype_from_target(t, rt.dataview_proto)?
            } else {
                rt.dataview_proto
            };
            if rt.buffer_limits(&view.buffer).detached{return Err(rt.throw_str("TypeError: detached DataView buffer"));}
            if rt.view_bytes(&view).is_none(){return Err(rt.throw_str("RangeError: DataView out of bounds"));}
            let id=rt.alloc_obj(Some(rt.dataview_proto),ObjectKind::DataView{view});
            rt.heap[id.0].proto=Some(proto);
            Ok(JsVal::Object(id))
        });
        self.set_prop_raw(dv_ctor, "prototype", JsVal::Object(dvp));
        self.set_prop_raw(dvp, "constructor", JsVal::Object(dv_ctor));
        self.set_global("DataView", JsVal::Object(dv_ctor));

        crate::encoding::install(self);
    }
}

#[inline(never)]
fn reverse_bpe1(bytes: &mut [u8]) {
    let half = bytes.len() / 2;
    let (lo, rest) = bytes.split_at_mut(half);
    let (_, hi) = rest.split_at_mut(rest.len() - half);
    let (lo_b, lo_t) = lo.as_chunks_mut::<16>();
    let (hi_t, hi_b) = hi.as_rchunks_mut::<16>();
    for (a, b) in lo_b.iter_mut().zip(hi_b.iter_mut().rev()) {
        let mut va = *a;
        let mut vb = *b;
        va.reverse();
        vb.reverse();
        *a = vb;
        *b = va;
    }
    for (a, b) in lo_t.iter_mut().zip(hi_t.iter_mut().rev()) {
        std::mem::swap(a, b);
    }
}

#[inline(never)]
fn reverse_bpe2(bytes: &mut [u8]) {
    debug_assert_eq!(bytes.len() % 2, 0);
    let half_bytes = ((bytes.len() / 2) / 2) * 2;
    let (lo, rest) = bytes.split_at_mut(half_bytes);
    let (_, hi) = rest.split_at_mut(rest.len() - half_bytes);
    let (lo_b, lo_t) = lo.as_chunks_mut::<16>();
    let (hi_t, hi_b) = hi.as_rchunks_mut::<16>();
    for (a, b) in lo_b.iter_mut().zip(hi_b.iter_mut().rev()) {
        let ta = *a;
        let tb = *b;
        *a = [
            tb[14], tb[15], tb[12], tb[13], tb[10], tb[11], tb[8], tb[9],
            tb[6], tb[7], tb[4], tb[5], tb[2], tb[3], tb[0], tb[1],
        ];
        *b = [
            ta[14], ta[15], ta[12], ta[13], ta[10], ta[11], ta[8], ta[9],
            ta[6], ta[7], ta[4], ta[5], ta[2], ta[3], ta[0], ta[1],
        ];
    }
    let (lt, _) = lo_t.as_chunks_mut::<2>();
    let (ht, _) = hi_t.as_chunks_mut::<2>();
    for (a, b) in lt.iter_mut().zip(ht.iter_mut().rev()) {
        std::mem::swap(a, b);
    }
}

#[inline(never)]
fn reverse_bpe4(bytes: &mut [u8]) {
    debug_assert_eq!(bytes.len() % 4, 0);
    let half_bytes = ((bytes.len() / 4) / 2) * 4;
    let (lo, rest) = bytes.split_at_mut(half_bytes);
    let (_, hi) = rest.split_at_mut(rest.len() - half_bytes);
    let (lo_b, lo_t) = lo.as_chunks_mut::<16>();
    let (hi_t, hi_b) = hi.as_rchunks_mut::<16>();
    for (a, b) in lo_b.iter_mut().zip(hi_b.iter_mut().rev()) {
        let ta = *a;
        let tb = *b;
        *a = [
            tb[12], tb[13], tb[14], tb[15], tb[8], tb[9], tb[10], tb[11],
            tb[4], tb[5], tb[6], tb[7], tb[0], tb[1], tb[2], tb[3],
        ];
        *b = [
            ta[12], ta[13], ta[14], ta[15], ta[8], ta[9], ta[10], ta[11],
            ta[4], ta[5], ta[6], ta[7], ta[0], ta[1], ta[2], ta[3],
        ];
    }
    let (lt, _) = lo_t.as_chunks_mut::<4>();
    let (ht, _) = hi_t.as_chunks_mut::<4>();
    for (a, b) in lt.iter_mut().zip(ht.iter_mut().rev()) {
        std::mem::swap(a, b);
    }
}

#[inline(never)]
fn reverse_bpe8(bytes: &mut [u8]) {
    debug_assert_eq!(bytes.len() % 8, 0);
    let half_bytes = ((bytes.len() / 8) / 2) * 8;
    let (lo, rest) = bytes.split_at_mut(half_bytes);
    let (_, hi) = rest.split_at_mut(rest.len() - half_bytes);
    let (lo_b, lo_t) = lo.as_chunks_mut::<16>();
    let (hi_t, hi_b) = hi.as_rchunks_mut::<16>();
    for (a, b) in lo_b.iter_mut().zip(hi_b.iter_mut().rev()) {
        let ta = *a;
        let tb = *b;
        *a = [
            tb[8], tb[9], tb[10], tb[11], tb[12], tb[13], tb[14], tb[15],
            tb[0], tb[1], tb[2], tb[3], tb[4], tb[5], tb[6], tb[7],
        ];
        *b = [
            ta[8], ta[9], ta[10], ta[11], ta[12], ta[13], ta[14], ta[15],
            ta[0], ta[1], ta[2], ta[3], ta[4], ta[5], ta[6], ta[7],
        ];
    }
    let (lt, _) = lo_t.as_chunks_mut::<8>();
    let (ht, _) = hi_t.as_chunks_mut::<8>();
    for (a, b) in lt.iter_mut().zip(ht.iter_mut().rev()) {
        std::mem::swap(a, b);
    }
}

/// Reverse whole elements of width 1, 2, 4, or 8 bytes in place without
/// reordering bytes inside each element, preserving all bit patterns.
pub(super) fn reverse_elements(bytes: &mut [u8], bpe: usize) {
    match bpe {
        1 => reverse_bpe1(bytes),
        2 => reverse_bpe2(bytes),
        4 => reverse_bpe4(bytes),
        8 => reverse_bpe8(bytes),
        _ => unreachable!("TypedArray element width is 1, 2, 4, or 8 bytes"),
    }
}

#[cfg(test)]
pub(super) fn reverse_elements_reference(bytes: &mut [u8], bpe: usize) {
    let len = bytes.len() / bpe;
    for i in 0..len / 2 {
        for j in 0..bpe {
            bytes.swap(i * bpe + j, (len - 1 - i) * bpe + j);
        }
    }
}

fn reverse(rt: &mut JsRuntime, t: JsVal, copy: bool) -> Result<JsVal, JsVal> {
    let (kind, buffer, off, len) = typed(rt, &t)?;
    if !copy {
        rt.require_mutable(&buffer)?;
    }
    let bpe = kind.bytes_per_element();
    let (buf, start) = if copy {
        (buffer.copy(off..off + len * bpe).into(), 0)
    } else {
        (buffer, off)
    };
    buf.edit(start..start + len * bpe, |bytes| {
        reverse_elements(bytes, bpe);
    });
    if copy {
        Ok(wrap(rt, kind, buf, start, len))
    } else {
        Ok(t)
    }
}
fn sort(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], copy: bool) -> Result<JsVal, JsVal> {
    let (kind, buf, off, len) = typed(rt, &t)?;
    if !copy {rt.require_mutable(&buf)?;}
    if !matches!(args.first(), None | Some(JsVal::Undefined)) {
        let Some(&JsVal::Object(f))=args.first().filter(|v|matches!(v,JsVal::Object(id) if rt.is_callable(*id))) else{
            return Err(rt.throw_str("TypeError: expected comparator"));
        };
        let mut values=rt.iterable_to_vec(&t)?;
        array::sort_by_callback(rt,&mut values,f)?;
        if copy{return from_values(rt,kind,&values);}
        let (_,view)=descriptor(rt,&t)?;
        for (i,v) in values.iter().enumerate(){
            operations::put(rt,kind,&view,i,v)?;
        }
        return Ok(t);
    }
    if len > 2_000_000 {
        return Err(rt.throw_str("RangeError: sort size limit"));
    }
    let b = buf.borrow();
    if kind.is_big() {
        let mut values: Vec<u64> = b[off..off + len * 8]
            .chunks_exact(8)
            .map(|x| u64::from_le_bytes(x.try_into().unwrap()))
            .collect();
        drop(b);
        if kind == TypedKind::BigInt64 {
            values.sort_unstable_by_key(|k| *k as i64);
        } else {
            values.sort_unstable();
        }
        let (dst, base) = if copy {
            ((allocate_bytes(rt, len * 8)?).into(), 0)
        } else {
            (buf.clone(), off)
        };
        dst.edit(base..base+len*8,|bytes| {
            for (d,n) in bytes.chunks_exact_mut(8).zip(values){
                d.copy_from_slice(&n.to_le_bytes());
            }
        });
        return Ok(if copy { wrap(rt, kind, dst, 0, len) } else { t });
    }
    let mut values: Vec<_> = (0..len).map(|i| kind.read_elem(&b, off, i)).collect();
    drop(b);
    values.sort_by(|a, b| {
        if a.is_nan() || b.is_nan() {
            a.is_nan().cmp(&b.is_nan())
        } else {
            a.total_cmp(b)
        }
    });
    if copy {
        let mut raw = allocate_bytes(rt, len * kind.bytes_per_element())?;
        for (i, n) in values.into_iter().enumerate() {
            kind.write_elem(&mut raw, 0, i, n)
        }
        Ok(wrap(rt, kind, raw.into(), 0, len))
    } else {
        buf.edit(off..off+len*kind.bytes_per_element(),|data|{
            for (i,n) in values.into_iter().enumerate(){
                kind.write_elem(data,0,i,n)
            }
        });
        Ok(t)
    }
}
fn join(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (kind, buf, off, len) = typed(rt, &t)?;
    let sep = match args.first() {
        Some(v) if !matches!(v, JsVal::Undefined) => strings::as_text(rt, v)?,
        _ => JsString::from(","),
    };
    if sep.raw_units().is_some() {
        return array::join::indexed(rt, t, len, sep, None);
    }
    let live = dimensions(rt, &t)?.2;
    let b = buf.borrow();
    // Reuse the 256 decimal strings instead of allocating one per byte.
    // Separator coercion above can resize or detach the view.
    static BYTE_TEXT: std::sync::LazyLock<[String;256]> =
        std::sync::LazyLock::new(||std::array::from_fn(|i|i.to_string()));
    let decimal=matches!(kind,TypedKind::Uint8 | TypedKind::Uint8Clamped).then(|| &*BYTE_TEXT);
    let mut text = String::with_capacity(len.saturating_mul(3).min(1024*1024));
    for i in 0..len {
        if i&8191==0 && crate::interrupt::requested(){
            return Err(rt.throw_str("AbortError: Script interrupted"));
        }
        let owned;
        let v: &str = if i>=live {
            ""
        } else if let Some(table)=decimal {
            &table[b[off+i] as usize]
        } else {
            owned=kind.element_text(&b, off, i);
            &owned
        };
        if text.len() + v.len() + if i == 0 { 0 } else { sep.len() } > 32 * 1024 * 1024 {
            drop(b);
            return Err(rt.throw_str("RangeError: TypedArray.join size limit"));
        }
        if i != 0 {
            text.push_str(&sep)
        }
        text.push_str(v)
    }
    Ok(JsVal::str(text))
}

fn require_constructor(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    match this {
        JsVal::Object(f) if rt.is_constructor(f) => Ok(f),
        _ => Err(rt.throw_str("TypeError: expected a typed array constructor")),
    }
}

fn new_typed(rt: &mut JsRuntime, ctor: ObjId, len: usize) -> Result<JsVal, JsVal> {
    let result = rt.construct_object(ctor, &[JsVal::Number(len as f64)])?;
    let (_,buffer,_,size)=typed(rt,&result)?;
    rt.require_mutable(&buffer)?;
    if size < len {
        return Err(rt.throw_str("TypeError: constructed typed array is too short"));
    }
    Ok(result)
}
fn typed_of(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let ctor = require_constructor(rt, this)?;
    let result = new_typed(rt, ctor, args.len())?;
    let (kind, view) = descriptor(rt, &result)?;
    for (i, v) in args.iter().enumerate() {
        operations::put(rt, kind, &view, i, v)?;
    }
    Ok(result)
}
fn typed_from(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let ctor = require_constructor(rt, this)?;
    let map = match args.get(1) {
        None | Some(JsVal::Undefined) => None,
        Some(&JsVal::Object(f)) if rt.is_callable(f) => Some(f),
        _ => return Err(rt.throw_str("TypeError: mapper must be callable")),
    };
    let source = args.first().unwrap_or(&JsVal::Undefined);
    let method = rt.get_prop(source, "@@iterator")?;
    let elements = if method.is_nullish() {
        None
    } else {
        Some(iteration::Record::using(rt, source, method)?.rest(rt)?)
    };
    let len = match &elements {
        None => array::length(rt, source)?,
        Some(values) => values.len(),
    };
    let result = new_typed(rt, ctor, len)?;
    let (kind, view) = descriptor(rt, &result)?;
    for i in 0..len {
        rt.check_budget()?;
        let mut value = match &elements {
            Some(values) => values[i].clone(),
            None => rt.get_prop(source, &i.to_string())?,
        };
        if let Some(f) = map {
            value = rt.call_function(
                f,
                args.get(2).cloned().unwrap_or(JsVal::Undefined),
                &[value, JsVal::Number(i as f64)],
            )?;
        }
        operations::put(rt, kind, &view, i, &value)?;
    }
    Ok(result)
}

fn data_descriptor(rt: &mut JsRuntime, this: &JsVal) -> Result<BufferView, JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::DataView { view } = &rt.heap[id.0].kind
    {
        return Ok(view.clone());
    }
    Err(rt.throw_str("TypeError: DataView method on non-DataView"))
}
fn live(rt: &mut JsRuntime, view: &BufferView) -> Result<usize, JsVal> {
    rt.view_bytes(view)
        .ok_or_else(|| rt.throw_str("TypeError: out-of-bounds DataView"))
}
fn access(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    kind: TypedKind,
    write: bool,
) -> Result<JsVal, JsVal> {
    let view = data_descriptor(rt, &this)?;
    if write {rt.require_mutable(&view.buffer)?;}
    let at = index(rt, args.first(), 9_007_199_254_740_991u64 as usize)?;
    let mut bytes = if write {
        kind.encode(rt, args.get(1).unwrap_or(&JsVal::Undefined))?
    } else {
        [0u8; 8]
    };
    let little = args.get(1 + write as usize).is_some_and(JsVal::to_bool);
    // A valueOf callback can resize or transfer this ArrayBuffer.
    let len = live(rt, &view)?;
    let width = kind.bytes_per_element();
    if at > len || len - at < width {
        return Err(rt.throw_str("RangeError: DataView offset out of bounds"));
    }
    let offset = view.byte_offset + at;
    if !write {
        view.buffer.read(offset,&mut bytes[..width]);
    }
    if !little {
        bytes[..width].reverse();
    }
    if write {
        view.buffer.write(offset,&bytes[..width]);
        Ok(JsVal::Undefined)
    } else {
        Ok(kind.decode(&bytes, 0, 0))
    }
}
