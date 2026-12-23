//! Opt-in process-wide coverage counters for the quick bytecode, enabled by
//! FERRUM_QUICK_COVERAGE=1. Call and decline counters are exact; step charges
//! are sampled from the budget slow path in 1024-charge quanta and attributed
//! to the innermost execution tier, so the disabled budget fast path gains
//! nothing and default runs stay bit for bit.
use super::profile::FallbackReason;
use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

const REASONS: usize = FallbackReason::ALL.len();
/// Charges represented by one slow-path sample: `check_budget` runs its
/// expensive half on every 1024th decrement.
const SAMPLE: u64 = 1024;
/// Two bits per active frame on the tier stack. Past the depth cap a frame
/// keeps the attribution of its enclosing tier instead of growing unbounded.
const TIER_BITS: u32 = 2;
const TIER_MASK: u64 = (1 << TIER_BITS) - 1;
const TIER_CAP: u64 = (u64::BITS / TIER_BITS - 1) as u64;
const TIER_BC: u64 = 1;
const TIER_AST: u64 = 2;

/// Tri-state latch for FERRUM_QUICK_COVERAGE: 0 = not read yet, 1 = known
/// disabled, 2 = known enabled. The known states keep the per-event fast
/// path down to a single relaxed load; without the latch every disabled
/// event would pay an environment lookup.
static ENABLED: AtomicU8 = AtomicU8::new(0);
static CALLS_BYTECODE: AtomicU64 = AtomicU64::new(0);
static CALLS_INTERPRETED: AtomicU64 = AtomicU64::new(0);
static STEPS_BYTECODE: AtomicU64 = AtomicU64::new(0);
static STEPS_AST: AtomicU64 = AtomicU64::new(0);
static STEPS_OTHER: AtomicU64 = AtomicU64::new(0);
static INTERPRETED: [AtomicU64; REASONS] = init_reason_slots();
static REJECTED: [AtomicU64; REASONS] = init_reason_slots();

const fn init_reason_slots() -> [AtomicU64; REASONS] {
    [const { AtomicU64::new(0) }; REASONS]
}

thread_local! {
    static TIER: Cell<u64> = const { Cell::new(0) };
}

fn env_enabled() -> bool {
    match std::env::var("FERRUM_QUICK_COVERAGE") {
        Ok(value) => !matches!(value.as_str(), "" | "0" | "false" | "no"),
        Err(_) => false,
    }
}

