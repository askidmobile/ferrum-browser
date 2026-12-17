//! Retrieve the user's preferred OS UI languages as ordered BCP-47 tags.
//!
//! Callers map these tags against supported UI locales and fall back to
//! English when none match or when the list is empty (e.g. `C`/`POSIX`).

const MAX_UI_LANGUAGES_BUF: usize = 16_384;

/// Returns the user's preferred OS UI languages in priority order as BCP-47
/// tags (for example `["ru-RU", "en-US"]`). Returns an empty `Vec` when no
/// locale can be determined or when the POSIX locale is explicitly `C`/`POSIX`.
pub fn preferred_languages() -> Vec<String> {
    #[cfg(windows)]
    {
        windows_preferred_languages()
    }
    #[cfg(not(windows))]
    {
        let lc_all = std::env::var("LC_ALL").ok();
        let lc_messages = std::env::var("LC_MESSAGES").ok();
        let language = std::env::var("LANGUAGE").ok();
        let lang = std::env::var("LANG").ok();
        parse_posix_env(
            lc_all.as_deref(),
            lc_messages.as_deref(),
            language.as_deref(),
            lang.as_deref(),
        )
    }
}

fn push_unique(out: &mut Vec<String>, tag: String) {
    if !tag.is_empty() && !out.iter().any(|existing| existing.eq_ignore_ascii_case(&tag)) {
        out.push(tag);
    }
}

/// Parses a Win32 double-NUL terminated UTF-16 string list (`PZZWSTR`),
/// stopping at the first empty entry so trailing buffer bytes are ignored.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_double_nul_utf16(buf: &[u16]) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let end = buf[start..]
            .iter()
            .position(|&unit| unit == 0)
            .map_or(buf.len(), |rel| start + rel);
        if end == start {
            // Double-NUL terminator reached.
            break;
        }
        if let Ok(decoded) = String::from_utf16(&buf[start..end]) {
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                push_unique(&mut out, trimmed.to_owned());
            }
        }
        start = end.saturating_add(1);
    }
    out
}

#[cfg(windows)]
fn windows_preferred_languages() -> Vec<String> {
    // WinNls.h / winnt.h constants verified against Windows 10/11 SDK.
    const MUI_LANGUAGE_NAME: u32 = 0x0000_0008;
    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            dwFlags: u32,
            pulNumLanguages: *mut u32,
            pwszLanguagesBuffer: *mut u16,
            pcchLanguagesBuffer: *mut u32,
        ) -> i32;
        fn GetUserDefaultLocaleName(lpLocaleName: *mut u16, cchLocaleName: i32) -> i32;
        fn GetSystemDefaultLocaleName(lpLocaleName: *mut u16, cchLocaleName: i32) -> i32;
        fn GetLastError() -> u32;
    }

    // Two-call sizing loop; retry if the user's preferred language list grows
    // between the sizing query and the buffer fill.
    for _ in 0..3 {
        let mut num_langs: u32 = 0;
        let mut buf_len: u32 = 0;
        // SAFETY: Passing a null buffer with `buf_len = 0` queries the required
        // UTF-16 code-unit count (including double-NUL). No pointers are retained.
        let ok = unsafe {
            GetUserPreferredUILanguages(
                MUI_LANGUAGE_NAME,
                &mut num_langs,
                std::ptr::null_mut(),
                &mut buf_len,
            )
        };
        if ok == 0 || buf_len == 0 || (buf_len as usize) > MAX_UI_LANGUAGES_BUF {
            break;
        }
        let mut buf = vec![0u16; buf_len as usize];
        // SAFETY: `buf` is writable for `buf_len` UTF-16 code units for the
        // duration of this synchronous Win32 call and is not retained.
        let ok = unsafe {
            GetUserPreferredUILanguages(
                MUI_LANGUAGE_NAME,
                &mut num_langs,
                buf.as_mut_ptr(),
                &mut buf_len,
            )
        };
        if ok != 0 {
            let used = (buf_len as usize).min(buf.len());
            let langs = parse_double_nul_utf16(&buf[..used]);
            if !langs.is_empty() {
                return langs;
            }
            break;
        }
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            break;
        }
    }

    // Fallback: user regional locale, then system default locale.
    let query_locale = |func: unsafe extern "system" fn(*mut u16, i32) -> i32| -> Option<String> {
        let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
        // SAFETY: `buf` has capacity `LOCALE_NAME_MAX_LENGTH` UTF-16 code units
        // as required by Win32; the call is synchronous and retains no pointer.
        let written = unsafe { func(buf.as_mut_ptr(), buf.len() as i32) };
        if written <= 1 {
            return None;
        }
        let limit = ((written as usize) - 1).min(buf.len());
        let end = buf[..limit]
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(limit);
        String::from_utf16(&buf[..end])
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };

    if let Some(tag) = query_locale(GetUserDefaultLocaleName) {
        return vec![tag];
    }
    if let Some(tag) = query_locale(GetSystemDefaultLocaleName) {
        return vec![tag];
    }
    Vec::new()
}

