//! Character encoding detection and WHATWG-compliant streaming decoders.
//!
//! Covers UTF-8, UTF-16LE, UTF-16BE, all WHATWG single-byte legacy encodings,
//! Shift_JIS, EUC-JP, ISO-2022-JP, GBK, gb18030, Big5, EUC-KR, x-user-defined,
//! and replacement.
mod decoders;
mod tables;

use decoders::LegacyState;

/// Labels shared by document decoding and the JavaScript Encoding API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Ibm866,
    Iso8859_2,
    Iso8859_3,
    Iso8859_4,
    Iso8859_5,
    Iso8859_6,
    Iso8859_7,
    Iso8859_8,
    Iso8859_8I,
    Iso8859_10,
    Iso8859_13,
    Iso8859_14,
    Iso8859_15,
    Iso8859_16,
    Koi8R,
    Koi8U,
    Macintosh,
    Windows874,
    Windows1250,
    Windows1251,
    Windows1252,
    Windows1253,
    Windows1254,
    Windows1255,
    Windows1256,
    Windows1257,
    Windows1258,
    XMacCyrillic,
    Gbk,
    Gb18030,
    Big5,
    EucJp,
    Iso2022Jp,
    ShiftJis,
    EucKr,
    Replacement,
    XUserDefined,
}

