//! Scratch-built ES6+ JavaScript Lexer supporting template literals (`${...}`),
//! arrow functions (`=>`), optional chaining (`?.`), nullish coalescing (`??`),
//! spread (`...`), numeric literals (hex/bin/oct/float), and regex literals.
//! Accelerated via platform-isolated byte scanners in `ferrum_platform::js_kernels`.

pub(crate) mod scanners;

#[derive(Debug, Clone, PartialEq)]
pub struct TemplateTok {
    pub parts: Vec<Option<crate::value::JsString>>,
    pub raw_parts: Vec<String>,
    pub expr_sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsTok {
    Ident(String),
    Private(String),
    Number(f64),
    LegacyNumber(f64),
    BigInt(crate::value::BigInt),
    Str(crate::value::JsString),
    /// Template literal: `parts.len() == expr_sources.len() + 1`
    Template(Box<TemplateTok>),
    Regex(Box<(String, String)>),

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
    pub flags: u8,
    pub start: u32,
    pub end: u32,
}

pub const TOK_ESCAPED: u8 = 1;
pub const TOK_LEGACY_ESCAPE: u8 = 2;
pub const TOK_BRACE_BLOCK: u8 = 4;
pub const TOK_PAREN_CTRL: u8 = 8;

impl TokenItem {
    #[inline]
    pub fn is_escaped(&self) -> bool {
        self.flags & TOK_ESCAPED != 0
    }
    #[inline]
    pub fn has_legacy_escape(&self) -> bool {
        self.flags & TOK_LEGACY_ESCAPE != 0
    }
    #[inline]
    fn brace_is_block(&self) -> bool {
        self.flags & TOK_BRACE_BLOCK != 0
    }
    #[inline]
    fn paren_is_ctrl(&self) -> bool {
        self.flags & TOK_PAREN_CTRL != 0
    }
}

pub fn tokenize_js(src: &str) -> Result<Vec<TokenItem>, String> {
    tokenize(src, 0,false,false)
}
pub(crate) fn tokenize_expr(src:&str)->Result<Vec<TokenItem>,String>{
    tokenize(src,0,false,true)
}
pub(crate) fn tokenize_module(src:&str)->Result<Vec<TokenItem>,String>{
    tokenize(src,0,true,false)
}

/// Upper bound on lexed tokens for a single script/module to prevent OOM aborts
/// on pathological multi-million-token inputs while easily accommodating large
/// real-world JavaScript bundles.
pub const MAX_TOKENS: usize = 2_000_000;

#[inline]
fn push_tok(out: &mut Vec<TokenItem>, item: TokenItem) -> Result<(), String> {
    if out.len() >= MAX_TOKENS {
        return Err(String::from("RangeError: JavaScript token limit exceeded"));
    }
    if out.len() == out.capacity() {
        out.try_reserve(1)
            .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
    }
    out.push(item);
    Ok(())
}

// Use the same lexical grammar inside template substitutions. In particular,
// braces inside comments, strings, nested templates and regexps do not end
// the enclosing substitution.
fn tokenize(src: &str, template_depth: usize,module:bool,expr_ctx:bool) -> Result<Vec<TokenItem>, String> {
    if template_depth > 512 || ferrum_platform::stack_is_low() {
        return Err("JavaScript template nesting limit exceeded".into());
    }
    let bytes = src.as_bytes();
    let mut braces = 0usize;
    // Minified bundles average ~2-3 bytes per token; reserve a bounded initial
    // capacity with `try_reserve` so huge sources never OOM-abort upfront.
    let init_cap = if template_depth == 0 {
        (bytes.len() / 2 + 16).clamp(16, 65_536)
    } else {
        16
    };
    let mut out: Vec<TokenItem> = Vec::new();
    out.try_reserve(init_cap)
        .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
    let mut paren_is_ctrl: Vec<bool> = Vec::new();
    let mut last_rparen_was_ctrl = false;
    let mut brace_stack: Vec<(bool, usize)> = Vec::new();
    let mut ternary_depth = 0usize;
    let mut colon_expr = false;
    let mut i = 0usize;
    // HashbangComment is only recognized at the very start of Script/Module
    // source text (not in eval templates or nested template substitutions).
    if template_depth == 0 && src.starts_with("#!") {
        i = 2;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\n'
                || b == b'\r'
                || matches!(bytes.get(i..i + 3), Some([0xe2, 0x80, 0xa8 | 0xa9]))
            {
                break;
            }
            i += 1;
        }
    }
    let mut had_nl = false;

