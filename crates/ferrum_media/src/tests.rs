use super::*;

fn verify(filename: &str) {
    let path =
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join(filename);
    let mut bytes: Arc<[u8]> = std::fs::read(path).unwrap().into();
    let movie = Movie::open(&mut bytes).unwrap();
    println!("{filename} duration {}", movie.duration);
    for t in &movie.tracks {
        let Encoding::Encoded(cfg) = t.format() else {
            continue;
        };
        println!("{:?} {} frames", cfg, t.frames.len());
        let mut dec = Decoder::open(cfg).unwrap();
        let mut count = 0;
        let mut total = 0;
        let mut range = (i64::MAX, i64::MIN);
        let mut nonzero = false;
        for frame in t.frames.iter().map(Some).chain([None]) {
            match frame {
                Some(f) => {
                    let packet = t.packet(f, &mut bytes).unwrap();
                    dec.submit(&packet, f.pts, f.duration as i64, f.key)
                        .unwrap()
                }
                None => dec.finish().unwrap(),
            }
            while let Some(sample) = dec.receive().unwrap() {
                if count == 0 {
                    println!("Output {:?}", sample.format);
                }
                count += 1;
                total += sample.data.len();
                nonzero |= sample.data.iter().any(|&b| b != 0);
                range.0 = range.0.min(sample.pts_us);
                range.1 = range.1.max(sample.pts_us + sample.duration_us);
            }
        }
        println!("decoded {count} samples {total} bytes, time range {range:?}");
        assert!(count > 0 && total > 1024 && range.1 > range.0);
        if filename == "bear-ac3-only-frag.mp4" {
            assert_eq!(count, t.frames.len());
            assert_eq!(total, count * 1536 * 2 * 2);
            assert!(nonzero);
        } else if filename == "test.mp4" && !t.is_video() {
            // WPT's fragmented clip uses 141 identical AAC stereo silence
            // units. Check the input and exact PCM length as well as zeros.
            assert_eq!(count, 141);
            assert_eq!(total, 141 * 1024 * 2 * 2);
            for f in &t.frames {
                assert_eq!(
                    t.packet(f, &mut bytes).unwrap(),
                    [0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c]
                );
            }
            assert!(!nonzero);
        } else {
            assert!(nonzero);
        }
        if t.is_video() {
            assert_eq!(count, t.frames.len());
        }
    }
}
#[test]
#[ignore = "WPT media/movie_5.mp4 and OS codecs"]
fn wpt_movie_5_mp4() {
    verify("movie_5.mp4");
}
#[test]
#[ignore = "WPT media-source/mp4/test.mp4 and OS codecs"]
fn wpt_fragmented_mp4() {
    verify("test.mp4");
}

#[test]
#[ignore = "WPT media/sound_5.mp3 and OS codecs"]
fn wpt_mp3() {
    verify("sound_5.mp3");
}

#[test]
#[ignore = "WPT media/movie_5.webm and Windows VP9 + Opus codecs"]
fn wpt_movie_5_webm() {
    verify("movie_5.webm");
}

#[test]
#[ignore = "WPT webcodecs/sfx.flac"]
fn wpt_flac_audio() {
    assert_eq!(can_play_type("audio/flac"), "probably");
    assert!(!MediaType::parse("audio/flac").unwrap().mse_enabled());
    let mut input = asset("sfx.flac");
    let movie = Movie::open(&mut input).unwrap();
    let track = &movie.tracks[0];
    assert_eq!(track.frames.len(), 3);
    let mut samples = Vec::new();
    for frame in &track.frames {
        samples.extend(track.packet(frame, &mut input).unwrap());
    }
    assert_eq!(samples.len(), 10240 * 2);
    // Reference PCM checked against the digest in the WPT STREAMINFO.
    assert_eq!(ferrum_net::Sha2::Sha256.hash(&samples), [
        0x64, 0xb6, 0x17, 0x96, 0xb9, 0x5f, 0x02, 0xd0,
        0x35, 0x30, 0xb7, 0xd9, 0x9b, 0xcc, 0x04, 0x89,
        0xbe, 0x89, 0x17, 0x34, 0xfc, 0xd5, 0x7b, 0x35,
        0x19, 0xf0, 0xc0, 0xe9, 0xc4, 0x97, 0xa9, 0xe5,
    ]);
    let p = Player::open(Source::Memory(input)).unwrap();
    p.configure(0., 1.);
    let first = wait_until(&p, |s| s.ready);
    assert_eq!(first.duration, 213_333);
    p.seek(100_000);
    wait_until(&p, |s| !s.seeking && s.position == 100_000);
    p.play();
    wait_until(&p, |s| s.ended);
}

#[test]
#[ignore = "Chromium media/test/data/bear-ac3-only-frag.mp4 and Windows AC-3 decoder"]
fn ac3_mp4_and_mse() {
    let name = "bear-ac3-only-frag.mp4";
    let mime = "audio/mp4; codecs=ac-3";
    assert_eq!(can_play_type(mime), "probably");
    assert!(MediaType::parse(mime).unwrap().mse_enabled());
    verify(name);
    let mut source = asset(name);
    let file = Movie::open(&mut source).unwrap();
    let b = buffer(&source, mime);
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, true).unwrap();
    let mut view = feed.observe(&mut 0).unwrap();
    let track = view.movie().tracks[0].clone();
    let original = &file.tracks[0];
    assert_eq!(track.frames.len(), original.frames.len());
    for (frame, input) in track.frames.iter().zip(&original.frames) {
        assert_eq!(track.packet(frame, &mut view).unwrap(), original.packet(input, &mut source).unwrap());
    }
}

#[test]
#[ignore = "WPT webcodecs/av1.mp4 and Windows AV1 decoder"]
fn wpt_av1_mp4() {
    verify("av1.mp4");
}

#[test]
#[ignore = "WPT webcodecs/h265.mp4 and Windows HEVC decoder"]
fn wpt_hevc_mp4() {
    let input = asset("h265.mp4");
    assert_eq!(can_play_type("video/mp4; codecs=hvc1.1.6.L60.90"), "probably");
    verify("h265.mp4");
    let p = Player::open(Source::Memory(input)).unwrap();
    p.configure(0., 1.);
    wait_until(&p, |s| s.ready && s.picture.is_some());
    p.seek(500_000);
    let after = wait_until(&p, |s| !s.seeking && s.position == 500_000);
    assert_eq!(after.picture.unwrap().pts, 500_000);
}

