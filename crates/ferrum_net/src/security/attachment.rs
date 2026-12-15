//! RFC 6266 attachment names are suggestions, never paths.
use crate::{Url, url::percent_decode};

fn international(value: &str) -> Option<String> {
    let mut fields = value.splitn(3, '\'');
    let charset = fields.next()?;
    let language = fields.next()?;
    let escaped = fields.next()?;
    if !language
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let raw = escaped.as_bytes();
    for (i, b) in raw.iter().enumerate() {
        if *b == b'%'
            && !raw
                .get(i + 1..i + 3)
                .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
        {
            return None;
        }
    }
    let bytes = percent_decode(escaped);
    if charset.eq_ignore_ascii_case("UTF-8") {
        String::from_utf8(bytes).ok()
    } else if charset.eq_ignore_ascii_case("ISO-8859-1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        None
    }
}

// Quoted semicolons are part of a name. Keep backslashes which may
// separate path segments on Windows until the final component is chosen.
fn next_part(input: &str) -> (&str, &str) {
    let mut quoted = false;
    let mut chars = input.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' if quoted => {
                chars.next();
            }
            '"' => quoted = !quoted,
            ';' if !quoted => return (&input[..i], &input[i + 1..]),
            _ => {}
        }
    }
    (input, "")
}

pub fn extract_attachment_filename(disposition: &str, fallback_url: &Url) -> Option<String> {
    let (kind, mut rest) = next_part(disposition);
    if !kind.trim().eq_ignore_ascii_case("attachment") {
        return None;
    }
    let mut basic = None;
    while !rest.is_empty() {
        let (part, next) = next_part(rest);
        rest = next;
        let Some((key, raw)) = part.split_once('=') else {
            continue;
        };
        let value = raw.trim();
        if key.trim().eq_ignore_ascii_case("filename*") {
            if let Some(name) = international(value).filter(|n| !n.trim().is_empty()) {
                return Some(sanitize_filename(&name));
            }
        } else if basic.is_none() && key.trim().eq_ignore_ascii_case("filename") {
            let value = value.trim_matches(['"', '\'']);
            if !value.is_empty() {
                basic = Some(value);
            }
        }
    }
    if let Some(value) = basic {
        return Some(sanitize_filename(value));
    }
    let path = fallback_url.path.rsplit('/').next().unwrap_or_default();
    Some(sanitize_filename(&String::from_utf8_lossy(
        &percent_decode(path),
    )))
}

fn limit(s: &str) -> String {
    // Leave room for collision prefixes. Keep a short extension visible
    // when reducing very long names, including on UTF-8 filesystems.
    const LIMIT: usize = 218;
    if s.len() <= LIMIT {
        return s.to_owned();
    }
    let ext = s
        .rfind('.')
        .filter(|i| s.len() - i <= 36)
        .map_or("", |i| &s[i..]);
    let mut end = LIMIT - ext.len();
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ext}", s[..end].trim_end_matches([' ', '.']))
}

pub fn sanitize_filename(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = leaf
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c,'<'|'>'|':'|'"'|'|'|'?'|'*'|'\u{061c}'|'\u{200e}'|'\u{200f}'
            |'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{2028}'|'\u{2029}'|'\u{feff}')
        })
        .collect();
    let clean = limit(clean.trim_matches(|c: char| c == '.' || c.is_whitespace()));
    if clean.is_empty() {
        return "download.bin".to_string();
    }
    if ferrum_platform::files::reserved_device_name(&clean) {
        return format!("_{clean}");
    }
    clean
}

#[test]
fn filenames_support_unicode_and_preserve_the_last_extension() {
    let url = Url::parse("https://test.invalid/some%20file?x").unwrap();
    let pick = |s| extract_attachment_filename(s, &url).unwrap();
    assert_eq!(
        pick("attachment; filename*=UTF-8'ru'%D0%A4%20%2B.txt; filename=a.txt"),
        "Ф +.txt"
    );
    assert_eq!(
        pick("attachment; filename=f.txt; filename*=UTF-8''%FF"),
        "f.txt"
    );
    assert_eq!(pick("attachment; filename=\"a;b.pdf\""), "a;b.pdf");
    assert_eq!(
        pick("attachment; filename*=UTF-8''..%2Fstatus.txt"),
        "status.txt"
    );
    assert_eq!(pick("Attachment"), "some file");
    assert!(extract_attachment_filename("attachment-x; filename=a", &url).is_none());
    assert_eq!(sanitize_filename("...  .   "), "download.bin");
    assert_eq!(sanitize_filename("lpt9.bat"), "_lpt9.bat");
    assert_eq!(sanitize_filename("foo\u{202e}image.exe"), "fooimage.exe");
    let name = sanitize_filename(&format!("{}.txt.exe", "ф".repeat(500)));
    assert!(name.len() <= 218 && name.ends_with(".exe"));
}