/// Reads FERRUM_QUICK_COVERAGE once; the steady state is a single relaxed
/// load, so disabled runs pay nothing per event.
pub(crate) fn enabled() -> bool {
    match ENABLED.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = env_enabled();
            ENABLED.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

/// Public check for embedders deciding whether to print a summary.
pub fn coverage_enabled() -> bool {
    enabled()
}

/// Overrides the environment selection. Only the tests that bracket whole
/// workloads may call this; embedders use FERRUM_QUICK_COVERAGE.
#[cfg(test)]
pub(crate) fn set_enabled(on: bool) {
    ENABLED.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

pub(crate) fn note_rejected(reason: FallbackReason) {
    if enabled() {
        REJECTED[reason as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// Counts one bytecode dispatch and opens its tier in a single enabled
/// check: the dispatch loop costs one predictable branch when coverage is
/// off. Every `Program::run` invocation is exactly one bytecode call.
#[inline]
pub(crate) fn enter_bytecode_call() -> TierGuard {
    if !enabled() {
        return TierGuard::idle();
    }
    CALLS_BYTECODE.fetch_add(1, Ordering::Relaxed);
    TierGuard::push(TIER_BC)
}

/// Same single check for interpreted user dispatches; the dispatch reason
/// is computed only when coverage is on.
#[inline]
pub(crate) fn enter_interpreted_call(reason: impl FnOnce() -> FallbackReason) -> TierGuard {
    if !enabled() {
        return TierGuard::idle();
    }
    CALLS_INTERPRETED.fetch_add(1, Ordering::Relaxed);
    let reason = reason();
    INTERPRETED[reason as usize].fetch_add(1, Ordering::Relaxed);
    TierGuard::push(TIER_AST)
}

/// One budget slow-path hit stands for `SAMPLE` step charges of whichever
/// tier was innermost at that instant.
pub(crate) fn sample_charge() {
    if ENABLED.load(Ordering::Relaxed) != 2 {
        return;
    }
    let bucket = match TIER.with(|stack| stack.get() & TIER_MASK) {
        TIER_BC => &STEPS_BYTECODE,
        TIER_AST => &STEPS_AST,
        _ => &STEPS_OTHER,
    };
    bucket.fetch_add(SAMPLE, Ordering::Relaxed);
}

/// Attributes step charges to one execution until dropped. Cheap no-op
/// unless coverage is enabled; deeper than [`TIER_CAP`] frames inherit the
/// attribution of the frame that entered them.
pub(crate) struct TierGuard {
    pushed: bool,
    saved: u64,
}

impl TierGuard {
    fn idle() -> Self {
        Self {
            pushed: false,
            saved: 0,
        }
    }

    fn push(tier: u64) -> Self {
        TIER.with(|stack| {
            let current = stack.get();
            let depth = ((u64::BITS - current.leading_zeros()) / TIER_BITS) as u64;
            if depth >= TIER_CAP {
                return Self::idle();
            }
            stack.set(current << TIER_BITS | tier);
            Self {
                pushed: true,
                saved: current,
            }
        })
    }

    /// Marks plain script execution (not a counted call).
    pub(crate) fn interpreted() -> Self {
        if !enabled() {
            return Self::idle();
        }
        Self::push(TIER_AST)
    }
}

impl Drop for TierGuard {
    fn drop(&mut self) {
        if self.pushed {
            TIER.with(|stack| stack.set(self.saved));
        }
    }
}

/// Point-in-time copy of the counters. Taking a snapshot resets them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct QuickCoverage {
    pub calls_bytecode: u64,
    pub calls_interpreted: u64,
    /// Step charges of bytecode frames, in 1024-charge quanta.
    pub steps_bytecode: u64,
    pub steps_ast: u64,
    /// Charges with no JS frame above, e.g. module linking and global setup.
    pub steps_other: u64,
    /// Interpreted user calls by dispatch reason.
    pub interpreted_by_reason: [u64; REASONS],
    /// Compilation declines by reason.
    pub rejected_by_reason: [u64; REASONS],
}

impl QuickCoverage {
    pub fn steps_total(&self) -> u64 {
        self.steps_bytecode + self.steps_ast + self.steps_other
    }
}

pub fn take_coverage() -> QuickCoverage {
    let swap = |slot: &AtomicU64| slot.swap(0, Ordering::Relaxed);
    QuickCoverage {
        calls_bytecode: swap(&CALLS_BYTECODE),
        calls_interpreted: swap(&CALLS_INTERPRETED),
        steps_bytecode: swap(&STEPS_BYTECODE),
        steps_ast: swap(&STEPS_AST),
        steps_other: swap(&STEPS_OTHER),
        interpreted_by_reason: std::array::from_fn(|i| swap(&INTERPRETED[i])),
        rejected_by_reason: std::array::from_fn(|i| swap(&REJECTED[i])),
    }
}

/// Multi-line summary for embedder logs; zero reasons are omitted.
pub fn format_coverage(coverage: &QuickCoverage) -> String {
    let calls_total = coverage.calls_bytecode + coverage.calls_interpreted;
    let steps_total = coverage.steps_total();
    let share = |part: u64, total: u64| {
        if total > 0 {
            format!("{:.1}%", part as f64 * 100.0 / total as f64)
        } else {
            "n/a".to_string()
        }
    };
    let reasons = |counts: &[u64; REASONS]| {
        FallbackReason::ALL
            .iter()
            .zip(counts.iter())
            .filter(|(_, count)| **count > 0)
            .map(|(reason, count)| format!("{reason:?}={count}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut text = format!(
        "quick coverage: calls bytecode={} ({}) interpreted={}; steps(x{}) bytecode={} ({}) ast={} ({}) other={} ({})",
        coverage.calls_bytecode,
        share(coverage.calls_bytecode, calls_total),
        coverage.calls_interpreted,
        SAMPLE,
        coverage.steps_bytecode,
        share(coverage.steps_bytecode, steps_total),
        coverage.steps_ast,
        share(coverage.steps_ast, steps_total),
        coverage.steps_other,
        share(coverage.steps_other, steps_total),
    );
    let interpreted = reasons(&coverage.interpreted_by_reason);
    if !interpreted.is_empty() {
        text.push_str("\ninterpreted calls by reason: ");
        text.push_str(&interpreted);
    }
    let rejected = reasons(&coverage.rejected_by_reason);
    if !rejected.is_empty() {
        text.push_str("\ncompile declines by reason: ");
        text.push_str(&rejected);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reason_slot_count_matches_fallback_reasons() {
        assert_eq!(REASONS, FallbackReason::ALL.len());
    }

    #[test]
    fn shares_are_percentages_of_their_own_total() {
        let coverage = QuickCoverage {
            calls_bytecode: 3,
            calls_interpreted: 1,
            steps_bytecode: SAMPLE * 3,
            steps_ast: SAMPLE,
            steps_other: 0,
            ..Default::default()
        };
        let text = format_coverage(&coverage);
        assert!(text.contains("calls bytecode=3 (75.0%)"), "{text}");
        assert!(
            text.contains(&format!("ast={} (25.0%)", SAMPLE)),
            "{text}"
        );
    }

    #[test]
    fn tier_guards_restore_the_previous_stack() {
        // The enabled flag and the counters are process-wide: serialize
        // against the mode-dependent tests in `super::super::tests`.
        let _lock = crate::vm::quick::tests::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_enabled(true);
        let snapshot = || TIER.with(|stack| stack.get());
        assert_eq!(snapshot(), 0);
        {
            let _bc = TierGuard::push(TIER_BC);
            {
                let _ast = TierGuard::push(TIER_AST);
                assert_eq!(snapshot() & TIER_MASK, TIER_AST);
            }
            assert_eq!(snapshot() & TIER_MASK, TIER_BC);
        }
        assert_eq!(snapshot(), 0);
        set_enabled(false);
    }
}
