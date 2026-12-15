//! Flex line sizing. Distribute space using inner sizes for the shrink
//! weights, freezing items that reach their minimum or maximum.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Size {
    pub base: f32,
    pub edges: f32,
    pub min: f32,
    pub max: f32,
    pub grow: f32,
    pub shrink: f32,
}

impl Size {
    pub fn hypothetical(self) -> f32 {
        self.base.min(self.max).max(self.min)
    }
    fn factor(self, grow: bool) -> f32 {
        if grow { self.grow } else { self.shrink }
    }
    fn weight(self, grow: bool) -> f64 {
        if grow {
            self.grow as f64
        } else {
            self.shrink as f64 * (self.base - self.edges).max(0.) as f64
        }
    }
}

pub(crate) fn resolve(items: &[Size], available: f32) -> Vec<f32> {
    let grow = items.iter().map(|s| s.hypothetical() as f64).sum::<f64>() < available as f64;
    let mut targets = Vec::with_capacity(items.len());
    let mut unfrozen = Vec::new();
    let mut initial = available as f64;
    for (i, &item) in items.iter().enumerate() {
        let hypothetical = item.hypothetical();
        let freeze = item.factor(grow) == 0.
            || (grow && item.base > hypothetical)
            || (!grow && item.base < hypothetical);
        let target = if freeze { hypothetical } else { item.base };
        targets.push(target);
        initial -= target as f64;
        if !freeze {
            unfrozen.push(i)
        }
    }
    let mut free = initial;
    // Each pass fixes at least one item. Keep the work bounded on
    // exceptionally long rows with many distinct limits.
    for _ in 0..items.len().min(128) {
        if unfrozen.is_empty() {
            break;
        }
        let mut sum = 0.;
        let mut weighted = 0.;
        for &i in &unfrozen {
            sum += items[i].factor(grow) as f64;
            weighted += items[i].weight(grow);
        }
        let mut space = free;
        if sum < 1. && (initial * sum).abs() < space.abs() {
            space = initial * sum
        }
        let ratio = if weighted > 0. { space / weighted } else { 0. };
        let mut violation = 0.;
        for &i in &unfrozen {
            let s = items[i];
            let raw = (s.base as f64 + s.weight(grow) * ratio) as f32;
            let target = raw.min(s.max).max(s.min);
            targets[i] = target;
            violation += (target - raw) as f64;
        }
        if violation.abs() < 1e-5 {
            break;
        }
        let before = unfrozen.len();
        unfrozen.retain(|&i| {
            let s = items[i];
            let raw = (s.base as f64 + s.weight(grow) * ratio) as f32;
            let delta = targets[i] - raw;
            if delta != 0. && delta.is_sign_positive() == violation.is_sign_positive() {
                free -= (targets[i] - s.base) as f64;
                false
            } else {
                true
            }
        });
        if before == unfrozen.len() {
            break;
        }
    }
    targets
}
#[cfg(test)]
mod tests {
    use super::*;
    fn auto(base: f32) -> Size {
        Size {
            base,
            edges: 0.,
            min: 0.,
            max: f32::INFINITY,
            grow: 1.,
            shrink: 1.,
        }
    }
    #[test]
    fn limits_redistribute_leftover_space() {
        assert_eq!(
            resolve(
                &[
                    Size {
                        min: 80.,
                        ..auto(100.)
                    },
                    auto(100.)
                ],
                120.
            ),
            vec![80., 40.]
        );
        assert_eq!(
            resolve(
                &[
                    Size {
                        max: 120.,
                        ..auto(100.)
                    },
                    auto(100.)
                ],
                300.
            ),
            vec![120., 180.]
        );
        assert_eq!(
            resolve(
                &[
                    Size {
                        edges: 50.,
                        ..auto(100.)
                    },
                    auto(100.)
                ],
                140.
            ),
            vec![80., 60.]
        );
        assert_eq!(
            resolve(
                &[Size {
                    grow: 0.25,
                    ..auto(100.)
                }],
                300.
            ),
            vec![150.]
        );
        assert_eq!(
            resolve(
                &[Size {
                    shrink: 0.25,
                    ..auto(100.)
                }],
                60.
            ),
            vec![90.]
        );
    }
}
