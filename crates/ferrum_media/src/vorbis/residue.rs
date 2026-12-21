//! Vorbis I §8. Residues 0 and 1 have one vector per audible channel.
//! Residue 2 treats the interleaved channels as one longer vector.
use super::{Bits, Book, INVALID, Res};

#[derive(Debug)]
pub(super) struct Residue {
    kind: usize,
    begin: usize,
    end: usize,
    partition: usize,
    class: usize,
    passes: Vec<[Option<usize>; 8]>,
    pass_count: usize,
}

impl Residue {
    pub fn parse(b: &mut Bits, books: &[Book]) -> Res<Self> {
        let kind = b.read(16)?;
        let begin = b.read(24)?;
        let end = b.read(24)?;
        if kind > 2 || end < begin {
            return Err(INVALID.into());
        }
        let partition = b.read(24)? + 1;
        let count = b.read(6)? + 1;
        let class = b.index(books.len())?;
        let dimensions = books[class].dimensions;
        if count
            .checked_pow(dimensions as u32)
            .is_none_or(|n| n > books[class].entries)
        {
            return Err("Invalid Vorbis residue classifier".into());
        }
        let mut flags = Vec::new();
        for _ in 0..count {
            let low = b.read(3)?;
            let high = if b.flag()? { b.read(5)? } else { 0 };
            flags.push((high << 3) | low);
        }
        let mut passes = Vec::new();
        let mut pass_count = 0;
        for mask in flags {
            let mut row = [None; 8];
            for (j, slot) in row.iter_mut().enumerate() {
                if mask & (1 << j) != 0 {
                    let id = b.index(books.len())?;
                    if !books[id].has_vectors() || !partition.is_multiple_of(books[id].dimensions) {
                        return Err("Invalid Vorbis residue vectors".into());
                    }
                    *slot = Some(id);
                    pass_count = pass_count.max(j + 1);
                }
            }
            passes.push(row);
        }
        Ok(Self {
            kind,
            begin,
            end,
            partition,
            class,
            passes,
            pass_count,
        })
    }

    pub fn decode(
        &self,
        b: &mut Bits,
        books: &[Book],
        channels: &[usize],
        enabled: &[bool],
        out: &mut [Vec<f32>],
    ) -> Res<()> {
        if !channels.iter().any(|&ch| enabled[ch]) {
            return Ok(());
        }
        let joint = self.kind == 2;
        let count = if joint { 1 } else { channels.len() };
        let max = out[0].len() * if joint { channels.len() } else { 1 };
        let parts = self.end.min(max).saturating_sub(self.begin) / self.partition;
        if parts == 0 {
            return Ok(());
        }
        let classifier = &books[self.class];
        let dim = classifier.dimensions;
        let mut classes = vec![vec![0; parts]; count];
        for pass in 0..self.pass_count {
            for group in (0..parts).step_by(dim) {
                if pass == 0 {
                    for (c, ids) in classes.iter_mut().enumerate() {
                        if !joint && !enabled[channels[c]] {
                            continue;
                        }
                        let mut v = classifier.scalar(b)?;
                        for part in (group..group + dim).rev() {
                            if part < parts {
                                ids[part] = v % self.passes.len();
                            }
                            v /= self.passes.len();
                        }
                    }
                }
                for part in group..(group + dim).min(parts) {
                    let begin = self.begin + part * self.partition;
                    for (c, ids) in classes.iter().enumerate() {
                        if !joint && !enabled[channels[c]] {
                            continue;
                        }
                        let Some(book) = self.passes[ids[part]][pass] else {
                            continue;
                        };
                        let book = &books[book];
                        let step = self.partition / book.dimensions;
                        for word in 0..step {
                            book.vector(b, |k, value| {
                                let offset = if self.kind == 0 {
                                    begin + word + k * step
                                } else {
                                    begin + word * book.dimensions + k
                                };
                                if joint {
                                    out[channels[offset % channels.len()]]
                                        [offset / channels.len()] += value;
                                } else {
                                    out[channels[c]][offset] += value;
                                }
                            })?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
