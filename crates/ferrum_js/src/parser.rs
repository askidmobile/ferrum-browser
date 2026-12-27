//! Recursive-descent + Pratt ES6+ JavaScript Parser with Automatic Semicolon Insertion (ASI),
//! destructuring, arrow functions, classes, template literals, and `async`/`await`.

pub(crate) mod modules;
mod targets;
mod declarations;
mod classes;
pub use classes::EvalContext;
pub(crate) use classes::Home;
use crate::ast::*;
use crate::lexer::{
    Checkpoint, Keyword, LexTok, LexToken, TemplateTok, TokenStream, TOK_NEWLINE, lex_expr_slice,
};
use std::sync::Arc;

/// Maximum genuine nesting depth (blocks, parens, nested functions/arrays/objects),
/// aligned with V8 while chained constructs (`if/else if`, ternaries, binary/logical/
/// member/assign/unary chains) are parsed iteratively with O(1) recursion depth.
pub const MAX_NESTING_DEPTH: usize = 1024;

/// Approximate memory budget (in bytes) permitted for a single script/module AST
/// when the embedder does not provide a tab memory limit (standalone tools,
/// examples and the 512 MiB conformance worker Job Object).
///
/// The budget is a soft memory cap for one parse, in estimated AST heap bytes,
/// so pathological multi-million-node inputs fail with `RangeError` before the
/// process or the worker cap is exhausted. Real-world bundles have a lower AST
/// density (~12.5 MiB AST per MiB of source: YouTube's 8.8 MB bundle produces
/// ~110 MiB of AST), while the synthetic dense corpus reaches ~24 MiB per MiB.
/// A browser tab scales this default with its own memory limit through
/// [`ast_budget_for_memory_limit`].
pub const MAX_AST_BYTES: usize = 256 * 1024 * 1024;

/// Largest AST budget any single parse may receive, even on a host with a very
/// large tab memory limit. Parsing temporarily keeps the source, AST and (with
/// the processed-resource cache) a cold clone of the AST alive; the hard cap
/// keeps one hostile script from claiming an arbitrary share of the tab.
pub const MAX_AST_BUDGET_CAP: usize = 1024 * 1024 * 1024;

/// Derives the per-script AST budget from the renderer/tab memory limit.
///
/// The budget is never below [`MAX_AST_BYTES`] (256 MiB) and never above
/// [`MAX_AST_BUDGET_CAP`] (1 GiB). Between them the budget is one quarter of
/// the tab limit:
///
/// - A parse holds the source text, the AST itself and parser temporaries at
///   the same time; the processed-resource cache (T-017) can additionally hold
///   a cold clone of the AST while a fresh copy is handed to a runtime, so the
///   peak is transiently about two AST copies plus the source.
/// - A quarter of the tab limit leaves the rest for the JS heap, DOM, layout,
///   images and the other live scripts of the document.
///
/// The adaptive tab limits from `src/tab.rs` (`2/3/4/6/8 GiB` for different
/// host RAM sizes) map to 512 MiB, 768 MiB, 1 GiB (capped) at 4 GiB and above.
/// At 4 GiB a real bundle of ~40 MiB (~12.5x density gives ~500 MiB AST)
/// still parses.
pub fn ast_budget_for_memory_limit(memory_limit_bytes: u64) -> usize {
    let quarter = memory_limit_bytes / 4;
    let clamped = quarter.clamp(MAX_AST_BYTES as u64, MAX_AST_BUDGET_CAP as u64);
    usize::try_from(clamped).unwrap_or(MAX_AST_BYTES)
}

/// Normalizes a lexer/parser error string for JavaScript exception construction
/// and console reporting: preserves explicit `RangeError:` and `SyntaxError:`
/// prefixes instead of double-wrapping them (e.g. `SyntaxError: RangeError:`),
/// and prefixes bare parser diagnostics with `SyntaxError: `.
pub(crate) fn format_compile_error(err: &str) -> std::borrow::Cow<'_, str> {
    if err.starts_with("SyntaxError: ") || err.starts_with("RangeError: ") {
        std::borrow::Cow::Borrowed(err)
    } else if let Some(rest) = err.strip_prefix("SyntaxError:") {
        std::borrow::Cow::Owned(format!("SyntaxError: {}", rest.trim_start()))
    } else if let Some(rest) = err.strip_prefix("RangeError:") {
        std::borrow::Cow::Owned(format!("RangeError: {}", rest.trim_start()))
    } else {
        std::borrow::Cow::Owned(format!("SyntaxError: {err}"))
    }
}

/// A thread-safe (`Send + Sync + 'static`), pre-parsed classic JavaScript program
/// produced on a background worker thread via [`pre_parse_script`] and evaluated
/// via [`crate::JsRuntime::eval_pre_parsed`].
///
/// The AST is stored cold. [`PreParsedScript::clone`] performs a deep
/// [`PreParsedScript::cold_clone`] so every runtime gets fresh runtime-side AST
/// caches (inline caches, numeric-loop templates, quick bytecode sites) and a
/// fresh `ScriptOrigin` instead of sharing caches with the first runtime.
#[derive(Debug)]
pub struct PreParsedScript {
    /// Deep-cloned on `Clone` so every runtime gets fresh runtime-side AST
    /// caches (inline caches, numeric-loop templates, quick bytecode sites).
    pub(crate) stmts: Vec<JsStmt>,
    pub(crate) origin: Arc<ScriptOrigin>,
    /// Parser-charged AST memory estimate, used for cache accounting.
    pub(crate) ast_bytes: usize,
}

impl Clone for PreParsedScript {
    fn clone(&self) -> Self {
        self.cold_clone()
    }
}

impl PreParsedScript {
    pub fn stmts(&self) -> &[JsStmt] {
        &self.stmts
    }

    /// Source text plus parser-accounted AST footprint in bytes.
    pub fn ast_bytes(&self) -> usize {
        self.ast_bytes
    }

    /// Runtime-independent copy: deep-clones every statement/function and
    /// resets all per-site runtime caches plus `ScriptOrigin` profile/lazy
    /// tables. Used when handing a cached parse result to a new runtime.
    pub fn cold_clone(&self) -> Self {
        let mut ctx = crate::ast::ColdCloneCtx::new();
        let stmts = ctx.cold_stmts(&self.stmts);
        let origin = ctx.origin(&self.origin);
        PreParsedScript {
            stmts,
            origin,
            ast_bytes: self.ast_bytes,
        }
    }

    /// AST budget this script was pre-parsed with, inherited by nested
    /// parses (`eval`, `new Function`, modules) after evaluation.
    pub fn ast_budget(&self) -> usize {
        self.origin.ast_budget()
    }

    /// Re-binds the AST budget inherited by nested parses. A cached AST may
    /// have been parsed under another tab's memory limit; the document that
    /// receives it enforces its own.
    pub fn set_ast_budget(&mut self, budget: usize) {
        self.origin.set_ast_budget(budget);
    }
}

const _: () = {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    let _ = assert_send_sync::<PreParsedScript>;
};

/// Lexes and parses a JavaScript classic script on any thread (e.g. a background
/// worker pool) without touching a `JsRuntime`.
pub fn pre_parse_script(source: &str) -> Result<PreParsedScript, String> {
    pre_parse_script_with_url(source, None)
}

/// Lexes and parses a JavaScript classic script on any thread while attaching
/// its resolved `source_url` for `Error.prototype.stack` attribution.
pub fn pre_parse_script_with_url(
    source: &str,
    source_url: Option<&str>,
) -> Result<PreParsedScript, String> {
    pre_parse_script_with_budget(source, source_url, MAX_AST_BYTES)
}

/// Lexes and parses a JavaScript classic script on any thread with an explicit
/// AST budget (see [`ast_budget_for_memory_limit`]). The budget is recorded on
/// the script origin so nested parses executed from the parsed program inherit
/// the same limit.
pub fn pre_parse_script_with_budget(
    source: &str,
    source_url: Option<&str>,
    max_ast_bytes: usize,
) -> Result<PreParsedScript, String> {
    let (stmts, origin, ast_bytes) =
        parse_script_with_origin_and_size(source, source_url, max_ast_bytes)?;
    Ok(PreParsedScript {
        stmts,
        origin,
        ast_bytes: ast_bytes.saturating_add(source.len()),
    })
}

pub fn parse_script(source: &str) -> Result<Vec<JsStmt>, String> {
    parse_eval(source, false, EvalContext::default())
}

pub(crate) fn parse_script_with_budget(
    source: &str,
    source_url: Option<&str>,
    max_ast_bytes: usize,
) -> Result<(Vec<JsStmt>, Arc<ScriptOrigin>), String> {
    parse_eval_full(
        source,
        false,
        EvalContext::default(),
        max_ast_bytes,
        source_url,
    )
    .map(|(stmts, origin, _)| (stmts, origin))
}

pub(crate) fn parse_script_with_origin_and_size(
    source: &str,
    source_url: Option<&str>,
    max_ast_bytes: usize,
) -> Result<(Vec<JsStmt>, Arc<ScriptOrigin>, usize), String> {
    parse_eval_with_origin_size(
        source,
        false,
        EvalContext::default(),
        source_url,
        max_ast_bytes,
    )
}

pub(crate) fn parse_eval(
    source: &str,
    inherited_strict: bool,
    context: EvalContext,
) -> Result<Vec<JsStmt>, String> {
    parse_eval_with_budget(source, inherited_strict, context, MAX_AST_BYTES)
}

pub(crate) fn parse_eval_with_origin_budget(
    source: &str,
    inherited_strict: bool,
    context: EvalContext,
    source_url: Option<&str>,
    max_ast_bytes: usize,
) -> Result<(Vec<JsStmt>, Arc<ScriptOrigin>), String> {
    parse_eval_with_origin_size(
        source,
        inherited_strict,
        context,
        source_url,
        max_ast_bytes,
    )
    .map(|(stmts, origin, _)| (stmts, origin))
}

pub(crate) fn parse_eval_with_origin_size(
    source: &str,
    inherited_strict: bool,
    context: EvalContext,
    source_url: Option<&str>,
    max_ast_bytes: usize,
) -> Result<(Vec<JsStmt>, Arc<ScriptOrigin>, usize), String> {
    parse_eval_full(source, inherited_strict, context, max_ast_bytes, source_url)
}

/// Parses a classic script (or eval) with an explicit AST budget. Kept `pub`
/// for embedders and tests that need to exercise a concrete budget without a tab.
pub fn parse_eval_with_budget(
    source: &str,
    inherited_strict: bool,
    context: EvalContext,
    max_ast_bytes: usize,
) -> Result<Vec<JsStmt>, String> {
    parse_eval_full(source, inherited_strict, context, max_ast_bytes, None).map(|(s, _, _)| s)
}

fn parse_eval_full(
    source: &str,
    inherited_strict: bool,
    context: EvalContext,
    max_ast_bytes: usize,
    source_url: Option<&str>,
) -> Result<(Vec<JsStmt>, Arc<ScriptOrigin>, usize), String> {
    let mut p = Parser {
        origin: None,
        source_url: source_url.map(str::to_owned),
        pos_override: None,
        source,
        stream: TokenStream::new(source, false, false)?,
        depth: 0,
        strict: false,
        module_goal: false,
        in_async: false,
        in_generator: false,
        no_suspend: false,
        cover_inits: 0,
        allow_target: context.allow_target,
        home: context.home,
        private_refs: Vec::new(),
        allow_return: false,
        ast_bytes: 0,
        max_ast_bytes,
        no_in: false,
    };
    p.strict = inherited_strict || p.use_strict(0);
    let result = p.parse_stmt_list(&LexTok::Eof).and_then(|mut s| {
        if !context.private.is_empty() {
            p.private_refs.retain(|n| !context.private.contains(n));
        }
        p.finish_cover()?;
        if s.iter()
            .any(|st| matches!(st, JsStmt::VarDecl { kind, .. } if kind.resource()))
        {
            return Err("SyntaxError: using at script top level".into());
        }
        p.validate_scope(&s, &[], false)?;
        if p.strict {
            s.insert(0, JsStmt::Strict);
        }
        Ok(s)
    });
    let stmts = p.finish_stream(result)?;
    let origin = p.script_origin();
    origin.set_ast_budget(max_ast_bytes);
    Ok((stmts, origin, p.ast_bytes))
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
    source: &str,
    close: usize,
    is_async: bool,
    is_generator: bool,
    origin_url: Option<&str>,
    max_ast_bytes: usize,
) -> Result<FunctionAst, String> {
    let mut p = Parser::expression(source, max_ast_bytes)?;
    p.source_url = Some(origin_url.unwrap_or("<anonymous>").to_owned());
    let origin = p.script_origin();
    origin.set_ast_budget(max_ast_bytes);
    // are parsed under the goal corresponding to this constructor.
    let skip = 2 + usize::from(is_async) + usize::from(is_generator);
    for _ in 0..skip {
        p.bump();
    }
    let result = (|| {
        let params = p.parameters(is_async, is_generator, false)?;
        if p.stream.prev_start() as usize != close {
            return Err("Invalid dynamic function parameters".into());
        }
        let strict = p.use_strict(1);
        let body = p.function_body(&params, true, is_async, is_generator, false)?;
        if p.peek() != &LexTok::Eof || p.stream.prev_end() as usize != source.len() {
            return Err("Invalid dynamic function body".into());
        }
        p.finish_cover()?;
        let has_declarations = FunctionAst::compute_has_declarations(&body);
        let simple_params = FunctionAst::compute_simple_params(&params);
        let fast_num = crate::fastnum::compile(&params, &body);
        Ok(FunctionAst {
            constructor: None,
            implicit: false,
            strict,
            source: p.function_source(0, 0),
            name: None,
            params,
            body,
            is_arrow: false,
            is_method: false,
            is_async,
            is_generator,
            has_declarations,
            simple_params,
            fast_num,
            quick: Default::default(),
            hoist_plan: std::sync::OnceLock::new(),
            coroutine_code: std::sync::OnceLock::new(),
            v2: std::sync::OnceLock::new(),
            numeric_fn: Default::default(),
        })
    })();
    p.finish_stream_unannotated(result)
}

