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
        if filename == "test.mp4" && !t.is_video() {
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
        player.play();
        let replayed = wait_until(&player, |s| s.running && !s.seeking);
        assert!(replayed.position < 300_000);
        assert!(replayed.picture.unwrap().pts < 300_000);
    }
}

fn asset(name: &str) -> Arc<[u8]> {
    std::fs::read(
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join(name),
    )
    .unwrap()
    .into()
}
fn buffer(data: &[u8], mime: &str) -> segments::Buffer {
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

#[test]
fn fmp4_sample_depends_on_marks_non_keyframe() {
    fn atom(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend(((8 + payload.len()) as u32).to_be_bytes());
        out.extend(tag);
        out.extend(payload);
        out
    }
    let mut vp09 = vec![0u8; 78];
    vp09[6..8].copy_from_slice(&1u16.to_be_bytes());
    vp09[24..26].copy_from_slice(&320u16.to_be_bytes());
    vp09[26..28].copy_from_slice(&180u16.to_be_bytes());

    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(atom(b"vp09", &vp09));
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
    mvhd[16..20].copy_from_slice(&100u32.to_be_bytes());
    let mut moov_payload = atom(b"mvhd", &mvhd);
    moov_payload.extend(trak);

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

    let mut file = atom(b"ftyp", b"isom\0\0\0\0");
    file.extend(atom(b"moov", &moov_payload));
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

    player.play();
    let replayed = wait_until(&player, |s| s.running && !s.seeking && s.position < 500_000);
    assert!(replayed.failed.is_none());
}
