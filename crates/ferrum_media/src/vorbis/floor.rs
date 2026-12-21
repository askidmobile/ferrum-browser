//! Decode the floor 1 piecewise-linear envelope (Vorbis I §7).
use super::{Bits, Book, INVALID, LIMIT, Res, ilog};

#[derive(Debug)]
struct Class {
    dimensions: usize,
    bits: usize,
    master: Option<usize>,
    books: Vec<Option<usize>>,
}

#[derive(Debug)]
pub(super) struct Floor {
    partitions: Vec<usize>,
    classes: Vec<Class>,
    multiplier: usize,
    x: Vec<usize>,
    neighbours: Vec<(usize, usize)>,
    order: Vec<usize>,
}

fn predict(x0: usize, x1: usize, y0: i32, y1: i32, x: usize) -> i32 {
    y0 + ((x - x0) as i32 * (y1 - y0)) / (x1 - x0) as i32
}

impl Floor {
    pub fn parse(b: &mut Bits, books: usize) -> Res<Self> {
        if b.read(16)? != 1 {
            return Err("Unsupported Vorbis floor type".into());
        }
        let mut partitions = Vec::new();
        let mut count = 0;
        for _ in 0..b.read(5)? {
            let class = b.read(4)?;
            count = count.max(class + 1);
            partitions.push(class);
        }
        let mut classes = Vec::new();
        for _ in 0..count {
            let dimensions = b.read(3)? + 1;
            let bits = b.read(2)?;
            let master = if bits == 0 {
                None
            } else {
                Some(b.index(books)?)
            };
            let mut ids = Vec::new();
            for _ in 0..(1 << bits) {
                let id = b.read(8)?;
                if id > books {
                    return Err(INVALID.into());
                }
                ids.push(id.checked_sub(1));
            }
            classes.push(Class {
                dimensions,
                bits,
                master,
                books: ids,
            });
        }
        let multiplier = b.read(2)? + 1;
        let bits = b.read(4)?;
        let mut x = vec![0, 1 << bits];
        let mut neighbours = Vec::new();
        for &class in &partitions {
            for _ in 0..classes[class].dimensions {
                let value = b.read(bits)?;
                if x.len() >= 65 {
                    return Err(LIMIT.into());
                }
                if x.contains(&value) {
                    return Err("Duplicate Vorbis floor point".into());
                }
                let (mut low, mut high) = (0, 1);
                for (i, &v) in x.iter().enumerate() {
                    if x[low] < v && v < value {
                        low = i;
                    }
                    if x[high] > v && v > value {
                        high = i;
                    }
                }
                neighbours.push((low, high));
                x.push(value);
            }
        }
        let mut order = (0..x.len()).collect::<Vec<_>>();
        order.sort_unstable_by_key(|&i| x[i]);
        Ok(Self {
            partitions,
            classes,
            multiplier,
            x,
            neighbours,
            order,
        })
    }

    pub fn decode(
        &self,
        b: &mut Bits,
        books: &[Book],
        size: usize,
        gains: &[f32; 256],
    ) -> Res<Option<Vec<f32>>> {
        if !b.flag()? {
            return Ok(None);
        }
        let range = [256, 128, 86, 64][self.multiplier - 1];
        let bits = ilog(range - 1);
        let mut y = vec![b.read(bits)? as i32, b.read(bits)? as i32];
        let range = range as i32;
        if y[0] >= range || y[1] >= range {
            return Err(INVALID.into());
        }
        for &id in &self.partitions {
            let class = &self.classes[id];
            let mut selector = if let Some(book) = class.master {
                books[book].scalar(b)?
            } else {
                0
            };
            for _ in 0..class.dimensions {
                let k = selector & (class.books.len() - 1);
                let v = if let Some(book) = class.books[k] {
                    books[book].scalar(b)?
                } else {
                    0
                };
                y.push(v as i32);
                selector >>= class.bits;
            }
        }
        let mut active = vec![false; y.len()];
        active[..2].fill(true);
        for (p, &(low, high)) in self.neighbours.iter().enumerate() {
            let i = p + 2;
            let value = y[i];
            let base = predict(self.x[low], self.x[high], y[low], y[high], self.x[i]);
            let upper = range - base;
            if value != 0 {
                active[i] = true;
                active[low] = true;
                active[high] = true;
            }
            y[i] = if value >= 2 * upper.min(base) {
                if upper > base {
                    value
                } else {
                    range - value - 1
                }
            } else if value & 1 != 0 {
                base - (value + 1) / 2
            } else {
                base + value / 2
            };
            if y[i] < 0 || y[i] >= range {
                return Err(INVALID.into());
            }
        }
        let mut curve = vec![0f32; size];
        let mut prev = 0;
        let scaled = |i: usize| y[i] * self.multiplier as i32;
        for &next in &self.order[1..] {
            if !active[next] {
                continue;
            }
            for (x, gain) in curve
                .iter_mut()
                .enumerate()
                .take(self.x[next])
                .skip(self.x[prev])
            {
                let idx = predict(self.x[prev], self.x[next], scaled(prev), scaled(next), x);
                *gain = gains[idx as usize];
            }
            prev = next;
            if self.x[prev] >= size {
                return Ok(Some(curve));
            }
        }
        curve[self.x[prev]..].fill(gains[scaled(prev) as usize]);
        Ok(Some(curve))
    }
}
