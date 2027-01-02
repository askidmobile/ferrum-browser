//! Pure-Rust WebAssembly SIMD (`v128`, 0xFD prefix) decoder, validator, and executor.

use crate::types::{Limits, MemArg, SimdOp, ValType, WasmMemory, WasmVal};

fn read_16(r: &mut crate::decoder::Reader<'_>) -> Result<[u8; 16], String> {
    let s = r.read_slice(16)?;
    let mut arr = [0u8; 16];
    arr.copy_from_slice(s);
    Ok(arr)
}

fn read_lane(max: u8, r: &mut crate::decoder::Reader<'_>) -> Result<u8, String> {
    let l = r.read_byte()?;
    if l >= max {
        return Err(format!("SIMD lane index {l} out of range (max {max})"));
    }
    Ok(l)
}

pub(crate) fn decode_simd(
    sub: u32,
    r: &mut crate::decoder::Reader<'_>,
) -> Result<SimdOp, String> {
    use SimdOp::*;
    Ok(match sub {
        0 => V128Load(r.read_memarg(4)?),
        1 => V128Load8x8S(r.read_memarg(3)?),
        2 => V128Load8x8U(r.read_memarg(3)?),
        3 => V128Load16x4S(r.read_memarg(3)?),
        4 => V128Load16x4U(r.read_memarg(3)?),
        5 => V128Load32x2S(r.read_memarg(3)?),
        6 => V128Load32x2U(r.read_memarg(3)?),
        7 => V128Load8Splat(r.read_memarg(0)?),
        8 => V128Load16Splat(r.read_memarg(1)?),
        9 => V128Load32Splat(r.read_memarg(2)?),
        10 => V128Load64Splat(r.read_memarg(3)?),
        11 => V128Store(r.read_memarg(4)?),
        12 => V128Const(read_16(r)?),
        13 => {
            let lanes = read_16(r)?;
            if lanes.iter().any(|&l| l >= 32) {
                return Err(String::from("i8x16.shuffle lane index >= 32"));
            }
            I8x16Shuffle(lanes)
        }
        14 => I8x16Swizzle,
        15 => I8x16Splat,
        16 => I16x8Splat,
        17 => I32x4Splat,
        18 => I64x2Splat,
        19 => F32x4Splat,
        20 => F64x2Splat,
        21 => I8x16ExtractLaneS(read_lane(16, r)?),
        22 => I8x16ExtractLaneU(read_lane(16, r)?),
        23 => I8x16ReplaceLane(read_lane(16, r)?),
        24 => I16x8ExtractLaneS(read_lane(8, r)?),
        25 => I16x8ExtractLaneU(read_lane(8, r)?),
        26 => I16x8ReplaceLane(read_lane(8, r)?),
        27 => I32x4ExtractLane(read_lane(4, r)?),
        28 => I32x4ReplaceLane(read_lane(4, r)?),
        29 => I64x2ExtractLane(read_lane(2, r)?),
        30 => I64x2ReplaceLane(read_lane(2, r)?),
        31 => F32x4ExtractLane(read_lane(4, r)?),
        32 => F32x4ReplaceLane(read_lane(4, r)?),
        33 => F64x2ExtractLane(read_lane(2, r)?),
        34 => F64x2ReplaceLane(read_lane(2, r)?),
        35 => I8x16Eq, 36 => I8x16Ne, 37 => I8x16LtS, 38 => I8x16LtU, 39 => I8x16GtS,
        40 => I8x16GtU, 41 => I8x16LeS, 42 => I8x16LeU, 43 => I8x16GeS, 44 => I8x16GeU,
        45 => I16x8Eq, 46 => I16x8Ne, 47 => I16x8LtS, 48 => I16x8LtU, 49 => I16x8GtS,
        50 => I16x8GtU, 51 => I16x8LeS, 52 => I16x8LeU, 53 => I16x8GeS, 54 => I16x8GeU,
        55 => I32x4Eq, 56 => I32x4Ne, 57 => I32x4LtS, 58 => I32x4LtU, 59 => I32x4GtS,
        60 => I32x4GtU, 61 => I32x4LeS, 62 => I32x4LeU, 63 => I32x4GeS, 64 => I32x4GeU,
        65 => F32x4Eq, 66 => F32x4Ne, 67 => F32x4Lt, 68 => F32x4Gt, 69 => F32x4Le, 70 => F32x4Ge,
        71 => F64x2Eq, 72 => F64x2Ne, 73 => F64x2Lt, 74 => F64x2Gt, 75 => F64x2Le, 76 => F64x2Ge,
        77 => V128Not, 78 => V128And, 79 => V128AndNot, 80 => V128Or, 81 => V128Xor,
        82 => V128Bitselect, 83 => V128AnyTrue,
        84 => V128Load8Lane(r.read_memarg(0)?, read_lane(16, r)?),
        85 => V128Load16Lane(r.read_memarg(1)?, read_lane(8, r)?),
        86 => V128Load32Lane(r.read_memarg(2)?, read_lane(4, r)?),
        87 => V128Load64Lane(r.read_memarg(3)?, read_lane(2, r)?),
        88 => V128Store8Lane(r.read_memarg(0)?, read_lane(16, r)?),
        89 => V128Store16Lane(r.read_memarg(1)?, read_lane(8, r)?),
        90 => V128Store32Lane(r.read_memarg(2)?, read_lane(4, r)?),
        91 => V128Store64Lane(r.read_memarg(3)?, read_lane(2, r)?),
        92 => V128Load32Zero(r.read_memarg(2)?),
        93 => V128Load64Zero(r.read_memarg(3)?),
        94 => F32x4DemoteF64x2Zero,
        95 => F64x2PromoteLowF32x4,
        96 => I8x16Abs, 97 => I8x16Neg, 98 => I8x16Popcnt, 99 => I8x16AllTrue, 100 => I8x16Bitmask,
        101 => I8x16NarrowI16x8S, 102 => I8x16NarrowI16x8U,
        103 => F32x4Ceil, 104 => F32x4Floor, 105 => F32x4Trunc, 106 => F32x4Nearest,
        107 => I8x16Shl, 108 => I8x16ShrS, 109 => I8x16ShrU,
        110 => I8x16Add, 111 => I8x16AddSatS, 112 => I8x16AddSatU,
        113 => I8x16Sub, 114 => I8x16SubSatS, 115 => I8x16SubSatU,
        116 => F64x2Ceil, 117 => F64x2Floor,
        118 => I8x16MinS, 119 => I8x16MinU, 120 => I8x16MaxS, 121 => I8x16MaxU,
        122 => F64x2Trunc, 123 => I8x16AvgrU,
        124 => I16x8ExtaddPairwiseI8x16S, 125 => I16x8ExtaddPairwiseI8x16U,
        126 => I32x4ExtaddPairwiseI16x8S, 127 => I32x4ExtaddPairwiseI16x8U,
        128 => I16x8Abs, 129 => I16x8Neg, 130 => I16x8Q15mulrSatS, 131 => I16x8AllTrue, 132 => I16x8Bitmask,
        133 => I16x8NarrowI32x4S, 134 => I16x8NarrowI32x4U,
        135 => I16x8ExtendLowI8x16S, 136 => I16x8ExtendHighI8x16S,
        137 => I16x8ExtendLowI8x16U, 138 => I16x8ExtendHighI8x16U,
        139 => I16x8Shl, 140 => I16x8ShrS, 141 => I16x8ShrU,
        142 => I16x8Add, 143 => I16x8AddSatS, 144 => I16x8AddSatU,
        145 => I16x8Sub, 146 => I16x8SubSatS, 147 => I16x8SubSatU,
        148 => F64x2Nearest, 149 => I16x8Mul,
        150 => I16x8MinS, 151 => I16x8MinU, 152 => I16x8MaxS, 153 => I16x8MaxU,
        155 => I16x8AvgrU,
        156 => I16x8ExtmulLowI8x16S, 157 => I16x8ExtmulHighI8x16S,
        158 => I16x8ExtmulLowI8x16U, 159 => I16x8ExtmulHighI8x16U,
        160 => I32x4Abs, 161 => I32x4Neg, 163 => I32x4AllTrue, 164 => I32x4Bitmask,
        167 => I32x4ExtendLowI16x8S, 168 => I32x4ExtendHighI16x8S,
        169 => I32x4ExtendLowI16x8U, 170 => I32x4ExtendHighI16x8U,
        171 => I32x4Shl, 172 => I32x4ShrS, 173 => I32x4ShrU,
        174 => I32x4Add, 177 => I32x4Sub, 181 => I32x4Mul,
        182 => I32x4MinS, 183 => I32x4MinU, 184 => I32x4MaxS, 185 => I32x4MaxU,
        186 => I32x4DotI16x8S,
        188 => I32x4ExtmulLowI16x8S, 189 => I32x4ExtmulHighI16x8S,
        190 => I32x4ExtmulLowI16x8U, 191 => I32x4ExtmulHighI16x8U,
        192 => I64x2Abs, 193 => I64x2Neg, 195 => I64x2AllTrue, 196 => I64x2Bitmask,
        199 => I64x2ExtendLowI32x4S, 200 => I64x2ExtendHighI32x4S,
        201 => I64x2ExtendLowI32x4U, 202 => I64x2ExtendHighI32x4U,
        203 => I64x2Shl, 204 => I64x2ShrS, 205 => I64x2ShrU,
        206 => I64x2Add, 209 => I64x2Sub, 213 => I64x2Mul,
        214 => I64x2Eq, 215 => I64x2Ne, 216 => I64x2LtS, 217 => I64x2GtS, 218 => I64x2LeS, 219 => I64x2GeS,
        220 => I64x2ExtmulLowI32x4S, 221 => I64x2ExtmulHighI32x4S,
        222 => I64x2ExtmulLowI32x4U, 223 => I64x2ExtmulHighI32x4U,
        224 => F32x4Abs, 225 => F32x4Neg, 227 => F32x4Sqrt,
        228 => F32x4Add, 229 => F32x4Sub, 230 => F32x4Mul, 231 => F32x4Div,
        232 => F32x4Min, 233 => F32x4Max, 234 => F32x4Pmin, 235 => F32x4Pmax,
        236 => F64x2Abs, 237 => F64x2Neg, 239 => F64x2Sqrt,
        240 => F64x2Add, 241 => F64x2Sub, 242 => F64x2Mul, 243 => F64x2Div,
        244 => F64x2Min, 245 => F64x2Max, 246 => F64x2Pmin, 247 => F64x2Pmax,
        248 => I32x4TruncSatF32x4S, 249 => I32x4TruncSatF32x4U,
        250 => F32x4ConvertI32x4S, 251 => F32x4ConvertI32x4U,
        252 => I32x4TruncSatF64x2SZero, 253 => I32x4TruncSatF64x2UZero,
        254 => F64x2ConvertLowI32x4S, 255 => F64x2ConvertLowI32x4U,
        _ => return Err(format!("Unsupported 0xFD SIMD sub-opcode {sub}")),
    })
}

