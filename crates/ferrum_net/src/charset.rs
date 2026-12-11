//! Character encoding detection and decoding (UTF-8, Windows-1251 Cyrillic,
//! Windows-1252 / ISO-8859-1, UTF-16LE, UTF-16BE).

const WIN1251_HIGH: [char; 128] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ',
    'ђ', '‘', '’', '“', '”', '•', '–', '—', '\u{0098}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ',
    '\u{00A0}', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{00AD}', '®', 'Ї',
    '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
    'А', 'Б', 'В', 'Г', 'Д', 'Е', 'Ж', 'З', 'И', 'Й', 'К', 'Л', 'М', 'Н', 'О', 'П',
    'Р', 'С', 'Т', 'У', 'Ф', 'Х', 'Ц', 'Ч', 'Ш', 'Щ', 'Ъ', 'Ы', 'Ь', 'Э', 'Ю', 'Я',
    'а', 'б', 'в', 'г', 'д', 'е', 'ж', 'з', 'и', 'й', 'к', 'л', 'м', 'н', 'о', 'п',
    'р', 'с', 'т', 'у', 'ф', 'х', 'ц', 'ч', 'ш', 'щ', 'ъ', 'ы', 'ь', 'э', 'ю', 'я',
];

pub fn decode_text(bytes: &[u8], content_type_header: Option<&str>) -> String {
    // 1. Check UTF-8 / UTF-16 BOM
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }

    // 2. Check HTTP Content-Type charset or HTML <meta charset>
    let charset = extract_charset_from_header(content_type_header)
        .or_else(|| sniff_html_meta_charset(bytes));

    if let Some(cs) = charset {
        let norm = cs.to_ascii_lowercase();
        if norm.contains("1251") {
            return decode_windows_1251(bytes);
        }
        if norm.contains("8859-1") || norm.contains("1252") || norm.contains("latin1") {
            return decode_latin1(bytes);
        }
    }

    // 3. Default to UTF-8; if invalid UTF-8 and looks like Windows-1251, fallback cleanly
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_windows_1251(bytes),
    }
}

pub fn decode_windows_1251(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else {
            out.push(WIN1251_HIGH[(b - 0x80) as usize]);
        }
    }
    out
}

pub fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn extract_charset_from_header(header: Option<&str>) -> Option<String> {
    let h = header?;
    let lower = h.to_ascii_lowercase();
    let idx = lower.find("charset=")?;
    let rest = h[idx + 8..].trim();
    let trimmed = rest.trim_matches(|c| c == '"' || c == '\'');
    let end = trimmed
        .find(|c: char| c == ';' || c.is_ascii_whitespace() || c == '"' || c == '\'')
        .unwrap_or(trimmed.len());
    if end > 0 {
        Some(trimmed[..end].to_string())
    } else {
        None
    }
}

fn sniff_html_meta_charset(bytes: &[u8]) -> Option<String> {
    let prefix_len = bytes.len().min(2048);
    let ascii: String = bytes[..prefix_len]
        .iter()
        .map(|&b| if b < 0x80 { (b as char).to_ascii_lowercase() } else { ' ' })
        .collect();
    let idx = ascii.find("charset=")?;
    let rest = ascii[idx + 8..].trim_start();
    let rest = rest.trim_start_matches(|c| c == '"' || c == '\'');
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .unwrap_or(rest.len());
    if end > 0 {
        Some(rest[..end].to_string())
    } else {
        None
    }
}