#[test]
#[ignore = "WPT webcodecs/h265.mp4 and Windows HEVC decoder"]
fn wpt_hevc_in_band_hev1_mse() {
    // Repackage the same access units as fragmented hev1. Move all hvcC
    // arrays into the key sample, leaving numOfArrays zero in the init.
    let mut input = asset("h265.mp4");
    let original = Movie::open(&mut input).unwrap().tracks.remove(0);
    let start = input.windows(4).position(|w| w == b"hvcC").unwrap() + 4;
    let mut config = input[start..start + 23].to_vec();
    assert_eq!(config[21] & 3, 3);
    let mut arrays = &input[start + 23..];
    let mut parameter_sets = Vec::new();
    let size = |src: &mut &[u8]| u16::from_be_bytes(take(src, 2).unwrap().try_into().unwrap());
    for _ in 0..config[22] {
        take(&mut arrays, 1).unwrap();
        for _ in 0..size(&mut arrays) {
            let len = size(&mut arrays);
            parameter_sets.extend_from_slice(&u32::from(len).to_be_bytes());
            parameter_sets.extend_from_slice(take(&mut arrays, len as usize).unwrap());
        }
    }
    config[22] = 0;
    let mut file = video_init(b"hev1", 240, 1000, &atom(b"hvcC", &config));
    let mut packets = Vec::new();
    let mut entries = Vec::new();
    for (i, frame) in original.frames.iter().enumerate() {
        let start = packets.len();
        if frame.key {
            packets.extend_from_slice(&parameter_sets);
        }
        packets.extend(input.read(frame.offset, frame.size as usize).unwrap());
        entries.extend(((packets.len() - start) as u32).to_be_bytes());
        entries.extend((if frame.key { 0x0200_0000u32 } else { 0x0101_0000u32 }).to_be_bytes());
        entries.extend(((frame.pts / 1000) as i32 - i as i32 * 100).to_be_bytes());
    }
    let moof = |offset: u32| {
        let mut tfhd = 0x0002_0008u32.to_be_bytes().to_vec();
        tfhd.extend(1u32.to_be_bytes());
        tfhd.extend(100u32.to_be_bytes());
        let mut trun = 0x0100_0e01u32.to_be_bytes().to_vec();
        trun.extend((original.frames.len() as u32).to_be_bytes());
        trun.extend(offset.to_be_bytes());
        trun.extend_from_slice(&entries);
        let mut traf = atom(b"tfhd", &tfhd);
        traf.extend(atom(b"trun", &trun));
        atom(b"moof", &atom(b"traf", &traf))
    };
    file.extend(moof(moof(0).len() as u32 + 8));
    file.extend(atom(b"mdat", &packets));
    let mime = "video/mp4; codecs=hev1.1.6.L93.B0";
    assert!(MediaType::parse(mime).unwrap().mse_enabled());
    let b = buffer(&file, mime);
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, true).unwrap();
    let mut view = feed.observe(&mut 0).unwrap();
    let track = view.movie().tracks[0].clone();
    assert_eq!(track.frames.len(), original.frames.len());
    for (frame, source) in track.frames.iter().zip(&original.frames) {
        assert_eq!(frame.pts, source.pts);
        assert_eq!(
            track.packet(frame, &mut view).unwrap(),
            original.packet(source, &mut input).unwrap()
        );
    }
    let p = Player::open(Source::Segmented(feed)).unwrap();
    p.configure(0., 1.);
    wait_until(&p, |s| s.ready && s.picture.is_some());
    p.seek(500_000);
    let after = wait_until(&p, |s| !s.seeking && s.position == 500_000);
    assert_eq!(after.picture.unwrap().pts, 500_000);
}

#[test]
#[ignore = "WPT webcodecs/vp8.webm and Windows VP8 decoder"]
fn wpt_vp8_webm() {
    verify("vp8.webm");
    let mime = "video/webm; codecs=vp8";
    assert_eq!(can_play_type(mime), "probably");
    assert!(MediaType::parse(mime).unwrap().mse_enabled());
    let b = buffer(&asset("vp8.webm"), mime);
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, true).unwrap();
    let player = Player::open(Source::Segmented(feed)).unwrap();
    player.configure(0., 1.);
    let first = wait_until(&player, |s| s.ready && s.picture.is_some());
    assert_eq!(first.picture.unwrap().pts, 0);
    player.seek(500_000);
    let after = wait_until(&player, |s| !s.seeking && s.position == 500_000);
    assert_eq!(after.picture.unwrap().pts, 500_000);
}

fn wait_until(p: &Player, check: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let s = p.snapshot();
        if let Some(e) = s.failed {
            panic!("{e}");
        }
        if check(&s) {
            return s;
        }
        assert!(
            std::time::Instant::now() < end,
            "Playback timed out at {}",
            s.position
        );
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}
#[test]
#[ignore = "Requires WPT media and OS codecs. No sound output."]
fn player_play_pause_seek_and_replay() {
    for file in ["movie_5.mp4", "movie_5.webm", "test.mp4"] {
        let path =
            std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join(file);
        let bytes = std::fs::read(path).unwrap();
        let mut bytes = Arc::<[u8]>::from(bytes);
        let source = Movie::open(&mut bytes).unwrap();
        let t = source.tracks.iter().find(|t| t.is_video()).unwrap();
        let Encoding::Encoded(cfg) = t.format() else {
            unreachable!()
        };
        let mut expected = std::collections::BTreeMap::new();
        let mut decoder = Decoder::open(cfg).unwrap();
        for f in &t.frames {
            decoder
                .submit(
                    &t.packet(f, &mut bytes).unwrap(),
                    f.pts,
                    f.duration as i64,
                    f.key,
                )
                .unwrap();
            while let Some(sample) = decoder.receive().unwrap() {
                expected.insert(
                    sample.pts_us,
                    ferrum_net::Sha2::Sha256.hash(&sample.rgba().unwrap()),
                );
            }
        }
        let distinct = expected
            .values()
            .collect::<std::collections::HashSet<_>>()
            .len();
        println!("{distinct} unique pictures in sequential decoding");
        let player = Player::open(Source::Memory(bytes)).unwrap();
        player.configure(0., 2.);
        let first = wait_until(&player, |s| s.ready && s.picture.is_some());
        assert!(!first.running);
        assert_eq!(first.buffered, [(0, first.duration)]);
        player.play();
        wait_until(&player, |s| s.position >= 350_000 && s.running);
        player.pause();
        let paused = wait_until(&player, |s| !s.running);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(player.snapshot().position, paused.position);
        player.seek(2_500_000);
        let seeked = wait_until(&player, |s| !s.seeking && s.position == 2_500_000);
        let frame = seeked.picture.unwrap();
        println!(
            "{file} sought to {} us, got {} us",
            seeked.position, frame.pts
        );
        assert!(frame.pts.abs_diff(seeked.position) < 70_000);
        let poster = first.picture.as_ref().unwrap();
        assert_eq!(
            expected[&poster.pts],
            ferrum_net::Sha2::Sha256.hash(&poster.rgba)
        );
        assert_eq!(
            expected[&frame.pts],
            ferrum_net::Sha2::Sha256.hash(&frame.rgba)
        );
        if distinct > 1 {
            assert!(frame.rgba != poster.rgba);
        }
        player.seek(first.duration - 220_000);
        player.play();
        let done = wait_until(&player, |s| s.ended);
        assert_eq!(done.position, first.duration);
        let last_pts = t.frames.iter().map(|f| f.pts).max().unwrap();
        assert_eq!(
            done.picture.as_ref().map(|pic| pic.pts),
            Some(last_pts),
            "{file} must present the final decoded picture"
        );
        player.play();
        let replayed = wait_until(&player, |s| s.running && !s.seeking);
        assert!(replayed.position < 300_000);
        assert!(replayed.picture.unwrap().pts < 300_000);
    }
}

