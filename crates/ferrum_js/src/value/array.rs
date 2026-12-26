//! Compact storage for JS arrays.
//!
//! Small dense all-number arrays (the common result of numeric literals and
//! arithmetic helpers) keep up to four `f64` elements directly in the object
//! slot with no out-of-line allocation. Longer dense numeric arrays use a
//! `Vec<f64>` (8 bytes per element instead of 24 for `JsVal`); only arrays
//! containing strings, objects, holes, or mixed values fall back to
//! `Vec<JsVal>`. Every representation preserves exact JS value semantics
//! (`NaN`, `-0`, infinities included) and can be promoted in place when a
//! non-number or sparse index is written.

use super::JsVal;

#[derive(Debug, Clone)]
pub enum ArrayPayload {
    Inline0,
    Inline1(f64),
    Inline2([f64; 2]),
    Inline3([f64; 3]),
    Inline4([f64; 4]),
    Numbers(Vec<f64>),
    Values(Vec<JsVal>),
}

impl Default for ArrayPayload {
    #[inline]
    fn default() -> Self {
        Self::Inline0
    }
}

pub enum ArrayIter<'a> {
    Inline(std::slice::Iter<'a, f64>),
    Numbers(std::slice::Iter<'a, f64>),
    Values(std::slice::Iter<'a, JsVal>),
}

impl<'a> Iterator for ArrayIter<'a> {
    type Item = JsVal;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Inline(it) | Self::Numbers(it) => it.next().map(|&n| JsVal::Number(n)),
            Self::Values(it) => it.next().cloned(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Inline(it) | Self::Numbers(it) => it.size_hint(),
            Self::Values(it) => it.size_hint(),
        }
    }
}

impl DoubleEndedIterator for ArrayIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            Self::Inline(it) | Self::Numbers(it) => it.next_back().map(|&n| JsVal::Number(n)),
            Self::Values(it) => it.next_back().cloned(),
        }
    }
}

impl ExactSizeIterator for ArrayIter<'_> {}
impl std::iter::FusedIterator for ArrayIter<'_> {}

impl ArrayPayload {
    #[inline]
    fn from_inline_slice(nums: &[f64]) -> Self {
        match nums {
            [] => Self::Inline0,
            [a] => Self::Inline1(*a),
            [a, b] => Self::Inline2([*a, *b]),
            [a, b, c] => Self::Inline3([*a, *b, *c]),
            [a, b, c, d] => Self::Inline4([*a, *b, *c, *d]),
            _ => unreachable!("inline array payload holds at most four elements"),
        }
    }

    /// Builds the compactest representation for `values`. All-number dense
    /// arrays stay numeric; mixed or hole-bearing arrays keep `Vec<JsVal>`.
    pub fn from_values(values: Vec<JsVal>) -> Self {
        if values.is_empty() {
            return Self::Inline0;
        }
        let all_numbers = values.iter().all(|v| matches!(v, JsVal::Number(_)));
        if !all_numbers {
            return Self::Values(values);
        }
        if values.len() <= 4 {
            let mut buf = [0.0f64; 4];
            for (i, value) in values.iter().enumerate() {
                if let JsVal::Number(n) = value {
                    buf[i] = *n;
                }
            }
            Self::from_inline_slice(&buf[..values.len()])
        } else {
            Self::Numbers(
                values
                    .iter()
                    .map(|v| match v {
                        JsVal::Number(n) => *n,
                        _ => unreachable!(),
                    })
                    .collect(),
            )
        }
    }

    pub fn from_numbers(numbers: Vec<f64>) -> Self {
        if numbers.len() <= 4 {
            Self::from_inline_slice(&numbers)
        } else {
            Self::Numbers(numbers)
        }
    }

    /// Dense numeric payload holding `len` copies of `number` (used by `fill`
    /// on arrays such as `new Array(n)` before any element was stored).
    pub(crate) fn filled_number(len: usize, number: f64) -> Self {
        if len <= 4 {
            let buf = [number; 4];
            Self::from_inline_slice(&buf[..len])
        } else {
            Self::Numbers(vec![number; len])
        }
    }

