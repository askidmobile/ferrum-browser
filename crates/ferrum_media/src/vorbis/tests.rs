use super::*;

#[test]
fn reject_invalid_profiles_headers_and_codebooks_before_audio() {
    let mut id = b"\x01vorbis\0\0\0\0\x01\x44\xac\0\0\0\0\0\0\0\0\0\0\0\0\0\0\xb8\x01".to_vec();
    assert_eq!(id.len(), 30);
    let comments = b"\x03vorbis\0\0\0\0\0\0\0\0\x01";
    let malformed = b"\x05vorbis\x00\x42\x43\x56\x01\x00\xff\xff\xff";
    assert_eq!(track(1, &id, comments, malformed).unwrap_err(), LIMIT);
    id[11] = 6;
    assert_eq!(
        track(1, &id, comments, malformed).unwrap_err(),
        "Unsupported Vorbis sample format"
    );
    id[11] = 1;
    id[28] = 0x68;
    assert_eq!(
        track(1, &id, comments, malformed).unwrap_err(),
        "Unsupported Vorbis sample format"
    );
    assert!(from_private(1, b"\x02\xff").is_err());
    assert!(from_private(1, b"\x02\x20\x10").is_err());
    assert!(check_comments(&comments[..comments.len() - 1]).is_err());
    assert!(Floor::parse(&mut Bits::new(&[0, 0]), 1).is_err());
    assert!(Residue::parse(&mut Bits::new(&[3, 0]), &[]).is_err());
}

