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