    /// Converts a `Values` payload made only of numbers back into the compact
    /// numeric representation (for example after `structuredClone` restored
    /// the elements one by one). Callers must ensure the owning array's dense
    /// payload has no tracked holes or sparse tail; prop-table entries
    /// (expando or out-of-prefix properties) are stored separately and are
    /// unaffected by compaction.
    pub(crate) fn compact_numeric(&mut self) {
        let Self::Values(values) = self else {
            return;
        };
        let numbers = if values.is_empty() {
            Some(Vec::new())
        } else if values.iter().all(|v| matches!(v, JsVal::Number(_))) {
            Some(
                values
                    .iter()
                    .map(|v| match v {
                        JsVal::Number(n) => *n,
                        _ => unreachable!(),
                    })
                    .collect(),
            )
        } else {
            None
        };
        if let Some(numbers) = numbers {
            *self = Self::from_numbers(numbers);
        }
    }

    /// Replaces `count` elements at `start` with `insert`, keeping the compact
    /// numeric representation when the payload is numeric and every inserted
    /// value is a number. Returns `false` without modifying the payload when
    /// the caller must use the generic path (non-numeric payload/insertion or
    /// an out-of-range/overflowing range).
    pub(crate) fn splice_dense(&mut self, start: usize, count: usize, insert: &[JsVal]) -> bool {
        if !insert.iter().all(|v| matches!(v, JsVal::Number(_))) {
            return false;
        }
        let len = self.len();
        let Some(end) = start.checked_add(count) else {
            return false;
        };
        if self.numbers().is_none() || start > len || end > len {
            return false;
        }
        let Some(new_len) = len.checked_sub(count).and_then(|n| n.checked_add(insert.len()))
        else {
            return false;
        };
        let number = |value: &JsVal| match value {
            JsVal::Number(n) => *n,
            _ => unreachable!("insert was checked to hold only numbers"),
        };
        if new_len <= 4 {
            let nums = self.numbers().unwrap();
            let mut buf = [0.0f64; 4];
            buf[..start].copy_from_slice(&nums[..start]);
            for (i, value) in insert.iter().enumerate() {
                buf[start + i] = number(value);
            }
            buf[start + insert.len()..new_len].copy_from_slice(&nums[end..]);
            *self = Self::from_inline_slice(&buf[..new_len]);
            return true;
        }
        if let Self::Numbers(values) = self {
            values.splice(start..end, insert.iter().map(number));
            return true;
        }
        let nums = self.numbers().unwrap();
        let mut out = Vec::with_capacity(new_len);
        out.extend_from_slice(&nums[..start]);
        out.extend(insert.iter().map(number));
        out.extend_from_slice(&nums[end..]);
        *self = Self::Numbers(out);
        true
    }