    while i < bytes.len() {
        let mut b = bytes[i];
        if b <= b' ' {
            let (ws_len, saw_nl) = scanners::scan_whitespace(&bytes[i..]);
            if ws_len > 0 {
                had_nl |= saw_nl;
                i += ws_len;
                if i >= bytes.len() {
                    break;
                }
                b = bytes[i];
            }
        }
        if !b.is_ascii() {
            let ch = src[i..].chars().next().unwrap();
            if (ch.is_whitespace() && ch!='\u{85}') || ch == '\u{FEFF}' {
                had_nl |= matches!(ch, '\u{2028}' | '\u{2029}');
                i += ch.len_utf8();
                continue;
            }
        }

        // ECMAScript uses four line terminators. Unicode separators also
        // end a single-line comment and participate in automatic semicolons.
        let line_at = |pos: usize| matches!(bytes[pos], b'\n'|b'\r') ||
            matches!(bytes.get(pos..pos+3),Some([0xe2,0x80,0xa8|0xa9]));
        // Line comments `//` or legacy HTML `<!--`
        if (i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/')
            || (!module && ((b == b'<' && bytes[i..].starts_with(b"<!--"))
                || (b == b'-' && (out.is_empty() || had_nl) && bytes[i..].starts_with(b"-->"))))
        {
            while i < bytes.len() {
                i += scanners::scan_line_comment(&bytes[i..]);
                if i >= bytes.len() || line_at(i) {
                    break;
                }
                i += 1;
            }
            continue;
        }
        // Block comments `/* ... */`
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            loop {
                i += scanners::scan_block_comment(&bytes[i..]);
                if i + 1 >= bytes.len() {
                    return Err("SyntaxError: unterminated block comment".into());
                }
                let cur = bytes[i];
                if cur == b'*' {
                    if bytes[i + 1] == b'/' {
                        i += 2;
                        break;
                    }
                    i += 1;
                } else if cur == b'\n' || cur == b'\r' {
                    had_nl = true;
                    i += 1;
                } else if matches!(bytes.get(i..i + 3), Some([0xe2, 0x80, 0xa8 | 0xa9])) {
                    had_nl = true;
                    i += 3;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        let start = i as u32;
        if template_depth > 0 {
            match b {
                b'{' => braces += 1,
                b'}' if braces == 0 => break,
                b'}' => braces -= 1,
                _ => {}
            }
        }
        let nl = had_nl;
        had_nl = false;
        let prev_rparen_ctrl = std::mem::take(&mut last_rparen_was_ctrl);

        // Strings `'...'` or `"..."`
        if b == b'\'' || b == b'"' {
            let (s, next_i, legacy) = read_js_string(src, i, b)?;
            i = next_i;
            push_tok(
                &mut out,
                TokenItem {
                    tok: JsTok::Str(s),
                    had_newline_before: nl,
                    flags: if legacy { TOK_LEGACY_ESCAPE } else { 0 },
                    start,
                    end: i as u32,
                },
            )?;
            continue;
        }

        // Template literal `` `...${expr}...` ``
        if b == b'`' {
            let (tok, next_i) = read_template_literal(src, i, template_depth + 1)?;
            i = next_i;
            push_tok(
                &mut out,
                TokenItem {
                    tok,
                    had_newline_before: nl,
                    flags: 0,
                    start,
                    end: i as u32,
                },
            )?;
            continue;
        }

        // Numbers
        if b.is_ascii_digit()
            || (b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let (num, next_i) = read_js_number(src, i)?;
            i = next_i;
            push_tok(
                &mut out,
                TokenItem {
                    tok: num,
                    had_newline_before: nl,
                    flags: 0,
                    start,
                    end: i as u32,
                },
            )?;
            continue;
        }

        // Escapes in an IdentifierName are decoded before property lookup.
        if is_js_ident_start(b) || b == b'\\' || b == b'#' {
            let (name, next, escaped) = read_identifier(src, i)?;
            i = next;
            push_tok(
                &mut out,
                TokenItem {
                    tok: if b==b'#' {JsTok::Private(name)}else{JsTok::Ident(name)},
                    had_newline_before: nl,
                    flags: if escaped { TOK_ESCAPED } else { 0 },
                    start,
                    end: i as u32,
                },
            )?;
            continue;
        }

        // Regex literal `/pattern/flags` vs Division `/` or `/=`
        if b == b'/' && can_precede_regex(&out, nl, prev_rparen_ctrl) {
            if let Some((pat, regex_flags, next_i)) = try_read_regex(src, i) {
                i = next_i;
                push_tok(
                    &mut out,
                    TokenItem {
                        tok: JsTok::Regex(Box::new((pat, regex_flags))),
                        had_newline_before: nl,
                        flags: 0,
                        start,
                        end: i as u32,
                    },
                )?;
                continue;
            }
        }

        // 4-char operators
        if i + 4 <= bytes.len() && &bytes[i..i + 4] == b">>>=" {
            push_tok(
                &mut out,
                TokenItem {
                    tok: JsTok::UShrEq,
                    had_newline_before: nl,
                    flags: 0,
                    start,
                    end: (i + 4) as u32,
                },
            )?;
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
                push_tok(
                    &mut out,
                    TokenItem {
                        tok,
                        had_newline_before: nl,
                        flags: 0,
                        start,
                        end: (i + 3) as u32,
                    },
                )?;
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
                push_tok(
                    &mut out,
                    TokenItem {
                        tok,
                        had_newline_before: nl,
                        flags: 0,
                        start,
                        end: (i + 2) as u32,
                    },
                )?;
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
        let mut tok_flags = 0u8;
        if b == b'(' {
            let is_ctrl = matches!(
                out.last(),
                Some(t) if !t.is_escaped()
                    && matches!(&t.tok, JsTok::Ident(kw) if matches!(kw.as_str(), "if" | "while" | "for" | "with"))
            );
            paren_is_ctrl.push(is_ctrl);
            if is_ctrl {
                tok_flags |= TOK_PAREN_CTRL;
            }
        } else if b == b')' {
            last_rparen_was_ctrl = paren_is_ctrl.pop().unwrap_or(false);
            if last_rparen_was_ctrl {
                tok_flags |= TOK_PAREN_CTRL;
            }
        } else if b == b'{' {
            let block = classify_lbrace(&out, nl, prev_rparen_ctrl, colon_expr, expr_ctx);
            // Collapse consecutive standalone empty statement-list blocks (`{} {} ...`)
            // into a single empty block so multi-million-block inputs like
            // `eval("{}".repeat(2**22))` stay O(1) in token/AST memory without
            // altering directive prologues, completion values, or class-body errors.
            if block && template_depth == 0 && out.len() >= 2 {
                let len = out.len();
                let prev_is_empty_stmt_block = out[len - 1].tok == JsTok::RBrace
                    && out[len - 1].brace_is_block()
                    && out[len - 2].tok == JsTok::LBrace
                    && out[len - 2].brace_is_block()
                    && (len == 2
                        || out[len - 3].tok == JsTok::Semi
                        || (matches!(out[len - 3].tok, JsTok::LBrace | JsTok::RBrace)
                            && out[len - 3].brace_is_block()));
                if prev_is_empty_stmt_block {
                    let mut j = i + 1;
                    while j < bytes.len()
                        && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n')
                    {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'}') {
                        i = j + 1;
                        continue;
                    }
                }
            }
            if block {
                tok_flags |= TOK_BRACE_BLOCK;
            }
            brace_stack.push((block, std::mem::replace(&mut ternary_depth, 0)));
        } else if b == b'}' {
            let (block, outer_ternary) = brace_stack.pop().unwrap_or((false, 0));
            if block {
                tok_flags |= TOK_BRACE_BLOCK;
            }
            ternary_depth = outer_ternary;
        } else if b == b'?' {
            ternary_depth += 1;
        } else if b == b':' {
            if ternary_depth > 0 {
                ternary_depth -= 1;
                colon_expr = true;
            } else {
                colon_expr = brace_stack.last().is_some_and(|&(block, _)| !block);
            }
        }
        push_tok(
            &mut out,
            TokenItem {
                tok: single,
                had_newline_before: nl,
                flags: tok_flags,
                start,
                end: (i + 1) as u32,
            },
        )?;
        i += 1;
    }

    out.try_reserve(1)
        .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
    out.push(TokenItem {
        tok: JsTok::Eof,
        had_newline_before: had_nl,
        flags: 0,
        start: i as u32,
        end: i as u32,
    });
    Ok(out)
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

fn read_identifier(src: &str, start: usize) -> Result<(String, usize, bool), String> {
    let bytes = src.as_bytes();
    let mut i = start + usize::from(bytes[start] == b'#');
    let first = i;
    // Fast path for ordinary ASCII identifiers (99.9%+ of JS tokens): scan
    // with AVX2 / tight scalar byte loop and allocate once with exact length.
    if let Some(&b0) = bytes.get(i)
        && (b0.is_ascii_alphabetic() || b0 == b'_' || b0 == b'$')
    {
        i += 1 + scanners::scan_ascii_ident(&bytes[i + 1..]);
        let next_b = bytes.get(i).copied().unwrap_or(0);
        if next_b != b'\\' && next_b < 0x80 {
            return Ok((src[start..i].to_owned(), i, false));
        }
    }
    let mut decoded = String::new();
    let mut raw = start;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') || i > first && b.is_ascii_digit() {
            i += 1;
            continue;
        }
        let (ch, next) = if b == b'\\' {
            if bytes.get(i + 1) != Some(&b'u') {
                return Err("Expected Unicode escape in identifier".into());
            }
            let (u, end) = unicode_escape(src, i + 1)?;
            (char::from_u32(u).ok_or("Invalid identifier code point")?, end)
        } else if b >= 0x80 {
            let ch = src[i..].chars().next().unwrap();
            (ch, i + ch.len_utf8())
        } else {
            break;
        };
        let valid = crate::regexp::identifier_char(ch, i == first);
        if !valid {
            if b == b'\\' { return Err("Invalid identifier escape".into()); }
            break;
        }
        if b == b'\\' {
            escaped = true;
            decoded.push_str(&src[raw..i]);
            decoded.push(ch);
            raw = next;
        }
        i = next;
    }
    if i == first {
        return Err("Invalid identifier start".into());
    }
    decoded.push_str(&src[raw..i]);
    Ok((decoded, i, escaped))
}

fn unicode_escape(src: &str, i: usize) -> Result<(u32, usize), String> {
    let braced = src.as_bytes().get(i + 1) == Some(&b'{');
    let start = i + 1 + usize::from(braced);
    let end = if braced {
        start + src[start..].find('}').ok_or("Unterminated Unicode escape")?
    } else {
        start + 4
    };
    let digits = src.get(start..end).ok_or("Invalid Unicode escape")?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Non-hexadecimal Unicode escape".into());
    }
    let cp = u32::from_str_radix(digits, 16).map_err(|_| "Invalid Unicode escape")?;
    if cp > 0x10ffff { return Err("Unicode escape out of range".into()); }
    Ok((cp, end + usize::from(braced)))
}

fn classify_lbrace(
    out: &[TokenItem],
    nl: bool,
    prev_rparen_ctrl: bool,
    colon_expr: bool,
    expr_ctx: bool,
) -> bool {
    let Some(prev) = out.last() else { return !expr_ctx };
    if !prev.is_escaped()
        && let JsTok::Ident(kw) = &prev.tok
    {
        match kw.as_str() {
            "else" | "do" | "try" | "finally" | "catch" => return true,
            "return" | "throw" | "yield" => return nl,
            "export" | "default" | "import" | "new" | "typeof" | "void" | "delete"
            | "await" | "in" | "of" | "instanceof" | "case" | "extends" | "class"
            | "function" | "switch" | "if" | "while" | "for" | "with" | "var" | "const" => {
                return false
            }
            "let" => return nl,
            _ => {}
        }
    }
    match &prev.tok {
        JsTok::Semi => true,
        JsTok::LBrace | JsTok::RBrace => prev.brace_is_block() || nl,
        JsTok::Colon => !colon_expr,
        JsTok::RParen => {
            if prev_rparen_ctrl {
                true
            } else {
                function_body_is_block(out, colon_expr)
            }
        }
        JsTok::Arrow => true,
        JsTok::LParen | JsTok::LBracket | JsTok::Comma | JsTok::Question
        | JsTok::QuestionQuestion
        | JsTok::Plus | JsTok::Minus | JsTok::Star | JsTok::StarStar
        | JsTok::Slash | JsTok::Percent | JsTok::PlusPlus | JsTok::MinusMinus
        | JsTok::Amp | JsTok::Pipe | JsTok::Caret | JsTok::Tilde | JsTok::Bang
        | JsTok::Shl | JsTok::Shr | JsTok::UShr
        | JsTok::AmpAmp | JsTok::PipePipe
        | JsTok::Eq | JsTok::PlusEq | JsTok::MinusEq | JsTok::StarEq | JsTok::StarStarEq
        | JsTok::SlashEq | JsTok::PercentEq | JsTok::AmpEq | JsTok::PipeEq | JsTok::CaretEq
        | JsTok::ShlEq | JsTok::ShrEq | JsTok::UShrEq | JsTok::AmpAmpEq
        | JsTok::PipePipeEq | JsTok::QuestionQuestionEq
        | JsTok::EqEq | JsTok::BangEq | JsTok::EqEqEq | JsTok::BangEqEq
        | JsTok::Lt | JsTok::Le | JsTok::Gt | JsTok::Ge
        | JsTok::Dot | JsTok::QuestionDot | JsTok::DotDotDot => false,
        _ => true,
    }
}

// Decide whether the `{` after a non-control `)` is a function body and
// whether that function is a declaration (regex allowed after its `}`) or
// an expression (division). Methods and other `)`-headed bodies are blocks.
fn function_body_is_block(out: &[TokenItem], colon_expr: bool) -> bool {
    let mut depth = 0usize;
    let mut j = out.len();
    let mut lparen = usize::MAX;
    while j > 0 {
        j -= 1;
        match &out[j].tok {
            JsTok::RParen => depth += 1,
            JsTok::LParen => {
                if depth > 0 {
                    depth -= 1;
                }
                if depth == 0 {
                    lparen = j;
                    break;
                }
            }
            _ => {}
        }
    }
    if lparen == usize::MAX || lparen == 0 {
        return true;
    }
    let mut kw = usize::MAX;
    let p = lparen - 1;
    if !out[p].is_escaped() && matches!(&out[p].tok, JsTok::Ident(s) if s == "function") {
        kw = p;
    } else if matches!(&out[p].tok, JsTok::Star) {
        if p > 0
            && !out[p - 1].is_escaped()
            && matches!(&out[p - 1].tok, JsTok::Ident(s) if s == "function")
        {
            kw = p - 1;
        }
    } else if matches!(&out[p].tok, JsTok::Ident(_)) && p > 0 {
        if !out[p - 1].is_escaped()
            && matches!(&out[p - 1].tok, JsTok::Ident(s) if s == "function")
        {
            kw = p - 1;
        } else if matches!(&out[p - 1].tok, JsTok::Star)
            && p > 1
            && !out[p - 2].is_escaped()
            && matches!(&out[p - 2].tok, JsTok::Ident(s) if s == "function")
        {
            kw = p - 2;
        }
    }
    if kw == usize::MAX {
        return true;
    }
    let mut anchor = kw;
    if anchor > 0
        && !out[anchor - 1].is_escaped()
        && matches!(&out[anchor - 1].tok, JsTok::Ident(s) if s == "async")
        && !out[anchor].had_newline_before
    {
        anchor -= 1;
    }
    let Some(prev) = anchor.checked_sub(1).and_then(|i| out.get(i)) else {
        return true;
    };
    if prev.is_escaped() {
        return false;
    }
    match &prev.tok {
        JsTok::Semi => true,
        JsTok::LBrace | JsTok::RBrace => prev.brace_is_block(),
        JsTok::RParen => prev.paren_is_ctrl(),
        JsTok::Colon => !colon_expr,
        JsTok::Ident(s) => matches!(
            s.as_str(),
            "else" | "do" | "try" | "finally" | "catch" | "export" | "default"
        ),
        _ => false,
    }
}

fn can_precede_regex(out: &[TokenItem], nl: bool, prev_rparen_ctrl: bool) -> bool {
    let Some(prev) = out.last() else { return true };
    match &prev.tok {
        JsTok::Ident(kw) => {
            if prev.is_escaped() {
                return false;
            }
            let after_dot = out.len() >= 2
                && matches!(out[out.len() - 2].tok, JsTok::Dot | JsTok::QuestionDot);
            if after_dot {
                return false;
            }
            matches!(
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
            ) || (nl && matches!(kw.as_str(), "break" | "continue" | "debugger"))
        }
        JsTok::RParen => prev_rparen_ctrl,
        JsTok::RBrace => prev.brace_is_block(),
        JsTok::RBracket | JsTok::Private(_)
        | JsTok::Number(_) | JsTok::LegacyNumber(_) | JsTok::BigInt(_)
        | JsTok::Str(_)
        | JsTok::Template(_)
        | JsTok::Regex(_)
        | JsTok::PlusPlus
        | JsTok::MinusMinus => false,
        _ => true,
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
            if matches!(ch,'\n'|'\r'|'\u{2028}'|'\u{2029}') {return None}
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
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i],b'_'|b'$')) {
                i += 1;
            }
            if bytes.get(i)==Some(&b'\\'){return None}
            return Some((pat, src[fst..i].to_owned(), i));
        }
        let ch = src[i..].chars().next()?;
            if matches!(ch,'\n'|'\r'|'\u{2028}'|'\u{2029}') {return None}
        pat.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn read_js_string(src:&str,start:usize,quote:u8)->Result<(crate::value::JsString,usize,bool),String>{
    use crate::value::JsString;
    let bytes = src.as_bytes();
    let content_start = start + 1;
    let first_run = scanners::scan_string_run(&bytes[content_start..], quote);
    let mut i = content_start + first_run;
    if i < bytes.len() && bytes[i] == quote {
        // Fast path: unescaped string literal (zero heap allocation for <= 14 bytes!).
        return Ok((JsString::from(&src[content_start..i]), i + 1, false));
    }

    let mut units = Vec::new();
    let mut out = String::with_capacity(first_run + 16);
    out.push_str(&src[content_start..i]);
    let mut legacy = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Ok((JsString::finish_literal(units,out),i+1,legacy));
        }
        if b == b'\n' || b == b'\r' {
            return Err("SyntaxError: newline in string literal".into());
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            if bytes[i]==b'u'{
                let (cp,end)=unicode_escape(src,i)?;
                if let Some(ch)=char::from_u32(cp){out.push(ch)}
                else{JsString::push_unit(&mut units,&mut out,cp as u16)}
                i=end;
                continue
            }
            let (esc, next_i, is_legacy) = decode_escape(src, i)?;
            legacy |= is_legacy;
            out.push_str(&esc);
            i = next_i;
            continue;
        }
        let run = scanners::scan_string_run(&bytes[i..], quote);
        if run > 0 {
            out.push_str(&src[i..i + run]);
            i += run;
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Err(String::from("Invalid or unexpected token"))
}