pub(super) fn asset(name: &str) -> Arc<[u8]> {
    std::fs::read(
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join(name),
    )
    .unwrap()
    .into()
}
pub(super) fn buffer(data: &[u8], mime: &str) -> segments::Buffer {
    let mut b = segments::Buffer::new(&MediaType::parse(mime).unwrap()).unwrap();
    let mut input = data;
    for size in [1, 2, 3, 7, 19, 113, 2094, 1543, 1277].into_iter().cycle() {
        let n = size.min(input.len());
        b.append(&input[..n]).unwrap();
        input = &input[n..];
        if input.is_empty() {
            break;
        }
    }
    assert_eq!(b.pending(), 0);
    b
}
#[test]
#[ignore = "Requires WPT fMP4 and WebM, no codecs"]
fn source_buffer_arbitrary_boundaries() {
    for (file, mime) in [
        ("test.mp4", "video/mp4"),
        ("movie_5.webm", "video/webm"),
        ("test-a-128k-44100Hz-1ch.mp4", "audio/mp4"),
        ("test-v-128k-320x240-24fps-8kfr.mp4", "video/mp4"),
    ] {
        let mut input = asset(file);
        let movie = Movie::open(&mut input).unwrap();
        let mut b = buffer(&input, mime);
        println!("{file} duration={} ranges={:?}", movie.duration, b.ranges());
        let feed = segments::Feed::default();
        feed.publish(&[&b], None, false).unwrap();
        let mut view = feed.observe(&mut 0).unwrap();
        let copy = view.movie().clone();
        assert_eq!(copy.tracks.len(), movie.tracks.len());
        for track in &movie.tracks {
            let new = copy
                .tracks
                .iter()
                .find(|t| t.is_video() == track.is_video())
                .unwrap();
            assert_eq!(
                track.frames.len(),
                new.frames.len(),
                "{file} video={}",
                track.is_video()
            );
            for (a, b) in track.frames.iter().zip(&new.frames) {
                assert_eq!(
                    (a.pts, a.duration, a.key),
                    (b.pts, b.duration, b.key),
                    "{file}"
                );
                assert_eq!(
                    track.packet(a, &mut input).unwrap(),
                    new.packet(b, &mut view).unwrap(),
                    "{file}"
                );
            }
        }
        assert!(view.read(u64::MAX, 1).is_err());
        b.remove(0, i64::MAX);
        assert!(b.ranges().is_empty() && b.bytes() == 0);
        assert!(view.size() > 0);
    }
}

#[test]
#[ignore = "Requires WPT fMP4 and OS codecs. No sound output."]
fn mse_waits_for_new_data_and_seeks() {
    let input = asset("test.mp4");
    let cut = input
        .windows(4)
        .enumerate()
        .filter(|(_, x)| *x == b"moof")
        .nth(1)
        .unwrap()
        .0
        - 4;
    let mut b = buffer(&input[..cut], "video/mp4");
    let feed = segments::Feed::default();
    let p = Player::open(Source::Segmented(feed.clone())).unwrap();
    p.configure(0., 4.);
    p.play();
    wait_until(&p, |s| s.waiting && !s.ready);
    println!("first section ends {} us {:?}", b.duration(), b.ranges());
    feed.publish(&[&b], None, false).unwrap();
    let stalled = wait_until(&p, |s| s.waiting && s.ready);
    assert!(stalled.picture.is_some() && !stalled.ended && !stalled.running);
    p.seek(2_500_000);
    b.append(&input[cut..]).unwrap();
    feed.publish(&[&b], None, false).unwrap();
    let resumed = wait_until(&p, |s| s.running && s.position >= 2_500_000 && !s.seeking);
    assert!(resumed.picture.unwrap().pts.abs_diff(resumed.position) < 60_000);
    feed.publish(&[&b], None, true).unwrap();
    let ended = wait_until(&p, |s| s.ended);
    assert_eq!(ended.position, b.duration());
    let a = buffer(&asset("test-a-128k-44100Hz-1ch.mp4"), "audio/mp4");
    let v = buffer(&asset("test-v-128k-320x240-24fps-8kfr.mp4"), "video/mp4");
    let feed = segments::Feed::default();
    feed.publish(&[&a, &v], None, true).unwrap();
    let p = Player::open(Source::Segmented(feed)).unwrap();
    p.configure(0., 4.);
    p.play();
    let end = wait_until(&p, |s| s.ended);
    assert!(end.decoded >= 20 && end.picture.is_some());
}

