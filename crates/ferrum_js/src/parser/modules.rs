//! Module syntax is collected separately from executable statements so
//! declarations can be linked before any code in a dependency cycle runs.
use super::*;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ModuleType {
    #[default]
    JavaScript,
    Json,
    Text,
    Bytes,
    Unsupported,
}
impl ModuleType {
    pub(crate) fn from_attribute(name: &str) -> Self {
        match name {
            "json" => Self::Json,
            "text" => Self::Text,
            "bytes" => Self::Bytes,
            _ => Self::Unsupported,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Phase {
    #[default]
    Evaluation,
    Source,
    Defer,
}

#[derive(Default)]
pub(crate) struct Module {
    pub body: Vec<JsStmt>,
    pub requests: Vec<(String, ModuleType, Phase)>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    pub stars: Vec<usize>,
    pub declarations: HashSet<String>,
}
pub(crate) struct Import {
    pub from: usize,
    pub name: Option<String>, // None selects the whole namespace.
    pub local: String,
}
pub(crate) struct Export {
    pub name: String,
    pub from: Option<usize>,
    pub local: Option<String>,
}

impl Module {
    pub(crate) fn request(&mut self, source: String, kind: ModuleType, phase: Phase) -> usize {
        if let Some(i) = self
            .requests
            .iter()
            .position(|(s, k, p)| s == &source && kind == *k && phase == *p)
        {
            return i;
        }
        self.requests.push((source, kind, phase));
        self.requests.len() - 1
    }
    fn declare(&mut self, stmt: JsStmt, export: bool) {
        let mut names = Vec::new();
        match &stmt {
            JsStmt::VarDecl { decls, .. } => {
                for (p, _) in decls {
                    bindings(p, &mut names)
                }
            }
            JsStmt::FuncDecl(f) => names.extend(f.name.clone()),
            JsStmt::ClassDecl { name, .. } => names.push(name.clone()),
            _ => {}
        }
        for name in names {
            self.declarations.insert(name.clone());
            if export {
                self.exports.push(Export {
                    name: name.clone(),
                    from: None,
                    local: Some(name),
                });
            }
        }
        self.body.push(stmt);
    }
}
fn bindings(p: &BindingPattern, names: &mut Vec<String>) {
    match p {
        BindingPattern::Ident(n) => names.push(n.clone()),
        BindingPattern::Array(v, rest) => {
            for (p, _) in v.iter().flatten() {
                bindings(p, names);
            }
            if let Some(p) = rest {
                bindings(p, names)
            }
        }
        BindingPattern::Object(v, rest) => {
            for (_, p, _) in v {
                bindings(p, names);
            }
            if let Some(p) = rest {
                bindings(p, names)
            }
        }
        BindingPattern::Target(_) => {}
    }
}

impl Parser {
    fn module_keyword(&mut self, name: &str) -> bool {
        self.plain_keyword(name) && self.eat_kw(name)
    }
    fn module_name(&mut self) -> Result<String, String> {
        if matches!(self.peek(), JsTok::Str(_)) {
            self.check_legacy_string()?;
        }
        match self.bump() {
            JsTok::Ident(n) => Ok(n),
            JsTok::Str(n) if n.raw_units().is_none() => Ok(n.to_string()),
            _ => Err("Expected a module binding".into()),
        }
    }
    fn from(&mut self, m: &mut Module, from: bool) -> Result<usize, String> {
        self.phase_from(m, from, Phase::Evaluation)
    }
    fn phase_from(&mut self, m: &mut Module, from: bool, phase: Phase) -> Result<usize, String> {
        if from && !self.module_keyword("from") {
            return Err("Expected 'from'".into());
        }
        self.check_legacy_string()?;
        let JsTok::Str(path) = self.bump() else {
            return Err("Expected a module specifier".into());
        };
        let mut kind = ModuleType::JavaScript;
        if self.plain_keyword("with") {
            self.bump();
            self.expect(&JsTok::LBrace)?;
            let mut names = HashSet::new();
            while self.peek() != &JsTok::RBrace {
                let name = self.module_name()?;
                self.expect(&JsTok::Colon)?;
                self.check_legacy_string()?;
                let JsTok::Str(value) = self.bump() else {
                    return Err("Expected a string import attribute".into());
                };
                if !names.insert(name.clone()) {
                    return Err("Duplicate import attribute".into());
                }
                if name != "type" || kind == ModuleType::Unsupported {
                    kind = ModuleType::Unsupported
                } else {
                    kind = ModuleType::from_attribute(&value);
                }
                if !self.eat(&JsTok::Comma) {
                    break;
                }
            }
            self.expect(&JsTok::RBrace)?;
        }
        self.consume_semicolon_asi()?;
        Ok(m.request(path.to_string(), kind, phase))
    }
    fn specifiers(&mut self, import: bool) -> Result<Vec<(String, String, bool)>, String> {
        self.expect(&JsTok::LBrace)?;
        let mut pairs = Vec::new();
        while self.peek() != &JsTok::RBrace {
            let string_name = matches!(self.peek(), JsTok::Str(_));
            let name = self.module_name()?;
            let alias = if self.module_keyword("as") {
                if import {
                    self.expect_ident()?
                } else {
                    self.module_name()?
                }
            } else {
                if import && string_name {
                    return Err("Expected an import binding".into());
                }
                name.clone()
            };
            pairs.push((name, alias, string_name));
            if !self.eat(&JsTok::Comma) {
                break;
            }
        }
        self.expect(&JsTok::RBrace)?;
        Ok(pairs)
    }
    fn import_decl(&mut self, m: &mut Module) -> Result<(), String> {
        self.bump();
        if matches!(self.peek(), JsTok::Str(_)) {
            self.from(m, false)?;
            return Ok(());
        }
        // "source" and "defer" remain valid ordinary default bindings.
        let phase = if self.plain_keyword("source")
            && matches!(self.peek_at(1), JsTok::Ident(_))
            && self.is_kw_at(2, "from")
        {
            self.bump();
            let local = self.expect_ident()?;
            let from = self.phase_from(m, true, Phase::Source)?;
            m.imports.push(Import {
                from,
                local,
                name: None,
            });
            return Ok(());
        } else if self.plain_keyword("defer") && self.peek_at(1) == &JsTok::Star {
            self.bump();
            Phase::Defer
        } else {
            Phase::Evaluation
        };
        let mut names = Vec::new();
        let more = if matches!(self.peek(), JsTok::Ident(_)) {
            names.push((Some("default".to_string()), self.expect_ident()?));
            self.eat(&JsTok::Comma)
        } else {
            true
        };
        if more {
            if self.eat(&JsTok::Star) {
                if !self.module_keyword("as") {
                    return Err("Expected a namespace alias".into());
                }
                names.push((None, self.expect_ident()?));
            } else {
                for (name, local, _) in self.specifiers(true)? {
                    names.push((Some(name), local));
                }
            }
        }
        let from = self.phase_from(m, true, phase)?;
        for (name, local) in names {
            m.imports.push(Import { from, name, local });
        }
        Ok(())
    }
    fn export_decl(&mut self, m: &mut Module) -> Result<(), String> {
        if self.module_keyword("default") {
            let asynchronous = self.plain_keyword("async")
                && self.is_kw_at(1, "function")
                && !self.tokens[self.pos + 1].had_newline_before;
            let local = if self.plain_keyword("function") || asynchronous {
                if asynchronous {
                    self.bump();
                }
                let mut f = self.parse_function(asynchronous, false)?;
                let name = f.name.get_or_insert_with(|| "*default*".to_owned()).clone();
                m.declare(JsStmt::FuncDecl(Arc::new(f)), false);
                name
            } else if self.plain_keyword("class") {
                let (name, expr) = self.parse_class(false)?;
                if let Some(name) = name {
                    m.declare(
                        JsStmt::ClassDecl {
                            name: name.clone(),
                            expr,
                        },
                        false,
                    );
                    name
                } else {
                    let name = "*default*".to_string();
                    m.declare(
                        JsStmt::VarDecl {
                            kind: VarKind::Let,
                            decls: vec![(BindingPattern::Ident(name.clone()), Some(expr))],
                        },
                        false,
                    );
                    name
                }
            } else {
                let value = self.parse_assign_expr()?;
                self.consume_semicolon_asi()?;
                let name = "*default*".to_owned();
                m.declare(
                    JsStmt::VarDecl {
                        kind: VarKind::Const,
                        decls: vec![(BindingPattern::Ident(name.clone()), Some(value))],
                    },
                    false,
                );
                name
            };
            m.exports.push(Export {
                name: "default".into(),
                from: None,
                local: Some(local),
            });
        } else if self.eat(&JsTok::Star) {
            let alias = if self.module_keyword("as") {
                Some(self.module_name()?)
            } else {
                None
            };
            let from = self.from(m, true)?;
            if let Some(name) = alias {
                m.exports.push(Export {
                    name,
                    from: Some(from),
                    local: None,
                });
            } else {
                m.stars.push(from);
            }
        } else if self.peek() == &JsTok::LBrace {
            let names = self.specifiers(false)?;
            let from = if self.is_kw("from") {
                Some(self.from(m, true)?)
            } else {
                self.consume_semicolon_asi()?;
                None
            };
            for (local, name, string_name) in names {
                if string_name && from.is_none() {
                    return Err("A string-named indirect export requires a module specifier".into());
                }
                m.exports.push(Export {
                    local: Some(local),
                    name,
                    from,
                });
            }
        } else {
            let declaration = self.parse_stmt(None)?;
            if matches!(declaration, JsStmt::VarDecl{kind,..} if kind.resource()) {
                return Err("SyntaxError: using cannot be directly exported".into());
            }
            if !matches!(
                declaration,
                JsStmt::VarDecl { .. } | JsStmt::FuncDecl(_) | JsStmt::ClassDecl { .. }
            ) {
                return Err("Expected export declaration".into());
            }
            m.declare(declaration, true);
        }
        Ok(())
    }
    fn module(&mut self) -> Result<Module, String> {
        let mut m = Module::default();
        while self.peek() != &JsTok::Eof {
            if self.plain_keyword("import")
                && !matches!(self.peek_at(1), JsTok::Dot | JsTok::LParen)
            {
                self.import_decl(&mut m)?;
            } else if self.module_keyword("export") {
                self.export_decl(&mut m)?;
            } else {
                let stmt = self.parse_stmt(None)?;
                m.declare(stmt, false);
            }
        }
        self.validate_scope(&m.body, &[], true)?;
        for i in &m.imports {
            if self.bad_name(&i.local) {
                return Err(format!("Invalid import binding: {}", i.local));
            }
            if !m.declarations.insert(i.local.clone()) {
                return Err(format!("Duplicate module binding: {}", i.local));
            }
        }
        let mut names = HashSet::new();
        for e in &m.exports {
            if !names.insert(&e.name) {
                return Err(format!("Duplicate export: {}", e.name));
            }
            if e.from.is_none()
                && let Some(local) = &e.local
                && !m.declarations.contains(local)
            {
                return Err(format!("Export not declared: {local}"));
            }
        }
        Ok(m)
    }
}
pub(crate) fn parse(source: &str) -> Result<Module, String> {
    let mut parser = Parser {
        source: Arc::from(source),
        tokens: crate::lexer::tokenize_module(source)?,
        pos: 0,
        depth: 0,
        module_goal: true,
        in_async: true,
        in_generator: false,
        no_suspend: false,
        cover_inits: 0,
        allow_target: false,
        home: Home::None,
        private_refs: Vec::new(),
        allow_return: false,
        strict: true,
        speculative: 0,
        nodes: 0,
        no_in: false,
    };
    parser
        .module()
        .and_then(|m| {
            parser.finish_cover()?;
            Ok(m)
        })
        .map_err(|e| parser.annotate(source, e))
}