#[test]
fn vorbis_mime_tracks_require_explicit_compatible_codecs() {
    use crate::{MediaType, can_play_type};
    let ty = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    assert!(ty.vorbis && ty.mse_enabled());
    assert!(ty.accepts_audio_config(Some("2"), Some(48000)));
    assert!(!ty.accepts_audio_config(Some("5.1"), Some(44100)));
    assert!(!ty.accepts_audio_config(Some("1"), Some(192001)));
    assert_eq!(can_play_type(r#"audio/webm; codecs="vorbis""#), "probably");
    for raw in [
        "video/mp4; codecs=vorbis",
        "audio/webm; codecs=vp8,vorbis",
        "audio/webm; codecs=opus,vorbis",
        "audio/webm; codecs=vorbis.1",
    ] {
        assert_eq!(can_play_type(raw), "");
    }
}

// Rewrap real compressed packets in a small WebM with selectable
// CodecDelay. An unknown-size cluster lets MSE release individual blocks.
fn delayed_webm(delay_ns: u64, timestamp_ms: u16) -> (Arc<[u8]>, Vec<usize>) {
    fn element(out: &mut Vec<u8>, id: &[u8], payload: &[u8]) {
        assert!(payload.len() < 0x3fff);
        out.extend_from_slice(id);
        out.extend_from_slice(&(0x4000 | payload.len() as u16).to_be_bytes());
        out.extend_from_slice(payload);
    }
    let mut source = crate::tests::asset("test-a-128k-44100Hz-1ch.webm");
    let original = crate::Movie::open(&mut source).unwrap();
    let t = &original.tracks[0];
    let (ident, setup) = t.initial.compressed_config.split_at(30);
    let comments = b"\x03vorbis\0\0\0\0\0\0\0\0\x01";
    let mut config = vec![2, ident.len() as u8, comments.len() as u8];
    config.extend_from_slice(ident);
    config.extend_from_slice(comments);
    config.extend_from_slice(setup);
    let mut entry = b"\xd7\x81\x01\x83\x81\x02\x86\x88A_VORBIS\xe1\x83\x9f\x81\x01".to_vec();
    element(&mut entry, &[0x63, 0xa2], &config);
    element(&mut entry, &[0x56, 0xaa], &delay_ns.to_be_bytes());
    let mut tracks = Vec::new();
    element(&mut tracks, &[0xae], &entry);
    let mut bytes = b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xff".to_vec();
    element(&mut bytes, &[0x16, 0x54, 0xae, 0x6b], &tracks);
    let mut ends = vec![bytes.len()];
    bytes.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75, 0xff]);
    element(&mut bytes, &[0xe7], &timestamp_ms.to_be_bytes());
    for (frame, stamp) in t.frames.iter().zip([0, 3, 6, 19, 42, 65]) {
        let mut block = vec![0x81, 0, stamp, 0x80];
        block.extend(t.packet(frame, &mut source).unwrap());
        element(&mut bytes, &[0xa3], &block);
        ends.push(bytes.len());
    }
    (bytes.into(), ends)
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_preroll_is_private_and_cleared_at_stream_boundaries() {
    use crate::{MediaType, segments};
    let (bytes, ends) = delayed_webm(1_000_000, 0);
    let init = &bytes[..ends[0]];
    let primer = &bytes[..ends[1]];
    for action in 0..4 {
        let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
        let mut b = segments::Buffer::new(&kind).unwrap();
        b.append(primer).unwrap();
        assert!(b.bytes() > 0);
        assert_eq!(b.duration(), 0);
        assert!(b.ranges().is_empty());
        let feed = segments::Feed::default();
        feed.publish(&[&b], None, false).unwrap();
        assert!(feed.buffered().is_empty());
        assert!(feed.observe(&mut 0).unwrap().movie().tracks.is_empty());
        match action {
            0 => b.abort(),
            1 => b
                .change_type(&MediaType::parse("audio/webm; codecs=opus").unwrap())
                .unwrap(),
            2 => b.append(init).unwrap(),
            _ => b.append(&[primer, init].concat()).unwrap(),
        }
        assert_eq!(b.bytes(), 0);
        assert!(b.ranges().is_empty());
    }
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_positive_append_window_keeps_the_first_audible_interval() {
    use crate::{MediaType, Movie, segments};
    let (mut bytes, ends) = delayed_webm(0, 0);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let track = &Movie::open(&mut bytes).unwrap().tracks[0];
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    // A known-size cluster delivers all packets to the window filter at once.
    let mut cluster = bytes[..ends[0]].to_vec();
    let payload = &bytes[ends[0] + 5..];
    cluster.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75]);
    cluster.extend_from_slice(&(0x4000 | payload.len() as u16).to_be_bytes());
    cluster.extend_from_slice(payload);
    for (start, index) in [(1_000, 2), (2_902, 2), (10_000, 3), (15_963, 3)] {
        let first = track.frames[index].pts;
        for separate in [false, true] {
            let mut b = segments::Buffer::new(&kind).unwrap();
            b.window.0 = start;
            if separate {
                let mut pos = 0;
                for (i, &next) in ends.iter().enumerate() {
                    b.append(&bytes[pos..next]).unwrap();
                    if i <= index {
                        assert!(b.ranges().is_empty());
                        assert_eq!(b.duration(), 0);
                    }
                    pos = next;
                }
            } else {
                b.append(&cluster).unwrap();
            }
            let expected = [(first, track.duration)];
            assert_eq!(b.ranges(), expected);
            // Removing the pre-window interval must not discard the primer.
            b.remove(0, first);
            let feed = segments::Feed::default();
            feed.publish(&[&b], None, true).unwrap();
            assert_eq!(feed.buffered(), expected);
            let mut view = feed.observe(&mut 0).unwrap();
            let t = &view.movie().tracks[0];
            assert_eq!(t.frames[0].duration, 0);
            assert_eq!(t.frames[1].pts, first);
            crate::playback::check_vorbis_seek(Arc::new(t.clone()), &mut view, &pcm);
            b.remove(first, track.duration);
            assert!(b.ranges().is_empty());
            assert_eq!(b.bytes(), 0);
        }
    }
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_window_changes_use_the_adjacent_packet_and_release_old_primers() {
    use crate::{MediaType, Movie, segments};
    let (mut bytes, ends) = delayed_webm(0, 0);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    let mut b = segments::Buffer::new(&kind).unwrap();
    b.window.0 = 1_000;
    b.append(&bytes[..ends[2]]).unwrap();
    assert!(b.ranges().is_empty());
    assert!(b.bytes() > 0);
    b.window.0 = 10_000;
    b.append(&bytes[ends[2]..]).unwrap();
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, true).unwrap();
    assert_eq!(feed.buffered()[0].0, 15_963);
    let mut view = feed.observe(&mut 0).unwrap();
    let published = view.movie().tracks[0].clone();
    crate::playback::check_vorbis_seek(Arc::new(published), &mut view, &pcm);
    // A second append with a later window must not replace audible audio
    // before the window with its own zero-duration overlap packet.
    let mut b = segments::Buffer::new(&kind).unwrap();
    b.append(&bytes[..ends[3]]).unwrap();
    b.window.0 = 10_000;
    b.append(&bytes).unwrap();
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, true).unwrap();
    let view = feed.observe(&mut 0).unwrap();
    let audible: Vec<_> = view.movie().tracks[0]
        .frames
        .iter()
        .filter(|f| f.duration != 0)
        .map(|f| f.pts)
        .collect();
    assert_eq!(audible, [0, 2902, 15963, 39183, 62403]);
    for action in 0..3 {
        let mut b = segments::Buffer::new(&kind).unwrap();
        b.window.0 = 10_000;
        b.append(&bytes[..ends[3]]).unwrap();
        assert!(b.ranges().is_empty());
        assert!(b.bytes() > 0);
        match action {
            0 => b.abort(),
            1 => b
                .change_type(&MediaType::parse("audio/webm; codecs=opus").unwrap())
                .unwrap(),
            _ => b.append(&bytes[..ends[0]]).unwrap(),
        }
        assert_eq!(b.bytes(), 0);
    }
}

