//! Recursive-descent + Pratt ES6+ JavaScript Parser with Automatic Semicolon Insertion (ASI),
//! destructuring, arrow functions, classes, template literals, and `async`/`await`.

pub(crate) mod modules;
mod targets;
mod declarations;
mod classes;
pub(crate) use classes::{Home,EvalContext};
use crate::ast::*;
use crate::lexer::{tokenize_expr, tokenize_js, JsTok, TemplateTok, TokenItem};
use std::sync::Arc;

/// Maximum genuine nesting depth (blocks, parens, nested functions/arrays/objects),
/// aligned with V8 while chained constructs (`if/else if`, ternaries, binary/logical/
/// member/assign/unary chains) are parsed iteratively with O(1) recursion depth.
pub const MAX_NESTING_DEPTH: usize = 1024;

/// Maximum AST nodes (statements + primary expressions) permitted for a single
/// script/module parse to prevent OOM aborts on pathological multi-million-node
/// inputs while easily accommodating large real-world JavaScript bundles.
pub const MAX_AST_NODES: usize = 1_000_000;

/// A thread-safe (`Send + Sync + 'static`), pre-parsed classic JavaScript program
/// produced on a background worker thread via [`pre_parse_script`] and evaluated in
/// O(1) handoff via [`crate::JsRuntime::eval_pre_parsed`].
#[derive(Debug, Clone)]
pub struct PreParsedScript {
    pub(crate) stmts: Vec<JsStmt>,
}

impl PreParsedScript {
    pub fn stmts(&self) -> &[JsStmt] {
        &self.stmts
    }
}

const _: () = {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    let _ = assert_send_sync::<PreParsedScript>;
};

/// Lexes and parses a JavaScript classic script on any thread (e.g. a background
/// worker pool) without touching a `JsRuntime`.
pub fn pre_parse_script(source: &str) -> Result<PreParsedScript, String> {
    Ok(PreParsedScript {
        stmts: parse_script(source)?,
    })
}

pub fn parse_script(source: &str) -> Result<Vec<JsStmt>, String> {
    parse_eval(source,false,EvalContext::default())
}

pub(crate) fn parse_eval(source:&str,inherited_strict:bool,context:EvalContext)->Result<Vec<JsStmt>,String>{
    let tokens = tokenize_js(source)?;
    let mut p = Parser {
        source: Arc::from(source),
        tokens,
        pos: 0,
        depth: 0,
        strict: false,
        module_goal: false,
        in_async:false,
        in_generator:false,
        no_suspend:false,
        cover_inits:0,
        allow_target:context.allow_target,
        home:context.home,private_refs:Vec::new(),allow_return:false,
        speculative:0,
        nodes: 0,
        no_in: false,
    };
    p.strict=inherited_strict||p.use_strict(0);
    p.parse_stmt_list(&JsTok::Eof).and_then(|mut s|{
        if !context.private.is_empty(){
            p.private_refs.retain(|n|!context.private.contains(n));
        }
        p.finish_cover()?;
        if s.iter().any(|st| matches!(st, JsStmt::VarDecl {kind,..} if kind.resource())) {
            return Err("SyntaxError: using at script top level".into());
        }
        p.validate_scope(&s,&[],false)?;
        if p.strict{s.insert(0,JsStmt::Strict);}
        Ok(s)
    }).map_err(|err| p.annotate(source, err))
}

/// Parse the parameter and body grammars with distinct boundaries. A
/// comment or delimiter supplied in one must not consume the other.
/// Never evaluate a synthetic script to obtain the function object.
pub(crate) fn function_source(
    params:&str, body:&str, is_async:bool, is_generator:bool
)->(String,usize){
    let prefix=match (is_async,is_generator) {
        (false,false)=>"function anonymous(",
        (true,false)=>"async function anonymous(",
        (false,true)=>"function* anonymous(",
        (true,true)=>"async function* anonymous(",
    };
    let source=format!("{prefix}{params}\n) {{\n{body}\n}}");
    (source,prefix.len()+params.len()+1)
}
pub(crate) fn dynamic_function(
    source:&str, close:usize, is_async:bool, is_generator:bool
)->Result<FunctionAst,String>{
    let mut p=Parser::expression(source)?;
    // Skip the fixed introducer and name. All user-supplied tokens
    // are parsed under the goal corresponding to this constructor.
    p.pos=2+usize::from(is_async)+usize::from(is_generator);
    let params=p.parameters(is_async,is_generator,false)?;
    if p.tokens[p.pos-1].start as usize!=close {
        return Err("Invalid dynamic function parameters".into());
    }
    let strict=p.use_strict(p.pos+1);
    let body=p.function_body(&params,true,is_async,is_generator,false)?;
    if p.peek()!=&JsTok::Eof || p.tokens[p.pos-1].end as usize!=source.len() {
        return Err("Invalid dynamic function body".into());
    }
    p.finish_cover()?;
    let has_declarations = FunctionAst::compute_has_declarations(&body);
    let simple_params = FunctionAst::compute_simple_params(&params);
    let fast_num = crate::fastnum::compile(&params, &body);
    Ok(FunctionAst {
        constructor:None, implicit:false, strict, source:p.function_source(0),
        name:None, params, body, is_arrow:false, is_method:false, is_async, is_generator,
        has_declarations, simple_params, fast_num, simple_hoists: std::sync::OnceLock::new(),
    })
}

pub fn parse_single_expr(source: &str) -> Result<JsExpr, String> {
    let mut p=Parser::expression(source)?;
    let expr=p.parse_expr()?;
    p.expect(&JsTok::Eof)?;
    p.finish_cover()?;
    Ok(expr)
}

struct Parser {
    source: Arc<str>,
    tokens: Vec<TokenItem>,
    pos: usize,
    depth: usize,
    strict: bool,
    module_goal: bool,
    in_async:bool,
    in_generator:bool,
    no_suspend:bool,
    cover_inits:usize,
    allow_target:bool,
    home:Home,
    private_refs:Vec<String>,
    allow_return:bool,
    speculative:usize,
    nodes: usize,
    no_in: bool,
}

impl Parser {
    fn expression(source:&str)->Result<Self,String>{
        let tokens = tokenize_expr(source)?;
        Ok(Parser {
            source: Arc::from(source),
            tokens,
            pos: 0,
            depth: 0,
            strict: false,
            module_goal: false,
            in_async:false,
            in_generator:false,
            no_suspend:false,
            cover_inits:0,
            allow_target:false,home:Home::None,private_refs:Vec::new(),allow_return:false,
            speculative:0,
            nodes: 0,
            no_in: false,
        })
    }