    /// Copies a short numeric slice inline without allocating for lengths up to four.
    pub fn from_numbers_slice(numbers: &[f64]) -> Self {
        if numbers.len() <= 4 {
            Self::from_inline_slice(numbers)
        } else {
            Self::Numbers(numbers.to_vec())
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Inline0 => 0,
            Self::Inline1(_) => 1,
            Self::Inline2(_) => 2,
            Self::Inline3(_) => 3,
            Self::Inline4(_) => 4,
            Self::Numbers(v) => v.len(),
            Self::Values(v) => v.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn inline_slice(&self) -> Option<&[f64]> {
        match self {
            Self::Inline0 => Some(&[]),
            Self::Inline1(a) => Some(std::slice::from_ref(a)),
            Self::Inline2(a) => Some(a),
            Self::Inline3(a) => Some(a),
            Self::Inline4(a) => Some(a),
            _ => None,
        }
    }

    #[inline]
    fn inline_slice_mut(&mut self) -> Option<&mut [f64]> {
        match self {
            Self::Inline0 => Some(&mut []),
            Self::Inline1(a) => Some(std::slice::from_mut(a)),
            Self::Inline2(a) => Some(a),
            Self::Inline3(a) => Some(a),
            Self::Inline4(a) => Some(a),
            _ => None,
        }
    }

    /// Dense numeric view for inline and `Numbers` payloads.
    #[inline]
    pub fn numbers(&self) -> Option<&[f64]> {
        if let Some(inline) = self.inline_slice() {
            return Some(inline);
        }
        match self {
            Self::Numbers(v) => Some(v),
            _ => None,
        }
    }

    #[inline]
    fn numbers_mut(&mut self) -> Option<&mut [f64]> {
        if matches!(
            self,
            Self::Inline0
                | Self::Inline1(_)
                | Self::Inline2(_)
                | Self::Inline3(_)
                | Self::Inline4(_)
        ) {
            return self.inline_slice_mut();
        }
        match self {
            Self::Numbers(v) => Some(v),
            _ => None,
        }
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<JsVal> {
        if let Some(nums) = self.numbers() {
            return nums.get(index).map(|&n| JsVal::Number(n));
        }
        match self {
            Self::Values(v) => v.get(index).cloned(),
            _ => None,
        }
    }

    #[inline]
    pub fn get_number(&self, index: usize) -> Option<f64> {
        if let Some(nums) = self.numbers() {
            return nums.get(index).copied();
        }
        match self {
            Self::Values(v) => match v.get(index) {
                Some(JsVal::Number(n)) => Some(*n),
                _ => None,
            },
            _ => None,
        }
    }

    #[inline]
    pub fn iter(&self) -> ArrayIter<'_> {
        match self {
            Self::Inline0 => ArrayIter::Inline([].iter()),
            Self::Inline1(a) => ArrayIter::Inline(std::slice::from_ref(a).iter()),
            Self::Inline2(a) => ArrayIter::Inline(a.iter()),
            Self::Inline3(a) => ArrayIter::Inline(a.iter()),
            Self::Inline4(a) => ArrayIter::Inline(a.iter()),
            Self::Numbers(v) => ArrayIter::Numbers(v.iter()),
            Self::Values(v) => ArrayIter::Values(v.iter()),
        }
    }

    pub fn to_vec(&self) -> Vec<JsVal> {
        let mut out = Vec::with_capacity(self.len());
        match self {
            Self::Inline0 => {}
            Self::Inline1(a) => out.push(JsVal::Number(*a)),
            Self::Inline2(a) => out.extend(a.iter().map(|&n| JsVal::Number(n))),
            Self::Inline3(a) => out.extend(a.iter().map(|&n| JsVal::Number(n))),
            Self::Inline4(a) => out.extend(a.iter().map(|&n| JsVal::Number(n))),
            Self::Numbers(v) => out.extend(v.iter().map(|&n| JsVal::Number(n))),
            Self::Values(v) => out.extend(v.iter().cloned()),
        }
        out
    }

    pub fn into_vec(self) -> Vec<JsVal> {
        match self {
            Self::Inline0 => Vec::new(),
            Self::Inline1(a) => vec![JsVal::Number(a)],
            Self::Inline2(a) => a.iter().map(|&n| JsVal::Number(n)).collect(),
            Self::Inline3(a) => a.iter().map(|&n| JsVal::Number(n)).collect(),
            Self::Inline4(a) => a.iter().map(|&n| JsVal::Number(n)).collect(),
            Self::Numbers(v) => v.into_iter().map(JsVal::Number).collect(),
            Self::Values(v) => v,
        }
    }

    /// Out-of-line storage owned by this payload (inline values cost zero).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Numbers(v) => v.capacity() * std::mem::size_of::<f64>(),
            Self::Values(v) => v.capacity() * std::mem::size_of::<JsVal>(),
            _ => 0,
        }
    }

    /// Promotes the payload to `Values` if needed and returns its vector.
    pub fn as_vec_mut(&mut self) -> &mut Vec<JsVal> {
        if !matches!(self, Self::Values(_)) {
            let values = self.to_vec();
            *self = Self::Values(values);
        }
        match self {
            Self::Values(v) => v,
            _ => unreachable!(),
        }
    }

