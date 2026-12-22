//! Portable register-bytecode interpreter generic over the value encoding.
//! This is the measurement and differential-testing core for stage 1 item 1:
//! the same instruction sequence runs over `JsVal` (24 B), `NanBox` (8 B,
//! NaN-boxing) and `TagPayload` (8 B, tag+payload), so the only variable is
//! the value representation itself. Dispatch cost is identical across all
//! three; nothing here touches platform-specific code.

use crate::v2::value::V2Value;

/// One register instruction. Opcode dispatch is the same for every encoding.
#[derive(Clone, Copy, Debug)]
pub enum Inst {
    /// `regs[dst] = consts[imm]` (a double constant).
    LoadConst { dst: u8, imm: u16 },
    /// `regs[dst] = imm` as an unboxed smi.
    LoadSmi { dst: u8, imm: i32 },
    Move { dst: u8, src: u8 },
    Add { dst: u8, a: u8, b: u8 },
    Mul { dst: u8, a: u8, b: u8 },
    /// Numeric `<`; the result is a boolean value.
    Lt { dst: u8, a: u8, b: u8 },
    Jmp { target: u16 },
    /// Jump when the condition register is falsy (bool, smi or double).
    JmpIfFalse { cond: u8, target: u16 },
    /// `regs[dst] = arrays[arr][regs[idx]]`; out-of-range reads `undefined`.
    LoadElem { dst: u8, arr: u8, idx: u8 },
    /// `regs[dst] = objects[regs[obj]][slot]`; slot is an inline property
    /// index, the shape-based layout of plan §2.2 in miniature.
    LoadField { dst: u8, obj: u8, slot: u16 },
    /// Stop and return the register value.
    Ret { src: u8 },
}

pub struct Program {
    pub code: Vec<Inst>,
    pub consts: Vec<f64>,
}

/// Execution state: register file, dense arrays, an object arena where each
/// object is a row of inline value slots, and the encoding context.
pub struct InterpState<V: V2Value> {
    pub regs: Vec<V>,
    pub arrays: Vec<Vec<V>>,
    pub objects: Vec<Vec<V>>,
    pub ctx: V::Ctx,
}

impl<V: V2Value> InterpState<V> {
    pub fn new(regs: usize) -> Self {
        Self {
            regs: vec![V::undefined(); regs],
            arrays: Vec::new(),
            objects: Vec::new(),
            ctx: V::Ctx::default(),
        }
    }
}

/// Decode a number value into an element index; `None` for non-integers.
#[inline]
fn value_index<V: V2Value>(v: V, ctx: &V::Ctx) -> Option<usize> {
    if let Some(i) = v.as_smi() {
        return usize::try_from(i).ok();
    }
    let f = v.as_f64(ctx)?;
    if f >= 0.0 && f < 9_007_199_254_740_992.0 && f.fract() == 0.0 {
        Some(f as usize)
    } else {
        None
    }
}

