//! ISO base media files. Sample and chunk offsets are always checked
//! against this resource's media data. External data references and
//! protected sample entries are not accepted.
use super::*;

type Tag = [u8; 4];
fn u16_at(b: &[u8], at: usize) -> Res<u16> {
    Ok(u16::from_be_bytes(
        b.get(at..)
            .and_then(|s| s.first_chunk())
            .copied()
            .ok_or(INVALID)?,
    ))
}
fn u32_at(b: &[u8], at: usize) -> Res<u32> {
    Ok(u32::from_be_bytes(
        b.get(at..)
            .and_then(|s| s.first_chunk())
            .copied()
            .ok_or(INVALID)?,
    ))
}
fn u64_at(b: &[u8], at: usize) -> Res<u64> {
    Ok(u64::from_be_bytes(
        b.get(at..)
            .and_then(|s| s.first_chunk())
            .copied()
            .ok_or(INVALID)?,
    ))
}
fn get32(b: &mut &[u8]) -> Res<u32> {
    Ok(u32::from_be_bytes(take(b, 4)?.try_into().unwrap()))
}
fn get64(b: &mut &[u8]) -> Res<u64> {
    Ok(u64::from_be_bytes(take(b, 8)?.try_into().unwrap()))
}
fn box_header(b: &[u8], available: u64) -> Res<(Tag, u64, u64)> {
    let kind = b.get(4..8).ok_or(INVALID)?.try_into().unwrap();
    let (len, header) = match u32_at(b, 0)? {
        0 => (available, 8),
        1 => (u64_at(b, 8)?, 16),
        n => (n as u64, 8),
    };
    if len < header || len > available {
        return Err("Invalid MP4 box size".into());
    }
    Ok((kind, len, header))
}

