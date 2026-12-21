//! Fuse the straight-line test → indexed load → add → increment recurrence.
//! Each chunk has the VM's original cost, completion and interrupt boundary.
//! No generated code, pointers or buffer metadata are stored in the template.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Reduction {
    index: Reg,
    limit: Reg,
    inclusive: bool,
    increment: Reg,
    sum: Reg,
    mask: Option<Reg>,
}

#[cfg(test)]
thread_local! {
    pub(super) static FUSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Reduction {
    pub(super) fn detect(plan: &Plan<'_>) -> Option<Self> {
        if !plan.stores.is_empty() || plan.append.is_some() || plan.arrays.len() != 1 {
            return None;
        }
        let [
            Op::Arithmetic(test @ (JsBinOp::Lt | JsBinOp::Le), index, limit, pred),
            Op::Test(check),
            ref middle @ ..,
            Op::Read(0, key, value),
            Op::Arithmetic(JsBinOp::Add, sum, rhs, sum_next),
            Op::Arithmetic(JsBinOp::Add, counter, increment, index_next),
        ] = *plan.code.as_ref()
        else {
            return None;
        };
        if pred != check
            || counter != index
            || value != rhs
            || index == sum
            || !matches!(plan.completion, Completion::Number(reg) if reg == sum_next)
        {
            return None;
        }
        let invariant = |reg| reg != index && reg != sum;
        if !invariant(limit) || !invariant(increment) {
            return None;
        }
        let mask = match *middle {
            [] if index == key => None,
            [Op::Arithmetic(JsBinOp::BitAnd, cursor, mask, dst)]
                if cursor == index && dst == key && invariant(mask) =>
            {
                Some(mask)
            }
            _ => return None,
        };
        // Reject extra writes, swapped destinations and assignments to
        // the loop bound, increment or mask.
        let mut wrote_sum = false;
        let mut wrote_index = false;
        for slot in &plan.scalars {
            if slot.entry == slot.current {
                continue;
            }
            if slot.entry == index && slot.current == index_next {
                wrote_index = true;
            } else if slot.entry == sum && slot.current == sum_next {
                wrote_sum = true;
            } else {
                return None;
            }
        }
        (wrote_index && wrote_sum).then_some(Self {
            index,
            limit,
            inclusive: test == JsBinOp::Le,
            increment,
            sum,
            mask,
        })
    }

    pub(super) fn run(
        self,
        regs: &mut [f64; REGISTERS],
        array: &Sequence,
        bufs: &[BorrowedBuf<'_>],
        dense: Option<&[f64]>,
        budget: u64,
    ) -> Option<(u64, f64)> {
        // Keep the explicit portable-kernels build as the unfused reference.
        if ferrum_platform::js_kernels::is_portable_mode() {
            return None;
        }
        #[cfg(test)]
        if FORCE_PORTABLE_BYTECODE.with(|v| v.get()) {
            return None;
        }
        let whole = |reg: Reg| {
            let value = regs[reg as usize];
            (value == (value as u32) as f64).then_some(value as u32)
        };
        if whole(self.increment)? != 1 {
            return None;
        }
        let start = whole(self.index)? as u64;
        let end = whole(self.limit)? as u64 + u64::from(self.inclusive);
        let count = end.saturating_sub(start).min(budget);
        if count == 0 {
            return Some((0, 0.));
        }
        let (mut pos, span) = if let Some(reg) = self.mask {
            let mask = whole(reg)?;
            let period = mask.checked_add(1)?;
            if !period.is_power_of_two() || mask > i32::MAX as u32 {
                return None;
            }
            ((start as u32 & mask) as usize, period as usize)
        } else {
            (start as usize, usize::try_from(start + count).ok()?)
        };
        if span > array.length {
            return None;
        }
        let mut sum = regs[self.sum as usize];
        let mut left = count as usize;
        while left != 0 {
            let n = (span - pos).min(left);
            match &array.elements {
                Elements::Typed(
                    kind @ (TypedKind::Uint8 | TypedKind::Uint8Clamped | TypedKind::Uint32),
                    _,
                    base,
                    slot,
                ) => {
                    // Reassociation is exact only if even the largest possible
                    // intermediate sum remains an exactly representable integer.
                    let wide = *kind == TypedKind::Uint32;
                    let max = if wide { u32::MAX as f64 } else { 255. };
                    if sum.fract() != 0. || sum.abs() > 9007199254740991. - max * n as f64 {
                        return None;
                    }
                    let width = if wide { 4 } else { 1 };
                    let offset = base.checked_add(pos.checked_mul(width)?)?;
                    let bytes = bufs[*slot]
                        .as_slice()
                        .get(offset..offset.checked_add(width * n)?)?;
                    let part = if wide {
                        bytes
                            .chunks_exact(4)
                            .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as u64)
                            .sum()
                    } else {
                        ferrum_platform::js_kernels::sum_bytes(bytes)
                    };
                    sum += part as f64;
                }
                Elements::Dense(_) | Elements::Properties(_) => {
                    // Preserve each JS rounding point for arbitrary doubles.
                    for &v in &dense?[pos..pos + n] {
                        sum += v;
                    }
                }
                _ => return None,
            }
            pos = 0;
            left -= n;
        }
        // All checks passed. Neither a rejected chunk nor a failed read
        // changes any live register.
        regs[self.sum as usize] = sum;
        regs[self.index as usize] = (start + count) as f64;
        #[cfg(test)]
        FUSED.with(|c| c.set(c.get() + 1));
        Some((count, sum))
    }
}