    #[inline]
    fn promote_to_values(&mut self) -> &mut Vec<JsVal> {
        self.as_vec_mut()
    }

    pub fn take(&mut self) -> Self {
        std::mem::replace(self, Self::Inline0)
    }

    pub fn set_value(&mut self, index: usize, value: JsVal) -> bool {
        if index >= self.len() {
            return false;
        }
        match value {
            JsVal::Number(n) => {
                if let Some(nums) = self.numbers_mut() {
                    nums[index] = n;
                    return true;
                }
                if let Self::Values(v) = self {
                    v[index] = JsVal::Number(n);
                    return true;
                }
                false
            }
            other => {
                self.promote_to_values()[index] = other;
                true
            }
        }
    }

    pub fn set_number(&mut self, index: usize, number: f64) -> bool {
        if index >= self.len() {
            return false;
        }
        if let Some(nums) = self.numbers_mut() {
            nums[index] = number;
            return true;
        }
        match self {
            Self::Values(v) => {
                v[index] = JsVal::Number(number);
                true
            }
            _ => false,
        }
    }

    pub fn push_value(&mut self, value: JsVal) {
        match value {
            JsVal::Number(n) => self.push_number(n),
            other => self.promote_to_values().push(other),
        }
    }

    pub fn push_number(&mut self, number: f64) {
        match self {
            Self::Inline0
            | Self::Inline1(_)
            | Self::Inline2(_)
            | Self::Inline3(_) => {
                let len = self.len();
                let mut buf = [0.0f64; 4];
                buf[..len].copy_from_slice(self.inline_slice().unwrap());
                buf[len] = number;
                *self = Self::from_inline_slice(&buf[..len + 1]);
            }
            Self::Inline4(a) => {
                let mut nums = Vec::with_capacity(5);
                nums.extend_from_slice(a);
                nums.push(number);
                *self = Self::Numbers(nums);
            }
            Self::Numbers(v) => v.push(number),
            Self::Values(v) => v.push(JsVal::Number(number)),
        }
    }

    pub fn resize(&mut self, new_len: usize, fill: JsVal) {
        if new_len < self.len() {
            self.truncate(new_len);
        } else if new_len > self.len() {
            self.promote_to_values().resize(new_len, fill);
        }
    }

    pub fn truncate(&mut self, new_len: usize) {
        if new_len >= self.len() {
            return;
        }
        let replacement = match self {
            Self::Values(v) => {
                v.truncate(new_len);
                v.is_empty().then_some(Self::Inline0)
            }
            Self::Numbers(v) => {
                v.truncate(new_len);
                (v.len() <= 4).then(|| Self::from_inline_slice(v.as_slice()))
            }
            _ => {
                let mut buf = [0.0f64; 4];
                buf[..new_len].copy_from_slice(&self.inline_slice().unwrap()[..new_len]);
                Some(Self::from_inline_slice(&buf[..new_len]))
            }
        };
        if let Some(next) = replacement {
            *self = next;
        }
    }

    pub fn fill(&mut self, start: usize, end: usize, value: JsVal) {
        if start >= end {
            return;
        }
        match value {
            JsVal::Number(n) => {
                if let Some(nums) = self.numbers_mut() {
                    nums[start..end].fill(n);
                    return;
                }
                self.as_vec_mut()[start..end].fill(JsVal::Number(n));
            }
            other => {
                self.promote_to_values()[start..end].fill(other);
            }
        }
    }