#[test]
#[ignore = "Requires WPT media-source/mp4 320x240 and 640x480 clips and system AVC. No sound output."]
fn adaptive_avc_retains_parameter_sets_and_drains_delayed_frames() {
    let mut small = asset("test-v-128k-320x240-30fps-10kfr.mp4");
    let mut large = asset("test-v-128k-640x480-30fps-10kfr.mp4");
    let low = Movie::open(&mut small).unwrap();
    let high = Movie::open(&mut large).unwrap();
    let mut b = segments::Buffer::new(&MediaType::parse("video/mp4").unwrap()).unwrap();
    let start = |movie: &Movie| movie.tracks[0].frames.iter().map(|f| f.pts).min().unwrap();
    // The encoded B-frames leave an initial presentation offset.
    b.timestamp_offset = -start(&low);
    b.append(&small).unwrap();
    let mut offsets = vec![0, b.duration()];
    b.timestamp_offset = b.duration() - start(&high);
    b.append(&large).unwrap();
    offsets.push(b.duration());
    b.timestamp_offset = b.duration() - start(&low);
    b.append(&small).unwrap();
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, true).unwrap();
    let mut view = feed.observe(&mut 0).unwrap();
    let track = view.movie().tracks[0].clone();
    let mut cursor = 0;
    for (index, (movie, mut input)) in
        [(&low, small.clone()), (&high, large.clone()), (&low, small)]
            .into_iter()
            .enumerate()
    {
        let original = &movie.tracks[0];
        for f in &original.frames {
            let copy = &track.frames[cursor];
            assert_eq!(f.pts + offsets[index] - start(movie), copy.pts);
            assert_eq!(
                original.packet(f, &mut input).unwrap(),
                track.packet(copy, &mut view).unwrap()
            );
            assert_eq!(track.frame_format(copy).unwrap(), original.format());
            cursor += 1;
        }
    }
    assert_eq!(cursor, track.frames.len());
    assert_eq!(b.ranges(), [(0, b.duration())]);
    let p = Player::open(Source::Segmented(feed.clone())).unwrap();
    p.configure(0., 4.);
    p.play();
    let ended = wait_until(&p, |s| s.ended);
    assert_eq!(ended.decoded as usize, cursor);
    assert_eq!(
        ended.picture.as_ref().unwrap().pts,
        track.frames.iter().map(|f| f.pts).max().unwrap()
    );
    assert_eq!(ended.picture.unwrap().width, 320);
    for (i, width) in [(1, 640), (0, 320), (2, 320), (1, 640)] {
        let t = offsets[i] + 250_000;
        p.seek(t);
        let s = wait_until(&p, |s| !s.seeking && s.position == t);
        let pic = s.picture.unwrap();
        assert_eq!((pic.width, pic.height), (width, 3 * width / 4));
        assert!(pic.pts.abs_diff(t) < 40_000);
    }
    b.remove(0, offsets[1]);
    feed.publish(&[&b], None, true).unwrap();
    let t = offsets[1] + 350_000;
    p.seek(t);
    let s = wait_until(&p, |s| !s.seeking && s.position == t);
    assert_eq!(s.picture.unwrap().width, 640);
    println!(
        "Decoded {} frames. Representation boundaries at {:?} us",
        ended.decoded, offsets
    );
}

#[test]
#[ignore = "WPT AVC media-source fixtures and OS codecs. Measures NV12 delivery, not screen refresh."]
fn mse_nv12_delivery_at_sixty_frames_per_second() {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    let small = asset("test-v-128k-320x240-30fps-10kfr.mp4");
    let large = asset("test-v-128k-640x480-30fps-10kfr.mp4");
    let mut buffer = segments::Buffer::new(&MediaType::parse("video/mp4").unwrap()).unwrap();
    buffer.sequence = true;
    for clip in [&small, &large, &small, &large] {
        buffer.append(clip).unwrap();
    }
    let feed = segments::Feed::default();
    let player = Arc::new(Player::open(Source::Segmented(feed.clone())).unwrap());
    player.set_gpu_nv12_mode(true);
    player.configure(0., 2.);
    let frames = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::clone(&frames);
    let weak = Arc::downgrade(&player);
    player.set_frame_waker(Arc::new(move || {
        let Some(player) = weak.upgrade() else { return };
        let Some(picture) = player.snapshot().picture else { return };
        let mut frames = count.lock().unwrap();
        if frames.last().is_none_or(|&(_, t)| picture.pts != t) {
            frames.push((Instant::now(), picture.pts));
        }
    }));
    player.play();
    feed.publish(&[&buffer], None, true).unwrap();
    let view = feed.observe(&mut 0).unwrap();
    let track = &view.movie().tracks[0];
    let end = Instant::now() + Duration::from_secs(15);
    let done = loop {
        let s = player.snapshot();
        assert!(s.failed.is_none(), "{:?}", s.failed);
        if s.ended {
            break s;
        }
        assert!(Instant::now() < end, "timeout at {} us", s.position);
        std::thread::sleep(Duration::from_millis(5));
    };
    let frames = frames.lock().unwrap();
    assert!(frames.len() >= 2);
    assert!(frames.windows(2).all(|p| p[0].1 < p[1].1));
    for pair in frames.windows(2) {
        let gap = pair[1].0.duration_since(pair[0].0);
        if gap > Duration::from_millis(30) {
            println!("NV12 gap {gap:?} at {} -> {} us", pair[0].1, pair[1].1);
        }
    }
    let mut intervals: Vec<_> = frames
        .windows(2)
        .map(|p| p[1].0.duration_since(p[0].0).as_micros())
        .collect();
    intervals.sort_unstable();
    println!(
        "NV12 worker: {} of {} unique, {} dropped, p50={} us p95={} us max={} us",
        frames.len(), track.frames.len(), done.dropped,
        intervals[intervals.len() / 2],
        intervals[intervals.len() * 95 / 100],
        intervals.last().unwrap(),
    );
    // If the clock skips to a keyframe, unsubmitted packets are dropped but
    // are not decoder output. Every picture must still be accounted for.
    assert_eq!(done.presented + done.dropped, track.frames.len() as u64);
    assert!(done.decoded >= done.presented && done.decoded <= track.frames.len() as u64);
    let last = done.picture.unwrap();
    assert!(last.nv12.as_ref().is_some_and(|f| f.is_valid()));
    assert_eq!(last.pts, track.frames.iter().map(|f| f.pts).max().unwrap());
}

