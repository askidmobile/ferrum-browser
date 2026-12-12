//! Scratch-built ES6+ JavaScript Lexer supporting template literals (`${...}`),
//! arrow functions (`=>`), optional chaining (`?.`), nullish coalescing (`??`),
//! spread (`...`), numeric literals (hex/bin/oct/float), and regex literals.

#[derive(Debug, Clone, PartialEq)]
pub enum JsTok {
    Ident(String),
    Number(f64),
    Str(String),
    /// Template literal: `parts.len() == expr_sources.len() + 1`
    Template {
        parts: Vec<String>,
        raw_parts: Vec<String>,
        expr_sources: Vec<String>,
    },
    Regex {
        pattern: String,
        flags: String,
    },

    // Punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Dot,
    DotDotDot,
    QuestionDot,
    Question,
    QuestionQuestion,
    Colon,
    Arrow,

    // Operators
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,

    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    UShr,

    AmpAmp,
    PipePipe,
    Bang,

    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    StarStarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    UShrEq,
    AmpAmpEq,
    PipePipeEq,
    QuestionQuestionEq,

    EqEq,
    BangEq,
    EqEqEq,
    BangEqEq,
    Lt,
    Le,
    Gt,
    Ge,

    Eof,
}

#[derive(Debug, Clone)]
pub struct TokenItem {
    pub tok: JsTok,
    pub had_newline_before: bool,
}

