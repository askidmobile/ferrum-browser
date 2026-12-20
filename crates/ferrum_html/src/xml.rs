//! Strict XML 1.0 + XML Namespaces 1.0 well-formedness parser.
//!
//! Enforces:
//! - Strict UTF-8 decoding (XML 1.0 §4.3.3 — invalid byte sequences are fatal errors)
//! - Disallowed C0 control characters rejection (XML 1.0 §2.2)
//! - Exact start/end tag matching, single root element, quoted attribute values,
//!   duplicate attribute rejection, and valid XML Name tokens
//! - Scoped `xmlns` / `xmlns:prefix` namespace resolution (preserving exact case & prefix)

use crate::dom::{DocWrapperKind, Document, NodeId, NodeKind};
use std::collections::HashMap;

const MAX_XML_DEPTH: usize = 512;

#[inline]
fn is_xml_char(cp: u32) -> bool {
    cp == 0x09
        || cp == 0x0A
        || cp == 0x0D
        || (0x20..=0xD7FF).contains(&cp)
        || (0xE000..=0xFFFD).contains(&cp)
        || (0x10000..=0x10FFFF).contains(&cp)
}

pub fn parse_xml_strict(bytes: &[u8]) -> Result<Document, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("Invalid UTF-8 in XML: {e}"))?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);

    // XML 1.0 §2.2 Char production check
    for ch in text.chars() {
        let cp = ch as u32;
        if !is_xml_char(cp) {
            return Err(format!("Disallowed XML character U+{cp:04X}"));
        }
    }

    let mut doc = Document::new();
    let root = doc.root();
    doc.set_doc_meta(
        root,
        "application/xml",
        "about:blank",
        false,
        DocWrapperKind::XmlDocument,
    );
    let mut parser = XmlParser {
        src: text.as_bytes(),
        pos: 0,
        doc,
        elem_stack: Vec::new(),
        ns_bindings: HashMap::from([(
            Some(String::from("xml")),
            vec![String::from("http://www.w3.org/XML/1998/namespace")],
        )]),
        ns_undo: Vec::new(),
        root_elem_count: 0,
    };
    parser.parse_document()?;
    Ok(parser.doc)
}

struct XmlParser<'a> {
    src: &'a [u8],
    pos: usize,
    doc: Document,
    elem_stack: Vec<(NodeId, String)>,
    ns_bindings: HashMap<Option<String>, Vec<String>>,
    ns_undo: Vec<Vec<Option<String>>>,
    root_elem_count: usize,
}

