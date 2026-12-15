//! CSS Flexbox §8 and §9.4. Distances here are measured from flex-start
//! in document order. Converting them to physical positions at placement
//! time preserves the order of line breaks and the painting order.
use super::*;

#[derive(Default)]
pub(super) struct Space {
    pub start: f32,
    pub between: f32,
    pub stretch: f32,
}

pub(super) fn distribute(
    value: JustifyContent,
    free: f32,
    count: usize,
    reversed: bool,
    cross: bool,
) -> Space {
    use JustifyContent::*;
    let mut result = Space::default();
    if count == 0 {
        return result;
    }
    let positive = free.max(0.);
    match value {
        Normal | Stretch if cross => result.stretch = positive / count as f32,
        FlexEnd => result.start = free,
        Start if reversed => result.start = free,
        End if !reversed => result.start = free,
        Center => result.start = free * 0.5,
        SpaceBetween if count > 1 => result.between = positive / (count - 1) as f32,
        SpaceAround => {
            result.between = positive / count as f32;
            result.start = result.between * 0.5;
        }
        SpaceEvenly => {
            result.between = positive / (count + 1) as f32;
            result.start = result.between;
        }
        _ => {}
    }
    result
}

pub(super) fn physical(reversed: bool, extent: f32, from_start: f32, length: f32) -> f32 {
    if reversed {
        extent - from_start - length
    } else {
        from_start
    }
}

// Auto margins are physical, including under wrap-reverse. An oversized
// box with an auto margin at the start overflows towards the end.
pub(super) fn cross_offset(
    align: AlignItems,
    room: f32,
    auto_before: bool,
    auto_after: bool,
    reversed: bool,
    baseline: f32,
) -> f32 {
    match (auto_before, auto_after) {
        (true, true) => room.max(0.) * 0.5,
        (true, false) => room.max(0.),
        (false, true) => 0.,
        _ => match align {
            AlignItems::Center => room * 0.5,
            AlignItems::Baseline => baseline,
            AlignItems::FlexEnd if !reversed => room,
            AlignItems::FlexStart | AlignItems::Stretch if reversed => room,
            _ => 0.,
        },
    }
}
