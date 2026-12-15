//! Binary-safe multipart form serialization and parsing shared by HTML
//! submissions, fetch, Response.formData() and XMLHttpRequest.
use crate::{
    JsRuntime, JsVal,
    blob::{self, Blob, extend},
    pairs::Pairs,
};

fn escaped(s: &str) -> String {
    s.replace('\r', "%0D")
        .replace('\n', "%0A")
        .replace('"', "%22")
}
pub(crate) fn encode(rt: &JsRuntime, pairs: &Pairs) -> Result<(String, Vec<u8>), &'static str> {
    use std::fmt::Write;
    let mut random = [0u8; 18];
    ferrum_platform::secure_random(&mut random)
        .map_err(|_| "Cannot generate multipart boundary")?;
    let mut boundary = "----FerrumBoundary".to_owned();
    for byte in random {
        let _ = write!(&mut boundary, "{byte:02x}");
    }
    let mut out = Vec::new();
    for (name, v) in &pairs.list {
        let name = escaped(&crate::forms::line_endings(name));
        let line = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"");
        extend(&mut out, line.as_bytes())?;
        if let Some(b) = blob::read(rt, v) {
            let filename = escaped(b.file.as_ref().map(|f| f.0.as_str()).unwrap_or("blob"));
            let ty = if b.mime.is_empty() {
                "application/octet-stream"
            } else {
                &b.mime
            };
            let header = format!("; filename=\"{filename}\"\r\nContent-Type: {ty}\r\n\r\n");
            extend(&mut out, header.as_bytes())?;
            extend(&mut out, b.bytes())?;
        } else if let JsVal::Str(s) = v {
            extend(&mut out, b"\r\n\r\n")?;
            extend(&mut out, crate::forms::line_endings(s).as_bytes())?;
        }
        extend(&mut out, b"\r\n")?;
    }
    extend(&mut out, format!("--{boundary}--\r\n").as_bytes())?;
    Ok((format!("multipart/form-data; boundary={boundary}"), out))
}

fn parameter<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (_, mut s) = line.split_once(';')?;
    loop {
        let (name, val) = s.trim().split_once('=')?;
        let val = val.trim_start();
        let (value, rest) = if let Some(val) = val.strip_prefix('"') {
            let (v, r) = val.split_once('"')?;
            (v, r.trim_start().strip_prefix(';'))
        } else {
            let mut chunks = val.splitn(2, ';');
            (chunks.next()?.trim_end(), chunks.next())
        };
        if name.trim_end().eq_ignore_ascii_case(key) {
            return Some(value);
        }
        s = rest?;
    }
}

fn delimiter(s: &[u8], marker: &[u8]) -> Option<usize> {
    s.windows(marker.len()).enumerate().find_map(|(i, b)| {
        if b != marker {
            return None;
        }
        let tail = &s[i + marker.len()..];
        (tail.starts_with(b"\r\n") || tail.starts_with(b"--")).then_some(i)
    })
}
fn parse(rt: &mut JsRuntime, mime: &str, bytes: &[u8]) -> Option<Vec<(String, JsVal)>> {
    let b = parameter(mime, "boundary")?;
    if b.is_empty() || b.len() > 70 || !b.is_ascii() || b.contains(['\r', '\n', '\0']) {
        return None;
    }
    let marker = format!("\r\n--{b}");
    let marker = marker.as_bytes();
    let mut data = bytes.strip_prefix(&marker[2..])?;
    let mut entries = Vec::new();
    while !data.starts_with(b"--") {
        if entries.len() >= 100_000 {
            return None;
        }
        data = data.strip_prefix(b"\r\n")?;
        let end = data
            .windows(4)
            .take(64 * 1024)
            .position(|w| w == b"\r\n\r\n")?;
        let head = std::str::from_utf8(&data[..end]).ok()?;
        data = &data[end + 4..];
        let end = delimiter(data, marker)?;
        let content = &data[..end];
        data = &data[end + marker.len()..];
        let header = |key: &str| {
            head.split("\r\n")
                .filter_map(|s| s.split_once(':'))
                .find_map(|(k, v)| k.eq_ignore_ascii_case(key).then_some(v.trim()))
        };
        let disp = header("content-disposition")?;
        if !disp
            .split(';')
            .next()?
            .trim()
            .eq_ignore_ascii_case("form-data")
        {
            return None;
        }
        let name = parameter(disp, "name")?.to_string();
        let value = if let Some(filename) = parameter(disp, "filename") {
            let mut file = Blob::new(
                content.to_vec(),
                header("content-type").unwrap_or("text/plain"),
            );
            file.file = Some((filename.into(), blob::now()));
            file.into_value(rt)
        } else {
            JsVal::str(String::from_utf8_lossy(content))
        };
        entries.push((name, value));
    }
    Some(entries)
}
pub(crate) fn form_data(rt: &mut JsRuntime, mime: &str, data: &[u8]) -> Result<JsVal, JsVal> {
    let ty = mime.split(';').next().unwrap_or_default().trim();
    let items = if ty.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        crate::pairs::parse_query(&String::from_utf8_lossy(data))
    } else if ty.eq_ignore_ascii_case("multipart/form-data") {
        parse(rt, mime, data)
            .ok_or_else(|| rt.throw_str("TypeError: Invalid multipart form data"))?
    } else {
        return Err(rt.throw_str("TypeError: Expected a supported form media type"));
    };
    Ok(JsVal::Object(crate::pairs::new(
        rt,
        crate::pairs::Kind::Form,
        items,
    )))
}