// Tiny EBML track and block records. These opaque sample bytes exercise
// indexing, not the codec, and do not require any platform extensions.
fn vp9_init(id: u8, width: u16) -> Vec<u8> {
    let mut bytes = vec![
        0x1a, 0x45, 0xdf, 0xa3, 0x87, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0x18, 0x53, 0x80,
        0x67, 0xff, 0x16, 0x54, 0xae, 0x6b, 0x99, 0xae, 0x97, 0xd7, 0x81, id, 0x83, 0x81, 1, 0x86,
        0x85, b'V', b'_', b'V', b'P', b'9', 0xe0, 0x88, 0xb0, 0x82,
    ];
    bytes.extend(width.to_be_bytes());
    bytes.extend([0xba, 0x82, 0, 180]);
    bytes
}
fn block(id: u8, time: u8, key: bool) -> [u8; 15] {
    [
        0x1f,
        0x43,
        0xb6,
        0x75,
        0x8a,
        0xe7,
        0x81,
        time,
        0xa3,
        0x85,
        0x80 | id,
        0,
        0,
        if key { 128 } else { 0 },
        time,
    ]
}
#[test]
fn vp8_and_vp9_webm_tracks_require_their_own_codec() {
    let mut data = vp9_init(1, 320);
    let pos = data.windows(5).position(|s| s == b"V_VP9").unwrap();
    data[pos..pos + 5].copy_from_slice(b"V_VP8");
    data.extend(block(1, 0, true));
    data.extend(block(1, 33, false));
    let mut bytes: Arc<[u8]> = data.into();
    let file = Movie::open(&mut bytes).unwrap();
    assert!(matches!(
        file.tracks[0].format(),
        Encoding::Encoded(Configuration::Video { codec: Codec::Vp8, .. })
    ));
    let vp8 = "video/webm; codecs=vp8";
    let vp9 = MediaType::parse("video/webm; codecs=vp9").unwrap();
    let mut wrong = segments::Buffer::new(&vp9).unwrap();
    assert!(wrong.append(&bytes).is_err());
    let mut b = buffer(&bytes, vp8);
    assert!(!b.ranges().is_empty());
    assert!(b.append(&vp9_init(1, 320)).is_err());
    assert_eq!(can_play_type(vp8) == "probably", Decoder::supports(Codec::Vp8));
}

#[test]
fn mse_identical_segment_retry_preserves_cursor_but_changed_content_replaces_it() {
    let mime = MediaType::parse("video/webm; codecs=vp9").unwrap();
    let mut buffer = segments::Buffer::new(&mime).unwrap();
    let mut data = vp9_init(1, 320);
    data.extend(block(1, 0, true));
    data.extend(block(1, 33, false));
    data.extend(block(1, 66, false));
    buffer.append(&data).unwrap();
    let mut revision = 0;
    let feed = segments::Feed::default();
    feed.publish(&[&buffer], None, false).unwrap();
    let original = feed.observe(&mut revision).unwrap();
    let retained = buffer.bytes();
    let before = buffer.ranges();
    assert_eq!(feed.buffered_end(0), Some(buffer.duration()));
    assert_eq!(feed.buffered_end(1_000_000), None);
    buffer.append(&data).unwrap();
    feed.publish(&[&buffer], None, false).unwrap();
    assert_eq!(buffer.bytes(), retained);
    assert_eq!(buffer.ranges(), before);
    assert!(feed.observe(&mut revision).is_none(), "retry replaced the decoder cursor");
    buffer.append(&block(1, 0, true)).unwrap();
    assert_eq!(buffer.bytes(), retained, "retrying the keyframe lost dependent frames");
    assert_eq!(buffer.ranges(), before);

    // Same timestamps, frame count, resolution and byte lengths. A changed
    // packet must still replace its old contents and invalidate the feed.
    *data.last_mut().unwrap() = 99;
    buffer.append(&data).unwrap();
    feed.publish(&[&buffer], None, false).unwrap();
    let mut changed = feed.observe(&mut revision).unwrap();
    let track = changed.movie().tracks[0].clone();
    let last = track.frames.last().unwrap();
    assert_eq!(track.packet(last, &mut changed).unwrap(), [99]);
    assert_ne!(last.offset, original.movie().tracks[0].frames.last().unwrap().offset);
    assert_eq!(buffer.bytes(), retained);
    assert_eq!(buffer.ranges(), before);

    // Identical bytes appended at a new timestamp are a new interval.
    buffer.timestamp_offset = 1_000_000;
    buffer.append(&data).unwrap();
    feed.publish(&[&buffer], None, false).unwrap();
    assert_eq!(buffer.ranges().len(), 2);
    assert_eq!(feed.buffered_end(500_000), None);
    assert_eq!(feed.buffered_end(1_000_000), Some(buffer.duration()));
}

#[test]
#[ignore = "WPT muxed fMP4 and WebM, no decoder required"]
fn mse_retried_muxed_segments_keep_the_published_index() {
    for (filename, mime) in [("test.mp4", "video/mp4"), ("movie_5.webm", "video/webm")] {
        let input = asset(filename);
        let mut b = buffer(&input, mime);
        let feed = segments::Feed::default();
        let mut revision = 0;
        feed.publish(&[&b], None, false).unwrap();
        feed.observe(&mut revision).unwrap();
        let before = (b.bytes(), b.ranges());
        b.append(&input).unwrap();
        feed.publish(&[&b], None, false).unwrap();
        assert_eq!((b.bytes(), b.ranges()), before, "{filename}");
        assert!(feed.observe(&mut revision).is_none(), "{filename}");
    }
}

#[test]
fn incomplete_appends_do_not_republish_the_same_decoder_index() {
    let mime = MediaType::parse("video/webm; codecs=vp9").unwrap();
    let mut b = segments::Buffer::new(&mime).unwrap();
    let mut start = vp9_init(1, 320);
    start.extend(block(1, 0, true));
    start.extend(block(1, 33, false));
    b.append(&start).unwrap();
    let feed = segments::Feed::default();
    let mut revision = 0;
    feed.publish(&[&b], None, false).unwrap();
    let first = feed.observe(&mut revision).unwrap();
    let before = b.ranges();
    let tail = block(1, 66, false);
    for byte in &tail[..tail.len() - 1] {
        b.append(std::slice::from_ref(byte)).unwrap();
        feed.publish(&[&b], None, false).unwrap();
        assert_eq!(b.ranges(), before);
        assert!(feed.observe(&mut revision).is_none());
    }
    b.append(&tail[tail.len() - 1..]).unwrap();
    feed.publish(&[&b], None, false).unwrap();
    let next = feed.observe(&mut revision).unwrap();
    assert_eq!(first.movie().tracks[0].frames.len(), 2);
    assert_eq!(next.movie().tracks[0].frames.len(), 3);
    assert_ne!(b.ranges(), before);
    feed.publish(&[&b], Some(5_000_000), false).unwrap();
    assert_eq!(feed.observe(&mut revision).unwrap().duration, 5_000_000);
    feed.publish(&[&b], None, true).unwrap();
    assert!(feed.observe(&mut revision).unwrap().ended);
    b.remove(0, i64::MAX);
    feed.publish(&[&b], None, false).unwrap();
    assert!(b.ranges().is_empty());
    assert!(feed.observe(&mut revision).unwrap().ranges.is_empty());
}