fn decode_escape(src: &str, i: usize) -> Result<(String, usize, bool), String> {
    let bytes = src.as_bytes();
    let b = bytes[i];
    match b {
        b'n' => Ok((String::from("\n"), i + 1, false)),
        b'r' => Ok((String::from("\r"), i + 1, false)),
        b't' => Ok((String::from("\t"), i + 1, false)),
        b'b' => Ok((String::from("\u{0008}"), i + 1, false)),
        b'f' => Ok((String::from("\u{000C}"), i + 1, false)),
        b'v' => Ok((String::from("\u{000B}"), i + 1, false)),
        b'0'..=b'7' => {
            let legacy = b != b'0'
                || bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit());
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
            Ok((ch.to_string(), next, legacy))
        }
        b'\'' => Ok((String::from("'"), i + 1, false)),
        b'"' => Ok((String::from("\""), i + 1, false)),
        b'`' => Ok((String::from("`"), i + 1, false)),
        b'\\' => Ok((String::from("\\"), i + 1, false)),
        b'\n' => Ok((String::new(), i + 1, false)),
        b'\r' => {
            let next = if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i + 2
            } else {
                i + 1
            };
            Ok((String::new(), next, false))
        }
        b'x' => {
            let digits = src.get(i+1..i+3).filter(|d| d.bytes().all(|b|b.is_ascii_hexdigit()))
                .ok_or("Invalid hexadecimal escape")?;
            let code = u8::from_str_radix(digits, 16).map_err(|_| "Invalid hexadecimal escape")?;
            Ok(((code as char).to_string(), i + 3, false))
        }
        b'u' => {
            let (mut cp, mut next) = unicode_escape(src, i)?;
            if (0xd800..=0xdbff).contains(&cp) && src[next..].starts_with("\\u") {
                let (low, end) = unicode_escape(src, next + 1)?;
                if (0xdc00..=0xdfff).contains(&low) {
                    cp = 0x10000 + ((cp - 0xd800) << 10) + low - 0xdc00;
                    next = end;
                }
            }
            Ok((char::from_u32(cp).unwrap_or('\u{fffd}').to_string(), next, false))
        }
        _ => {
            let ch = src[i..].chars().next().unwrap();
            let s=if matches!(ch,'\u{2028}'|'\u{2029}') {String::new()} else {ch.to_string()};
            Ok((s, i + ch.len_utf8(), matches!(b, b'8' | b'9')))
        }
    }
}