#[derive(Copy, Clone)]
struct Atom<'a> {
    tag: Tag,
    data: &'a [u8],
}
impl<'a> Atom<'a> {
    fn optional(&self, tag: &Tag) -> Res<Option<Self>> {
        let mut result = None;
        for a in atoms(self.data)? {
            if &a.tag == tag && result.replace(a).is_some() {
                return Err("Duplicate MP4 box".into());
            }
        }
        Ok(result)
    }
    fn one(&self, tag: &Tag) -> Res<Self> {
        self.optional(tag)?
            .ok_or_else(|| format!("Missing MP4 box {}", String::from_utf8_lossy(tag)))
    }
}
fn atoms(mut b: &[u8]) -> Res<Vec<Atom<'_>>> {
    let mut v = Vec::new();
    while !b.is_empty() {
        if v.len() >= 8192 {
            return Err(LIMIT.into());
        }
        let (tag, size, h) = box_header(b, b.len() as u64)?;
        let data = &take(&mut b, size as usize)?[h as usize..];
        v.push(Atom { tag, data });
    }
    Ok(v)
}
fn first<'a>(data: &'a [u8], tag: &Tag) -> Res<Atom<'a>> {
    Atom {
        tag: *b"    ",
        data,
    }
    .one(tag)
}
fn count(b: &mut &[u8]) -> Res<usize> {
    let n = get32(b)? as usize;
    if n > MAX_ENTRIES {
        return Err(LIMIT.into());
    }
    Ok(n)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NalConfig {
    len: usize,
    sets: Vec<u8>,
    hevc: bool,
}
impl NalConfig {
    fn avc(config: &[u8]) -> Res<Self> {
        if config.first() != Some(&1) {
            return Err(INVALID.into());
        }
        let len = 1 + (config.get(4).ok_or(INVALID)? & 3) as usize;
        if len == 3 {
            return Err(INVALID.into());
        }
        let mut data = &config[5..];
        let mut sets = Vec::new();
        for kind in [7, 8] {
            let n = take(&mut data, 1)?[0] & if kind == 7 { 31 } else { 255 };
            for _ in 0..n {
                let size = u16_at(&data, 0)? as usize;
                take(&mut data, 2)?;
                let set = take(&mut data, size)?;
                if set.is_empty() || set[0] & 31 != kind || sets.len() + size > 128 * 1024 {
                    return Err(INVALID.into());
                }
                sets.extend_from_slice(&[0, 0, 0, 1]);
                sets.extend_from_slice(set);
            }
        }
        Ok(Self { len, sets, hevc: false })
    }

    // ISO/IEC 14496-15 HEVCDecoderConfigurationRecord. Only the Main
    // profile (8-bit, single-layer 4:2:0) goes through the NV12 path.
    fn hevc(mut data: &[u8], hvc1: bool) -> Res<Self> {
        let header = take(&mut data, 23)?;
        let len = 1 + usize::from(header[21] & 3);
        if header[0] != 1
            || !types::hevc_main_profile(header[1], header[12])
            || header[16] & 3 != 1
            || header[17] & 7 != 0
            || header[18] & 7 != 0
            || len == 3
        {
            return Err("Unsupported HEVC configuration".into());
        }
        let mut sets = Vec::new();
        let mut present = 0u8;
        for _ in 0..header[22] {
            let array = take(&mut data, 3)?;
            let kind = array[0] & 63;
            if !matches!(kind, 32..=34 | 39 | 40) {
                return Err("Unsupported HEVC configuration array".into());
            }
            let count = u16_at(array, 1)?;
            for _ in 0..count {
                let size = usize::from(u16_at(take(&mut data, 2)?, 0)?);
                let nal = take(&mut data, size)?;
                if !Self::hevc_unit(nal) || nal[0] >> 1 != kind {
                    return Err("Invalid HEVC configuration unit".into());
                }
                if sets.len() + size + 4 > 128 * 1024 {
                    return Err(LIMIT.into());
                }
                if kind <= 34 {
                    present |= 1 << (kind - 32);
                }
                sets.extend_from_slice(&[0, 0, 0, 1]);
                sets.extend_from_slice(nal);
            }
        }
        // hvc1 carries all parameter sets here. hev1 also permits
        // in-band VPS, SPS and PPS as part of the sample itself.
        if !data.is_empty() || (hvc1 && present != 7) {
            return Err("Invalid HEVC configuration".into());
        }
        Ok(Self { len, sets, hevc: true })
    }

    fn hevc_unit(unit: &[u8]) -> bool {
        // forbidden_zero_bit, nuh_layer_id == 0 and nuh_temporal_id_plus1 != 0
        unit.len() >= 3 && unit[0] & 0x81 == 0 && (1..=7).contains(&unit[1])
    }
    pub(super) fn annex_b(&self, mut data: &[u8], key: bool) -> Res<Vec<u8>> {
        let mut out = Vec::with_capacity(data.len() + self.sets.len());
        if key {
            out.extend_from_slice(&self.sets);
        }
        let mut nals = 0;
        while !data.is_empty() {
            let len = take(&mut data, self.len)?
                .iter()
                .fold(0usize, |v, &b| v * 256 + b as usize);
            let unit = take(&mut data, len)?;
            nals += 1;
            if unit.is_empty()
                || unit[0] & 128 != 0
                || self.hevc && !Self::hevc_unit(unit)
                || nals > 8192
                || out.len() + len + 4 > MAX_PACKET
            {
                return Err("Invalid video NAL unit".into());
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(unit);
        }
        Ok(out)
    }
}

#[test]
fn hevc_annex_b_rejects_bad_lengths_headers_and_profiles() {
    let mut config = vec![1, 1, 96, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 60, 0xf0, 0,
                          0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 3, 0];
    assert!(NalConfig::hevc(&config, true).is_err()); // missing hvc1 parameter sets
    let hev1 = NalConfig::hevc(&config, false).unwrap();
    let packet = [0, 0, 0, 3, 0x28, 1, 0x80];
    assert_eq!(hev1.annex_b(&packet, true).unwrap(), [0, 0, 0, 1, 0x28, 1, 0x80]);
    for size in 1..packet.len() {
        assert!(hev1.annex_b(&packet[..size], false).is_err());
    }
    for bad in [[0x80, 1], [0x28, 0], [0x29, 1], [0x28, 8]] {
        let mut corrupt = packet;
        corrupt[4..6].copy_from_slice(&bad);
        assert!(hev1.annex_b(&corrupt, true).is_err());
    }
    config[22] = 3;
    for ty in 32..=34 {
        config.extend([128 | ty, 0, 1, 0, 3, ty << 1, 1, 0x80]);
    }
    let hvc1 = NalConfig::hevc(&config, true).unwrap();
    assert_eq!(hvc1.annex_b(&packet, true).unwrap().len(), 28);
    assert_eq!(hvc1.annex_b(&packet, false).unwrap().len(), 7);
    for size in 0..config.len() {
        assert!(NalConfig::hevc(&config[..size], true).is_err());
    }
    for (index, value) in [(0, 2), (1, 2), (12, 99), (16, 2), (17, 2), (18, 2),
                           (21, 2), (23, 35), (28, 0x42)] {
        let mut bad = config.clone();
        bad[index] = value;
        assert!(NalConfig::hevc(&bad, true).is_err());
    }
}

// ES_Descriptor -> DecoderConfigDescriptor -> DecoderSpecificInfo.
fn descriptor<'a>(data: &mut &'a [u8], tag: u8) -> Res<&'a [u8]> {
    if take(data, 1)?[0] != tag {
        return Err("Unexpected MPEG-4 descriptor".into());
    }
    let mut size = 0usize;
    for _ in 0..4 {
        let b = take(data, 1)?[0];
        size = (size << 7) | (b & 127) as usize;
        if b & 128 == 0 {
            return take(data, size);
        }
    }
    Err(INVALID.into())
}
fn audio_config(mut esds: &[u8]) -> Res<Vec<u8>> {
    take(&mut esds, 4)?;
    let mut es = descriptor(&mut esds, 3)?;
    let flags = take(&mut es, 3)?[2];
    if flags & 128 != 0 {
        take(&mut es, 2)?;
    }
    if flags & 64 != 0 {
        return Err("External MP4 reference".into());
    }
    if flags & 32 != 0 {
        take(&mut es, 2)?;
    }
    let mut cfg = descriptor(&mut es, 4)?;
    if !matches!(take(&mut cfg, 13)?[0], 0x40 | 0x66..=0x68) {
        return Err("Unsupported audio object type".into());
    }
    let raw = descriptor(&mut cfg, 5)?;
    if !(2..=64).contains(&raw.len()) {
        return Err(INVALID.into());
    }
    Ok(raw.to_vec())
}
const RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

