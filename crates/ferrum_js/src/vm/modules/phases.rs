//! Source-phase loads stop at the requested record. Deferred imports link
//! the graph, evaluate dependencies with top-level await and expose a
//! distinct namespace. Its first ordinary property operation runs the
//! remaining synchronous graph. Loading, linking and evaluation failures
//! have different lifetimes.
use super::*;

impl ModuleMap {
    pub(super) fn namespace_binding(&self, id: usize, phase: Phase) -> Option<Binding> {
        match phase {
            Phase::Source => self.record(id).source.map(Binding::Namespace),
            Phase::Defer => Some(Binding::Deferred(id)),
            Phase::Evaluation => Some(Binding::Namespace(self.record(id).namespace)),
        }
    }
    // A graph walk only descends through non-source requests. Loading a
    // compiled Wasm module must not fetch or evaluate its declared imports.
    fn gather_async(&self, root: usize, seen: &mut HashSet<usize>, out: &mut Vec<usize>) {
        let mut pending = vec![root];
        while let Some(i) = pending.pop() {
            if !seen.insert(i) {
                continue;
            }
            let r = self.record(i);
            if r.has_await {
                out.push(i);
                continue;
            }
            for (&child, req) in r.dependencies.iter().zip(&r.program.requests).rev() {
                if req.2 != Phase::Source {
                    pending.push(child)
                }
            }
        }
    }
    fn eager_children(&self, i: usize) -> Vec<usize> {
        let r = self.record(i);
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        for (&child, req) in r.dependencies.iter().zip(&r.program.requests) {
            match req.2 {
                Phase::Source => {}
                Phase::Defer => self.gather_async(child, &mut visited, &mut out),
                Phase::Evaluation => out.push(child),
            }
        }
        out
    }
}

enum Step {
    Enter(usize),
    Exit(usize, Vec<usize>),
}

impl JsRuntime {
    fn expand(&mut self, id: usize) -> Result<(), JsVal> {
        let r = self.modules.record(id);
        if r.dependencies.len() == r.program.requests.len() {
            return Ok(());
        }
        let specs = r.program.requests.clone();
        let entry = &self.modules.entries[id];
        let realm = entry.realm;
        let base = entry.base.clone();
        let mut options = entry.options.clone();
        // SRI metadata is local to the outer request.
        options.integrity.clear();
        options.parser_inserted = false;
        let mut dependencies = Vec::with_capacity(specs.len());
        for (specifier, kind, _) in specs {
            if kind == ModuleType::Unsupported {
                return Err(self.throw_str("SyntaxError: unsupported static import attributes"));
            }
            options.kind = kind;
            let url = self
                .modules
                .resolve(realm, &base, &specifier)
                .map_err(|e| self.throw_str(format!("TypeError: {e}")))?;
            let i = self
                .modules
                .allocate(realm, url, options.clone(), false)
                .map_err(|e| self.throw_str(format!("TypeError: {e}")))?;
            dependencies.push(i);
        }
        self.modules.entries[id]
            .record
            .as_mut()
            .unwrap()
            .dependencies = dependencies;
        self.pump_modules();
        Ok(())
    }

    pub(super) fn loaded_graph(&mut self, root: usize) -> Result<Option<Vec<usize>>, JsVal> {
        let mut seen = HashSet::new();
        let mut stack = vec![(root, Phase::Evaluation, false)];
        let mut order = Vec::new();
        let mut pending = false;
        while let Some((i, phase, done)) = stack.pop() {
            if done {
                order.push(i);
                continue;
            }
            let entry = &self.modules.entries[i];
            if let Some(error) = &entry.error {
                return Err(error.clone());
            }
            let Some(r) = &entry.record else {
                pending = true;
                continue;
            };
            if phase == Phase::Source {
                if r.source.is_none() {
                    return Err(self.throw_str("SyntaxError: module has no source object"));
                }
                continue;
            }
            if !seen.insert(i) {
                continue;
            }
            if let Err(e) = self.expand(i) {
                self.modules.entries[i].error = Some(e.clone());
                return Err(e);
            }
            stack.push((i, phase, true));
            let r = self.modules.record(i);
            for (&child, req) in r.dependencies.iter().zip(&r.program.requests).rev() {
                stack.push((child, req.2, false))
            }
        }
        Ok((!pending).then_some(order))
    }

