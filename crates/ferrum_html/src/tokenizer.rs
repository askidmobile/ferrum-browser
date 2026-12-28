//! HTML5 streaming tokenizer handling start/end tags, attributes, comments, doctypes,
//! CDATA, and raw text elements (`<script>`, `<style>`, `<textarea>`, `<title>`).

use crate::entities::decode_entities;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlToken {
    Doctype(Box<crate::dom::DoctypeData>),
    StartTag {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    EndTag(String),
    Text(String),
    Comment(String),
}

pub(crate) fn raw_text_element(name: &str) -> bool {
    matches!(name, "script" | "style" | "xmp" | "noembed" | "noframes" | "iframe")
}

fn comment_data(raw: &str) -> String {
    if raw.contains('\0') {
        raw.replace('\0', "\u{FFFD}")
    } else {
        raw.to_owned()
    }
}

pub fn tokenize_html(input: &str) -> Vec<HtmlToken> {
    tokenize_with_script_offsets(input, |_, _| {})
}

pub(crate) fn tokenize_with_script_offsets(
    input: &str,
    mut script: impl FnMut(usize, usize),
) -> Vec<HtmlToken> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut raw_text_end_tag: Option<String> = None;

    while i < bytes.len() {
        // Handle `<script>`, `<style>`, `<textarea>`, `<title>` raw text mode
        if let Some(raw_tag) = &raw_text_end_tag {
            let start = i;
            // Skip whole runs of script/style text with the standard
            // library's byte search. Only '<' can start a matching end tag.
            let close_pos = loop {
                let Some(offset) = input[i..].find('<') else {
                    i = bytes.len();
                    break None;
                };
                i += offset;
                let end = i + 2 + raw_tag.len();
                if end <= bytes.len() && bytes[i + 1] == b'/'
                    && bytes[i + 2..end].eq_ignore_ascii_case(raw_tag.as_bytes())
                {
                    let after = bytes.get(end).copied().unwrap_or(b'>');
                    if after == b'>' || after == b'/' || after.is_ascii_whitespace() {
                        break Some(i);
                    }
                }
                i += 1;
            };
            let text_end = close_pos.unwrap_or(bytes.len());
            if text_end > start {
                let raw_slice = &input[start..text_end];
                let content = if raw_tag == "textarea" || raw_tag == "title" {
                    decode_entities(raw_slice)
                } else {
                    raw_slice.to_owned()
                };
                tokens.push(HtmlToken::Text(content));
            }
            if let Some(cp) = close_pos {
                i = cp + 2 + raw_tag.len();
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                tokens.push(HtmlToken::EndTag(raw_tag.clone()));
            }
            raw_text_end_tag = None;
            continue;
        }

        if bytes[i] != b'<' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            let decoded = decode_entities(&input[start..i]);
            if !decoded.is_empty() {
                tokens.push(HtmlToken::Text(decoded));
            }
            continue;
        }

        // Comment `<!-- ... -->` (WHATWG HTML5 §13.2.5.43–§13.2.5.50)
        if input[i..].starts_with("<!--") {
            i += 4;
            if bytes.get(i) == Some(&b'>') {
                tokens.push(HtmlToken::Comment(String::new()));
                i += 1;
            } else if bytes[i..].starts_with(b"->") {
                tokens.push(HtmlToken::Comment(String::new()));
                i += 2;
            } else if let Some(end) = input[i..].find("-->") {
                tokens.push(HtmlToken::Comment(comment_data(&input[i..i + end])));
                i += end + 3;
            } else {
                tokens.push(HtmlToken::Comment(comment_data(&input[i..])));
                break;
            }
            continue;
        }

        // CDATA `<![CDATA[ ... ]]>`
        if input[i..].starts_with("<![CDATA[") {
            i += 9;
            if let Some(end) = input[i..].find("]]>") {
                tokens.push(HtmlToken::Text(input[i..i + end].to_owned()));
                i += end + 3;
            } else {
                tokens.push(HtmlToken::Text(input[i..].to_owned()));
                break;
            }
            continue;
        }

        // Bogus comment `<?...>` (WHATWG HTML5 §13.2.5.6 -> §13.2.5.42; reconsumes `?`)
        if bytes[i..].starts_with(b"<?") {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            tokens.push(HtmlToken::Comment(comment_data(&input[start..i])));
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Doctype `<!DOCTYPE ...>` or markup-declaration bogus comment `<!...>`
        // (WHATWG HTML5 §13.2.5.41 -> §13.2.5.42 / §13.2.5.52)
        if bytes[i..].starts_with(b"<!") {
            let is_doctype =
                bytes.len() - i >= 9 && bytes[i..i + 9].eq_ignore_ascii_case(b"<!doctype");
            i += 2;
            let start = i;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            if is_doctype {
                let body = &input[start + "doctype".len()..i];
                let dt = crate::dom::DoctypeData::from_html(body, i < bytes.len());
                tokens.push(HtmlToken::Doctype(Box::new(dt)));
            } else {
                tokens.push(HtmlToken::Comment(comment_data(&input[start..i])));
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Closing tag `</tag>`
        if i + 2 < bytes.len() && bytes[i + 1] == b'/' {
            let next_ch = bytes[i + 2];
            if next_ch.is_ascii_alphabetic() {
                i += 2;
                let start = i;
                while i < bytes.len() && bytes[i] != b'>' && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let tag = input[start..i].to_ascii_lowercase();
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                tokens.push(HtmlToken::EndTag(tag));
                continue;
            }
        }

        // Start tag `<tag attr="val">`
        if i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            let name_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            let name = input[name_start..i].to_ascii_lowercase();
            let mut attrs = Vec::new();
            let mut self_closing = false;

            while i < bytes.len() {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= bytes.len() {
                    break;
                }
                if bytes[i] == b'>' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'/' {
                    self_closing = true;
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'>' {
                        i += 1;
                        break;
                    }
                    continue;
                }

                let attr_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'='
                    && bytes[i] != b'>'
                    && (bytes[i] != b'/' || i == attr_start)
                {
                    i += 1;
                }
                if i == attr_start {
                    i += 1;
                    continue;
                }
                let attr_name = input[attr_start..i].to_owned();

                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let attr_val = if i < bytes.len() && bytes[i] == b'=' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                        let q = bytes[i];
                        i += 1;
                        let val_start = i;
                        while i < bytes.len() && bytes[i] != q {
                            i += 1;
                        }
                        let v = decode_entities(&input[val_start..i]);
                        if i < bytes.len() {
                            i += 1;
                        }
                        v
                    } else {
                        let val_start = i;
                        while i < bytes.len()
                            && !bytes[i].is_ascii_whitespace()
                            && bytes[i] != b'>'
                        {
                            i += 1;
                        }
                        decode_entities(&input[val_start..i])
                    }
                } else {
                    String::new()
                };

                attrs.push((attr_name, attr_val));
            }

            let enters_raw = !self_closing && (raw_text_element(&name)
                || matches!(name.as_str(), "textarea" | "title"));
            if enters_raw {
                raw_text_end_tag = Some(name.clone());
                if name == "script" {
                    script(tokens.len(), i);
                }
            }
            tokens.push(HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            });
            continue;
        }

        // Literal `<` not forming a valid tag (e.g. `2 < 5` in loose text)
        tokens.push(HtmlToken::Text(String::from("<")));
        i += 1;
    }

    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_text_search_preserves_utf8_script_offsets_and_false_end_tags() {
        let input = "ю<script>π<η</scripture><</sCrIpT ><textarea>&amp;≤</textarea><script>終<";
        let mut offsets = Vec::new();
        let tokens = tokenize_with_script_offsets(input, |token, byte| offsets.push((token, byte)));
        assert_eq!(offsets, [(1, input.find('π').unwrap()), (7, input.find('終').unwrap())]);
        assert_eq!(tokens[2], HtmlToken::Text("π<η</scripture><".into()));
        assert_eq!(tokens[3], HtmlToken::EndTag("script".into()));
        assert_eq!(tokens[5], HtmlToken::Text("&≤".into()));
        assert_eq!(tokens[8], HtmlToken::Text("終<".into()));
    }

    #[test]
    fn bogus_comments_emit_comment_tokens_per_html5() {
        // Lit child-part markers `<?lit$...$>` preserve leading `?`.
        assert_eq!(
            tokenize_html("<!--?lit$1$--><?lit$2$><div id=\"a\"></div>"),
            vec![
                HtmlToken::Comment("?lit$1$".into()),
                HtmlToken::Comment("?lit$2$".into()),
                HtmlToken::StartTag {
                    name: "div".into(),
                    attrs: vec![("id".into(), "a".into())],
                    self_closing: false,
                },
                HtmlToken::EndTag("div".into()),
            ]
        );

        // XML processing instruction, empty `<?>`, and NUL replacement.
        assert_eq!(
            tokenize_html("<?xml version=\"1.0\"?><?>"),
            vec![
                HtmlToken::Comment("?xml version=\"1.0\"?".into()),
                HtmlToken::Comment("?".into()),
            ]
        );
        assert_eq!(
            tokenize_html("<?a\0b><!c\0d><!--e\0f-->"),
            vec![
                HtmlToken::Comment("?a\u{FFFD}b".into()),
                HtmlToken::Comment("c\u{FFFD}d".into()),
                HtmlToken::Comment("e\u{FFFD}f".into()),
            ]
        );

        // Non-DOCTYPE, non-comment `<!...>` declarations emit bogus comments.
        assert_eq!(
            tokenize_html("<!foo><!foo bar><!><!->"),
            vec![
                HtmlToken::Comment("foo".into()),
                HtmlToken::Comment("foo bar".into()),
                HtmlToken::Comment(String::new()),
                HtmlToken::Comment("-".into()),
            ]
        );

        // Unclosed bogus comments at EOF.
        assert_eq!(
            tokenize_html("<?abc"),
            vec![HtmlToken::Comment("?abc".into())]
        );
        assert_eq!(tokenize_html("<?"), vec![HtmlToken::Comment("?".into())]);
        assert_eq!(
            tokenize_html("<!abc"),
            vec![HtmlToken::Comment("abc".into())]
        );
        assert_eq!(
            tokenize_html("<!"),
            vec![HtmlToken::Comment(String::new())]
        );
    }

    #[test]
    fn doctype_comments_cdata_and_raw_text_preserved() {
        assert_eq!(
            tokenize_html("<!DOCTYPE html><!-- normal --><!--><!---><p>hi</p>"),
            vec![
                HtmlToken::Doctype(Box::new(crate::dom::DoctypeData {
                    name: "html".into(),
                    ..Default::default()
                })),
                HtmlToken::Comment(" normal ".into()),
                HtmlToken::Comment(String::new()),
                HtmlToken::Comment(String::new()),
                HtmlToken::StartTag {
                    name: "p".into(),
                    attrs: vec![],
                    self_closing: false,
                },
                HtmlToken::Text("hi".into()),
                HtmlToken::EndTag("p".into()),
            ]
        );
        assert_eq!(
            tokenize_html("<svg><![CDATA[a < b]]></svg>"),
            vec![
                HtmlToken::StartTag {
                    name: "svg".into(),
                    attrs: vec![],
                    self_closing: false,
                },
                HtmlToken::Text("a < b".into()),
                HtmlToken::EndTag("svg".into()),
            ]
        );
        assert_eq!(
            tokenize_html("<script>const m = \"<?lit$1$>\";</script>"),
            vec![
                HtmlToken::StartTag {
                    name: "script".into(),
                    attrs: vec![],
                    self_closing: false,
                },
                HtmlToken::Text("const m = \"<?lit$1$>\";".into()),
                HtmlToken::EndTag("script".into()),
            ]
        );
    }
}