#[test]
#[ignore = "WPT independent AVC/AAC fragments, no decoder required"]
fn mse_buffered_is_empty_until_every_active_track_has_samples() {
    let video = buffer(&asset("test-v-128k-320x240-24fps-8kfr.mp4"), "video/mp4");
    let input = asset("test-a-128k-44100Hz-1ch.mp4");
    let cut = input.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let mut audio = buffer(&input[..cut], "audio/mp4");
    let feed = segments::Feed::default();
    feed.publish(&[&video, &audio], None, false).unwrap();
    assert!(feed.buffered().is_empty());
    audio.append(&input[cut..]).unwrap();
    feed.publish(&[&video, &audio], None, false).unwrap();
    assert_eq!(
        feed.buffered(),
        [(video.ranges()[0].0, video.duration().min(audio.duration()))]
    );
    feed.publish(&[&video, &audio], None, true).unwrap();
    assert_eq!(feed.buffered()[0].1, video.duration().max(audio.duration()));
    audio.remove(0, i64::MAX);
    feed.publish(&[&video, &audio], None, false).unwrap();
    assert!(feed.buffered().is_empty());
    feed.publish(&[&video], None, false).unwrap();
    assert_eq!(feed.buffered(), video.ranges());
}

#[test]
fn adaptive_webm_preserves_descriptions_and_requires_random_access() {
    let mime = MediaType::parse("video/webm; codecs=vp9").unwrap();
    let mut b = segments::Buffer::new(&mime).unwrap();
    let mut bytes = vp9_init(1, 320);
    bytes.extend(block(1, 0, true));
    bytes.extend(block(1, 33, false));
    // A second init and its first non-key frame share the same append.
    bytes.extend(vp9_init(3, 640));
    bytes.extend(block(3, 66, false));
    b.append(&bytes).unwrap();
    b.append(&block(3, 99, false)).unwrap();
    b.append(&block(3, 132, true)).unwrap();
    b.append(&block(3, 165, false)).unwrap();
    let feed = segments::Feed::default();
    feed.publish(&[&b], None, false).unwrap();
    let mut old = feed.observe(&mut 0).unwrap();
    let t = old.movie().tracks[0].clone();
    let mut decoded = Vec::new();
    for frame in &t.frames {
        let Encoding::Encoded(Configuration::Video { width, .. }) = t.frame_format(frame).unwrap()
        else {
            panic!()
        };
        decoded.push((*width, frame.pts, t.packet(frame, &mut old).unwrap()));
    }
    assert_eq!(
        decoded,
        [
            (320, 0, vec![0]),
            (320, 33000, vec![33]),
            (640, 132000, vec![132]),
            (640, 165000, vec![165])
        ]
    );
    let before = b.ranges();
    let mut wrong = vp9_init(4, 720);
    let pos = wrong.windows(5).position(|s| s == b"V_VP9").unwrap();
    wrong[pos..pos + 5].copy_from_slice(b"V_AV1");
    assert!(b.append(&wrong).is_err());
    assert_eq!(b.ranges(), before);
    b.abort();
    b.remove(0, 100000);
    feed.publish(&[&b], None, true).unwrap();
    let remaining = feed.observe(&mut 0).unwrap();
    let recent = &remaining.movie().tracks[0];
    assert_eq!(recent.frames.len(), 2);
    assert_eq!(
        recent.frame_format(&recent.frames[0]).unwrap(),
        t.frame_format(&t.frames[2]).unwrap()
    );
    assert_eq!(t.packet(&t.frames[0], &mut old).unwrap(), [0]);
}

#[test]
fn track_continuation_preserves_decoder_across_appends_and_front_evictions() {
    let make_video = |frames: &[(u64, i64, bool)]| {
        let mut t = Track::new(
            1,
            Encoding::Encoded(Configuration::Video {
                codec: Codec::Vp9,
                width: 640,
                height: 360,
                fps_num: 30,
                fps_den: 1,
            }),
            1000,
        )
        .unwrap();
        for &(offset, pts, key) in frames {
            t.frames.push(Frame {
                description: 0,
                offset,
                pts,
                size: 100,
                duration: 33_333,
                key,
            });
            t.duration = t.duration.max(pts + 33_333);
        }
        t
    };

    let base = [
        (100, 0, true),
        (200, 33_333, false),
        (300, 66_666, false),
        (400, 100_000, true),
        (500, 133_333, false),
    ];
    let old = make_video(&base);

    // 1. Pure tail append preserves mid-stream and end-of-stream cursors.
    let mut appended = base.to_vec();
    appended.push((600, 166_666, false));
    let new_appended = make_video(&appended);
    assert_eq!(new_appended.find_continuation(&old, 3, 0), Some((3, 0)));
    assert_eq!(new_appended.find_continuation(&old, 5, 0), Some((5, 0)));

    // 2. Front eviction before cursor shifts cursor without dropping live decoder.
    let evicted = make_video(&appended[2..]);
    assert_eq!(evicted.find_continuation(&old, 4, 0), Some((2, 0)));

    // 3. Front eviction right up to the cursor matches the next unsubmitted frame at index 0.
    let evicted_exact = make_video(&appended[3..]);
    assert_eq!(evicted_exact.find_continuation(&old, 3, 0), Some((0, 0)));

    // 4. Video non-keyframe across a >150 ms discontinuity rejects continuation (forces resync).
    let mut gapped = base.to_vec();
    gapped.push((700, 500_000, false));
    let new_gapped = make_video(&gapped);
    assert_eq!(new_gapped.find_continuation(&old, 5, 0), None);

    // 5. Keyframe after discontinuity IS allowed to continue cleanly.
    let mut gapped_key = base.to_vec();
    gapped_key.push((700, 500_000, true));
    let new_gapped_key = make_video(&gapped_key);
    assert_eq!(new_gapped_key.find_continuation(&old, 5, 0), Some((5, 0)));

    // 6. Tail truncation deleting the cursor returns None.
    let truncated = make_video(&base[..2]);
    assert_eq!(truncated.find_continuation(&old, 4, 0), None);
}

