//! Pure-Rust XPath 1.0 lexer and recursive-descent parser.

use super::ast::{Axis, BinaryOp, Expr, NodeTest, Step, XPathError};

const MAX_PARSE_DEPTH: usize = 128;
const MAX_TOKENS: usize = 65_536;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    DotDot,
    At,
    Comma,
    ColonColon,
    Slash,
    SlashSlash,
    Pipe,
    Plus,
    Minus,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
    /// `*` as multiplication operator (in operator context).
    Mul,
    /// `*` as wildcard NameTest (in operand context).
    Star,
    /// `and`, `or`, `div`, `mod` in operator context.
    And,
    Or,
    Div,
    Mod,
    /// `prefix:*`
    PrefixWildcard(String),
    /// `local` or `prefix:local`
    Name {
        prefix: Option<String>,
        local: String,
    },
    /// String literal (`'...'` or `"..."`).
    Literal(String),
    /// Numeric literal.
    Number(f64),
    /// `$name` (rejected by parser as unsupported in DOM XPath).
    Variable(String),
}

impl Token {
    /// Returns `true` if a following `*` / `and` / `or` / `div` / `mod` is an operand
    /// (i.e. NOT an operator) per XPath 1.0 §3.7 lexical disambiguation.
    fn expects_operand(&self) -> bool {
        matches!(
            self,
            Token::At
                | Token::ColonColon
                | Token::LParen
                | Token::LBracket
                | Token::Comma
                | Token::Slash
                | Token::SlashSlash
                | Token::Pipe
                | Token::Plus
                | Token::Minus
                | Token::Eq
                | Token::Neq
                | Token::Lt
                | Token::Le
                | Token::Gt
                | Token::Ge
                | Token::Mul
                | Token::And
                | Token::Or
                | Token::Div
                | Token::Mod
        )
    }
}

fn is_xpath_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn is_ncname_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && (c.is_alphabetic() || c == '_'))
}

fn is_ncname_char(c: char) -> bool {
    is_ncname_start(c)
        || c.is_ascii_digit()
        || matches!(c, '.' | '-')
        || (!c.is_ascii() && c.is_alphanumeric())
}

