//! Offline Test262 host. A mounted archive is the only source of module
//! bytes. Missing fixtures and foreign origins always fail locally.
use super::*;

impl JsRuntime {
    pub fn set_conformance_modules(&mut self, sources: Rc<HashMap<String, Vec<u8>>>) {
        self.modules.fixtures = Some(sources);
    }
    pub(super) fn load_conformance_fixture(&mut self, id: usize) {
        let url = &self.modules.entries[id].base;
        let path = url.path.as_str();
        let mime = if path.ends_with(".js") {
            "text/javascript"
        } else if path.ends_with(".wasm") {
            "application/wasm"
        } else if path.ends_with(".json") {
            "application/json"
        } else {
            "application/octet-stream"
        };
        let set = self.modules.fixtures.as_ref().unwrap().clone();
        let result = if url.origin() == "https://test262.invalid"
            && let Some(bytes) = set.get(path.trim_start_matches('/'))
        {
            self.accept_module(id, mime, bytes, None)
        } else {
            let msg = format!("TypeError: missing offline fixture {path}");
            self.modules.entries[id].fetch_failed = true;
            Err(self.throw_str(msg))
        };
        if let Err(reason) = result {
            self.modules.entries[id].error = Some(reason)
        }
    }

    pub fn parse_conformance_module(text: &str) -> Result<(), String> {
        parser::parse_with_url_budget(text, None, crate::parser::MAX_AST_BYTES).map(|_| ())
    }
    // Root references (including self-imports) resolve to the original
    // record, with no second copy of the program in the archive.
    pub fn link_conformance_module(&mut self, text: &str) -> Result<usize, JsVal> {
        if self.modules.fixtures.is_none() || !self.modules.entries.is_empty() {
            return Err(self.throw_str("TypeError: expected fresh offline module map"));
        }
        let url = self.document_base_url.clone();
        let root = self
            .modules
            .allocate(0, url.clone(), Options::default(), true)
            .map_err(|e| self.throw_str(e))?;
        self.modules
            .by_url
            .insert((0, url.to_string(), ModuleType::JavaScript), root);
        self.parse_module(root, text)?;
        self.pump_modules();
        if self.link_graph(root)?.is_none() {
            return Err(self.throw_str("Error: incomplete fixture graph"));
        }
        Ok(root)
    }
    pub fn poll_conformance_module(&mut self, root: usize) -> Result<bool, JsVal> {
        if self.modules.fixtures.is_none() || root >= self.modules.entries.len() {
            return Err(self.throw_str("Error: invalid test host module"));
        }
        let evaluated = self.evaluate_module(root)?;
        if evaluated.is_some() {
            self.drain_microtasks()
        }
        Ok(evaluated.is_some())
    }
}