impl Encoding {
    /// Parse any WHATWG Encoding Standard label (ASCII whitespace trimmed, ASCII case-insensitive).
    pub fn parse(label: &str) -> Option<Self> {
        let trimmed = label.trim_matches(|c| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '));
        match trimmed.to_ascii_lowercase().as_str() {
            "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8" | "utf-8" | "utf8"
            | "x-unicode20utf8" => Some(Self::Utf8),
            "866" | "cp866" | "csibm866" | "ibm866" => Some(Self::Ibm866),
            "csisolatin2" | "iso-8859-2" | "iso-ir-101" | "iso8859-2" | "iso88592"
            | "iso_8859-2" | "iso_8859-2:1987" | "l2" | "latin2" => Some(Self::Iso8859_2),
            "csisolatin3" | "iso-8859-3" | "iso-ir-109" | "iso8859-3" | "iso88593"
            | "iso_8859-3" | "iso_8859-3:1988" | "l3" | "latin3" => Some(Self::Iso8859_3),
            "csisolatin4" | "iso-8859-4" | "iso-ir-110" | "iso8859-4" | "iso88594"
            | "iso_8859-4" | "iso_8859-4:1988" | "l4" | "latin4" => Some(Self::Iso8859_4),
            "csisolatincyrillic" | "cyrillic" | "iso-8859-5" | "iso-ir-144" | "iso8859-5"
            | "iso88595" | "iso_8859-5" | "iso_8859-5:1988" => Some(Self::Iso8859_5),
            "arabic" | "asmo-708" | "csiso88596e" | "csiso88596i" | "csisolatinarabic"
            | "ecma-114" | "iso-8859-6" | "iso-8859-6-e" | "iso-8859-6-i" | "iso-ir-127"
            | "iso8859-6" | "iso88596" | "iso_8859-6" | "iso_8859-6:1987" => Some(Self::Iso8859_6),
            "csisolatingreek" | "ecma-118" | "elot_928" | "greek" | "greek8" | "iso-8859-7"
            | "iso-ir-126" | "iso8859-7" | "iso88597" | "iso_8859-7" | "iso_8859-7:1987"
            | "sun_eu_greek" => Some(Self::Iso8859_7),
            "csiso88598e" | "csisolatinhebrew" | "hebrew" | "iso-8859-8" | "iso-8859-8-e"
            | "iso-ir-138" | "iso8859-8" | "iso88598" | "iso_8859-8" | "iso_8859-8:1988"
            | "visual" => Some(Self::Iso8859_8),
            "csiso88598i" | "iso-8859-8-i" | "logical" => Some(Self::Iso8859_8I),
            "csisolatin6" | "iso-8859-10" | "iso-ir-157" | "iso8859-10" | "iso885910" | "l6"
            | "latin6" => Some(Self::Iso8859_10),
            "iso-8859-13" | "iso8859-13" | "iso885913" => Some(Self::Iso8859_13),
            "iso-8859-14" | "iso8859-14" | "iso885914" => Some(Self::Iso8859_14),
            "csisolatin9" | "iso-8859-15" | "iso8859-15" | "iso885915" | "iso_8859-15" | "l9" => {
                Some(Self::Iso8859_15)
            }
            "iso-8859-16" => Some(Self::Iso8859_16),
            "cskoi8r" | "koi" | "koi8" | "koi8-r" | "koi8_r" => Some(Self::Koi8R),
            "koi8-ru" | "koi8-u" => Some(Self::Koi8U),
            "csmacintosh" | "mac" | "macintosh" | "x-mac-roman" => Some(Self::Macintosh),
            "dos-874" | "iso-8859-11" | "iso8859-11" | "iso885911" | "tis-620" | "windows-874" => {
                Some(Self::Windows874)
            }
            "cp1250" | "windows-1250" | "x-cp1250" => Some(Self::Windows1250),
            "cp1251" | "windows-1251" | "x-cp1251" => Some(Self::Windows1251),
            "ansi_x3.4-1968" | "ascii" | "cp1252" | "cp819" | "csisolatin1" | "ibm819"
            | "iso-8859-1" | "iso-ir-100" | "iso8859-1" | "iso88591" | "iso_8859-1"
            | "iso_8859-1:1987" | "l1" | "latin1" | "us-ascii" | "windows-1252" | "x-cp1252" => {
                Some(Self::Windows1252)
            }
            "cp1253" | "windows-1253" | "x-cp1253" => Some(Self::Windows1253),
            "cp1254" | "csisolatin5" | "iso-8859-9" | "iso-ir-148" | "iso8859-9" | "iso88599"
            | "iso_8859-9" | "iso_8859-9:1989" | "l5" | "latin5" | "windows-1254" | "x-cp1254" => {
                Some(Self::Windows1254)
            }
            "cp1255" | "windows-1255" | "x-cp1255" => Some(Self::Windows1255),
            "cp1256" | "windows-1256" | "x-cp1256" => Some(Self::Windows1256),
            "cp1257" | "windows-1257" | "x-cp1257" => Some(Self::Windows1257),
            "cp1258" | "windows-1258" | "x-cp1258" => Some(Self::Windows1258),
            "x-mac-cyrillic" | "x-mac-ukrainian" => Some(Self::XMacCyrillic),
            "chinese" | "csgb2312" | "csiso58gb231280" | "gb2312" | "gb_2312" | "gb_2312-80"
            | "gbk" | "iso-ir-58" | "x-gbk" => Some(Self::Gbk),
            "gb18030" => Some(Self::Gb18030),
            "big5" | "big5-hkscs" | "cn-big5" | "csbig5" | "x-x-big5" => Some(Self::Big5),
            "cseucpkdfmtjapanese" | "euc-jp" | "x-euc-jp" => Some(Self::EucJp),
            "csiso2022jp" | "iso-2022-jp" => Some(Self::Iso2022Jp),
            "csshiftjis" | "ms932" | "ms_kanji" | "shift-jis" | "shift_jis" | "sjis"
            | "windows-31j" | "x-sjis" => Some(Self::ShiftJis),
            "cseuckr" | "csksc56011987" | "euc-kr" | "iso-ir-149" | "korean"
            | "ks_c_5601-1987" | "ks_c_5601-1989" | "ksc5601" | "ksc_5601" | "windows-949" => {
                Some(Self::EucKr)
            }
            "csiso2022kr" | "hz-gb-2312" | "iso-2022-cn" | "iso-2022-cn-ext" | "iso-2022-kr"
            | "replacement" => Some(Self::Replacement),
            "unicodefffe" | "utf-16be" => Some(Self::Utf16Be),
            "csunicode" | "iso-10646-ucs-2" | "ucs-2" | "unicode" | "unicodefeff" | "utf-16"
            | "utf-16le" => Some(Self::Utf16Le),
            "x-user-defined" => Some(Self::XUserDefined),
            _ => None,
        }
    }

    /// Lowercase canonical WHATWG encoding name (for `TextDecoder.prototype.encoding`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16Le => "utf-16le",
            Self::Utf16Be => "utf-16be",
            Self::Ibm866 => "ibm866",
            Self::Iso8859_2 => "iso-8859-2",
            Self::Iso8859_3 => "iso-8859-3",
            Self::Iso8859_4 => "iso-8859-4",
            Self::Iso8859_5 => "iso-8859-5",
            Self::Iso8859_6 => "iso-8859-6",
            Self::Iso8859_7 => "iso-8859-7",
            Self::Iso8859_8 => "iso-8859-8",
            Self::Iso8859_8I => "iso-8859-8-i",
            Self::Iso8859_10 => "iso-8859-10",
            Self::Iso8859_13 => "iso-8859-13",
            Self::Iso8859_14 => "iso-8859-14",
            Self::Iso8859_15 => "iso-8859-15",
            Self::Iso8859_16 => "iso-8859-16",
            Self::Koi8R => "koi8-r",
            Self::Koi8U => "koi8-u",
            Self::Macintosh => "macintosh",
            Self::Windows874 => "windows-874",
            Self::Windows1250 => "windows-1250",
            Self::Windows1251 => "windows-1251",
            Self::Windows1252 => "windows-1252",
            Self::Windows1253 => "windows-1253",
            Self::Windows1254 => "windows-1254",
            Self::Windows1255 => "windows-1255",
            Self::Windows1256 => "windows-1256",
            Self::Windows1257 => "windows-1257",
            Self::Windows1258 => "windows-1258",
            Self::XMacCyrillic => "x-mac-cyrillic",
            Self::Gbk => "gbk",
            Self::Gb18030 => "gb18030",
            Self::Big5 => "big5",
            Self::EucJp => "euc-jp",
            Self::Iso2022Jp => "iso-2022-jp",
            Self::ShiftJis => "shift_jis",
            Self::EucKr => "euc-kr",
            Self::Replacement => "replacement",
            Self::XUserDefined => "x-user-defined",
        }
    }

    fn single_byte_index(self) -> Option<usize> {
        match self {
            Self::Ibm866 => Some(0),
            Self::Iso8859_2 => Some(1),
            Self::Iso8859_3 => Some(2),
            Self::Iso8859_4 => Some(3),
            Self::Iso8859_5 => Some(4),
            Self::Iso8859_6 => Some(5),
            Self::Iso8859_7 => Some(6),
            Self::Iso8859_8 | Self::Iso8859_8I => Some(7),
            Self::Iso8859_10 => Some(8),
            Self::Iso8859_13 => Some(9),
            Self::Iso8859_14 => Some(10),
            Self::Iso8859_15 => Some(11),
            Self::Iso8859_16 => Some(12),
            Self::Koi8R => Some(13),
            Self::Koi8U => Some(14),
            Self::Macintosh => Some(15),
            Self::Windows874 => Some(16),
            Self::Windows1250 => Some(17),
            Self::Windows1251 => Some(18),
            Self::Windows1252 => Some(19),
            Self::Windows1253 => Some(20),
            Self::Windows1254 => Some(21),
            Self::Windows1255 => Some(22),
            Self::Windows1256 => Some(23),
            Self::Windows1257 => Some(24),
            Self::Windows1258 => Some(25),
            Self::XMacCyrillic => Some(26),
            _ => None,
        }
    }
}

