//! Inspect the prefix of an HEVC Annex B access unit. Each key chunk
//! must identify its own VPS, SPS and PPS before the first IRAP slice.

// Parameter identifiers and coded dimensions occur near the beginning
// of each RBSP. Never allocate according to a script-supplied NAL size.
struct Prefix {
    bytes: [u8; 160],
    len: usize,
    bit: usize,
}

impl Prefix {
    fn new(body: &[u8]) -> Self {
        let mut prefix = Self {
            bytes: [0; 160],
            len: 0,
            bit: 0,
        };
        let mut zeros = 0;
        for &b in body {
            if zeros == 2 && b == 3 {
                zeros = 0; // emulation_prevention_three_byte
                continue;
            }
            prefix.bytes[prefix.len] = b;
            prefix.len += 1;
            if prefix.len == prefix.bytes.len() {
                break;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        prefix
    }

    fn read(&mut self, n: usize) -> Option<u32> {
        if self.bit + n > self.len * 8 || n > 32 {
            return None;
        }
        let mut value = 0;
        for _ in 0..n {
            let bit = (self.bytes[self.bit / 8] >> (7 - self.bit % 8)) & 1;
            value = (value << 1) | u32::from(bit);
            self.bit += 1;
        }
        Some(value)
    }

    fn ue(&mut self) -> Option<u32> {
        for leading in 0..31 {
            if self.read(1)? != 0 {
                return Some((1 << leading) - 1 + self.read(leading)?);
            }
        }
        None
    }
}

// H.265 §7.3.2.2 and §7.3.3. Walk profile_tier_level including temporal
// sublayers, and exclude Main10, non-4:2:0 or non-8-bit sequences.
fn sequence(body: &[u8], videos: u16) -> Option<(usize, (u32, u32))> {
    let mut bits = Prefix::new(body);
    let vps = bits.read(4)?;
    let layers = bits.read(3)? as usize;
    if videos & (1 << vps) == 0 || layers > 6 {
        return None;
    }
    bits.read(1)?;
    let profile = bits.read(8)? as u8;
    bits.bit += 80; // compatibility flags and constraint indicator
    if !ferrum_media::hevc_main_profile(profile, bits.read(8)? as u8) {
        return None;
    }
    if layers != 0 {
        let flags = bits.read(16)?;
        for i in 0..layers {
            let pair = (flags >> (14 - i * 2)) & 3;
            if pair & 2 != 0 {
                bits.bit += 88;
            }
            if pair & 1 != 0 {
                bits.bit += 8;
            }
        }
    }
    let id = bits.ue()? as usize;
    if id >= 16 || bits.ue()? != 1 {
        return None;
    }
    let w = bits.ue()?;
    let h = bits.ue()?;
    if bits.read(1)? != 0 {
        let x = u64::from(bits.ue()?) + u64::from(bits.ue()?);
        let y = u64::from(bits.ue()?) + u64::from(bits.ue()?);
        if 2 * x >= u64::from(w) || 2 * y >= u64::from(h) {
            return None;
        }
    }
    if bits.ue()? != 0 || bits.ue()? != 0 {
        return None;
    }
    Some((id, (w, h)))
}

pub(super) fn key_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let first = data.iter().position(|&b| b != 0)?;
    if first < 2 || data[first] != 1 {
        return None;
    }
    let mut rest = &data[first + 1..];
    let mut videos = 0u16;
    let mut sequences = [None; 16];
    let mut pictures = [None; 64];
    let mut result = None;
    for _ in 0..8192 {
        let boundary = rest.windows(3).position(|p| p == [0, 0, 1]);
        let nal = &rest[..boundary.unwrap_or(rest.len())];
        // Only single-layer NALs with a non-zero temporal_id_plus1.
        if nal.len() < 3 || nal[0] & 0x81 != 0 || !(1..=7).contains(&nal[1]) {
            return None;
        }
        let body = &nal[2..];
        match nal[0] >> 1 {
            32 if body.len() >= 16 => videos |= 1 << (body[0] >> 4),
            33 => {
                let (id, size) = sequence(body, videos)?;
                sequences[id] = Some(size);
            }
            34 if body.len() >= 2 => {
                let mut bits = Prefix::new(body);
                let id = bits.ue()? as usize;
                let sps = bits.ue()? as usize;
                *pictures.get_mut(id)? = Some(sps);
            }
            16..=21 => {
                let mut bits = Prefix::new(body);
                let first_slice = bits.read(1)? != 0;
                if first_slice != result.is_none() {
                    return None;
                }
                bits.read(1)?; // no_output_of_prior_pics_flag
                let pps = bits.ue()? as usize;
                let sps = pictures.get(pps).copied().flatten()?;
                let size = sequences.get(sps).copied().flatten()?;
                if result.is_some_and(|prev| prev != size) {
                    return None;
                }
                result = Some(size);
            }
            35..=40 => {} // access unit delimiter, EOS, EOB, filler, SEI
            _ => return None,
        }
        let Some(end) = boundary else { return result };
        rest = &rest[end + 3..];
    }
    None
}