pub(crate) fn validate_simd(
    op: &SimdOp,
    check_mem: &impl Fn(MemArg) -> Result<Limits, &'static str>,
    expect: &mut impl FnMut(ValType) -> Result<(), &'static str>,
) -> Result<Option<ValType>, &'static str> {
    use SimdOp::*;
    use ValType::*;
    let mut pushed = None;
    let mut push = |ty: ValType| pushed = Some(ty);
    let idx_ty = |m: Limits| if m.memory64 { I64 } else { I32 };
    match *op {
        V128Load(m) | V128Load8x8S(m) | V128Load8x8U(m) | V128Load16x4S(m) | V128Load16x4U(m)
        | V128Load32x2S(m) | V128Load32x2U(m) | V128Load8Splat(m) | V128Load16Splat(m)
        | V128Load32Splat(m) | V128Load64Splat(m) | V128Load32Zero(m) | V128Load64Zero(m) => {
            expect(idx_ty(check_mem(m)?))?;
            push(V128);
        }
        V128Store(m) => {
            let mem = check_mem(m)?;
            expect(V128)?;
            expect(idx_ty(mem))?;
        }
        V128Load8Lane(m, _) | V128Load16Lane(m, _) | V128Load32Lane(m, _)
        | V128Load64Lane(m, _) => {
            let mem = check_mem(m)?;
            expect(V128)?;
            expect(idx_ty(mem))?;
            push(V128);
        }
        V128Store8Lane(m, _) | V128Store16Lane(m, _) | V128Store32Lane(m, _)
        | V128Store64Lane(m, _) => {
            let mem = check_mem(m)?;
            expect(V128)?;
            expect(idx_ty(mem))?;
        }
        V128Const(_) => push(V128),
        I8x16Splat | I16x8Splat | I32x4Splat => {
            expect(I32)?;
            push(V128);
        }
        I64x2Splat => {
            expect(I64)?;
            push(V128);
        }
        F32x4Splat => {
            expect(F32)?;
            push(V128);
        }
        F64x2Splat => {
            expect(F64)?;
            push(V128);
        }
        I8x16ExtractLaneS(_) | I8x16ExtractLaneU(_) | I16x8ExtractLaneS(_)
        | I16x8ExtractLaneU(_) | I32x4ExtractLane(_) => {
            expect(V128)?;
            push(I32);
        }
        I64x2ExtractLane(_) => {
            expect(V128)?;
            push(I64);
        }
        F32x4ExtractLane(_) => {
            expect(V128)?;
            push(F32);
        }
        F64x2ExtractLane(_) => {
            expect(V128)?;
            push(F64);
        }
        I8x16ReplaceLane(_) | I16x8ReplaceLane(_) | I32x4ReplaceLane(_) => {
            expect(I32)?;
            expect(V128)?;
            push(V128);
        }
        I64x2ReplaceLane(_) => {
            expect(I64)?;
            expect(V128)?;
            push(V128);
        }
        F32x4ReplaceLane(_) => {
            expect(F32)?;
            expect(V128)?;
            push(V128);
        }
        F64x2ReplaceLane(_) => {
            expect(F64)?;
            expect(V128)?;
            push(V128);
        }
        V128AnyTrue | I8x16AllTrue | I8x16Bitmask | I16x8AllTrue | I16x8Bitmask
        | I32x4AllTrue | I32x4Bitmask | I64x2AllTrue | I64x2Bitmask => {
            expect(V128)?;
            push(I32);
        }
        I8x16Shl | I8x16ShrS | I8x16ShrU | I16x8Shl | I16x8ShrS | I16x8ShrU
        | I32x4Shl | I32x4ShrS | I32x4ShrU | I64x2Shl | I64x2ShrS | I64x2ShrU => {
            expect(I32)?;
            expect(V128)?;
            push(V128);
        }
        V128Bitselect => {
            expect(V128)?;
            expect(V128)?;
            expect(V128)?;
            push(V128);
        }
        V128Not | I8x16Abs | I8x16Neg | I8x16Popcnt | I16x8ExtaddPairwiseI8x16S
        | I16x8ExtaddPairwiseI8x16U | I32x4ExtaddPairwiseI16x8S | I32x4ExtaddPairwiseI16x8U
        | I16x8Abs | I16x8Neg | I16x8ExtendLowI8x16S | I16x8ExtendHighI8x16S
        | I16x8ExtendLowI8x16U | I16x8ExtendHighI8x16U | I32x4Abs | I32x4Neg
        | I32x4ExtendLowI16x8S | I32x4ExtendHighI16x8S | I32x4ExtendLowI16x8U
        | I32x4ExtendHighI16x8U | I64x2Abs | I64x2Neg | I64x2ExtendLowI32x4S
        | I64x2ExtendHighI32x4S | I64x2ExtendLowI32x4U | I64x2ExtendHighI32x4U
        | F32x4Ceil | F32x4Floor | F32x4Trunc | F32x4Nearest | F32x4Abs | F32x4Neg | F32x4Sqrt
        | F64x2Ceil | F64x2Floor | F64x2Trunc | F64x2Nearest | F64x2Abs | F64x2Neg | F64x2Sqrt
        | I32x4TruncSatF32x4S | I32x4TruncSatF32x4U | F32x4ConvertI32x4S | F32x4ConvertI32x4U
        | I32x4TruncSatF64x2SZero | I32x4TruncSatF64x2UZero | F64x2ConvertLowI32x4S
        | F64x2ConvertLowI32x4U | F32x4DemoteF64x2Zero | F64x2PromoteLowF32x4 => {
            expect(V128)?;
            push(V128);
        }
        I8x16Shuffle(_) | I8x16Swizzle | V128And | V128AndNot | V128Or | V128Xor
        | I8x16Eq | I8x16Ne | I8x16LtS | I8x16LtU | I8x16GtS | I8x16GtU | I8x16LeS | I8x16LeU
        | I8x16GeS | I8x16GeU | I16x8Eq | I16x8Ne | I16x8LtS | I16x8LtU | I16x8GtS | I16x8GtU
        | I16x8LeS | I16x8LeU | I16x8GeS | I16x8GeU | I32x4Eq | I32x4Ne | I32x4LtS | I32x4LtU
        | I32x4GtS | I32x4GtU | I32x4LeS | I32x4LeU | I32x4GeS | I32x4GeU | I64x2Eq | I64x2Ne
        | I64x2LtS | I64x2GtS | I64x2LeS | I64x2GeS | F32x4Eq | F32x4Ne | F32x4Lt | F32x4Gt
        | F32x4Le | F32x4Ge | F64x2Eq | F64x2Ne | F64x2Lt | F64x2Gt | F64x2Le | F64x2Ge
        | I8x16NarrowI16x8S | I8x16NarrowI16x8U | I8x16Add | I8x16AddSatS | I8x16AddSatU
        | I8x16Sub | I8x16SubSatS | I8x16SubSatU | I8x16MinS | I8x16MinU | I8x16MaxS
        | I8x16MaxU | I8x16AvgrU | I16x8Q15mulrSatS | I16x8NarrowI32x4S | I16x8NarrowI32x4U
        | I16x8Add | I16x8AddSatS | I16x8AddSatU | I16x8Sub | I16x8SubSatS | I16x8SubSatU
        | I16x8Mul | I16x8MinS | I16x8MinU | I16x8MaxS | I16x8MaxU | I16x8AvgrU
        | I16x8ExtmulLowI8x16S | I16x8ExtmulHighI8x16S | I16x8ExtmulLowI8x16U
        | I16x8ExtmulHighI8x16U | I32x4Add | I32x4Sub | I32x4Mul | I32x4MinS | I32x4MinU
        | I32x4MaxS | I32x4MaxU | I32x4DotI16x8S | I32x4ExtmulLowI16x8S | I32x4ExtmulHighI16x8S
        | I32x4ExtmulLowI16x8U | I32x4ExtmulHighI16x8U | I64x2Add | I64x2Sub | I64x2Mul
        | I64x2ExtmulLowI32x4S | I64x2ExtmulHighI32x4S | I64x2ExtmulLowI32x4U
        | I64x2ExtmulHighI32x4U | F32x4Add | F32x4Sub | F32x4Mul | F32x4Div | F32x4Min
        | F32x4Max | F32x4Pmin | F32x4Pmax | F64x2Add | F64x2Sub | F64x2Mul | F64x2Div
        | F64x2Min | F64x2Max | F64x2Pmin | F64x2Pmax => {
            expect(V128)?;
            expect(V128)?;
            push(V128);
        }
    }
    Ok(pushed)
}

