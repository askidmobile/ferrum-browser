//! Import attributes are part of a module's identity. Only the JavaScript
//! branch reaches the JS parser. JSON and text supply a single default export.
use super::*;

fn json_mime(text: &str) -> bool {
    let value = text
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(value.as_str(), "application/json" | "text/json")
        || value.split_once('/').is_some_and(|(top, sub)| {
            !top.is_empty() && sub.ends_with("+json") && !sub.contains('/')
        })
}

impl JsRuntime {
    pub(super) fn import_options(&mut self, value: Option<&JsVal>) -> Result<ModuleType, JsVal> {
        let Some(options) = value.filter(|v| !matches!(v, JsVal::Undefined)) else {
            return Ok(ModuleType::JavaScript);
        };
        if !matches!(options, JsVal::Object(_)) {
            return Err(self.throw_str("TypeError: import options must be an object"));
        }
        let attrs = self.get_prop(options, "with")?;
        if matches!(attrs, JsVal::Undefined) {
            return Ok(ModuleType::JavaScript);
        }
        let JsVal::Object(id) = attrs else {
            return Err(self.throw_str("TypeError: import attributes must be an object"));
        };
        let mut kind = ModuleType::JavaScript;
        // Enumerate first, then get each descriptor just before reading its
        // value. A getter can change the enumerability of a later property.
        for key in self.checked_keys(&attrs, false, false)? {
            if !self.checked_slot(id, &key)?.is_some_and(|s| s.enumerable) {
                continue;
            }
            let JsVal::Str(text) = self.get_prop(&attrs, &key)? else {
                return Err(self.throw_str("TypeError: import attribute values must be strings"));
            };
            kind = if key == "type" && kind != ModuleType::Unsupported {
                ModuleType::from_attribute(&text)
            } else {
                ModuleType::Unsupported
            };
        }
        if kind == ModuleType::Unsupported {
            return Err(self.throw_str("TypeError: unsupported module attributes"));
        }
        Ok(kind)
    }
    pub(super) fn accept_module(
        &mut self,
        id: usize,
        mime: &str,
        bytes: &[u8],
        pre_parsed: Option<Result<Module, String>>,
    ) -> Result<(), JsVal> {
        let kind = self.modules.entries[id].options.kind;
        if kind == ModuleType::JavaScript
            && mime
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/wasm")
        {
            self.module_bytes(bytes.len())?;
            return self.parse_wasm_record(id, bytes);
        }
        if kind == ModuleType::Bytes {
            self.module_bytes(bytes.len())?;
            let data = crate::blob::uint8(self, bytes.to_vec());
            if let JsVal::Object(id) = data
                && let ObjectKind::TypedArray { view, .. } = &self.heap[id.0].kind
            {
                let ab = self.register_buffer(view.buffer.clone(), None);
                self.mark_immutable(ab);
            }
            return self.create_record(id, data_module(), Some(data), None);
        }
        let valid = match kind {
            ModuleType::JavaScript => javascript_mime(mime),
            ModuleType::Json => json_mime(mime),
            ModuleType::Text | ModuleType::Bytes => true,
            ModuleType::Unsupported => false,
        };
        if !valid {
            self.modules.entries[id].fetch_failed = true;
            return Err(self.throw_str("TypeError: expected a matching module MIME type"));
        }
        self.parse_module_pre(id, &String::from_utf8_lossy(bytes), pre_parsed)
    }
    pub(super) fn read_module_source(
        &mut self,
        id: usize,
        text: &str,
    ) -> Result<(Module, Option<JsVal>), JsVal> {
        let value = match self.modules.entries[id].options.kind {
            ModuleType::JavaScript => {
                let module_url = self.modules.entries[id].base.to_string();
                let budget = self.current_ast_budget();
                let program = parser::parse_with_url_budget(text, Some(&module_url), budget)
                    .map_err(|msg| {
                        self.throw_str(crate::parser::format_compile_error(&msg).into_owned())
                    })?;
                return Ok((program, None));
            }
            ModuleType::Json => json_parse_str(self, text)?,
            ModuleType::Text => JsVal::str(text),
            ModuleType::Unsupported | ModuleType::Bytes => {
                return Err(self.throw_str("TypeError: unsupported module type"));
            }
        };
        Ok((data_module(), Some(value)))
    }
}
fn data_module() -> Module {
    let mut module = Module::default();
    module.exports.push(parser::Export {
        name: "default".into(),
        from: None,
        local: Some("*default*".into()),
    });
    module
}