impl<'a> XmlParser<'a> {
    fn rest(&self) -> &'a str {
        // Safety: we always advance on valid UTF-8 char boundaries
        std::str::from_utf8(&self.src[self.pos..]).unwrap_or("")
    }

    fn peek_byte(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s.as_bytes())
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek_byte() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn current_parent(&self) -> NodeId {
        self.elem_stack
            .last()
            .map(|&(id, _)| id)
            .unwrap_or_else(|| self.doc.root())
    }

    fn resolve_ns(&self, prefix: Option<&str>) -> Option<String> {
        let key = prefix.map(str::to_owned);
        self.ns_bindings
            .get(&key)
            .and_then(|stack| stack.last())
            .filter(|uri| !uri.is_empty())
            .cloned()
    }

    fn pop_ns_scope(&mut self) {
        if let Some(keys) = self.ns_undo.pop() {
            for k in keys {
                if let Some(stack) = self.ns_bindings.get_mut(&k) {
                    stack.pop();
                }
            }
        }
    }

    fn parse_document(&mut self) -> Result<(), String> {
        while self.pos < self.src.len() {
            if self.peek_byte() == Some(b'<') {
                if self.starts_with("<!--") {
                    self.parse_comment()?;
                } else if self.starts_with("<![CDATA[") {
                    self.parse_cdata()?;
                } else if self.starts_with("<?") {
                    self.parse_pi()?;
                } else if self.starts_with("<!DOCTYPE") {
                    self.parse_doctype()?;
                } else if self.starts_with("</") {
                    self.parse_end_tag()?;
                } else {
                    self.parse_start_tag()?;
                }
            } else {
                self.parse_text()?;
            }
        }

        if !self.elem_stack.is_empty() {
            return Err(format!(
                "Unclosed XML element <{}>",
                self.elem_stack.last().unwrap().1
            ));
        }
        if self.root_elem_count != 1 {
            return Err(format!(
                "XML document must have exactly 1 root element (found {})",
                self.root_elem_count
            ));
        }
        Ok(())
    }

    fn parse_comment(&mut self) -> Result<(), String> {
        self.pos += 4; // skip `<!--`
        let start = self.pos;
        while self.pos < self.src.len() {
            if self.starts_with("-->") {
                let body = std::str::from_utf8(&self.src[start..self.pos])
                    .map_err(|e| e.to_string())?;
                if body.contains("--") || body.ends_with('-') {
                    return Err(String::from("XML comment cannot contain '--' or end with '-'"));
                }
                self.pos += 3;
                let cid = self.doc.create_comment(body);
                let parent = self.current_parent();
                self.doc.append_child(parent, cid);
                return Ok(());
            }
            self.pos += 1;
        }
        Err(String::from("Unterminated XML comment"))
    }

    fn parse_cdata(&mut self) -> Result<(), String> {
        if self.elem_stack.is_empty() {
            return Err(String::from("CDATA outside root element"));
        }
        self.pos += 9; // `<![CDATA[`
        let start = self.pos;
        while self.pos < self.src.len() {
            if self.starts_with("]]>") {
                let body = std::str::from_utf8(&self.src[start..self.pos])
                    .map_err(|e| e.to_string())?;
                self.pos += 3;
                let tid = self.doc.create_cdata_section(body);
                let parent = self.current_parent();
                self.doc.append_child(parent, tid);
                return Ok(());
            }
            self.pos += 1;
        }
        Err(String::from("Unterminated CDATA section"))
    }

    fn parse_pi(&mut self) -> Result<(), String> {
        let at_start = self.pos == 0;
        self.pos += 2; // `<?`
        let target = self.read_name()?;
        let data_start_before_ws = self.pos;
        self.skip_ws();
        let had_ws = self.pos > data_start_before_ws;
        let data_start = self.pos;
        while self.pos < self.src.len() {
            if self.starts_with("?>") {
                if !had_ws && self.pos != data_start_before_ws {
                    return Err(String::from("Missing whitespace after PI target"));
                }
                let data = std::str::from_utf8(&self.src[data_start..self.pos])
                    .map_err(|e| e.to_string())?;
                self.pos += 2;
                if target.eq_ignore_ascii_case("xml") {
                    if !at_start || target != "xml" {
                        return Err(String::from(
                            "Reserved PI target 'xml' (must be lowercase XML declaration at start of document)",
                        ));
                    }
                } else {
                    let pid = self.doc.create_processing_instruction(&target, data);
                    let parent = self.current_parent();
                    self.doc.append_child(parent, pid);
                }
                return Ok(());
            }
            self.pos += 1;
        }
        Err(String::from("Unterminated processing instruction"))
    }

    fn parse_doctype(&mut self) -> Result<(), String> {
        self.pos += 9; // `<!DOCTYPE`
        let start = self.pos;
        let mut in_bracket = false;
        let mut quote: Option<u8> = None;
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            self.pos += 1;
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'[' => in_bracket = true,
                b']' => in_bracket = false,
                b'>' if !in_bracket => {
                    let raw = std::str::from_utf8(&self.src[start..self.pos - 1])
                        .unwrap_or("")
                        .trim();
                    let dt_name = raw.split_whitespace().next().unwrap_or("").to_owned();
                    let dt = self.doc.alloc_node(NodeKind::Doctype(Box::new(
                        crate::dom::DoctypeData {
                            name: dt_name,
                            public_id: String::new(),
                            system_id: String::new(),
                        },
                    )));
                    let root = self.doc.root();
                    self.doc.append_child(root, dt);
                    return Ok(());
                }
                _ => {}
            }
        }
        Err(String::from("Unterminated DOCTYPE"))
    }

    fn read_name(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let mut end = 0usize;
        for (i, ch) in rest.char_indices() {
            let valid = if i == 0 {
                ch.is_ascii_alphabetic() || ch == '_' || ch == ':' || (!ch.is_ascii() && ch.is_alphabetic())
            } else {
                ch.is_ascii_alphanumeric()
                    || matches!(ch, '_' | ':' | '-' | '.')
                    || (!ch.is_ascii() && (ch.is_alphanumeric() || ch == '\u{00B7}'))
            };
            if valid {
                end = i + ch.len_utf8();
            } else {
                break;
            }
        }
        if end == 0 {
            return Err(format!("Expected XML name at byte {}", self.pos));
        }
        let name = rest[..end].to_owned();
        self.pos += end;
        Ok(name)
    }

    fn parse_start_tag(&mut self) -> Result<(), String> {
        if self.elem_stack.len() >= MAX_XML_DEPTH {
            return Err(format!("XML nesting depth exceeds maximum ({MAX_XML_DEPTH})"));
        }
        self.pos += 1; // skip `<`
        let qname = self.read_name()?;
        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        let mut seen_names: Vec<String> = Vec::new();

        let self_closing = loop {
            let before_ws = self.pos;
            self.skip_ws();
            if self.starts_with("/>") {
                self.pos += 2;
                break true;
            }
            if self.peek_byte() == Some(b'>') {
                self.pos += 1;
                break false;
            }
            if self.pos == before_ws && !raw_attrs.is_empty() {
                return Err(String::from("Missing whitespace between XML attributes"));
            }
            if self.pos >= self.src.len() {
                return Err(format!("Unterminated start tag <{qname}>"));
            }
            let attr_name = self.read_name()?;
            if seen_names.contains(&attr_name) {
                return Err(format!("Duplicate XML attribute '{attr_name}'"));
            }
            seen_names.push(attr_name.clone());
            self.skip_ws();
            if self.peek_byte() != Some(b'=') {
                return Err(format!("Expected '=' after XML attribute '{attr_name}'"));
            }
            self.pos += 1;
            self.skip_ws();
            let quote = match self.peek_byte() {
                Some(q @ (b'"' | b'\'')) => {
                    self.pos += 1;
                    q
                }
                _ => return Err(format!("Expected quoted value for XML attribute '{attr_name}'")),
            };
            let val_start = self.pos;
            while self.pos < self.src.len() && self.src[self.pos] != quote {
                if self.src[self.pos] == b'<' {
                    return Err(String::from("Unescaped '<' in XML attribute value"));
                }
                self.pos += 1;
            }
            if self.pos >= self.src.len() {
                return Err(format!("Unterminated value for XML attribute '{attr_name}'"));
            }
            let raw_val = std::str::from_utf8(&self.src[val_start..self.pos])
                .map_err(|e| e.to_string())?;
            self.pos += 1; // closing quote
            let decoded = decode_xml_entities(raw_val)?;
            raw_attrs.push((attr_name, decoded));
        };

        // Namespace declarations on this element
        let mut undo_keys: Vec<Option<String>> = Vec::new();
        for (k, v) in &raw_attrs {
            if k == "xmlns" {
                self.ns_bindings.entry(None).or_default().push(v.clone());
                undo_keys.push(None);
            } else if let Some(pfx) = k.strip_prefix("xmlns:") {
                if pfx.is_empty() {
                    return Err(String::from("Empty xmlns prefix"));
                }
                let key = Some(pfx.to_owned());
                self.ns_bindings
                    .entry(key.clone())
                    .or_default()
                    .push(v.clone());
                undo_keys.push(key);
            }
        }
        self.ns_undo.push(undo_keys);

        let ns_uri = if let Some((pfx, local)) = qname.split_once(':') {
            if pfx.is_empty() || local.is_empty() || local.contains(':') {
                return Err(format!("Invalid QName '{qname}'"));
            }
            let Some(uri) = self.resolve_ns(Some(pfx)) else {
                return Err(format!("Unbound XML namespace prefix '{pfx}'"));
            };
            Some(uri)
        } else {
            self.resolve_ns(None)
        };

        if self.elem_stack.is_empty() {
            self.root_elem_count += 1;
            if self.root_elem_count > 1 {
                return Err(String::from("Multiple root elements in XML document"));
            }
        }

        let mut attr_ns: Vec<Option<String>> = Vec::new();
        let mut any_attr_ns = false;
        for (k, _) in &raw_attrs {
            let ns = if k == "xmlns" || k.starts_with("xmlns:") {
                any_attr_ns = true;
                Some(String::from("http://www.w3.org/2000/xmlns/"))
            } else if let Some((pfx, local)) = k.split_once(':') {
                if pfx.is_empty() || local.is_empty() || local.contains(':') {
                    return Err(format!("Invalid attribute QName '{k}'"));
                }
                let Some(uri) = self.resolve_ns(Some(pfx)) else {
                    return Err(format!("Unbound XML attribute namespace prefix '{pfx}'"));
                };
                any_attr_ns = true;
                Some(uri)
            } else {
                None
            };
            attr_ns.push(ns);
        }

        let elem_id = self.doc.create_element_ns(ns_uri.as_deref(), &qname, raw_attrs);
        if any_attr_ns && let Some(el) = self.doc.as_element_mut(elem_id) {
            el.attr_ns = attr_ns;
        }
        let parent = self.current_parent();
        self.doc.append_child(parent, elem_id);

        if self_closing {
            self.pop_ns_scope();
        } else {
            self.elem_stack.push((elem_id, qname));
        }
        Ok(())
    }

    fn parse_end_tag(&mut self) -> Result<(), String> {
        self.pos += 2; // skip `</`
        let qname = self.read_name()?;
        self.skip_ws();
        if self.peek_byte() != Some(b'>') {
            return Err(format!("Expected '>' closing </{qname}>"));
        }
        self.pos += 1;

        let Some((_, expected)) = self.elem_stack.pop() else {
            return Err(format!("Unexpected closing tag </{qname}>"));
        };
        if expected != qname {
            return Err(format!("Mismatched closing tag </{qname}> (expected </{expected}>)"));
        }
        self.pop_ns_scope();
        Ok(())
    }

    fn parse_text(&mut self) -> Result<(), String> {
        let start = self.pos;
        while self.pos < self.src.len() && self.src[self.pos] != b'<' {
            self.pos += 1;
        }
        let raw = std::str::from_utf8(&self.src[start..self.pos]).map_err(|e| e.to_string())?;
        if raw.contains("]]>") {
            return Err(String::from("Illegal ']]>' in XML text"));
        }
        if self.elem_stack.is_empty() {
            if raw.bytes().any(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n')) {
                return Err(String::from("Non-whitespace text outside XML root element"));
            }
            return Ok(());
        }
        let decoded = decode_xml_entities(raw)?;
        let tid = self.doc.create_text(&decoded);
        let parent = self.current_parent();
        self.doc.append_child(parent, tid);
        Ok(())
    }
}