pub fn parse_single_expr(source: &str) -> Result<JsExpr, String> {
    let mut p = Parser::expression(source, MAX_AST_BYTES)?;
    let result = (|| {
        let expr = p.parse_expr()?;
        p.expect(&LexTok::Eof)?;
        p.finish_cover()?;
        Ok(expr)
    })();
    p.finish_stream_unannotated(result)
}

struct Parser<'src> {
    origin: Option<Arc<ScriptOrigin>>,
    source_url: Option<String>,
    pos_override: Option<u32>,
    source: &'src str,
    stream: TokenStream<'src>,
    depth: usize,
    strict: bool,
    module_goal: bool,
    in_async: bool,
    in_generator: bool,
    no_suspend: bool,
    cover_inits: usize,
    allow_target: bool,
    home: Home,
    private_refs: Vec<String>,
    allow_return: bool,
    ast_bytes: usize,
    max_ast_bytes: usize,
    no_in: bool,
}

impl<'src> Parser<'src> {
    fn expression(source: &'src str, max_ast_bytes: usize) -> Result<Self, String> {
        Ok(Parser {
            origin: None,
            source_url: None,
            pos_override: None,
            source,
            stream: TokenStream::new(source, false, true)?,
            depth: 0,
            strict: false,
            module_goal: false,
            in_async: false,
            in_generator: false,
            no_suspend: false,
            cover_inits: 0,
            allow_target: false,
            home: Home::None,
            private_refs: Vec::new(),
            allow_return: false,
            ast_bytes: 0,
            max_ast_bytes,
            no_in: false,
        })
    }

    pub(super) fn script_origin(&mut self) -> Arc<ScriptOrigin> {
        if let Some(o) = &self.origin {
            return Arc::clone(o);
        }
        let o = ScriptOrigin::new(Arc::from(self.source), self.source_url.as_deref());
        self.origin = Some(Arc::clone(&o));
        o
    }

    #[inline]
    pub(super) fn node_pos(&self, raw: u32) -> u32 {
        self.pos_override.unwrap_or(raw)
    }

    #[inline]
    pub(super) fn charge_ast(&mut self, bytes: usize) -> Result<(), String> {
        self.ast_bytes = self.ast_bytes.saturating_add(bytes);
        if self.ast_bytes > self.max_ast_bytes {
            return Err(String::from("RangeError: JavaScript AST memory limit exceeded"));
        }
        Ok(())
    }

    /// Fallibly pushes onto an AST `Vec`, charging the exact incremental backing
    /// capacity growth against `self.max_ast_bytes` BEFORE calling `try_reserve`
    /// so hostile multi-million-element declarations/arrays/objects hit a clean
    /// `RangeError` well below the worker memory ceiling.
    #[inline]
    pub(super) fn push_ast<T>(&mut self, out: &mut Vec<T>, item: T) -> Result<(), String> {
        if out.len() == out.capacity() {
            let old_cap = out.capacity();
            let elem_size = std::mem::size_of::<T>();
            let next_cap = if old_cap == 0 {
                if elem_size <= 1 {
                    8
                } else if elem_size <= 1024 {
                    4
                } else {
                    1
                }
            } else {
                old_cap.saturating_mul(2)
            };
            self.charge_ast(next_cap.saturating_sub(old_cap).saturating_mul(elem_size))?;
            out.try_reserve(1)
                .map_err(|_| String::from("RangeError: JavaScript AST memory limit exceeded"))?;
        }
        out.push(item);
        Ok(())
    }

    /// Binds a lexer-recorded `sourceURL` comment pragma to this program's origin.
    fn bind_source_url_pragma(&mut self) {
        let Some(url) = self.stream.source_url_pragma() else {
            return;
        };
        if self.origin.as_ref().is_some_and(|o| o.url_parent.is_some()) {
            return;
        }
        self.script_origin().set_pragma_url(url);
    }

    fn finish_stream<T>(&mut self, res: Result<T, String>) -> Result<T, String> {
        let lex_err = self.stream.take_error();
        match res {
            Ok(val) => {
                if let Some((_, err)) = lex_err {
                    return Err(err);
                }
                self.bind_source_url_pragma();
                Ok(val)
            }
            Err(err) => {
                if let Some((err_pos, le)) = lex_err
                    && (le.starts_with("RangeError:")
                        || self.stream.logical_pos() >= err_pos
                        || self.stream.at_eof())
                {
                    return Err(le);
                }
                Err(self.annotate(self.source, err))
            }
        }
    }

    fn finish_stream_unannotated<T>(&mut self, res: Result<T, String>) -> Result<T, String> {
        let lex_err = self.stream.take_error();
        match res {
            Ok(val) => {
                if let Some((_, err)) = lex_err {
                    return Err(err);
                }
                self.bind_source_url_pragma();
                Ok(val)
            }
            Err(err) => {
                if let Some((err_pos, le)) = lex_err
                    && (le.starts_with("RangeError:")
                        || self.stream.logical_pos() >= err_pos
                        || self.stream.at_eof())
                {
                    return Err(le);
                }
                Err(err)
            }
        }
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
        if !matches!(self.peek(), LexTok::Regex(_)) {
            return Ok(());
        }
        let tok = self.stream.current();
        let start = tok.start as usize;
        let end = tok.end as usize;
        let nl_flag = tok.flags & TOK_NEWLINE;
        let slice = &self.source[start..end];
        let (op_tok, op_len) = if slice.starts_with("/=") {
            (LexTok::SlashEq, 2usize)
        } else {
            (LexTok::Slash, 1usize)
        };
        let first = LexToken {
            tok: op_tok,
            start: start as u32,
            end: (start + op_len) as u32,
            flags: nl_flag,
        };
        let rest_offset = (start + op_len) as u32;
        let mut rest = lex_expr_slice(&self.source[start + op_len..end])?;
        for item in &mut rest {
            item.start += rest_offset;
            item.end += rest_offset;
        }
        self.stream.replace_current_regex(first, rest)
    }

    fn function_source(&mut self, from: u32, params_start: u32) -> Option<FunctionSource> {
        let to = self.stream.prev_end();
        if to < from {
            return None;
        }
        let span = self.source.get(from as usize..to as usize)?;
        // Nested arrows can capture arguments. Escaped identifiers,
        // templates and direct eval must not lose access to it either.
        let may_eval = span.contains("eval") || span.contains("\\u");
        let needs_arguments = span.contains("arguments") || may_eval;
        let needs_target = span.contains("target") || may_eval;
        let origin = self.script_origin();
        Some(FunctionSource {
            origin,
            params_start,
            start: from,
            end: to,
            needs_arguments,
            needs_target,
            may_eval,
        })
    }

    fn annotate(&self, source: &str, err: String) -> String {
        let offset = if self.stream.at_eof() {
            source.len()
        } else {
            (self.stream.current().start as usize).min(source.len())
        };
        let prefix = &source[..offset];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let column = crate::value::JsString::utf16_len_str(prefix.rsplit('\n').next().unwrap_or("")) + 1;
        format!("{err} at {line}:{column}")
    }

    #[inline]
    fn current_start(&self) -> u32 {
        self.stream.current().start
    }

    #[inline]
    fn peek(&self) -> &LexTok {
        self.stream.peek()
    }

    #[inline]
    fn peek_at(&self, offset: usize) -> &LexTok {
        self.stream.peek_at(offset)
    }

    #[inline]
    fn had_newline(&self) -> bool {
        self.stream.current().had_newline()
    }

    #[inline]
    fn had_newline_at(&self, offset: usize) -> bool {
        self.stream.get_at(offset).had_newline()
    }

    #[inline]
    pub(super) fn current_escaped(&self) -> bool {
        self.stream.current().is_escaped()
    }

    #[inline]
    pub(super) fn escaped_at(&self, offset: usize) -> bool {
        self.stream.get_at(offset).is_escaped()
    }

    #[inline]
    fn current_ident_str(&self) -> Option<&str> {
        self.stream.current().ident_str(self.source)
    }

    #[inline]
    fn ident_str_at(&self, offset: usize) -> Option<&str> {
        self.stream.get_at(offset).ident_str(self.source)
    }

    #[inline]
    pub(super) fn is_kw_at(&self, offset: usize, kw: Keyword) -> bool {
        *self.peek_at(offset) == LexTok::Kw(kw)
    }

    #[inline]
    pub(super) fn check_legacy_string(&self) -> Result<(), String> {
        if self.strict && self.stream.current().has_legacy_escape() {
            return Err("SyntaxError: legacy escape sequence in string literal in strict mode".into());
        }
        Ok(())
    }

    #[inline]
    fn bump(&mut self) -> LexToken {
        self.stream.bump()
    }

    #[inline]
    fn eat(&mut self, expected: &LexTok) -> bool {
        if self.peek() == expected {
            self.bump();
            true
        } else {
            false
        }
    }

