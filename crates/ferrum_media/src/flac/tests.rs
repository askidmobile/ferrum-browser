use super::*;

// Construct a complete stream containing one block of 16 samples. None
// of these tests require an installed codec, a network, or a sound card.
fn stream(assignment: u8, body: &[u8]) -> Vec<u8> {
    let mut bytes = b"fLaC\x80\0\0\x22".to_vec();
    bytes.extend([0, 16, 0, 16, 0, 0, 0, 0, 0, 0]);
    let stereo = u64::from(assignment > 0);
    bytes.extend(((48000u64 << 44) | (stereo << 41) | (15 << 36) | 16).to_be_bytes());
    bytes.extend([0; 16]);
    let mut frame = vec![255, 248, 0x6a, assignment << 4 | 8, 0, 15];
    frame.push(crc8(&frame));
    frame.extend_from_slice(body);
    frame.extend(frame.iter().copied().fold(0, update).to_be_bytes());
    bytes.extend(frame);
    bytes
}

fn pack(fields: &[(u32, i32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    for &(width, value) in fields {
        for i in (0..width).rev() {
            if pos % 8 == 0 {
                out.push(0);
            }
            out[pos / 8] |= (((value >> i) & 1) << (7 - pos % 8)) as u8;
            pos += 1;
        }
    }
    out
}

fn samples(data: &[u8]) -> Res<Vec<i16>> {
    let mut input: Arc<[u8]> = data.into();
    let movie = Movie::open(&mut input)?;
    let track = &movie.tracks[0];
    let packet = track.packet(&track.frames[0], &mut input)?;
    audio::pcm(&packet, 16, false)
}

#[test]
fn zero_crc_and_false_sync_inside_verbatim_data_do_not_split_frames() {
    let mut body = vec![2, 0x12, 0x34];
    let prefix = stream(0, &body);
    body.extend_from_slice(&prefix[prefix.len() - 2..]);
    assert_eq!(stream(0, &body)[42..54].iter().copied().fold(0, update), 0);
    body.extend([255, 248, 0, 0]); // sync followed by an invalid header
    body.resize(33, 0);
    let pcm = samples(&stream(0, &body)).unwrap();
    assert_eq!(pcm.len(), 16);
    assert_eq!(pcm[0], 0x1234);
    assert_eq!(pcm[2], -8);
    // Even a plausible next header cannot start another block once the
    // declared total has been reached by the current frame.
    let candidate = [255, 248, 0x6a, 8, 1, 15];
    body[5..11].copy_from_slice(&candidate);
    body[11] = crc8(&candidate);
    assert_eq!(samples(&stream(0, &body)).unwrap().len(), 16);
}

#[test]
fn header_crosses_input_chunk_and_last_block_may_be_shorter() {
    let large = 65532u16;
    let mut bytes = stream(1, &[]);
    bytes.truncate(42);
    bytes[8..10].copy_from_slice(&large.to_be_bytes());
    bytes[10..12].copy_from_slice(&large.to_be_bytes());
    bytes[22..26].copy_from_slice(&(u32::from(large) + 16).to_be_bytes());
    let mut frame = vec![255, 248, 0x7a, 0x18, 0];
    frame.extend((large - 1).to_be_bytes());
    frame.push(crc8(&frame));
    for _ in 0..2 {
        frame.push(2);
        frame.resize(frame.len() + usize::from(large) * 2, 0);
    }
    frame.extend(frame.iter().copied().fold(0, update).to_be_bytes());
    assert_eq!(frame.len(), 256 * 1024 - 4);
    bytes.extend(frame);
    let mut tail = vec![255, 248, 0x6a, 0x18, 1, 15];
    tail.push(crc8(&tail));
    tail.extend([0, 0, 5, 0, 255, 249]);
    tail.extend(tail.iter().copied().fold(0, update).to_be_bytes());
    bytes.extend(tail);
    let mut input: Arc<[u8]> = bytes.into();
    let movie = Movie::open(&mut input).unwrap();
    let t = &movie.tracks[0];
    assert_eq!(t.frames.len(), 2);
    let data = t.packet(&t.frames[1], &mut input).unwrap();
    assert_eq!(audio::pcm(&data, 16, false).unwrap(), [5, -7].repeat(16));
}

#[test]
fn stereo_assignments_reconstruct_signed_17_bit_side_and_odd_difference() {
    for (assignment, wa, a, wb, b) in [
        (1, 16, -30000, 16, 29999),
        (8, 16, -30000, 17, -59999),
        (9, 17, -59999, 16, 29999),
        (10, 16, -1, 17, -59999),
    ] {
        let body = pack(&[(8, 0), (wa, a), (8, 0), (wb, b)]);
        assert_eq!(
            samples(&stream(assignment, &body)).unwrap(),
            [-30000, 29999].repeat(16)
        );
    }
    let overflow = pack(&[(8, 0), (16, 32767), (8, 0), (17, -1)]);
    assert!(samples(&stream(8, &overflow)).is_err());
}

#[test]
fn constant_verbatim_fixed_lpc_and_escape_partitions() {
    let constant = pack(&[(8, 1), (3, 1), (13, -2)]); // 3 wasted bits
    assert_eq!(samples(&stream(0, &constant)).unwrap(), [-16; 16]);
    let mut raw = vec![2];
    for i in -8i16..8 {
        raw.extend(i.to_be_bytes());
    }
    assert_eq!(
        samples(&stream(0, &raw)).unwrap(),
        (-8..8).collect::<Vec<_>>()
    );
    // Fixed order 1. Rice parameter 0, fifteen signed +1 residuals.
    let mut ramp = vec![(8, 18), (16, 1234), (6, 0), (4, 0)];
    ramp.extend([(3, 1); 15]);
    assert_eq!(
        samples(&stream(0, &pack(&ramp))).unwrap(),
        (1234..1250).collect::<Vec<_>>()
    );
    // One LPC coefficient of 1 and two escaped partitions of width zero.
    let lpc = pack(&[
        (8, 64),
        (16, -1),
        (4, 1),
        (5, 0),
        (2, 1),
        (2, 1),
        (4, 1),
        (5, 31),
        (5, 0),
        (5, 31),
        (5, 0),
    ]);
    assert_eq!(samples(&stream(0, &lpc)).unwrap(), [-1; 16]);
}

#[test]
fn invalid_metadata_headers_truncation_and_corrupt_frames_are_rejected() {
    let bytes = stream(0, &[0, 0, 1]);
    let mut depth24 = bytes.clone();
    depth24[20..22].copy_from_slice(&[1, 0x70]);
    assert!(samples(&depth24).is_err());
    for n in 0..bytes.len() {
        assert!(samples(&bytes[..n]).is_err(), "length {n}");
    }
    for (index, value) in [
        (4, 0xff),
        (7, 33),
        (9, 0),
        (11, 15),
        (20, 64),
        (21, 0x70),
        (25, 17),
        (42, 0),
        (45, 1),
        (47, 16),
        (49, 1),
        (52, 0),
    ] {
        let mut bad = bytes.clone();
        bad[index] = value;
        assert!(samples(&bad).is_err(), "index {index}");
    }
    for body in [
        &[0x80, 0, 0][..],
        &[4, 0, 0],
        &[1, 0, 0],
        &[0, 0, 1, 0],
        &[2, 1, 0],
        &[16, 0xff, 0],
        &[16, 0x3c, 0],
        &[64, 0, 0, 0xf0],
        &[126, 0, 0],
    ] {
        assert!(samples(&stream(0, body)).is_err(), "{body:?}");
    }
}

#[test]
fn resource_limits_reject_oversize_input_before_reading() {
    struct Oversize;
    impl Bytes for Oversize {
        fn size(&self) -> u64 {
            256 * 1024 * 1024 + 1
        }
        fn read(&mut self, _: u64, _: usize) -> Res<Vec<u8>> {
            panic!("oversize stream should be rejected before indexing")
        }
    }
    assert_eq!(parse(&mut Oversize).unwrap_err(), LIMIT);
    let mut bytes = stream(0, &[0, 0, 1]);
    bytes[17] = 8; // maximum frame length smaller than the actual frame
    assert!(samples(&bytes).is_err());
    let mut bytes = stream(0, &[0, 0, 1]);
    bytes[21..26].fill(255); // implausible 36-bit sample count
    assert!(samples(&bytes).is_err());
}