fn decode_xml_entities(input: &str) -> Result<String, String> {
    if !input.contains('&') {
        return Ok(input.to_owned());
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let rest = &input[i + 1..];
            let Some(semi) = rest.find(';') else {
                return Err(String::from("Unterminated XML entity reference"));
            };
            let ent = &rest[..semi];
            match ent {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    let cp = u32::from_str_radix(&ent[2..], 16)
                        .map_err(|_| format!("Invalid hex char ref '&{ent};'"))?;
                    if !is_xml_char(cp) {
                        return Err(format!("Disallowed XML character reference U+{cp:04X}"));
                    }
                    let ch = char::from_u32(cp)
                        .ok_or_else(|| format!("Invalid code point U+{cp:X}"))?;
                    out.push(ch);
                }
                _ if ent.starts_with('#') => {
                    let cp = ent[1..]
                        .parse::<u32>()
                        .map_err(|_| format!("Invalid dec char ref '&{ent};'"))?;
                    if !is_xml_char(cp) {
                        return Err(format!("Disallowed XML character reference U+{cp:04X}"));
                    }
                    let ch = char::from_u32(cp)
                        .ok_or_else(|| format!("Invalid code point U+{cp:X}"))?;
                    out.push(ch);
                }
                _ => return Err(format!("Unknown XML entity '&{ent};'")),
            }
            i += 1 + semi + 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Ok(out)
}
