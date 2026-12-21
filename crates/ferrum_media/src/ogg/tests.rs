use super::*;
use crate::{MediaType, can_play_type, tests::asset};

fn page(seq: u32, flags: u8, granule: i64, laces: &[u8], payload: &[u8]) -> Vec<u8> {
    assert_eq!(
        laces.iter().map(|&x| usize::from(x)).sum::<usize>(),
        payload.len()
    );
    let mut result = b"OggS\0".to_vec();
    result.push(flags);
    result.extend(granule.to_le_bytes());
    result.extend(9u32.to_le_bytes());
    result.extend(seq.to_le_bytes());
    result.extend([0; 4]);
    result.push(laces.len() as u8);
    result.extend(laces);
    result.extend(payload);
    let crc = checksum(0, &result);
    result[22..26].copy_from_slice(&crc.to_le_bytes());
    result
}

fn headers() -> Vec<u8> {
    let mut h = page(
        0,
        2,
        0,
        &[19],
        b"OpusHead\x01\x01\x38\x01\x80\xbb\0\0\0\0\0",
    );
    h.extend(page(1, 0, 0, &[16], b"OpusTags\0\0\0\0\0\0\0\0"));
    h
}

#[test]
fn spanning_packets_skip_page_headers_and_preserve_offsets() {
    let mut bytes = headers();
    let mut packet = vec![0xf8; 300];
    packet[255] = 45;
    bytes.extend(page(2, 0, -1, &[255], &packet[..255]));
    bytes.extend(page(3, 1, 960, &[45], &packet[255..]));
    bytes.extend(page(4, 4, 1820, &[3], &[0xf8, 0xff, 0xfe]));
    let mut source: Arc<[u8]> = bytes.into();
    let movie = Movie::open(&mut source).unwrap();
    let track = &movie.tracks[0];
    assert_eq!(track.frames.len(), 2);
    let first = &track.frames[0];
    assert_eq!(first.pts, -6500);
    assert_eq!(first.end(), 13500);
    assert_eq!(track.packet(first, &mut source).unwrap(), packet);
    assert_eq!(
        track.packet(&track.frames[1], &mut source).unwrap(),
        [0xf8, 0xff, 0xfe]
    );
    assert_eq!(movie.duration, 31_416);
}

#[test]
fn reject_bad_crc_truncation_sequence_overflow_and_out_of_order_granules() {
    let normal = page(2, 0, 960, &[3], &[0xf8, 0xff, 0xfe]);
    let end = page(3, 4, 1900, &[3], &[0xf8, 0xff, 0xfe]);
    let valid = [headers(), normal.clone(), end.clone()].concat();
    let mut source: Arc<[u8]> = valid.clone().into();
    assert!(Movie::open(&mut source).is_ok());
    for n in 0..valid.len() {
        let mut packet: Arc<[u8]> = valid[..n].into();
        assert!(Movie::open(&mut packet).is_err(), "cut at {n}");
    }
    for i in [22, 40, valid.len() - 1] {
        let mut bytes = valid.clone();
        bytes[i] ^= 1;
        assert!(Movie::open(&mut Arc::<[u8]>::from(bytes)).is_err());
    }
    for tail in [
        page(4, 4, 1920, &[3], &[0xf8, 0xff, 0xfe]),
        page(3, 5, 1920, &[3], &[0xf8, 0xff, 0xfe]),
        page(3, 4, 900, &[3], &[0xf8, 0xff, 0xfe]),
        page(3, 4, 1950, &[3], &[0xf8, 0xff, 0xfe]),
        page(3, 4, -1, &[255], &[0xf8; 255]),
        [end.clone(), headers()].concat(),
    ] {
        let bytes = [headers(), normal.clone(), tail].concat();
        assert!(Movie::open(&mut Arc::<[u8]>::from(bytes)).is_err());
    }
    let mut partial = Partial::default();
    partial.append(0, &vec![0; MAX_PACKET]).unwrap();
    assert_eq!(partial.append(0, &[1]).unwrap_err(), LIMIT);
}

#[test]
fn ogg_only_advertises_recognised_audio_files() {
    assert_eq!(can_play_type("audio/ogg"), "maybe");
    assert_eq!(can_play_type("audio/ogg; codecs=vorbis"), "probably");
    for kind in ["audio/ogg; codecs=vorbis", "audio/ogg; codecs=opus"] {
        assert!(!MediaType::parse(kind).unwrap().mse_enabled());
    }
    for invalid in [
        "audio/ogg; codecs=flac",
        "video/ogg; codecs=theora",
        "audio/ogg; codecs=opus,vorbis",
    ] {
        assert_eq!(can_play_type(invalid), "");
    }
}

#[test]
#[ignore = "WPT webcodecs/sfx-vorbis.ogg"]
fn wpt_vorbis_final_granule_trims_last_block() {
    let mut data = asset("sfx-vorbis.ogg");
    let movie = Movie::open(&mut data).unwrap();
    assert_eq!(movie.duration, 85_333);
    let pcm = Movie::decode_audio_data(&mut data, 48000., 4096, || false).unwrap();
    assert_eq!(pcm[0].len(), 4096);
    for (i, expected) in [
        (0, -0.00271404),
        (127, 1.00819528),
        (128, 0.99820447),
        (2048, 0.12878242),
        (4095, -0.3154363),
    ] {
        assert!((pcm[0][i] - expected).abs() < 0.000002, "{i}");
    }
    crate::playback::check_vorbis_seek(Arc::new(movie.tracks[0].clone()), &mut data, &pcm);
}

#[test]
#[ignore = "WPT webcodecs/sfx-opus.ogg and platform Opus decoder"]
fn wpt_opus_skips_312_samples_before_web_audio() {
    let mut data = asset("sfx-opus.ogg");
    let movie = Movie::open(&mut data).unwrap();
    assert_eq!(movie.duration, 193_500);
    let t = &movie.tracks[0];
    assert_eq!(t.frames[0].pts, -6500);
    assert!(t.frames[t.seek(160_000)].pts <= 80_000);
    let pcm = Movie::decode_audio_data(&mut data, 48000., 9288, || false).unwrap();
    assert_eq!(pcm[0].len(), 9288);
    for (i, expected) in [
        (0, -0.00386604),
        (127, 0.98323125),
        (647, 0.17901511),
        (648, 0.11622752),
        (675, -1.0195514),
        (4644, 0.36469382),
        (9287, -0.72951376),
    ] {
        // The platform converts floating-point peaks to signed PCM16.
        let reference = (f32::clamp(expected, -1., 1.) * 32767.).round() / 32768.;
        assert!((pcm[0][i] - reference).abs() <= 2. / 32768., "{i}");
    }
}
