//! Pure-Rust Base64 encoder and decoder (standard & URL-safe).

const ENCODE_TABLE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut chunks = input.chunks_exact(3);
    for c in &mut chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(ENCODE_TABLE[((n >> 18) & 63) as usize] as char);
        out.push(ENCODE_TABLE[((n >> 12) & 63) as usize] as char);
        out.push(ENCODE_TABLE[((n >> 6) & 63) as usize] as char);
        out.push(ENCODE_TABLE[(n & 63) as usize] as char);
    }
    let rem = chunks.remainder();
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(ENCODE_TABLE[((n >> 18) & 63) as usize] as char);
        out.push(ENCODE_TABLE[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(ENCODE_TABLE[((n >> 18) & 63) as usize] as char);
        out.push(ENCODE_TABLE[((n >> 12) & 63) as usize] as char);
        out.push(ENCODE_TABLE[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

fn decode_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

pub fn decode(input: &str) -> Result<Vec<u8>, String> {
    let mut clean = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = decode_val(b).ok_or_else(|| format!("Invalid Base64 character: 0x{b:02X}"))?;
        clean.push(val);
    }

    let mut out = Vec::with_capacity((clean.len() * 3) / 4);
    let mut chunks = clean.chunks_exact(4);
    for c in &mut chunks {
        let n = ((c[0] as u32) << 18)
            | ((c[1] as u32) << 12)
            | ((c[2] as u32) << 6)
            | (c[3] as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
    }
    let rem = chunks.remainder();
    match rem.len() {
        0 => {}
        2 => {
            let n = ((rem[0] as u32) << 18) | ((rem[1] as u32) << 12);
            out.push(((n >> 16) & 0xFF) as u8);
        }
        3 => {
            let n = ((rem[0] as u32) << 18) | ((rem[1] as u32) << 12) | ((rem[2] as u32) << 6);
            out.push(((n >> 16) & 0xFF) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
        }
        _ => return Err(String::from("Invalid Base64 length")),
    }
    Ok(out)
}