#[cfg_attr(windows, allow(dead_code))]
fn is_c_or_posix(raw: &str) -> bool {
    let trimmed = raw.trim();
    let before_mod = trimmed.split_once('@').map_or(trimmed, |(b, _)| b);
    let base = before_mod.split_once('.').map_or(before_mod, |(b, _)| b).trim();
    base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX")
}

#[cfg_attr(windows, allow(dead_code))]
fn normalize_posix_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (before_mod, modifier) = match trimmed.split_once('@') {
        Some((head, tail)) => (head, Some(tail)),
        None => (trimmed, None),
    };
    let base = before_mod
        .split_once('.')
        .map_or(before_mod, |(b, _)| b)
        .trim();
    if base.is_empty()
        || base.eq_ignore_ascii_case("C")
        || base.eq_ignore_ascii_case("POSIX")
    {
        return None;
    }

    let mut parts: Vec<String> = base
        .split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    if parts.is_empty() {
        return None;
    }

    if let Some(raw_mod) = modifier {
        let clean_mod = raw_mod
            .split_once('.')
            .map_or(raw_mod, |(m, _)| m)
            .trim()
            .to_ascii_lowercase();
        let script = match clean_mod.as_str() {
            "latin" | "latn" => Some("Latn"),
            "cyrillic" | "cyrl" => Some("Cyrl"),
            _ => None,
        };
        if let Some(script_tag) = script {
            let has_script = parts
                .get(1)
                .is_some_and(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_alphabetic()));
            if !has_script {
                parts.insert(1, script_tag.to_owned());
            }
        }
    }

    Some(parts.join("-"))
}

