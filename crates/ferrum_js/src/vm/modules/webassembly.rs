//! JavaScript and Wasm share the same URL/module map. Fetch and CSP have
//! already run by the time a response reaches this file. A source import
//! gets the compiled object, an eager import uses its exported bindings.
use super::*;

impl JsRuntime {
    pub(super) fn parse_wasm_record(&mut self, id: usize, bytes: &[u8]) -> Result<(), JsVal> {
        let source = wasm::compile_bytes(self, bytes)?;
        let ObjectKind::WasmModule(m) = &self.heap[source.0].kind else {
            unreachable!()
        };
        let mut program = Module::default();
        let mut ids = HashMap::new();
        for e in &m.imports {
            if !ids.contains_key(&e.module) {
                let i =
                    program.request(e.module.clone(), ModuleType::JavaScript, Phase::Evaluation);
                ids.insert(&e.module, i);
            }
        }
        for (i, e) in m.exports.iter().enumerate() {
            let local = format!("*wasm-{i}*");
            program.exports.push(parser::Export {
                name: e.name.clone(),
                from: None,
                local: Some(local),
            });
        }
        self.create_record(id, program, None, Some(source))
    }

    pub(super) fn check_wasm_imports(&self, id: usize, source: ObjId) -> Result<(), String> {
        let ObjectKind::WasmModule(m) = &self.heap[source.0].kind else {
            unreachable!()
        };
        let r = self.modules.record(id);
        let map: HashMap<_, _> = r
            .program
            .requests
            .iter()
            .zip(&r.dependencies)
            .map(|(req, &dep)| (&req.0, dep))
            .collect();
        for import in &m.imports {
            let i = map[&import.module];
            if self
                .modules
                .resolve_export(i, &import.name, &mut HashSet::new())
                .is_none()
            {
                return Err(format!("Module does not provide export '{}'", import.name));
            }
        }
        Ok(())
    }

    pub(super) fn evaluate_wasm(&mut self, id: usize, source: ObjId) -> Result<(), JsVal> {
        let ObjectKind::WasmModule(m) = &self.heap[source.0].kind else {
            unreachable!()
        };
        let m = m.clone();
        let r = self.modules.record(id);
        let env = r.env;
        let names: Vec<_> = r
            .program
            .requests
            .iter()
            .zip(&r.dependencies)
            .map(|(req, &dep)| (req.0.clone(), self.modules.record(dep).namespace))
            .collect();
        let imports = self.alloc_obj(None, ObjectKind::Ordinary);
        for (key, ns) in names {
            self.set_prop_raw(imports, &symbols::escape(&key), JsVal::Object(ns));
        }
        let instance = wasm::create_instance(self, m.clone(), Some(&JsVal::Object(imports)))?;
        let exports = wasm::instance_exports(self, instance)?;
        for (i, e) in m.exports.iter().enumerate() {
            let value = self.get_prop(&exports, &symbols::escape(&e.name))?;
            self.define_var(env, &format!("*wasm-{i}*"), value, VarKind::Const);
        }
        Ok(())
    }
}