    pub(super) fn deferred_namespace(&mut self, id: usize) -> ObjId {
        let r = self.modules.record(id);
        if let Some(o) = r.deferred {
            return o;
        }
        let ns = r.namespace;
        let obj = self.alloc_obj(None, ObjectKind::ModuleNamespace { deferred: Some(id) });
        // "then" is never exposed by a deferred namespace. Promise
        // resolution can inspect it without forcing evaluation.
        let mut props = self.heap[ns.0].props.clone();
        props.remove("then");
        if let Some(tag) = props.get_mut("@@toStringTag") {
            tag.value = JsVal::str("Deferred Module")
        }
        self.heap[obj.0].props = props;
        self.heap[obj.0].extensible = false;
        self.modules.entries[id].record.as_mut().unwrap().deferred = Some(obj);
        obj
    }

    pub(in crate::vm) fn trigger_deferred(
        &mut self,
        ns: ObjId,
        key: Option<&str>,
    ) -> Result<(), JsVal> {
        let ObjectKind::ModuleNamespace { deferred: Some(id) } = self.heap[ns.0].kind else {
            return Ok(());
        };
        if key.is_some_and(|s| s == "then" || s.starts_with("@@")) {
            return Ok(());
        }
        if self.evaluation_done(id)? {
            return Ok(());
        }
        if ferrum_platform::stack_is_low() {
            return Err(self.throw_str("RangeError: module nesting limit"));
        }
        let steps = self.plan(&[id]);
        // Preflight the entire tree before running a single statement.
        // In particular a cycle through an evaluating parent is not ready.
        for step in &steps {
            if let Step::Enter(i) = *step {
                let r = self.modules.record(i);
                if r.executing
                    || (r.has_await || r.evaluation.is_some()) && !self.evaluation_done(i)?
                {
                    return Err(
                        self.throw_str("TypeError: module is not ready for synchronous evaluation")
                    );
                }
            }
        }
        let realm = self.modules.entries[id].realm;
        self.with_realm(realm, |rt| {
            if !rt.run_steps(&steps)? {
                return Err(rt.throw_str("TypeError: deferred evaluation suspended"));
            }
            Ok(())
        })
    }

    // Keep enter/exit events so an evaluation can detect re-entrant
    // reads, including those reaching an ancestor through another import.
    fn plan(&self, roots: &[usize]) -> Vec<Step> {
        let mut active = HashSet::new();
        let mut visited = HashSet::new();
        let mut parents = vec![Vec::new(); self.modules.entries.len()];
        let mut cyclic = false;
        let mut stack: Vec<_> = roots.iter().rev().copied().map(Step::Enter).collect();
        let mut out = Vec::new();
        while let Some(step) = stack.pop() {
            match step {
                Step::Enter(i) => {
                    if !visited.insert(i) {
                        continue;
                    }
                    active.insert(i);
                    out.push(Step::Enter(i));
                    let mut deps = self.modules.eager_children(i);
                    for &dep in &deps {
                        parents[dep].push(i);
                        cyclic |= active.contains(&dep);
                    }
                    deps.retain(|dep| !active.contains(dep));
                    stack.push(Step::Exit(i, deps.clone()));
                    stack.extend(deps.into_iter().rev().map(Step::Enter));
                }
                Step::Exit(i, deps) => {
                    active.remove(&i);
                    out.push(Step::Exit(i, deps));
                }
            }
        }
        if cyclic {
            // Reverse postorder on the transposed graph identifies each
            // strongly connected component. An outside caller waits for
            // the root, including its top-level await, even on an edge
            // naming a leaf that has already finished.
            let mut owner = vec![usize::MAX; parents.len()];
            for step in out.iter().rev() {
                let Step::Exit(i, _) = step else { continue };
                if owner[*i] != usize::MAX {
                    continue;
                }
                let mut pending = vec![*i];
                while let Some(dep) = pending.pop() {
                    if owner[dep] != usize::MAX {
                        continue;
                    }
                    owner[dep] = *i;
                    pending.extend(&parents[dep]);
                }
            }
            for step in &mut out {
                if let Step::Exit(i, deps) = step {
                    for dep in deps {
                        if owner[*i] != owner[*dep] {
                            *dep = owner[*dep];
                        }
                    }
                }
            }
        }
        out
    }