#[inline]
fn pop(stack: &mut Vec<WasmVal>) -> Result<WasmVal, String> {
    stack
        .pop()
        .ok_or_else(|| String::from("WebAssembly operand stack underflow"))
}

#[inline]
fn pop_v128(stack: &mut Vec<WasmVal>) -> Result<u128, String> {
    pop(stack)?.as_v128()
}

#[inline]
fn as_u8x16(v: u128) -> [u8; 16] {
    v.to_le_bytes()
}
#[inline]
fn from_u8x16(a: [u8; 16]) -> u128 {
    u128::from_le_bytes(a)
}

#[inline]
fn as_u16x8(v: u128) -> [u16; 8] {
    let b = v.to_le_bytes();
    std::array::from_fn(|i| u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]))
}
#[inline]
fn from_u16x8(a: [u16; 8]) -> u128 {
    let mut b = [0u8; 16];
    for (i, x) in a.iter().enumerate() {
        b[i * 2..i * 2 + 2].copy_from_slice(&x.to_le_bytes());
    }
    u128::from_le_bytes(b)
}

#[inline]
fn as_u32x4(v: u128) -> [u32; 4] {
    let b = v.to_le_bytes();
    std::array::from_fn(|i| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]))
}
#[inline]
fn from_u32x4(a: [u32; 4]) -> u128 {
    let mut b = [0u8; 16];
    for (i, x) in a.iter().enumerate() {
        b[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
    }
    u128::from_le_bytes(b)
}

#[inline]
fn as_u64x2(v: u128) -> [u64; 2] {
    [v as u64, (v >> 64) as u64]
}
#[inline]
fn from_u64x2(a: [u64; 2]) -> u128 {
    u128::from(a[0]) | (u128::from(a[1]) << 64)
}

#[inline]
fn as_f32x4(v: u128) -> [f32; 4] {
    let u = as_u32x4(v);
    std::array::from_fn(|i| f32::from_bits(u[i]))
}
#[inline]
fn from_f32x4(a: [f32; 4]) -> u128 {
    from_u32x4(std::array::from_fn(|i| a[i].to_bits()))
}

#[inline]
fn as_f64x2(v: u128) -> [f64; 2] {
    let u = as_u64x2(v);
    [f64::from_bits(u[0]), f64::from_bits(u[1])]
}
#[inline]
fn from_f64x2(a: [f64; 2]) -> u128 {
    from_u64x2([a[0].to_bits(), a[1].to_bits()])
}

#[inline]
fn wasm_min_f32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
        -0.0
    } else {
        a.min(b)
    }
}
#[inline]
fn wasm_max_f32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_positive() || b.is_sign_positive()) {
        0.0
    } else {
        a.max(b)
    }
}
#[inline]
fn wasm_min_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
        -0.0
    } else {
        a.min(b)
    }
}
#[inline]
fn wasm_max_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_positive() || b.is_sign_positive()) {
        0.0
    } else {
        a.max(b)
    }
}

