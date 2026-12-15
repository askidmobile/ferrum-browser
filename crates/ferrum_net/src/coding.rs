//! Incremental HTTP Content-Encoding pipeline supporting `gzip`, `x-gzip`,
//! `deflate` (RFC 1950 zlib / RFC 1951 raw), `br` (RFC 7932 Brotli), and up to
//! 8 stacked encodings applied in reverse header order with strict output caps.

use crate::{
    brotli::BrotliStream,
    deflate::{GzipStream, HttpDeflateStream},
};

enum Stage {
    Gzip(GzipStream),
    Deflate(HttpDeflateStream),
    Brotli(BrotliStream),
}

impl Stage {
    fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        match self {
            Self::Gzip(s) => s.push(input, out),
            Self::Deflate(s) => s.push(input, out),
            Self::Brotli(s) => s.push(input, out),
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        match self {
            Self::Gzip(s) => s.finish(out),
            Self::Deflate(s) => s.finish(out),
            Self::Brotli(s) => s.finish(out),
        }
    }
}

pub(crate) struct ContentDecoder {
    stages: Vec<Stage>,
}

fn header_codings(fields: &[(String, String)]) -> String {
    fields
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(",")
}

/// Returns true iff all `Content-Encoding` tokens are recognized (up to 8 layers).
pub(crate) fn supported_headers(fields: &[(String, String)]) -> bool {
    let encodings = header_codings(fields);
    if encodings.trim().is_empty() {
        return true;
    }
    for (i, coding) in encodings.rsplit(',').map(str::trim).enumerate() {
        if i >= 8 {
            return false;
        }
        if !matches!(coding, "" | "identity" | "gzip" | "x-gzip" | "deflate" | "br") {
            return false;
        }
    }
    true
}

impl ContentDecoder {
    pub(crate) fn from_headers(
        fields: &[(String, String)],
        limit: usize,
    ) -> Result<Option<Self>, String> {
        let encodings = header_codings(fields);
        if encodings.trim().is_empty() {
            return Ok(None);
        }
        let mut stages = Vec::new();
        for (i, coding) in encodings.rsplit(',').map(str::trim).enumerate() {
            if i >= 8 {
                return Err("Too many HTTP content encodings".into());
            }
            match coding {
                "" | "identity" => continue,
                "gzip" | "x-gzip" => stages.push(Stage::Gzip(GzipStream::new(limit))),
                "deflate" => stages.push(Stage::Deflate(HttpDeflateStream::new(limit))),
                "br" => stages.push(Stage::Brotli(BrotliStream::new(limit))),
                _ => return Err("Unsupported HTTP content encoding".into()),
            }
        }
        if stages.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Self { stages }))
        }
    }

    pub(crate) fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        if self.stages.len() == 1 {
            return self.stages[0].push(input, out);
        }
        let mut current = Vec::new();
        self.stages[0].push(input, &mut current)?;
        let last = self.stages.len() - 1;
        for stage in &mut self.stages[1..last] {
            if current.is_empty() {
                return Ok(());
            }
            let mut next = Vec::new();
            stage.push(&current, &mut next)?;
            current = next;
        }
        if !current.is_empty() {
            self.stages.last_mut().unwrap().push(&current, out)?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        if self.stages.len() == 1 {
            return self.stages[0].finish(out);
        }
        let mut carry = Vec::new();
        self.stages[0].finish(&mut carry)?;
        let last = self.stages.len() - 1;
        for stage in &mut self.stages[1..last] {
            let mut next = Vec::new();
            if !carry.is_empty() {
                stage.push(&carry, &mut next)?;
            }
            stage.finish(&mut next)?;
            carry = next;
        }
        let final_stage = self.stages.last_mut().unwrap();
        if !carry.is_empty() {
            final_stage.push(&carry, out)?;
        }
        final_stage.finish(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deflate::{MAX_DECOMPRESSED_BYTES, compress_zlib, crc32};

    fn make_gzip_stored(chunks: &[&[u8]]) -> Vec<u8> {
        let mut gz = vec![0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0, 0xFF];
        let mut total_crc = 0u32;
        let mut total_len = 0u32;
        for (i, &c) in chunks.iter().enumerate() {
            let bfinal = if i + 1 == chunks.len() { 0x01 } else { 0x00 };
            gz.push(bfinal);
            let n = c.len() as u16;
            gz.extend_from_slice(&n.to_le_bytes());
            gz.extend_from_slice(&(!n).to_le_bytes());
            gz.extend_from_slice(c);
            total_crc = crc32(total_crc, c);
            total_len = total_len.wrapping_add(c.len() as u32);
        }
        gz.extend_from_slice(&total_crc.to_le_bytes());
        gz.extend_from_slice(&total_len.to_le_bytes());
        gz
    }

    #[test]
    fn stacked_br_deflate_streams_incrementally_and_rejects_truncation() {
        let data = vec![
            120, 156, 147, 159, 207, 250, 163, 119, 74, 222, 61, 151, 208, 182, 105, 10, 57, 249,
            166, 221, 201, 91, 29, 216, 66, 110, 107, 50, 0, 0, 144, 218, 10, 79,
        ];
        let hdrs = vec![("Content-Encoding".into(), "br, deflate".into())];
        let mut dec = ContentDecoder::from_headers(&hdrs, MAX_DECOMPRESSED_BYTES)
            .unwrap()
            .unwrap();
        let mut out = Vec::new();
        for chunk in data.chunks(3) {
            dec.push(chunk, &mut out).unwrap();
        }
        dec.finish(&mut out).unwrap();
        assert_eq!(out, b"hello world ".repeat(120));

        // Truncated stream must error on finish
        let mut trunc = ContentDecoder::from_headers(&hdrs, MAX_DECOMPRESSED_BYTES)
            .unwrap()
            .unwrap();
        let mut out2 = Vec::new();
        trunc.push(&data[..data.len() - 3], &mut out2).unwrap();
        assert!(trunc.finish(&mut out2).is_err());
    }

    #[test]
    fn gzip_emits_first_block_before_second_block_arrives() {
        let gz = make_gzip_stored(&[b"first-chunk!", b"second-chunk!"]);
        let split = 10 + 5 + b"first-chunk!".len();
        let hdrs = vec![("Content-Encoding".into(), "gzip".into())];
        let mut dec = ContentDecoder::from_headers(&hdrs, MAX_DECOMPRESSED_BYTES)
            .unwrap()
            .unwrap();
        let mut out = Vec::new();
        dec.push(&gz[..split], &mut out).unwrap();
        assert_eq!(&out, b"first-chunk!");
        out.clear();
        dec.push(&gz[split..], &mut out).unwrap();
        dec.finish(&mut out).unwrap();
        assert_eq!(&out, b"second-chunk!");
    }

    #[test]
    fn deflate_zlib_respects_output_limit() {
        let payload = vec![b'A'; 4096];
        let z = compress_zlib(&payload);
        let hdrs = vec![("Content-Encoding".into(), "deflate".into())];
        let mut dec = ContentDecoder::from_headers(&hdrs, 2048).unwrap().unwrap();
        let mut out = Vec::new();
        assert!(dec.push(&z, &mut out).is_err());
    }
}