// ETSI TS 102 366, Annex F. The channel count in the sample entry is
// explicitly ignored. Decode the layout from acmod and lfeon in dac3.
const AC3_RATES: [u32; 3] = [48000, 44100, 32000];
const AC3_KBPS: [usize; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];
fn ac3_config(dac3: &[u8], sample_rate: u32) -> Res<Configuration> {
    let &[first, second, third] = dac3 else { return Err(INVALID.into()) };
    let rate = *AC3_RATES.get((first >> 6) as usize).ok_or(INVALID)?;
    let bsid = (first >> 1) & 31;
    let bitrate = ((second & 3) << 3) | (third >> 5);
    if bsid > 8 || bitrate as usize >= AC3_KBPS.len() || third & 31 != 0 || rate != sample_rate {
        return Err("Unsupported AC-3 configuration".into());
    }
    let mode = (second >> 3) & 7;
    let lfe = (second >> 2) & 1;
    let channels = [2, 1, 2, 3, 3, 4, 4, 5][mode as usize] + u16::from(lfe);
    Ok(Configuration::Ac3 { rate, channels })
}

pub(super) fn ac3_packet(mut data: Vec<u8>, dac3: &[u8]) -> Res<Vec<u8>> {
    // A sample is exactly one syncframe. The optional little-endian
    // representation swaps each 16-bit word, not the entire sample.
    if data.starts_with(&[0x77, 0x0b]) {
        for word in data.chunks_exact_mut(2) {
            word.swap(0, 1);
        }
    }
    if data.len() < 7 || !data.starts_with(&[0x0b, 0x77]) {
        return Err("Missing AC-3 syncword".into());
    }
    let fscod = data[4] >> 6;
    let rate = *AC3_RATES.get(fscod as usize).ok_or(INVALID)? as usize;
    let size_code = data[4] & 63;
    let bitrate = size_code >> 1;
    let kbps = *AC3_KBPS.get(bitrate as usize).ok_or(INVALID)?;
    let words = kbps * 96000 / rate + usize::from(fscod == 1 && size_code & 1 != 0);
    let mode = data[6] >> 5;
    // The optional cmixlev, surmixlev and dsurmod fields precede lfeon.
    let shift = [4, 4, 2, 2, 2, 0, 2, 0][mode as usize];
    let lfe = (data[6] >> shift) & 1;
    let fields = (u32::from(fscod) << 22)
        | (u32::from(data[5]) << 14)
        | (u32::from(mode) << 11)
        | (u32::from(lfe) << 10)
        | (u32::from(bitrate) << 5);
    if fields.to_be_bytes()[1..] != *dac3 || words * 2 != data.len() {
        return Err("Invalid AC-3 syncframe".into());
    }
    Ok(data)
}

