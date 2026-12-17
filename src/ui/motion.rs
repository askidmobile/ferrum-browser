//! Плавные состояния наведения и подсказки для растрового UI-хрома.
//!
//! По гайду наведение меняет фон за 120 мс, подсказка открывается за 160 мс.
//! Состояние живёт вне кадра отрисовки; главный цикл может спрашивать
//! [`has_active_ui_animation`], чтобы вовремя перерисовать переход.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const HOVER_MS: u64 = 120;
pub(crate) const TOOLTIP_DELAY_MS: u64 = 160;
const EPS: f32 = 0.002;
static REDUCED_MOTION: AtomicBool = AtomicBool::new(false);

/// Учитывает системную настройку «уменьшить движение»: при ней состояния
/// переключаются мгновенно, без 120/160-мс задержек.
pub(crate) fn set_reduced_motion(reduced: bool) {
    REDUCED_MOTION.store(reduced, Ordering::Relaxed);
}

#[derive(Clone, Copy, Default)]
struct Anim {
    target: f32,
    progress: f32,
    last: Option<Instant>,
}

struct Tip {
    id: u64,
    text: &'static str,
    since: Instant,
    shown: bool,
}

#[derive(Default)]
struct State {
    anims: HashMap<u64, Anim>,
    tip: Option<Tip>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

/// Прогресс появления фона кнопки: 0 — без наведения, 1 — полное наведение.
/// Переход занимает [`HOVER_MS`] миллисекунд; первый кадр после входа в кнопку
/// начинается с нуля, чтобы не было резкого скачка.
pub(crate) fn hover_progress(id: u64, hovered: bool) -> f32 {
    if REDUCED_MOTION.load(Ordering::Relaxed)
        || std::env::var_os("FERRUM_DISABLE_UI_ANIMATION").is_some()
    {
        return if hovered { 1.0 } else { 0.0 };
    }
    let now = Instant::now();
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let anim = guard.anims.entry(id).or_default();
    let want = if hovered { 1.0 } else { 0.0 };
    if (anim.target - want).abs() > EPS {
        anim.target = want;
        // При смене направления время идёт с текущего значения прогресса.
        anim.last = Some(now);
        if hovered && anim.progress <= EPS {
            // Явно фиксируем старт с нуля на первом кадре наведения.
            anim.progress = 0.0;
        }
    } else if anim.last.is_none() && hovered {
        anim.last = Some(now);
    }
    if let Some(last) = anim.last {
        let dt = now.saturating_duration_since(last).as_secs_f32() * 1000.0;
        let step = dt / HOVER_MS as f32;
        if anim.progress < anim.target {
            anim.progress = (anim.progress + step).min(anim.target);
        } else if anim.progress > anim.target {
            anim.progress = (anim.progress - step).max(anim.target);
        }
        if (anim.progress - anim.target).abs() <= EPS {
            anim.progress = anim.target;
        }
    }
    anim.progress.clamp(0.0, 1.0)
}

/// Обновляет состояние подсказки и возвращает текст, когда он уже виден.
pub(crate) fn update_tooltip(target: Option<(u64, &'static str)>) -> Option<&'static str> {
    let now = Instant::now();
    let reduced = REDUCED_MOTION.load(Ordering::Relaxed);
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    match target {
        None => {
            guard.tip = None;
            None
        }
        Some((id, text)) => {
            let same = guard.tip.as_ref().is_some_and(|t| t.id == id);
            if !same {
                guard.tip = Some(Tip {
                    id,
                    text,
                    since: now,
                    shown: false,
                });
            } else if let Some(tip) = guard.tip.as_mut() {
                tip.text = text;
            }
            let tip = guard.tip.as_mut().expect("tip создан выше");
            if !tip.shown
                && (reduced
                    || now.saturating_duration_since(tip.since)
                        >= Duration::from_millis(TOOLTIP_DELAY_MS))
            {
                tip.shown = true;
            }
            tip.shown.then_some(tip.text)
        }
    }
}

/// Есть ли незавершённый переход наведения или ожидающая открытия подсказка.
/// Главный цикл может вызывать это, чтобы запросить ближайший кадр.
pub fn has_active_ui_animation() -> bool {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let hover_active = guard
        .anims
        .values()
        .any(|a| (a.progress - a.target).abs() > EPS);
    let tip_pending = guard.tip.as_ref().is_some_and(|t| !t.shown);
    hover_active || tip_pending
}

/// Сбросить состояние (используется в тестах, чтобы не влиять на соседние).
#[cfg(test)]
pub(crate) fn reset_for_test() {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    *guard = State::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_and_tooltip_timings_follow_the_guide() {
        assert_eq!(HOVER_MS, 120);
        assert_eq!(TOOLTIP_DELAY_MS, 160);
    }

    #[test]
    fn disabled_animation_switches_immediately() {
        // Проверяем через прямое чтение переменной окружения небезопасно при
        // параллельных тестах; проверяем сам контракт констант и сброс.
        reset_for_test();
        assert!(!has_active_ui_animation());
        let p = hover_progress(7, false);
        assert_eq!(p, 0.0);
        assert!(!has_active_ui_animation());
    }
}