fn check_shifted_audio(
    b: &crate::segments::Buffer,
    pcm: &[f32],
    start: i64,
    first: i64,
    repeats: usize,
) {
    let feed = crate::segments::Feed::default();
    // The entire sequence has a single sample clock, even if appends
    // each had a non-integral duration in microseconds.
    let end = start + (repeats as i64 * pcm.len() as i64 * 1_000_000) / 44_100;
    assert_eq!(b.ranges(), [(first, end)]);
    feed.publish(&[b], None, true).unwrap();
    assert_eq!(feed.buffered(), [(first, end)]);
    let mut view = feed.observe(&mut 0).unwrap();
    let t = view.movie().tracks[0].clone();
    assert_eq!(t.frames[0].duration, 0);
    assert_eq!(t.frames[0].pts, first);
    let targets: Vec<_> = t
        .frames
        .iter()
        .filter(|f| f.duration != 0)
        .map(|f| f.pts)
        .collect();
    assert_eq!(targets[0], first);
    let mut shifted = vec![0.; ((start * 44100 + 500_000) / 1_000_000) as usize];
    for _ in 0..repeats {
        shifted.extend_from_slice(pcm);
    }
    crate::playback::check_vorbis_points(Arc::new(t), &mut view, &[shifted], &targets);
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_sequence_preserves_offset_across_primer_and_window() {
    use crate::{MediaType, Movie, segments};
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    let (mut bytes, ends) = delayed_webm(0, 120);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let audio = &pcm[0][5292..]; // 120 ms before the first packet
    let mut closed = bytes[..ends[0]].to_vec();
    let payload = &bytes[ends[0] + 5..];
    closed.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75]);
    closed.extend_from_slice(&(0x4000 | payload.len() as u16).to_be_bytes());
    closed.extend_from_slice(payload);
    for sequence in [false, true] {
        let start = if sequence { 1_000_000 } else { 1_120_000 };
        let shift = if sequence { 880_000 } else { 1_000_000 };
        for (window, skip) in [(0, 0), (10_000, 15_963)] {
            for split in 0..3 {
                let mut b = segments::Buffer::new(&kind).unwrap();
                b.set_sequence_mode(sequence);
                b.set_sequence_start(1_000_000);
                b.window.0 = start + window;
                match split {
                    0 => b.append(&closed).unwrap(),
                    1 => b.append(&bytes).unwrap(),
                    _ => {
                        let mut pos = 0;
                        for (i, &last) in ends.iter().enumerate() {
                            b.append(&bytes[pos..last]).unwrap();
                            pos = last;
                            if i <= 1 {
                                assert!(b.ranges().is_empty());
                                assert_eq!(b.duration(), 0);
                                assert_eq!(b.timestamp_offset, 1_000_000);
                            }
                        }
                    }
                }
                assert_eq!(b.timestamp_offset, shift);
                check_shifted_audio(&b, audio, start, start + skip, 1);
            }
        }
    }
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_sequence_handles_primer_only_cluster_and_removed_prefix() {
    use crate::{MediaType, Movie, segments};
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    let (mut bytes, ends) = delayed_webm(0, 0);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let mut b = segments::Buffer::new(&kind).unwrap();
    b.set_sequence_mode(true);
    b.set_sequence_start(1_000_000);
    b.append(&bytes[..ends[0]]).unwrap();
    for (i, blocks) in [&bytes[ends[0] + 5..ends[1]], &bytes[ends[1]..]]
        .into_iter()
        .enumerate()
    {
        let mut cluster = vec![0x1f, 0x43, 0xb6, 0x75];
        let mut payload = Vec::new();
        if i > 0 {
            payload.extend_from_slice(&[0xe7, 0x81, 0]);
        }
        payload.extend_from_slice(blocks);
        cluster.extend_from_slice(&(0x4000 | payload.len() as u16).to_be_bytes());
        cluster.extend_from_slice(&payload);
        b.append(&cluster).unwrap();
        if i == 0 {
            assert_eq!(b.timestamp_offset, 1_000_000);
            assert_eq!(b.duration(), 0);
            assert!(b.ranges().is_empty());
        }
    }
    check_shifted_audio(&b, &pcm[0], 1_000_000, 1_000_000, 1);
    b.remove(0, b.duration());
    b.set_sequence_start(2_000_000);
    b.append(&bytes[..ends[3]]).unwrap();
    b.remove(0, b.duration());
    b.append(&bytes[ends[3]..ends[4]]).unwrap();
    assert_eq!(b.duration(), 0);
    assert!(b.ranges().is_empty());
    b.append(&bytes[ends[4]..]).unwrap();
    check_shifted_audio(&b, &pcm[0], 2_000_000, 2_039_183, 1);
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_sequence_reanchors_pending_packets_and_repeated_appends() {
    use crate::{MediaType, Movie, segments};
    let (mut bytes, ends) = delayed_webm(0, 0);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let audio = &pcm[0];
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    let mut b = segments::Buffer::new(&kind).unwrap();
    b.set_sequence_mode(true);
    b.set_sequence_start(1_000_000);
    b.append(&bytes[..ends[1]]).unwrap();
    b.set_sequence_start(2_000_000);
    b.append(&bytes[ends[1]..]).unwrap();
    check_shifted_audio(&b, audio, 2_000_000, 2_000_000, 1);
    b.append(&bytes).unwrap();
    check_shifted_audio(&b, audio, 2_000_000, 2_000_000, 2);
    for _ in 2..32 {
        b.append(&bytes).unwrap();
    }
    check_shifted_audio(&b, audio, 2_000_000, 2_000_000, 32);
    // Moving the next group earlier must not jump to the old high-water
    // mark after the first audible packet of the new group.
    b.set_sequence_start(2_000_000);
    b.append(&bytes).unwrap();
    check_shifted_audio(&b, audio, 2_000_000, 2_000_000, 32);
    b.remove(0, b.duration());
    assert_eq!(b.bytes(), 0);
    b.set_sequence_start(3_000_000);
    b.append(&bytes[..ends[1]]).unwrap();
    b.abort();
    assert_eq!(b.bytes(), 0);
    b.append(&bytes).unwrap();
    check_shifted_audio(&b, audio, 3_000_000, 3_000_000, 1);
    b.remove(0, b.duration());
    b.set_sequence_start(3_000_000);
    b.append(&bytes[..ends[1]]).unwrap();
    b.abort();
    b.set_sequence_start(4_000_000);
    b.append(&bytes).unwrap();
    check_shifted_audio(&b, audio, 4_000_000, 4_000_000, 1);
    b.remove(0, b.duration());
    b.set_sequence_start(1_000_000);
    b.append(&bytes[..ends[1]]).unwrap();
    b.set_sequence_mode(false);
    b.set_sequence_start(5_000_000);
    b.append(&bytes[ends[1]..]).unwrap();
    check_shifted_audio(&b, audio, 5_000_000, 5_000_000, 1);
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_codec_delay_preserves_overlap_and_sample_timing() {
    use crate::{MediaType, Movie, segments};
    let mut source = crate::tests::asset("test-a-128k-44100Hz-1ch.webm");
    let reference = Movie::decode_audio_data(&mut source, 44100., 90_000, || false).unwrap();
    // A 128-sample short pair followed by a 576-sample transition
    // and three full 1024-sample overlaps.
    let end = 128 + 576 + 3 * 1024;
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    for (delay, skip) in [(1_000_000, 44), (2_902_000, 128), (10_000_000, 441)] {
        let (mut bytes, ends) = delayed_webm(delay, 0);
        let movie = Movie::open(&mut bytes).unwrap();
        let t = &movie.tracks[0];
        assert_eq!(t.delay, -(delay as i64 / 1000));
        assert_eq!(t.frames[0].pts, t.delay);
        assert_eq!(t.frames[1].pts, t.delay);
        let pcm = Movie::decode_audio_data(&mut bytes, 44100., end - skip, || false).unwrap();
        assert_eq!(pcm[0], reference[0][skip..end]);
        crate::playback::check_vorbis_seek(Arc::new(t.clone()), &mut bytes, &pcm);
        let mut b = segments::Buffer::new(&kind).unwrap();
        let mut start = 0;
        for next in ends {
            b.append(&bytes[start..next]).unwrap();
            start = next;
        }
        assert_eq!(b.ranges(), [(0, t.duration)]);
        let feed = segments::Feed::default();
        feed.publish(&[&b], None, true).unwrap();
        assert_eq!(feed.buffered(), [(0, t.duration)]);
        let mut view = feed.observe(&mut 0).unwrap();
        let published = view.movie().tracks[0].clone();
        assert_eq!(published.frames[0].duration, 0);
        assert!(published.frames[1].pts <= 0 && published.frames[1].end() > 0);
        crate::playback::check_vorbis_seek(Arc::new(published), &mut view, &pcm);
    }
    let (mut bytes, _) = delayed_webm(10_000_000, 20);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., end + 441, || false).unwrap();
    assert!(pcm[0][..441].iter().all(|&x| x == 0.));
    assert_eq!(pcm[0][441..], reference[0][..end]);
    let (mut max, _) = delayed_webm(10_000_000_000, 10_000);
    assert_eq!(Movie::open(&mut max).unwrap().tracks[0].frames[0].pts, 0);
    let (mut bad, _) = delayed_webm(10_000_000_001, 0);
    assert!(Movie::open(&mut bad).is_err());
    assert!(segments::Buffer::new(&kind).unwrap().append(&bad).is_err());
}

fn check_cut(b: &crate::segments::Buffer, pcm: &[Vec<f32>], ranges: &[(i64, i64)]) {
    let feed = crate::segments::Feed::default();
    assert_eq!(b.ranges(), ranges);
    feed.publish(&[b], None, true).unwrap();
    assert_eq!(feed.buffered(), ranges);
    let mut view = feed.observe(&mut 0).unwrap();
    let track = &view.movie().tracks[0];
    let targets: Vec<_> = track
        .frames
        .iter()
        .filter(|f| f.duration > 0)
        .map(|f| f.pts)
        .collect();
    assert_eq!(track.frames.len() - targets.len(), ranges.len());
    for &(start, _) in ranges {
        assert!(targets.contains(&start));
    }
    for pair in track.frames.windows(2) {
        if pair[0].duration == 0 {
            assert_eq!(pair[0].pts, pair[1].pts);
            assert!(pair[1].duration > 0);
        }
    }
    crate::playback::check_vorbis_points(Arc::new(track.clone()), &mut view, pcm, &targets);
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_remove_restores_overlap_without_advertising_a_hole() {
    use crate::{MediaType, Movie, segments};
    let (mut bytes, _) = delayed_webm(0, 0);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    let mut b = segments::Buffer::new(&kind).unwrap();
    b.append(&bytes).unwrap();
    let end = b.duration();
    let before = b.bytes();
    check_cut(&b, &pcm, &[(0, end)]);
    b.remove(0, 15963);
    check_cut(&b, &pcm, &[(15963, end)]);
    let retained = b.bytes();
    assert!(retained < before);
    b.remove(0, 15963);
    assert_eq!(b.bytes(), retained);
    check_cut(&b, &pcm, &[(15963, end)]);
    b.remove(0, 39183);
    check_cut(&b, &pcm, &[(39183, end)]);
    assert!(b.bytes() < retained);
    b.remove(0, end);
    assert_eq!(b.bytes(), 0);
    for _ in 0..3 {
        b.append(&bytes).unwrap();
        check_cut(&b, &pcm, &[(0, end)]);
        assert!(b.bytes() <= before);
        // This cut removes exactly one playable packet. Its storage slot
        // can survive in place as a primer, so the frame count need not change.
        b.remove(2902, 15963);
        check_cut(&b, &pcm, &[(0, 2902), (15963, end)]);
        b.remove(0, 15963);
        check_cut(&b, &pcm, &[(15963, end)]);
    }
    b.remove(0, end);
    assert_eq!(b.bytes(), 0);
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_eviction_releases_the_old_unit_but_keeps_one_packet() {
    use crate::{MediaType, Movie, segments};
    let (mut bytes, ends) = delayed_webm(0, 0);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let movie = Movie::open(&mut bytes).unwrap();
    let primer_size = movie.tracks[0].frames[2].size as usize;
    let blocks = ends[0] + 5;
    let mut two = bytes[..ends[0]].to_vec();
    let mut last_size = 0;
    for data in [&bytes[blocks..ends[3]], &bytes[ends[3]..]] {
        let mut payload = vec![0xe7, 0x81, 0];
        if data[0] == 0xe7 {
            payload.clear();
        }
        payload.extend_from_slice(data);
        two.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75]);
        two.extend_from_slice(&(0x4000 | payload.len() as u16).to_be_bytes());
        two.extend_from_slice(&payload);
        last_size = payload.len();
    }
    let mut b =
        segments::Buffer::new(&MediaType::parse("audio/webm; codecs=vorbis").unwrap()).unwrap();
    b.append(&two).unwrap();
    let end = b.duration();
    let before = b.bytes();
    let time = segments::EVICTION_SAFETY_MARGIN_US + 15963;
    assert_eq!(b.evict_played(time - 1, 1, before), 0);
    check_cut(&b, &pcm, &[(0, end)]);
    assert_eq!(
        b.evict_played(time, 1, before),
        before - last_size - primer_size
    );
    assert_eq!(b.bytes(), last_size + primer_size);
    check_cut(&b, &pcm, &[(15963, end)]);
    assert_eq!(b.evict_played(time, 1, b.bytes()), 0);
    check_cut(&b, &pcm, &[(15963, end)]);
    b.remove(0, end);
    assert_eq!(b.bytes(), 0);
}

#[test]
#[ignore = "WPT media-source/webm/test-vp8-vorbis-webvtt.webm"]
fn wpt_vorbis_eviction_tracks_the_remaining_video_keyframe() {
    use crate::{Movie, segments, tests::asset, tests::buffer};
    let mut data = asset("test-vp8-vorbis-webvtt.webm");
    let pcm = Movie::decode_audio_data(&mut data, 44100., 600_000, || false).unwrap();
    let mut b = buffer(&data, "video/webm; codecs=vp8,vorbis");
    let before = b.bytes();
    let at = 4_250_000;
    let freed = b.evict_played(segments::EVICTION_SAFETY_MARGIN_US + at, 1, before);
    assert!(freed > 0);
    assert_eq!(b.bytes() + freed, before);
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, false).unwrap();
    let mut view = feed.observe(&mut 0).unwrap();
    let video = view.movie().tracks.iter().find(|t| t.is_video()).unwrap();
    assert_eq!(video.frames[0].pts, at);
    assert!(video.frames[0].key);
    let audio = view.movie().tracks.iter().find(|t| !t.is_video()).unwrap();
    let first = audio.frames[1].pts;
    assert_eq!(audio.frames[0].duration, 0);
    assert_eq!(audio.frames[0].pts, first);
    assert!(first >= at);
    assert_eq!(feed.buffered()[0].0, first);
    crate::playback::check_vorbis_points(Arc::new(audio.clone()), &mut view, &pcm, &[first]);
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn wpt_vorbis_refill_and_continuation_after_removing_every_packet() {
    use crate::{MediaType, Movie, segments};
    let (mut bytes, ends) = delayed_webm(0, 0);
    let pcm = Movie::decode_audio_data(&mut bytes, 44100., 44100, || false).unwrap();
    let kind = MediaType::parse("audio/webm; codecs=vorbis").unwrap();
    let mut b = segments::Buffer::new(&kind).unwrap();
    b.append(&bytes).unwrap();
    let end = b.duration();
    let before = b.bytes();
    for cut in [0, 2902, 0] {
        b.remove(cut, 15963);
        b.append(&bytes[..ends[3]]).unwrap();
        check_cut(&b, &pcm, &[(0, end)]);
        assert_eq!(b.bytes(), before);
    }

    // A continuation arriving after an emptying remove has no overlap
    // partner. Its first packet is decode-only until the next one arrives.
    b.remove(0, end);
    assert_eq!(b.bytes(), 0);
    b.append(&bytes[ends[3]..ends[4]]).unwrap();
    assert!(b.ranges().is_empty());
    b.append(&bytes[ends[4]..]).unwrap();
    check_cut(&b, &pcm, &[(39183, end)]);
    b.remove(0, end);
    assert_eq!(b.bytes(), 0);
}

#[test]
#[ignore = "WPT media-source/webm Vorbis samples"]
fn wpt_webm_vorbis_pcm_seek_and_incremental_boundaries() {
    use crate::{MediaType, Movie, segments, tests::asset, tests::buffer};
    for (file, mime, channels, frames, checks) in [
        (
            "test-a-128k-44100Hz-1ch.webm",
            "audio/webm; codecs=vorbis",
            1,
            89088,
            [
                0.0019602, 0.28415698, -1.0047282, -0.9464088, 0.7666959, 0.99675083,
            ],
        ),
        (
            "test-vp8-vorbis-webvtt.webm",
            r#"video/webm; codecs="vp8,vorbis""#,
            2,
            268288,
            [
                -0.27357134,
                -0.0018046,
                -0.00316751,
                0.50439113,
                -0.37859845,
                -0.00384068,
            ],
        ),
    ] {
        let mut src = asset(file);
        let movie = Movie::open(&mut src).unwrap();
        let track = movie.tracks.iter().find(|t| !t.is_video()).unwrap();
        assert_eq!(
            movie
                .tracks
                .iter()
                .filter(|t| t.is_video())
                .map(|t| t.frames.len())
                .sum::<usize>(),
            if channels == 2 { 182 } else { 0 }
        );
        let pcm = Movie::decode_audio_data(&mut src, 44100., frames * channels, || false).unwrap();
        assert_eq!(pcm.len(), channels);
        assert_eq!(pcm[0].len(), frames);
        // Interleaved reference positions from independent Xiph decoding.
        for (i, v) in [0, 1, 127, 128, frames * channels / 2, frames * channels - 1]
            .into_iter()
            .zip(checks)
        {
            assert!(
                (pcm[i % channels][i / channels] - v).abs() < 0.000002,
                "{file} {i}"
            );
        }
        let mut mismatch =
            segments::Buffer::new(&MediaType::parse("video/webm; codecs=vp8,opus").unwrap())
                .unwrap();
        assert!(mismatch.append(&src).is_err());
        let b = buffer(&src, mime);
        let feed = segments::Feed::default();
        feed.publish(&[&b], None, true).unwrap();
        let mut view = feed.observe(&mut 0).unwrap();
        let t = view
            .movie()
            .tracks
            .iter()
            .find(|t| !t.is_video())
            .unwrap()
            .clone();
        assert_eq!(t.frames.len(), track.frames.len());
        for (a, b) in track.frames.iter().zip(&t.frames) {
            assert_eq!(a.pts, b.pts);
            assert_eq!(
                track.packet(a, &mut src).unwrap(),
                t.packet(b, &mut view).unwrap()
            );
        }
        // Resume in the middle. The packet before the target must prime
        // overlap-add so the first full block equals a linear decode.
        crate::playback::check_vorbis_seek(Arc::new(t), &mut view, &pcm);
    }
}