/// Keep at most a partial code point between successive decode calls.
#[derive(Debug, Clone)]
pub struct TextDecoder {
    encoding: Encoding,
    fatal: bool,
    ignore_bom: bool,
    started: bool,
    tail: Vec<u8>,
    state: LegacyState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidEncoding;

impl TextDecoder {
    pub fn new(encoding: Encoding, fatal: bool, ignore_bom: bool) -> Self {
        Self {
            encoding,
            fatal,
            ignore_bom,
            started: false,
            tail: Vec::new(),
            state: LegacyState::default(),
        }
    }

    pub fn decode(&mut self, bytes: &[u8], stream: bool) -> Result<String, InvalidEncoding> {
        let result = self.decode_chunk(bytes, stream);
        if !stream || result.is_err() {
            self.started = false;
            self.tail.clear();
            self.state.reset();
        }
        result
    }

    fn decode_chunk(&mut self, bytes: &[u8], stream: bool) -> Result<String, InvalidEncoding> {
        let mut text = String::with_capacity(bytes.len());
        if let Some(idx) = self.encoding.single_byte_index() {
            decoders::decode_single_byte(idx, bytes, self.fatal, &mut text)?;
            return Ok(text);
        }
        match self.encoding {
            Encoding::XUserDefined => {
                decoders::decode_user_defined(bytes, &mut text);
                return Ok(text);
            }
            Encoding::Replacement => {
                decoders::decode_replacement(&mut self.state, bytes, self.fatal, &mut text)?;
                return Ok(text);
            }
            Encoding::ShiftJis => {
                decoders::decode_shift_jis(&mut self.state, bytes, stream, self.fatal, &mut text)?;
                return Ok(text);
            }
            Encoding::EucJp => {
                decoders::decode_euc_jp(&mut self.state, bytes, stream, self.fatal, &mut text)?;
                return Ok(text);
            }
            Encoding::Iso2022Jp => {
                decoders::decode_iso_2022_jp(
                    &mut self.state,
                    bytes,
                    stream,
                    self.fatal,
                    &mut text,
                )?;
                return Ok(text);
            }
            Encoding::Gbk | Encoding::Gb18030 => {
                decoders::decode_gb18030(&mut self.state, bytes, stream, self.fatal, &mut text)?;
                return Ok(text);
            }
            Encoding::Big5 => {
                decoders::decode_big5(&mut self.state, bytes, stream, self.fatal, &mut text)?;
                return Ok(text);
            }
            Encoding::EucKr => {
                decoders::decode_euc_kr(&mut self.state, bytes, stream, self.fatal, &mut text)?;
                return Ok(text);
            }
            Encoding::Utf8 | Encoding::Utf16Le | Encoding::Utf16Be => {}
            _ => unreachable!("all single-byte encodings handled above"),
        }

        let mut first = std::mem::take(&mut self.tail);
        let bytes = if first.is_empty() {
            bytes
        } else {
            first.extend_from_slice(bytes);
            first.as_slice()
        };
        match self.encoding {
            Encoding::Utf8 => {
                let mut pos = 0;
                while pos < bytes.len() {
                    match std::str::from_utf8(&bytes[pos..]) {
                        Ok(t) => {
                            text.push_str(t);
                            break;
                        }
                        Err(err) => {
                            let end = pos + err.valid_up_to();
                            if end > pos {
                                text.push_str(
                                    std::str::from_utf8(&bytes[pos..end])
                                        .map_err(|_| InvalidEncoding)?,
                                );
                            }
                            if err.error_len().is_none() && stream {
                                self.tail.extend_from_slice(&bytes[end..]);
                                break;
                            }
                            if self.fatal {
                                return Err(InvalidEncoding);
                            }
                            text.push(char::REPLACEMENT_CHARACTER);
                            pos = end + err.error_len().unwrap_or(bytes.len() - end);
                        }
                    }
                }
            }
            Encoding::Utf16Le | Encoding::Utf16Be => {
                let unit = |pair: &[u8]| {
                    let octets = [pair[0], pair[1]];
                    if self.encoding == Encoding::Utf16Le {
                        u16::from_le_bytes(octets)
                    } else {
                        u16::from_be_bytes(octets)
                    }
                };
                let mut end = bytes.len() & !1;
                if stream {
                    if end >= 2 && (0xd800..=0xdbff).contains(&unit(&bytes[end - 2..])) {
                        end -= 2;
                    }
                    self.tail.extend_from_slice(&bytes[end..]);
                }
                for decoded in char::decode_utf16(bytes[..end].chunks_exact(2).map(unit)) {
                    match decoded {
                        Ok(c) => text.push(c),
                        Err(_) if self.fatal => return Err(InvalidEncoding),
                        Err(_) => text.push(char::REPLACEMENT_CHARACTER),
                    }
                }
                if !stream && end < bytes.len() {
                    if self.fatal {
                        return Err(InvalidEncoding);
                    }
                    text.push(char::REPLACEMENT_CHARACTER);
                }
            }
            _ => unreachable!(),
        }
        if !self.started && !text.is_empty() {
            self.started = true;
            if !self.ignore_bom && text.starts_with('\u{feff}') {
                text.remove(0);
            }
        }
        Ok(text)
    }
}

/// XHR uses a BOM, a MIME charset, or UTF-8, without the page decoder's
/// HTML sniffing and legacy Cyrillic fallback. A live response may end
/// halfway through a code point, which is completed by a later fragment.
pub fn decode_response_text(bytes: &[u8], mime: &str, original: &str, stream: bool) -> String {
    if stream
        && !bytes.is_empty()
        && [b"\xef\xbb\xbf".as_slice(), b"\xff\xfe", b"\xfe\xff"]
            .iter()
            .any(|bom| bytes.len() < bom.len() && bom.starts_with(bytes))
    {
        return String::new();
    }
    let encoding = if bytes.starts_with(b"\xef\xbb\xbf") {
        Encoding::Utf8
    } else if bytes.starts_with(b"\xff\xfe") {
        Encoding::Utf16Le
    } else if bytes.starts_with(b"\xfe\xff") {
        Encoding::Utf16Be
    } else {
        extract_charset_from_header(Some(mime))
            .or_else(|| extract_charset_from_header(Some(original)))
            .as_deref()
            .and_then(Encoding::parse)
            .unwrap_or(Encoding::Utf8)
    };
    TextDecoder::new(encoding, false, false)
        .decode(bytes, stream)
        .unwrap_or_default()
}

pub fn decode_text(bytes: &[u8], content_type_header: Option<&str>) -> String {
    let encoding = if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        Some(Encoding::Utf8)
    } else if bytes.starts_with(&[0xff, 0xfe]) {
        Some(Encoding::Utf16Le)
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        Some(Encoding::Utf16Be)
    } else {
        extract_charset_from_header(content_type_header)
            .as_deref()
            .and_then(Encoding::parse)
            .or_else(|| {
                sniff_html_meta_charset(bytes)
                    .as_deref()
                    .and_then(Encoding::parse)
                    .map(|cs| {
                        if matches!(cs, Encoding::Utf16Le | Encoding::Utf16Be) {
                            Encoding::Utf8
                        } else {
                            cs
                        }
                    })
            })
    };
    match encoding {
        Some(encoding) => TextDecoder::new(encoding, false, false)
            .decode(bytes, false)
            .unwrap_or_default(),
        None => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => decode_windows_1251(bytes),
        },
    }
}