#[test]
fn mse_track_ranges_tolerate_micro_gaps_and_split_real_holes() {
    let mime = MediaType::parse("video/webm; codecs=vp9").unwrap();
    let mut b = segments::Buffer::new(&mime).unwrap();
    let mut seg1 = vp9_init(1, 320);
    seg1.extend(block(1, 0, true));
    seg1.extend(block(1, 33, false));
    b.append(&seg1).unwrap();
    // 43.7 ms gap between end(66.3 ms) and 110 ms stays merged (no micro-hole stall).
    let mut seg2 = Vec::new();
    seg2.extend(block(1, 110, true));
    seg2.extend(block(1, 143, false));
    b.append(&seg2).unwrap();
    assert_eq!(b.ranges().len(), 1);
    assert_eq!(b.ranges()[0].0, 0);
    assert!(b.ranges()[0].1 >= 176_000);

    // Real >200 ms gap splits cleanly into two buffered ranges.
    b.timestamp_offset = 400_000;
    b.append(&block(1, 0, true)).unwrap();
    assert_eq!(b.ranges().len(), 2);
    assert_eq!(b.ranges()[1].0, 400_000);
}

fn atom(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend(((8 + payload.len()) as u32).to_be_bytes());
    out.extend(tag);
    out.extend(payload);
    out
}

fn video_init(tag: &[u8; 4], height: u16, duration: u32, extra: &[u8]) -> Vec<u8> {
    let mut entry = vec![0u8; 78];
    entry[6..8].copy_from_slice(&1u16.to_be_bytes());
    entry[24..26].copy_from_slice(&320u16.to_be_bytes());
    entry[26..28].copy_from_slice(&height.to_be_bytes());
    entry.extend_from_slice(extra);

    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(atom(tag, &entry));
    let stbl = atom(b"stbl", &atom(b"stsd", &stsd));
    let minf = atom(b"minf", &stbl);
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mut hdlr = vec![0u8; 12];
    hdlr[8..12].copy_from_slice(b"vide");
    let mut mdia_payload = atom(b"mdhd", &mdhd);
    mdia_payload.extend(atom(b"hdlr", &hdlr));
    mdia_payload.extend(minf);
    let mdia = atom(b"mdia", &mdia_payload);

    let mut tkhd = vec![0u8; 20];
    tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
    let mut trak_payload = atom(b"tkhd", &tkhd);
    trak_payload.extend(mdia);
    let trak = atom(b"trak", &trak_payload);

    let mut mvhd = vec![0u8; 20];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd[16..20].copy_from_slice(&duration.to_be_bytes());
    let mut moov_payload = atom(b"mvhd", &mvhd);
    moov_payload.extend(trak);
    let mut file = atom(b"ftyp", b"isom\0\0\0\0");
    file.extend(atom(b"moov", &moov_payload));
    file
}

#[test]
fn fmp4_sample_depends_on_marks_non_keyframe() {
    let mut tfhd = Vec::new();
    tfhd.extend(0x0002_0018u32.to_be_bytes()); // default-base-is-moof | default-duration | default-size
    tfhd.extend(1u32.to_be_bytes()); // track id
    tfhd.extend(33u32.to_be_bytes()); // default duration (33 ms)
    tfhd.extend(4u32.to_be_bytes()); // default size (4 bytes)

    let build_moof = |data_offset: i32| {
        let mut trun = Vec::new();
        trun.extend(0x0000_0401u32.to_be_bytes()); // data-offset | sample-flags
        trun.extend(3u32.to_be_bytes()); // 3 samples
        trun.extend(data_offset.to_be_bytes());
        trun.extend(0x0200_0000u32.to_be_bytes()); // sample_depends_on=2, sync=0 -> key
        trun.extend(0x0100_0000u32.to_be_bytes()); // sample_depends_on=1, non_sync=0 -> NOT key
        trun.extend(0x0001_0000u32.to_be_bytes()); // sample_is_non_sync_sample=1 -> NOT key
        let mut traf_payload = atom(b"tfhd", &tfhd);
        traf_payload.extend(atom(b"trun", &trun));
        atom(b"moof", &atom(b"traf", &traf_payload))
    };
    let moof_size = build_moof(0).len() as i32;
    let moof = build_moof(moof_size + 8);
    let mdat = atom(b"mdat", &[0u8; 12]);

    let mut file = video_init(b"vp09", 180, 100, &[]);
    file.extend(moof);
    file.extend(mdat);

    let mut bytes: Arc<[u8]> = Arc::from(file);
    let movie = Movie::open(&mut bytes).unwrap();
    assert_eq!(movie.tracks.len(), 1);
    let keys: Vec<bool> = movie.tracks[0].frames.iter().map(|f| f.key).collect();
    assert_eq!(keys, vec![true, false, false]);
}

#[test]
fn pcm_player_rate_seek_and_replay_without_codecs() {
    let mut data =
        b"RIFF\x24\x7d\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\0\x7d\0\0"
            .to_vec();
    data.resize(32044, 0);
    let player = Player::open(Source::Memory(Arc::from(data))).unwrap();
    player.configure(0.0, 2.0);
    let ready = wait_until(&player, |s| s.ready);
    assert_eq!(ready.duration, 2_000_000);
    assert_eq!(ready.buffered, vec![(0, 2_000_000)]);

    player.play();
    wait_until(&player, |s| s.running && s.position >= 150_000);
    player.configure(0.0, 1.0);
    player.pause();
    let paused = wait_until(&player, |s| !s.running);
    std::thread::sleep(std::time::Duration::from_millis(30));
    assert_eq!(player.snapshot().position, paused.position);

    player.seek(1_850_000);
    let seeked = wait_until(&player, |s| !s.seeking && s.position == 1_850_000);
    assert!(!seeked.ended);

    player.play();
    let done = wait_until(&player, |s| s.ended);
    assert_eq!(done.position, 2_000_000);
    // A volume/rate change wakes the stopped worker. It must not clear
    // "ended" and strand the next play() at the duration.
    player.configure(0.0, 1.25);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(player.snapshot().ended);

    player.play();
    let replayed = wait_until(&player, |s| s.running && !s.seeking && s.position < 500_000);
    assert!(replayed.failed.is_none());
}