pub fn tokenize_js(src: &str) -> Result<Vec<TokenItem>, String> {
    let mut out: Vec<TokenItem> = Vec::new();
    let mut paren_is_ctrl: Vec<bool> = Vec::new();
    let mut last_rparen_was_ctrl = false;
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut had_nl = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            had_nl = true;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // UTF-8 BOM or NBSP
        if src[i..].starts_with('\u{FEFF}') || src[i..].starts_with('\u{00A0}') {
            let ch = src[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }

        // Line comments `//` or legacy HTML `<!--`
        if (i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/')
            || src[i..].starts_with("<!--")
        {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comments `/* ... */`
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    had_nl = true;
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }

        let nl = had_nl;
        had_nl = false;
        let prev_rparen_ctrl = std::mem::take(&mut last_rparen_was_ctrl);

        // Strings `'...'` or `"..."`
        if b == b'\'' || b == b'"' {
            let (s, next_i) = read_js_string(src, i, b)?;
            i = next_i;
            out.push(TokenItem {
                tok: JsTok::Str(s),
                had_newline_before: nl,
            });
            continue;
        }

        // Template literal `` `...${expr}...` ``
        if b == b'`' {
            let (tok, next_i) = read_template_literal(src, i)?;
            i = next_i;
            out.push(TokenItem {
                tok,
                had_newline_before: nl,
            });
            continue;
        }

        // Numbers
        if b.is_ascii_digit()
            || (b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let (num, next_i) = read_js_number(src, i)?;
            i = next_i;
            out.push(TokenItem {
                tok: JsTok::Number(num),
                had_newline_before: nl,
            });
            continue;
        }

        // ES2022 Private identifier (`#field` / `#method`)
        if b == b'#' && i + 1 < bytes.len() && is_js_ident_start(bytes[i + 1]) {
            let st = i;
            i += 1;
            while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                let ch = src[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
            out.push(TokenItem {
                tok: JsTok::Ident(src[st..i].to_owned()),
                had_newline_before: nl,
            });
            continue;
        }

        // Identifiers / Keywords
        if is_js_ident_start(b) {
            let st = i;
            while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                let ch = src[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
            out.push(TokenItem {
                tok: JsTok::Ident(src[st..i].to_owned()),
                had_newline_before: nl,
            });
            continue;
        }

        // Regex literal `/pattern/flags` vs Division `/` or `/=`
        if b == b'/' && can_precede_regex(out.last().map(|t| &t.tok), prev_rparen_ctrl) {
            if let Some((pat, flags, next_i)) = try_read_regex(src, i) {
                i = next_i;
                out.push(TokenItem {
                    tok: JsTok::Regex {
                        pattern: pat,
                        flags,
                    },
                    had_newline_before: nl,
                });
                continue;
            }
        }

        // 4-char operators
        if i + 4 <= bytes.len() && &bytes[i..i + 4] == b">>>=" {
            out.push(TokenItem {
                tok: JsTok::UShrEq,
                had_newline_before: nl,
            });
            i += 4;
            continue;
        }

        // 3-char operators
        if i + 3 <= bytes.len() {
            let tri = match &bytes[i..i + 3] {
                b"..." => Some(JsTok::DotDotDot),
                b"===" => Some(JsTok::EqEqEq),
                b"!==" => Some(JsTok::BangEqEq),
                b">>>" => Some(JsTok::UShr),
                b"<<=" => Some(JsTok::ShlEq),
                b">>=" => Some(JsTok::ShrEq),
                b"**=" => Some(JsTok::StarStarEq),
                b"&&=" => Some(JsTok::AmpAmpEq),
                b"||=" => Some(JsTok::PipePipeEq),
                b"??=" => Some(JsTok::QuestionQuestionEq),
                _ => None,
            };
            if let Some(tok) = tri {
                out.push(TokenItem {
                    tok,
                    had_newline_before: nl,
                });
                i += 3;
                continue;
            }
        }

        // 2-char operators
        if i + 2 <= bytes.len() {
            let duo = match &bytes[i..i + 2] {
                b"=>" => Some(JsTok::Arrow),
                b"?." if !(i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit()) => {
                    Some(JsTok::QuestionDot)
                }
                b"??" => Some(JsTok::QuestionQuestion),
                b"**" => Some(JsTok::StarStar),
                b"++" => Some(JsTok::PlusPlus),
                b"--" => Some(JsTok::MinusMinus),
                b"<<" => Some(JsTok::Shl),
                b">>" => Some(JsTok::Shr),
                b"&&" => Some(JsTok::AmpAmp),
                b"||" => Some(JsTok::PipePipe),
                b"==" => Some(JsTok::EqEq),
                b"!=" => Some(JsTok::BangEq),
                b"<=" => Some(JsTok::Le),
                b">=" => Some(JsTok::Ge),
                b"+=" => Some(JsTok::PlusEq),
                b"-=" => Some(JsTok::MinusEq),
                b"*=" => Some(JsTok::StarEq),
                b"/=" => Some(JsTok::SlashEq),
                b"%=" => Some(JsTok::PercentEq),
                b"&=" => Some(JsTok::AmpEq),
                b"|=" => Some(JsTok::PipeEq),
                b"^=" => Some(JsTok::CaretEq),
                _ => None,
            };
            if let Some(tok) = duo {
                out.push(TokenItem {
                    tok,
                    had_newline_before: nl,
                });
                i += 2;
                continue;
            }
        }

        // Single-char tokens
        let single = match b {
            b'(' => JsTok::LParen,
            b')' => JsTok::RParen,
            b'{' => JsTok::LBrace,
            b'}' => JsTok::RBrace,
            b'[' => JsTok::LBracket,
            b']' => JsTok::RBracket,
            b';' => JsTok::Semi,
            b',' => JsTok::Comma,
            b'.' => JsTok::Dot,
            b'?' => JsTok::Question,
            b':' => JsTok::Colon,
            b'+' => JsTok::Plus,
            b'-' => JsTok::Minus,
            b'*' => JsTok::Star,
            b'/' => JsTok::Slash,
            b'%' => JsTok::Percent,
            b'&' => JsTok::Amp,
            b'|' => JsTok::Pipe,
            b'^' => JsTok::Caret,
            b'~' => JsTok::Tilde,
            b'!' => JsTok::Bang,
            b'=' => JsTok::Eq,
            b'<' => JsTok::Lt,
            b'>' => JsTok::Gt,
            other => {
                return Err(format!(
                    "Unexpected character '{}' (0x{other:02X}) in JavaScript",
                    other as char
                ));
            }
        };
        if b == b'(' {
            let is_ctrl = matches!(
                out.last().map(|t| &t.tok),
                Some(JsTok::Ident(kw)) if matches!(kw.as_str(), "if" | "while" | "for" | "with")
            );
            paren_is_ctrl.push(is_ctrl);
        } else if b == b')' {
            last_rparen_was_ctrl = paren_is_ctrl.pop().unwrap_or(false);
        }
        out.push(TokenItem {
            tok: single,
            had_newline_before: nl,
        });
        i += 1;
    }

    out.push(TokenItem {
        tok: JsTok::Eof,
        had_newline_before: had_nl,
    });
    Ok(out)
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

fn is_js_ident_continue(b: u8) -> bool {
    is_js_ident_start(b) || b.is_ascii_digit()
}

fn can_precede_regex(prev: Option<&JsTok>, prev_rparen_ctrl: bool) -> bool {
    match prev {
        None => true,
        Some(JsTok::Ident(kw)) => matches!(
            kw.as_str(),
            "return"
                | "throw"
                | "case"
                | "delete"
                | "void"
                | "typeof"
                | "instanceof"
                | "in"
                | "of"
                | "new"
                | "await"
                | "yield"
                | "else"
                | "do"
        ),
        Some(JsTok::RParen) => prev_rparen_ctrl,
        Some(JsTok::RBrace) => true,
        Some(
            JsTok::RBracket
            | JsTok::Number(_)
            | JsTok::Str(_)
            | JsTok::Template { .. }
            | JsTok::Regex { .. }
            | JsTok::PlusPlus
            | JsTok::MinusMinus,
        ) => false,
        Some(_) => true,
    }
}

fn try_read_regex(src: &str, start: usize) -> Option<(String, String, usize)> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut in_class = false;
    let mut pat = String::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            pat.push('\\');
            i += 1;
            let ch = src[i..].chars().next()?;
            pat.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'[' {
            in_class = true;
            pat.push('[');
            i += 1;
            continue;
        }
        if b == b']' && in_class {
            in_class = false;
            pat.push(']');
            i += 1;
            continue;
        }
        if b == b'/' && !in_class {
            i += 1;
            let fst = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some((pat, src[fst..i].to_owned(), i));
        }
        let ch = src[i..].chars().next()?;
        pat.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn read_js_string(src: &str, start: usize, quote: u8) -> Result<(String, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut out = String::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Ok((out, i + 1));
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            let (esc, next_i) = decode_escape(src, i)?;
            out.push_str(&esc);
            i = next_i;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Err(String::from("Unterminated JavaScript string literal"))
}

fn decode_escape(src: &str, i: usize) -> Result<(String, usize), String> {
    let bytes = src.as_bytes();
    let b = bytes[i];
    match b {
        b'n' => Ok((String::from("\n"), i + 1)),
        b'r' => Ok((String::from("\r"), i + 1)),
        b't' => Ok((String::from("\t"), i + 1)),
        b'b' => Ok((String::from("\u{0008}"), i + 1)),
        b'f' => Ok((String::from("\u{000C}"), i + 1)),
        b'v' => Ok((String::from("\u{000B}"), i + 1)),
        b'0'..=b'7' => {
            let mut val = (b - b'0') as u32;
            let mut next = i + 1;
            let max_digits = if b <= b'3' { 3 } else { 2 };
            let mut count = 1;
            while count < max_digits && next < bytes.len() && (b'0'..=b'7').contains(&bytes[next]) {
                val = val * 8 + (bytes[next] - b'0') as u32;
                next += 1;
                count += 1;
            }
            let ch = char::from_u32(val).unwrap_or('\0');
            Ok((ch.to_string(), next))
        }
        b'\'' => Ok((String::from("'"), i + 1)),
        b'"' => Ok((String::from("\""), i + 1)),
        b'`' => Ok((String::from("`"), i + 1)),
        b'\\' => Ok((String::from("\\"), i + 1)),
        b'\n' => Ok((String::new(), i + 1)),
        b'\r' => {
            let next = if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i + 2
            } else {
                i + 1
            };
            Ok((String::new(), next))
        }
        b'x' if i + 3 <= bytes.len() => {
            let code = u8::from_str_radix(&src[i + 1..i + 3], 16).unwrap_or(b'?');
            Ok(((code as char).to_string(), i + 3))
        }
        b'u' => {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(close) = src[i + 2..].find('}') {
                    let cp = u32::from_str_radix(&src[i + 2..i + 2 + close], 16).unwrap_or(0xFFFD);
                    let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
                    return Ok((ch.to_string(), i + 2 + close + 1));
                }
            }
            if i + 5 <= bytes.len() {
                let cp = u32::from_str_radix(&src[i + 1..i + 5], 16).unwrap_or(0xFFFD);
                let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
                return Ok((ch.to_string(), i + 5));
            }
            Ok((String::from("u"), i + 1))
        }
        _ => {
            let ch = src[i..].chars().next().unwrap();
            Ok((ch.to_string(), i + ch.len_utf8()))
        }
    }
}

fn read_template_literal(src: &str, start: usize) -> Result<(JsTok, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut parts = Vec::new();
    let mut raw_parts = Vec::new();
    let mut expr_sources = Vec::new();
    let mut cur = String::new();
    let mut raw_cur = String::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'`' {
            parts.push(cur);
            raw_parts.push(raw_cur);
            return Ok((
                JsTok::Template {
                    parts,
                    raw_parts,
                    expr_sources,
                },
                i + 1,
            ));
        }
        if b == b'\\' {
            let bs_start = i;
            i += 1;
            if i >= bytes.len() {
                break;
            }
            let (esc, next_i) = decode_escape(src, i)?;
            cur.push_str(&esc);
            raw_cur.push_str(&src[bs_start..next_i]);
            i = next_i;
            continue;
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            parts.push(std::mem::take(&mut cur));
            raw_parts.push(std::mem::take(&mut raw_cur));
            i += 2;
            let expr_start = i;
            let mut brace_depth = 1i32;
            let mut quote: Option<u8> = None;

            while i < bytes.len() && brace_depth > 0 {
                let eb = bytes[i];
                if let Some(q) = quote {
                    if eb == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if eb == q {
                        quote = None;
                    }
                } else {
                    match eb {
                        b'\'' | b'"' | b'`' => quote = Some(eb),
                        b'{' => brace_depth += 1,
                        b'}' => {
                            brace_depth -= 1;
                            if brace_depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            if brace_depth != 0 {
                return Err(String::from("Unclosed '${' in JS template literal"));
            }
            expr_sources.push(src[expr_start..i].to_owned());
            i += 1; // consume `}`
            continue;
        }

        let ch = src[i..].chars().next().unwrap();
        cur.push(ch);
        raw_cur.push(ch);
        i += ch.len_utf8();
    }

    Err(String::from("Unterminated JS template literal"))
}

fn read_js_number(src: &str, start: usize) -> Result<(f64, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start;

    if bytes[i] == b'0' && i + 1 < bytes.len() {
        let radix = match bytes[i + 1] {
            b'x' | b'X' => Some(16),
            b'b' | b'B' => Some(2),
            b'o' | b'O' => Some(8),
            _ => None,
        };
        if let Some(r) = radix {
            i += 2;
            let mut val = 0f64;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'_' {
                    i += 1;
                    continue;
                }
                if let Some(d) = (b as char).to_digit(r) {
                    val = val * (r as f64) + (d as f64);
                    i += 1;
                } else {
                    break;
                }
            }
            if i < bytes.len() && bytes[i] == b'n' {
                i += 1;
            }
            return Ok((val, i));
        }
    }

    let mut buf = String::new();
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        if bytes[i] != b'_' {
            buf.push(bytes[i] as char);
        }
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        buf.push('.');
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            if bytes[i] != b'_' {
                buf.push(bytes[i] as char);
            }
            i += 1;
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        buf.push('e');
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            buf.push(bytes[i] as char);
            i += 1;
        }
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            if bytes[i] != b'_' {
                buf.push(bytes[i] as char);
            }
            i += 1;
        }
    }
    if i < bytes.len() && bytes[i] == b'n' {
        i += 1;
    }
    let num = buf
        .parse::<f64>()
        .map_err(|_| format!("Invalid JS number '{buf}'"))?;
    Ok((num, i))
}