/// Run `program` against `st`, returning the `Ret` register value.
pub fn run<V: V2Value>(program: &Program, st: &mut InterpState<V>) -> V {
    let mut pc = 0usize;
    loop {
        match program.code[pc] {
            Inst::LoadConst { dst, imm } => {
                let c = program.consts[imm as usize];
                st.regs[dst as usize] = V::from_f64(c, &mut st.ctx);
                pc += 1;
            }
            Inst::LoadSmi { dst, imm } => {
                st.regs[dst as usize] = V::from_smi(imm);
                pc += 1;
            }
            Inst::Move { dst, src } => {
                st.regs[dst as usize] = st.regs[src as usize].clone();
                pc += 1;
            }
            Inst::Add { dst, a, b } => {
                let x = st.regs[a as usize].clone();
                let y = st.regs[b as usize].clone();
                st.regs[dst as usize] = x.add(y, &mut st.ctx);
                pc += 1;
            }
            Inst::Mul { dst, a, b } => {
                let x = st.regs[a as usize].clone();
                let y = st.regs[b as usize].clone();
                st.regs[dst as usize] = x.mul(y, &mut st.ctx);
                pc += 1;
            }
            Inst::Lt { dst, a, b } => {
                let x = st.regs[a as usize].clone();
                let y = st.regs[b as usize].clone();
                st.regs[dst as usize] = x.lt(y, &st.ctx);
                pc += 1;
            }
            Inst::Jmp { target } => pc = target as usize,
            Inst::JmpIfFalse { cond, target } => {
                let c = st.regs[cond as usize].clone();
                let falsy = if let Some(b) = c.as_bool() {
                    !b
                } else if let Some(i) = c.as_smi() {
                    i == 0
                } else if let Some(d) = c.as_f64(&st.ctx) {
                    d == 0.0 || d.is_nan()
                } else {
                    panic!("JmpIfFalse on non-boolean condition");
                };
                pc = if falsy { target as usize } else { pc + 1 };
            }
            Inst::LoadElem { dst, arr, idx } => {
                let iv = st.regs[idx as usize].clone();
                let i = value_index(iv, &st.ctx);
                let val = i
                    .and_then(|i| st.arrays[arr as usize].get(i))
                    .cloned()
                    .unwrap_or_else(|| V::undefined());
                st.regs[dst as usize] = val;
                pc += 1;
            }
            Inst::LoadField { dst, obj, slot } => {
                let ov = st.regs[obj as usize].clone();
                let val = ov
                    .as_object()
                    .and_then(|(i, _)| st.objects.get(i))
                    .and_then(|slots| slots.get(slot as usize))
                    .cloned()
                    .unwrap_or_else(|| V::undefined());
                st.regs[dst as usize] = val;
                pc += 1;
            }
            Inst::Ret { src } => return st.regs[src as usize].clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::JsVal;
    use crate::v2::{NanBox, TagPayload};

    /// Sum 1..=n with a smi counter and smi accumulator (pure fast path).
    /// regs: 0=acc, 1=i, 2=const 1, 3=cond, 4=n.
    fn smi_loop_program() -> Program {
        Program {
            code: vec![
                Inst::LoadSmi { dst: 0, imm: 0 },
                Inst::LoadSmi { dst: 1, imm: 0 },
                Inst::Add { dst: 0, a: 0, b: 2 },
                Inst::Add { dst: 1, a: 1, b: 2 },
                Inst::Lt { dst: 3, a: 1, b: 4 },
                Inst::JmpIfFalse { cond: 3, target: 7 },
                Inst::Jmp { target: 2 },
                Inst::Ret { src: 0 },
            ],
            consts: vec![],
        }
    }

    fn setup_smi_loop<V: V2Value>(n: i32) -> InterpState<V> {
        let mut st = InterpState::<V>::new(8);
        st.regs[2] = V::from_smi(1);
        st.regs[4] = V::from_smi(n);
        st
    }

    #[test]
    fn smi_loop_agrees_across_encodings() {
        let n = 1_000;
        let program = smi_loop_program();
        let expected = n as f64; // acc counts 1..=n

        let mut st = setup_smi_loop::<JsVal>(n);
        assert_eq!(run::<JsVal>(&program, &mut st).as_f64(&()), Some(expected));

        let mut st = setup_smi_loop::<NanBox>(n);
        let r = run::<NanBox>(&program, &mut st);
        assert_eq!(r.as_smi(), Some(n), "pure smi loop must stay in the smi domain");
        assert_eq!(r.as_f64(&()), Some(expected));

        let mut st = setup_smi_loop::<TagPayload>(n);
        let r = run::<TagPayload>(&program, &mut st);
        assert_eq!(r.as_smi(), Some(n));
        assert_eq!(r.as_f64(&st.ctx), Some(expected));
    }

    /// `x = x * 1.0000001 + i` over a double, with a smi counter.
    /// regs: 0=x, 1=i, 2=mul const, 3=cond, 4=n, 5=increment 1.
    fn setup_double_chain<V: V2Value>(iters: i32) -> (Program, InterpState<V>) {
        let mut st = InterpState::<V>::new(8);
        st.regs[2] = V::from_f64(1.000_000_1, &mut st.ctx);
        st.regs[4] = V::from_smi(iters);
        st.regs[5] = V::from_smi(1);
        let program = Program {
            code: vec![
                Inst::LoadConst { dst: 0, imm: 0 }, // x = 1.0
                Inst::LoadSmi { dst: 1, imm: 0 },
                Inst::Mul { dst: 0, a: 0, b: 2 },
                Inst::Add { dst: 0, a: 0, b: 1 },
                Inst::Add { dst: 1, a: 1, b: 5 },
                Inst::Lt { dst: 3, a: 1, b: 4 },
                Inst::JmpIfFalse { cond: 3, target: 8 },
                Inst::Jmp { target: 2 },
                Inst::Ret { src: 0 },
            ],
            consts: vec![1.0],
        };
        (program, st)
    }

    #[test]
    fn double_chain_agrees_across_encodings() {
        let iters = 10_000;
        let (program, mut st) = setup_double_chain::<JsVal>(iters);
        let expected = run::<JsVal>(&program, &mut st).as_f64(&()).unwrap().to_bits();

        let (program, mut st) = setup_double_chain::<NanBox>(iters);
        let r = run::<NanBox>(&program, &mut st);
        assert_eq!(r.as_f64(&()).unwrap().to_bits(), expected);

        let (program, mut st) = setup_double_chain::<TagPayload>(iters);
        let r = run::<TagPayload>(&program, &mut st);
        assert_eq!(r.as_f64(&st.ctx).unwrap().to_bits(), expected);
    }

    /// Array element loads and inline field loads with out-of-range fallbacks.
    fn setup_elem_field<V: V2Value>() -> (Program, InterpState<V>) {
        let mut st = InterpState::<V>::new(8);
        // Array [10.5, 20.5, 30.5]; object 0 with inline slots [1.5, 2.5, 3.5].
        let arr: Vec<V> = (1..=3)
            .map(|i| V::from_f64(i as f64 * 10.0 + 0.5, &mut st.ctx))
            .collect();
        st.arrays.push(arr);
        let slots: Vec<V> = (1..=3)
            .map(|i| V::from_f64(i as f64 + 0.5, &mut st.ctx))
            .collect();
        st.objects.push(slots);
        st.regs[5] = V::from_object(0, false);
        st.regs[6] = V::from_smi(1);
        // 0: r0 = arr[1] -> 20.5; 1: r1 = obj.slot0 -> 1.5; 2: r2 = arr[9] -> undefined
        // 3: r3 = r0 + r1 -> 22.0; 4: Ret r3
        let program = Program {
            code: vec![
                Inst::LoadElem { dst: 0, arr: 0, idx: 6 },
                Inst::LoadField { dst: 1, obj: 5, slot: 0 },
                Inst::LoadElem { dst: 2, arr: 0, idx: 6 },
                Inst::Add { dst: 3, a: 0, b: 1 },
                Inst::Ret { src: 3 },
            ],
            consts: vec![],
        };
        (program, st)
    }

    #[test]
    fn elem_and_field_agree_across_encodings() {
        let (p, mut st) = setup_elem_field::<JsVal>();
        assert_eq!(run::<JsVal>(&p, &mut st).as_f64(&()), Some(22.0));

        let (p, mut st) = setup_elem_field::<NanBox>();
        assert_eq!(run::<NanBox>(&p, &mut st).as_f64(&()), Some(22.0));

        let (p, mut st) = setup_elem_field::<TagPayload>();
        assert_eq!(run::<TagPayload>(&p, &mut st).as_f64(&st.ctx), Some(22.0));
    }

    #[test]
    fn out_of_range_elem_reads_undefined() {
        // An empty array plus an out-of-range index must yield `undefined`.
        let mut st = InterpState::<NanBox>::new(4);
        st.arrays.push(vec![]);
        st.regs[1] = NanBox::from_smi(5);
        let p = Program {
            code: vec![
                Inst::LoadElem { dst: 0, arr: 0, idx: 1 },
                Inst::Ret { src: 0 },
            ],
            consts: vec![],
        };
        assert!(run::<NanBox>(&p, &mut st).is_undefined());

        // Missing slot on the object row likewise.
        st.regs[1] = NanBox::from_object(0, false);
        let p = Program {
            code: vec![
                Inst::LoadField { dst: 0, obj: 1, slot: 9 },
                Inst::Ret { src: 0 },
            ],
            consts: vec![],
        };
        assert!(run::<NanBox>(&p, &mut st).is_undefined());
    }
}