#[test]
fn ac3_syncframe_must_match_dac3_and_sample_boundaries() {
    // AC-3 at 44.1 kHz, bsid 8, stereo, 192 kbit/s. The nominal bit rate
    // admits both 417 and 418 words per frame at this sample rate.
    let dac3 = [0x50, 0x11, 0x40];
    assert_eq!(ac3_config(&dac3, 44100).unwrap(), Configuration::Ac3 {
        rate: 44100, channels: 2,
    });
    assert!(ac3_config(&dac3, 48000).is_err());
    for bad in [[0xd0, 0x11, 0x40], [0x60, 0x11, 0x40], [0x50, 0x13, 0x40],
                [0x50, 0x11, 0x41]] {
        assert!(ac3_config(&bad, 44100).is_err());
    }
    let mut packet = vec![0u8; 834];
    packet[..7].copy_from_slice(&[0x0b, 0x77, 0, 0, 0x54, 0x40, 0x43]);
    assert_eq!(ac3_packet(packet.clone(), &dac3).unwrap(), packet);
    packet[4] |= 1;
    assert!(ac3_packet(packet.clone(), &dac3).is_err());
    packet.extend([0, 0]);
    let mut little = packet.clone();
    for word in little.chunks_exact_mut(2) {
        word.swap(0, 1);
    }
    assert_eq!(ac3_packet(little, &dac3).unwrap(), packet);
    for index in [0, 4, 5, 6] {
        let mut bad = packet.clone();
        bad[index] ^= 0x80;
        assert!(ac3_packet(bad, &dac3).is_err());
    }
}

