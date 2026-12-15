//! HTML5 streaming tokenizer handling start/end tags, attributes, comments, doctypes,
//! CDATA, and raw text elements (`<script>`, `<style>`, `<textarea>`, `<title>`).

use crate::entities::decode_entities;

#[derive(Debug, Clone)]
pub enum HtmlToken {
    Doctype(String),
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

pub fn tokenize_html(input: &str) -> Vec<HtmlToken> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut raw_text_end_tag: Option<String> = None;

    while i < bytes.len() {
        // Handle `<script>`, `<style>`, `<textarea>`, `<title>` raw text mode
        if let Some(raw_tag) = &raw_text_end_tag {
            let start = i;
            let mut close_pos = None;
            while i < bytes.len() {
                if bytes[i] == b'<' && i + 2 + raw_tag.len() <= bytes.len() && bytes[i + 1] == b'/' {
                    let cand = &bytes[i + 2..i + 2 + raw_tag.len()];
                    if cand.eq_ignore_ascii_case(raw_tag.as_bytes()) {
                        let after = bytes.get(i + 2 + raw_tag.len()).copied().unwrap_or(b'>');
                        if after == b'>' || after == b'/' || after.is_ascii_whitespace() {
                            close_pos = Some(i);
                            break;
                        }
                    }
                }
                i += 1;
            }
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

        // Comment `<!-- ... -->`
        if input[i..].starts_with("<!--") {
            i += 4;
            if let Some(end) = input[i..].find("-->") {
                tokens.push(HtmlToken::Comment(input[i..i + end].to_owned()));
                i += end + 3;
            } else {
                tokens.push(HtmlToken::Comment(input[i..].to_owned()));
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

        // Doctype / Declaration `<!DOCTYPE ...>` or `<?xml ...?>`
        if bytes[i..].starts_with(b"<!") || bytes[i..].starts_with(b"<?") {
            let is_doctype = bytes.len() - i >= 9 && bytes[i..i + 9].eq_ignore_ascii_case(b"<!doctype");
            i += 2;
            let start = i;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            if is_doctype {
                let dt = input[start..i]
                    .trim_start_matches(|c: char| c.is_ascii_alphabetic())
                    .trim()
                    .to_owned();
                tokens.push(HtmlToken::Doctype(dt));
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