    #[inline]
    fn eat_kw(&mut self, kw: Keyword) -> bool {
        if self.is_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    #[inline]
    fn is_kw(&self, kw: Keyword) -> bool {
        *self.peek() == LexTok::Kw(kw)
    }

    fn expect(&mut self, expected: &LexTok) -> Result<(), String> {
        let got = self.bump();
        if &got.tok == expected {
            Ok(())
        } else {
            Err(format!("JS syntax error: expected {expected:?}, got {:?}", got.tok))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        let tok = self.bump();
        if let Some(res) = tok.into_ident_string(self.source) {
            let s = res?;
            self.charge_ast(s.len() + 24)?;
            Ok(s)
        } else {
            Err("JS syntax error: expected identifier".into())
        }
    }

    fn consume_semicolon_asi(&mut self) -> Result<(), String> {
        if self.eat(&LexTok::Semi) {
            return Ok(());
        }
        if self.had_newline() || matches!(self.peek(), LexTok::RBrace | LexTok::Eof) {
            return Ok(());
        }
        Err(format!(
            "JS syntax error: expected ';' or newline before {:?}",
            self.peek()
        ))
    }

    fn parse_stmt_list(&mut self, end_tok: &LexTok) -> Result<Vec<JsStmt>, String> {
        let mut stmts = Vec::new();
        while self.peek() != end_tok && self.peek() != &LexTok::Eof {
            let stmt = self.parse_stmt(None)?;
            self.push_ast(&mut stmts, stmt)?;
        }
        Ok(stmts)
    }

    fn parse_block(&mut self) -> Result<Vec<JsStmt>, String> {
        self.expect(&LexTok::LBrace)?;
        let stmts = self.with_in(true, |p| p.parse_stmt_list(&LexTok::RBrace))?;
        self.expect(&LexTok::RBrace)?;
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
        if self.is_kw(Keyword::Let) && !self.strict && self.peek_at(1)!=&LexTok::LBracket {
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
            JsStmt::FuncDecl(_) | JsStmt::ClassDecl(_)
              | JsStmt::VarDecl {kind:VarKind::Let|VarKind::Const|VarKind::Using|VarKind::AwaitUsing,..} =>
                Err("SyntaxError: declaration requires a block".into()),
            _=>Ok(stmt),
        }
    }

    fn parse_stmt_inner(&mut self, pending_label: Option<String>) -> Result<JsStmt, String> {
        self.charge_ast(std::mem::size_of::<JsStmt>())?;
        if self.stream.peek_error_is_range() {
            if let Some((_, e)) = self.stream.take_error() {
                return Err(e);
            }
        }
        if self.eat(&LexTok::Semi) {
            return Ok(JsStmt::Empty);
        }
        if self.peek() == &LexTok::LBrace {
            let blk = JsStmt::Block(self.parse_block()?);
            return Ok(match pending_label {
                Some(lbl) => JsStmt::Labeled(lbl, Box::new(blk)),
                None => blk,
            });
        }

        // Labeled statement `label: stmt` (supports labeled blocks `e: { ... break e; }`, loops, nested labels)
        if self.peek_at(1) == &LexTok::Colon
            && self.current_ident_str().is_some_and(|n| !matches!(n, "case" | "default"))
        {
            let lbl = self.expect_ident()?;
            if Self::reserved_word(&lbl)
                || (self.bad_name(&lbl) && !matches!(lbl.as_str(), "eval" | "arguments"))
            {
                return Err("SyntaxError: invalid label name".into());
            }
            self.bump();
            let is_loop = matches!(
                self.peek(),
                LexTok::Kw(Keyword::While | Keyword::Do | Keyword::For)
            );
            let inner = if self.is_kw(Keyword::Let) && !self.strict && self.peek_at(1)!=&LexTok::LBracket {
                JsStmt::Labeled(lbl,Box::new(self.single_statement(false)?))
            } else if is_loop && pending_label.is_none() {
                self.parse_stmt(Some(lbl))?
            } else {
                let s = self.parse_stmt(if is_loop { Some(lbl.clone()) } else { None })?;
                if matches!(s,JsStmt::VarDecl{kind:VarKind::Let|VarKind::Const|VarKind::Using|VarKind::AwaitUsing,..}|JsStmt::ClassDecl(_)) ||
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
                JsStmt::While(_) | JsStmt::DoWhile(_) | JsStmt::For(_) | JsStmt::ForInOf(_),
                _,
            ) => stmt,
            (_, Some(lbl)) => JsStmt::Labeled(lbl, Box::new(stmt)),
            (_, None) => stmt,
        })
    }

    fn parse_stmt_body(&mut self, pending_label: Option<String>) -> Result<JsStmt, String> {
        let kw = match self.peek() {
            LexTok::Kw(k) => Some(*k),
            _ => None,
        };
        let kw_kind = match kw {
            Some(Keyword::With) => 0u8,
            Some(Keyword::Debugger) => 1,
            Some(Keyword::Let) if self.let_reference() => 2,
            Some(Keyword::Let) if self.let_before_block() => 3,
            Some(Keyword::Using | Keyword::Await) if self.using_head(false).is_some() => 4,
            Some(Keyword::Var | Keyword::Let | Keyword::Const) => 5,
            Some(Keyword::Function) => 6,
            Some(Keyword::Async)
                if self.is_kw_at(1, Keyword::Function) && !self.had_newline_at(1) =>
            {
                7
            }
            Some(Keyword::Class) => 8,
            None if self.peek() == &LexTok::At => 8,
            Some(Keyword::If) => 9,
            Some(Keyword::While) => 10,
            Some(Keyword::Do) => 11,
            Some(Keyword::For) => 12,
            Some(Keyword::Switch) => 13,
            Some(Keyword::Return) => 14,
            Some(Keyword::Break) => 15,
            Some(Keyword::Continue) => 16,
            Some(Keyword::Throw) => 17,
            Some(Keyword::Try) => 18,
            Some(Keyword::Export) => 19,
            _ => 20,
        };
        if kw_kind != 20 {
            match kw_kind {
                0 => {
                    if self.strict{return Err("SyntaxError: with is forbidden in strict mode".into());}
                    self.bump();
                    self.expect(&LexTok::LParen)?;
                    let expr=self.parse_expr()?;
                    self.expect(&LexTok::RParen)?;
                    let body = self.single_statement(false)?;
                    self.charge_ast(std::mem::size_of::<(JsExpr, JsStmt)>())?;
                    return Ok(JsStmt::With(Box::new((expr, body))));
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
                    let pos = self.node_pos(self.current_start());
                    self.bump();
                    return Ok(JsStmt::Expr(JsExpr::Ident(IdentExpr::new("let", pos))));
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
                    self.charge_ast(std::mem::size_of::<ClassDeclStmt>())?;
                    return Ok(JsStmt::ClassDecl(Box::new(ClassDeclStmt {
                        name: opt_name.unwrap_or_default(),
                        expr: cls_expr,
                    })));
                }
                9 => {
                    // Iterative parsing for arbitrarily long `if (...) ... else if (...) ... else ...`
                    // chains (zero recursion growth even for 10,000+ chained branches).
                    self.bump();
                    self.expect(&LexTok::LParen)?;
                    let first_cond = self.parse_expr()?;
                    self.expect(&LexTok::RParen)?;
                    let first_then = self.single_statement(true)?;
                    if !self.eat_kw(Keyword::Else) {
                        self.charge_ast(std::mem::size_of::<IfStmt>())?;
                        return Ok(JsStmt::If(Box::new(IfStmt {
                            cond: first_cond,
                            then_branch: first_then,
                            else_branch: None,
                        })));
                    }
                    if !self.is_kw(Keyword::If) {
                        let else_branch = Some(self.single_statement(true)?);
                        self.charge_ast(std::mem::size_of::<IfStmt>())?;
                        return Ok(JsStmt::If(Box::new(IfStmt {
                            cond: first_cond,
                            then_branch: first_then,
                            else_branch,
                        })));
                    }
                    let mut chain = vec![(first_cond, first_then)];
                    let mut final_else = None;
                    loop {
                        self.bump(); // consume `if`
                        self.expect(&LexTok::LParen)?;
                        let cond = self.parse_expr()?;
                        self.expect(&LexTok::RParen)?;
                        let then_branch = self.single_statement(true)?;
                        self.push_ast(&mut chain, (cond, then_branch))?;
                        if self.eat_kw(Keyword::Else) {
                            if self.is_kw(Keyword::If) {
                                continue;
                            }
                            final_else = Some(self.single_statement(true)?);
                        }
                        break;
                    }
                    let mut acc = final_else;
                    while let Some((cond, then_branch)) = chain.pop() {
                        self.charge_ast(std::mem::size_of::<IfStmt>())?;
                        acc = Some(JsStmt::If(Box::new(IfStmt {
                            cond,
                            then_branch,
                            else_branch: acc,
                        })));
                    }
                    return Ok(acc.unwrap());
                }
                10 => {
                    self.bump();
                    self.expect(&LexTok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&LexTok::RParen)?;
                    let body = self.single_statement(false)?;
                    self.charge_ast(std::mem::size_of::<WhileStmt>())?;
                    return Ok(JsStmt::While(Box::new(WhileStmt {
                        label: pending_label,
                        cond,
                        body,
                        hot: LoopHot::new(),
                    })));
                }
                11 => {
                    self.bump();
                    let body = self.single_statement(false)?;
                    if !self.eat_kw(Keyword::While) {
                        return Err(String::from("Expected 'while' after 'do' body"));
                    }
                    self.expect(&LexTok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&LexTok::RParen)?;
                    let _ = self.eat(&LexTok::Semi);
                    self.charge_ast(std::mem::size_of::<DoWhileStmt>())?;
                    return Ok(JsStmt::DoWhile(Box::new(DoWhileStmt {
                        label: pending_label,
                        body,
                        cond,
                    })));
                }
                12 => {
                    return self.parse_for_stmt(pending_label);
                }
                13 => {
                    self.bump();
                    self.expect(&LexTok::LParen)?;
                    let discriminant = self.parse_expr()?;
                    self.expect(&LexTok::RParen)?;
                    self.expect(&LexTok::LBrace)?;
                    let mut cases = Vec::new();
                    while self.peek() != &LexTok::RBrace && self.peek() != &LexTok::Eof {
                        let test = if self.eat_kw(Keyword::Case) {
                            let e = self.parse_expr()?;
                            self.expect(&LexTok::Colon)?;
                            Some(e)
                        } else if self.eat_kw(Keyword::Default) {
                            self.expect(&LexTok::Colon)?;
                            None
                        } else {
                            return Err(format!("Expected 'case' or 'default' in switch, got {:?}", self.peek()));
                        };
                        let mut body = Vec::new();
                        while self.peek() != &LexTok::RBrace
                            && self.peek() != &LexTok::Eof
                            && !self.is_kw(Keyword::Case)
                            && !self.is_kw(Keyword::Default)
                        {
                            let stmt=self.parse_stmt(None)?;
                            if matches!(stmt,JsStmt::VarDecl{kind,..} if kind.resource()) {
                                return Err("SyntaxError: using requires a block in a switch clause".into());
                            }
                            self.push_ast(&mut body, stmt)?;
                        }
                        self.push_ast(&mut cases, (test, body))?;
                    }
                    self.expect(&LexTok::RBrace)?;
                    self.charge_ast(std::mem::size_of::<SwitchStmt>())?;
                    return Ok(JsStmt::Switch(Box::new(SwitchStmt {
                        discriminant,
                        cases,
                    })));
                }
                14 => {
                    if !self.allow_return {
                        return Err("SyntaxError: return outside function".into());
                    }
                    self.bump();
                    if self.eat(&LexTok::Semi)
                        || self.had_newline()
                        || matches!(self.peek(), LexTok::RBrace | LexTok::Eof)
                    {
                        return Ok(JsStmt::Return(None));
                    }
                    let expr = self.parse_expr()?;
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Return(Some(expr)));
                }
                15 => {
                    self.bump();
                    let lbl = if !self.had_newline() && self.stream.current().is_ident_like() {
                        let s = self.expect_ident()?;
                        if Self::reserved_word(&s)
                            || (self.bad_name(&s) && !matches!(s.as_str(), "eval" | "arguments"))
                        {
                            return Err("SyntaxError: invalid label name".into());
                        }
                        Some(s)
                    } else {
                        None
                    };
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Break(lbl));
                }
                16 => {
                    self.bump();
                    let lbl = if !self.had_newline() && self.stream.current().is_ident_like() {
                        let s = self.expect_ident()?;
                        if Self::reserved_word(&s)
                            || (self.bad_name(&s) && !matches!(s.as_str(), "eval" | "arguments"))
                        {
                            return Err("SyntaxError: invalid label name".into());
                        }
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
                    if self.eat_kw(Keyword::Catch) {
                        if self.eat(&LexTok::LParen) {
                            catch_param = Some(Box::new(self.parse_binding_pattern()?));
                            self.expect(&LexTok::RParen)?;
                        }
                        catch_block = Some(self.parse_block()?);
                    }
                    let finally_block = if self.eat_kw(Keyword::Finally) {
                        Some(self.parse_block()?)
                    } else {
                        None
                    };
                    if catch_block.is_none() && finally_block.is_none(){return Err("SyntaxError: try requires catch or finally".into())}
                    self.charge_ast(std::mem::size_of::<TryStmt>())?;
                    return Ok(JsStmt::Try(Box::new(TryStmt {
                        try_block,
                        catch_param,
                        catch_block,
                        finally_block,
                    })));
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
    fn using_head(&self, for_head: bool) -> Option<VarKind> {
        let offset = if self.plain_keyword(Keyword::Using) {
            0
        } else if self.in_async && !self.no_suspend && self.plain_keyword(Keyword::Await) {
            let next = self.stream.get_at(1);
            if next.had_newline() || next.tok != LexTok::Kw(Keyword::Using) {
                return None;
            }
            1
        } else {
            return None;
        };
        let next = self.stream.get_at(offset + 1);
        let name = next.ident_str(self.source)?;
        if next.had_newline()
            || matches!(name, "in" | "instanceof")
            || (for_head
                && offset == 0
                && next.tok == LexTok::Kw(Keyword::Of)
                && self.peek_at(2) != &LexTok::Eq)
        {
            return None;
        }
        Some(if offset == 1 {
            VarKind::AwaitUsing
        } else {
            VarKind::Using
        })
    }

    fn declaration_kind(&mut self, for_head: bool) -> Result<VarKind, String> {
        if let Some(kind) = self.using_head(for_head) {
            self.bump();
            if kind == VarKind::AwaitUsing {
                self.bump();
            }
            return Ok(kind);
        }
        match self.expect_ident()?.as_str() {
            "var" => Ok(VarKind::Var),
            "let" => Ok(VarKind::Let),
            "const" => Ok(VarKind::Const),
            other => Err(format!("Unexpected declaration kind '{other}'")),
        }
    }

    fn let_reference(&self) -> bool {
        if self.strict || !self.is_kw(Keyword::Let) {
            return false;
        }
        match self.peek_at(1) {
            LexTok::LBracket | LexTok::LBrace => false,
            LexTok::Kw(k) => k.is_reserved(),
            LexTok::Ident => false,
            LexTok::EscapedIdent(s) => Self::reserved_word(s),
            _ => true,
        }
    }
    pub(super) fn reserved_word(name:&str)->bool {
        Keyword::from_str(name).is_some_and(Keyword::is_reserved)
    }

    fn declarator(&mut self, kind: VarKind) -> Result<BindingPattern, String> {
        if kind.resource() && self.current_ident_str().is_none_or(|n| n == "let") {
            return Err("SyntaxError: using requires an identifier".into());
        }
        self.parse_binding_pattern()
    }

    fn parse_var_decl_no_semi(&mut self) -> Result<JsStmt, String> {
        let kind=self.declaration_kind(false)?;
        let mut decls = Vec::new();
        loop {
            let pat = self.declarator(kind)?;
            let init = if self.eat(&LexTok::Eq) {
                Some(self.parse_assign_expr()?)
            } else {
                None
            };
            if init.is_none() && (kind==VarKind::Const || kind.resource() || !matches!(pat,BindingPattern::Ident(_))) {
                return Err("SyntaxError: missing initializer in declaration".into())
            }
            self.push_ast(&mut decls, (pat, init))?;
            if !self.eat(&LexTok::Comma) {
                break;
            }
        }
        Ok(JsStmt::VarDecl { kind, decls })
    }

    fn parse_for_stmt(&mut self, label: Option<String>) -> Result<JsStmt, String> {
        self.bump(); // `for`
        let is_await = self.eat_kw(Keyword::Await);
        if is_await && !self.in_async{return Err("SyntaxError: for await outside async context".into())}
        self.expect(&LexTok::LParen)?;

        if !is_await && self.eat(&LexTok::Semi) {
            let cond = if self.peek() == &LexTok::Semi {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(&LexTok::Semi)?;
            let step = if self.peek() == &LexTok::RParen {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(&LexTok::RParen)?;
            let body = self.single_statement(false)?;
            self.charge_ast(std::mem::size_of::<ForStmt>())?;
            return Ok(JsStmt::For(Box::new(ForStmt {
                label,
                init: None,
                cond,
                step,
                body,
                ic: LoopIc::new(),
            })));
        }

        // Check `for (let/const/var pat of/in iterable)` vs `for (let i = 0; ...)`
        let let_reference = self.let_reference();
        if self.using_head(true).is_some()
            || (!let_reference
                && (self.is_kw(Keyword::Var)
                    || self.is_kw(Keyword::Let)
                    || self.is_kw(Keyword::Const)))
        {
            let cp = self.stream.save();
            let saved_cover = self.cover_inits;
            let vk = match self.declaration_kind(true) {
                Ok(v) => v,
                Err(error) => {
                    self.stream.commit();
                    return Err(error);
                }
            };
            if let Ok(pat) = self.declarator(vk) {
                if self.plain_keyword(Keyword::Of) || self.plain_keyword(Keyword::In) {
                    self.stream.commit();
                    let is_of = self.eat_kw(Keyword::Of);
                    if !is_of {
                        self.bump();
                    }
                    if (is_await || vk.resource()) && !is_of{return Err("SyntaxError: expected of".into())}
                    let iterable = self.with_in(true, |p| {
                        if is_of {
                            p.parse_assign_expr()
                        } else {
                            p.parse_expr()
                        }
                    })?;
                    self.expect(&LexTok::RParen)?;
                    let body = self.with_in(true, |p| p.single_statement(false))?;
                    self.charge_ast(std::mem::size_of::<ForInOfStmt>())?;
                    return Ok(JsStmt::ForInOf(Box::new(ForInOfStmt {
                        label,
                        is_of,
                        is_await,
                        var_kind: Some(vk),
                        pattern: pat,
                        iterable,
                        body,
                        ic: LoopIc::new(),
                    })));
                }
                // Annex B.3.5: non-strict `for (var BindingIdentifier = Initializer[~In] in Expression)`
                if !self.strict
                    && !is_await
                    && vk == VarKind::Var
                    && let BindingPattern::Ident(ref name) = pat
                    && self.eat(&LexTok::Eq)
                {
                    if let Ok(init) = self.with_in(false, Self::parse_assign_expr) {
                        if self.plain_keyword(Keyword::In) {
                            self.stream.commit();
                            if self.cover_inits != saved_cover {
                                return Err("SyntaxError: invalid object initializer".into());
                            }
                            self.bump();
                            let iterable = self.with_in(true, Self::parse_expr)?;
                            self.expect(&LexTok::RParen)?;
                            let body = self.with_in(true, |p| p.single_statement(false))?;
                            // Keep the lowered statement directly as `ForInOf` so
                            // enclosing chained labels preserve iteration-target
                            // semantics (`outer: inner: for (var k = 0 in o) continue outer;`).
                            let assign_pos = self.node_pos(self.current_start());
                            let init_assign = JsExpr::Assign {
                                op: JsAssignOp::Assign,
                                infer_name: true,
                                pos: assign_pos,
                                target: Box::new(JsExpr::Ident(IdentExpr::new(
                                    name.as_str(),
                                    assign_pos,
                                ))),
                                value: Box::new(init),
                            };
                            self.charge_ast(std::mem::size_of::<ForInOfStmt>())?;
                            return Ok(JsStmt::ForInOf(Box::new(ForInOfStmt {
                                label,
                                is_of: false,
                                is_await: false,
                                var_kind: Some(VarKind::Var),
                                pattern: pat,
                                iterable: JsExpr::Sequence(vec![init_assign, iterable]),
                                body,
                                ic: LoopIc::new(),
                            })));
                        }
                    }
                }
            }
            self.stream.restore(cp);
            self.cover_inits = saved_cover;
            if is_await {
                return Err("SyntaxError: expected of".into());
            }
            let init_decl = self.with_in(false, Self::parse_var_decl_no_semi)?;
            self.expect(&LexTok::Semi)?;
            let cond = if self.peek() == &LexTok::Semi {
                None
            } else {
                Some(self.with_in(true, Self::parse_expr)?)
            };
            self.expect(&LexTok::Semi)?;
            let step = if self.peek() == &LexTok::RParen {
                None
            } else {
                Some(self.with_in(true, Self::parse_expr)?)
            };
            self.expect(&LexTok::RParen)?;
            let body = self.with_in(true, |p| p.single_statement(false))?;
            self.charge_ast(std::mem::size_of::<ForStmt>())?;
            return Ok(JsStmt::For(Box::new(ForStmt {
                label,
                init: Some(init_decl),
                cond,
                step,
                body,
                ic: LoopIc::new(),
            })));
        }

        // A for-in/of target can be a property reference or a nested
        // destructuring pattern. Parse it once when there is no semicolon.
        let mut level = 0usize;
        let mut iteration = false;
        let mut conditional = 0usize;
        let mut no_in = false;
        let mut member = false;
        let scan_err = self.stream.scan_forward(0, |item| {
            match &item.tok {
                LexTok::LBracket | LexTok::LBrace | LexTok::LParen => level += 1,
                LexTok::RBracket | LexTok::RBrace | LexTok::RParen if level > 0 => level -= 1,
                LexTok::RParen | LexTok::Eof => return std::ops::ControlFlow::Break(Ok(())),
                LexTok::Semi if level == 0 => {
                    if no_in {
                        return std::ops::ControlFlow::Break(Err(
                            "SyntaxError: unexpected in in loop initializer".into(),
                        ));
                    }
                    iteration = false;
                    return std::ops::ControlFlow::Break(Ok(()));
                }
                LexTok::Question if level == 0 => conditional += 1,
                LexTok::Colon if level == 0 => conditional = conditional.saturating_sub(1),
                LexTok::Kw(k @ (Keyword::Of | Keyword::In)) if level == 0 => {
                    no_in |= !member && *k == Keyword::In && conditional == 0;
                    iteration = true;
                }
                _ => {}
            }
            member = matches!(item.tok, LexTok::Dot | LexTok::QuestionDot);
            std::ops::ControlFlow::Continue(())
        });
        if let Some(Err(e)) = scan_err {
            return Err(e);
        }
        if iteration {
            let start_pos = self.stream.logical_pos();
            let started_with_lparen = self.peek() == &LexTok::LParen;
            let started_with_plain_async = self.plain_keyword(Keyword::Async);
            let cover = self.cover_inits;
            let expr = self.parse_left_hand_side_expr()?;
            let pattern = if !self.strict && matches!(&expr, JsExpr::Call(c) if !c.optional) {
                self.check_target(&expr)?;
                BindingPattern::Target(Box::new(expr.clone()))
            } else {
                self.assignment_pattern(&expr, started_with_lparen)?
            };
            self.cover_inits = cover;
            let is_of = self.plain_keyword(Keyword::Of) && self.eat_kw(Keyword::Of);
            if is_of
                && !is_await
                && self.stream.logical_pos() == start_pos + 2
                && started_with_plain_async
                && matches!(&expr, JsExpr::Ident(n) if n == "async")
            {
                return Err("SyntaxError: async cannot be the left side of for of".into());
            }
            if is_await && !is_of {
                return Err("SyntaxError: expected of".into());
            }
            if !is_of && !self.eat_kw(Keyword::In) {
                return Err("SyntaxError: expected in or of".into());
            }
            let iterable = self.with_in(true, |p| {
                if is_of {
                    p.parse_assign_expr()
                } else {
                    p.parse_expr()
                }
            })?;
            self.expect(&LexTok::RParen)?;
            let body = self.with_in(true, |p| p.single_statement(false))?;
            self.charge_ast(std::mem::size_of::<ForInOfStmt>())?;
            return Ok(JsStmt::ForInOf(Box::new(ForInOfStmt {
                label,
                is_of,
                is_await,
                var_kind: None,
                pattern,
                iterable,
                body,
                ic: LoopIc::new(),
            })));
        }

        if is_await{return Err("SyntaxError: expected of".into())}
        let started_with_lparen = self.peek() == &LexTok::LParen;
        let init_expr = self.with_in(false, Self::parse_expr)?;
        if matches!(init_expr,JsExpr::Binary(JsBinOp::In,..) | JsExpr::PrivateIn(_)) && !started_with_lparen {
            return Err("SyntaxError: unexpected in in loop initializer".into())
        }
        self.expect(&LexTok::Semi)?;
        let cond = if self.peek() == &LexTok::Semi {
            None
        } else {
            Some(self.with_in(true, Self::parse_expr)?)
        };
        self.expect(&LexTok::Semi)?;
        let step = if self.peek() == &LexTok::RParen {
            None
        } else {
            Some(self.with_in(true, Self::parse_expr)?)
        };
        self.expect(&LexTok::RParen)?;
        let body = self.with_in(true, |p| p.single_statement(false))?;
        self.charge_ast(std::mem::size_of::<ForStmt>())?;
        Ok(JsStmt::For(Box::new(ForStmt {
            label,
            init: Some(JsStmt::Expr(init_expr)),
            cond,
            step,
            body,
            ic: LoopIc::new(),
        })))
    }

    fn parse_binding_pattern(&mut self) -> Result<BindingPattern, String> {
        self.nested(Self::parse_binding_pattern_inner)
    }

    fn parse_binding_pattern_inner(&mut self) -> Result<BindingPattern, String> {
        match self.peek() {
            LexTok::LBracket => {
                self.bump();
                let mut elems = Vec::new();
                let mut rest = None;
                while self.peek() != &LexTok::RBracket && self.peek() != &LexTok::Eof {
                    if self.eat(&LexTok::Comma) {
                        self.push_ast(&mut elems, None)?;
                        continue;
                    }
                    if self.eat(&LexTok::DotDotDot) {
                        rest = Some(Box::new(self.parse_binding_pattern()?));
                        break;
                    }
                    let pat = self.parse_binding_pattern()?;
                    let def = if self.eat(&LexTok::Eq) {
                        Some(self.with_in(true, Self::parse_assign_expr)?)
                    } else {
                        None
                    };
                    self.push_ast(&mut elems, Some((pat, def)))?;
                    if !self.eat(&LexTok::Comma) {
                        break;
                    }
                }
                self.expect(&LexTok::RBracket)?;
                Ok(BindingPattern::Array(elems, rest))
            }
            LexTok::LBrace => {
                self.bump();
                let mut fields = Vec::new();
                let mut rest = None;
                while self.peek() != &LexTok::RBrace && self.peek() != &LexTok::Eof {
                    if self.eat(&LexTok::DotDotDot) {
                        let name = self.expect_ident()?;
                        if self.bad_name(&name) {
                            return Err("SyntaxError: restricted binding name".into());
                        }
                        rest = Some(Box::new(BindingPattern::Ident(name)));
                        break;
                    }
                    let identifier = self.stream.current().is_ident_like();
                    let key = if self.eat(&LexTok::LBracket) {
                        let ce = self.with_in(true, Self::parse_assign_expr)?;
                        self.expect(&LexTok::RBracket)?;
                        PropKey::Computed(ce)
                    } else {
                        PropKey::Static(self.parse_prop_ident_name()?)
                    };
                    let pat = if self.eat(&LexTok::Colon) {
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
                    let def = if self.eat(&LexTok::Eq) {
                        Some(self.with_in(true, Self::parse_assign_expr)?)
                    } else {
                        None
                    };
                    self.push_ast(&mut fields, (key, pat, def))?;
                    if !self.eat(&LexTok::Comma) {
                        break;
                    }
                }
                self.expect(&LexTok::RBrace)?;
                Ok(BindingPattern::Object(fields, rest))
            }
            _ => {
                if self.current_ident_str().is_some_and(|n| self.bad_name(n)) {
                    return Err("SyntaxError: restricted binding name".into());
                }
                Ok(BindingPattern::Ident(self.expect_ident()?))
            }
        }
    }

    fn parse_params(&mut self) -> Result<Vec<ParamSpec>, String> {
        self.expect(&LexTok::LParen)?;
        let mut params = Vec::new();
        while self.peek() != &LexTok::RParen && self.peek() != &LexTok::Eof {
            let is_rest = self.eat(&LexTok::DotDotDot);
            let pattern = self.parse_binding_pattern()?;
            let default = if !is_rest && self.eat(&LexTok::Eq) {
                Some(self.with_in(true, Self::parse_assign_expr)?)
            } else {
                None
            };
            self.push_ast(
                &mut params,
                ParamSpec {
                    pattern,
                    default: default.map(Box::new),
                    is_rest,
                },
            )?;
            if is_rest || !self.eat(&LexTok::Comma) {
                break;
            }
        }
        self.expect(&LexTok::RParen)?;
        Ok(params)
    }

    fn parse_function(&mut self, is_async: bool, require_name: bool) -> Result<FunctionAst, String> {
        let start = if is_async {
            self.stream.prev_start()
        } else {
            self.current_start()
        };
        self.expect_ident()?;
        let is_generator = self.eat(&LexTok::Star);
        if self.is_kw(Keyword::Yield)
            && (self.strict || if require_name { self.in_generator } else { is_generator })
        {
            return Err("SyntaxError: invalid function name".into());
        }
        if self.is_kw(Keyword::Await)
            && (self.module_goal || if require_name { self.in_async } else { is_async })
        {
            return Err("SyntaxError: invalid function name".into());
        }
        let name = if self.stream.current().is_ident_like() {
            Some(self.expect_ident()?)
        } else if require_name {
            return Err(String::from("Function declaration requires a name"));
        } else {
            None
        };
        if name.as_deref().is_some_and(Self::reserved_word) {
            return Err("SyntaxError: reserved word function name".into());
        }
        let prior = std::mem::replace(&mut self.home, Home::None);
        let params_start = self.current_start();
        let params = self.parameters(is_async, is_generator, false)?;
        let strict = self.strict || self.use_strict(1);
        if strict && name.as_deref().is_some_and(|n| matches!(n, "eval" | "arguments" | "yield")) {
            return Err("SyntaxError: invalid strict function name".into());
        }
        let body = self.function_body(&params, true, is_async, is_generator, false)?;
        self.home = prior;
        let has_declarations = FunctionAst::compute_has_declarations(&body);
        let simple_params = FunctionAst::compute_simple_params(&params);
        let fast_num = crate::fastnum::compile(&params, &body);
        self.charge_ast(std::mem::size_of::<FunctionAst>())?;
        Ok(FunctionAst {
            constructor: None,
            implicit: false,
            strict,
            source: self.function_source(start, params_start),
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
            quick: Default::default(),
            hoist_plan: std::sync::OnceLock::new(),
            coroutine_code: std::sync::OnceLock::new(),
            v2: std::sync::OnceLock::new(),
            numeric_fn: Default::default(),
        })
    }

    fn parse_prop_ident_name(&mut self) -> Result<String, String> {
        if self.stream.current().is_str() {
            self.check_legacy_string()?;
        }
        let tok = self.bump();
        if tok.is_ident_like() {
            let s = tok.into_ident_string(self.source).unwrap()?;
            self.charge_ast(s.len() + 24)?;
            return Ok(s);
        }
        match tok.tok {
            LexTok::RawStr | LexTok::Str(_) => {
                let s = tok.into_js_string(self.source).unwrap().to_string();
                self.charge_ast(s.len() + 24)?;
                Ok(s)
            }
            LexTok::Number(n) => Ok(crate::vm::format_js_number(n)),
            LexTok::LegacyNumber(n) if !self.strict => Ok(n.to_string()),
            LexTok::BigInt(n) => Ok(n.to_string()),
            other => Err(format!("Invalid property name {other:?}")),
        }
    }

    // --- Expressions ---

    fn parse_expr(&mut self) -> Result<JsExpr, String> {
        let first = self.parse_assign_expr()?;
        if self.peek() != &LexTok::Comma {
            return Ok(first);
        }
        let mut list = vec![first];
        while self.eat(&LexTok::Comma) {
            let item = self.parse_assign_expr()?;
            self.push_ast(&mut list, item)?;
        }
        Ok(JsExpr::Sequence(list))
    }

    // Avoid reparsing default values in parenthesized assignments as parameters.
    // Without this check a chain of (a=(b=...)) takes exponential time.
    #[inline(never)]
    fn arrow_after_params(&mut self) -> bool {
        // O(1) fast-path for `() =>` and O(1) fast-reject for IIFEs `(function(){...})()`
        // and any parenthesized expression whose first token cannot start a parameter list.
        match self.peek_at(1) {
            LexTok::RParen => return self.peek_at(2) == &LexTok::Arrow,
            LexTok::DotDotDot
            | LexTok::LBrace
            | LexTok::LBracket
            | LexTok::Ident
            | LexTok::EscapedIdent(_) => {}
            LexTok::Kw(k) if !k.is_reserved() => {}
            _ => return false,
        }
        let mut depth = 0usize;
        let mut awaiting_arrow = false;
        self.stream
            .scan_forward(0, |token| {
                if awaiting_arrow {
                    return std::ops::ControlFlow::Break(token.tok == LexTok::Arrow);
                }
                match token.tok {
                    LexTok::LParen => depth += 1,
                    LexTok::RParen => {
                        depth -= 1;
                        if depth == 0 {
                            awaiting_arrow = true;
                        }
                    }
                    _ => {}
                }
                std::ops::ControlFlow::Continue(())
            })
            .unwrap_or(false)
    }

    /// Attempts to parse an arrow function header (`ident =>` or `(params) =>`).
    /// Kept out-of-line so parameter speculation frames are popped before recursing
    /// into the arrow body.
    #[inline(never)]
    fn try_parse_arrow_head(
        &mut self,
        is_async: bool,
        async_cp: Option<Checkpoint>,
    ) -> Option<Result<(u32, Vec<ParamSpec>), String>> {
        let start = if is_async {
            self.stream.prev_start()
        } else {
            self.current_start()
        };
        // `ident =>` is unambiguous, so this path never needs speculative pinning
        // for the overwhelmingly common single-parameter arrow form.
        if self.stream.current().is_ident_like() && self.peek_at(1) == &LexTok::Arrow {
            if async_cp.is_some() {
                self.stream.commit();
            }
            if self
                .current_ident_str()
                .is_some_and(|n| self.bad_name(n) || (is_async && n == "await"))
            {
                return Some(Err("SyntaxError: restricted arrow parameter".into()));
            }
            let param_name = match self.expect_ident() {
                Ok(name) => name,
                Err(e) => return Some(Err(e)),
            };
            if self.had_newline() {
                return Some(Err("SyntaxError: newline before =>".into()));
            }
            self.bump();
            return Some(Ok((
                start,
                vec![ParamSpec {
                    pattern: BindingPattern::Ident(param_name),
                    default: None,
                    is_rest: false,
                }],
            )));
        }
        if self.peek() == &LexTok::LParen && self.arrow_after_params() {
            let cover = self.cover_inits;
            let cp = self.stream.save();
            let parsed = self.parameters(is_async || self.in_async, self.in_generator, true);
            let arrow = parsed
                .ok()
                .filter(|_| !self.had_newline() && self.eat(&LexTok::Arrow));
            if let Some(params) = arrow {
                // Commit BOTH inner and optional `async` checkpoints BEFORE parsing the
                // arrow body so `TokenStream::buf` stays O(1) for large arrow bodies!
                self.stream.commit();
                if async_cp.is_some() {
                    self.stream.commit();
                }
                return Some(Ok((start, params)));
            }
            self.cover_inits = cover;
            self.stream.restore(cp);
        }
        None
    }

    #[inline(never)]
    fn build_arrow_ast(
        &mut self,
        start: u32,
        strict: bool,
        params: Vec<ParamSpec>,
        body: Vec<JsStmt>,
        is_async: bool,
    ) -> Result<JsExpr, String> {
        let has_declarations = FunctionAst::compute_has_declarations(&body);
        let simple_params = FunctionAst::compute_simple_params(&params);
        let fast_num = crate::fastnum::compile(&params, &body);
        self.charge_ast(std::mem::size_of::<FunctionAst>())?;
        Ok(JsExpr::Function(Arc::new(FunctionAst {
            constructor: None,
            implicit: false,
            strict,
            source: self.function_source(start, start),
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
            quick: Default::default(),
            hoist_plan: std::sync::OnceLock::new(),
            coroutine_code: std::sync::OnceLock::new(),
            v2: std::sync::OnceLock::new(),
            numeric_fn: Default::default(),
        })))
    }

    fn finish_arrow_body(
        &mut self,
        start: u32,
        params: Vec<ParamSpec>,
        is_async: bool,
    ) -> Result<JsExpr, String> {
        let strict = self.strict || (self.peek() == &LexTok::LBrace && self.use_strict(1));
        let body = if self.peek() == &LexTok::LBrace {
            self.function_body(&params, false, is_async, false, true)?
        } else {
            let old_async = std::mem::replace(&mut self.in_async, is_async);
            let old_generator = std::mem::replace(&mut self.in_generator, false);
            let old_forbidden = std::mem::replace(&mut self.no_suspend, false);
            let prev_pos = self.pos_override.take();
            let expr = self
                .validate_params(&params, false)
                .and_then(|()| self.parse_assign_expr());
            self.pos_override = prev_pos;
            self.in_async = old_async;
            self.in_generator = old_generator;
            self.no_suspend = old_forbidden;
            let expr = expr?;
            vec![JsStmt::Return(Some(expr))]
        };
        self.build_arrow_ast(start, strict, params, body, is_async)
    }

    fn parse_assign_expr(&mut self) -> Result<JsExpr, String> {
        self.nested(Self::parse_assign_expr_inner)
    }

    fn peek_assign_op(&self) -> Option<JsAssignOp> {
        match self.peek() {
            LexTok::Eq => Some(JsAssignOp::Assign),
            LexTok::PlusEq => Some(JsAssignOp::Add),
            LexTok::MinusEq => Some(JsAssignOp::Sub),
            LexTok::StarEq => Some(JsAssignOp::Mul),
            LexTok::StarStarEq => Some(JsAssignOp::Pow),
            LexTok::SlashEq => Some(JsAssignOp::Div),
            LexTok::PercentEq => Some(JsAssignOp::Rem),
            LexTok::AmpEq => Some(JsAssignOp::BitAnd),
            LexTok::PipeEq => Some(JsAssignOp::BitOr),
            LexTok::CaretEq => Some(JsAssignOp::BitXor),
            LexTok::ShlEq => Some(JsAssignOp::Shl),
            LexTok::ShrEq => Some(JsAssignOp::Shr),
            LexTok::UShrEq => Some(JsAssignOp::UShr),
            LexTok::AmpAmpEq => Some(JsAssignOp::And),
            LexTok::PipePipeEq => Some(JsAssignOp::Or),
            LexTok::QuestionQuestionEq => Some(JsAssignOp::Nullish),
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
                pos: u32,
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
            if self.in_generator && self.is_kw(Keyword::Yield) {
                if self.no_suspend {
                    return Err("SyntaxError: yield in parameter".into());
                }
                let next_same_line = !self.had_newline_at(1);
                let can_yield_arg = match self.peek_at(1) {
                    LexTok::Kw(k) => !matches!(k, Keyword::In | Keyword::Instanceof),
                    LexTok::Ident
                    | LexTok::EscapedIdent(_)
                    | LexTok::Star
                    | LexTok::Number(_)
                    | LexTok::LegacyNumber(_)
                    | LexTok::BigInt(_)
                    | LexTok::RawStr
                    | LexTok::Str(_)
                    | LexTok::Regex(_)
                    | LexTok::Template(_)
                    | LexTok::LParen
                    | LexTok::LBracket
                    | LexTok::LBrace
                    | LexTok::Bang
                    | LexTok::Tilde
                    | LexTok::Plus
                    | LexTok::Minus
                    | LexTok::PlusPlus
                    | LexTok::MinusMinus => true,
                    _ => false,
                };
                if next_same_line && can_yield_arg {
                    self.bump();
                    let delegate = self.eat(&LexTok::Star);
                    self.push_ast(&mut frames, AssignFrame::Yield(delegate))?;
                    continue;
                }
                if !next_same_line
                    || matches!(
                        self.peek_at(1),
                        LexTok::Semi
                            | LexTok::RBrace
                            | LexTok::RParen
                            | LexTok::RBracket
                            | LexTok::Colon
                            | LexTok::Comma
                            | LexTok::Eof
                    )
                {
                    self.bump();
                    break JsExpr::Yield(Box::new(JsExpr::Undefined), false);
                }
            }
            // Check `async (...) => ...` or `async x => ...`
            if self.plain_keyword(Keyword::Async) && !self.had_newline_at(1) {
                let cp = self.stream.save();
                self.bump();
                if let Some(res) = self.try_parse_arrow_head(true, Some(cp)) {
                    let (start, params) = res?;
                    break self.finish_arrow_body(start, params, true)?;
                }
                self.stream.restore(cp);
            }
            if let Some(res) = self.try_parse_arrow_head(false, None) {
                let (start, params) = res?;
                break self.finish_arrow_body(start, params, false)?;
            }

            let started_with_lparen = self.peek() == &LexTok::LParen;
            let cover = self.cover_inits;
            let lhs = self.parse_binary_expr(1)?;

            if self.eat(&LexTok::Question) {
                let then_expr = self.with_in(true, Self::parse_assign_expr)?;
                self.expect(&LexTok::Colon)?;
                self.push_ast(&mut frames, AssignFrame::Ternary { cond: lhs, then_expr })?;
                continue;
            }

            if let Some(aop) = self.peek_assign_op() {
                if aop == JsAssignOp::Assign && matches!(lhs, JsExpr::Array(_) | JsExpr::Object(_))
                {
                    let pat = self.assignment_pattern(&lhs, started_with_lparen)?;
                    self.cover_inits = cover;
                    rhs_cover.get_or_insert(cover);
                    self.bump();
                    self.push_ast(&mut frames, AssignFrame::Destructure { pattern: pat })?;
                    continue;
                }
                if matches!(aop, JsAssignOp::And | JsAssignOp::Or | JsAssignOp::Nullish)
                    && matches!(lhs, JsExpr::Call(_))
                {
                    return Err("SyntaxError: invalid logical assignment target".into());
                }
                self.check_target(&lhs)?;
                let op_pos = self.node_pos(self.current_start());
                self.bump();
                rhs_cover.get_or_insert(self.cover_inits);
                self.push_ast(
                    &mut frames,
                    AssignFrame::Assign {
                        op: aop,
                        infer_name: !started_with_lparen,
                        pos: op_pos,
                        target: lhs,
                    },
                )?;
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
                AssignFrame::Yield(delegate) => {
                    self.charge_ast(std::mem::size_of::<JsExpr>() + 16)?;
                    JsExpr::Yield(Box::new(acc), delegate)
                }
                AssignFrame::Ternary { cond, then_expr } => {
                    self.charge_ast(3 * (std::mem::size_of::<JsExpr>() + 16))?;
                    JsExpr::Ternary(Box::new(cond), Box::new(then_expr), Box::new(acc))
                }
                AssignFrame::Assign {
                    op,
                    infer_name,
                    pos,
                    target,
                } => {
                    self.charge_ast(2 * (std::mem::size_of::<JsExpr>() + 16))?;
                    JsExpr::Assign {
                        op,
                        infer_name,
                        pos,
                        target: Box::new(target),
                        value: Box::new(acc),
                    }
                }
                AssignFrame::Destructure { pattern } => {
                    self.charge_ast(std::mem::size_of::<BindingPattern>() + std::mem::size_of::<JsExpr>() + 32)?;
                    JsExpr::DestructureAssign {
                        pattern: Box::new(pattern),
                        value: Box::new(acc),
                    }
                }
            };
        }
        Ok(acc)
    }

    fn current_bin_op(&self) -> Option<(JsBinOp, u8, bool)> {
        // Returns `(op, precedence, right_associative)`
        match self.peek() {
            LexTok::QuestionQuestion => Some((JsBinOp::Nullish, 1, false)),
            LexTok::PipePipe => Some((JsBinOp::Or, 2, false)),
            LexTok::AmpAmp => Some((JsBinOp::And, 3, false)),
            LexTok::Pipe => Some((JsBinOp::BitOr, 4, false)),
            LexTok::Caret => Some((JsBinOp::BitXor, 5, false)),
            LexTok::Amp => Some((JsBinOp::BitAnd, 6, false)),
            LexTok::EqEq => Some((JsBinOp::Eq, 7, false)),
            LexTok::BangEq => Some((JsBinOp::Ne, 7, false)),
            LexTok::EqEqEq => Some((JsBinOp::StrictEq, 7, false)),
            LexTok::BangEqEq => Some((JsBinOp::StrictNe, 7, false)),
            LexTok::Lt => Some((JsBinOp::Lt, 8, false)),
            LexTok::Le => Some((JsBinOp::Le, 8, false)),
            LexTok::Gt => Some((JsBinOp::Gt, 8, false)),
            LexTok::Ge => Some((JsBinOp::Ge, 8, false)),
            LexTok::Kw(Keyword::In) if !self.no_in => Some((JsBinOp::In, 8, false)),
            LexTok::Kw(Keyword::Instanceof) => Some((JsBinOp::Instanceof, 8, false)),
            LexTok::Shl => Some((JsBinOp::Shl, 9, false)),
            LexTok::Shr => Some((JsBinOp::Shr, 9, false)),
            LexTok::UShr => Some((JsBinOp::UShr, 9, false)),
            LexTok::Plus => Some((JsBinOp::Add, 10, false)),
            LexTok::Minus => Some((JsBinOp::Sub, 10, false)),
            LexTok::Star => Some((JsBinOp::Mul, 11, false)),
            LexTok::Slash => Some((JsBinOp::Div, 11, false)),
            LexTok::Percent => Some((JsBinOp::Rem, 11, false)),
            LexTok::StarStar => Some((JsBinOp::Pow, 12, true)),
            _ => None,
        }
    }

    fn parse_binary_expr(&mut self, min_prec: u8) -> Result<JsExpr, String> {
        Ok(self.parse_binary_expr_meta(min_prec)?.0)
    }

    fn parse_binary_expr_meta(&mut self, min_prec: u8) -> Result<(JsExpr, bool), String> {
        let mut nullish_chain = None;
        let (mut lhs, mut lhs_unary) = if self.stream.current().is_private() {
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
                self.push_ast(&mut operands, rhs)?;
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
                    self.push_ast(&mut operands, next)?;
                    rhs_unary = next_unary;
                }
                let mut acc = operands.pop().unwrap();
                while let Some(left) = operands.pop() {
                    self.charge_ast(2 * (std::mem::size_of::<JsExpr>() + 16))?;
                    acc = JsExpr::Binary(op, Box::new(left), Box::new(acc));
                }
                lhs = acc;
                lhs_unary = false;
            } else {
                // The RHS of ?? is a BitwiseORExpression. Keep subsequent
                // && / || in this loop so only parentheses reset the check.
                let rhs = self.parse_binary_expr(if op == JsBinOp::Nullish { 4 } else { prec + 1 })?;
                self.charge_ast(2 * (std::mem::size_of::<JsExpr>() + 16))?;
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
                LexTok::Plus => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Unary(JsUnaryOp::Plus))?;
                }
                LexTok::Minus => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Unary(JsUnaryOp::Minus))?;
                }
                LexTok::Bang => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Unary(JsUnaryOp::Not))?;
                }
                LexTok::Tilde => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Unary(JsUnaryOp::BitNot))?;
                }
                LexTok::PlusPlus => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Update(1.0))?;
                }
                LexTok::MinusMinus => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Update(-1.0))?;
                }
                LexTok::Kw(Keyword::Typeof) => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Unary(JsUnaryOp::Typeof))?;
                }
                LexTok::Kw(Keyword::Void) => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Unary(JsUnaryOp::Void))?;
                }
                LexTok::Kw(Keyword::Delete) => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Delete)?;
                }
                LexTok::Kw(Keyword::Await) if self.in_async && self.no_suspend => {
                    return Err("SyntaxError: await in parameter".into());
                }
                LexTok::Kw(Keyword::Await) if self.in_async => {
                    self.bump();
                    self.push_ast(&mut prefixes, Prefix::Await)?;
                }
                _ => break,
            }
        }
        let unary_base = matches!(
            prefixes.first(),
            Some(Prefix::Unary(_) | Prefix::Delete | Prefix::Await)
        );
        let mut expr = self.parse_postfix_expr()?;
        while let Some(p) = prefixes.pop() {
            self.charge_ast(std::mem::size_of::<JsExpr>() + 16)?;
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
            if self.eat(&LexTok::PlusPlus) {
                self.check_target(&expr)?;
                return Ok(JsExpr::Update {
                    target: Box::new(expr),
                    delta: 1.0,
                    prefix: false,
                });
            }
            if self.eat(&LexTok::MinusMinus) {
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
        let new_pos = self.node_pos(self.current_start());
        let mut expr = if self.eat_kw(Keyword::New) {
            if self.eat(&LexTok::Dot) {
                if !self.allow_target || !self.eat_kw(Keyword::Target){
                    return Err("SyntaxError: invalid new.target".into())
                }
                JsExpr::NewTarget
            } else {
                let callee = self.parse_member_only_expr()?;
                let args = if self.peek() == &LexTok::LParen {
                    self.parse_call_args()?
                } else {
                    Box::new([])
                };
                self.charge_ast(std::mem::size_of::<NewExpr>())?;
                JsExpr::New(Box::new(NewExpr {
                    callee,
                    args,
                    pos: new_pos,
                }))
            }
        } else {
            self.parse_primary_expr()?
        };

        let mut optional_chain = false;
        loop {
            match self.peek() {
                LexTok::Dot => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    self.bump();
                    let pos = self.node_pos(self.current_start());
                    let prop = self.member_name(&expr)?;
                    self.charge_ast(std::mem::size_of::<MemberExpr>() + 16)?;
                    expr = JsExpr::Member(Box::new(MemberExpr {
                        object: expr,
                        prop,
                        optional: false,
                        pos,
                        ic: MemberIc::new(),
                    }));
                }
                LexTok::QuestionDot => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    optional_chain = true;
                    let qd_pos = self.node_pos(self.current_start());
                    self.bump();
                    if self.peek() == &LexTok::LBracket {
                        let pos = self.node_pos(self.current_start());
                        self.bump();
                        let idx = self.with_in(true, Self::parse_expr)?;
                        self.expect(&LexTok::RBracket)?;
                        self.charge_ast(std::mem::size_of::<JsExpr>() + 16)?;
                        expr = JsExpr::Index {
                            object: Box::new(expr),
                            index: Box::new(idx),
                            optional: true,
                            pos,
                        };
                    } else if self.peek() == &LexTok::LParen {
                        let pos = self.node_pos(self.current_start());
                        let args = self.parse_call_args()?;
                        self.charge_ast(std::mem::size_of::<CallExpr>() + 16)?;
                        expr = JsExpr::Call(Box::new(CallExpr {
                            callee: expr,
                            args,
                            optional: true,
                            pos,
                        }));
                    } else {
                        let pos = self.node_pos(self.current_start());
                        let prop = self.member_name(&expr)?;
                        self.charge_ast(std::mem::size_of::<MemberExpr>() + 16)?;
                        expr = JsExpr::Member(Box::new(MemberExpr {
                            object: expr,
                            prop,
                            optional: true,
                            pos: pos.max(qd_pos),
                            ic: MemberIc::new(),
                        }));
                    }
                }
                LexTok::LBracket => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    let pos = self.node_pos(self.current_start());
                    self.bump();
                    let idx = self.with_in(true, Self::parse_expr)?;
                    self.expect(&LexTok::RBracket)?;
                    self.charge_ast(std::mem::size_of::<JsExpr>() + 16)?;
                    expr = JsExpr::Index {
                        object: Box::new(expr),
                        index: Box::new(idx),
                        optional: false,
                        pos,
                    };
                }
                LexTok::LParen => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    let pos = self.node_pos(self.current_start());
                    let args = self.parse_call_args()?;
                    self.charge_ast(std::mem::size_of::<CallExpr>() + 16)?;
                    expr = JsExpr::Call(Box::new(CallExpr {
                        callee: expr,
                        args,
                        optional: false,
                        pos,
                    }));
                }
                LexTok::Template(_) => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    if optional_chain {
                        return Err("SyntaxError: tagged template in an optional chain".into());
                    }
                    let raw_tpl_start = self.current_start();
                    let pos = self.node_pos(raw_tpl_start);
                    if let LexTok::Template(tpl) = self.bump().tok {
                        let TemplateTok {
                            parts,
                            raw_parts,
                            expr_sources,
                            expr_offsets,
                        } = *tpl;
                        let mut tpl_bytes = std::mem::size_of::<TaggedTemplateExpr>()
                            .saturating_add(std::mem::size_of::<TemplateParts>())
                            .saturating_add(expr_sources.len().saturating_mul(std::mem::size_of::<JsExpr>()));
                        for p in &parts {
                            tpl_bytes = tpl_bytes.saturating_add(std::mem::size_of::<Option<crate::value::JsString>>());
                            if let Some(s) = p
                                && s.len() > 14
                            {
                                tpl_bytes = tpl_bytes.saturating_add(s.len().saturating_add(64));
                            }
                        }
                        for r in &raw_parts {
                            tpl_bytes = tpl_bytes.saturating_add(std::mem::size_of::<String>());
                            if !r.is_empty() {
                                tpl_bytes = tpl_bytes.saturating_add(r.len().saturating_add(24));
                            }
                        }
                        self.charge_ast(tpl_bytes)?;
                        let mut exprs = Vec::with_capacity(expr_sources.len());
                        for (idx, src) in expr_sources.into_iter().enumerate() {
                            let rel = expr_offsets.get(idx).copied().unwrap_or(0);
                            exprs.push(self.interpolation(&src, raw_tpl_start.saturating_add(rel))?);
                        }
                        expr = JsExpr::TaggedTemplate(Box::new(TaggedTemplateExpr {
                            tag: expr,
                            parts: Arc::new(TemplateParts {
                                cooked: parts,
                                raw: raw_parts,
                            }),
                            exprs: exprs.into_boxed_slice(),
                            pos,
                        }));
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
        if self.is_kw(Keyword::Import)
            && !(!self.escaped_at(2) && self.ident_str_at(2) == Some("meta"))
        {
            return Err("SyntaxError: import() is not a constructor".into())
        }
        let base_cover = self.cover_inits;
        let new_pos = self.node_pos(self.current_start());
        let mut expr = if self.eat_kw(Keyword::New) {
            if self.eat(&LexTok::Dot) {
                if !self.allow_target || !self.eat_kw(Keyword::Target){
                    return Err("SyntaxError: invalid new.target".into())
                }
                JsExpr::NewTarget
            } else {
                let callee = self.parse_member_only_expr()?;
                let args = if self.peek() == &LexTok::LParen {
                    self.parse_call_args()?
                } else {
                    Box::new([])
                };
                self.charge_ast(std::mem::size_of::<NewExpr>())?;
                JsExpr::New(Box::new(NewExpr {
                    callee,
                    args,
                    pos: new_pos,
                }))
            }
        } else {
            self.parse_primary_expr()?
        };

        loop {
            match self.peek() {
                LexTok::Dot => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    self.bump();
                    let pos = self.node_pos(self.current_start());
                    let prop = self.member_name(&expr)?;
                    self.charge_ast(std::mem::size_of::<MemberExpr>() + 16)?;
                    expr = JsExpr::Member(Box::new(MemberExpr {
                        object: expr,
                        prop,
                        optional: false,
                        pos,
                        ic: MemberIc::new(),
                    }));
                }
                LexTok::LBracket => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    let pos = self.node_pos(self.current_start());
                    self.bump();
                    let idx = self.with_in(true, Self::parse_expr)?;
                    self.expect(&LexTok::RBracket)?;
                    self.charge_ast(std::mem::size_of::<JsExpr>() + 16)?;
                    expr = JsExpr::Index {
                        object: Box::new(expr),
                        index: Box::new(idx),
                        optional: false,
                        pos,
                    };
                }
                LexTok::Template(_) => {
                    if self.cover_inits != base_cover {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    let raw_tpl_start = self.current_start();
                    let pos = self.node_pos(raw_tpl_start);
                    if let LexTok::Template(tpl) = self.bump().tok {
                        let TemplateTok {
                            parts,
                            raw_parts,
                            expr_sources,
                            expr_offsets,
                        } = *tpl;
                        let mut tpl_bytes = std::mem::size_of::<TaggedTemplateExpr>()
                            .saturating_add(std::mem::size_of::<TemplateParts>())
                            .saturating_add(expr_sources.len().saturating_mul(std::mem::size_of::<JsExpr>()));
                        for p in &parts {
                            tpl_bytes = tpl_bytes.saturating_add(std::mem::size_of::<Option<crate::value::JsString>>());
                            if let Some(s) = p
                                && s.len() > 14
                            {
                                tpl_bytes = tpl_bytes.saturating_add(s.len().saturating_add(64));
                            }
                        }
                        for r in &raw_parts {
                            tpl_bytes = tpl_bytes.saturating_add(std::mem::size_of::<String>());
                            if !r.is_empty() {
                                tpl_bytes = tpl_bytes.saturating_add(r.len().saturating_add(24));
                            }
                        }
                        self.charge_ast(tpl_bytes)?;
                        let mut exprs = Vec::with_capacity(expr_sources.len());
                        for (idx, src) in expr_sources.into_iter().enumerate() {
                            let rel = expr_offsets.get(idx).copied().unwrap_or(0);
                            exprs.push(self.interpolation(&src, raw_tpl_start.saturating_add(rel))?);
                        }
                        expr = JsExpr::TaggedTemplate(Box::new(TaggedTemplateExpr {
                            tag: expr,
                            parts: Arc::new(TemplateParts {
                                cooked: parts,
                                raw: raw_parts,
                            }),
                            exprs: exprs.into_boxed_slice(),
                            pos,
                        }));
                    }
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<Box<[ArrayElem]>, String> {
        self.expect(&LexTok::LParen)?;
        if self.eat(&LexTok::RParen) {
            return Ok(Box::new([]));
        }
        let mut args = Vec::new();
        while self.peek() != &LexTok::RParen && self.peek() != &LexTok::Eof {
            let arg = if self.eat(&LexTok::DotDotDot) {
                ArrayElem::Spread(self.with_in(true, Self::parse_assign_expr)?)
            } else {
                ArrayElem::Single(self.with_in(true, Self::parse_assign_expr)?)
            };
            self.push_ast(&mut args, arg)?;
            if !self.eat(&LexTok::Comma) {
                break;
            }
        }
        self.expect(&LexTok::RParen)?;
        Ok(args.into_boxed_slice())
    }

    #[inline(never)]
    fn parse_array_literal(&mut self) -> Result<JsExpr, String> {
        self.bump();
        let mut elems = Vec::new();
        while self.peek() != &LexTok::RBracket && self.peek() != &LexTok::Eof {
            if self.eat(&LexTok::Comma) {
                self.push_ast(&mut elems, ArrayElem::Hole)?;
                continue;
            }
            let elem = if self.eat(&LexTok::DotDotDot) {
                ArrayElem::Spread(self.with_in(true, Self::parse_assign_expr)?)
            } else {
                ArrayElem::Single(self.with_in(true, Self::parse_assign_expr)?)
            };
            self.push_ast(&mut elems, elem)?;
            if !self.eat(&LexTok::Comma) {
                break;
            }
        }
        self.expect(&LexTok::RBracket)?;
        Ok(JsExpr::Array(elems))
    }

    #[inline(never)]
    fn parse_template_primary(&mut self) -> Result<JsExpr, String> {
        let raw_tpl_start = self.current_start();
        let LexTok::Template(tpl) = self.bump().tok else {
            unreachable!()
        };
        let TemplateTok {
            parts,
            expr_sources,
            expr_offsets,
            ..
        } = *tpl;
        let mut tpl_bytes = std::mem::size_of::<TemplateExpr>()
            .saturating_add(expr_sources.len().saturating_mul(std::mem::size_of::<JsExpr>()));
        for p in &parts {
            tpl_bytes = tpl_bytes.saturating_add(std::mem::size_of::<crate::value::JsString>());
            if let Some(s) = p
                && s.len() > 14
            {
                tpl_bytes = tpl_bytes.saturating_add(s.len().saturating_add(64));
            }
        }
        self.charge_ast(tpl_bytes)?;
        let mut exprs = Vec::with_capacity(expr_sources.len());
        for (idx, src) in expr_sources.into_iter().enumerate() {
            let rel = expr_offsets.get(idx).copied().unwrap_or(0);
            exprs.push(self.interpolation(&src, raw_tpl_start.saturating_add(rel))?);
        }
        let parts = parts
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or("SyntaxError: invalid escape in an untagged template")?;
        Ok(JsExpr::Template(Box::new(TemplateExpr {
            parts: parts.into_boxed_slice(),
            exprs: exprs.into_boxed_slice(),
        })))
    }

    fn parse_primary_expr(&mut self) -> Result<JsExpr, String> {
        self.charge_ast(std::mem::size_of::<JsExpr>())?;
        match self.peek() {
            LexTok::LegacyNumber(_) if self.strict => {
                Err("SyntaxError: Legacy numeric literal in strict mode".into())
            }
            LexTok::BigInt(_) => {
                let LexTok::BigInt(n) = self.bump().tok else {
                    unreachable!()
                };
                self.charge_ast(n.estimated_heap_bytes())?;
                Ok(JsExpr::BigInt(*n))
            }
            LexTok::Number(n) | LexTok::LegacyNumber(n) => {
                let n = *n;
                self.bump();
                Ok(JsExpr::Number(n))
            }
            LexTok::RawStr | LexTok::Str(_) => {
                self.check_legacy_string()?;
                let s = self.bump().into_js_string(self.source).unwrap();
                if s.len() > 14 {
                    self.charge_ast(s.len().saturating_add(64))?;
                }
                Ok(JsExpr::Str(s))
            }
            LexTok::Regex(_) => {
                let LexTok::Regex(rx) = self.bump().tok else {
                    unreachable!()
                };
                let (pattern, flags) = *rx;
                let base_bytes =
                    crate::regexp::Pattern::min_estimated_bytes(pattern.len(), flags.len());
                self.charge_ast(base_bytes)?;
                let parsed = crate::regexp::Pattern::new(pattern, flags)?;
                let extra = parsed.extra_estimated_bytes();
                if extra > 0 {
                    self.charge_ast(extra)?;
                }
                Ok(JsExpr::Regex(parsed))
            }
            LexTok::Template(_) => self.parse_template_primary(),
            LexTok::At => self.parse_class(false).map(|(_, class)| class),
            LexTok::LParen => {
                self.bump();
                let cover = self.cover_inits;
                let e = self.with_in(true, Self::parse_expr)?;
                self.expect(&LexTok::RParen)?;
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
            LexTok::LBracket => self.parse_array_literal(),
            LexTok::LBrace => self.parse_object_literal(),
            LexTok::EscapedIdent(_) => {
                let pos = self.node_pos(self.current_start());
                let id = self.expect_ident()?;
                if Self::reserved_word(&id)
                    || (self.bad_name(&id) && !matches!(id.as_str(), "eval" | "arguments"))
                    || (id == "arguments" && self.home == Home::Initializer)
                {
                    return Err("SyntaxError: invalid escaped identifier".into());
                }
                Ok(JsExpr::Ident(IdentExpr::new(id, pos)))
            }
            LexTok::Kw(kw) => {
                let kw = *kw;
                match kw {
                    Keyword::True => {
                        self.bump();
                        Ok(JsExpr::Bool(true))
                    }
                    Keyword::False => {
                        self.bump();
                        Ok(JsExpr::Bool(false))
                    }
                    Keyword::Null => {
                        self.bump();
                        Ok(JsExpr::Null)
                    }
                    Keyword::Import => self.import_expression(),
                    Keyword::Yield if self.strict || self.in_generator => {
                        Err("SyntaxError: unexpected yield".into())
                    }
                    Keyword::Await if self.module_goal => Err("SyntaxError: unexpected await".into()),
                    Keyword::This => {
                        self.bump();
                        Ok(JsExpr::This)
                    }
                    Keyword::Super => {
                        self.bump();
                        match self.peek() {
                            LexTok::Dot | LexTok::LBracket if self.home != Home::None => {
                                Ok(JsExpr::Super)
                            }
                            LexTok::LParen if self.home == Home::Derived => Ok(JsExpr::Super),
                            _ => Err("SyntaxError: invalid super reference".into()),
                        }
                    }
                    Keyword::Function => {
                        let f = self.parse_function(false, false)?;
                        Ok(JsExpr::Function(Arc::new(f)))
                    }
                    Keyword::Async
                        if self.is_kw_at(1, Keyword::Function) && !self.had_newline_at(1) =>
                    {
                        self.bump();
                        let f = self.parse_function(true, false)?;
                        Ok(JsExpr::Function(Arc::new(f)))
                    }
                    Keyword::Class => {
                        let (_, cls) = self.parse_class(false)?;
                        Ok(cls)
                    }
                    _ if kw.is_reserved() || self.bad_name(kw.as_str()) => {
                        Err("SyntaxError: invalid identifier reference".into())
                    }
                    _ => {
                        let pos = self.node_pos(self.current_start());
                        Ok(JsExpr::Ident(IdentExpr::new(self.expect_ident()?, pos)))
                    }
                }
            }
            LexTok::Ident => {
                if self.home == Home::Initializer && self.current_ident_str() == Some("arguments") {
                    return Err("SyntaxError: arguments in a field or static block".into());
                }
                let pos = self.node_pos(self.current_start());
                Ok(JsExpr::Ident(IdentExpr::new(self.expect_ident()?, pos)))
            }
            other => Err(format!("Unexpected token {other:?} in JS primary expression")),
        }
    }

    #[inline(never)]
    fn parse_object_literal(&mut self) -> Result<JsExpr, String> {
        self.expect(&LexTok::LBrace)?;
        let mut props = Vec::new();

        while self.peek() != &LexTok::RBrace && self.peek() != &LexTok::Eof {
            if self.eat(&LexTok::DotDotDot) {
                let spread = self.with_in(true, Self::parse_assign_expr)?;
                self.push_ast(&mut props, PropDef::Spread(spread))?;
                if !self.eat(&LexTok::Comma) {
                    break;
                }
                continue;
            }

            let start = self.current_start();
            // A modifier can also be a method name or an identifier in
            // a shorthand property, including a destructuring default.
            let modifier = |p: &Self, kw: Keyword| {
                p.plain_keyword(kw)
                    && !matches!(
                        p.peek_at(1),
                        LexTok::Colon | LexTok::LParen | LexTok::Comma | LexTok::RBrace | LexTok::Eq
                    )
            };
            let is_async = if modifier(self, Keyword::Async) && !self.had_newline_at(1) {
                self.bump();
                true
            } else {
                false
            };

            let kind = if modifier(self, Keyword::Get) {
                self.bump();
                MethodKind::Getter
            } else if modifier(self, Keyword::Set) {
                self.bump();
                MethodKind::Setter
            } else {
                MethodKind::Method
            };

            let is_generator = self.eat(&LexTok::Star);
            if (is_async || is_generator) && kind != MethodKind::Method {
                return Err("SyntaxError: invalid accessor modifier".into());
            }
            // A shorthand property needs an IdentifierReference. Numeric
            // and quoted names are valid only as keys of explicit fields
            // or methods, even if their string values resemble identifiers.
            let identifier = self.stream.current().is_ident_like();
            let key = if self.eat(&LexTok::LBracket) {
                let before = self.cover_inits;
                let ce = self.with_in(true, Self::parse_assign_expr)?;
                self.expect(&LexTok::RBracket)?;
                if self.cover_inits != before {
                    return Err("SyntaxError: invalid object initializer".into());
                }
                PropKey::Computed(ce)
            } else {
                PropKey::Static(self.parse_prop_ident_name()?)
            };

            if self.peek() == &LexTok::LParen {
                let prior = std::mem::replace(&mut self.home, Home::Method);
                let params_start = self.current_start();
                let params = self.parameters(is_async, is_generator, false)?;
                Self::accessor_params(kind, &params)?;
                let strict = self.strict || self.use_strict(1);
                let body = self.function_body(&params, false, is_async, is_generator, false)?;
                self.home = prior;
                let has_declarations = FunctionAst::compute_has_declarations(&body);
                let simple_params = FunctionAst::compute_simple_params(&params);
                let fast_num = crate::fastnum::compile(&params, &body);
                self.charge_ast(std::mem::size_of::<FunctionAst>())?;
                let fn_expr = JsExpr::Function(Arc::new(FunctionAst {
                    constructor: None,
                    implicit: false,
                    strict,
                    source: self.function_source(start, params_start),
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
                    quick: Default::default(),
                    hoist_plan: std::sync::OnceLock::new(),
            coroutine_code: std::sync::OnceLock::new(),
            v2: std::sync::OnceLock::new(),
            numeric_fn: Default::default(),
                }));
                self.push_ast(
                    &mut props,
                    PropDef::KeyVal {
                        key,
                        val: fn_expr,
                        kind,
                    },
                )?;
            } else if is_async || is_generator || kind != MethodKind::Method {
                return Err("SyntaxError: expected a method parameter list".into());
            } else if self.eat(&LexTok::Colon) {
                let val = self.with_in(true, Self::parse_assign_expr)?;
                if matches!(&key, PropKey::Static(s) if s == "__proto__") {
                    if props.iter().any(|p| matches!(p, PropDef::Prototype(_))) {
                        // Assignment patterns may read __proto__ repeatedly.
                        // As for shorthand defaults, defer this early error
                        // until we know whether the object is a pattern.
                        self.cover_inits += 1;
                    }
                    self.push_ast(&mut props, PropDef::Prototype(val))?;
                } else {
                    self.push_ast(
                        &mut props,
                        PropDef::KeyVal {
                            key,
                            val,
                            kind: MethodKind::Method,
                        },
                    )?;
                }
            } else if let PropKey::Static(shorthand) = key {
                if !identifier
                    || (self.bad_name(&shorthand)
                        && !matches!(shorthand.as_str(), "arguments" | "eval"))
                {
                    return Err("SyntaxError: invalid shorthand identifier".into());
                }
                if self.home == Home::Initializer && shorthand == "arguments" {
                    return Err("SyntaxError: arguments in class initializer".into());
                }
                let pos = self.node_pos(start);
                let ident = JsExpr::Ident(IdentExpr::new(shorthand.as_str(), pos));
                let val = if self.eat(&LexTok::Eq) {
                    self.cover_inits += 1;
                    let before = self.cover_inits;
                    let init = self.with_in(true, Self::parse_assign_expr)?;
                    if self.cover_inits != before {
                        return Err("SyntaxError: invalid object initializer".into());
                    }
                    JsExpr::Assign {
                        op: JsAssignOp::Assign,
                        infer_name: true,
                        pos,
                        target: Box::new(ident),
                        value: Box::new(init),
                    }
                } else {
                    ident
                };
                self.push_ast(
                    &mut props,
                    PropDef::KeyVal {
                        key: PropKey::Static(shorthand),
                        val,
                        kind: MethodKind::Method,
                    },
                )?;
            } else {
                return Err(String::from("Expected ':' or '(' after computed object property"));
            }

            if !self.eat(&LexTok::Comma) {
                break;
            }
        }

        self.expect(&LexTok::RBrace)?;
        Ok(JsExpr::Object(props))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with_budget(source: &str, max_ast_bytes: usize) -> Result<Vec<JsStmt>, String> {
        parse_eval_with_budget(source, false, EvalContext::default(), max_ast_bytes)
    }

    #[test]
    fn format_compile_error_avoids_double_prefix() {
        assert_eq!(
            format_compile_error("RangeError: JavaScript AST memory limit exceeded"),
            "RangeError: JavaScript AST memory limit exceeded"
        );
        assert_eq!(
            format_compile_error("RangeError:tight"),
            "RangeError: tight"
        );
        assert_eq!(
            format_compile_error("SyntaxError: unexpected token"),
            "SyntaxError: unexpected token"
        );
        assert_eq!(
            format_compile_error("SyntaxError:tight"),
            "SyntaxError: tight"
        );
        assert_eq!(
            format_compile_error("Unexpected token Eof"),
            "SyntaxError: Unexpected token Eof"
        );
    }

    #[test]
    fn ast_memory_budget_returns_clean_range_error_for_all_shapes() {
        let cases = [
            "1+".repeat(4_000) + "1",
            format!("[{}]", ",".repeat(5_000)),
            format!("var {}b=1;", "a=1,".repeat(2_000)),
            format!("({{{}}})", "a:1,".repeat(3_000)),
            format!("[{}]", "'0123456789abcdef',".repeat(3_000)),
            format!("[{}]", "/a/,".repeat(500)),
            format!("[{}]", "1n,".repeat(2_000)),
            ";".repeat(5_000),
        ];
        for src in cases {
            let err = parse_with_budget(&src, 64 * 1024)
                .expect_err("input must exceed tight 64 KiB AST budget");
            assert!(
                err.starts_with("RangeError:"),
                "expected RangeError without SyntaxError prefix, got: {err}"
            );
            assert!(
                !err.contains("SyntaxError:"),
                "unexpected SyntaxError prefix on RangeError: {err}"
            );
            assert_eq!(format_compile_error(&err).as_ref(), err.as_str());
        }
    }

    #[test]
    fn template_interpolation_preserves_class_private_refs() {
        // Both untagged and tagged template substitutions inside a class method must
        // transfer private references to the enclosing class parser before `finish_cover`.
        assert!(parse_script(r#"class C { #x = 1; m() { return `${this.#x}`; } }"#).is_ok());
        assert!(
            parse_script(r#"class C { #x = 1; m() { return tag`v=${this.#x}`; } }"#).is_ok()
        );
        // Undeclared private names inside template substitutions must still be rejected.
        let err = parse_script(r#"class C { #x = 1; m() { return `${this.#missing}`; } }"#)
            .expect_err("undeclared private name in template must fail");
        assert!(err.contains("undeclared private name"), "unexpected error: {err}");
        let err = parse_script(r#"`${this.#outside}`"#)
            .expect_err("top-level private name in template must fail");
        assert!(err.contains("undeclared private name"), "unexpected error: {err}");
    }

    #[test]
    fn long_binary_chain_cold_clones_without_stack_overflow() {
        // 80_000 nested `a+b+...` expressions used to overflow the 4 MiB
        // parser-worker stack during recursive `cold_clone()`. The parser and
        // the cold clone now both walk such chains iteratively.
        let terms = 80_000usize;
        let mut source = String::with_capacity(terms * 2 + 2);
        source.push_str("var total = a");
        for _ in 1..terms {
            source.push_str("+a");
        }
        source.push(';');
        let parsed = pre_parse_script(&source).expect("long binary chain must parse");
        let original_bytes = parsed.ast_bytes();
        // Clone on a much smaller stack than the 4 MiB parser worker: a
        // recursive walk over 80_000 nested binary expressions would overflow,
        // while the explicit work-stack clone completes normally.
        let cloned = std::thread::Builder::new()
            .name("cold-clone-chain".to_owned())
            .stack_size(512 * 1024)
            .spawn(move || parsed.cold_clone())
            .unwrap()
            .join()
            .expect("cold_clone of a long chain must not overflow a small stack");
        assert_eq!(cloned.stmts().len(), 1);
        assert_eq!(cloned.ast_bytes(), original_bytes);
        assert!(cloned.ast_bytes() >= source.len());
        assert!(original_bytes >= source.len());
    }

    #[test]
    fn cold_clone_shares_one_fresh_origin_across_functions() {
        let mut source = String::from("var a = 1;\n");
        for i in 0..64 {
            source.push_str(&format!("function f{i}() {{ return {i}; }}\n"));
        }
        let original = pre_parse_script(&source).expect("parse functions");
        let cloned = original.cold_clone();
        let mut origins = Vec::new();
        for stmt in cloned.stmts() {
            if let JsStmt::FuncDecl(func) = stmt {
                let origin = func.source.as_ref().expect("function source").origin.clone();
                assert_eq!(
                    origin.line_col(0),
                    (1, 1),
                    "the shared origin's lazy line table resolves every function"
                );
                origins.push(origin);
            }
        }
        assert_eq!(origins.len(), 64);
        for origin in &origins {
            assert!(
                Arc::ptr_eq(origin, &origins[0]),
                "every function of one cold clone must share one fresh ScriptOrigin and line table"
            );
            assert!(
                Arc::ptr_eq(origin, &cloned.origin),
                "function origins must be the script's cloned origin"
            );
        }
        // It is fresh relative to the original, not the same Arc.
        let mut original_functions = 0usize;
        for stmt in original.stmts() {
            if let JsStmt::FuncDecl(func) = stmt {
                let original_origin = &func.source.as_ref().expect("function source").origin;
                assert!(
                    !Arc::ptr_eq(original_origin, &cloned.origin),
                    "cold_clone must not reuse the original ScriptOrigin"
                );
                original_functions += 1;
            }
        }
        assert_eq!(original_functions, 64);
    }

    #[test]
    fn cold_clone_allocates_fresh_tagged_template_parts() {
        // Runtime template-object identity is keyed by the parse site's
        // `TemplateParts` allocation, so each cold clone must own distinct
        // parts instead of sharing the cached AST's `Arc`.
        let source = "tag`top${1}`;\nfunction wrap() { return tag`inner${2}`; }\nwrap();\n";
        let original = pre_parse_script(source).expect("parse tagged templates");
        let first = original.cold_clone();
        let second = original.cold_clone();

        fn parts<'a>(stmts: &'a [JsStmt], out: &mut Vec<&'a Arc<TemplateParts>>) {
            for stmt in stmts {
                match stmt {
                    JsStmt::Expr(JsExpr::TaggedTemplate(tt))
                    | JsStmt::Return(Some(JsExpr::TaggedTemplate(tt))) => out.push(&tt.parts),
                    JsStmt::FuncDecl(func) => parts(&func.body, out),
                    _ => {}
                }
            }
        }

        let mut original_parts = Vec::new();
        parts(original.stmts(), &mut original_parts);
        let mut first_parts = Vec::new();
        parts(first.stmts(), &mut first_parts);
        let mut second_parts = Vec::new();
        parts(second.stmts(), &mut second_parts);
        assert_eq!(original_parts.len(), 2);
        assert_eq!(first_parts.len(), 2);
        assert_eq!(second_parts.len(), 2);
        for index in 0..2 {
            assert_eq!(first_parts[index].raw, original_parts[index].raw);
            assert_eq!(first_parts[index].cooked, original_parts[index].cooked);
            assert!(
                !Arc::ptr_eq(first_parts[index], original_parts[index]),
                "cold_clone must not reuse the original tagged-template parts"
            );
            assert!(
                !Arc::ptr_eq(first_parts[index], second_parts[index]),
                "two cold clones must own separate tagged-template parts"
            );
        }
        assert!(!Arc::ptr_eq(first_parts[0], first_parts[1]));
    }

    #[test]
    fn ast_bytes_sums_source_text_and_ast() {
        let source = "function add(a, b) { return a + b; } var total = add(1, 2);";
        let parsed = pre_parse_script(source).expect("parse");
        assert!(
            parsed.ast_bytes() > source.len(),
            "cache accounting must add AST estimate ({}) to source text ({})",
            parsed.ast_bytes(),
            source.len()
        );
        assert_eq!(parsed.cold_clone().ast_bytes(), parsed.ast_bytes());
    }

    #[test]
    fn compact_ast_and_streaming_lexer_sizes() {
        assert_eq!(std::mem::size_of::<LexTok>(), 16);
        assert_eq!(std::mem::size_of::<LexToken>(), 32);
        assert!(std::mem::size_of::<JsExpr>() <= 32);
        assert!(std::mem::size_of::<JsStmt>() <= 40);
    }

    #[test]
    fn ast_budget_scales_with_tab_memory_limit() {
        const GIB: u64 = 1024 * 1024 * 1024;
        const MIB: usize = 1024 * 1024;
        assert_eq!(ast_budget_for_memory_limit(0), MAX_AST_BYTES);
        assert_eq!(ast_budget_for_memory_limit(GIB / 2), MAX_AST_BYTES);
        assert_eq!(ast_budget_for_memory_limit(2 * GIB), 512 * MIB);
        assert_eq!(ast_budget_for_memory_limit(3 * GIB), 768 * MIB);
        assert_eq!(ast_budget_for_memory_limit(4 * GIB), MAX_AST_BUDGET_CAP);
        assert_eq!(ast_budget_for_memory_limit(6 * GIB), MAX_AST_BUDGET_CAP);
        assert_eq!(ast_budget_for_memory_limit(8 * GIB), MAX_AST_BUDGET_CAP);
        assert_eq!(ast_budget_for_memory_limit(u64::MAX), MAX_AST_BUDGET_CAP);
        assert!(ast_budget_for_memory_limit(4 * GIB) >= 512 * MIB);
    }

    #[test]
    fn cold_clone_keeps_the_ast_budget_and_footprint() {
        let source = "function outer() { function inner() { return `t${1}`; } return inner; }";
        let budget = MAX_AST_BYTES + 7;
        let parsed = pre_parse_script_with_budget(source, None, budget).unwrap();
        assert_eq!(parsed.ast_budget(), budget);
        let default = pre_parse_script_with_url(source, None).unwrap();
        assert_eq!(default.ast_budget(), MAX_AST_BYTES);
        assert_eq!(default.ast_bytes(), parsed.ast_bytes());
        // Nested parses of a cached clone inherit the budget of its parse.
        assert_eq!(parsed.cold_clone().ast_budget(), budget);
        assert_eq!(parsed.clone().ast_budget(), budget);
        let mut rebound = parsed.clone();
        rebound.set_ast_budget(5 * 1024 * 1024);
        assert_eq!(rebound.ast_budget(), 5 * 1024 * 1024);
        assert_eq!(
            parsed.ast_budget(),
            budget,
            "re-binding a clone must not touch the clone it came from"
        );
    }

    /// Deterministic dense-source generator matching the ~24x AST density
    /// measured by `examples/resource_cache_probe` (the same repeated
    /// functions/classes/tables/loops shape) without external fixtures. Each
    /// unit is a complete script fragment, so the generated source always
    /// parses; the last unit may overshoot `target_bytes` by under 1 KiB.
    fn dense_script(target_bytes: usize) -> String {
        let mut out = String::with_capacity(target_bytes + 1024);
        let mut n = 0usize;
        while out.len() < target_bytes {
            let unit = format!(
                "function helper{n}(a, b) {{ let total = a + b * {n}; \
                 if (total > 1000) {{ total = total % 977; }} \
                 return total + 'row-{n}'.length; }}\n\
                 class Widget{n} {{ constructor(value) {{ this.value = value ?? {n}; this.items = []; }} \
                 push(x) {{ this.items.push(x * {n}); return this.items.length; }} \
                 render(scale) {{ const label = 'widget-{n}-' + this.value; \
                 return label.slice(0, 8) + (this.value * scale).toFixed(2); }} }}\n\
                 const table{n} = {{ id: {n}, name: 'entry-{n}', flags: {n} | 1, \
                 ratio: 0.{n:03}, values: [{n}, {n} + 1, {n} * 2, {n} - 3] }};\n\
                 function dispatch{n}(op, left, right) {{ switch (op) {{ \
                 case 'add': return left + right; case 'sub': return left - right; \
                 case 'mul': return left * right; default: return (left ?? 0) + {n}; }} }}\n\
                 let acc{n} = 0; for (let i = 0; i < 4; i++) {{ acc{n} += (i * {n}) & 255; }}\n"
            );
            out.push_str(&unit);
            n += 1;
        }
        out
    }

    #[test]
    fn dense_14mib_script_parses_with_4gib_budget_and_fails_with_default() {
        const MIB: usize = 1024 * 1024;
        let source = dense_script(14 * MIB);
        assert!(
            source.len() >= 14 * MIB && source.len() < 14 * MIB + 2048,
            "generated source must be 14 MiB rounded up to one unit, got {}",
            source.len()
        );
        let err = parse_with_budget(&source, MAX_AST_BYTES)
            .expect_err("14 MiB dense source must exceed the 256 MiB default budget");
        assert!(
            err.starts_with("RangeError: JavaScript AST memory limit exceeded"),
            "expected the AST budget RangeError, got: {err}"
        );
        assert!(!err.contains("SyntaxError:"), "unexpected SyntaxError prefix: {err}");
        let budget = ast_budget_for_memory_limit(4 * 1024 * 1024 * 1024);
        assert_eq!(budget, MAX_AST_BUDGET_CAP);
        let parsed = parse_with_budget(&source, budget)
            .expect("14 MiB dense source must parse with the 4 GiB tab budget");
        assert!(!parsed.is_empty());
        drop(parsed);
    }
}
