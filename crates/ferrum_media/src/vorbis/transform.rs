//! A zero-padded positive-sign FFT computes the cosine sum for the IMDCT.
//! No forward-transform normalization is applied at the decoder.
use std::f64::consts::{FRAC_PI_2, PI};

#[derive(Clone, Copy, Debug, Default)]
struct Complex(f64, f64);
impl Complex {
    fn phase(t: f64) -> Self {
        let (s, c) = t.sin_cos();
        Self(c, s)
    }
    fn mul(self, other: Self) -> Self {
        Self(
            self.0 * other.0 - self.1 * other.1,
            self.0 * other.1 + self.1 * other.0,
        )
    }
}

#[derive(Debug)]
pub(super) struct Transform {
    twiddles: Vec<Complex>,
    pre: Vec<Complex>,
    post: Vec<Complex>,
    pub window: Vec<f32>,
}
impl Transform {
    pub fn new(n: usize) -> Self {
        let unit = PI / n as f64;
        let twiddles = (0..n / 2)
            .map(|k| Complex::phase(2.0 * k as f64 * unit))
            .collect();
        let pre = (0..n / 2)
            .map(|k| Complex::phase(k as f64 * unit))
            .collect();
        let post = (0..n)
            .map(|i| Complex::phase(((i + n / 4) as f64 + 0.5) * unit))
            .collect();
        let window = (0..n / 2)
            .map(|i| {
                let v = ((i as f64 + 0.5) * unit).sin();
                (FRAC_PI_2 * v * v).sin() as f32
            })
            .collect();
        Self {
            twiddles,
            pre,
            post,
            window,
        }
    }
    pub fn apply(&self, spectrum: &[f32]) -> Vec<f32> {
        let n = spectrum.len() * 2;
        let shift = usize::BITS - n.trailing_zeros();
        let mut data = vec![Complex::default(); n];
        for (k, &v) in spectrum.iter().enumerate() {
            let dst = k.reverse_bits() >> shift;
            data[dst] = Complex(v as f64, 0.).mul(self.pre[k]);
        }
        let mut span = 1;
        while span < n {
            let stride = n / (2 * span);
            for group in data.chunks_exact_mut(2 * span) {
                let (left, right) = group.split_at_mut(span);
                for (i, (a, b)) in left.iter_mut().zip(right).enumerate() {
                    let t = b.mul(self.twiddles[i * stride]);
                    *b = Complex(a.0 - t.0, a.1 - t.1);
                    a.0 += t.0;
                    a.1 += t.1;
                }
            }
            span *= 2;
        }
        self.post
            .iter()
            .enumerate()
            .map(|(i, &p)| data[(i + n / 4) % n].mul(p).0 as f32)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_imdct_matches_direct_cosine_sum() {
        for n in [64, 128, 256, 1024] {
            let t = Transform::new(n);
            let input = (0..n / 2)
                .map(|k| (k as f32 * 0.37).sin())
                .collect::<Vec<_>>();
            let result = t.apply(&input);
            for (i, &v) in result.iter().enumerate() {
                let reference = input
                    .iter()
                    .enumerate()
                    .map(|(k, &s)| {
                        let phase =
                            2. * PI / n as f64 * ((i + n / 4) as f64 + 0.5) * (k as f64 + 0.5);
                        phase.cos() * f64::from(s)
                    })
                    .sum::<f64>();
                assert!((f64::from(v) - reference).abs() < 0.00002);
            }
        }
    }
}
