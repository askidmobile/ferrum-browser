//! Recursive-descent + Pratt ES6+ JavaScript Parser with Automatic Semicolon Insertion (ASI),
//! destructuring, arrow functions, classes, template literals, and `async`/`await`.

use crate::ast::*;
use crate::lexer::{tokenize_js, JsTok, TokenItem};
use std::rc::Rc;

pub fn parse_script(source: &str) -> Result<Vec<JsStmt>, String> {
    let tokens = tokenize_js(source)?;
    let mut p = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    p.parse_stmt_list(&JsTok::Eof)
}

pub fn parse_single_expr(source: &str) -> Result<JsExpr, String> {
    let tokens = tokenize_js(source)?;
    let mut p = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    p.parse_expr()
}

struct Parser {
    tokens: Vec<TokenItem>,
    pos: usize,
    depth: usize,
}

impl Parser {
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

    fn bump(&mut self) -> JsTok {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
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
        if matches!(self.peek(), JsTok::Ident(s) if s == kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), JsTok::Ident(s) if s == kw)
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
            stmts.push(self.parse_stmt(None)?);
        }
        Ok(stmts)
    }

    fn parse_block(&mut self) -> Result<Vec<JsStmt>, String> {
        self.expect(&JsTok::LBrace)?;
        let stmts = self.parse_stmt_list(&JsTok::RBrace)?;
        self.expect(&JsTok::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self, pending_label: Option<String>) -> Result<JsStmt, String> {
        if self.depth > 160 {
            return Err(String::from("SyntaxError: Maximum JavaScript statement nesting depth exceeded"));
        }
        self.depth += 1;
        let res = self.parse_stmt_inner(pending_label);
        self.depth -= 1;
        res
    }

    fn parse_stmt_inner(&mut self, pending_label: Option<String>) -> Result<JsStmt, String> {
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
        if let JsTok::Ident(lbl) = self.peek().clone()
            && self.peek_at(1) == &JsTok::Colon
            && !matches!(
                lbl.as_str(),
                "case" | "default"
            )
        {
            self.bump();
            self.bump();
            let is_loop = matches!(
                self.peek(),
                JsTok::Ident(k) if matches!(k.as_str(), "while" | "do" | "for")
            );
            let inner = if is_loop && pending_label.is_none() {
                self.parse_stmt(Some(lbl))?
            } else {
                let s = self.parse_stmt(if is_loop { Some(lbl.clone()) } else { None })?;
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

        if let JsTok::Ident(kw) = self.peek().clone() {
            match kw.as_str() {
                "var" | "let" | "const" => {
                    let decl = self.parse_var_decl_no_semi()?;
                    self.consume_semicolon_asi()?;
                    return Ok(decl);
                }
                "function" => {
                    let f = self.parse_function(false, true)?;
                    return Ok(JsStmt::FuncDecl(Rc::new(f)));
                }
                "async" if matches!(self.peek_at(1), JsTok::Ident(s) if s == "function") && !self.tokens.get(self.pos + 1).map(|t| t.had_newline_before).unwrap_or(false) => {
                    self.bump();
                    let f = self.parse_function(true, true)?;
                    return Ok(JsStmt::FuncDecl(Rc::new(f)));
                }
                "class" => {
                    let (opt_name, cls_expr) = self.parse_class(true)?;
                    return Ok(JsStmt::ClassDecl {
                        name: opt_name.unwrap_or_default(),
                        expr: cls_expr,
                    });
                }
                "if" => {
                    self.bump();
                    self.expect(&JsTok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&JsTok::RParen)?;
                    let then_branch = Box::new(self.parse_stmt(None)?);
                    let else_branch = if self.eat_kw("else") {
                        Some(Box::new(self.parse_stmt(None)?))
                    } else {
                        None
                    };
                    return Ok(JsStmt::If {
                        cond,
                        then_branch,
                        else_branch,
                    });
                }
                "while" => {
                    self.bump();
                    self.expect(&JsTok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&JsTok::RParen)?;
                    let body = Box::new(self.parse_stmt(None)?);
                    return Ok(JsStmt::While {
                        label: pending_label,
                        cond,
                        body,
                    });
                }
                "do" => {
                    self.bump();
                    let body = Box::new(self.parse_stmt(None)?);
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
                "for" => {
                    return self.parse_for_stmt(pending_label);
                }
                "switch" => {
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
                            body.push(self.parse_stmt(None)?);
                        }
                        cases.push((test, body));
                    }
                    self.expect(&JsTok::RBrace)?;
                    return Ok(JsStmt::Switch {
                        discriminant,
                        cases,
                    });
                }
                "return" => {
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
                "break" => {
                    self.bump();
                    let lbl = if !self.had_newline()
                        && let JsTok::Ident(s) = self.peek().clone()
                    {
                        self.bump();
                        Some(s)
                    } else {
                        None
                    };
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Break(lbl));
                }
                "continue" => {
                    self.bump();
                    let lbl = if !self.had_newline()
                        && let JsTok::Ident(s) = self.peek().clone()
                    {
                        self.bump();
                        Some(s)
                    } else {
                        None
                    };
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Continue(lbl));
                }
                "throw" => {
                    self.bump();
                    let expr = self.parse_expr()?;
                    self.consume_semicolon_asi()?;
                    return Ok(JsStmt::Throw(expr));
                }
                "try" => {
                    self.bump();
                    let try_block = self.parse_block()?;
                    let mut catch_param = None;
                    let mut catch_block = None;
                    if self.eat_kw("catch") {
                        if self.eat(&JsTok::LParen) {
                            catch_param = Some(self.parse_binding_pattern()?);
                            self.expect(&JsTok::RParen)?;
                        }
                        catch_block = Some(self.parse_block()?);
                    }
                    let finally_block = if self.eat_kw("finally") {
                        Some(self.parse_block()?)
                    } else {
                        None
                    };
                    return Ok(JsStmt::Try {
                        try_block,
                        catch_param,
                        catch_block,
                        finally_block,
                    });
                }
                "export" => {
                    // Gracefully unwrap `export default ...` or `export const/function ...`
                    self.bump();
                    if self.eat_kw("default") {
                        let e = self.parse_assign_expr()?;
                        let _ = self.consume_semicolon_asi();
                        return Ok(JsStmt::Expr(e));
                    }
                    return self.parse_stmt(None);
                }
                _ => {}
            }
        }

        let expr = self.parse_expr()?;
        self.consume_semicolon_asi()?;
        Ok(JsStmt::Expr(expr))
    }

    fn parse_var_decl_no_semi(&mut self) -> Result<JsStmt, String> {
        let kind = match self.expect_ident()?.as_str() {
            "var" => VarKind::Var,
            "let" => VarKind::Let,
            "const" => VarKind::Const,
            other => return Err(format!("Unexpected var kind '{other}'")),
        };
        let mut decls = Vec::new();
        loop {
            let pat = self.parse_binding_pattern()?;
            let init = if self.eat(&JsTok::Eq) {
                Some(self.parse_assign_expr()?)
            } else {
                None
            };
            decls.push((pat, init));
            if !self.eat(&JsTok::Comma) {
                break;
            }
        }
        Ok(JsStmt::VarDecl { kind, decls })
    }

    fn parse_for_stmt(&mut self, label: Option<String>) -> Result<JsStmt, String> {
        self.bump(); // `for`
        let _is_await = self.eat_kw("await");
        self.expect(&JsTok::LParen)?;

        if self.eat(&JsTok::Semi) {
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
            let body = Box::new(self.parse_stmt(None)?);
            return Ok(JsStmt::For {
                label,
                init: None,
                cond,
                step,
                body,
            });
        }

        // Check `for (let/const/var pat of/in iterable)` vs `for (let i = 0; ...)`
        if matches!(self.peek(), JsTok::Ident(s) if matches!(s.as_str(), "var" | "let" | "const")) {
            let saved = self.pos;
            let vk = match self.expect_ident()?.as_str() {
                "var" => VarKind::Var,
                "let" => VarKind::Let,
                _ => VarKind::Const,
            };
            if let Ok(pat) = self.parse_binding_pattern() {
                if self.is_kw("of") || self.is_kw("in") {
                    let is_of = self.expect_ident()? == "of";
                    let iterable = if is_of {
                        self.parse_assign_expr()?
                    } else {
                        self.parse_expr()?
                    };
                    self.expect(&JsTok::RParen)?;
                    let body = Box::new(self.parse_stmt(None)?);
                    return Ok(JsStmt::ForInOf {
                        label,
                        is_of,
                        var_kind: Some(vk),
                        pattern: pat,
                        iterable,
                        body,
                    });
                }
            }
            self.pos = saved;
            let init_decl = self.parse_var_decl_no_semi()?;
            self.expect(&JsTok::Semi)?;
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
            let body = Box::new(self.parse_stmt(None)?);
            return Ok(JsStmt::For {
                label,
                init: Some(Box::new(init_decl)),
                cond,
                step,
                body,
            });
        }

        // Check `for (x of/in iterable)` without var keyword
        if let JsTok::Ident(id_name) = self.peek().clone()
            && matches!(self.peek_at(1), JsTok::Ident(k) if k == "of" || k == "in")
        {
            self.bump();
            let is_of = self.expect_ident()? == "of";
            let iterable = self.parse_expr()?;
            self.expect(&JsTok::RParen)?;
            let body = Box::new(self.parse_stmt(None)?);
            return Ok(JsStmt::ForInOf {
                label,
                is_of,
                var_kind: None,
                pattern: BindingPattern::Ident(id_name),
                iterable,
                body,
            });
        }

        let init_expr = self.parse_expr()?;
        self.expect(&JsTok::Semi)?;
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
        let body = Box::new(self.parse_stmt(None)?);
        Ok(JsStmt::For {
            label,
            init: Some(Box::new(JsStmt::Expr(init_expr))),
            cond,
            step,
            body,
        })
    }

    fn parse_binding_pattern(&mut self) -> Result<BindingPattern, String> {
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
                        rest = Some(self.expect_ident()?);
                        let _ = self.eat(&JsTok::Comma);
                        break;
                    }
                    let pat = self.parse_binding_pattern()?;
                    let def = if self.eat(&JsTok::Eq) {
                        Some(self.parse_assign_expr()?)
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
                        rest = Some(self.expect_ident()?);
                        let _ = self.eat(&JsTok::Comma);
                        break;
                    }
                    let key = if self.eat(&JsTok::LBracket) {
                        let ce = self.parse_assign_expr()?;
                        self.expect(&JsTok::RBracket)?;
                        PropKey::Computed(ce)
                    } else {
                        PropKey::Static(self.parse_prop_ident_name()?)
                    };
                    let pat = if self.eat(&JsTok::Colon) {
                        self.parse_binding_pattern()?
                    } else if let PropKey::Static(ref name) = key {
                        BindingPattern::Ident(name.clone())
                    } else {
                        return Err(String::from("Computed property in destructuring pattern requires ':'"));
                    };
                    let def = if self.eat(&JsTok::Eq) {
                        Some(self.parse_assign_expr()?)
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
                Some(self.parse_assign_expr()?)
            } else {
                None
            };
            params.push(ParamSpec {
                pattern,
                default,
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
        self.expect_ident()?; // `function`
        let _is_generator = self.eat(&JsTok::Star);
        let name = if let JsTok::Ident(_) = self.peek() {
            Some(self.expect_ident()?)
        } else if require_name {
            return Err(String::from("Function declaration requires a name"));
        } else {
            None
        };
        let params = self.parse_params()?;
        let body = self.parse_block()?;
        Ok(FunctionAst {
            name,
            params,
            body,
            is_arrow: false,
            is_async,
            class_fields: Vec::new(),
        })
    }

    fn parse_class(&mut self, require_name: bool) -> Result<(Option<String>, JsExpr), String> {
        self.expect_ident()?; // `class`
        let name = if !self.is_kw("extends")
            && let JsTok::Ident(_) = self.peek()
        {
            Some(self.expect_ident()?)
        } else if require_name {
            return Err(String::from("Class declaration requires a name"));
        } else {
            None
        };

        let super_class = if self.eat_kw("extends") {
            Some(Box::new(self.parse_left_hand_side_expr()?))
        } else {
            None
        };

        self.expect(&JsTok::LBrace)?;
        let mut constructor = None;
        let mut methods = Vec::new();
        let mut fields = Vec::new();
        let mut static_blocks = Vec::new();

        while self.peek() != &JsTok::RBrace && self.peek() != &JsTok::Eof {
            if self.eat(&JsTok::Semi) {
                continue;
            }
            let is_static = if self.is_kw("static")
                && !matches!(
                    self.peek_at(1),
                    JsTok::LParen | JsTok::Eq | JsTok::Semi | JsTok::RBrace
                ) {
                self.bump();
                true
            } else {
                false
            };
            // ES2022 `static { ... }` class initialization block
            if is_static && self.peek() == &JsTok::LBrace {
                static_blocks.push(self.parse_block()?);
                continue;
            }
            let is_async = if self.is_kw("async")
                && !matches!(
                    self.peek_at(1),
                    JsTok::LParen | JsTok::Eq | JsTok::Semi | JsTok::RBrace
                ) {
                self.bump();
                true
            } else {
                false
            };
            let kind = if self.is_kw("get")
                && !matches!(
                    self.peek_at(1),
                    JsTok::LParen | JsTok::Eq | JsTok::Semi | JsTok::RBrace
                ) {
                self.bump();
                MethodKind::Getter
            } else if self.is_kw("set")
                && !matches!(
                    self.peek_at(1),
                    JsTok::LParen | JsTok::Eq | JsTok::Semi | JsTok::RBrace
                ) {
                self.bump();
                MethodKind::Setter
            } else {
                MethodKind::Method
            };
            let _is_generator = self.eat(&JsTok::Star);

            let key = if self.eat(&JsTok::LBracket) {
                let ce = self.parse_assign_expr()?;
                self.expect(&JsTok::RBracket)?;
                PropKey::Computed(ce)
            } else {
                PropKey::Static(self.parse_prop_ident_name()?)
            };
            if self.peek() != &JsTok::LParen {
                // ES2022 class field `field = expr;` or `field;`
                let init = if self.eat(&JsTok::Eq) {
                    Some(self.parse_assign_expr()?)
                } else {
                    None
                };
                let _ = self.eat(&JsTok::Semi);
                fields.push(ClassField {
                    key,
                    init,
                    is_static,
                });
                continue;
            }

            let params = self.parse_params()?;
            let body = self.parse_block()?;
            let fn_name = match &key {
                PropKey::Static(s) => Some(s.clone()),
                PropKey::Computed(_) => None,
            };
            let func = Rc::new(FunctionAst {
                name: fn_name,
                params,
                body,
                is_arrow: false,
                is_async,
                class_fields: Vec::new(),
            });

            if !is_static && matches!(&key, PropKey::Static(s) if s == "constructor") {
                constructor = Some(func);
            } else {
                methods.push(ClassMethod {
                    key,
                    func,
                    is_static,
                    kind,
                });
            }
        }
        self.expect(&JsTok::RBrace)?;

        Ok((
            name.clone(),
            JsExpr::Class {
                name,
                super_class,
                constructor,
                methods,
                fields,
                static_blocks,
            },
        ))
    }

    fn parse_prop_ident_name(&mut self) -> Result<String, String> {
        match self.bump() {
            JsTok::Ident(s) | JsTok::Str(s) => Ok(s),
            JsTok::Number(n) => Ok(n.to_string()),
            other => Err(format!("Invalid property name {other:?}")),
        }
    }

    // --- Expressions ---

    fn parse_expr(&mut self) -> Result<JsExpr, String> {
        if self.depth > 160 {
            return Err(String::from("SyntaxError: Maximum JavaScript expression nesting depth exceeded"));
        }
        self.depth += 1;
        let res = (|| {
            let first = self.parse_assign_expr()?;
            if self.peek() == &JsTok::Comma {
                let mut list = vec![first];
                while self.eat(&JsTok::Comma) {
                    list.push(self.parse_assign_expr()?);
                }
                Ok(JsExpr::Sequence(list))
            } else {
                Ok(first)
            }
        })();
        self.depth -= 1;
        res
    }

    fn try_parse_arrow_fn(&mut self, is_async: bool) -> Option<Result<JsExpr, String>> {
        let saved = self.pos;
        if let JsTok::Ident(param_name) = self.peek().clone() {
            if self.peek_at(1) == &JsTok::Arrow {
                self.bump();
                self.bump();
                return Some(self.finish_arrow_body(
                    vec![ParamSpec {
                        pattern: BindingPattern::Ident(param_name),
                        default: None,
                        is_rest: false,
                    }],
                    is_async,
                ));
            }
        }
        if self.peek() == &JsTok::LParen {
            if let Ok(params) = self.parse_params() {
                if !self.had_newline() && self.eat(&JsTok::Arrow) {
                    return Some(self.finish_arrow_body(params, is_async));
                }
            }
        }
        self.pos = saved;
        None
    }

    fn finish_arrow_body(
        &mut self,
        params: Vec<ParamSpec>,
        is_async: bool,
    ) -> Result<JsExpr, String> {
        let body = if self.peek() == &JsTok::LBrace {
            self.parse_block()?
        } else {
            let expr = self.parse_assign_expr()?;
            vec![JsStmt::Return(Some(expr))]
        };
        Ok(JsExpr::Function(Rc::new(FunctionAst {
            name: None,
            params,
            body,
            is_arrow: true,
            is_async,
            class_fields: Vec::new(),
        })))
    }

    fn parse_assign_expr(&mut self) -> Result<JsExpr, String> {
        // ES6 generator `yield expr` / `yield* expr`
        if self.is_kw("yield") {
            let next_same_line = !self
                .tokens
                .get(self.pos + 1)
                .map(|t| t.had_newline_before)
                .unwrap_or(true);
            let can_yield_arg = match self.peek_at(1) {
                JsTok::Ident(k) => !matches!(k.as_str(), "in" | "instanceof"),
                JsTok::Star
                | JsTok::Number(_)
                | JsTok::Str(_)
                | JsTok::Regex { .. }
                | JsTok::Template { .. }
                | JsTok::LParen
                | JsTok::LBracket
                | JsTok::LBrace
                | JsTok::Bang
                | JsTok::Tilde
                | JsTok::PlusPlus
                | JsTok::MinusMinus => true,
                _ => false,
            };
            if next_same_line && can_yield_arg {
                self.bump();
                let _star = self.eat(&JsTok::Star);
                return self.parse_assign_expr();
            }
        }
        // Check `async (...) => ...` or `async x => ...`
        if self.is_kw("async") && !self.tokens.get(self.pos + 1).map(|t| t.had_newline_before).unwrap_or(true) {
            let saved = self.pos;
            self.bump();
            if let Some(res) = self.try_parse_arrow_fn(true) {
                return res;
            }
            self.pos = saved;
        }
        if let Some(res) = self.try_parse_arrow_fn(false) {
            return res;
        }

        let lhs = self.parse_ternary()?;
        let op = match self.peek() {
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
        };

        if let Some(aop) = op {
            self.bump();
            let rhs = self.parse_assign_expr()?;
            if aop == JsAssignOp::Assign {
                if let Some(pat) = expr_to_destructure_pattern(&lhs) {
                    return Ok(JsExpr::DestructureAssign {
                        pattern: pat,
                        value: Box::new(rhs),
                    });
                }
            }
            Ok(JsExpr::Assign {
                op: aop,
                target: Box::new(lhs),
                value: Box::new(rhs),
            })
        } else {
            Ok(lhs)
        }
    }

    fn parse_ternary(&mut self) -> Result<JsExpr, String> {
        let cond = self.parse_binary_expr(1)?;
        if self.eat(&JsTok::Question) {
            let t = self.parse_assign_expr()?;
            self.expect(&JsTok::Colon)?;
            let f = self.parse_assign_expr()?;
            Ok(JsExpr::Ternary(Box::new(cond), Box::new(t), Box::new(f)))
        } else {
            Ok(cond)
        }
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
            JsTok::Ident(s) if s == "in" => Some((JsBinOp::In, 8, false)),
            JsTok::Ident(s) if s == "instanceof" => Some((JsBinOp::Instanceof, 8, false)),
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
        let mut lhs = self.parse_unary_expr()?;
        while let Some((op, prec, right_assoc)) = self.current_bin_op() {
            if prec < min_prec {
                break;
            }
            self.bump();
            let next_min = if right_assoc { prec } else { prec + 1 };
            let rhs = self.parse_binary_expr(next_min)?;
            lhs = JsExpr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary_expr(&mut self) -> Result<JsExpr, String> {
        match self.peek() {
            JsTok::Plus => {
                self.bump();
                Ok(JsExpr::Unary(JsUnaryOp::Plus, Box::new(self.parse_unary_expr()?)))
            }
            JsTok::Minus => {
                self.bump();
                Ok(JsExpr::Unary(JsUnaryOp::Minus, Box::new(self.parse_unary_expr()?)))
            }
            JsTok::Bang => {
                self.bump();
                Ok(JsExpr::Unary(JsUnaryOp::Not, Box::new(self.parse_unary_expr()?)))
            }
            JsTok::Tilde => {
                self.bump();
                Ok(JsExpr::Unary(JsUnaryOp::BitNot, Box::new(self.parse_unary_expr()?)))
            }
            JsTok::PlusPlus => {
                self.bump();
                Ok(JsExpr::Update {
                    target: Box::new(self.parse_unary_expr()?),
                    delta: 1.0,
                    prefix: true,
                })
            }
            JsTok::MinusMinus => {
                self.bump();
                Ok(JsExpr::Update {
                    target: Box::new(self.parse_unary_expr()?),
                    delta: -1.0,
                    prefix: true,
                })
            }
            JsTok::Ident(kw) => match kw.as_str() {
                "typeof" => {
                    self.bump();
                    Ok(JsExpr::Unary(JsUnaryOp::Typeof, Box::new(self.parse_unary_expr()?)))
                }
                "void" => {
                    self.bump();
                    Ok(JsExpr::Unary(JsUnaryOp::Void, Box::new(self.parse_unary_expr()?)))
                }
                "delete" => {
                    self.bump();
                    Ok(JsExpr::Delete(Box::new(self.parse_unary_expr()?)))
                }
                "await" => {
                    self.bump();
                    Ok(JsExpr::Await(Box::new(self.parse_unary_expr()?)))
                }
                _ => self.parse_postfix_expr(),
            },
            _ => self.parse_postfix_expr(),
        }
    }

    fn parse_postfix_expr(&mut self) -> Result<JsExpr, String> {
        let expr = self.parse_left_hand_side_expr()?;
        if !self.had_newline() {
            if self.eat(&JsTok::PlusPlus) {
                return Ok(JsExpr::Update {
                    target: Box::new(expr),
                    delta: 1.0,
                    prefix: false,
                });
            }
            if self.eat(&JsTok::MinusMinus) {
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
        let mut expr = if self.eat_kw("new") {
            if self.eat(&JsTok::Dot) {
                let _meta = self.parse_prop_ident_name()?;
                // ES6 `new.target` -> inside constructors resolves to `this.constructor`
                JsExpr::Member {
                    object: Box::new(JsExpr::This),
                    prop: String::from("constructor"),
                    optional: true,
                }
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
                    self.bump();
                    let prop = self.parse_prop_ident_name()?;
                    expr = JsExpr::Member {
                        object: Box::new(expr),
                        prop,
                        optional: false,
                    };
                }
                JsTok::QuestionDot => {
                    self.bump();
                    if self.peek() == &JsTok::LBracket {
                        self.bump();
                        let idx = self.parse_expr()?;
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
                        let prop = self.parse_prop_ident_name()?;
                        expr = JsExpr::Member {
                            object: Box::new(expr),
                            prop,
                            optional: true,
                        };
                    }
                }
                JsTok::LBracket => {
                    self.bump();
                    let idx = self.parse_expr()?;
                    self.expect(&JsTok::RBracket)?;
                    expr = JsExpr::Index {
                        object: Box::new(expr),
                        index: Box::new(idx),
                        optional: false,
                    };
                }
                JsTok::LParen => {
                    let args = self.parse_call_args()?;
                    expr = JsExpr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: false,
                    };
                }
                JsTok::Template { .. } => {
                    if let JsTok::Template {
                        parts,
                        raw_parts,
                        expr_sources,
                    } = self.bump()
                    {
                        let mut exprs = Vec::with_capacity(expr_sources.len());
                        for src in expr_sources {
                            exprs.push(parse_single_expr(&src)?);
                        }
                        expr = JsExpr::TaggedTemplate {
                            tag: Box::new(expr),
                            parts,
                            raw_parts,
                            exprs,
                        };
                    }
                }
                _ => break,
            }
        }

        Ok(expr)
    }

    fn parse_member_only_expr(&mut self) -> Result<JsExpr, String> {
        let mut expr = if self.eat_kw("new") {
            if self.eat(&JsTok::Dot) {
                let _meta = self.parse_prop_ident_name()?;
                JsExpr::Member {
                    object: Box::new(JsExpr::This),
                    prop: String::from("constructor"),
                    optional: true,
                }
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
                    self.bump();
                    let prop = self.parse_prop_ident_name()?;
                    expr = JsExpr::Member {
                        object: Box::new(expr),
                        prop,
                        optional: false,
                    };
                }
                JsTok::LBracket => {
                    self.bump();
                    let idx = self.parse_expr()?;
                    self.expect(&JsTok::RBracket)?;
                    expr = JsExpr::Index {
                        object: Box::new(expr),
                        index: Box::new(idx),
                        optional: false,
                    };
                }
                JsTok::Template { .. } => {
                    if let JsTok::Template {
                        parts,
                        raw_parts,
                        expr_sources,
                    } = self.bump()
                    {
                        let mut exprs = Vec::with_capacity(expr_sources.len());
                        for src in expr_sources {
                            exprs.push(parse_single_expr(&src)?);
                        }
                        expr = JsExpr::TaggedTemplate {
                            tag: Box::new(expr),
                            parts,
                            raw_parts,
                            exprs,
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
                args.push(ArrayElem::Spread(self.parse_assign_expr()?));
            } else {
                args.push(ArrayElem::Single(self.parse_assign_expr()?));
            }
            if !self.eat(&JsTok::Comma) {
                break;
            }
        }
        self.expect(&JsTok::RParen)?;
        Ok(args)
    }

    fn parse_primary_expr(&mut self) -> Result<JsExpr, String> {
        match self.peek().clone() {
            JsTok::Number(n) => {
                self.bump();
                Ok(JsExpr::Number(n))
            }
            JsTok::Str(s) => {
                self.bump();
                Ok(JsExpr::Str(s))
            }
            JsTok::Regex { pattern, flags } => {
                crate::regexp::CompiledRegex::compile(&pattern, &flags)?;
                self.bump();
                Ok(JsExpr::Regex { pattern, flags })
            }
            JsTok::Template {
                parts,
                expr_sources,
                ..
            } => {
                self.bump();
                let mut exprs = Vec::with_capacity(expr_sources.len());
                for src in expr_sources {
                    exprs.push(parse_single_expr(&src)?);
                }
                Ok(JsExpr::Template { parts, exprs })
            }
            JsTok::LParen => {
                self.bump();
                let e = self.parse_expr()?;
                self.expect(&JsTok::RParen)?;
                Ok(e)
            }
            JsTok::LBracket => {
                self.bump();
                let mut elems = Vec::new();
                while self.peek() != &JsTok::RBracket && self.peek() != &JsTok::Eof {
                    if self.eat(&JsTok::Comma) {
                        elems.push(ArrayElem::Hole);
                        continue;
                    }
                    if self.eat(&JsTok::DotDotDot) {
                        elems.push(ArrayElem::Spread(self.parse_assign_expr()?));
                    } else {
                        elems.push(ArrayElem::Single(self.parse_assign_expr()?));
                    }
                    if !self.eat(&JsTok::Comma) {
                        break;
                    }
                }
                self.expect(&JsTok::RBracket)?;
                Ok(JsExpr::Array(elems))
            }
            JsTok::LBrace => self.parse_object_literal(),
            JsTok::Ident(id) => match id.as_str() {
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
                "undefined" => {
                    self.bump();
                    Ok(JsExpr::Undefined)
                }
                "this" => {
                    self.bump();
                    Ok(JsExpr::This)
                }
                "super" => {
                    self.bump();
                    Ok(JsExpr::Super)
                }
                "function" => {
                    let f = self.parse_function(false, false)?;
                    Ok(JsExpr::Function(Rc::new(f)))
                }
                "async" if matches!(self.peek_at(1), JsTok::Ident(s) if s == "function") => {
                    self.bump();
                    let f = self.parse_function(true, false)?;
                    Ok(JsExpr::Function(Rc::new(f)))
                }
                "class" => {
                    let (_, cls) = self.parse_class(false)?;
                    Ok(cls)
                }
                _ => {
                    self.bump();
                    Ok(JsExpr::Ident(id))
                }
            },
            other => Err(format!("Unexpected token {other:?} in JS primary expression")),
        }
    }

    fn parse_object_literal(&mut self) -> Result<JsExpr, String> {
        self.expect(&JsTok::LBrace)?;
        let mut props = Vec::new();

        while self.peek() != &JsTok::RBrace && self.peek() != &JsTok::Eof {
            if self.eat(&JsTok::DotDotDot) {
                props.push(PropDef::Spread(self.parse_assign_expr()?));
                if !self.eat(&JsTok::Comma) {
                    break;
                }
                continue;
            }

            let is_async = if self.is_kw("async")
                && !matches!(self.peek_at(1), JsTok::Colon | JsTok::LParen | JsTok::Comma | JsTok::RBrace)
            {
                self.bump();
                true
            } else {
                false
            };

            let kind = if self.is_kw("get")
                && !matches!(self.peek_at(1), JsTok::Colon | JsTok::LParen | JsTok::Comma | JsTok::RBrace)
            {
                self.bump();
                MethodKind::Getter
            } else if self.is_kw("set")
                && !matches!(self.peek_at(1), JsTok::Colon | JsTok::LParen | JsTok::Comma | JsTok::RBrace)
            {
                self.bump();
                MethodKind::Setter
            } else {
                MethodKind::Method
            };

            let _is_gen = self.eat(&JsTok::Star);
            let key = if self.eat(&JsTok::LBracket) {
                let ce = self.parse_assign_expr()?;
                self.expect(&JsTok::RBracket)?;
                PropKey::Computed(ce)
            } else {
                PropKey::Static(self.parse_prop_ident_name()?)
            };

            if self.peek() == &JsTok::LParen {
                let params = self.parse_params()?;
                let body = self.parse_block()?;
                let fn_expr = JsExpr::Function(Rc::new(FunctionAst {
                    name: None,
                    params,
                    body,
                    is_arrow: false,
                    is_async,
                    class_fields: Vec::new(),
                }));
                props.push(PropDef::KeyVal {
                    key,
                    val: fn_expr,
                    kind,
                });
            } else if self.eat(&JsTok::Colon) {
                let val = self.parse_assign_expr()?;
                props.push(PropDef::KeyVal {
                    key,
                    val,
                    kind: MethodKind::Method,
                });
            } else if let PropKey::Static(shorthand) = key {
                props.push(PropDef::KeyVal {
                    key: PropKey::Static(shorthand.clone()),
                    val: JsExpr::Ident(shorthand),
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

fn expr_to_destructure_pattern(expr: &JsExpr) -> Option<BindingPattern> {
    match expr {
        JsExpr::Array(items) => {
            let mut elems = Vec::new();
            let mut rest = None;
            for item in items {
                match item {
                    ArrayElem::Hole => elems.push(None),
                    ArrayElem::Spread(JsExpr::Ident(name)) => {
                        rest = Some(name.clone());
                        break;
                    }
                    ArrayElem::Single(JsExpr::Ident(name)) => {
                        elems.push(Some((BindingPattern::Ident(name.clone()), None)));
                    }
                    ArrayElem::Single(JsExpr::Assign {
                        op: JsAssignOp::Assign,
                        target,
                        value,
                    }) => {
                        let pat = match &**target {
                            JsExpr::Ident(name) => BindingPattern::Ident(name.clone()),
                            JsExpr::Member { .. } | JsExpr::Index { .. } => {
                                BindingPattern::Target(target.clone())
                            }
                            other => expr_to_destructure_pattern(other)?,
                        };
                        elems.push(Some((pat, Some((**value).clone()))));
                    }
                    ArrayElem::Single(other @ (JsExpr::Member { .. } | JsExpr::Index { .. })) => {
                        elems.push(Some((BindingPattern::Target(Box::new(other.clone())), None)));
                    }
                    ArrayElem::Single(other) => {
                        let pat = expr_to_destructure_pattern(other)?;
                        elems.push(Some((pat, None)));
                    }
                    _ => return None,
                }
            }
            Some(BindingPattern::Array(elems, rest))
        }
        JsExpr::Object(props) => {
            let mut fields = Vec::new();
            let mut rest = None;
            for p in props {
                match p {
                    PropDef::Spread(JsExpr::Ident(rname)) => {
                        rest = Some(rname.clone());
                        break;
                    }
                    PropDef::KeyVal { key, val, .. } => match val {
                        JsExpr::Ident(vname) => {
                            fields.push((key.clone(), BindingPattern::Ident(vname.clone()), None));
                        }
                        JsExpr::Member { .. } | JsExpr::Index { .. } => {
                            fields.push((
                                key.clone(),
                                BindingPattern::Target(Box::new(val.clone())),
                                None,
                            ));
                        }
                        JsExpr::Assign {
                            op: JsAssignOp::Assign,
                            target,
                            value,
                        } => {
                            let pat = match &**target {
                                JsExpr::Ident(vname) => BindingPattern::Ident(vname.clone()),
                                JsExpr::Member { .. } | JsExpr::Index { .. } => {
                                    BindingPattern::Target(target.clone())
                                }
                                other => expr_to_destructure_pattern(other)?,
                            };
                            fields.push((key.clone(), pat, Some((**value).clone())));
                        }
                        other => {
                            let pat = expr_to_destructure_pattern(other)?;
                            fields.push((key.clone(), pat, None));
                        }
                    },
                    _ => return None,
                }
            }
            Some(BindingPattern::Object(fields, rest))
        }
        _ => None,
    }
}