#[test]
fn mse_evict_played_cuts_strictly_at_keyframe_behind_safety_margin() {
    let mime = MediaType::parse("video/webm; codecs=vp9").unwrap();
    let mut b = segments::Buffer::new(&mime).unwrap();
    let mut init = vp9_init(1, 320);
    // GOP 0: [0.0s .. 2.0s)
    init.extend(block(1, 0, true));
    b.append(&init).unwrap();
    b.timestamp_offset = 1_000_000;
    b.append(&block(1, 0, false)).unwrap();
    // GOP 1: [2.0s .. 4.0s)
    b.timestamp_offset = 2_000_000;
    b.append(&block(1, 0, true)).unwrap();
    b.timestamp_offset = 3_000_000;
    b.append(&block(1, 0, false)).unwrap();
    // GOP 2: [4.0s .. 6.0s)
    b.timestamp_offset = 4_000_000;
    b.append(&block(1, 0, true)).unwrap();
    b.timestamp_offset = 5_000_000;
    b.append(&block(1, 0, false)).unwrap();

    let full_bytes = b.bytes();
    assert!(full_bytes > 0);
    // At current_time = 3.5s, safety cutoff = 1.5s; GOP 1 starts at 2.0s > 1.5s, so GOP 0 spans up to 2.0s > 1.5s?
    // Wait: GOP 1 keyframe is at 2.0s > 1.5s, so no keyframe after GOP 0 is <= 1.5s — nothing evicted yet!
    assert_eq!(b.evict_played(3_500_000, 1, full_bytes), 0);
    assert_eq!(b.ranges()[0].0, 0);

    // At current_time = 4.5s, safety cutoff = 2.5s; GOP 1 keyframe is at 2.0s <= 2.5s,
    // so GOP 0 [0..2.0s) is evicted cleanly while GOP 1 [2.0..4.0s) retains its keyframe!
    let freed = b.evict_played(4_500_000, 1, full_bytes);
    assert!(freed > 0 && b.bytes() < full_bytes);
    assert_eq!(b.ranges()[0].0, 2_000_000);
}

#[test]
fn mse_evict_played_preserves_open_gop_leading_b_frames_and_never_truncates_single_unit_audio() {
    // 1. Video open-GOP in decode order: K1 (pts=2.066s) followed by leading B-frames
    // B1a (pts=2.000s < K1.pts), B1b (pts=2.033s < K1.pts), and P1 (pts=2.100s > K1.pts).
    let v_mime = MediaType::parse("video/webm; codecs=vp9").unwrap();
    let mut vb = segments::Buffer::new(&v_mime).unwrap();
    let mut gop0 = vp9_init(1, 320);
    gop0.extend(block(1, 0, true));
    vb.append(&gop0).unwrap();
    vb.timestamp_offset = 1_000_000;
    vb.append(&block(1, 0, false)).unwrap();

    // Build a single WebM Cluster (one storage `Unit`) containing K1, B1a, B1b, P1 in decode order.
    let mut open_gop_cluster = vec![0x1f, 0x43, 0xb6, 0x75, 0x9f, 0xe7, 0x81, 0];
    for (rel_ms, key, tag) in [(66u8, true, 10u8), (0, false, 11), (33, false, 12), (100, false, 13)] {
        open_gop_cluster.extend([0xa3, 0x85, 0x81, 0, rel_ms, if key { 128 } else { 0 }, tag]);
    }
    vb.timestamp_offset = 2_000_000;
    vb.append(&open_gop_cluster).unwrap();

    let v_before = vb.bytes();
    // At current_time = 4.2s (safe_limit = 2.2s >= K1.pts 2.066s), GOP 0 is evicted while
    // K1 AND all 3 trailing decode-order frames (B1a, B1b, P1) of GOP 1 MUST survive intact!
    let v_freed = vb.evict_played(4_200_000, 1, v_before);
    assert!(v_freed > 0 && vb.bytes() < v_before);
    let feed = segments::Feed::default();
    feed.publish(&[&vb], None, false).unwrap();
    let snap = feed.observe(&mut 0).unwrap();
    let retained_pts: Vec<(i64, bool)> = snap.movie().tracks[0]
        .frames
        .iter()
        .map(|f| (f.pts, f.key))
        .collect();
    assert_eq!(
        retained_pts,
        vec![
            (2_066_000, true),
            (2_000_000, false),
            (2_033_000, false),
            (2_100_000, false),
        ],
        "open-GOP leading B-frames and dependent P-frame after cut keyframe must be preserved"
    );

    // 2. Audio-only single-`Unit` protection: cutting mid-`Unit` would free 0 bytes, so
    // `evict_played` must NOT discard playable audio until a later `Unit` boundary is <= safe_limit.
    let a_mime = MediaType::parse("audio/webm; codecs=opus").unwrap();
    let mut ab = segments::Buffer::new(&a_mime).unwrap();
    let mut opus_unit0 = vec![
        0x1a, 0x45, 0xdf, 0xa3, 0x87, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0x18, 0x53, 0x80,
        0x67, 0xff, 0x16, 0x54, 0xae, 0x6b, 0xab, 0xae, 0xa9, 0xd7, 0x81, 1, 0x83, 0x81, 2, 0x86,
        0x86, b'A', b'_', b'O', b'P', b'U', b'S', 0xe1, 0x83, 0x9f, 0x81, 1, 0x63, 0xa2, 0x93,
    ];
    opus_unit0.extend_from_slice(b"OpusHead");
    opus_unit0.extend_from_slice(&[1, 1, 0, 0, 0x80, 0xbb, 0, 0, 0, 0, 0]);
    // Cluster 0 with 4 Opus frames at 0ms, 60ms, 120ms, 180ms inside one `append` (`Unit 0`).
    opus_unit0.extend([0x1f, 0x43, 0xb6, 0x75, 0x9f, 0xe7, 0x81, 0]);
    for rel_ms in [0u8, 60, 120, 180] {
        opus_unit0.extend([0xa3, 0x85, 0x81, 0, rel_ms, 128, 0xf8]);
    }
    ab.append(&opus_unit0).unwrap();
    let a_unit0_bytes = ab.bytes();
    // current_time = 2.1s => safe_limit = 0.1s (100ms), which falls inside `Unit 0` [0..180ms].
    // Must NOT truncate frames [0, 60ms] for 0 freed bytes!
    assert_eq!(ab.evict_played(2_100_000, 1, a_unit0_bytes), 0);
    assert_eq!(ab.bytes(), a_unit0_bytes);
    assert_eq!(ab.ranges()[0].0, 0);

    // Append `Unit 1` starting at 2.0s; at current_time = 4.5s (safe_limit = 2.5s >= 2.0s),
    // `Unit 0` is evicted cleanly at the `Unit 1` boundary, freeing real memory!
    ab.timestamp_offset = 2_000_000;
    ab.append(&block(1, 0, true)).unwrap();
    let a_two_units = ab.bytes();
    let a_freed = ab.evict_played(4_500_000, 1, a_two_units);
    assert!(a_freed > 0 && ab.bytes() < a_two_units);
    assert_eq!(ab.ranges()[0].0, 2_000_000);
}