fn read_template_literal(src: &str, start: usize, depth: usize) -> Result<(JsTok, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut parts = Vec::new();
    let mut raw_parts = Vec::new();
    let mut expr_sources = Vec::new();
    let mut cur = String::new();
    let mut raw_cur = String::new();
    use crate::value::JsString;
    let mut valid=true;
    let mut units=Vec::new();

    while i < bytes.len() {
        let run = scanners::scan_template_run(&bytes[i..]);
        if run > 0 {
            let seg = &src[i..i + run];
            cur.push_str(seg);
            raw_cur.push_str(seg);
            i += run;
            if i >= bytes.len() {
                break;
            }
        }
        let b = bytes[i];
        if b == b'`' {
            parts.push(valid.then(||JsString::finish_literal(units,cur)));
            raw_parts.push(raw_cur);
            return Ok((
                JsTok::Template(Box::new(TemplateTok {
                    parts,
                    raw_parts,
                    expr_sources,
                })),
                i + 1,
            ));
        }
        if b == b'\\' {
            let bs_start = i;
            i += 1;
            if i >= bytes.len() {
                break;
            }
            // The lexer cannot tell if this template has a tag. A malformed
            // escape poisons just this cooked segment and leaves its raw text
            // intact. Untagged templates reject such segments in the parser.
            let next_i=if bytes[i]==b'u' {
                if let Ok((point,end))=unicode_escape(src,i) {
                    if let Some(ch)=char::from_u32(point){cur.push(ch);}
                    else{JsString::push_unit(&mut units,&mut cur,point as u16);}
                    end
                }else{
                    valid=false;
                    i+1
                }
            }else if matches!(bytes[i],b'1'..=b'9') ||
                bytes[i]==b'0' && bytes.get(i+1).is_some_and(u8::is_ascii_digit) {
                valid=false;
                i+1
            }else if let Ok((esc,end,_))=decode_escape(src,i){
                cur.push_str(&esc);
                end
            }else{
                valid=false;
                i+1
            };
            if bytes[i] == b'\r' {
                raw_cur.push_str("\\\n");
            } else {
                raw_cur.push_str(&src[bs_start..next_i]);
            }
            i = next_i;
            continue;
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            let text=JsString::finish_literal(std::mem::take(&mut units),std::mem::take(&mut cur));
            parts.push(valid.then_some(text));
            valid=true;
            raw_parts.push(std::mem::take(&mut raw_cur));
            i += 2;
            let expr_start = i;
            let inner = tokenize(&src[i..], depth,false,true)?;
            i += inner.last().unwrap().start as usize;
            if bytes.get(i) != Some(&b'}') {
                return Err(format!("Unclosed substitution in template at byte {expr_start}"));
            }
            expr_sources.push(src[expr_start..i].to_owned());
            i += 1; // consume `}`
            continue;
        }

        // Both TV and TRV normalize literal CR and CRLF to LF.
        if b == b'\r' {
            cur.push('\n');
            raw_cur.push('\n');
            i += 1 + usize::from(bytes.get(i+1) == Some(&b'\n'));
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        cur.push(ch);
        raw_cur.push(ch);
        i += ch.len_utf8();
    }

    Err(String::from("Unterminated JS template literal"))
}

// Validate separators while scanning. A suffix belongs to an integer
// literal only, and an IdentifierStart may never immediately follow it.
fn read_js_number(src:&str,start:usize)->Result<(JsTok,usize),String>{
    fn digits(bytes:&[u8],i:&mut usize,radix:u32)->Result<usize,String>{
        let mut count=0;
        while let Some(&c)=bytes.get(*i){
            if (c as char).is_digit(radix) {count+=1;}
            else if c==b'_'{
                if count==0 || !bytes.get(*i+1).is_some_and(|&d|(d as char).is_digit(radix)){
                    return Err("SyntaxError: Invalid numeric separator".into())
                }
            }else{break;}
            *i+=1;
        }
        Ok(count)
    }
    let bytes=src.as_bytes();
    let mut i=start;
    let radix=match &bytes[i..]{
        [b'0',b'x'|b'X',..]=>16,
        [b'0',b'b'|b'B',..]=>2,
        [b'0',b'o'|b'O',..]=>8,
        _=>10
    };
    if radix!=10{i+=2;}
    let whole=digits(bytes,&mut i,radix)?;
    let leading_zero=radix==10&&whole>1&&bytes[start]==b'0';
    let legacy_octal=leading_zero&&bytes[start..i].iter().all(|c| *c<=b'7');
    if leading_zero&&bytes[start..i].contains(&b'_') || radix!=10&&whole==0 {
        return Err("SyntaxError: Invalid integer literal".into())
    }
    let mut integer=true;
    if radix==10 && !legacy_octal {
        if bytes.get(i)==Some(&b'.'){
            i+=1;
            integer=false;
            digits(bytes,&mut i,10)?;
        }
        if matches!(bytes.get(i), Some(b'e'|b'E')){
            i+=1;
            integer=false;
            if matches!(bytes.get(i),Some(b'+'|b'-')){i+=1;}
            if digits(bytes,&mut i,10)?==0{return Err("SyntaxError: Missing exponent".into())}
        }
    }
    let raw=&src[start..i];
    let literal=if raw.contains('_'){std::borrow::Cow::Owned(raw.replace('_',""))}else{std::borrow::Cow::Borrowed(raw)};
    let big=bytes.get(i)==Some(&b'n');
    if big{
        if !integer || leading_zero{return Err("SyntaxError: Invalid BigInt literal".into())}
        i+=1;
    }
    if let Some(&b)=bytes.get(i) && (b.is_ascii_alphanumeric() || matches!(b,b'_'|b'$'|b'\\')
        || b>=128 && src[i..].starts_with(|c|crate::regexp::identifier_char(c,true))){
        return Err("SyntaxError: Invalid suffix on numeric literal".into())
    }
    let token=if big{
        JsTok::BigInt(crate::value::BigInt::parse(&literal)?)
    }else{
        let value=if radix!=10 || legacy_octal{
            let (digits,base)=if legacy_octal{(&literal[..],8)}else{(&literal[2..],radix)};
            if digits.len()<=16 {
                u64::from_str_radix(digits,base).map_err(|_|"SyntaxError: Invalid number")? as f64
            }else if digits.trim_start_matches('0').len()>1024{
                f64::INFINITY
            }else{
                let s=if legacy_octal{std::borrow::Cow::Owned(format!("0o{digits}"))}else{literal};
                crate::value::BigInt::parse(&s)?.number()
            }
        }else if integer && !raw.contains('_') && raw.len() <= 15 {
            // Exact fast decimal integer parse (< 10^15 < 2^53).
            let mut v = 0u64;
            for &d in raw.as_bytes() {
                v = v * 10 + (d - b'0') as u64;
            }
            v as f64
        }else{
            literal.parse::<f64>().map_err(|_|"SyntaxError: Invalid number")?
        };
        if leading_zero{JsTok::LegacyNumber(value)}else{JsTok::Number(value)}
    };
    Ok((token,i))
}

#[test]
fn identifier_escapes_and_scalar_boundaries() {
    let t = tokenize_js(r#"x.\u0275prov; let \u{41}bc='\ud834\udd1e';"#).unwrap();
    assert_eq!(t[2].tok, JsTok::Ident("\u{275}prov".into()));
    assert_eq!(t[5].tok, JsTok::Ident("Abc".into()));
    assert_eq!(t[7].tok, JsTok::Str("\u{1d11e}".into()));
    for source in [r"\u0030", r"\u{120000}", r"x\u0020", r"'\x0Ж'", r"'\u000Ж'"] {
        assert!(tokenize_js(source).is_err());
    }
}