    #[inline]
    fn bump_node(&mut self) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > MAX_AST_NODES {
            return Err(String::from("RangeError: JavaScript AST size limit exceeded"));
        }
        Ok(())
    }

    #[inline]
    pub(super) fn with_in<T>(&mut self, allow_in: bool, f: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        let prev = self.no_in;
        self.no_in = !allow_in;
        let res = f(self);
        self.no_in = prev;
        res
    }

    fn resplit_regex_as_div(&mut self) -> Result<(), String> {
        if !matches!(self.peek(), JsTok::Regex(_)) {
            return Ok(());
        }
        let tok = &self.tokens[self.pos];
        let start = tok.start as usize;
        let end = tok.end as usize;
        let nl = tok.had_newline_before;
        let slice = &self.source[start..end];
        let (op_tok, op_len) = if slice.starts_with("/=") {
            (JsTok::SlashEq, 2usize)
        } else {
            (JsTok::Slash, 1usize)
        };
        let first = TokenItem {
            tok: op_tok,
            had_newline_before: nl,
            flags: 0,
            start: start as u32,
            end: (start + op_len) as u32,
        };
        let rest_offset = (start + op_len) as u32;
        let mut rest = tokenize_expr(&self.source[start + op_len..end])?;
        if matches!(rest.last().map(|t| &t.tok), Some(JsTok::Eof)) {
            rest.pop();
        }
        for item in &mut rest {
            item.start += rest_offset;
            item.end += rest_offset;
        }
        self.tokens
            .splice(self.pos..=self.pos, std::iter::once(first).chain(rest));
        Ok(())
    }
    fn function_source(&self, start: usize) -> Option<FunctionSource> {
        let from = self.tokens.get(start)?.start;
        let to = self.tokens.get(self.pos.checked_sub(1)?)?.end;
        let span = self.source.get(from as usize..to as usize)?;
        // Nested arrows can capture arguments. Escaped identifiers,
        // templates and direct eval must not lose access to it either.
        let may_eval = span.contains("eval") || span.contains("\\u");
        let needs_arguments = span.contains("arguments") || may_eval;
        let needs_target = span.contains("target") || may_eval;
        Some(FunctionSource { text: Arc::clone(&self.source), start: from, end: to, needs_arguments, needs_target, may_eval })
    }

    fn annotate(&self,source:&str,err:String)->String {
        let offset = self.tokens.get(self.pos).map(|t| t.start as usize).unwrap_or(source.len());
        let prefix = &source[..offset];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let column = crate::value::JsString::utf16_len_str(prefix.rsplit('\n').next().unwrap_or("")) + 1;
        format!("{err} at {line}:{column}")
    }

    fn peek(&self) -> &JsTok {
        self.tokens
            .get(self.pos)
            .map(|t| &t.tok)
            .unwrap_or(&JsTok::Eof)
    }

    fn peek_at(&self, offset: usize) -> &JsTok {
        self.tokens
            .get(self.pos + offset)
            .map(|t| &t.tok)
            .unwrap_or(&JsTok::Eof)
    }

    fn had_newline(&self) -> bool {
        self.tokens
            .get(self.pos)
            .map(|t| t.had_newline_before)
            .unwrap_or(true)
    }

    pub(super) fn current_escaped(&self) -> bool {
        self.tokens.get(self.pos).is_some_and(|t| t.is_escaped())
    }

    pub(super) fn escaped_at(&self, offset: usize) -> bool {
        self.tokens
            .get(self.pos + offset)
            .is_some_and(|t| t.is_escaped())
    }

    pub(super) fn is_kw_at(&self, offset: usize, kw: &str) -> bool {
        self.tokens.get(self.pos + offset).is_some_and(|t| {
            !t.is_escaped() && matches!(&t.tok, JsTok::Ident(s) if s == kw)
        })
    }

    pub(super) fn check_legacy_string(&self) -> Result<(), String> {
        if self.strict
            && self
                .tokens
                .get(self.pos)
                .is_some_and(|t| t.has_legacy_escape())
        {
            return Err("SyntaxError: legacy escape sequence in string literal in strict mode".into());
        }
        Ok(())
    }

    fn bump(&mut self) -> JsTok {
        let idx = self.pos;
        if idx + 1 < self.tokens.len() {
            self.pos += 1;
            if self.speculative > 0 {
                return self.tokens[idx].tok.clone();
            }
            let slot = &mut self.tokens[idx].tok;
            // Move owned payloads out of the token vector instead of cloning
            // every identifier/string. Unit tokens stay in place: parser
            // backtracking checks (parenthesized patterns/commas) inspect
            // consumed punctuation kinds.
            match slot {
                JsTok::Ident(_)
                | JsTok::Private(_)
                | JsTok::BigInt(_)
                | JsTok::Str(_)
                | JsTok::Regex(_)
                | JsTok::Template(_) => std::mem::replace(slot, JsTok::Eof),
                _ => slot.clone(),
            }
        } else {
            self.tokens
                .get(idx)
                .map(|t| t.tok.clone())
                .unwrap_or(JsTok::Eof)
        }
    }

    fn eat(&mut self, expected: &JsTok) -> bool {
        if self.peek() == expected {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn is_kw(&self, kw: &str) -> bool {
        self.is_kw_at(0, kw)
    }

    fn expect(&mut self, expected: &JsTok) -> Result<(), String> {
        let got = self.bump();
        if &got == expected {
            Ok(())
        } else {
            Err(format!("JS syntax error: expected {expected:?}, got {got:?}"))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        match self.bump() {
            JsTok::Ident(s) => Ok(s),
            other => Err(format!("JS syntax error: expected identifier, got {other:?}")),
        }
    }

    fn consume_semicolon_asi(&mut self) -> Result<(), String> {
        if self.eat(&JsTok::Semi) {
            return Ok(());
        }
        if self.had_newline() || matches!(self.peek(), JsTok::RBrace | JsTok::Eof) {
            return Ok(());
        }
        Err(format!(
            "JS syntax error: expected ';' or newline before {:?}",
            self.peek()
        ))
    }

    fn parse_stmt_list(&mut self, end_tok: &JsTok) -> Result<Vec<JsStmt>, String> {
        let mut stmts = Vec::new();
        while self.peek() != end_tok && self.peek() != &JsTok::Eof {
            let stmt = self.parse_stmt(None)?;
            if stmts.len() == stmts.capacity() {
                stmts
                    .try_reserve(1)
                    .map_err(|_| String::from("RangeError: JavaScript parser memory limit exceeded"))?;
            }
            stmts.push(stmt);
        }
        Ok(stmts)
    }

    fn parse_block(&mut self) -> Result<Vec<JsStmt>, String> {
        self.expect(&JsTok::LBrace)?;
        let stmts = self.with_in(true, |p| p.parse_stmt_list(&JsTok::RBrace))?;
        self.expect(&JsTok::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self, pending_label: Option<String>) -> Result<JsStmt, String> {
        self.nested(|p| p.parse_stmt_inner(pending_label))
    }

    // Count genuine recursive grammar edges (blocks, parens, nested functions,
    // arrays, objects, destructuring). Chained constructs (`if/else if`,
    // ternaries, binary/logical/member/assign/unary chains) are parsed
    // iteratively and do not grow `self.depth`.
    fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        if self.depth >= MAX_NESTING_DEPTH || ferrum_platform::stack_is_low() {
            return Err(String::from("SyntaxError: Maximum JavaScript nesting depth exceeded"));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    /// Loops and with take Statement, rather than StatementListItem.
    /// Annex B allows an ordinary function in a sloppy if branch.
    fn single_statement(&mut self, branch:bool) -> Result<JsStmt,String> {
        if self.is_kw("let") && !self.strict && self.peek_at(1)!=&JsTok::LBracket {
            let expr=self.parse_expr()?;
            self.consume_semicolon_asi()?;
            return Ok(JsStmt::Expr(expr))
        }
        let stmt=self.parse_stmt(None)?;
        let mut inner=&stmt;
        while let JsStmt::Labeled(_,body)=inner { inner=body; }
        match inner {
            JsStmt::FuncDecl(f) if branch && !self.strict && !f.is_generator &&
                !f.is_async && matches!(stmt,JsStmt::FuncDecl(_)) => Ok(JsStmt::Block(vec![stmt])),
            JsStmt::FuncDecl(_) | JsStmt::ClassDecl{..}
              | JsStmt::VarDecl {kind:VarKind::Let|VarKind::Const|VarKind::Using|VarKind::AwaitUsing,..} =>
                Err("SyntaxError: declaration requires a block".into()),
            _=>Ok(stmt),
        }
    }

    fn parse_stmt_inner(&mut self, pending_label: Option<String>) -> Result<JsStmt, String> {
        self.bump_node()?;
        if self.eat(&JsTok::Semi) {
            return Ok(JsStmt::Empty);
        }
        if self.peek() == &JsTok::LBrace {
            let blk = JsStmt::Block(self.parse_block()?);
            return Ok(match pending_label {
                Some(lbl) => JsStmt::Labeled(lbl, Box::new(blk)),
                None => blk,
            });
        }

        // Labeled statement `label: stmt` (supports labeled blocks `e: { ... break e; }`, loops, nested labels)
        if self.peek_at(1) == &JsTok::Colon
            && matches!(self.peek(), JsTok::Ident(n) if !matches!(n.as_str(), "case" | "default"))
        {
            let lbl = match self.bump() {
                JsTok::Ident(name) => name,
                _ => unreachable!(),
            };
            if Self::reserved_word(&lbl)
                || (self.bad_name(&lbl) && !matches!(lbl.as_str(), "eval" | "arguments"))
            {
                return Err("SyntaxError: invalid label name".into());
            }
            self.bump();
            let is_loop = matches!(
                self.peek(),
                JsTok::Ident(k) if matches!(k.as_str(), "while" | "do" | "for")
            );
            let inner = if self.is_kw("let") && !self.strict && self.peek_at(1)!=&JsTok::LBracket {
                JsStmt::Labeled(lbl,Box::new(self.single_statement(false)?))
            } else if is_loop && pending_label.is_none() {
                self.parse_stmt(Some(lbl))?
            } else {
                let s = self.parse_stmt(if is_loop { Some(lbl.clone()) } else { None })?;
                if matches!(s,JsStmt::VarDecl{kind:VarKind::Let|VarKind::Const|VarKind::Using|VarKind::AwaitUsing,..}|JsStmt::ClassDecl{..}) ||
                    matches!(&s,JsStmt::FuncDecl(f) if self.strict||f.is_generator||f.is_async) {
                    return Err("SyntaxError: a declaration cannot have a label".into())
                }
                JsStmt::Labeled(lbl, Box::new(s))
            };
            return Ok(match pending_label {
                Some(outer) => JsStmt::Labeled(outer, Box::new(inner)),
                None => inner,
            });
        }

        let stmt = self.parse_stmt_body(pending_label.clone())?;
        Ok(match (&stmt, pending_label) {
            (
                JsStmt::While { .. }
                | JsStmt::DoWhile { .. }
                | JsStmt::For { .. }
                | JsStmt::ForInOf { .. },
                _,
            ) => stmt,
            (_, Some(lbl)) => JsStmt::Labeled(lbl, Box::new(stmt)),
            (_, None) => stmt,
        })
    }

    fn parse_stmt_body(&mut self, pending_label: Option<String>) -> Result<JsStmt, String> {

        let kw_kind = if self.current_escaped() {
            20
        } else {
            match self.peek() {
                JsTok::Ident(kw) => match kw.as_str() {
                    "with" => 0u8,
                    "debugger" => 1,
                    "let" if self.let_reference() => 2,
                    "let" if self.let_before_block() => 3,
                    "using" | "await" if self.using_head(false).is_some() => 4,
                    "var" | "let" | "const" => 5,
                    "function" => 6,
                    "async" if self.plain_keyword("async")
                        && self.is_kw_at(1, "function")
                        && !self.tokens.get(self.pos + 1).map(|t| t.had_newline_before).unwrap_or(false) => 7,
                    "class" => 8,
                    "if" => 9,
                    "while" => 10,
                    "do" => 11,
                    "for" => 12,
                    "switch" => 13,
                    "return" => 14,
                    "break" => 15,
                    "continue" => 16,
                    "throw" => 17,
                    "try" => 18,
                    "export" => 19,
                    _ => 20,
                },
                _ => 20,
            }
        };
        if kw_kind != 20 {
            match kw_kind {
                0 => {
                    if self.strict{return Err("SyntaxError: with is forbidden in strict mode".into());}
                    self.bump();
                    self.expect(&JsTok::LParen)?;
                    let expr=self.parse_expr()?;
                    self.expect(&JsTok::RParen)?;
                    return Ok(JsStmt::With(expr,Box::new(self.single_statement(false)?)));
                }
                1 => {
                    self.bump();
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Empty);
                }
                2 => {
                    let expr=self.parse_expr()?;
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Expr(expr));
                }
                3 => {
                    self.bump();
                    return Ok(JsStmt::Expr(JsExpr::Ident(String::from("let"))))
                }
                4 => {
                    let decl = self.parse_var_decl_no_semi()?;
                    self.consume_semicolon_asi()?;
                    return Ok(decl);
                }
                5 => {
                    let decl = self.parse_var_decl_no_semi()?;
                    self.consume_semicolon_asi()?;
                    return Ok(decl);
                }
                6 => {
                    let f = self.parse_function(false, true)?;
                    return Ok(JsStmt::FuncDecl(Arc::new(f)));
                }
                7 => {
                    self.bump();
                    let f = self.parse_function(true, true)?;
                    return Ok(JsStmt::FuncDecl(Arc::new(f)));
                }
                8 => {
                    let (opt_name, cls_expr) = self.parse_class(true)?;
                    return Ok(JsStmt::ClassDecl {
                        name: opt_name.unwrap_or_default(),
                        expr: cls_expr,
                    });
                }
                9 => {
                    // Iterative parsing for arbitrarily long `if (...) ... else if (...) ... else ...`
                    // chains (zero recursion growth even for 10,000+ chained branches).
                    self.bump();
                    self.expect(&JsTok::LParen)?;
                    let first_cond = self.parse_expr()?;
                    self.expect(&JsTok::RParen)?;
                    let first_then = self.single_statement(true)?;
                    if !self.eat_kw("else") {
                        return Ok(JsStmt::If {
                            cond: first_cond,
                            then_branch: Box::new(first_then),
                            else_branch: None,
                        });
                    }
                    if !self.is_kw("if") {
                        let else_branch = Some(Box::new(self.single_statement(true)?));
                        return Ok(JsStmt::If {
                            cond: first_cond,
                            then_branch: Box::new(first_then),
                            else_branch,
                        });
                    }
                    let mut chain = vec![(first_cond, first_then)];
                    let mut final_else = None;
                    loop {
                        self.bump(); // consume `if`
                        self.expect(&JsTok::LParen)?;
                        let cond = self.parse_expr()?;
                        self.expect(&JsTok::RParen)?;
                        let then_branch = self.single_statement(true)?;
                        chain.push((cond, then_branch));
                        if self.eat_kw("else") {
                            if self.is_kw("if") {
                                continue;
                            }
                            final_else = Some(Box::new(self.single_statement(true)?));
                        }
                        break;
                    }
                    let mut acc = final_else;
                    while let Some((cond, then_branch)) = chain.pop() {
                        acc = Some(Box::new(JsStmt::If {
                            cond,
                            then_branch: Box::new(then_branch),
                            else_branch: acc,
                        }));
                    }
                    return Ok(*acc.unwrap());
                }
                10 => {
                    self.bump();
                    self.expect(&JsTok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&JsTok::RParen)?;
                    let body = Box::new(self.single_statement(false)?);
                    return Ok(JsStmt::While {
                        label: pending_label,
                        cond,
                        body,
                    });
                }
                11 => {
                    self.bump();
                    let body = Box::new(self.single_statement(false)?);
                    if !self.eat_kw("while") {
                        return Err(String::from("Expected 'while' after 'do' body"));
                    }
                    self.expect(&JsTok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&JsTok::RParen)?;
                    let _ = self.eat(&JsTok::Semi);
                    return Ok(JsStmt::DoWhile {
                        label: pending_label,
                        body,
                        cond,
                    });
                }
                12 => {
                    return self.parse_for_stmt(pending_label);
                }
                13 => {
                    self.bump();
                    self.expect(&JsTok::LParen)?;
                    let discriminant = self.parse_expr()?;
                    self.expect(&JsTok::RParen)?;
                    self.expect(&JsTok::LBrace)?;
                    let mut cases = Vec::new();
                    while self.peek() != &JsTok::RBrace && self.peek() != &JsTok::Eof {
                        let test = if self.eat_kw("case") {
                            let e = self.parse_expr()?;
                            self.expect(&JsTok::Colon)?;
                            Some(e)
                        } else if self.eat_kw("default") {
                            self.expect(&JsTok::Colon)?;
                            None
                        } else {
                            return Err(format!("Expected 'case' or 'default' in switch, got {:?}", self.peek()));
                        };
                        let mut body = Vec::new();
                        while self.peek() != &JsTok::RBrace
                            && self.peek() != &JsTok::Eof
                            && !self.is_kw("case")
                            && !self.is_kw("default")
                        {
                            let stmt=self.parse_stmt(None)?;
                            if matches!(stmt,JsStmt::VarDecl{kind,..} if kind.resource()) {
                                return Err("SyntaxError: using requires a block in a switch clause".into());
                            }
                            body.push(stmt);
                        }
                        cases.push((test, body));
                    }
                    self.expect(&JsTok::RBrace)?;
                    return Ok(JsStmt::Switch {
                        discriminant,
                        cases,
                    });
                }
                14 => {
                    if !self.allow_return {
                        return Err("SyntaxError: return outside function".into());
                    }
                    self.bump();
                    if self.eat(&JsTok::Semi)
                        || self.had_newline()
                        || matches!(self.peek(), JsTok::RBrace | JsTok::Eof)
                    {
                        return Ok(JsStmt::Return(None));
                    }
                    let expr = self.parse_expr()?;
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Return(Some(expr)));
                }
                15 => {
                    self.bump();
                    let lbl = if !self.had_newline()
                        && let JsTok::Ident(s) = self.peek().clone()
                    {
                        if Self::reserved_word(&s)
                            || (self.bad_name(&s) && !matches!(s.as_str(), "eval" | "arguments"))
                        {
                            return Err("SyntaxError: invalid label name".into());
                        }
                        self.bump();
                        Some(s)
                    } else {
                        None
                    };
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Break(lbl));
                }
                16 => {
                    self.bump();
                    let lbl = if !self.had_newline()
                        && let JsTok::Ident(s) = self.peek().clone()
                    {
                        if Self::reserved_word(&s)
                            || (self.bad_name(&s) && !matches!(s.as_str(), "eval" | "arguments"))
                        {
                            return Err("SyntaxError: invalid label name".into());
                        }
                        self.bump();
                        Some(s)
                    } else {
                        None
                    };
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Continue(lbl));
                }
                17 => {
                    self.bump();
                    if self.had_newline(){return Err("SyntaxError: newline after throw".into())}
                    let expr = self.parse_expr()?;
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Throw(expr));
                }
                18 => {
                    self.bump();
                    let try_block = self.parse_block()?;
                    let mut catch_param = None;
                    let mut catch_block = None;
                    if self.eat_kw("catch") {
                        if self.eat(&JsTok::LParen) {
                            catch_param = Some(Box::new(self.parse_binding_pattern()?));
                            self.expect(&JsTok::RParen)?;
                        }
                        catch_block = Some(self.parse_block()?);
                    }
                    let finally_block = if self.eat_kw("finally") {
                        Some(self.parse_block()?)
                    } else {
                        None
                    };
                    if catch_block.is_none() && finally_block.is_none(){return Err("SyntaxError: try requires catch or finally".into())}
                    return Ok(JsStmt::Try {
                        try_block,
                        catch_param,
                        catch_block,
                        finally_block,
                    });
                }
                19 => return Err("SyntaxError: export outside the top level of a module".into()),
                _ => unreachable!(),
            }
        }

        let expr = self.parse_expr()?;
        self.consume_semicolon_asi()?;
        Ok(JsStmt::Expr(expr))
    }

    // "using" remains an ordinary identifier outside a declaration.
    // In particular, using[index] is element access, and "using of"
    // at the start of a for head is the ordinary assignment form.
    fn using_head(&self, for_head:bool) -> Option<VarKind> {
        let offset=if self.plain_keyword("using") {0}
        else if self.in_async && !self.no_suspend && self.plain_keyword("await") {
            let next=self.tokens.get(self.pos+1)?;
            if next.had_newline_before || &self.source[next.start as usize..next.end as usize]!="using" {return None;}
            1
        }else{return None;};
        let next=self.tokens.get(self.pos+offset+1)?;
        let JsTok::Ident(name)=&next.tok else{return None;};
        if next.had_newline_before || matches!(name.as_str(),"in"|"instanceof")
            || (for_head && offset==0 && &self.source[next.start as usize..next.end as usize]=="of"
                && self.peek_at(2)!=&JsTok::Eq) {return None;}
        Some(if offset==1 {VarKind::AwaitUsing} else {VarKind::Using})
    }

    fn declaration_kind(&mut self, for_head:bool)->Result<VarKind,String> {
        if let Some(kind)=self.using_head(for_head) {
            self.pos+=if kind==VarKind::AwaitUsing{2}else{1};
            return Ok(kind);
        }
        match self.expect_ident()?.as_str() {
            "var" => Ok(VarKind::Var),
            "let" => Ok(VarKind::Let),
            "const" => Ok(VarKind::Const),
            other=>Err(format!("Unexpected declaration kind '{other}'")),
        }
    }

    fn let_reference(&self) -> bool {
        if self.strict || !self.is_kw("let") {return false;}
        if !self.plain_keyword("let") {return true;}
        match self.peek_at(1) {
            JsTok::LBracket | JsTok::LBrace => false,
            JsTok::Ident(s) => Self::reserved_word(s),
            _ => true,
        }
    }
    pub(super) fn reserved_word(name:&str)->bool {
        matches!(name,"break"|"case"|"catch"|"class"|"const"|"continue"|
            "debugger"|"default"|"delete"|"do"|"else"|"enum"|"export"|"extends"|"false"|
            "finally"|"for"|"function"|"if"|"import"|"in"|"instanceof"|"new"|"null"|
            "return"|"super"|"switch"|"this"|"throw"|"true"|"try"|"typeof"|"var"|
            "void"|"while"|"with")
    }

    fn declarator(&mut self, kind:VarKind)->Result<BindingPattern,String>{
        if kind.resource() && !matches!(self.peek(),JsTok::Ident(n) if n!="let") {
            return Err("SyntaxError: using requires an identifier".into());
        }
        self.parse_binding_pattern()
    }

    fn parse_var_decl_no_semi(&mut self) -> Result<JsStmt, String> {
        let kind=self.declaration_kind(false)?;
        let mut decls = Vec::new();
        loop {
            let pat = self.declarator(kind)?;
            let init = if self.eat(&JsTok::Eq) {
                Some(self.parse_assign_expr()?)
            } else {
                None
            };
            if init.is_none() && (kind==VarKind::Const || kind.resource() || !matches!(pat,BindingPattern::Ident(_))) {
                return Err("SyntaxError: missing initializer in declaration".into())
            }
            decls.push((pat, init));
            if !self.eat(&JsTok::Comma) {
                break;
            }
        }
        Ok(JsStmt::VarDecl { kind, decls })
    }

    fn parse_for_stmt(&mut self, label: Option<String>) -> Result<JsStmt, String> {
        self.bump(); // `for`
        let is_await = self.eat_kw("await");
        if is_await && !self.in_async{return Err("SyntaxError: for await outside async context".into())}
        self.expect(&JsTok::LParen)?;

        if !is_await && self.eat(&JsTok::Semi) {
            let cond = if self.peek() == &JsTok::Semi {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(&JsTok::Semi)?;
            let step = if self.peek() == &JsTok::RParen {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(&JsTok::RParen)?;
            let body = Box::new(self.single_statement(false)?);
            return Ok(JsStmt::For {
                label,
                init: None,
                cond,
                step: step.map(Box::new),
                body,
                ic: LoopIc::new(),
            });
        }

        // Check `for (let/const/var pat of/in iterable)` vs `for (let i = 0; ...)`
        let let_reference=self.let_reference();
        if self.using_head(true).is_some() || (!let_reference &&
            (self.is_kw("var") || self.is_kw("let") || self.is_kw("const"))) {
            self.speculative += 1;
            let saved = self.pos;
            let saved_cover = self.cover_inits;
            let vk = match self.declaration_kind(true) {
                Ok(v) => v,
                Err(error) => {
                    self.speculative -= 1;
                    return Err(error);
                }
            };
            if let Ok(pat) = self.declarator(vk) {
                if self.plain_keyword("of") || self.plain_keyword("in") {
                    self.speculative -= 1;
                    let is_of = self.expect_ident()? == "of";
                    if (is_await || vk.resource()) && !is_of{return Err("SyntaxError: expected of".into())}
                    let iterable = self.with_in(true, |p| {
                        if is_of {
                            p.parse_assign_expr()
                        } else {
                            p.parse_expr()
                        }
                    })?;
                    self.expect(&JsTok::RParen)?;
                    let body = Box::new(self.with_in(true, |p| p.single_statement(false))?);
                    return Ok(JsStmt::ForInOf {
                        label,
                        is_of,
                        is_await,
                        var_kind: Some(vk),
                        pattern: Box::new(pat),
                        iterable,
                        body,
                        ic: LoopIc::new(),
                    });
                }
                // Annex B.3.5: non-strict `for (var BindingIdentifier = Initializer[~In] in Expression)`
                if !self.strict
                    && !is_await
                    && vk == VarKind::Var
                    && let BindingPattern::Ident(ref name) = pat
                    && self.eat(&JsTok::Eq)
                {
                    if let Ok(init) = self.with_in(false, Self::parse_assign_expr) {
                        if self.plain_keyword("in") {
                            self.speculative -= 1;
                            if self.cover_inits != saved_cover {
                                return Err("SyntaxError: invalid object initializer".into());
                            }
                            self.bump();
                            let iterable = self.with_in(true, Self::parse_expr)?;
                            self.expect(&JsTok::RParen)?;
                            let body = Box::new(self.with_in(true, |p| p.single_statement(false))?);
                            // Keep the lowered statement directly as `ForInOf` so
                            // enclosing chained labels preserve iteration-target
                            // semantics (`outer: inner: for (var k = 0 in o) continue outer;`).
                            let init_assign = JsExpr::Assign {
                                op: JsAssignOp::Assign,
                                infer_name: true,
                                target: Box::new(JsExpr::Ident(name.clone())),
                                value: Box::new(init),
                            };
                            return Ok(JsStmt::ForInOf {
                                label,
                                is_of: false,
                                is_await: false,
                                var_kind: Some(VarKind::Var),
                                pattern: Box::new(pat),
                                iterable: JsExpr::Sequence(vec![init_assign, iterable]),
                                body,
                                ic: LoopIc::new(),
                            });
                        }
                    }
                }
            }
            self.speculative -= 1;
            if is_await{return Err("SyntaxError: expected of".into())}
            self.pos = saved;
            self.cover_inits = saved_cover;
            let init_decl = self.with_in(false, Self::parse_var_decl_no_semi)?;
            self.expect(&JsTok::Semi)?;
            let cond = if self.peek() == &JsTok::Semi {
                None
            } else {
                Some(self.with_in(true, Self::parse_expr)?)
            };
            self.expect(&JsTok::Semi)?;
            let step = if self.peek() == &JsTok::RParen {
                None
            } else {
                Some(self.with_in(true, Self::parse_expr)?)
            };
            self.expect(&JsTok::RParen)?;
            let body = Box::new(self.with_in(true, |p| p.single_statement(false))?);
            return Ok(JsStmt::For {
                label,
                init: Some(Box::new(init_decl)),
                cond,
                step: step.map(Box::new),
                body,
                ic: LoopIc::new(),
            });
        }

        // A for-in/of target can be a property reference or a nested
        // destructuring pattern. Parse it once when there is no semicolon.
        let mut level=0usize;
        let mut iteration=false;
        let mut conditional = 0usize;
        let mut no_in = false;
        let mut member = false;
        for item in &self.tokens[self.pos..]{
            match &item.tok {
                JsTok::LBracket|JsTok::LBrace|JsTok::LParen=>level+=1,
                JsTok::RBracket|JsTok::RBrace|JsTok::RParen if level>0=>level-=1,
                JsTok::RParen|JsTok::Eof=>break,
                JsTok::Semi if level==0=>{
                    if no_in { return Err("SyntaxError: unexpected in in loop initializer".into()); }
                    iteration=false;
                    break;
                },
                JsTok::Question if level == 0 => conditional += 1,
                JsTok::Colon if level == 0 => conditional = conditional.saturating_sub(1),
                JsTok::Ident(n) if level==0 && !item.is_escaped() && matches!(n.as_str(),"of"|"in")=>{
                    no_in |= !member && n == "in" && conditional == 0;
                    iteration=true;
                },
                _=>{}
            }
            member = matches!(item.tok, JsTok::Dot | JsTok::QuestionDot);
        }
        if iteration {
            let start=self.pos;
            let cover=self.cover_inits;
            let expr=self.parse_left_hand_side_expr()?;
            let pattern=if !self.strict && matches!(&expr, JsExpr::Call { optional: false, .. }) {
                self.check_target(&expr)?;
                BindingPattern::Target(Box::new(expr.clone()))
            } else {
                self.assignment_pattern(&expr,start)?
            };
            self.cover_inits=cover;
            let is_of=self.plain_keyword("of") && self.eat_kw("of");
            if is_of && !is_await && self.pos==start+2 && matches!(&expr,JsExpr::Ident(n) if n=="async")
                && &self.source[self.tokens[start].start as usize..self.tokens[start].end as usize]=="async"{
                return Err("SyntaxError: async cannot be the left side of for of".into());
            }
            if is_await && !is_of{return Err("SyntaxError: expected of".into())}
            if !is_of && !self.eat_kw("in") {return Err("SyntaxError: expected in or of".into())}
            let iterable=self.with_in(true, |p| if is_of {p.parse_assign_expr()} else{p.parse_expr()})?;
            self.expect(&JsTok::RParen)?;
            let body=Box::new(self.with_in(true, |p| p.single_statement(false))?);
            return Ok(JsStmt::ForInOf{label,is_of,is_await,var_kind:None,pattern:Box::new(pattern),iterable,body,ic:LoopIc::new()});
        }

        if is_await{return Err("SyntaxError: expected of".into())}
        let start=self.pos;
        let init_expr = self.with_in(false, Self::parse_expr)?;
        if matches!(init_expr,JsExpr::Binary(JsBinOp::In,..) | JsExpr::PrivateIn(..)) && self.tokens[start].tok!=JsTok::LParen {
            return Err("SyntaxError: unexpected in in loop initializer".into())
        }
        self.expect(&JsTok::Semi)?;
        let cond = if self.peek() == &JsTok::Semi {
            None
        } else {
            Some(self.with_in(true, Self::parse_expr)?)
        };
        self.expect(&JsTok::Semi)?;
        let step = if self.peek() == &JsTok::RParen {
            None
        } else {
            Some(self.with_in(true, Self::parse_expr)?)
        };
        self.expect(&JsTok::RParen)?;
        let body = Box::new(self.with_in(true, |p| p.single_statement(false))?);
        Ok(JsStmt::For {
            label,
            init: Some(Box::new(JsStmt::Expr(init_expr))),
            cond,
            step: step.map(Box::new),
            body,
            ic: LoopIc::new(),
        })
    }

    fn parse_binding_pattern(&mut self) -> Result<BindingPattern, String> {
        self.nested(Self::parse_binding_pattern_inner)
    }

    fn parse_binding_pattern_inner(&mut self) -> Result<BindingPattern, String> {
        match self.peek() {
            JsTok::LBracket => {
                self.bump();
                let mut elems = Vec::new();
                let mut rest = None;
                while self.peek() != &JsTok::RBracket && self.peek() != &JsTok::Eof {
                    if self.eat(&JsTok::Comma) {
                        elems.push(None);
                        continue;
                    }
                    if self.eat(&JsTok::DotDotDot) {
                        rest = Some(Box::new(self.parse_binding_pattern()?));
                        break;
                    }
                    let pat = self.parse_binding_pattern()?;
                    let def = if self.eat(&JsTok::Eq) {
                        Some(self.with_in(true, Self::parse_assign_expr)?)
                    } else {
                        None
                    };
                    elems.push(Some((pat, def)));
                    if !self.eat(&JsTok::Comma) {
                        break;
                    }
                }
                self.expect(&JsTok::RBracket)?;
                Ok(BindingPattern::Array(elems, rest))
            }
            JsTok::LBrace => {
                self.bump();
                let mut fields = Vec::new();
                let mut rest = None;
                while self.peek() != &JsTok::RBrace && self.peek() != &JsTok::Eof {
                    if self.eat(&JsTok::DotDotDot) {
                        let name = self.expect_ident()?;
                        if self.bad_name(&name) {
                            return Err("SyntaxError: restricted binding name".into());
                        }
                        rest = Some(Box::new(BindingPattern::Ident(name)));
                        break;
                    }
                    let identifier = matches!(self.peek(), JsTok::Ident(_));
                    let key = if self.eat(&JsTok::LBracket) {
                        let ce = self.with_in(true, Self::parse_assign_expr)?;
                        self.expect(&JsTok::RBracket)?;
                        PropKey::Computed(ce)
                    } else {
                        PropKey::Static(self.parse_prop_ident_name()?)
                    };
                    let pat = if self.eat(&JsTok::Colon) {
                        self.parse_binding_pattern()?
                    } else if let PropKey::Static(ref name) = key {
                        // A shorthand BindingProperty requires an IdentifierReference
                        // (string/numeric keys require `: BindingPattern`).
                        if !identifier || self.bad_name(name) {
                            return Err("SyntaxError: restricted binding name".into());
                        }
                        BindingPattern::Ident(name.clone())
                    } else {
                        return Err(String::from("Computed property in destructuring pattern requires ':'"));
                    };
                    let def = if self.eat(&JsTok::Eq) {
                        Some(self.with_in(true, Self::parse_assign_expr)?)
                    } else {
                        None
                    };
                    fields.push((key, pat, def));
                    if !self.eat(&JsTok::Comma) {
                        break;
                    }
                }
                self.expect(&JsTok::RBrace)?;
                Ok(BindingPattern::Object(fields, rest))
            }
            JsTok::Ident(name) if self.bad_name(name) => Err("SyntaxError: restricted binding name".into()),
            _ => Ok(BindingPattern::Ident(self.expect_ident()?)),
        }
    }

    fn parse_params(&mut self) -> Result<Vec<ParamSpec>, String> {
        self.expect(&JsTok::LParen)?;
        let mut params = Vec::new();
        while self.peek() != &JsTok::RParen && self.peek() != &JsTok::Eof {
            let is_rest = self.eat(&JsTok::DotDotDot);
            let pattern = self.parse_binding_pattern()?;
            let default = if !is_rest && self.eat(&JsTok::Eq) {
                Some(self.with_in(true, Self::parse_assign_expr)?)
            } else {
                None
            };
            params.push(ParamSpec {
                pattern,
                default: default.map(Box::new),
                is_rest,
            });
            if is_rest || !self.eat(&JsTok::Comma) {
                break;
            }
        }
        self.expect(&JsTok::RParen)?;
        Ok(params)
    }

    fn parse_function(&mut self, is_async: bool, require_name: bool) -> Result<FunctionAst, String> {
        let start = self.pos.saturating_sub(usize::from(is_async));
        self.expect_ident()?;
        let is_generator = self.eat(&JsTok::Star);
        if self.is_kw("yield") && (self.strict || if require_name { self.in_generator } else { is_generator }) {
            return Err("SyntaxError: invalid function name".into());
        }
        if self.is_kw("await") && (self.module_goal || if require_name { self.in_async } else { is_async }) {
            return Err("SyntaxError: invalid function name".into());
        }
        let name = if let JsTok::Ident(_) = self.peek() {
            Some(self.expect_ident()?)
        } else if require_name {
            return Err(String::from("Function declaration requires a name"));
        } else {
            None
        };
        if name.as_deref().is_some_and(|n| Self::reserved_word(n)) {
            return Err("SyntaxError: reserved word function name".into());
        }
        let prior=std::mem::replace(&mut self.home,Home::None);
        let params = self.parameters(is_async,is_generator,false)?;
        let strict=self.strict||self.use_strict(self.pos+1);
        if strict && name.as_deref().is_some_and(|n| matches!(n, "eval" | "arguments" | "yield")) {
            return Err("SyntaxError: invalid strict function name".into());
        }
        let body = self.function_body(&params,true,is_async,is_generator,false)?;
        self.home=prior;
        let has_declarations = FunctionAst::compute_has_declarations(&body);
        let simple_params = FunctionAst::compute_simple_params(&params);
        let fast_num = crate::fastnum::compile(&params, &body);
        Ok(FunctionAst {
            constructor:None,implicit:false,strict,
            source: self.function_source(start),
            name,
            params,
            body,
            is_arrow: false,
            is_method: false,
            is_async,
            is_generator,
            has_declarations,
            simple_params,
            fast_num,
            simple_hoists: std::sync::OnceLock::new(),
        })
    }

    fn parse_prop_ident_name(&mut self) -> Result<String, String> {
        if matches!(self.peek(), JsTok::Str(_)) {
            self.check_legacy_string()?;
        }
        match self.bump() {
            JsTok::Ident(s)=> Ok(s),
            JsTok::Str(s)=>Ok(s.to_string()),
            JsTok::Number(n) => Ok(crate::vm::format_js_number(n)),
            JsTok::LegacyNumber(n) if !self.strict => Ok(n.to_string()),
            JsTok::BigInt(n) => Ok(n.to_string()),
            other => Err(format!("Invalid property name {other:?}")),
        }
    }

    // --- Expressions ---

    fn parse_expr(&mut self) -> Result<JsExpr, String> {
        let first = self.parse_assign_expr()?;
        if self.peek() != &JsTok::Comma {
            return Ok(first);
        }
        let mut list = vec![first];
        while self.eat(&JsTok::Comma) {
            list.push(self.parse_assign_expr()?);
        }
        Ok(JsExpr::Sequence(list))
    }

    // Avoid reparsing default values in parenthesized assignments as parameters.
    // Without this check a chain of (a=(b=...)) takes exponential time.
    fn arrow_after_params(&self) -> bool {
        let mut depth = 0;
        for (offset, token) in self.tokens[self.pos..].iter().enumerate() {
            match token.tok {
                JsTok::LParen => depth += 1,
                JsTok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return self.peek_at(offset + 1) == &JsTok::Arrow;
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn try_parse_arrow_fn(&mut self, is_async: bool) -> Option<Result<JsExpr, String>> {
        let saved = self.pos;
        let start = saved.saturating_sub(usize::from(is_async));
        // `ident =>` is unambiguous, so this path never needs a token clone
        // or speculative mode for the overwhelmingly common arrow form.
        if matches!(self.peek(), JsTok::Ident(_))
            && self.peek_at(1) == &JsTok::Arrow
        {
            if matches!(self.peek(), JsTok::Ident(n) if self.bad_name(n) || is_async && n == "await") {
                return Some(Err("SyntaxError: restricted arrow parameter".into()));
            }
            let param_name = match self.bump() {
                JsTok::Ident(name) => name,
                _ => unreachable!(),
            };
            if self.had_newline() {
                return Some(Err("SyntaxError: newline before =>".into()));
            }
            self.bump();
            return Some(self.finish_arrow_body(
                start,
                vec![ParamSpec {
                    pattern: BindingPattern::Ident(param_name),
                    default: None,
                    is_rest: false,
                }],
                is_async,
            ));
        }
        if self.peek() == &JsTok::LParen && self.arrow_after_params() {
            let cover = self.cover_inits;
            self.speculative += 1;
            let parsed = self.parameters(is_async || self.in_async, self.in_generator, true);
            let arrow = parsed
                .ok()
                .filter(|_| !self.had_newline() && self.eat(&JsTok::Arrow));
            self.speculative -= 1;
            if let Some(params) = arrow {
                return Some(self.finish_arrow_body(start, params, is_async));
            }
            self.cover_inits = cover;
            self.pos = saved;
        }
        None
    }

    fn finish_arrow_body(
        &mut self,
        start: usize,
        params: Vec<ParamSpec>,
        is_async: bool,
    ) -> Result<JsExpr, String> {
        let strict=self.strict||(self.peek()==&JsTok::LBrace&&self.use_strict(self.pos+1));
        let body = if self.peek() == &JsTok::LBrace {
            self.function_body(&params,false,is_async,false,true)?
        } else {
            let old_async=std::mem::replace(&mut self.in_async,is_async);
            let old_generator=std::mem::replace(&mut self.in_generator,false);
            let old_forbidden=std::mem::replace(&mut self.no_suspend,false);
            let expr=self.validate_params(&params,false).and_then(|()|self.parse_assign_expr());
            self.in_async=old_async;
            self.in_generator=old_generator;
            self.no_suspend=old_forbidden;
            let expr=expr?;
            vec![JsStmt::Return(Some(expr))]
        };
        let has_declarations = FunctionAst::compute_has_declarations(&body);
        let simple_params = FunctionAst::compute_simple_params(&params);
        let fast_num = crate::fastnum::compile(&params, &body);
        Ok(JsExpr::Function(Arc::new(FunctionAst {
            constructor:None,implicit:false,strict,
            source: self.function_source(start),
            name: None,
            params,
            body,
            is_arrow: true,
            is_method: false,
            is_async,
            is_generator: false,
            has_declarations,
            simple_params,
            fast_num,
            simple_hoists: std::sync::OnceLock::new(),
        })))
    }

    fn parse_assign_expr(&mut self) -> Result<JsExpr, String> {
        self.nested(Self::parse_assign_expr_inner)
    }

    fn peek_assign_op(&self) -> Option<JsAssignOp> {
        match self.peek() {
            JsTok::Eq => Some(JsAssignOp::Assign),
            JsTok::PlusEq => Some(JsAssignOp::Add),
            JsTok::MinusEq => Some(JsAssignOp::Sub),
            JsTok::StarEq => Some(JsAssignOp::Mul),
            JsTok::StarStarEq => Some(JsAssignOp::Pow),
            JsTok::SlashEq => Some(JsAssignOp::Div),
            JsTok::PercentEq => Some(JsAssignOp::Rem),
            JsTok::AmpEq => Some(JsAssignOp::BitAnd),
            JsTok::PipeEq => Some(JsAssignOp::BitOr),
            JsTok::CaretEq => Some(JsAssignOp::BitXor),
            JsTok::ShlEq => Some(JsAssignOp::Shl),
            JsTok::ShrEq => Some(JsAssignOp::Shr),
            JsTok::UShrEq => Some(JsAssignOp::UShr),
            JsTok::AmpAmpEq => Some(JsAssignOp::And),
            JsTok::PipePipeEq => Some(JsAssignOp::Or),
            JsTok::QuestionQuestionEq => Some(JsAssignOp::Nullish),
            _ => None,
        }
    }

    fn parse_assign_expr_inner(&mut self) -> Result<JsExpr, String> {
        // Unified iterative loop for right-recursive `AssignmentExpression` chains:
        // - chained ternaries `a ? b : c ? d : e ? f : ...`
        // - chained assignments `a = b = c = ...` and destructuring assignments
        // - chained `yield` expressions
        // Zero recursion growth even for 10,000+ chained branches.
        enum AssignFrame {
            Yield(bool),
            Ternary {
                cond: JsExpr,
                then_expr: JsExpr,
            },
            Assign {
                op: JsAssignOp,
                infer_name: bool,
                target: JsExpr,
            },
            Destructure {
                pattern: BindingPattern,
            },
        }

        let mut frames: Vec<AssignFrame> = Vec::new();
        let mut rhs_cover = None;
        let mut acc = loop {
            // ES6 generator `yield expr` / `yield* expr`
            if self.in_generator && self.is_kw("yield") {
                if self.no_suspend {
                    return Err("SyntaxError: yield in parameter".into());
                }
                let next_same_line = !self
                    .tokens
                    .get(self.pos + 1)
                    .map(|t| t.had_newline_before)
                    .unwrap_or(true);
                let can_yield_arg = match self.peek_at(1) {
                    JsTok::Ident(k) => self.escaped_at(1) || !matches!(k.as_str(), "in" | "instanceof"),
                    JsTok::Star
                    | JsTok::Number(_)
                    | JsTok::LegacyNumber(_)
                    | JsTok::BigInt(_)
                    | JsTok::Str(_)
                    | JsTok::Regex(_)
                    | JsTok::Template(_)
                    | JsTok::LParen
                    | JsTok::LBracket
                    | JsTok::LBrace
                    | JsTok::Bang
                    | JsTok::Tilde
                    | JsTok::Plus
                    | JsTok::Minus
                    | JsTok::PlusPlus
                    | JsTok::MinusMinus => true,
                    _ => false,
                };
                if next_same_line && can_yield_arg {
                    self.bump();
                    let delegate = self.eat(&JsTok::Star);
                    frames.push(AssignFrame::Yield(delegate));
                    continue;
                }
                if !next_same_line
                    || matches!(
                        self.peek_at(1),
                        JsTok::Semi
                            | JsTok::RBrace
                            | JsTok::RParen
                            | JsTok::RBracket
                            | JsTok::Colon
                            | JsTok::Comma
                            | JsTok::Eof
                    )
                {
                    self.bump();
                    break JsExpr::Yield(Box::new(JsExpr::Undefined), false);
                }
            }
            // Check `async (...) => ...` or `async x => ...`
            if self.plain_keyword("async")
                && !self
                    .tokens
                    .get(self.pos + 1)
                    .map(|t| t.had_newline_before)
                    .unwrap_or(true)
            {
                self.speculative += 1;
                let saved = self.pos;
                self.bump();
                if let Some(res) = self.try_parse_arrow_fn(true) {
                    self.speculative -= 1;
                    break res?;
                }
                self.speculative -= 1;
                self.pos = saved;
            }
            if let Some(res) = self.try_parse_arrow_fn(false) {
                break res?;
            }

            let start = self.pos;
            let cover = self.cover_inits;
            let lhs = self.parse_binary_expr(1)?;

            if self.eat(&JsTok::Question) {
                let then_expr = self.with_in(true, Self::parse_assign_expr)?;
                self.expect(&JsTok::Colon)?;
                frames.push(AssignFrame::Ternary {
                    cond: lhs,
                    then_expr,
                });
                continue;
            }

            if let Some(aop) = self.peek_assign_op() {
                if aop == JsAssignOp::Assign && matches!(lhs, JsExpr::Array(_) | JsExpr::Object(_))
                {
                    let pat = self.assignment_pattern(&lhs, start)?;
                    self.cover_inits = cover;
                    rhs_cover.get_or_insert(cover);
                    self.bump();
                    frames.push(AssignFrame::Destructure { pattern: pat });
                    continue;
                }
                if matches!(aop, JsAssignOp::And | JsAssignOp::Or | JsAssignOp::Nullish)
                    && matches!(lhs, JsExpr::Call { .. })
                {
                    return Err("SyntaxError: invalid logical assignment target".into());
                }
                self.check_target(&lhs)?;
                self.bump();
                rhs_cover.get_or_insert(self.cover_inits);
                frames.push(AssignFrame::Assign {
                    op: aop,
                    infer_name: self.tokens[start].tok != JsTok::LParen,
                    target: lhs,
                });
                continue;
            }

            break lhs;
        };

        // An assignment nested inside a pattern can supply a default, but
        // its RHS is still an expression. Do not let an enclosing pattern
        // legalize a malformed object literal in that initializer.
        if rhs_cover.is_some_and(|before| before != self.cover_inits) {
            return Err("SyntaxError: invalid object initializer".into());
        }
        while let Some(frame) = frames.pop() {
            acc = match frame {
                AssignFrame::Yield(delegate) => JsExpr::Yield(Box::new(acc), delegate),
                AssignFrame::Ternary { cond, then_expr } => {
                    JsExpr::Ternary(Box::new(cond), Box::new(then_expr), Box::new(acc))
                }
                AssignFrame::Assign {
                    op,
                    infer_name,
                    target,
                } => JsExpr::Assign {
                    op,
                    infer_name,
                    target: Box::new(target),
                    value: Box::new(acc),
                },
                AssignFrame::Destructure { pattern } => JsExpr::DestructureAssign {
                    pattern: Box::new(pattern),
                    value: Box::new(acc),
                },
            };
        }
        Ok(acc)
    }

    fn current_bin_op(&self) -> Option<(JsBinOp, u8, bool)> {
        // Returns `(op, precedence, right_associative)`
        match self.peek() {
            JsTok::QuestionQuestion => Some((JsBinOp::Nullish, 1, false)),
            JsTok::PipePipe => Some((JsBinOp::Or, 2, false)),
            JsTok::AmpAmp => Some((JsBinOp::And, 3, false)),
            JsTok::Pipe => Some((JsBinOp::BitOr, 4, false)),
            JsTok::Caret => Some((JsBinOp::BitXor, 5, false)),
            JsTok::Amp => Some((JsBinOp::BitAnd, 6, false)),
            JsTok::EqEq => Some((JsBinOp::Eq, 7, false)),
            JsTok::BangEq => Some((JsBinOp::Ne, 7, false)),
            JsTok::EqEqEq => Some((JsBinOp::StrictEq, 7, false)),
            JsTok::BangEqEq => Some((JsBinOp::StrictNe, 7, false)),
            JsTok::Lt => Some((JsBinOp::Lt, 8, false)),
            JsTok::Le => Some((JsBinOp::Le, 8, false)),
            JsTok::Gt => Some((JsBinOp::Gt, 8, false)),
            JsTok::Ge => Some((JsBinOp::Ge, 8, false)),
            JsTok::Ident(s) if !self.no_in && !self.current_escaped() && s == "in" => Some((JsBinOp::In, 8, false)),
            JsTok::Ident(s) if !self.current_escaped() && s == "instanceof" => Some((JsBinOp::Instanceof, 8, false)),
            JsTok::Shl => Some((JsBinOp::Shl, 9, false)),
            JsTok::Shr => Some((JsBinOp::Shr, 9, false)),
            JsTok::UShr => Some((JsBinOp::UShr, 9, false)),
            JsTok::Plus => Some((JsBinOp::Add, 10, false)),
            JsTok::Minus => Some((JsBinOp::Sub, 10, false)),
            JsTok::Star => Some((JsBinOp::Mul, 11, false)),
            JsTok::Slash => Some((JsBinOp::Div, 11, false)),
            JsTok::Percent => Some((JsBinOp::Rem, 11, false)),
            JsTok::StarStar => Some((JsBinOp::Pow, 12, true)),
            _ => None,
        }
    }

    fn parse_binary_expr(&mut self, min_prec: u8) -> Result<JsExpr, String> {
        Ok(self.parse_binary_expr_meta(min_prec)?.0)
    }

    fn parse_binary_expr_meta(&mut self, min_prec: u8) -> Result<(JsExpr, bool), String> {
        let mut nullish_chain = None;
        let (mut lhs, mut lhs_unary) = if matches!(self.peek(), JsTok::Private(_)) {
            (self.private_in(min_prec)?, false)
        } else {
            self.parse_unary_expr()?
        };
        self.resplit_regex_as_div()?;
        while let Some((op, prec, right_assoc)) = self.current_bin_op() {
            if prec < min_prec {
                break;
            }
            if right_assoc && lhs_unary {
                return Err(
                    "SyntaxError: unparenthesized unary expression on the left of **".into(),
                );
            }
            if matches!(op, JsBinOp::Nullish | JsBinOp::And | JsBinOp::Or) {
                let nullish = op == JsBinOp::Nullish;
                if nullish_chain.is_some_and(|prev| prev != nullish) {
                    return Err("SyntaxError: mixing ?? with && or || requires parentheses".into());
                }
                nullish_chain = Some(nullish);
            }
            self.bump();
            if right_assoc {
                // Iteratively parse right-associative chains (e.g. `a ** b ** c ...`)
                // with zero recursion growth.
                let mut operands = vec![lhs];
                let (rhs, mut rhs_unary) = self.parse_binary_expr_meta(prec + 1)?;
                operands.push(rhs);
                while let Some((_, next_prec, next_right)) = self.current_bin_op() {
                    if !next_right || next_prec != prec {
                        break;
                    }
                    if rhs_unary {
                        return Err(
                            "SyntaxError: unparenthesized unary expression on the left of **"
                                .into(),
                        );
                    }
                    self.bump();
                    let (next, next_unary) = self.parse_binary_expr_meta(prec + 1)?;
                    operands.push(next);
                    rhs_unary = next_unary;
                }
                let mut acc = operands.pop().unwrap();
                while let Some(left) = operands.pop() {
                    acc = JsExpr::Binary(op, Box::new(left), Box::new(acc));
                }
                lhs = acc;
                lhs_unary = false;
            } else {
                // The RHS of ?? is a BitwiseORExpression. Keep subsequent
                // && / || in this loop so only parentheses reset the check.
                let rhs = self.parse_binary_expr(if op == JsBinOp::Nullish { 4 } else { prec + 1 })?;
                lhs = JsExpr::Binary(op, Box::new(lhs), Box::new(rhs));
                lhs_unary = false;
            }
        }
        Ok((lhs, lhs_unary))
    }

    fn parse_unary_expr(&mut self) -> Result<(JsExpr, bool), String> {
        enum Prefix {
            Unary(JsUnaryOp),
            Update(f64),
            Delete,
            Await,
        }
        let mut prefixes: Vec<Prefix> = Vec::new();
        loop {
            match self.peek() {
                JsTok::Plus => {
                    self.bump();
                    prefixes.push(Prefix::Unary(JsUnaryOp::Plus));
                }
                JsTok::Minus => {
                    self.bump();
                    prefixes.push(Prefix::Unary(JsUnaryOp::Minus));
                }
                JsTok::Bang => {
                    self.bump();
                    prefixes.push(Prefix::Unary(JsUnaryOp::Not));
                }
                JsTok::Tilde => {
                    self.bump();
                    prefixes.push(Prefix::Unary(JsUnaryOp::BitNot));
                }
                JsTok::PlusPlus => {
                    self.bump();
                    prefixes.push(Prefix::Update(1.0));
                }
                JsTok::MinusMinus => {
                    self.bump();
                    prefixes.push(Prefix::Update(-1.0));
                }
                JsTok::Ident(kw) if !self.current_escaped() => match kw.as_str() {
                    "typeof" => {
                        self.bump();
                        prefixes.push(Prefix::Unary(JsUnaryOp::Typeof));
                    }
                    "void" => {
                        self.bump();
                        prefixes.push(Prefix::Unary(JsUnaryOp::Void));
                    }
                    "delete" => {
                        self.bump();
                        prefixes.push(Prefix::Delete);
                    }
                    "await" if self.in_async && !self.plain_keyword("await") => {
                        return Err("SyntaxError: escaped await".into());
                    }
                    "await" if self.in_async && self.no_suspend => {
                        return Err("SyntaxError: await in parameter".into());
                    }
                    "await" if self.in_async => {
                        self.bump();
                        prefixes.push(Prefix::Await);
                    }
                    _ => break,
                },
                _ => break,
            }
        }
        let unary_base = matches!(
            prefixes.first(),
            Some(Prefix::Unary(_) | Prefix::Delete | Prefix::Await)
        );
        let mut expr = self.parse_postfix_expr()?;
        while let Some(p) = prefixes.pop() {
            expr = match p {
                Prefix::Unary(op) => JsExpr::Unary(op, Box::new(expr)),
                Prefix::Update(delta) => {
                    self.check_target(&expr)?;
                    JsExpr::Update {
                        target: Box::new(expr),
                        delta,
                        prefix: true,
                    }
                }
                Prefix::Delete => self.delete_expression(expr)?,
                Prefix::Await => JsExpr::Await(Box::new(expr)),
            };
        }
        Ok((expr, unary_base))
    }

    fn parse_postfix_expr(&mut self) -> Result<JsExpr, String> {
        let expr = self.parse_left_hand_side_expr()?;
        if !self.had_newline() {
            if self.eat(&JsTok::PlusPlus) {
                self.check_target(&expr)?;
                return Ok(JsExpr::Update {
                    target: Box::new(expr),
                    delta: 1.0,
                    prefix: false,
                });
            }
            if self.eat(&JsTok::MinusMinus) {
                self.check_target(&expr)?;
                return Ok(JsExpr::Update {
                    target: Box::new(expr),
                    delta: -1.0,
                    prefix: false,
                });
            }
        }
        Ok(expr)
    }

    fn parse_left_hand_side_expr(&mut self) -> Result<JsExpr, String> {
        let base_cover = self.cover_inits;
        let mut expr = if self.eat_kw("new") {
            if self.eat(&JsTok::Dot) {
                if !self.allow_target || !self.eat_kw("target"){
                    return Err("SyntaxError: invalid new.target".into())
                }
                JsExpr::NewTarget
            } else {
                let callee = self.parse_member_only_expr()?;
                let args = if self.peek() == &JsTok::LParen {
                    self.parse_call_args()?
                } else {
                    Vec::new()
                };
                JsExpr::New {
                    callee: Box::new(callee),
                    args,
                }
            }
        } else {
            self.parse_primary_expr()?
        };

        let mut optional_chain = false;
        loop {
            match self.peek() {
                JsTok::Dot => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    self.bump();
                    let prop = self.member_name(&expr)?;
                    expr = JsExpr::Member {
                        object: Box::new(expr),
                        prop,
                        optional: false,
                        ic: MemberIc::new(),
                    };
                }
                JsTok::QuestionDot => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    optional_chain = true;
                    self.bump();
                    if self.peek() == &JsTok::LBracket {
                        self.bump();
                        let idx = self.with_in(true, Self::parse_expr)?;
                        self.expect(&JsTok::RBracket)?;
                        expr = JsExpr::Index {
                            object: Box::new(expr),
                            index: Box::new(idx),
                            optional: true,
                        };
                    } else if self.peek() == &JsTok::LParen {
                        let args = self.parse_call_args()?;
                        expr = JsExpr::Call {
                            callee: Box::new(expr),
                            args,
                            optional: true,
                        };
                    } else {
                        let prop = self.member_name(&expr)?;
                        expr = JsExpr::Member {
                            object: Box::new(expr),
                            prop,
                            optional: true,
                            ic: MemberIc::new(),
                        };
                    }
                }
                JsTok::LBracket => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    self.bump();
                    let idx = self.with_in(true, Self::parse_expr)?;
                    self.expect(&JsTok::RBracket)?;
                    expr = JsExpr::Index {
                        object: Box::new(expr),
                        index: Box::new(idx),
                        optional: false,
                    };
                }
                JsTok::LParen => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    let args = self.parse_call_args()?;
                    expr = JsExpr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: false,
                    };
                }
                JsTok::Template(_) => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    if optional_chain {
                        return Err("SyntaxError: tagged template in an optional chain".into());
                    }
                    if let JsTok::Template(tpl) = self.bump() {
                        let TemplateTok {
                            parts,
                            raw_parts,
                            expr_sources,
                        } = *tpl;
                        let mut exprs = Vec::with_capacity(expr_sources.len());
                        for src in expr_sources {
                            exprs.push(self.interpolation(&src)?);
                        }
                        expr = JsExpr::TaggedTemplate {
                            tag: Box::new(expr),
                            parts: Arc::new(TemplateParts {
                                cooked: parts,
                                raw: raw_parts,
                            }),
                            exprs: exprs.into_boxed_slice(),
                        };
                    }
                }
                _ => break,
            }
        }

        Ok(if optional_chain { JsExpr::OptionalChain(Box::new(expr)) } else { expr })
    }

    fn parse_member_only_expr(&mut self) -> Result<JsExpr, String> {
        self.nested(Self::parse_member_only_expr_inner)
    }

    fn parse_member_only_expr_inner(&mut self) -> Result<JsExpr, String> {
        if self.is_kw("import") && !self.is_kw_at(2, "meta") {
            return Err("SyntaxError: import() is not a constructor".into())
        }
        let base_cover = self.cover_inits;
        let mut expr = if self.eat_kw("new") {
            if self.eat(&JsTok::Dot) {
                if !self.allow_target || !self.eat_kw("target"){
                    return Err("SyntaxError: invalid new.target".into())
                }
                JsExpr::NewTarget
            } else {
                let callee = self.parse_member_only_expr()?;
                let args = if self.peek() == &JsTok::LParen {
                    self.parse_call_args()?
                } else {
                    Vec::new()
                };
                JsExpr::New {
                    callee: Box::new(callee),
                    args,
                }
            }
        } else {
            self.parse_primary_expr()?
        };

        loop {
            match self.peek() {
                JsTok::Dot => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    self.bump();
                    let prop = self.member_name(&expr)?;
                    expr = JsExpr::Member {
                        object: Box::new(expr),
                        prop,
                        optional: false,
                        ic: MemberIc::new(),
                    };
                }
                JsTok::LBracket => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    self.bump();
                    let idx = self.with_in(true, Self::parse_expr)?;
                    self.expect(&JsTok::RBracket)?;
                    expr = JsExpr::Index {
                        object: Box::new(expr),
                        index: Box::new(idx),
                        optional: false,
                    };
                }
                JsTok::Template(_) => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    if let JsTok::Template(tpl) = self.bump() {
                        let TemplateTok {
                            parts,
                            raw_parts,
                            expr_sources,
                        } = *tpl;
                        let mut exprs = Vec::with_capacity(expr_sources.len());
                        for src in expr_sources {
                            exprs.push(self.interpolation(&src)?);
                        }
                        expr = JsExpr::TaggedTemplate {
                            tag: Box::new(expr),
                            parts: Arc::new(TemplateParts {
                                cooked: parts,
                                raw: raw_parts,
                            }),
                            exprs: exprs.into_boxed_slice(),
                        };
                    }
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<Vec<ArrayElem>, String> {
        self.expect(&JsTok::LParen)?;
        let mut args = Vec::new();
        while self.peek() != &JsTok::RParen && self.peek() != &JsTok::Eof {
            if self.eat(&JsTok::DotDotDot) {
                args.push(ArrayElem::Spread(self.with_in(true, Self::parse_assign_expr)?));
            } else {
                args.push(ArrayElem::Single(self.with_in(true, Self::parse_assign_expr)?));
            }
            if !self.eat(&JsTok::Comma) {
                break;
            }
        }
        self.expect(&JsTok::RParen)?;
        Ok(args)
    }

    #[inline(never)]
    fn parse_array_literal(&mut self) -> Result<JsExpr, String> {
        self.bump();
        let mut elems = Vec::new();
        while self.peek() != &JsTok::RBracket && self.peek() != &JsTok::Eof {
            if self.eat(&JsTok::Comma) {
                elems.push(ArrayElem::Hole);
                continue;
            }
            if self.eat(&JsTok::DotDotDot) {
                elems.push(ArrayElem::Spread(self.with_in(true, Self::parse_assign_expr)?));
            } else {
                elems.push(ArrayElem::Single(self.with_in(true, Self::parse_assign_expr)?));
            }
            if !self.eat(&JsTok::Comma) {
                break;
            }
        }
        self.expect(&JsTok::RBracket)?;
        Ok(JsExpr::Array(elems))
    }

    #[inline(never)]
    fn parse_template_primary(&mut self) -> Result<JsExpr, String> {
        let JsTok::Template(tpl) = self.bump() else {
            unreachable!()
        };
        let TemplateTok {
            parts,
            expr_sources,
            ..
        } = *tpl;
        let mut exprs = Vec::with_capacity(expr_sources.len());
        for src in expr_sources {
            exprs.push(self.interpolation(&src)?);
        }
        let parts = parts
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or("SyntaxError: invalid escape in an untagged template")?;
        Ok(JsExpr::Template {
            parts: parts.into_boxed_slice(),
            exprs: exprs.into_boxed_slice(),
        })
    }

    fn parse_primary_expr(&mut self) -> Result<JsExpr, String> {
        self.bump_node()?;
        match self.peek() {
            JsTok::LegacyNumber(_) if self.strict => {
                Err("SyntaxError: Legacy numeric literal in strict mode".into())
            }
            JsTok::BigInt(_) => {
                let JsTok::BigInt(n) = self.bump() else {
                    unreachable!()
                };
                Ok(JsExpr::BigInt(n))
            }
            JsTok::Number(n) | JsTok::LegacyNumber(n) => {
                let n = *n;
                self.bump();
                Ok(JsExpr::Number(n))
            }
            JsTok::Str(_) => {
                self.check_legacy_string()?;
                let JsTok::Str(s) = self.bump() else {
                    unreachable!()
                };
                Ok(JsExpr::Str(s))
            }
            JsTok::Regex(_) => {
                let JsTok::Regex(rx) = self.bump() else {
                    unreachable!()
                };
                let (pattern, flags) = *rx;
                let parsed = crate::regexp::Pattern::new(pattern, flags)?;
                Ok(JsExpr::Regex(parsed))
            }
            JsTok::Template(_) => self.parse_template_primary(),
            JsTok::LParen => {
                self.bump();
                let cover = self.cover_inits;
                let e = self.with_in(true, Self::parse_expr)?;
                self.expect(&JsTok::RParen)?;
                if self.cover_inits != cover {
                    return Err("SyntaxError: invalid object initializer".into());
                }
                // Keep parenthesization visible on object/array literals and
                // assignments so nested destructuring refinement rejects
                // `({ a: ({ b }) } = ...)` and `[(a = 5)] = ...` while still
                // allowing simple targets like `[(a) = 5] = ...`.
                Ok(match e {
                    JsExpr::Object(_)
                    | JsExpr::Array(_)
                    | JsExpr::Assign { .. }
                    | JsExpr::DestructureAssign { .. } => JsExpr::Sequence(vec![e]),
                    other => other,
                })
            }
            JsTok::LBracket => self.parse_array_literal(),
            JsTok::LBrace => self.parse_object_literal(),
            JsTok::Ident(_) if self.current_escaped() => {
                let JsTok::Ident(id) = self.bump() else {
                    unreachable!()
                };
                if Self::reserved_word(&id)
                    || (self.bad_name(&id) && !matches!(id.as_str(), "eval" | "arguments"))
                    || (id == "arguments" && self.home == Home::Initializer)
                {
                    return Err("SyntaxError: invalid escaped identifier".into());
                }
                Ok(JsExpr::Ident(id))
            }
            JsTok::Ident(id) => {
                match id.as_str() {
                "true" => {
                    self.bump();
                    Ok(JsExpr::Bool(true))
                }
                "false" => {
                    self.bump();
                    Ok(JsExpr::Bool(false))
                }
                "null" => {
                    self.bump();
                    Ok(JsExpr::Null)
                }
                "import" => self.import_expression(),
                "yield" if self.strict || self.in_generator => {
                    Err("SyntaxError: unexpected yield".into())
                }
                "await" if self.module_goal => Err("SyntaxError: unexpected await".into()),
                "this" => {
                    self.bump();
                    Ok(JsExpr::This)
                }
                "super" => {
                    self.bump();
                    match self.peek() {
                        JsTok::Dot | JsTok::LBracket if self.home != Home::None => {
                            Ok(JsExpr::Super)
                        }
                        JsTok::LParen if self.home == Home::Derived => Ok(JsExpr::Super),
                        _ => Err("SyntaxError: invalid super reference".into()),
                    }
                }
                "arguments" if self.home == Home::Initializer => {
                    Err("SyntaxError: arguments in a field or static block".into())
                }
                "function" => {
                    let f = self.parse_function(false, false)?;
                    Ok(JsExpr::Function(Arc::new(f)))
                }
                "async"
                    if self.plain_keyword("async")
                        && self.is_kw_at(1, "function")
                        && !self.tokens[self.pos + 1].had_newline_before =>
                {
                    self.bump();
                    let f = self.parse_function(true, false)?;
                    Ok(JsExpr::Function(Arc::new(f)))
                }
                "class" => {
                    let (_, cls) = self.parse_class(false)?;
                    Ok(cls)
                }
                _ if Self::reserved_word(id)
                    || (self.bad_name(id) && !matches!(id.as_str(), "eval" | "arguments")) =>
                {
                    Err("SyntaxError: invalid identifier reference".into())
                }
                _ => {
                    let JsTok::Ident(id) = self.bump() else {
                        unreachable!()
                    };
                    Ok(JsExpr::Ident(id))
                }
                }
            },
            other => Err(format!("Unexpected token {other:?} in JS primary expression")),
        }
    }

    #[inline(never)]
    fn parse_object_literal(&mut self) -> Result<JsExpr, String> {
        self.expect(&JsTok::LBrace)?;
        let mut props = Vec::new();

        while self.peek() != &JsTok::RBrace && self.peek() != &JsTok::Eof {
            if self.eat(&JsTok::DotDotDot) {
                props.push(PropDef::Spread(self.with_in(true, Self::parse_assign_expr)?));
                if !self.eat(&JsTok::Comma) {
                    break;
                }
                continue;
            }

            let start = self.pos;
            // A modifier can also be a method name or an identifier in
            // a shorthand property, including a destructuring default.
            let modifier = |p: &Self, name: &str| {
                p.plain_keyword(name)
                    && !matches!(
                        p.peek_at(1),
                        JsTok::Colon | JsTok::LParen | JsTok::Comma | JsTok::RBrace | JsTok::Eq
                    )
            };
            let is_async = if modifier(self, "async")
                && !self.tokens[self.pos + 1].had_newline_before
            {
                self.bump();
                true
            } else {
                false
            };

            let kind = if modifier(self, "get") {
                self.bump();
                MethodKind::Getter
            } else if modifier(self, "set") {
                self.bump();
                MethodKind::Setter
            } else {
                MethodKind::Method
            };

            let is_generator = self.eat(&JsTok::Star);
            if (is_async || is_generator) && kind != MethodKind::Method {
                return Err("SyntaxError: invalid accessor modifier".into());
            }
            // A shorthand property needs an IdentifierReference. Numeric
            // and quoted names are valid only as keys of explicit fields
            // or methods, even if their string values resemble identifiers.
            let identifier = matches!(self.peek(), JsTok::Ident(_));
            let key = if self.eat(&JsTok::LBracket) {
                let before = self.cover_inits;
                let ce = self.with_in(true, Self::parse_assign_expr)?;
                self.expect(&JsTok::RBracket)?;
                if self.cover_inits != before {
                    return Err("SyntaxError: invalid object initializer".into());
                }
                PropKey::Computed(ce)
            } else {
                PropKey::Static(self.parse_prop_ident_name()?)
            };

            if self.peek() == &JsTok::LParen {
                let prior=std::mem::replace(&mut self.home,Home::Method);
                let params = self.parameters(is_async,is_generator,false)?;
                Self::accessor_params(kind,&params)?;
                let strict=self.strict||self.use_strict(self.pos+1);
                let body = self.function_body(&params,false,is_async,is_generator,false)?;
                self.home=prior;
                let has_declarations = FunctionAst::compute_has_declarations(&body);
                let simple_params = FunctionAst::compute_simple_params(&params);
                let fast_num = crate::fastnum::compile(&params, &body);
                let fn_expr = JsExpr::Function(Arc::new(FunctionAst {
                    constructor:None,implicit:false,strict,
                    source: self.function_source(start),
                    name: match &key {
                        PropKey::Static(name) => Some(name.clone()),
                        _ => None,
                    },
                    params,
                    body,
                    is_arrow: false,
                    is_method: true,
                    is_async,
                    is_generator,
                    has_declarations,
                    simple_params,
                    fast_num,
                    simple_hoists: std::sync::OnceLock::new(),
                }));
                props.push(PropDef::KeyVal {
                    key,
                    val: fn_expr,
                    kind,
                });
            } else if is_async || is_generator || kind != MethodKind::Method {
                return Err("SyntaxError: expected a method parameter list".into());
            } else if self.eat(&JsTok::Colon) {
                let val = self.with_in(true, Self::parse_assign_expr)?;
                if matches!(&key, PropKey::Static(s) if s == "__proto__") {
                    if props.iter().any(|p| matches!(p, PropDef::Prototype(_))) {
                        // Assignment patterns may read __proto__ repeatedly.
                        // As for shorthand defaults, defer this early error
                        // until we know whether the object is a pattern.
                        self.cover_inits += 1;
                    }
                    props.push(PropDef::Prototype(val));
                } else {
                    props.push(PropDef::KeyVal {
                        key,
                        val,
                        kind: MethodKind::Method,
                    });
                }
            } else if let PropKey::Static(shorthand) = key {
                if !identifier
                    || (self.bad_name(&shorthand)
                        && !matches!(shorthand.as_str(), "arguments" | "eval"))
                {
                    return Err("SyntaxError: invalid shorthand identifier".into());
                }
                if self.home==Home::Initializer && shorthand=="arguments"{return Err("SyntaxError: arguments in class initializer".into())}
                let ident=JsExpr::Ident(shorthand.clone());
                let val=if self.eat(&JsTok::Eq){
                    self.cover_inits+=1;
                    let before = self.cover_inits;
                    let init = self.with_in(true, Self::parse_assign_expr)?;
                    if self.cover_inits != before {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    JsExpr::Assign{op:JsAssignOp::Assign,infer_name:true,target:Box::new(ident),value:Box::new(init)}
                }else{ident};
                props.push(PropDef::KeyVal {
                    key: PropKey::Static(shorthand),
                    val,
                    kind: MethodKind::Method,
                });
            } else {
                return Err(String::from("Expected ':' or '(' after computed object property"));
            }

            if !self.eat(&JsTok::Comma) {
                break;
            }
        }

        self.expect(&JsTok::RBrace)?;
        Ok(JsExpr::Object(props))
    }
}