    pub fn reverse(&mut self) {
        if let Some(nums) = self.numbers_mut() {
            nums.reverse();
        } else if let Self::Values(v) = self {
            v.reverse();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(values: &[f64]) -> Vec<JsVal> {
        values.iter().map(|&n| JsVal::Number(n)).collect()
    }

    #[test]
    fn payload_fits_the_object_kind_budget() {
        assert!(std::mem::size_of::<ArrayPayload>() <= 40);
    }

    #[test]
    fn values_choose_inline_numbers_or_values_without_changing_payloads() {
        assert!(matches!(ArrayPayload::from_values(Vec::new()), ArrayPayload::Inline0));
        let inline = ArrayPayload::from_values(numbers(&[1.0, -0.0, f64::INFINITY, f64::NAN]));
        let ArrayPayload::Inline4(vals) = &inline else {
            panic!("four numbers must stay inline");
        };
        assert_eq!(vals[0], 1.0);
        assert_eq!(vals[1], 0.0);
        assert!(vals[1].is_sign_negative());
        assert!(vals[2].is_infinite() && vals[2].is_sign_positive());
        assert!(vals[3].is_nan());

        let heap = ArrayPayload::from_values(numbers(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]));
        let ArrayPayload::Numbers(nums) = &heap else {
            panic!("long numeric arrays must use Numbers");
        };
        assert_eq!(nums.len(), 6);
        assert_eq!(nums[5], 6.0);
        assert!(heap.heap_bytes() >= 6 * std::mem::size_of::<f64>());

        let mixed = ArrayPayload::from_values(vec![
            JsVal::Number(1.0),
            JsVal::str("mixed"),
            JsVal::Undefined,
        ]);
        assert!(matches!(mixed, ArrayPayload::Values(ref v) if v.len() == 3));
        assert!(mixed.heap_bytes() >= 3 * std::mem::size_of::<JsVal>());
        assert_eq!(mixed.get(1).unwrap().strict_eq(&JsVal::str("mixed")), true);
        assert!(mixed.get(7).is_none());
    }

    #[test]
    fn mutation_promotes_only_when_semantics_require_it() {
        let mut inline = ArrayPayload::from_numbers(vec![1.0, 2.0, 3.0, 4.0]);
        assert!(inline.set_number(2, 9.0));
        assert!(matches!(inline, ArrayPayload::Inline4([1.0, 2.0, 9.0, 4.0])));
        inline.reverse();
        assert!(matches!(inline, ArrayPayload::Inline4([4.0, 9.0, 2.0, 1.0])));
        inline.fill(1, 3, JsVal::Number(7.0));
        assert!(matches!(inline, ArrayPayload::Inline4([4.0, 7.0, 7.0, 1.0])));
        inline.truncate(2);
        assert!(matches!(inline, ArrayPayload::Inline2([4.0, 7.0])));
        assert_eq!(inline.iter().rev().collect::<Vec<_>>().len(), 2);

        inline.push_number(5.0);
        assert!(matches!(inline, ArrayPayload::Inline3([4.0, 7.0, 5.0])));
        inline.push_number(6.0);
        assert!(matches!(inline, ArrayPayload::Inline4([4.0, 7.0, 5.0, 6.0])));
        inline.push_number(7.0);
        let ArrayPayload::Numbers(nums) = &inline else {
            panic!("fifth element promotes to Numbers");
        };
        assert_eq!(nums, &[4.0, 7.0, 5.0, 6.0, 7.0]);

        inline.set_value(1, JsVal::str("x"));
        assert!(matches!(inline, ArrayPayload::Values(ref v) if v.len() == 5));
        assert_eq!(inline.get(1).unwrap().strict_eq(&JsVal::str("x")), true);
        assert_eq!(inline.get(0).unwrap().strict_eq(&JsVal::Number(4.0)), true);
        inline.push_value(JsVal::Bool(true));
        assert_eq!(inline.len(), 6);
        inline.resize(8, JsVal::Undefined);
        assert_eq!(inline.len(), 8);
        assert!(inline.get(7).unwrap().strict_eq(&JsVal::Undefined));
        inline.truncate(3);
        assert_eq!(inline.len(), 3);

        let mut take = ArrayPayload::from_numbers(vec![1.0, 2.0]);
        let moved = take.take();
        assert!(matches!(moved, ArrayPayload::Inline2(_)));
        assert!(matches!(take, ArrayPayload::Inline0));
        assert!(take.is_empty());
    }

    #[test]
    fn splice_fill_compaction_keep_compact_numeric_payloads() {
        let mut inline = ArrayPayload::from_numbers(vec![1.0, 2.0, 3.0, 4.0]);
        assert!(inline.splice_dense(1, 1, &[JsVal::Number(9.0)]));
        assert!(matches!(
            inline,
            ArrayPayload::Inline4([1.0, 9.0, 3.0, 4.0])
        ));
        assert!(inline.splice_dense(1, 2, &[]));
        assert!(matches!(inline, ArrayPayload::Inline2([1.0, 4.0])));
        assert!(!inline.splice_dense(0, 0, &[JsVal::Bool(true)]));
        assert!(matches!(inline, ArrayPayload::Inline2([1.0, 4.0])));

        let mut heap = ArrayPayload::from_numbers(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert!(heap.splice_dense(1, 1, &[JsVal::Number(9.0)]));
        assert!(matches!(
            heap,
            ArrayPayload::Numbers(ref v) if v == &[1.0, 9.0, 3.0, 4.0, 5.0, 6.0]
        ));
        assert!(heap.splice_dense(0, 3, &[]));
        assert!(matches!(heap, ArrayPayload::Inline3([4.0, 5.0, 6.0])));
        assert!(!heap.splice_dense(0, 0, &[JsVal::Undefined]));
        // Checked arithmetic rejects overflowing ranges without touching the payload.
        assert!(!heap.splice_dense(usize::MAX, 1, &[JsVal::Number(1.0)]));
        assert!(!heap.splice_dense(1, usize::MAX, &[]));
        assert!(!heap.splice_dense(1, usize::MAX, &[JsVal::Number(1.0)]));
        assert!(matches!(heap, ArrayPayload::Inline3([4.0, 5.0, 6.0])));

        let filled = ArrayPayload::filled_number(6, 0.0);
        assert!(matches!(
            filled,
            ArrayPayload::Numbers(ref v) if v.len() == 6 && v.iter().all(|&n| n == 0.0)
        ));
        let inline_filled = ArrayPayload::filled_number(3, 7.0);
        assert!(matches!(
            inline_filled,
            ArrayPayload::Inline3([7.0, 7.0, 7.0])
        ));

        let mut values = ArrayPayload::from_values(vec![
            JsVal::Number(1.0),
            JsVal::str("x"),
        ]);
        values.compact_numeric();
        assert!(matches!(values, ArrayPayload::Values(_)));
        let mut with_hole = ArrayPayload::from_values(vec![
            JsVal::Number(1.0),
            JsVal::Undefined,
            JsVal::Number(3.0),
        ]);
        with_hole.compact_numeric();
        assert!(matches!(with_hole, ArrayPayload::Values(_)));
        let mut numeric_values = ArrayPayload::Values(vec![
            JsVal::Number(1.0),
            JsVal::Number(2.0),
            JsVal::Number(3.0),
            JsVal::Number(4.0),
            JsVal::Number(5.0),
        ]);
        numeric_values.compact_numeric();
        assert!(matches!(
            numeric_values,
            ArrayPayload::Numbers(ref v) if v == &[1.0, 2.0, 3.0, 4.0, 5.0]
        ));

        let mut truncated = ArrayPayload::from_numbers(vec![1.0, 2.0, 3.0, 4.0, 5.0]);
        truncated.truncate(3);
        assert!(matches!(truncated, ArrayPayload::Inline3([1.0, 2.0, 3.0])));
        truncated.truncate(0);
        assert!(matches!(truncated, ArrayPayload::Inline0));
    }

    #[test]
    fn from_numbers_slice_copies_inline_prefix() {
        let inline = ArrayPayload::from_numbers_slice(&[1.0, 2.0, 3.0]);
        assert!(matches!(inline, ArrayPayload::Inline3([1.0, 2.0, 3.0])));
        let heap = ArrayPayload::from_numbers_slice(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert!(matches!(heap, ArrayPayload::Numbers(ref v) if v == &[1.0, 2.0, 3.0, 4.0, 5.0]));
        let as_vec = heap.clone().into_vec();
        assert_eq!(as_vec.len(), 5);
        assert!(as_vec[4].strict_eq(&JsVal::Number(5.0)));
    }
}