#[inline]
fn mem_addr(mem: &WasmMemory, stack: &mut Vec<WasmVal>, offset: u64) -> Result<usize, String> {
    let base = if mem.memory64 {
        pop(stack)?.as_i64()? as u64
    } else {
        pop(stack)?.as_i32()? as u32 as u64
    };
    let addr = base
        .checked_add(offset)
        .ok_or("Wasm memory address overflow")?;
    usize::try_from(addr).map_err(|_| String::from("Wasm memory address overflow"))
}

pub(crate) fn exec_simd(
    op: &SimdOp,
    stack: &mut Vec<WasmVal>,
    memories: &[WasmMemory],
) -> Result<(), String> {
    use SimdOp::*;
    macro_rules! un_u8 { ($f:expr) => {{ let a = as_u8x16(pop_v128(stack)?); stack.push(WasmVal::V128(from_u8x16(std::array::from_fn(|i| $f(a[i]))))); }}; }
    macro_rules! bin_u8 { ($f:expr) => {{ let b = as_u8x16(pop_v128(stack)?); let a = as_u8x16(pop_v128(stack)?); stack.push(WasmVal::V128(from_u8x16(std::array::from_fn(|i| $f(a[i], b[i]))))); }}; }
    macro_rules! cmp_u8 { ($f:expr) => {{ let b = as_u8x16(pop_v128(stack)?); let a = as_u8x16(pop_v128(stack)?); stack.push(WasmVal::V128(from_u8x16(std::array::from_fn(|i| if $f(a[i], b[i]) { 0xFF } else { 0 })))); }}; }
    macro_rules! un_u16 { ($f:expr) => {{ let a = as_u16x8(pop_v128(stack)?); stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| $f(a[i]))))); }}; }
    macro_rules! bin_u16 { ($f:expr) => {{ let b = as_u16x8(pop_v128(stack)?); let a = as_u16x8(pop_v128(stack)?); stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| $f(a[i], b[i]))))); }}; }
    macro_rules! cmp_u16 { ($f:expr) => {{ let b = as_u16x8(pop_v128(stack)?); let a = as_u16x8(pop_v128(stack)?); stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| if $f(a[i], b[i]) { 0xFFFF } else { 0 })))); }}; }
    macro_rules! un_u32 { ($f:expr) => {{ let a = as_u32x4(pop_v128(stack)?); stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| $f(a[i]))))); }}; }
    macro_rules! bin_u32 { ($f:expr) => {{ let b = as_u32x4(pop_v128(stack)?); let a = as_u32x4(pop_v128(stack)?); stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| $f(a[i], b[i]))))); }}; }
    macro_rules! cmp_u32 { ($f:expr) => {{ let b = as_u32x4(pop_v128(stack)?); let a = as_u32x4(pop_v128(stack)?); stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| if $f(a[i], b[i]) { u32::MAX } else { 0 })))); }}; }
    macro_rules! un_u64 { ($f:expr) => {{ let a = as_u64x2(pop_v128(stack)?); stack.push(WasmVal::V128(from_u64x2(std::array::from_fn(|i| $f(a[i]))))); }}; }
    macro_rules! bin_u64 { ($f:expr) => {{ let b = as_u64x2(pop_v128(stack)?); let a = as_u64x2(pop_v128(stack)?); stack.push(WasmVal::V128(from_u64x2(std::array::from_fn(|i| $f(a[i], b[i]))))); }}; }
    macro_rules! cmp_u64 { ($f:expr) => {{ let b = as_u64x2(pop_v128(stack)?); let a = as_u64x2(pop_v128(stack)?); stack.push(WasmVal::V128(from_u64x2(std::array::from_fn(|i| if $f(a[i], b[i]) { u64::MAX } else { 0 })))); }}; }
    macro_rules! un_f32 { ($f:expr) => {{ let a = as_f32x4(pop_v128(stack)?); stack.push(WasmVal::V128(from_f32x4(std::array::from_fn(|i| $f(a[i]))))); }}; }
    macro_rules! bin_f32 { ($f:expr) => {{ let b = as_f32x4(pop_v128(stack)?); let a = as_f32x4(pop_v128(stack)?); stack.push(WasmVal::V128(from_f32x4(std::array::from_fn(|i| $f(a[i], b[i]))))); }}; }
    macro_rules! cmp_f32 { ($f:expr) => {{ let b = as_f32x4(pop_v128(stack)?); let a = as_f32x4(pop_v128(stack)?); stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| if $f(a[i], b[i]) { u32::MAX } else { 0 })))); }}; }
    macro_rules! un_f64 { ($f:expr) => {{ let a = as_f64x2(pop_v128(stack)?); stack.push(WasmVal::V128(from_f64x2(std::array::from_fn(|i| $f(a[i]))))); }}; }
    macro_rules! bin_f64 { ($f:expr) => {{ let b = as_f64x2(pop_v128(stack)?); let a = as_f64x2(pop_v128(stack)?); stack.push(WasmVal::V128(from_f64x2(std::array::from_fn(|i| $f(a[i], b[i]))))); }}; }
    macro_rules! cmp_f64 { ($f:expr) => {{ let b = as_f64x2(pop_v128(stack)?); let a = as_f64x2(pop_v128(stack)?); stack.push(WasmVal::V128(from_u64x2(std::array::from_fn(|i| if $f(a[i], b[i]) { u64::MAX } else { 0 })))); }}; }

    match *op {
        V128Load(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 16];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(u128::from_le_bytes(b)));
        }
        V128Load8x8S(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| (b[i] as i8) as i16 as u16))));
        }
        V128Load8x8U(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| b[i] as u16))));
        }
        V128Load16x4S(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| i16::from_le_bytes([b[i * 2], b[i * 2 + 1]]) as i32 as u32))));
        }
        V128Load16x4U(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]) as u32))));
        }
        V128Load32x2S(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(from_u64x2(std::array::from_fn(|i| i32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]) as i64 as u64))));
        }
        V128Load32x2U(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(from_u64x2(std::array::from_fn(|i| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]) as u64))));
        }
        V128Load8Splat(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 1];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(from_u8x16([b[0]; 16])));
        }
        V128Load16Splat(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 2];
            mem.read_bytes(addr, &mut b)?;
            let v = u16::from_le_bytes(b);
            stack.push(WasmVal::V128(from_u16x8([v; 8])));
        }
        V128Load32Splat(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 4];
            mem.read_bytes(addr, &mut b)?;
            let v = u32::from_le_bytes(b);
            stack.push(WasmVal::V128(from_u32x4([v; 4])));
        }
        V128Load64Splat(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            let v = u64::from_le_bytes(b);
            stack.push(WasmVal::V128(from_u64x2([v; 2])));
        }
        V128Load32Zero(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 4];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(u128::from(u32::from_le_bytes(b))));
        }
        V128Load64Zero(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            stack.push(WasmVal::V128(u128::from(u64::from_le_bytes(b))));
        }
        V128Store(m) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let v = pop_v128(stack)?;
            let addr = mem_addr(mem, stack, m.offset)?;
            mem.write_bytes(addr, &v.to_le_bytes())?;
        }
        V128Load8Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let mut a = as_u8x16(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 1];
            mem.read_bytes(addr, &mut b)?;
            a[l as usize] = b[0];
            stack.push(WasmVal::V128(from_u8x16(a)));
        }
        V128Load16Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let mut a = as_u16x8(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 2];
            mem.read_bytes(addr, &mut b)?;
            a[l as usize] = u16::from_le_bytes(b);
            stack.push(WasmVal::V128(from_u16x8(a)));
        }
        V128Load32Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let mut a = as_u32x4(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 4];
            mem.read_bytes(addr, &mut b)?;
            a[l as usize] = u32::from_le_bytes(b);
            stack.push(WasmVal::V128(from_u32x4(a)));
        }
        V128Load64Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let mut a = as_u64x2(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            let mut b = [0u8; 8];
            mem.read_bytes(addr, &mut b)?;
            a[l as usize] = u64::from_le_bytes(b);
            stack.push(WasmVal::V128(from_u64x2(a)));
        }
        V128Store8Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let a = as_u8x16(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            mem.write_bytes(addr, &[a[l as usize]])?;
        }
        V128Store16Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let a = as_u16x8(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            mem.write_bytes(addr, &a[l as usize].to_le_bytes())?;
        }
        V128Store32Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let a = as_u32x4(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            mem.write_bytes(addr, &a[l as usize].to_le_bytes())?;
        }
        V128Store64Lane(m, l) => {
            let mem = memories.get(m.mem_idx as usize).ok_or("No memory")?;
            let a = as_u64x2(pop_v128(stack)?);
            let addr = mem_addr(mem, stack, m.offset)?;
            mem.write_bytes(addr, &a[l as usize].to_le_bytes())?;
        }
        V128Const(b) => stack.push(WasmVal::V128(u128::from_le_bytes(b))),
        I8x16Shuffle(lanes) => {
            let b = as_u8x16(pop_v128(stack)?);
            let a = as_u8x16(pop_v128(stack)?);
            let out: [u8; 16] = std::array::from_fn(|i| {
                let idx = lanes[i] as usize;
                if idx < 16 { a[idx] } else { b[idx - 16] }
            });
            stack.push(WasmVal::V128(from_u8x16(out)));
        }
        I8x16Swizzle => {
            let b = as_u8x16(pop_v128(stack)?);
            let a = as_u8x16(pop_v128(stack)?);
            let out: [u8; 16] = std::array::from_fn(|i| {
                let idx = b[i] as usize;
                if idx < 16 { a[idx] } else { 0 }
            });
            stack.push(WasmVal::V128(from_u8x16(out)));
        }
        I8x16Splat => {
            let v = pop(stack)?.as_i32()? as u8;
            stack.push(WasmVal::V128(from_u8x16([v; 16])));
        }
        I16x8Splat => {
            let v = pop(stack)?.as_i32()? as u16;
            stack.push(WasmVal::V128(from_u16x8([v; 8])));
        }
        I32x4Splat => {
            let v = pop(stack)?.as_i32()? as u32;
            stack.push(WasmVal::V128(from_u32x4([v; 4])));
        }
        I64x2Splat => {
            let v = pop(stack)?.as_i64()? as u64;
            stack.push(WasmVal::V128(from_u64x2([v; 2])));
        }
        F32x4Splat => {
            let v = pop(stack)?.as_f32()?;
            stack.push(WasmVal::V128(from_f32x4([v; 4])));
        }
        F64x2Splat => {
            let v = pop(stack)?.as_f64()?;
            stack.push(WasmVal::V128(from_f64x2([v; 2])));
        }
        I8x16ExtractLaneS(l) => {
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::I32((a[l as usize] as i8) as i32));
        }
        I8x16ExtractLaneU(l) => {
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::I32(a[l as usize] as i32));
        }
        I8x16ReplaceLane(l) => {
            let val = pop(stack)?.as_i32()? as u8;
            let mut a = as_u8x16(pop_v128(stack)?);
            a[l as usize] = val;
            stack.push(WasmVal::V128(from_u8x16(a)));
        }
        I16x8ExtractLaneS(l) => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::I32((a[l as usize] as i16) as i32));
        }
        I16x8ExtractLaneU(l) => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::I32(a[l as usize] as i32));
        }
        I16x8ReplaceLane(l) => {
            let val = pop(stack)?.as_i32()? as u16;
            let mut a = as_u16x8(pop_v128(stack)?);
            a[l as usize] = val;
            stack.push(WasmVal::V128(from_u16x8(a)));
        }
        I32x4ExtractLane(l) => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::I32(a[l as usize] as i32));
        }
        I32x4ReplaceLane(l) => {
            let val = pop(stack)?.as_i32()? as u32;
            let mut a = as_u32x4(pop_v128(stack)?);
            a[l as usize] = val;
            stack.push(WasmVal::V128(from_u32x4(a)));
        }
        I64x2ExtractLane(l) => {
            let a = as_u64x2(pop_v128(stack)?);
            stack.push(WasmVal::I64(a[l as usize] as i64));
        }
        I64x2ReplaceLane(l) => {
            let val = pop(stack)?.as_i64()? as u64;
            let mut a = as_u64x2(pop_v128(stack)?);
            a[l as usize] = val;
            stack.push(WasmVal::V128(from_u64x2(a)));
        }
        F32x4ExtractLane(l) => {
            let a = as_f32x4(pop_v128(stack)?);
            stack.push(WasmVal::F32(a[l as usize]));
        }
        F32x4ReplaceLane(l) => {
            let val = pop(stack)?.as_f32()?;
            let mut a = as_f32x4(pop_v128(stack)?);
            a[l as usize] = val;
            stack.push(WasmVal::V128(from_f32x4(a)));
        }
        F64x2ExtractLane(l) => {
            let a = as_f64x2(pop_v128(stack)?);
            stack.push(WasmVal::F64(a[l as usize]));
        }
        F64x2ReplaceLane(l) => {
            let val = pop(stack)?.as_f64()?;
            let mut a = as_f64x2(pop_v128(stack)?);
            a[l as usize] = val;
            stack.push(WasmVal::V128(from_f64x2(a)));
        }
        // Comparisons
        I8x16Eq => cmp_u8!(|a, b| a == b),
        I8x16Ne => cmp_u8!(|a, b| a != b),
        I8x16LtS => cmp_u8!(|a, b| (a as i8) < (b as i8)),
        I8x16LtU => cmp_u8!(|a, b| a < b),
        I8x16GtS => cmp_u8!(|a, b| (a as i8) > (b as i8)),
        I8x16GtU => cmp_u8!(|a, b| a > b),
        I8x16LeS => cmp_u8!(|a, b| (a as i8) <= (b as i8)),
        I8x16LeU => cmp_u8!(|a, b| a <= b),
        I8x16GeS => cmp_u8!(|a, b| (a as i8) >= (b as i8)),
        I8x16GeU => cmp_u8!(|a, b| a >= b),
        I16x8Eq => cmp_u16!(|a, b| a == b),
        I16x8Ne => cmp_u16!(|a, b| a != b),
        I16x8LtS => cmp_u16!(|a, b| (a as i16) < (b as i16)),
        I16x8LtU => cmp_u16!(|a, b| a < b),
        I16x8GtS => cmp_u16!(|a, b| (a as i16) > (b as i16)),
        I16x8GtU => cmp_u16!(|a, b| a > b),
        I16x8LeS => cmp_u16!(|a, b| (a as i16) <= (b as i16)),
        I16x8LeU => cmp_u16!(|a, b| a <= b),
        I16x8GeS => cmp_u16!(|a, b| (a as i16) >= (b as i16)),
        I16x8GeU => cmp_u16!(|a, b| a >= b),
        I32x4Eq => cmp_u32!(|a, b| a == b),
        I32x4Ne => cmp_u32!(|a, b| a != b),
        I32x4LtS => cmp_u32!(|a, b| (a as i32) < (b as i32)),
        I32x4LtU => cmp_u32!(|a, b| a < b),
        I32x4GtS => cmp_u32!(|a, b| (a as i32) > (b as i32)),
        I32x4GtU => cmp_u32!(|a, b| a > b),
        I32x4LeS => cmp_u32!(|a, b| (a as i32) <= (b as i32)),
        I32x4LeU => cmp_u32!(|a, b| a <= b),
        I32x4GeS => cmp_u32!(|a, b| (a as i32) >= (b as i32)),
        I32x4GeU => cmp_u32!(|a, b| a >= b),
        I64x2Eq => cmp_u64!(|a, b| a == b),
        I64x2Ne => cmp_u64!(|a, b| a != b),
        I64x2LtS => cmp_u64!(|a, b| (a as i64) < (b as i64)),
        I64x2GtS => cmp_u64!(|a, b| (a as i64) > (b as i64)),
        I64x2LeS => cmp_u64!(|a, b| (a as i64) <= (b as i64)),
        I64x2GeS => cmp_u64!(|a, b| (a as i64) >= (b as i64)),
        F32x4Eq => cmp_f32!(|a, b| a == b),
        F32x4Ne => cmp_f32!(|a, b| a != b),
        F32x4Lt => cmp_f32!(|a, b| a < b),
        F32x4Gt => cmp_f32!(|a, b| a > b),
        F32x4Le => cmp_f32!(|a, b| a <= b),
        F32x4Ge => cmp_f32!(|a, b| a >= b),
        F64x2Eq => cmp_f64!(|a, b| a == b),
        F64x2Ne => cmp_f64!(|a, b| a != b),
        F64x2Lt => cmp_f64!(|a, b| a < b),
        F64x2Gt => cmp_f64!(|a, b| a > b),
        F64x2Le => cmp_f64!(|a, b| a <= b),
        F64x2Ge => cmp_f64!(|a, b| a >= b),
        // Bitwise
        V128Not => {
            let a = pop_v128(stack)?;
            stack.push(WasmVal::V128(!a));
        }
        V128And => {
            let b = pop_v128(stack)?;
            let a = pop_v128(stack)?;
            stack.push(WasmVal::V128(a & b));
        }
        V128AndNot => {
            let b = pop_v128(stack)?;
            let a = pop_v128(stack)?;
            stack.push(WasmVal::V128(a & !b));
        }
        V128Or => {
            let b = pop_v128(stack)?;
            let a = pop_v128(stack)?;
            stack.push(WasmVal::V128(a | b));
        }
        V128Xor => {
            let b = pop_v128(stack)?;
            let a = pop_v128(stack)?;
            stack.push(WasmVal::V128(a ^ b));
        }
        V128Bitselect => {
            let c = pop_v128(stack)?;
            let b = pop_v128(stack)?;
            let a = pop_v128(stack)?;
            stack.push(WasmVal::V128((a & c) | (b & !c)));
        }
        V128AnyTrue => {
            let a = pop_v128(stack)?;
            stack.push(WasmVal::I32(i32::from(a != 0)));
        }
        // i8x16
        I8x16Abs => un_u8!(|x: u8| (x as i8).wrapping_abs() as u8),
        I8x16Neg => un_u8!(|x: u8| (x as i8).wrapping_neg() as u8),
        I8x16Popcnt => un_u8!(|x: u8| x.count_ones() as u8),
        I8x16AllTrue => {
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::I32(i32::from(a.iter().all(|&x| x != 0))));
        }
        I8x16Bitmask => {
            let a = as_u8x16(pop_v128(stack)?);
            let mut m = 0i32;
            for (i, &x) in a.iter().enumerate() {
                if (x & 0x80) != 0 {
                    m |= 1 << i;
                }
            }
            stack.push(WasmVal::I32(m));
        }
        I8x16NarrowI16x8S => {
            let b = as_u16x8(pop_v128(stack)?);
            let a = as_u16x8(pop_v128(stack)?);
            let out = std::array::from_fn(|i| {
                let v = if i < 8 { a[i] } else { b[i - 8] } as i16;
                v.clamp(i8::MIN as i16, i8::MAX as i16) as i8 as u8
            });
            stack.push(WasmVal::V128(from_u8x16(out)));
        }
        I8x16NarrowI16x8U => {
            let b = as_u16x8(pop_v128(stack)?);
            let a = as_u16x8(pop_v128(stack)?);
            let out = std::array::from_fn(|i| {
                let v = if i < 8 { a[i] } else { b[i - 8] } as i16;
                v.clamp(0, u8::MAX as i16) as u8
            });
            stack.push(WasmVal::V128(from_u8x16(out)));
        }
        I8x16Shl => {
            let s = (pop(stack)?.as_i32()? as u32) & 7;
            un_u8!(|x: u8| x << s);
        }
        I8x16ShrS => {
            let s = (pop(stack)?.as_i32()? as u32) & 7;
            un_u8!(|x: u8| ((x as i8) >> s) as u8);
        }
        I8x16ShrU => {
            let s = (pop(stack)?.as_i32()? as u32) & 7;
            un_u8!(|x: u8| x >> s);
        }
        I8x16Add => bin_u8!(u8::wrapping_add),
        I8x16AddSatS => bin_u8!(|a: u8, b: u8| (a as i8).saturating_add(b as i8) as u8),
        I8x16AddSatU => bin_u8!(u8::saturating_add),
        I8x16Sub => bin_u8!(u8::wrapping_sub),
        I8x16SubSatS => bin_u8!(|a: u8, b: u8| (a as i8).saturating_sub(b as i8) as u8),
        I8x16SubSatU => bin_u8!(u8::saturating_sub),
        I8x16MinS => bin_u8!(|a: u8, b: u8| (a as i8).min(b as i8) as u8),
        I8x16MinU => bin_u8!(u8::min),
        I8x16MaxS => bin_u8!(|a: u8, b: u8| (a as i8).max(b as i8) as u8),
        I8x16MaxU => bin_u8!(u8::max),
        I8x16AvgrU => bin_u8!(|a: u8, b: u8| ((u16::from(a) + u16::from(b) + 1) >> 1) as u8),
        // i16x8
        I16x8ExtaddPairwiseI8x16S => {
            let a = as_u8x16(pop_v128(stack)?);
            let out = std::array::from_fn(|i| {
                ((a[i * 2] as i8) as i16).wrapping_add((a[i * 2 + 1] as i8) as i16) as u16
            });
            stack.push(WasmVal::V128(from_u16x8(out)));
        }
        I16x8ExtaddPairwiseI8x16U => {
            let a = as_u8x16(pop_v128(stack)?);
            let out = std::array::from_fn(|i| u16::from(a[i * 2]) + u16::from(a[i * 2 + 1]));
            stack.push(WasmVal::V128(from_u16x8(out)));
        }
        I16x8Abs => un_u16!(|x: u16| (x as i16).wrapping_abs() as u16),
        I16x8Neg => un_u16!(|x: u16| (x as i16).wrapping_neg() as u16),
        I16x8Q15mulrSatS => bin_u16!(|a: u16, b: u16| {
            let prod = i32::from(a as i16) * i32::from(b as i16);
            ((prod + 0x4000) >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16 as u16
        }),
        I16x8AllTrue => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::I32(i32::from(a.iter().all(|&x| x != 0))));
        }
        I16x8Bitmask => {
            let a = as_u16x8(pop_v128(stack)?);
            let mut m = 0i32;
            for (i, &x) in a.iter().enumerate() {
                if (x & 0x8000) != 0 {
                    m |= 1 << i;
                }
            }
            stack.push(WasmVal::I32(m));
        }
        I16x8NarrowI32x4S => {
            let b = as_u32x4(pop_v128(stack)?);
            let a = as_u32x4(pop_v128(stack)?);
            let out = std::array::from_fn(|i| {
                let v = if i < 4 { a[i] } else { b[i - 4] } as i32;
                v.clamp(i16::MIN as i32, i16::MAX as i32) as i16 as u16
            });
            stack.push(WasmVal::V128(from_u16x8(out)));
        }
        I16x8NarrowI32x4U => {
            let b = as_u32x4(pop_v128(stack)?);
            let a = as_u32x4(pop_v128(stack)?);
            let out = std::array::from_fn(|i| {
                let v = if i < 4 { a[i] } else { b[i - 4] } as i32;
                v.clamp(0, u16::MAX as i32) as u16
            });
            stack.push(WasmVal::V128(from_u16x8(out)));
        }
        I16x8ExtendLowI8x16S => {
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| (a[i] as i8) as i16 as u16))));
        }
        I16x8ExtendHighI8x16S => {
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| (a[i + 8] as i8) as i16 as u16))));
        }
        I16x8ExtendLowI8x16U => {
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| u16::from(a[i])))));
        }
        I16x8ExtendHighI8x16U => {
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| u16::from(a[i + 8])))));
        }
        I16x8Shl => {
            let s = (pop(stack)?.as_i32()? as u32) & 15;
            un_u16!(|x: u16| x << s);
        }
        I16x8ShrS => {
            let s = (pop(stack)?.as_i32()? as u32) & 15;
            un_u16!(|x: u16| ((x as i16) >> s) as u16);
        }
        I16x8ShrU => {
            let s = (pop(stack)?.as_i32()? as u32) & 15;
            un_u16!(|x: u16| x >> s);
        }
        I16x8Add => bin_u16!(u16::wrapping_add),
        I16x8AddSatS => bin_u16!(|a: u16, b: u16| (a as i16).saturating_add(b as i16) as u16),
        I16x8AddSatU => bin_u16!(u16::saturating_add),
        I16x8Sub => bin_u16!(u16::wrapping_sub),
        I16x8SubSatS => bin_u16!(|a: u16, b: u16| (a as i16).saturating_sub(b as i16) as u16),
        I16x8SubSatU => bin_u16!(u16::saturating_sub),
        I16x8Mul => bin_u16!(u16::wrapping_mul),
        I16x8MinS => bin_u16!(|a: u16, b: u16| (a as i16).min(b as i16) as u16),
        I16x8MinU => bin_u16!(u16::min),
        I16x8MaxS => bin_u16!(|a: u16, b: u16| (a as i16).max(b as i16) as u16),
        I16x8MaxU => bin_u16!(u16::max),
        I16x8AvgrU => bin_u16!(|a: u16, b: u16| ((u32::from(a) + u32::from(b) + 1) >> 1) as u16),
        I16x8ExtmulLowI8x16S => {
            let b = as_u8x16(pop_v128(stack)?);
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| ((a[i] as i8) as i16).wrapping_mul((b[i] as i8) as i16) as u16))));
        }
        I16x8ExtmulHighI8x16S => {
            let b = as_u8x16(pop_v128(stack)?);
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| ((a[i + 8] as i8) as i16).wrapping_mul((b[i + 8] as i8) as i16) as u16))));
        }
        I16x8ExtmulLowI8x16U => {
            let b = as_u8x16(pop_v128(stack)?);
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| u16::from(a[i]) * u16::from(b[i])))));
        }
        I16x8ExtmulHighI8x16U => {
            let b = as_u8x16(pop_v128(stack)?);
            let a = as_u8x16(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u16x8(std::array::from_fn(|i| u16::from(a[i + 8]) * u16::from(b[i + 8])))));
        }
        // i32x4
        I32x4ExtaddPairwiseI16x8S => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| ((a[i * 2] as i16) as i32).wrapping_add((a[i * 2 + 1] as i16) as i32) as u32))));
        }
        I32x4ExtaddPairwiseI16x8U => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| u32::from(a[i * 2]) + u32::from(a[i * 2 + 1])))));
        }
        I32x4Abs => un_u32!(|x: u32| (x as i32).wrapping_abs() as u32),
        I32x4Neg => un_u32!(|x: u32| (x as i32).wrapping_neg() as u32),
        I32x4AllTrue => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::I32(i32::from(a.iter().all(|&x| x != 0))));
        }
        I32x4Bitmask => {
            let a = as_u32x4(pop_v128(stack)?);
            let mut m = 0i32;
            for (i, &x) in a.iter().enumerate() {
                if (x & 0x8000_0000) != 0 {
                    m |= 1 << i;
                }
            }
            stack.push(WasmVal::I32(m));
        }
        I32x4ExtendLowI16x8S => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| (a[i] as i16) as i32 as u32))));
        }
        I32x4ExtendHighI16x8S => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| (a[i + 4] as i16) as i32 as u32))));
        }
        I32x4ExtendLowI16x8U => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| u32::from(a[i])))));
        }
        I32x4ExtendHighI16x8U => {
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| u32::from(a[i + 4])))));
        }
        I32x4Shl => {
            let s = (pop(stack)?.as_i32()? as u32) & 31;
            un_u32!(|x: u32| x << s);
        }
        I32x4ShrS => {
            let s = (pop(stack)?.as_i32()? as u32) & 31;
            un_u32!(|x: u32| ((x as i32) >> s) as u32);
        }
        I32x4ShrU => {
            let s = (pop(stack)?.as_i32()? as u32) & 31;
            un_u32!(|x: u32| x >> s);
        }
        I32x4Add => bin_u32!(u32::wrapping_add),
        I32x4Sub => bin_u32!(u32::wrapping_sub),
        I32x4Mul => bin_u32!(u32::wrapping_mul),
        I32x4MinS => bin_u32!(|a: u32, b: u32| (a as i32).min(b as i32) as u32),
        I32x4MinU => bin_u32!(u32::min),
        I32x4MaxS => bin_u32!(|a: u32, b: u32| (a as i32).max(b as i32) as u32),
        I32x4MaxU => bin_u32!(u32::max),
        I32x4DotI16x8S => {
            let b = as_u16x8(pop_v128(stack)?);
            let a = as_u16x8(pop_v128(stack)?);
            let out = std::array::from_fn(|i| {
                let p0 = i32::from(a[i * 2] as i16).wrapping_mul(i32::from(b[i * 2] as i16));
                let p1 = i32::from(a[i * 2 + 1] as i16).wrapping_mul(i32::from(b[i * 2 + 1] as i16));
                p0.wrapping_add(p1) as u32
            });
            stack.push(WasmVal::V128(from_u32x4(out)));
        }
        I32x4ExtmulLowI16x8S => {
            let b = as_u16x8(pop_v128(stack)?);
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| i32::from(a[i] as i16).wrapping_mul(i32::from(b[i] as i16)) as u32))));
        }
        I32x4ExtmulHighI16x8S => {
            let b = as_u16x8(pop_v128(stack)?);
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| i32::from(a[i + 4] as i16).wrapping_mul(i32::from(b[i + 4] as i16)) as u32))));
        }
        I32x4ExtmulLowI16x8U => {
            let b = as_u16x8(pop_v128(stack)?);
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| u32::from(a[i]) * u32::from(b[i])))));
        }
        I32x4ExtmulHighI16x8U => {
            let b = as_u16x8(pop_v128(stack)?);
            let a = as_u16x8(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| u32::from(a[i + 4]) * u32::from(b[i + 4])))));
        }
        // i64x2
        I64x2Abs => un_u64!(|x: u64| (x as i64).wrapping_abs() as u64),
        I64x2Neg => un_u64!(|x: u64| (x as i64).wrapping_neg() as u64),
        I64x2AllTrue => {
            let a = as_u64x2(pop_v128(stack)?);
            stack.push(WasmVal::I32(i32::from(a[0] != 0 && a[1] != 0)));
        }
        I64x2Bitmask => {
            let a = as_u64x2(pop_v128(stack)?);
            let m = i32::from((a[0] >> 63) != 0) | (i32::from((a[1] >> 63) != 0) << 1);
            stack.push(WasmVal::I32(m));
        }
        I64x2ExtendLowI32x4S => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([(a[0] as i32) as i64 as u64, (a[1] as i32) as i64 as u64])));
        }
        I64x2ExtendHighI32x4S => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([(a[2] as i32) as i64 as u64, (a[3] as i32) as i64 as u64])));
        }
        I64x2ExtendLowI32x4U => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([u64::from(a[0]), u64::from(a[1])])));
        }
        I64x2ExtendHighI32x4U => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([u64::from(a[2]), u64::from(a[3])])));
        }
        I64x2Shl => {
            let s = (pop(stack)?.as_i32()? as u32) & 63;
            un_u64!(|x: u64| x << s);
        }
        I64x2ShrS => {
            let s = (pop(stack)?.as_i32()? as u32) & 63;
            un_u64!(|x: u64| ((x as i64) >> s) as u64);
        }
        I64x2ShrU => {
            let s = (pop(stack)?.as_i32()? as u32) & 63;
            un_u64!(|x: u64| x >> s);
        }
        I64x2Add => bin_u64!(u64::wrapping_add),
        I64x2Sub => bin_u64!(u64::wrapping_sub),
        I64x2Mul => bin_u64!(u64::wrapping_mul),
        I64x2ExtmulLowI32x4S => {
            let b = as_u32x4(pop_v128(stack)?);
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([
                i64::from(a[0] as i32).wrapping_mul(i64::from(b[0] as i32)) as u64,
                i64::from(a[1] as i32).wrapping_mul(i64::from(b[1] as i32)) as u64,
            ])));
        }
        I64x2ExtmulHighI32x4S => {
            let b = as_u32x4(pop_v128(stack)?);
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([
                i64::from(a[2] as i32).wrapping_mul(i64::from(b[2] as i32)) as u64,
                i64::from(a[3] as i32).wrapping_mul(i64::from(b[3] as i32)) as u64,
            ])));
        }
        I64x2ExtmulLowI32x4U => {
            let b = as_u32x4(pop_v128(stack)?);
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([
                u64::from(a[0]) * u64::from(b[0]),
                u64::from(a[1]) * u64::from(b[1]),
            ])));
        }
        I64x2ExtmulHighI32x4U => {
            let b = as_u32x4(pop_v128(stack)?);
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u64x2([
                u64::from(a[2]) * u64::from(b[2]),
                u64::from(a[3]) * u64::from(b[3]),
            ])));
        }
        // f32x4
        F32x4Ceil => un_f32!(f32::ceil),
        F32x4Floor => un_f32!(f32::floor),
        F32x4Trunc => un_f32!(f32::trunc),
        F32x4Nearest => un_f32!(f32::round_ties_even),
        F32x4Abs => un_f32!(f32::abs),
        F32x4Neg => un_f32!(|x: f32| -x),
        F32x4Sqrt => un_f32!(f32::sqrt),
        F32x4Add => bin_f32!(|a, b| a + b),
        F32x4Sub => bin_f32!(|a, b| a - b),
        F32x4Mul => bin_f32!(|a, b| a * b),
        F32x4Div => bin_f32!(|a, b| a / b),
        F32x4Min => bin_f32!(wasm_min_f32),
        F32x4Max => bin_f32!(wasm_max_f32),
        F32x4Pmin => bin_f32!(|a, b| if b < a { b } else { a }),
        F32x4Pmax => bin_f32!(|a, b| if a < b { b } else { a }),
        // f64x2
        F64x2Ceil => un_f64!(f64::ceil),
        F64x2Floor => un_f64!(f64::floor),
        F64x2Trunc => un_f64!(f64::trunc),
        F64x2Nearest => un_f64!(f64::round_ties_even),
        F64x2Abs => un_f64!(f64::abs),
        F64x2Neg => un_f64!(|x: f64| -x),
        F64x2Sqrt => un_f64!(f64::sqrt),
        F64x2Add => bin_f64!(|a, b| a + b),
        F64x2Sub => bin_f64!(|a, b| a - b),
        F64x2Mul => bin_f64!(|a, b| a * b),
        F64x2Div => bin_f64!(|a, b| a / b),
        F64x2Min => bin_f64!(wasm_min_f64),
        F64x2Max => bin_f64!(wasm_max_f64),
        F64x2Pmin => bin_f64!(|a, b| if b < a { b } else { a }),
        F64x2Pmax => bin_f64!(|a, b| if a < b { b } else { a }),
        // Conversions
        I32x4TruncSatF32x4S => {
            let a = as_f32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| (a[i] as i32) as u32))));
        }
        I32x4TruncSatF32x4U => {
            let a = as_f32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4(std::array::from_fn(|i| a[i] as u32))));
        }
        F32x4ConvertI32x4S => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_f32x4(std::array::from_fn(|i| (a[i] as i32) as f32))));
        }
        F32x4ConvertI32x4U => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_f32x4(std::array::from_fn(|i| a[i] as f32))));
        }
        I32x4TruncSatF64x2SZero => {
            let a = as_f64x2(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4([
                (a[0] as i32) as u32,
                (a[1] as i32) as u32,
                0,
                0,
            ])));
        }
        I32x4TruncSatF64x2UZero => {
            let a = as_f64x2(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_u32x4([a[0] as u32, a[1] as u32, 0, 0])));
        }
        F64x2ConvertLowI32x4S => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_f64x2([(a[0] as i32) as f64, (a[1] as i32) as f64])));
        }
        F64x2ConvertLowI32x4U => {
            let a = as_u32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_f64x2([a[0] as f64, a[1] as f64])));
        }
        F32x4DemoteF64x2Zero => {
            let a = as_f64x2(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_f32x4([a[0] as f32, a[1] as f32, 0.0, 0.0])));
        }
        F64x2PromoteLowF32x4 => {
            let a = as_f32x4(pop_v128(stack)?);
            stack.push(WasmVal::V128(from_f64x2([a[0] as f64, a[1] as f64])));
        }
    }
    Ok(())
}