/// Resolves POSIX / GNU gettext locale environment variables (`LC_ALL`,
/// `LC_MESSAGES`, `LANGUAGE`, `LANG`) into an ordered list of BCP-47 tags.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn parse_posix_env(
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    language: Option<&str>,
    lang: Option<&str>,
) -> Vec<String> {
    let effective = [lc_all, lc_messages, lang]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty());

    // Per POSIX / GNU gettext, an explicit C or POSIX locale disables LANGUAGE
    // and prevents falling through from LC_ALL=C to LANG.
    if effective.is_some_and(is_c_or_posix) {
        return Vec::new();
    }

    let mut out = Vec::new();
    if let Some(list) = language {
        for entry in list.split(':') {
            if let Some(tag) = normalize_posix_tag(entry) {
                push_unique(&mut out, tag);
            }
        }
    }
    if let Some(eff) = effective
        && let Some(tag) = normalize_posix_tag(eff)
    {
        push_unique(&mut out, tag);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16_z(parts: &[&str]) -> Vec<u16> {
        let mut out = Vec::new();
        for p in parts {
            out.extend(p.encode_utf16());
            out.push(0);
        }
        out.push(0);
        out
    }

    #[test]
    fn parses_double_nul_utf16_list_and_stops_at_terminator() {
        let mut buf = utf16_z(&["ru-RU", "uk-UA", "en-US"]);
        // Append trailing garbage after the double-NUL terminator.
        buf.extend("de-DE".encode_utf16());
        buf.push(0);
        buf.push(0);
        assert_eq!(parse_double_nul_utf16(&buf), vec!["ru-RU", "uk-UA", "en-US"]);
    }

    #[test]
    fn double_nul_utf16_dedups_and_skips_invalid_surrogates() {
        let mut buf = Vec::new();
        buf.extend("ro-MD".encode_utf16());
        buf.push(0);
        // Lone surrogate entry should be skipped without aborting the rest.
        buf.push(0xD800);
        buf.push(0);
        buf.extend("RO-md".encode_utf16());
        buf.push(0);
        buf.extend("  en-US  ".encode_utf16());
        buf.push(0);
        buf.push(0);
        assert_eq!(parse_double_nul_utf16(&buf), vec!["ro-MD", "en-US"]);
        assert!(parse_double_nul_utf16(&[]).is_empty());
        assert!(parse_double_nul_utf16(&[0]).is_empty());
        assert!(parse_double_nul_utf16(&[0, 0]).is_empty());
    }

    #[test]
    fn posix_env_handles_c_posix_override_and_language_priority() {
        // Explicit LC_ALL=C overrides LANG and suppresses LANGUAGE.
        assert!(parse_posix_env(Some("C"), None, Some("ru_RU:uk"), Some("ru_RU.UTF-8")).is_empty());
        assert!(parse_posix_env(Some("C.UTF-8"), None, Some("de:fr"), Some("fr_FR")).is_empty());
        assert!(parse_posix_env(None, Some("POSIX"), Some("es"), Some("es_ES.UTF-8")).is_empty());

        // LANGUAGE colon list comes first, then effective category locale, deduped.
        assert_eq!(
            parse_posix_env(None, None, Some("uk_UA:ru_RU:C:en_US"), Some("ru_RU.UTF-8")),
            vec!["uk-UA", "ru-RU", "en-US"]
        );

        // LC_ALL beats LC_MESSAGES and LANG.
        assert_eq!(
            parse_posix_env(Some("ro_MD.UTF-8"), Some("fr_FR.UTF-8"), None, Some("de_DE.UTF-8")),
            vec!["ro-MD"]
        );

        // LC_MESSAGES beats LANG when LC_ALL is unset or empty.
        assert_eq!(
            parse_posix_env(Some(""), Some("tt_RU.UTF-8"), None, Some("en_US.UTF-8")),
            vec!["tt-RU"]
        );
    }

    #[test]
    fn posix_env_normalizes_codesets_and_script_modifiers() {
        assert_eq!(
            parse_posix_env(None, None, None, Some("uz_UZ.UTF-8@cyrillic")),
            vec!["uz-Cyrl-UZ"]
        );
        assert_eq!(
            parse_posix_env(None, None, None, Some("be_BY@latin")),
            vec!["be-Latn-BY"]
        );
        assert_eq!(
            parse_posix_env(None, None, None, Some("uz_Latn_UZ@latin")),
            vec!["uz-Latn-UZ"]
        );
        assert_eq!(
            parse_posix_env(None, None, None, Some("de_DE.UTF-8@euro")),
            vec!["de-DE"]
        );
        assert_eq!(
            parse_posix_env(None, None, Some("tg_TJ.UTF-8:ka_GE"), None),
            vec!["tg-TJ", "ka-GE"]
        );
    }

    #[test]
    fn preferred_languages_smoke_test() {
        let langs = preferred_languages();
        for tag in &langs {
            assert!(!tag.trim().is_empty());
            assert!(!tag.contains('\0'));
        }
        #[cfg(windows)]
        assert!(
            !langs.is_empty(),
            "Windows should report at least one preferred UI or default locale"
        );
    }
}