    fn evaluation_done(&self, i: usize) -> Result<bool, JsVal> {
        let Some(p) = self.modules.record(i).evaluation else {
            return Ok(false);
        };
        match &self.heap[p.0].kind {
            ObjectKind::Promise(pr) => match &pr.state {
                PromiseState::Rejected(e) => Err(e.clone()),
                PromiseState::Fulfilled(_) => Ok(true),
                PromiseState::Pending => Ok(false),
            },
            _ => Ok(false),
        }
    }

    fn start_record(&mut self, i: usize) {
        let p = self.create_promise(PromiseState::Pending);
        let r = self.modules.entries[i].record.as_mut().unwrap();
        r.evaluation = Some(p);
        let code = r.code.take().unwrap();
        let source = r.source;
        let env = r.env;
        let saved = self.push_current_script(None);
        let result = if let Some(source) = source {
            self.evaluate_wasm(i, source)
                .map(|_| self.settle_promise(p, JsVal::Undefined, false))
        } else {
            code.run(self, env, p)
        };
        self.pop_current_script(saved);
        if let Err(e) = result {
            self.settle_promise(p, e, true)
        }
    }

    fn run_steps(&mut self, steps: &[Step]) -> Result<bool, JsVal> {
        let mut pending = false;
        let mut entered = Vec::new();
        let result = (|| {
            for step in steps {
                match step {
                    &Step::Enter(i) => {
                        let r = self.modules.entries[i].record.as_mut().unwrap();
                        if !r.executing {
                            entered.push(i);
                            r.executing = true;
                        }
                    }
                    Step::Exit(i, dependencies) => {
                        let i = *i;
                        if self.modules.record(i).evaluation.is_none() {
                            let mut ready = true;
                            for &dep in dependencies {
                                ready &= self.evaluation_done(dep)?;
                            }
                            if ready {
                                self.start_record(i);
                            }
                        }
                        pending |= !self.evaluation_done(i)?;
                        if entered.last() == Some(&i) {
                            self.modules.entries[i].record.as_mut().unwrap().executing = false;
                            entered.pop();
                        }
                    }
                }
            }
            Ok(!pending)
        })();
        for i in entered {
            self.modules.entries[i].record.as_mut().unwrap().executing = false
        }
        result
    }

    pub(super) fn module_phase(&mut self, id: usize, phase: Phase) -> Result<Option<ObjId>, JsVal> {
        let realm = self.modules.entries[id].realm;
        self.with_realm(realm, |rt| {
            if phase == Phase::Source {
                let entry = &rt.modules.entries[id];
                if let Some(e) = &entry.error {
                    return Err(e.clone());
                }
                let Some(r) = &entry.record else {
                    return Ok(None);
                };
                return r
                    .source
                    .map(Some)
                    .ok_or_else(|| rt.throw_str("SyntaxError: module has no source object"));
            }
            if rt.link_graph(id)?.is_none() {
                return Ok(None);
            }
            let mut roots = Vec::new();
            if phase == Phase::Defer {
                rt.modules
                    .gather_async(id, &mut HashSet::new(), &mut roots);
            } else {
                roots.push(id)
            }
            let plan = rt.plan(&roots);
            rt.step_budget = rt.task_budget();
            // A pending root must yield to earlier evaluation jobs. Draining
            // microtasks here and immediately restarting the same root can
            // settle an importer before the dependency's own import promise.
            if !rt.run_steps(&plan)? {
                return Ok(None);
            }
            Ok(Some(if phase == Phase::Defer {
                rt.deferred_namespace(id)
            } else {
                rt.modules.record(id).namespace
            }))
        })
    }
}