pub fn decode_windows_1252(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let _ = decoders::decode_single_byte(19, bytes, false, &mut out);
    out
}

pub fn decode_windows_1251(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    let _ = decoders::decode_single_byte(18, bytes, false, &mut out);
    out
}

pub fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn extract_charset_from_header(header: Option<&str>) -> Option<String> {
    header?.split(';').skip(1).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        if key.trim().eq_ignore_ascii_case("charset") {
            let label = value.trim().trim_matches(['\u{27}', '"']);
            if !label.is_empty() {
                return Some(label.to_owned());
            }
        }
        None
    })
}

fn sniff_html_meta_charset(bytes: &[u8]) -> Option<String> {
    let ascii: String = bytes[..bytes.len().min(1024)]
        .iter()
        .map(|&b| {
            if b < 0x80 {
                (b as char).to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    let mut input = ascii.as_str();
    while let Some((_, after)) = input.split_once('<') {
        if let Some(comment) = after.strip_prefix("!--") {
            input = comment.split_once("-->")?.1;
            continue;
        }
        let (tag, rest) = after.split_once('>')?;
        input = rest;
        let Some(attrs) = tag
            .strip_prefix("meta")
            .filter(|s| s.starts_with(char::is_whitespace))
        else {
            continue;
        };
        if let Some((prefix, rest)) = attrs.split_once("charset")
            && !prefix.ends_with('-')
            && let Some(label) = rest.trim_start().strip_prefix('=')
        {
            let label = label.trim_start().trim_start_matches(['\u{27}', '"']);
            let end = label
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .unwrap_or(label.len());
            if end != 0 {
                return Some(label[..end].to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_split_by_byte(encoding: Encoding, data: &[u8], fatal: bool, ignore_bom: bool) -> Result<String, InvalidEncoding> {
        let mut dec = TextDecoder::new(encoding, fatal, ignore_bom);
        let mut out = String::new();
        for b in data {
            out.push_str(&dec.decode(std::slice::from_ref(b), true)?);
        }
        out.push_str(&dec.decode(&[], false)?);
        Ok(out)
    }

    #[test]
    fn headers_bom_and_html_meta_follow_encoding_precedence() {
        assert_eq!(
            decode_text(&[0x80, 0x97], Some("text/plain; charset = \"ISO-8859-1\"")),
            "\u{20ac}\u{2014}"
        );
        assert_eq!(
            decode_text(&[0xff], Some("text/plain;charset=utf-8")),
            "\u{fffd}"
        );
        assert_eq!(
            decode_text(
                &[0xef, 0xbb, 0xbf, 0xd0, 0x90],
                Some("text/html; charset=windows-1251")
            ),
            "\u{410}"
        );
        assert!(
            decode_text(
                b"<!-- <meta charset=utf8> --><meta charset = cp1251>\xc0",
                None
            )
            .ends_with('\u{410}')
        );
        assert!(decode_text(b"text: charset=cp1251; \xd0\x90", None).ends_with('\u{410}'));
    }

    #[test]
    fn streaming_preserves_all_boundaries() {
        let s = "\u{feff}ABC \u{410}\u{42f} \u{1f351}\u{feff}";
        let labels = [
            (Encoding::Utf8, s.as_bytes().to_vec()),
            (
                Encoding::Utf16Le,
                s.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            ),
            (
                Encoding::Utf16Be,
                s.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            ),
        ];
        for (encoding, data) in labels {
            for chunk in 1..data.len() {
                let mut decoder = TextDecoder::new(encoding, true, false);
                let mut value = String::new();
                for part in data.chunks(chunk) {
                    value.push_str(&decoder.decode(part, true).unwrap());
                }
                value.push_str(&decoder.decode(&[], false).unwrap());
                assert_eq!(value, &s[3..]);
            }
            // ignoreBOM preserves leading BOM
            let kept = decode_split_by_byte(encoding, &data, true, true).unwrap();
            assert_eq!(kept, s);
        }
    }

    #[test]
    fn shift_jis_cjk_and_cyrillic_decode_with_streaming_and_errors() {
        // Shift_JIS: "テスト" + half-width katakana ｱ (0xB1) + 0x80 + ASCII
        let sjis = [0x83, 0x65, 0x83, 0x58, 0x83, 0x67, 0xB1, 0x80, b'A'];
        assert_eq!(
            decode_response_text(&sjis, "text/plain; charset=shift_jis", "", false),
            "テスト\u{FF71}\u{0080}A"
        );
        assert_eq!(
            decode_split_by_byte(Encoding::ShiftJis, &sjis, true, false).unwrap(),
            "テスト\u{FF71}\u{0080}A"
        );
        // Shift_JIS invalid trail in ASCII range (< 0x40) must prepend the ASCII byte!
        assert_eq!(
            decode_split_by_byte(Encoding::ShiftJis, &[0x83, b'!'], false, false).unwrap(),
            "\u{FFFD}!"
        );
        assert!(decode_split_by_byte(Encoding::ShiftJis, &[0x83, b'!'], true, false).is_err());
        // Truncated lead at EOF
        assert_eq!(
            decode_split_by_byte(Encoding::ShiftJis, &[0x83], false, false).unwrap(),
            "\u{FFFD}"
        );
        assert!(decode_split_by_byte(Encoding::ShiftJis, &[0x83], true, false).is_err());

        // Russian single-byte encodings: "Привет" in KOI8-R and IBM866
        let koi8r = [0xF0, 0xD2, 0xC9, 0xD7, 0xC5, 0xD4];
        assert_eq!(
            decode_split_by_byte(Encoding::Koi8R, &koi8r, true, false).unwrap(),
            "Привет"
        );
        let ibm866 = [0x8F, 0xE0, 0xA8, 0xA2, 0xA5, 0xE2];
        assert_eq!(
            decode_split_by_byte(Encoding::Ibm866, &ibm866, true, false).unwrap(),
            "Привет"
        );
        // Windows-1251 Cyrillic and Windows-1253 unmapped byte 0xAA (fatal vs U+FFFD)
        assert_eq!(
            TextDecoder::new(Encoding::Windows1251, true, false)
                .decode(&[0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2], false)
                .unwrap(),
            "Привет"
        );
        assert_eq!(
            TextDecoder::new(Encoding::Windows1253, false, false)
                .decode(&[0xAA], false)
                .unwrap(),
            "\u{FFFD}"
        );
        assert!(
            TextDecoder::new(Encoding::Windows1253, true, false)
                .decode(&[0xAA], false)
                .is_err()
        );

        // EUC-JP: "テスト" (0xA5 0xC6, 0xA5 0xB9, 0xA5 0xC8) + half-width ｱ (0x8E 0xB1)
        let eucjp = [0xA5, 0xC6, 0xA5, 0xB9, 0xA5, 0xC8, 0x8E, 0xB1];
        assert_eq!(
            decode_split_by_byte(Encoding::EucJp, &eucjp, true, false).unwrap(),
            "テスト\u{FF71}"
        );

        // ISO-2022-JP: ESC $ B "テスト" ESC ( B "ok"
        let iso2022 = [0x1B, 0x24, 0x42, 0x25, 0x46, 0x25, 0x39, 0x25, 0x48, 0x1B, 0x28, 0x42, b'o', b'k'];
        assert_eq!(
            decode_split_by_byte(Encoding::Iso2022Jp, &iso2022, true, false).unwrap(),
            "テストok"
        );

        // GB18030: "中文" (0xD6 0xD0, 0xCE 0xC4) + Euro (0x80) + 4-byte U+1F602 (0x94 0x39 0xFC 0x38)
        let gb = [0xD6, 0xD0, 0xCE, 0xC4, 0x80, 0x94, 0x39, 0xFC, 0x38];
        assert_eq!(
            decode_split_by_byte(Encoding::Gb18030, &gb, true, false).unwrap(),
            "中文\u{20AC}\u{1F602}"
        );
        // GB18030 invalid 4-byte recovery prepends bytes
        assert_eq!(
            decode_split_by_byte(Encoding::Gb18030, &[0x81, 0x30, b'A'], false, false).unwrap(),
            "\u{FFFD}0A"
        );

        // Big5: "中文" (0xA4 0xA4, 0xA4 0xE5) + multi-char pointer 1133 (0x88 0x62 -> Ê̄)
        let big5 = [0xA4, 0xA4, 0xA4, 0xE5, 0x88, 0x62];
        assert_eq!(
            decode_split_by_byte(Encoding::Big5, &big5, true, false).unwrap(),
            "中文\u{00CA}\u{0304}"
        );

        // EUC-KR: "한글" (0xC7 0xD1, 0xB1 0xDB)
        let euckr = [0xC7, 0xD1, 0xB1, 0xDB];
        assert_eq!(
            decode_split_by_byte(Encoding::EucKr, &euckr, true, false).unwrap(),
            "한글"
        );

        // Decoder reuse after fatal error or end-of-stream resets state completely
        let mut dec = TextDecoder::new(Encoding::ShiftJis, true, false);
        assert!(dec.decode(&[0x83], true).unwrap().is_empty());
        assert!(dec.decode(&[b'!'], false).is_err());
        assert_eq!(dec.decode(&[0x83, 0x65], false).unwrap(), "テ");
    }
}