fn sample_entry(id: u64, scale: u32, entry: Atom<'_>) -> Res<Option<Track>> {
    let b = entry.data;
    if u16_at(b, 6)? != 1 {
        return Err("Unsupported MP4 data reference".into());
    }
    let mut nals = None;
    let mut compressed_config = Vec::new();
    let cfg = match &entry.tag {
        b"avc1" | b"avc3" | b"hev1" | b"hvc1" | b"vp09" | b"av01" => {
            let cfg = b.get(78..).ok_or(INVALID)?;
            let codec = match &entry.tag {
                b"hev1" | b"hvc1" => {
                    nals = Some(NalConfig::hevc(first(cfg, b"hvcC")?.data, entry.tag == *b"hvc1")?);
                    Codec::Hevc
                }
                b"vp09" => Codec::Vp9,
                b"av01" => {
                    let info = first(cfg, b"av1C")?.data;
                    if info.len() < 4 || info.len() > 65536 || info[0] != 0x81 {
                        return Err(INVALID.into());
                    }
                    compressed_config = info[4..].to_vec();
                    Codec::Av1
                }
                _ => {
                    nals = Some(NalConfig::avc(first(cfg, b"avcC")?.data)?);
                    Codec::H264
                }
            };
            Configuration::Video {
                codec,
                width: u16_at(b, 24)? as u32,
                height: u16_at(b, 26)? as u32,
                fps_num: 30,
                fps_den: 1,
            }
        }
        b"mp4a" => {
            let start = match u16_at(b, 8)? {
                0 => 28,
                1 => 44,
                _ => return Err(INVALID.into()),
            };
            let config = audio_config(first(b.get(start..).ok_or(INVALID)?, b"esds")?.data)?;
            let freq = (config[0] & 7) * 2 + (config[1] >> 7);
            let rate = RATES
                .get(freq as usize)
                .copied()
                .unwrap_or(u16_at(b, 24)? as u32);
            let channels = ((config[1] >> 3) & 15) as u16;
            Configuration::Aac {
                config,
                rate,
                channels: if channels == 0 {
                    u16_at(b, 16)?
                } else {
                    channels
                },
            }
        }
        b"ac-3" => {
            if u16_at(b, 8)? != 0 {
                return Err(INVALID.into());
            }
            let dac3 = first(b.get(28..).ok_or(INVALID)?, b"dac3")?.data;
            let config = ac3_config(dac3, u16_at(b, 24)?.into())?;
            compressed_config.extend_from_slice(dac3);
            config
        }
        b"Opus" => Configuration::Opus {
            channels: u16_at(b, 16)?,
        },
        b"enca" | b"encv" => return Err("Encrypted media is unsupported".into()),
        _ => return Ok(None),
    };
    let mut t = Track::new(id, Encoding::Encoded(cfg), scale)?;
    t.initial.nals = nals.map(Arc::new);
    t.initial.compressed_config = compressed_config.into();
    Ok(Some(t))
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Defaults {
    pub(super) duration: u32,
    size: u32,
    flags: u32,
    decode_time: u64,
}

fn edit_offset(edts: Atom<'_>, movie_scale: u32, track_scale: u32) -> Res<i64> {
    let mut data = edts.one(b"elst")?.data;
    let large = take(&mut data, 4)?[0] == 1;
    let n = count(&mut data)?;
    let mut offset: i64 = 0;
    for _ in 0..n {
        let (duration, start) = if large {
            (get64(&mut data)?, get64(&mut data)? as i64)
        } else {
            (get32(&mut data)? as u64, get32(&mut data)? as i32 as i64)
        };
        if get32(&mut data)? != 65536 {
            return Err("Unsupported MP4 edit rate".into());
        }
        if start == -1 {
            offset = offset
                .checked_add(us(duration as i128, movie_scale)?)
                .ok_or(INVALID)?;
        } else {
            return Ok(offset - us(start as i128, track_scale)?);
        }
    }
    Ok(offset)
}

fn parse_track(trak: Atom<'_>, movie_scale: u32, total: u64) -> Res<Option<Track>> {
    let tk = trak.one(b"tkhd")?.data;
    let id = u32_at(tk, if tk.first() == Some(&1) { 20 } else { 12 })? as u64;
    let media = trak.one(b"mdia")?;
    let handler = media.one(b"hdlr")?.data.get(8..12).ok_or(INVALID)?;
    if !matches!(handler, b"vide" | b"soun") {
        return Ok(None);
    }
    let md = media.one(b"mdhd")?.data;
    let scale = u32_at(md, if md.first() == Some(&1) { 20 } else { 12 })?;
    let minf = media.one(b"minf")?;
    if let Some(d) = minf.optional(b"dinf")? {
        let refs = d.one(b"dref")?.data;
        let entries = atoms(refs.get(8..).ok_or(INVALID)?)?;
        if entries
            .first()
            .is_none_or(|a| a.tag != *b"url " || u32_at(a.data, 0).unwrap_or(0) & 1 == 0)
        {
            return Err("External MP4 data reference".into());
        }
    }
    let table = minf.one(b"stbl")?;
    let desc = table.one(b"stsd")?.data;
    let entries = atoms(desc.get(8..).ok_or(INVALID)?)?;
    if u32_at(desc, 4)? as usize != entries.len() || entries.is_empty() {
        return Err(INVALID.into());
    }
    let Some(mut track) = sample_entry(id, scale, entries[0])? else {
        return Ok(None);
    };
    if track.is_video() != (handler == b"vide") {
        return Err("Mismatched MP4 media type".into());
    }
    if let Some(edts) = trak.optional(b"edts")? {
        track.delay = edit_offset(edts, movie_scale, scale)?;
    }
    read_table(&mut track, table, total)?;
    Ok(Some(track))
}

fn entries(atom: Atom<'_>) -> Res<(&[u8], usize)> {
    let mut data = atom.data.get(4..).ok_or(INVALID)?;
    let n = count(&mut data)?;
    Ok((data, n))
}
fn read_table(t: &mut Track, table: Atom<'_>, total: u64) -> Res<()> {
    let Some(sz) = table.optional(b"stsz")? else {
        return if table.optional(b"stz2")?.is_some() {
            Err("Compact MP4 sample sizes unsupported".into())
        } else {
            Ok(())
        };
    };
    let mut sizes = sz.data.get(4..).ok_or(INVALID)?;
    let fixed = get32(&mut sizes)?;
    let n = count(&mut sizes)?;
    if n == 0 {
        return Ok(());
    }
    if fixed == 0 && sizes.len() != 4 * n {
        return Err(INVALID.into());
    }
    let (mut data, runs) = entries(table.one(b"stsc")?)?;
    let mut chunks = Vec::new();
    let (mut offsets, chunk_count, wide) = if let Some(a) = table.optional(b"co64")? {
        let (offsets, num) = entries(a)?;
        (offsets, num, true)
    } else {
        let (offsets, num) = entries(table.one(b"stco")?)?;
        (offsets, num, false)
    };
    if runs == 0 || chunk_count > n || runs > chunk_count {
        return Err(INVALID.into());
    }
    let mut last = 0;
    for _ in 0..runs {
        let first = count(&mut data)?;
        let samples = count(&mut data)?;
        if first <= last || first > chunk_count || samples == 0 || get32(&mut data)? != 1 {
            return Err("Invalid MP4 chunk map".into());
        }
        last = first;
        chunks.push((first, samples));
    }
    if chunks[0].0 != 1 {
        return Err(INVALID.into());
    }
    let mut run = 0;
    let sync = table.optional(b"stss")?;
    for chunk in 1..=chunk_count {
        if run + 1 < chunks.len() && chunks[run + 1].0 == chunk {
            run += 1;
        }
        let mut offset = if wide {
            get64(&mut offsets)?
        } else {
            get32(&mut offsets)? as u64
        };
        if chunks[run].1 > n - t.frames.len() {
            return Err(INVALID.into());
        }
        for _ in 0..chunks[run].1 {
            let size = if fixed == 0 {
                get32(&mut sizes)?
            } else {
                fixed
            };
            let f = Frame {
                description: 0,
                offset,
                size,
                key: sync.is_none(),
                pts: 0,
                duration: 0,
            };
            f.validate(total)?;
            t.frames.push(f);
            offset = offset.checked_add(size as u64).ok_or(INVALID)?;
        }
    }
    if t.frames.len() != n {
        return Err("Incomplete MP4 index".into());
    }
    if let Some(stss) = sync {
        let (mut b, keys) = entries(stss)?;
        if keys > n {
            return Err(INVALID.into());
        }
        for _ in 0..keys {
            let k = count(&mut b)?.checked_sub(1).ok_or(INVALID)?;
            t.frames.get_mut(k).ok_or(INVALID)?.key = true;
        }
    }

    let mut time = 0u64;
    let mut at = 0;
    let (mut data, runs) = entries(table.one(b"stts")?)?;
    for _ in 0..runs {
        let size = count(&mut data)?;
        let delta = get32(&mut data)?;
        for frame in t.frames.get_mut(at..at + size).ok_or(INVALID)? {
            let stamp = us(time as i128, t.scale)?;
            frame.pts = stamp + t.delay;
            time = time.checked_add(delta as u64).ok_or(INVALID)?;
            frame.duration = (us(time as i128, t.scale)? - stamp)
                .try_into()
                .map_err(|_| INVALID)?;
        }
        at += size;
    }
    if at != n {
        return Err("MP4 timestamps missing".into());
    }
    t.defaults.decode_time = time;
    if let Some(ctts) = table.optional(b"ctts")? {
        let signed = ctts.data.first() == Some(&1);
        let (mut data, runs) = entries(ctts)?;
        let mut i = 0;
        for _ in 0..runs {
            let size = count(&mut data)?;
            let offset = get32(&mut data)?;
            let delta = us(
                if signed {
                    offset as i32 as i128
                } else {
                    offset as i128
                },
                t.scale,
            )?;
            for frame in t.frames.get_mut(i..i + size).ok_or(INVALID)? {
                frame.pts += delta;
            }
            i += size;
        }
        if i != n {
            return Err(INVALID.into());
        }
    }
    t.duration = t.frames.iter().map(Frame::end).max().unwrap_or(0);
    Ok(())
}
fn initialization(data: &[u8], total: u64) -> Res<Movie> {
    let moov = Atom {
        tag: *b"moov",
        data,
    };
    let mvhd = moov.one(b"mvhd")?.data;
    let scale = u32_at(mvhd, if mvhd.first() == Some(&1) { 20 } else { 12 })?;
    let mut movie = Movie::default();
    // In fragmented streams the movie extends header, when present,
    // overrides the movie header's often unknown duration.
    let ticks = if let Some(mehd) = moov
        .optional(b"mvex")?
        .and_then(|a| a.optional(b"mehd").ok().flatten())
    {
        if mehd.data.first() == Some(&1) {
            u64_at(mehd.data, 4)?
        } else {
            u32_at(mehd.data, 4)? as u64
        }
    } else if mvhd.first() == Some(&1) {
        u64_at(mvhd, 24)?
    } else {
        u32_at(mvhd, 16)? as u64
    };
    movie.duration = us(i128::from(ticks), scale).unwrap_or(0);
    let mut size = 0usize;
    for trak in atoms(data)?.into_iter().filter(|a| a.tag == *b"trak") {
        if movie.tracks.len() >= MAX_TRACKS {
            return Err(LIMIT.into());
        }
        if let Some(t) = parse_track(trak, scale, total)? {
            size += t.frames.len();
            if size > MAX_ENTRIES {
                return Err(LIMIT.into());
            }
            if movie.tracks.iter().any(|old| old.id == t.id) {
                return Err("Duplicate track id".into());
            }
            movie.tracks.push(t);
        }
    }
    if let Some(mvex) = moov.optional(b"mvex")? {
        for entry in atoms(mvex.data)?.into_iter().filter(|a| a.tag == *b"trex") {
            let mut data = entry.data.get(4..).ok_or(INVALID)?;
            let id = get32(&mut data)? as u64;
            if let Some(t) = movie.tracks.iter_mut().find(|t| t.id == id) {
                if get32(&mut data)? != 1 {
                    return Err("Unsupported MP4 description index".into());
                }
                t.defaults.duration = get32(&mut data)?;
                t.defaults.size = get32(&mut data)?;
                t.defaults.flags = get32(&mut data)?;
            }
        }
    }
    Ok(movie)
}

fn fragment(movie: &mut Movie, moof: &[u8], base: u64, total: u64) -> Res<()> {
    let mut previous = base;
    let mut samples = movie.tracks.iter().map(|t| t.frames.len()).sum::<usize>();
    for traf in atoms(moof)?.into_iter().filter(|a| a.tag == *b"traf") {
        if traf.optional(b"senc")?.is_some() {
            return Err("Protected fragments are unsupported".into());
        }
        let mut data = traf.one(b"tfhd")?.data;
        let flags = get32(&mut data)?;
        let id = get32(&mut data)? as u64;
        let origin = if flags & 1 != 0 {
            get64(&mut data)?
        } else if flags & 0x20000 != 0 {
            base
        } else {
            previous
        };
        let Some(t) = movie.tracks.iter_mut().find(|t| t.id == id) else {
            continue;
        };
        if flags & 2 != 0 && get32(&mut data)? != 1 {
            return Err(INVALID.into());
        }
        let mut defaults = t.defaults;
        if flags & 8 != 0 {
            defaults.duration = get32(&mut data)?;
        }
        if flags & 16 != 0 {
            defaults.size = get32(&mut data)?;
        }
        if flags & 32 != 0 {
            defaults.flags = get32(&mut data)?;
        }
        let mut time = if let Some(tfdt) = traf.optional(b"tfdt")? {
            match tfdt.data.first() {
                Some(1) => u64_at(tfdt.data, 4)?,
                Some(0) => u32_at(tfdt.data, 4)? as u64,
                _ => return Err(INVALID.into()),
            }
        } else {
            defaults.decode_time
        };
        let mut offset = origin;
        for trun in atoms(traf.data)?.into_iter().filter(|a| a.tag == *b"trun") {
            let mut bytes = trun.data;
            let f = get32(&mut bytes)?;
            let n = count(&mut bytes)?;
            samples += n;
            if samples > MAX_ENTRIES || f >> 24 > 1 || f & 4 != 0 && f & 1024 != 0 {
                return Err(INVALID.into());
            }
            if f & 1 != 0 {
                let delta = get32(&mut bytes)? as i32 as i64;
                offset = origin.checked_add_signed(delta).ok_or(INVALID)?;
            }
            let first = if f & 4 != 0 {
                get32(&mut bytes)?
            } else {
                defaults.flags
            };
            for i in 0..n {
                let duration = if f & 256 != 0 {
                    get32(&mut bytes)?
                } else {
                    defaults.duration
                };
                let size = if f & 512 != 0 {
                    get32(&mut bytes)?
                } else {
                    defaults.size
                };
                let flags = if f & 1024 != 0 {
                    get32(&mut bytes)?
                } else if i == 0 {
                    first
                } else {
                    defaults.flags
                };
                let composition = if f & 2048 != 0 { get32(&mut bytes)? } else { 0 };
                let shift = if f >> 24 == 1 {
                    composition as i32 as i128
                } else {
                    composition as i128
                };
                let pts = us(time as i128 + shift, t.scale)? + t.delay;
                let dt = us(time as i128, t.scale)?;
                time = time.checked_add(duration as u64).ok_or(INVALID)?;
                let span = us(time as i128, t.scale)? - dt;
                t.push(
                    Frame {
                        description: 0,
                        offset,
                        pts,
                        size,
                        duration: span.try_into().map_err(|_| INVALID)?,
                        key: (flags & 0x10000 == 0) && (((flags >> 24) & 3) != 1),
                    },
                    total,
                )?;
                offset = offset.checked_add(size as u64).ok_or(INVALID)?;
            }
        }
        previous = offset;
        t.defaults.decode_time = time;
    }
    Ok(())
}
fn validate(movie: &mut Movie, data: &[(u64, u64)]) -> Res<()> {
    for t in &mut movie.tracks {
        for f in &t.frames {
            let pos = data.partition_point(|&(start, _)| start <= f.offset);
            if pos == 0 || data[pos - 1].1 < f.offset + f.size as u64 {
                return Err("Sample outside MP4 data".into());
            }
        }
        if let Encoding::Encoded(Configuration::Video {
            fps_num, fps_den, ..
        }) = &mut t.initial.format
            && let Some(d) = t
                .frames
                .iter()
                .map(|f| f.duration)
                .find(|d| (4167..=1_000_000).contains(d))
        {
            *fps_num = 1_000_000;
            *fps_den = d;
        }
    }
    Ok(())
}
pub(super) fn parse(source: &mut dyn Bytes) -> Res<Movie> {
    let total = source.size();
    let mut offset = 0;
    let mut data = Vec::new();
    let mut movie = None;
    let mut index = 0usize;
    let mut boxes = 0;
    while offset < total {
        boxes += 1;
        if boxes > 32768 {
            return Err(LIMIT.into());
        }
        let header = source.read(offset, (total - offset).min(16) as usize)?;
        let (tag, size, h) = box_header(&header, total - offset)?;
        if matches!(&tag, b"moov" | b"moof") {
            let len = (size - h) as usize;
            if len > MAX_INDEX - index {
                return Err(LIMIT.into());
            }
            index += len;
            let raw = source.read(offset + h, len)?;
            if tag == *b"moov" {
                if movie.is_some() {
                    return Err("Repeated MP4 movie".into());
                }
                movie = Some(initialization(&raw, total)?);
            } else {
                fragment(
                    movie.as_mut().ok_or("Missing initialization")?,
                    &raw,
                    offset,
                    total,
                )?;
            }
        } else if tag == *b"mdat" {
            data.push((offset + h, offset + size));
        }
        offset += size;
    }
    let mut movie = movie.ok_or("No MP4 movie")?;
    validate(&mut movie, &data)?;
    Ok(movie)
}

/// Incremental MSE parser. A complete moof/mdat pair is one atomic
/// append unit. Keep incomplete headers, data and the preceding moof
/// across arbitrary appendBuffer boundaries.
#[derive(Default)]
pub(crate) struct Incremental {
    pub(super) init: Option<Movie>,
    bytes: Vec<u8>,
}
impl Incremental {
    pub fn pending(&self) -> usize {
        self.bytes.len()
    }
    pub fn abort(&mut self) {
        self.bytes.clear();
    }
    pub fn append(
        &mut self,
        bytes: &[u8],
        schema: &mut crate::segments::Schema,
        kind: &MediaType,
    ) -> Res<Vec<crate::segments::Unit>> {
        self.bytes.extend_from_slice(bytes);
        let mut result = Vec::new();
        let mut pos = 0;
        let mut committed = 0;
        let mut moof = None;
        let mut n = 0;
        let mut frames = 0;
        while pos + 8 <= self.bytes.len() {
            n += 1;
            if n > 32768 {
                return Err(LIMIT.into());
            }
            let data = &self.bytes[pos..];
            let declared = u32_at(data, 0)?;
            if declared == 1 && data.len() < 16 {
                break;
            }
            if declared == 0 {
                return Err("Open-ended media box".into());
            }
            let (tag, len, h) = box_header(data, MAX_INDEX as u64)?;
            if len as usize > data.len() {
                break;
            }
            let end = pos + len as usize;
            match &tag {
                b"moov" => {
                    if moof.is_some() {
                        return Err(INVALID.into());
                    }
                    let movie = initialization(&self.bytes[pos + h as usize..end], 0)?;
                    if movie.tracks.is_empty() || movie.tracks.iter().any(|t| !t.frames.is_empty())
                    {
                        return Err("Not a fragmented MP4 initialization".into());
                    }
                    schema.check(&movie, kind)?;
                    self.init = Some(movie);
                }
                b"moof" => {
                    if moof.replace((pos, pos + h as usize..end)).is_some() {
                        return Err("Missing media data".into());
                    }
                }
                b"mdat" => {
                    let (start, header) = moof.take().ok_or("No moof before mdat")?;
                    let mut movie = self.init.clone().ok_or("No MP4 initialization segment")?;
                    let total = (end - start) as u64;
                    fragment(&mut movie, &self.bytes[header], 0, total)?;
                    validate(&mut movie, &[((pos - start) as u64 + h, total)])?;
                    movie.finish()?;
                    frames += movie.tracks.iter().map(|t| t.frames.len()).sum::<usize>();
                    if frames > MAX_ENTRIES {
                        return Err(LIMIT.into());
                    }
                    for (t, new) in self
                        .init
                        .as_mut()
                        .unwrap()
                        .tracks
                        .iter_mut()
                        .zip(&movie.tracks)
                    {
                        t.defaults.decode_time = new.defaults.decode_time;
                    }
                    result.push(crate::segments::Unit {
                        new_init: schema.take_init(),
                        continues_cluster: false,
                        movie,
                        bytes: Arc::from(&self.bytes[start..end]),
                    });
                }
                _ => {}
            }
            pos = end;
            if moof.is_none() {
                committed = end;
            }
        }
        self.bytes.drain(..committed);
        if self.bytes.len() > MAX_INDEX {
            return Err(LIMIT.into());
        }
        Ok(result)
    }
}
