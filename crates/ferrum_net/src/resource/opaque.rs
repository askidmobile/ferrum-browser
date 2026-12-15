//! Additional checks on cross-origin element responses with no CORS
//! permission. Keep obvious private documents out of the page process,
//! even if the caller labels the request as an image or a classic script.
use crate::{HttpResponse, ResourceKind};

pub(crate) fn check(response: &HttpResponse, kind: ResourceKind) -> Result<(), String> {
    let content_type = response.content_type().unwrap_or("");
    let normalized = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mime = normalized.as_str();
    let body = &response.body[..response.body.len().min(1024)];
    if allowed(mime, kind, response.status, response.nosniff, body) {
        Ok(())
    } else {
        Err("SecurityError: blocked opaque document response".into())
    }
}

fn allowed(mime: &str, kind: ResourceKind, status: u16, nosniff: bool, body: &[u8]) -> bool {
    if javascript_mime(mime) || matches!(mime, "text/css" | "image/svg+xml") {
        return true;
    }
    if !(200..300).contains(&status) {
        return false;
    }
    if matches!(
        mime,
        "text/html"
            | "application/json"
            | "text/json"
            | "text/xml"
            | "application/xml"
            | "application/pdf"
            | "text/csv"
            | "text/event-stream"
            | "application/zip"
            | "application/gzip"
            | "application/x-gzip"
            | "application/msword"
            | "application/x-protobuf"
            | "application/x-protobuffer"
            | "application/vnd.apple.mpegurl"
            | "audio/mpegurl"
            | "multipart/byteranges"
            | "multipart/signed"
    ) || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || mime.starts_with("application/vnd.ms-")
        || mime.starts_with("application/vnd.openxmlformats-")
    {
        return false;
    }
    if nosniff && mime == "text/plain" {
        return false;
    }
    if kind == ResourceKind::Media
        && status == 206
        && (mime.starts_with("video/")
            || mime.starts_with("audio/")
            || mime == "application/octet-stream")
    {
        // Non-initial chunks need not start on a frame or box boundary.
        return true;
    }
    if looks_protected(body) {
        return false;
    }
    if mime.starts_with("audio/") || mime.starts_with("video/") {
        return kind == ResourceKind::Media;
    }
    if mime.starts_with("image/") {
        return kind == ResourceKind::Image;
    }
    if nosniff && matches!(kind, ResourceKind::Style | ResourceKind::Script) {
        return false;
    }
    true
}

fn looks_protected(bytes: &[u8]) -> bool {
    let b = bytes
        .strip_prefix(&[0xef, 0xbb, 0xbf])
        .unwrap_or(bytes)
        .trim_ascii_start();
    if b.is_empty() {
        return false;
    }
    let html: [&[u8]; 17] = [
        b"<!doctype",
        b"<html",
        b"<head",
        b"<script",
        b"<iframe",
        b"<title",
        b"<body",
        b"<div",
        b"<table",
        b"<meta",
        b"<link",
        b"<form",
        b"<style",
        b"<input",
        b"<a ",
        b"<?xml",
        b"%pdf-",
    ];
    if html.into_iter().any(|mark| {
        b.get(..mark.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(mark))
    }) {
        return true;
    }
    if b.starts_with(b")]}'") || b.starts_with(b"for(;;);") || b.starts_with(b"while(1);") {
        return true;
    }
    // Reject object-shaped JSON and lists of objects. An array literal
    // starting a JavaScript bundle is otherwise common.
    if b[0] == b'{' {
        return b[1..].trim_ascii_start().starts_with(b"\"");
    }
    if b[0] == b'[' {
        return b[1..].trim_ascii_start().starts_with(b"{");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn documents_cannot_be_requested_as_cross_origin_script_or_image() {
        for kind in [
            ResourceKind::Image,
            ResourceKind::Style,
            ResourceKind::Script,
            ResourceKind::Media,
        ] {
            for (ct, body) in [
                ("text/html", "<p>ok"),
                ("text/plain", "\u{feff}\n<!DOCtype html>"),
                ("application/problem+json", "{}"),
                ("application/xml", "a"),
                ("", " \n{\"k\":0}"),
                ("text/plain", ")]}'\n[1]"),
                ("application/pdf", ""),
                ("text/csv", "a,b"),
            ] {
                assert!(
                    !allowed(ct, kind, 200, false, body.as_bytes()),
                    "{kind:?} {ct}"
                );
            }
            assert!(!allowed("application/json", kind, 206, false, b"data"));
        }
        assert!(allowed(
            "text/javascript",
            ResourceKind::Script,
            200,
            true,
            b"callback({})"
        ));
        assert!(allowed("text/css", ResourceKind::Style, 200, true, b"p{}"));
        assert!(allowed(
            "image/svg+xml",
            ResourceKind::Image,
            200,
            true,
            b"<?xml"
        ));
        assert!(allowed("video/mp4", ResourceKind::Media, 206, true, b"{\""));
        assert!(!allowed(
            "text/plain",
            ResourceKind::Script,
            200,
            true,
            b"ok"
        ));
    }
}

pub fn javascript_mime(mime: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}