fn tokenize(input: &str) -> Result<Vec<Token>, XPathError> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens: Vec<Token> = Vec::new();

    while i < len {
        // Skip XPath whitespace
        if bytes[i] <= b' ' {
            if matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
                continue;
            }
            return Err(XPathError::Syntax(format!(
                "Unexpected control character 0x{:02x} in XPath expression",
                bytes[i]
            )));
        }

        if tokens.len() >= MAX_TOKENS {
            return Err(XPathError::Limit(String::from(
                "XPath expression token limit exceeded",
            )));
        }

        let operator_context = tokens.last().is_some_and(|prev| !prev.expects_operand());

        let b = bytes[i];
        match b {
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            b']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            b'@' => {
                tokens.push(Token::At);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'|' => {
                tokens.push(Token::Pipe);
                i += 1;
            }
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'=' => {
                tokens.push(Token::Eq);
                i += 1;
            }
            b'!' => {
                if i + 1 < len && bytes[i + 1] == b'=' {
                    tokens.push(Token::Neq);
                    i += 2;
                } else {
                    return Err(XPathError::Syntax(String::from(
                        "Unexpected '!' in XPath expression",
                    )));
                }
            }
            b'<' => {
                if i + 1 < len && bytes[i + 1] == b'=' {
                    tokens.push(Token::Le);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < len && bytes[i + 1] == b'=' {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            b'/' => {
                if i + 1 < len && bytes[i + 1] == b'/' {
                    tokens.push(Token::SlashSlash);
                    i += 2;
                } else {
                    tokens.push(Token::Slash);
                    i += 1;
                }
            }
            b':' => {
                if i + 1 < len && bytes[i + 1] == b':' {
                    tokens.push(Token::ColonColon);
                    i += 2;
                } else {
                    return Err(XPathError::Syntax(String::from(
                        "Unexpected ':' in XPath expression",
                    )));
                }
            }
            b'*' => {
                if operator_context {
                    tokens.push(Token::Mul);
                } else {
                    tokens.push(Token::Star);
                }
                i += 1;
            }
            b'\'' | b'"' => {
                let quote = b;
                i += 1;
                let start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                if i >= len {
                    return Err(XPathError::Syntax(String::from(
                        "Unterminated string literal in XPath expression",
                    )));
                }
                tokens.push(Token::Literal(input[start..i].to_owned()));
                i += 1;
            }
            b'.' => {
                if i + 1 < len && bytes[i + 1] == b'.' {
                    tokens.push(Token::DotDot);
                    i += 2;
                } else if i + 1 < len && bytes[i + 1].is_ascii_digit() {
                    let start = i;
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    let num = input[start..i].parse::<f64>().map_err(|_| {
                        XPathError::Syntax(format!("Invalid number '{}'", &input[start..i]))
                    })?;
                    tokens.push(Token::Number(num));
                } else {
                    tokens.push(Token::Dot);
                    i += 1;
                }
            }
            b'0'..=b'9' => {
                let start = i;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < len && bytes[i] == b'.' {
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let num = input[start..i].parse::<f64>().map_err(|_| {
                    XPathError::Syntax(format!("Invalid number '{}'", &input[start..i]))
                })?;
                tokens.push(Token::Number(num));
            }
            b'$' => {
                i += 1;
                let (prefix, local, next_i) = scan_qname(input, i)?;
                i = next_i;
                let full = match prefix {
                    Some(p) => format!("{p}:{local}"),
                    None => local,
                };
                tokens.push(Token::Variable(full));
            }
            _ => {
                let ch = input[i..].chars().next().ok_or_else(|| {
                    XPathError::Syntax(String::from("Unexpected end of XPath expression"))
                })?;
                if is_xpath_ws(ch) {
                    i += ch.len_utf8();
                    continue;
                }
                if !is_ncname_start(ch) {
                    return Err(XPathError::Syntax(format!(
                        "Unexpected character '{ch}' in XPath expression"
                    )));
                }
                let start = i;
                i += ch.len_utf8();
                while i < len {
                    let c = input[i..].chars().next().unwrap();
                    if is_ncname_char(c) {
                        i += c.len_utf8();
                    } else {
                        break;
                    }
                }
                let name = &input[start..i];
                if operator_context {
                    let op = match name {
                        "and" => Token::And,
                        "or" => Token::Or,
                        "div" => Token::Div,
                        "mod" => Token::Mod,
                        _ => {
                            return Err(XPathError::Syntax(format!(
                                "Unexpected token '{name}' where operator was expected"
                            )));
                        }
                    };
                    tokens.push(op);
                    continue;
                }

                // Check for QName (`prefix:local`) or `prefix:*`, but NOT `axis::`!
                if i < len && bytes[i] == b':' && (i + 1 >= len || bytes[i + 1] != b':') {
                    i += 1; // consume ':'
                    if i < len && bytes[i] == b'*' {
                        i += 1;
                        tokens.push(Token::PrefixWildcard(name.to_owned()));
                    } else {
                        let local_start = i;
                        let Some(c0) = input[i..].chars().next() else {
                            return Err(XPathError::Syntax(String::from(
                                "Expected local name after ':'",
                            )));
                        };
                        if !is_ncname_start(c0) {
                            return Err(XPathError::Syntax(format!(
                                "Invalid local name after '{name}:'"
                            )));
                        }
                        i += c0.len_utf8();
                        while i < len {
                            let c = input[i..].chars().next().unwrap();
                            if is_ncname_char(c) {
                                i += c.len_utf8();
                            } else {
                                break;
                            }
                        }
                        tokens.push(Token::Name {
                            prefix: Some(name.to_owned()),
                            local: input[local_start..i].to_owned(),
                        });
                    }
                } else {
                    tokens.push(Token::Name {
                        prefix: None,
                        local: name.to_owned(),
                    });
                }
            }
        }
    }

    Ok(tokens)
}

fn scan_qname(input: &str, mut i: usize) -> Result<(Option<String>, String, usize), XPathError> {
    let len = input.len();
    let Some(c0) = input[i..].chars().next() else {
        return Err(XPathError::Syntax(String::from("Expected variable name after '$'")));
    };
    if !is_ncname_start(c0) {
        return Err(XPathError::Syntax(String::from("Invalid variable name after '$'")));
    }
    let start = i;
    i += c0.len_utf8();
    while i < len {
        let c = input[i..].chars().next().unwrap();
        if is_ncname_char(c) {
            i += c.len_utf8();
        } else {
            break;
        }
    }
    let first = input[start..i].to_owned();
    if i < len && input.as_bytes()[i] == b':' {
        i += 1;
        let Some(c1) = input[i..].chars().next() else {
            return Err(XPathError::Syntax(String::from("Expected local name after ':'")));
        };
        if !is_ncname_start(c1) {
            return Err(XPathError::Syntax(String::from("Invalid local name after ':'")));
        }
        let lstart = i;
        i += c1.len_utf8();
        while i < len {
            let c = input[i..].chars().next().unwrap();
            if is_ncname_char(c) {
                i += c.len_utf8();
            } else {
                break;
            }
        }
        Ok((Some(first), input[lstart..i].to_owned(), i))
    } else {
        Ok((None, first, i))
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_n(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn next(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn enter(&mut self) -> Result<(), XPathError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH || ferrum_platform::stack_is_low() {
            return Err(XPathError::Syntax(String::from(
                "XPath expression nesting depth limit exceeded",
            )));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn parse_expr(&mut self) -> Result<Expr, XPathError> {
        self.enter()?;
        let res = self.parse_or();
        self.leave();
        res
    }

    fn parse_or(&mut self) -> Result<Expr, XPathError> {
        let mut lhs = self.parse_and()?;
        let mut chain = 0usize;
        while matches!(self.peek(), Some(Token::Or)) {
            self.pos += 1;
            if let Err(e) = self.enter() {
                self.depth -= chain;
                return Err(e);
            }
            chain += 1;
            let rhs = match self.parse_and() {
                Ok(r) => r,
                Err(e) => {
                    self.depth -= chain;
                    return Err(e);
                }
            };
            lhs = Expr::Binary {
                op: BinaryOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.depth -= chain;
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, XPathError> {
        let mut lhs = self.parse_equality()?;
        let mut chain = 0usize;
        while matches!(self.peek(), Some(Token::And)) {
            self.pos += 1;
            if let Err(e) = self.enter() {
                self.depth -= chain;
                return Err(e);
            }
            chain += 1;
            let rhs = match self.parse_equality() {
                Ok(r) => r,
                Err(e) => {
                    self.depth -= chain;
                    return Err(e);
                }
            };
            lhs = Expr::Binary {
                op: BinaryOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.depth -= chain;
        Ok(lhs)
    }

    fn parse_equality(&mut self) -> Result<Expr, XPathError> {
        let mut lhs = self.parse_relational()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Eq) => BinaryOp::Eq,
                Some(Token::Neq) => BinaryOp::Neq,
                _ => break,
            };
            self.pos += 1;
            if let Err(e) = self.enter() {
                self.depth -= chain;
                return Err(e);
            }
            chain += 1;
            let rhs = match self.parse_relational() {
                Ok(r) => r,
                Err(e) => {
                    self.depth -= chain;
                    return Err(e);
                }
            };
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.depth -= chain;
        Ok(lhs)
    }

    fn parse_relational(&mut self) -> Result<Expr, XPathError> {
        let mut lhs = self.parse_additive()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Lt) => BinaryOp::Lt,
                Some(Token::Le) => BinaryOp::Le,
                Some(Token::Gt) => BinaryOp::Gt,
                Some(Token::Ge) => BinaryOp::Ge,
                _ => break,
            };
            self.pos += 1;
            if let Err(e) = self.enter() {
                self.depth -= chain;
                return Err(e);
            }
            chain += 1;
            let rhs = match self.parse_additive() {
                Ok(r) => r,
                Err(e) => {
                    self.depth -= chain;
                    return Err(e);
                }
            };
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.depth -= chain;
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<Expr, XPathError> {
        let mut lhs = self.parse_multiplicative()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinaryOp::Add,
                Some(Token::Minus) => BinaryOp::Sub,
                _ => break,
            };
            self.pos += 1;
            if let Err(e) = self.enter() {
                self.depth -= chain;
                return Err(e);
            }
            chain += 1;
            let rhs = match self.parse_multiplicative() {
                Ok(r) => r,
                Err(e) => {
                    self.depth -= chain;
                    return Err(e);
                }
            };
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.depth -= chain;
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, XPathError> {
        let mut lhs = self.parse_unary()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Mul) => BinaryOp::Mul,
                Some(Token::Div) => BinaryOp::Div,
                Some(Token::Mod) => BinaryOp::Mod,
                _ => break,
            };
            self.pos += 1;
            if let Err(e) = self.enter() {
                self.depth -= chain;
                return Err(e);
            }
            chain += 1;
            let rhs = match self.parse_unary() {
                Ok(r) => r,
                Err(e) => {
                    self.depth -= chain;
                    return Err(e);
                }
            };
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.depth -= chain;
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, XPathError> {
        if matches!(self.peek(), Some(Token::Minus)) {
            self.pos += 1;
            self.enter()?;
            let inner = self.parse_unary();
            self.leave();
            return Ok(Expr::Neg(Box::new(inner?)));
        }
        self.parse_union()
    }

    fn parse_union(&mut self) -> Result<Expr, XPathError> {
        let mut lhs = self.parse_path()?;
        let mut chain = 0usize;
        while matches!(self.peek(), Some(Token::Pipe)) {
            self.pos += 1;
            if let Err(e) = self.enter() {
                self.depth -= chain;
                return Err(e);
            }
            chain += 1;
            let rhs = match self.parse_path() {
                Ok(r) => r,
                Err(e) => {
                    self.depth -= chain;
                    return Err(e);
                }
            };
            lhs = Expr::Union(Box::new(lhs), Box::new(rhs));
        }
        self.depth -= chain;
        Ok(lhs)
    }

    fn is_primary_start(&self) -> bool {
        match self.peek() {
            Some(Token::LParen | Token::Literal(_) | Token::Number(_) | Token::Variable(_)) => true,
            Some(Token::Name { prefix, local }) => {
                if !matches!(self.peek_n(1), Some(Token::LParen)) {
                    return false;
                }
                // `node()`, `text()`, `comment()`, `processing-instruction()` without prefix are NodeTypes, not FunctionCalls
                if prefix.is_none()
                    && matches!(
                        local.as_str(),
                        "node" | "text" | "comment" | "processing-instruction"
                    )
                {
                    return false;
                }
                true
            }
            _ => false,
        }
    }

    fn is_step_start(&self) -> bool {
        matches!(
            self.peek(),
            Some(
                Token::Dot
                    | Token::DotDot
                    | Token::At
                    | Token::Star
                    | Token::PrefixWildcard(_)
                    | Token::Name { .. }
            )
        )
    }

    fn parse_path(&mut self) -> Result<Expr, XPathError> {
        if self.is_primary_start() {
            let base = self.parse_primary()?;
            let predicates = self.parse_predicates()?;
            let mut steps = Vec::new();
            if matches!(self.peek(), Some(Token::Slash | Token::SlashSlash)) {
                self.parse_relative_path_tail(&mut steps)?;
            }
            if predicates.is_empty() && steps.is_empty() {
                return Ok(base);
            }
            self.enter()?;
            self.leave();
            return Ok(Expr::FilterPath {
                base: Box::new(base),
                predicates,
                steps,
            });
        }
        self.parse_location_path()
    }

    fn parse_primary(&mut self) -> Result<Expr, XPathError> {
        match self.next() {
            Some(Token::LParen) => {
                let expr = self.parse_expr()?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err(XPathError::Syntax(String::from(
                        "Expected ')' in XPath expression",
                    )));
                }
                Ok(expr)
            }
            Some(Token::Literal(s)) => Ok(Expr::Literal(s)),
            Some(Token::Number(n)) => Ok(Expr::Number(n)),
            Some(Token::Variable(name)) => Err(XPathError::Syntax(format!(
                "Variable reference '${name}' is not supported in DOM XPath"
            ))),
            Some(Token::Name { prefix, local }) => {
                if !matches!(self.next(), Some(Token::LParen)) {
                    return Err(XPathError::Syntax(String::from(
                        "Expected '(' in function call",
                    )));
                }
                let mut args = Vec::new();
                if !matches!(self.peek(), Some(Token::RParen)) {
                    loop {
                        args.push(self.parse_expr()?);
                        if matches!(self.peek(), Some(Token::Comma)) {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                }
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err(XPathError::Syntax(String::from(
                        "Expected ')' after function arguments",
                    )));
                }
                validate_core_function(prefix.as_deref(), &local, args.len())?;
                Ok(Expr::FunctionCall {
                    prefix,
                    name: local,
                    args,
                })
            }
            _ => Err(XPathError::Syntax(String::from(
                "Unexpected token in XPath primary expression",
            ))),
        }
    }

    fn parse_location_path(&mut self) -> Result<Expr, XPathError> {
        let mut steps = Vec::new();
        let absolute = match self.peek() {
            Some(Token::Slash) => {
                self.pos += 1;
                if self.is_step_start() {
                    steps.push(self.parse_step()?);
                    self.parse_relative_path_tail(&mut steps)?;
                }
                true
            }
            Some(Token::SlashSlash) => {
                self.pos += 1;
                steps.push(descendant_or_self_step());
                steps.push(self.parse_step()?);
                self.parse_relative_path_tail(&mut steps)?;
                true
            }
            _ => {
                steps.push(self.parse_step()?);
                self.parse_relative_path_tail(&mut steps)?;
                false
            }
        };
        Ok(Expr::LocationPath { absolute, steps })
    }

    fn parse_relative_path_tail(&mut self, steps: &mut Vec<Step>) -> Result<(), XPathError> {
        loop {
            match self.peek() {
                Some(Token::Slash) => {
                    self.pos += 1;
                    steps.push(self.parse_step()?);
                }
                Some(Token::SlashSlash) => {
                    self.pos += 1;
                    steps.push(descendant_or_self_step());
                    steps.push(self.parse_step()?);
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn parse_step(&mut self) -> Result<Step, XPathError> {
        match self.peek() {
            Some(Token::Dot) => {
                self.pos += 1;
                Ok(Step {
                    axis: Axis::SelfAxis,
                    test: NodeTest::AnyNode,
                    predicates: Vec::new(),
                })
            }
            Some(Token::DotDot) => {
                self.pos += 1;
                Ok(Step {
                    axis: Axis::Parent,
                    test: NodeTest::AnyNode,
                    predicates: Vec::new(),
                })
            }
            _ => {
                let axis = match self.peek() {
                    Some(Token::At) => {
                        self.pos += 1;
                        Axis::Attribute
                    }
                    Some(Token::Name {
                        prefix: None,
                        local,
                    }) if matches!(self.peek_n(1), Some(Token::ColonColon)) => {
                        let axis_name = local.clone();
                        let ax = Axis::from_name(&axis_name).ok_or_else(|| {
                            XPathError::Syntax(format!("Unknown XPath axis '{axis_name}'"))
                        })?;
                        self.pos += 2;
                        ax
                    }
                    _ => Axis::Child,
                };
                let test = self.parse_node_test()?;
                let predicates = self.parse_predicates()?;
                Ok(Step {
                    axis,
                    test,
                    predicates,
                })
            }
        }
    }

    fn parse_node_test(&mut self) -> Result<NodeTest, XPathError> {
        match self.next() {
            Some(Token::Star) => Ok(NodeTest::Wildcard),
            Some(Token::PrefixWildcard(p)) => Ok(NodeTest::PrefixWildcard(p)),
            Some(Token::Name { prefix, local }) => {
                if prefix.is_none() && matches!(self.peek(), Some(Token::LParen)) {
                    self.pos += 1; // consume '('
                    let test = match local.as_str() {
                        "node" => NodeTest::AnyNode,
                        "text" => NodeTest::Text,
                        "comment" => NodeTest::Comment,
                        "processing-instruction" => {
                            let target = if let Some(Token::Literal(lit)) = self.peek() {
                                let s = lit.clone();
                                self.pos += 1;
                                Some(s)
                            } else {
                                None
                            };
                            NodeTest::ProcessingInstruction(target)
                        }
                        _ => {
                            return Err(XPathError::Syntax(format!(
                                "Unknown node test '{local}()'"
                            )));
                        }
                    };
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return Err(XPathError::Syntax(format!(
                            "Expected ')' in node test '{local}()'"
                        )));
                    }
                    Ok(test)
                } else {
                    Ok(NodeTest::Name { prefix, local })
                }
            }
            _ => Err(XPathError::Syntax(String::from(
                "Expected node test in XPath step",
            ))),
        }
    }

    fn parse_predicates(&mut self) -> Result<Vec<Expr>, XPathError> {
        let mut preds = Vec::new();
        while matches!(self.peek(), Some(Token::LBracket)) {
            self.pos += 1;
            preds.push(self.parse_expr()?);
            if !matches!(self.next(), Some(Token::RBracket)) {
                return Err(XPathError::Syntax(String::from(
                    "Expected ']' after XPath predicate",
                )));
            }
        }
        Ok(preds)
    }
}

fn validate_core_function(prefix: Option<&str>, name: &str, argc: usize) -> Result<(), XPathError> {
    if let Some(p) = prefix {
        return Err(XPathError::Syntax(format!(
            "Unsupported namespaced XPath function '{p}:{name}()'"
        )));
    }
    let (min, max) = match name {
        "last" | "position" | "true" | "false" => (0, 0),
        "local-name" | "namespace-uri" | "name" | "string" | "string-length"
        | "normalize-space" | "number" => (0, 1),
        "count" | "id" | "boolean" | "not" | "lang" | "sum" | "floor" | "ceiling" | "round" => {
            (1, 1)
        }
        "starts-with" | "contains" | "substring-before" | "substring-after" => (2, 2),
        "substring" => (2, 3),
        "translate" => (3, 3),
        "concat" => (2, usize::MAX),
        _ => {
            return Err(XPathError::Syntax(format!(
                "Unknown XPath function '{name}()'"
            )));
        }
    };
    if argc < min || argc > max {
        return Err(XPathError::Syntax(format!(
            "Invalid number of arguments for XPath function '{name}()': got {argc}"
        )));
    }
    Ok(())
}

fn descendant_or_self_step() -> Step {
    Step {
        axis: Axis::DescendantOrSelf,
        test: NodeTest::AnyNode,
        predicates: Vec::new(),
    }
}

/// Parses an XPath 1.0 expression string into an AST.
pub(crate) fn parse(input: &str) -> Result<Expr, XPathError> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err(XPathError::Syntax(String::from("Empty XPath expression")));
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_expr()?;
    if parser.pos < parser.tokens.len() {
        return Err(XPathError::Syntax(String::from(
            "Unexpected trailing tokens in XPath expression",
        )));
    }
    Ok(expr)
}
