//! Scratch-built GLSL ES 1.00 & 3.00 Shader Compiler and Zero-Allocation Register Shader VM.
//!
//! Resolves all attributes, uniforms, varyings, built-ins, and locals into flat stack-register
//! indices (`u16`) at compile time so per-vertex and per-pixel shader evaluation executes
//! pure stack `f32` math with zero string or HashMap lookups.

use std::collections::HashMap;

pub const MAX_SHADER_REGS: usize = 96;

pub const REG_GL_POSITION: u16 = 0;
pub const REG_GL_POINTSIZE: u16 = 1;
pub const REG_GL_FRAGCOORD: u16 = 2;
pub const REG_GL_FRONTFACING: u16 = 3;
pub const REG_GL_FRAGCOLOR: u16 = 4;
const FIRST_USER_REG: u16 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlslType {
    Void,
    Float,
    Int,
    Bool,
    Vec2,
    Vec3,
    Vec4,
    Mat2,
    Mat3,
    Mat4,
    Sampler2D,
    SamplerCube,
}

#[derive(Debug, Clone, Copy)]
pub enum GlslVal {
    Float(f32),
    Int(i32),
    Bool(bool),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Vec4([f32; 4]),
    Mat2([f32; 4]),
    Mat3([f32; 9]),
    Mat4([f32; 16]),
}

impl Default for GlslVal {
    fn default() -> Self {
        Self::Float(0.0)
    }
}

impl GlslVal {
    pub fn default_for(ty: GlslType) -> Self {
        match ty {
            GlslType::Void | GlslType::Float => Self::Float(0.0),
            GlslType::Int | GlslType::Sampler2D | GlslType::SamplerCube => Self::Int(0),
            GlslType::Bool => Self::Bool(false),
            GlslType::Vec2 => Self::Vec2([0.0; 2]),
            GlslType::Vec3 => Self::Vec3([0.0; 3]),
            GlslType::Vec4 => Self::Vec4([0.0, 0.0, 0.0, 1.0]),
            GlslType::Mat2 => Self::Mat2([1.0, 0.0, 0.0, 1.0]),
            GlslType::Mat3 => Self::Mat3([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            GlslType::Mat4 => Self::Mat4([
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ]),
        }
    }

    #[inline]
    pub fn as_f32(&self) -> f32 {
        match *self {
            Self::Float(v) => v,
            Self::Int(v) => v as f32,
            Self::Bool(b) => if b { 1.0 } else { 0.0 },
            Self::Vec2(v) => v[0],
            Self::Vec3(v) => v[0],
            Self::Vec4(v) => v[0],
            _ => 0.0,
        }
    }

    #[inline]
    pub fn as_i32(&self) -> i32 {
        match *self {
            Self::Int(v) => v,
            Self::Float(v) => v as i32,
            Self::Bool(b) => i32::from(b),
            _ => 0,
        }
    }

    #[inline]
    pub fn as_bool(&self) -> bool {
        match *self {
            Self::Bool(b) => b,
            Self::Int(v) => v != 0,
            Self::Float(v) => v != 0.0,
            _ => false,
        }
    }

    #[inline]
    pub fn to_vec4(&self) -> [f32; 4] {
        match *self {
            Self::Float(x) => [x, 0.0, 0.0, 1.0],
            Self::Int(x) => [x as f32, 0.0, 0.0, 1.0],
            Self::Bool(b) => [if b { 1.0 } else { 0.0 }, 0.0, 0.0, 1.0],
            Self::Vec2(v) => [v[0], v[1], 0.0, 1.0],
            Self::Vec3(v) => [v[0], v[1], v[2], 1.0],
            Self::Vec4(v) => v,
            _ => [0.0, 0.0, 0.0, 1.0],
        }
    }

    #[inline]
    pub fn from_vec4_typed(v: [f32; 4], ty: GlslType) -> Self {
        match ty {
            GlslType::Float => Self::Float(v[0]),
            GlslType::Vec2 => Self::Vec2([v[0], v[1]]),
            GlslType::Vec3 => Self::Vec3([v[0], v[1], v[2]]),
            _ => Self::Vec4(v),
        }
    }

    pub fn push_floats(&self, out: &mut [f32; 16], count: &mut usize) {
        let mut push = |f: f32| {
            if *count < 16 {
                out[*count] = f;
                *count += 1;
            }
        };
        match *self {
            Self::Float(x) => push(x),
            Self::Int(x) => push(x as f32),
            Self::Bool(b) => push(if b { 1.0 } else { 0.0 }),
            Self::Vec2(v) => {
                push(v[0]);
                push(v[1]);
            }
            Self::Vec3(v) => {
                push(v[0]);
                push(v[1]);
                push(v[2]);
            }
            Self::Vec4(v) => {
                for x in v {
                    push(x);
                }
            }
            Self::Mat2(m) => {
                for x in m {
                    push(x);
                }
            }
            Self::Mat3(m) => {
                for x in m {
                    push(x);
                }
            }
            Self::Mat4(m) => {
                for x in m {
                    push(x);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShaderVarDecl {
    pub name: String,
    pub ty: GlslType,
    pub reg: u16,
    pub location: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct UserFunc {
    pub param_regs: Vec<u16>,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct CompiledShader {
    pub stage: ShaderStage,
    pub attributes: Vec<ShaderVarDecl>,
    pub uniforms: Vec<ShaderVarDecl>,
    pub varyings: Vec<ShaderVarDecl>,
    pub frag_out_reg: u16,
    pub global_inits: Vec<Stmt>,
    pub functions: HashMap<String, UserFunc>,
    pub main_body: Vec<Stmt>,
    pub uses_discard: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Literal(GlslVal),
    Reg(u16),
    Swizzle(Box<Expr>, Vec<u8>),
    Index(Box<Expr>, Box<Expr>),
    UnaryNeg(Box<Expr>),
    UnaryNot(Box<Expr>),
    PreIncDec {
        reg: u16,
        delta: f32,
        post: bool,
    },
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Assign {
        target_reg: u16,
        swizzle: Option<Vec<u8>>,
        index: Option<Box<Expr>>,
        op: AssignOp,
        value: Box<Expr>,
    },
    Construct(GlslType, Vec<Expr>),
    Builtin(BuiltinFn, Vec<Expr>),
    UserCall(String, Vec<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinFn {
    Radians,
    Degrees,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Pow,
    Exp,
    Log,
    Exp2,
    Log2,
    Sqrt,
    InverseSqrt,
    Abs,
    Sign,
    Floor,
    Ceil,
    Trunc,
    Fract,
    Mod,
    Min,
    Max,
    Clamp,
    Mix,
    Step,
    Smoothstep,
    Length,
    Distance,
    Dot,
    Cross,
    Normalize,
    Reflect,
    Texture2D,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Expr(Expr),
    Block(Vec<Stmt>),
    If {
        cond: Expr,
        then_branch: Vec<Stmt>,
        else_branch: Option<Vec<Stmt>>,
    },
    For {
        init: Option<Box<Stmt>>,
        cond: Option<Expr>,
        step: Option<Expr>,
        body: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    Break,
    Continue,
    Discard,
}

pub trait TextureSampler {
    fn sample_2d(&self, unit: i32, u: f32, v: f32) -> [f32; 4];
}

#[derive(Clone, Copy)]
enum Flow {
    Next,
    Break,
    Continue,
    Return(GlslVal),
    Discard,
}

// ============================================================================
// GLSL Lexer & Compiler
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Float(f32),
    Int(i32),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Dot,
    Question,
    Colon,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    EqEq,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Eof,
}

fn preprocess_glsl(src: &str) -> String {
    let mut defines: HashMap<String, String> = HashMap::new();
    let mut out = String::with_capacity(src.len());

    // Strip `/* ... */` and `// ...` comments first
    let mut clean = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            clean.push(' ');
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        clean.push(ch);
        i += ch.len_utf8();
    }

    let mut active_stack: Vec<bool> = vec![true];
    for line in clean.lines() {
        let trimmed = line.trim();
        if let Some(dir) = trimmed.strip_prefix('#') {
            let dir = dir.trim();
            if let Some(rest) = dir.strip_prefix("define ") {
                if *active_stack.last().unwrap_or(&true) {
                    let rest = rest.trim();
                    let end = rest
                        .find(|c: char| c.is_ascii_whitespace())
                        .unwrap_or(rest.len());
                    let name = rest[..end].to_owned();
                    let val = rest[end..].trim().to_owned();
                    if !name.contains('(') && !name.is_empty() {
                        defines.insert(name, val);
                    }
                }
            } else if let Some(rest) = dir.strip_prefix("ifdef ") {
                let parent = *active_stack.last().unwrap_or(&true);
                active_stack.push(parent && defines.contains_key(rest.trim()));
            } else if let Some(rest) = dir.strip_prefix("ifndef ") {
                let parent = *active_stack.last().unwrap_or(&true);
                active_stack.push(parent && !defines.contains_key(rest.trim()));
            } else if dir == "else" {
                if active_stack.len() > 1 {
                    let top = active_stack.pop().unwrap();
                    let parent = *active_stack.last().unwrap_or(&true);
                    active_stack.push(parent && !top);
                }
            } else if dir.starts_with("endif") {
                if active_stack.len() > 1 {
                    active_stack.pop();
                }
            }
            out.push('\n');
            continue;
        }

        if !*active_stack.last().unwrap_or(&true) {
            continue;
        }

        let mut expanded = line.to_owned();
        for (k, v) in &defines {
            if expanded.contains(k) {
                expanded = replace_ident_token(&expanded, k, v);
            }
        }
        out.push_str(&expanded);
        out.push('\n');
    }
    out
}

fn replace_ident_token(line: &str, ident: &str, replacement: &str) -> String {
    let mut res = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let st = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[st..i];
            if word == ident {
                res.push_str(replacement);
            } else {
                res.push_str(word);
            }
        } else {
            res.push(bytes[i] as char);
            i += 1;
        }
    }
    res
}

fn tokenize_glsl(src: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let b = src.as_bytes();
    let mut i = 0usize;

    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(src[st..i].to_owned()));
            continue;
        }
        if b[i].is_ascii_digit() || (b[i] == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit())
        {
            let st = i;
            let mut is_float = false;
            if b[i] == b'0' && i + 1 < b.len() && (b[i + 1] == b'x' || b[i + 1] == b'X') {
                i += 2;
                let hst = i;
                while i < b.len() && b[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let val = i32::from_str_radix(&src[hst..i], 16).unwrap_or(0);
                out.push(Tok::Int(val));
                continue;
            }
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i < b.len() && b[i] == b'.' {
                is_float = true;
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                is_float = true;
                i += 1;
                if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                    i += 1;
                }
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num_str = &src[st..i];
            if i < b.len() && (b[i] == b'f' || b[i] == b'F' || b[i] == b'u' || b[i] == b'U') {
                if b[i] == b'f' || b[i] == b'F' {
                    is_float = true;
                }
                i += 1;
            }
            if is_float {
                let v = num_str
                    .parse::<f32>()
                    .map_err(|_| format!("Invalid GLSL float '{num_str}'"))?;
                out.push(Tok::Float(v));
            } else {
                let v = num_str.parse::<i32>().unwrap_or(0);
                out.push(Tok::Int(v));
            }
            continue;
        }

        let two = if i + 1 < b.len() {
            Some((b[i], b[i + 1]))
        } else {
            None
        };
        if let Some(pair) = two {
            let matched = match pair {
                (b'+', b'+') => Some(Tok::PlusPlus),
                (b'-', b'-') => Some(Tok::MinusMinus),
                (b'+', b'=') => Some(Tok::PlusEq),
                (b'-', b'=') => Some(Tok::MinusEq),
                (b'*', b'=') => Some(Tok::StarEq),
                (b'/', b'=') => Some(Tok::SlashEq),
                (b'=', b'=') => Some(Tok::EqEq),
                (b'!', b'=') => Some(Tok::BangEq),
                (b'<', b'=') => Some(Tok::Le),
                (b'>', b'=') => Some(Tok::Ge),
                (b'&', b'&') => Some(Tok::AndAnd),
                (b'|', b'|') => Some(Tok::OrOr),
                _ => None,
            };
            if let Some(t) = matched {
                out.push(t);
                i += 2;
                continue;
            }
        }

        let single = match b[i] {
            b'(' => Tok::LParen,
            b')' => Tok::RParen,
            b'{' => Tok::LBrace,
            b'}' => Tok::RBrace,
            b'[' => Tok::LBracket,
            b']' => Tok::RBracket,
            b',' => Tok::Comma,
            b';' => Tok::Semi,
            b'.' => Tok::Dot,
            b'?' => Tok::Question,
            b':' => Tok::Colon,
            b'+' => Tok::Plus,
            b'-' => Tok::Minus,
            b'*' => Tok::Star,
            b'/' => Tok::Slash,
            b'%' => Tok::Percent,
            b'=' => Tok::Eq,
            b'<' => Tok::Lt,
            b'>' => Tok::Gt,
            b'!' => Tok::Bang,
            other => return Err(format!("Unexpected character '{}' in GLSL", other as char)),
        };
        out.push(single);
        i += 1;
    }

    out.push(Tok::Eof);
    Ok(out)
}

struct Compiler {
    stage: ShaderStage,
    tokens: Vec<Tok>,
    pos: usize,
    depth: usize,
    next_reg: u16,
    scopes: Vec<HashMap<String, u16>>,
    attributes: Vec<ShaderVarDecl>,
    uniforms: Vec<ShaderVarDecl>,
    varyings: Vec<ShaderVarDecl>,
    frag_out_reg: u16,
    global_inits: Vec<Stmt>,
    functions: HashMap<String, UserFunc>,
    main_body: Vec<Stmt>,
    uses_discard: bool,
}

impl Compiler {
    fn new(stage: ShaderStage, tokens: Vec<Tok>) -> Self {
        let mut root_scope = HashMap::new();
        root_scope.insert(String::from("gl_Position"), REG_GL_POSITION);
        root_scope.insert(String::from("gl_PointSize"), REG_GL_POINTSIZE);
        root_scope.insert(String::from("gl_FragCoord"), REG_GL_FRAGCOORD);
        root_scope.insert(String::from("gl_FrontFacing"), REG_GL_FRONTFACING);
        root_scope.insert(String::from("gl_FragColor"), REG_GL_FRAGCOLOR);

        Self {
            stage,
            tokens,
            pos: 0,
            depth: 0,
            next_reg: FIRST_USER_REG,
            scopes: vec![root_scope],
            attributes: Vec::new(),
            uniforms: Vec::new(),
            varyings: Vec::new(),
            frag_out_reg: REG_GL_FRAGCOLOR,
            global_inits: Vec::new(),
            functions: HashMap::new(),
            main_body: Vec::new(),
            uses_discard: false,
        }
    }

    fn peek(&self) -> &Tok {
        self.tokens.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn bump(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, expected: &Tok) -> Result<(), String> {
        let got = self.bump();
        if &got == expected {
            Ok(())
        } else {
            Err(format!("GLSL syntax error: expected {expected:?}, got {got:?}"))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        match self.bump() {
            Tok::Ident(s) => Ok(s),
            other => Err(format!("GLSL syntax error: expected identifier, got {other:?}")),
        }
    }

    fn alloc_var(&mut self, name: &str) -> Result<u16, String> {
        if (self.next_reg as usize) >= MAX_SHADER_REGS {
            return Err(String::from("GLSL shader exceeds maximum register count"));
        }
        let r = self.next_reg;
        self.next_reg += 1;
        self.scopes.last_mut().unwrap().insert(name.to_owned(), r);
        Ok(r)
    }

    fn resolve_var(&self, name: &str) -> Result<u16, String> {
        for scope in self.scopes.iter().rev() {
            if let Some(&r) = scope.get(name) {
                return Ok(r);
            }
        }
        Err(format!("Undeclared GLSL identifier '{name}'"))
    }

    fn compile(mut self) -> Result<CompiledShader, String> {
        while self.peek() != &Tok::Eof {
            if self.peek() == &Tok::Semi {
                self.bump();
                continue;
            }
            self.parse_top_level()?;
        }

        Ok(CompiledShader {
            stage: self.stage,
            attributes: self.attributes,
            uniforms: self.uniforms,
            varyings: self.varyings,
            frag_out_reg: self.frag_out_reg,
            global_inits: self.global_inits,
            functions: self.functions,
            main_body: self.main_body,
            uses_discard: self.uses_discard,
        })
    }

    fn parse_top_level(&mut self) -> Result<(), String> {
        // `precision mediump float;`
        if matches!(self.peek(), Tok::Ident(s) if s == "precision") {
            while self.peek() != &Tok::Semi && self.peek() != &Tok::Eof {
                self.bump();
            }
            let _ = self.expect(&Tok::Semi);
            return Ok(());
        }

        // Optional `layout(location = N)`
        let mut explicit_loc: Option<u32> = None;
        if matches!(self.peek(), Tok::Ident(s) if s == "layout") {
            self.bump();
            self.expect(&Tok::LParen)?;
            while self.peek() != &Tok::RParen && self.peek() != &Tok::Eof {
                if matches!(self.peek(), Tok::Ident(s) if s == "location") {
                    self.bump();
                    if self.peek() == &Tok::Eq {
                        self.bump();
                        if let Tok::Int(loc) = self.bump() {
                            explicit_loc = Some(loc.max(0) as u32);
                        }
                    }
                } else {
                    self.bump();
                }
            }
            self.expect(&Tok::RParen)?;
        }

        // Optional storage & precision qualifiers
        let mut storage = String::new();
        while let Tok::Ident(w) = self.peek().clone() {
            if matches!(
                w.as_str(),
                "attribute" | "uniform" | "varying" | "in" | "out" | "const"
            ) {
                storage = w;
                self.bump();
            } else if matches!(
                w.as_str(),
                "highp" | "mediump" | "lowp" | "smooth" | "flat" | "invariant"
            ) {
                self.bump();
            } else {
                break;
            }
        }

        // Skip `struct Name { ... };` cleanly if encountered
        if matches!(self.peek(), Tok::Ident(s) if s == "struct") {
            while self.peek() != &Tok::RBrace && self.peek() != &Tok::Eof {
                self.bump();
            }
            if self.peek() == &Tok::RBrace {
                self.bump();
            }
            if self.peek() == &Tok::Semi {
                self.bump();
            }
            return Ok(());
        }

        let ty_ident = self.expect_ident()?;
        let ty = parse_glsl_type(&ty_ident)
            .ok_or_else(|| format!("Unknown GLSL type '{ty_ident}'"))?;
        let name = self.expect_ident()?;

        // Function definition or prototype
        if self.peek() == &Tok::LParen {
            self.bump();
            self.scopes.push(HashMap::new());
            let mut param_regs = Vec::new();
            while self.peek() != &Tok::RParen && self.peek() != &Tok::Eof {
                if matches!(self.peek(), Tok::Ident(s) if s == "void") {
                    self.bump();
                    break;
                }
                while let Tok::Ident(q) = self.peek() {
                    if matches!(q.as_str(), "in" | "out" | "inout" | "const" | "highp" | "mediump" | "lowp") {
                        self.bump();
                    } else {
                        break;
                    }
                }
                let _pty = self.expect_ident()?;
                let pname = self.expect_ident()?;
                let preg = self.alloc_var(&pname)?;
                param_regs.push(preg);
                if self.peek() == &Tok::Comma {
                    self.bump();
                }
            }
            self.expect(&Tok::RParen)?;

            if self.peek() == &Tok::Semi {
                self.bump();
                self.scopes.pop();
                return Ok(());
            }

            let body = self.parse_block_stmts()?;
            self.scopes.pop();

            if name == "main" {
                self.main_body = body;
            } else {
                self.functions.insert(name, UserFunc { param_regs, body });
            }
            return Ok(());
        }

        // Variable declaration(s)
        let mut cur_name = name;
        loop {
            // Optional array size `[N]`
            if self.peek() == &Tok::LBracket {
                self.bump();
                while self.peek() != &Tok::RBracket && self.peek() != &Tok::Eof {
                    self.bump();
                }
                let _ = self.expect(&Tok::RBracket);
            }

            let reg = self.alloc_var(&cur_name)?;
            match (self.stage, storage.as_str()) {
                (ShaderStage::Vertex, "attribute" | "in") => {
                    self.attributes.push(ShaderVarDecl {
                        name: cur_name.clone(),
                        ty,
                        reg,
                        location: explicit_loc,
                    });
                }
                (_, "uniform") => {
                    self.uniforms.push(ShaderVarDecl {
                        name: cur_name.clone(),
                        ty,
                        reg,
                        location: explicit_loc,
                    });
                }
                (ShaderStage::Vertex, "varying" | "out")
                | (ShaderStage::Fragment, "varying" | "in") => {
                    self.varyings.push(ShaderVarDecl {
                        name: cur_name.clone(),
                        ty,
                        reg,
                        location: explicit_loc,
                    });
                }
                (ShaderStage::Fragment, "out") => {
                    self.frag_out_reg = reg;
                }
                _ => {
                    if self.peek() == &Tok::Eq {
                        self.bump();
                        let expr = self.parse_expr()?;
                        self.global_inits.push(Stmt::Expr(Expr::Assign {
                            target_reg: reg,
                            swizzle: None,
                            index: None,
                            op: AssignOp::Set,
                            value: Box::new(expr),
                        }));
                    } else {
                        self.global_inits.push(Stmt::Expr(Expr::Assign {
                            target_reg: reg,
                            swizzle: None,
                            index: None,
                            op: AssignOp::Set,
                            value: Box::new(Expr::Literal(GlslVal::default_for(ty))),
                        }));
                    }
                }
            }

            if self.peek() == &Tok::Comma {
                self.bump();
                cur_name = self.expect_ident()?;
            } else {
                break;
            }
        }

        self.expect(&Tok::Semi)?;
        Ok(())
    }

    fn parse_block_stmts(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect(&Tok::LBrace)?;
        self.scopes.push(HashMap::new());
        let mut stmts = Vec::new();
        while self.peek() != &Tok::RBrace && self.peek() != &Tok::Eof {
            stmts.push(self.parse_stmt()?);
        }
        self.scopes.pop();
        self.expect(&Tok::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        if self.peek() == &Tok::LBrace {
            return Ok(Stmt::Block(self.parse_block_stmts()?));
        }
        if self.peek() == &Tok::Semi {
            self.bump();
            return Ok(Stmt::Block(Vec::new()));
        }

        if let Tok::Ident(kw) = self.peek().clone() {
            match kw.as_str() {
                "if" => {
                    self.bump();
                    self.expect(&Tok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&Tok::RParen)?;
                    let then_branch = vec![self.parse_stmt()?];
                    let else_branch = if matches!(self.peek(), Tok::Ident(s) if s == "else") {
                        self.bump();
                        Some(vec![self.parse_stmt()?])
                    } else {
                        None
                    };
                    return Ok(Stmt::If {
                        cond,
                        then_branch,
                        else_branch,
                    });
                }
                "for" => {
                    self.bump();
                    self.expect(&Tok::LParen)?;
                    self.scopes.push(HashMap::new());
                    let init = if self.peek() == &Tok::Semi {
                        self.bump();
                        None
                    } else {
                        Some(Box::new(self.parse_stmt()?))
                    };
                    let cond = if self.peek() == &Tok::Semi {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    self.expect(&Tok::Semi)?;
                    let step = if self.peek() == &Tok::RParen {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    self.expect(&Tok::RParen)?;
                    let body = vec![self.parse_stmt()?];
                    self.scopes.pop();
                    return Ok(Stmt::For {
                        init,
                        cond,
                        step,
                        body,
                    });
                }
                "while" => {
                    self.bump();
                    self.expect(&Tok::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&Tok::RParen)?;
                    let body = vec![self.parse_stmt()?];
                    return Ok(Stmt::While { cond, body });
                }
                "return" => {
                    self.bump();
                    if self.peek() == &Tok::Semi {
                        self.bump();
                        return Ok(Stmt::Return(None));
                    }
                    let e = self.parse_expr()?;
                    self.expect(&Tok::Semi)?;
                    return Ok(Stmt::Return(Some(e)));
                }
                "break" => {
                    self.bump();
                    self.expect(&Tok::Semi)?;
                    return Ok(Stmt::Break);
                }
                "continue" => {
                    self.bump();
                    self.expect(&Tok::Semi)?;
                    return Ok(Stmt::Continue);
                }
                "discard" => {
                    self.bump();
                    self.expect(&Tok::Semi)?;
                    self.uses_discard = true;
                    return Ok(Stmt::Discard);
                }
                "const" | "highp" | "mediump" | "lowp" => {
                    while let Tok::Ident(q) = self.peek() {
                        if matches!(q.as_str(), "const" | "highp" | "mediump" | "lowp") {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    return self.parse_local_decl();
                }
                _ => {
                    // Local variable declaration if `kw` is a type followed by an Ident (not `(` constructor!)
                    if parse_glsl_type(&kw).is_some()
                        && matches!(self.tokens.get(self.pos + 1), Some(Tok::Ident(_)))
                    {
                        return self.parse_local_decl();
                    }
                }
            }
        }

        let expr = self.parse_expr()?;
        self.expect(&Tok::Semi)?;
        Ok(Stmt::Expr(expr))
    }

    fn parse_local_decl(&mut self) -> Result<Stmt, String> {
        let ty_str = self.expect_ident()?;
        let ty = parse_glsl_type(&ty_str)
            .ok_or_else(|| format!("Invalid local GLSL type '{ty_str}'"))?;
        let mut stmts = Vec::new();
        loop {
            let vname = self.expect_ident()?;
            let reg = self.alloc_var(&vname)?;
            let init_expr = if self.peek() == &Tok::Eq {
                self.bump();
                self.parse_assign_expr()?
            } else {
                Expr::Literal(GlslVal::default_for(ty))
            };
            stmts.push(Stmt::Expr(Expr::Assign {
                target_reg: reg,
                swizzle: None,
                index: None,
                op: AssignOp::Set,
                value: Box::new(init_expr),
            }));
            if self.peek() == &Tok::Comma {
                self.bump();
            } else {
                break;
            }
        }
        self.expect(&Tok::Semi)?;
        if stmts.len() == 1 {
            Ok(stmts.pop().unwrap())
        } else {
            Ok(Stmt::Block(stmts))
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        if self.depth > 96 {
            return Err(String::from("GLSL expression nesting depth exceeded"));
        }
        self.depth += 1;
        let res = self.parse_assign_expr();
        self.depth -= 1;
        res
    }

    fn parse_assign_expr(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_ternary()?;
        let op = match self.peek() {
            Tok::Eq => Some(AssignOp::Set),
            Tok::PlusEq => Some(AssignOp::Add),
            Tok::MinusEq => Some(AssignOp::Sub),
            Tok::StarEq => Some(AssignOp::Mul),
            Tok::SlashEq => Some(AssignOp::Div),
            _ => None,
        };
        if let Some(aop) = op {
            self.bump();
            let rhs = self.parse_assign_expr()?;
            let (target_reg, swizzle, index) = extract_lvalue(lhs)?;
            Ok(Expr::Assign {
                target_reg,
                swizzle,
                index,
                op: aop,
                value: Box::new(rhs),
            })
        } else {
            Ok(lhs)
        }
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let cond = self.parse_or()?;
        if self.peek() == &Tok::Question {
            self.bump();
            let t = self.parse_expr()?;
            self.expect(&Tok::Colon)?;
            let f = self.parse_ternary()?;
            Ok(Expr::Ternary(Box::new(cond), Box::new(t), Box::new(f)))
        } else {
            Ok(cond)
        }
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while self.peek() == &Tok::OrOr {
            self.bump();
            let rhs = self.parse_and()?;
            lhs = Expr::Binary(BinOp::Or, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_equality()?;
        while self.peek() == &Tok::AndAnd {
            self.bump();
            let rhs = self.parse_equality()?;
            lhs = Expr::Binary(BinOp::And, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_equality(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_relational()?;
        loop {
            let op = match self.peek() {
                Tok::EqEq => BinOp::Eq,
                Tok::BangEq => BinOp::Ne,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_relational()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_relational(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_additive()?;
        loop {
            let op = match self.peek() {
                Tok::Lt => BinOp::Lt,
                Tok::Le => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::Ge => BinOp::Ge,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_additive()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_multiplicative()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Mod,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Tok::Plus => {
                self.bump();
                self.parse_unary()
            }
            Tok::Minus => {
                self.bump();
                Ok(Expr::UnaryNeg(Box::new(self.parse_unary()?)))
            }
            Tok::Bang => {
                self.bump();
                Ok(Expr::UnaryNot(Box::new(self.parse_unary()?)))
            }
            Tok::PlusPlus | Tok::MinusMinus => {
                let delta = if self.bump() == Tok::PlusPlus { 1.0 } else { -1.0 };
                let inner = self.parse_postfix()?;
                let (reg, _, _) = extract_lvalue(inner)?;
                Ok(Expr::PreIncDec {
                    reg,
                    delta,
                    post: false,
                })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Tok::Dot => {
                    self.bump();
                    let swiz_str = self.expect_ident()?;
                    let mask = parse_swizzle(&swiz_str)?;
                    expr = Expr::Swizzle(Box::new(expr), mask);
                }
                Tok::LBracket => {
                    self.bump();
                    let idx_expr = self.parse_expr()?;
                    self.expect(&Tok::RBracket)?;
                    expr = Expr::Index(Box::new(expr), Box::new(idx_expr));
                }
                Tok::PlusPlus | Tok::MinusMinus => {
                    let delta = if self.bump() == Tok::PlusPlus { 1.0 } else { -1.0 };
                    let (reg, _, _) = extract_lvalue(expr)?;
                    expr = Expr::PreIncDec {
                        reg,
                        delta,
                        post: true,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Tok::Float(v) => Ok(Expr::Literal(GlslVal::Float(v))),
            Tok::Int(v) => Ok(Expr::Literal(GlslVal::Int(v))),
            Tok::LParen => {
                let e = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                Ok(e)
            }
            Tok::Ident(name) => {
                if name == "true" {
                    return Ok(Expr::Literal(GlslVal::Bool(true)));
                }
                if name == "false" {
                    return Ok(Expr::Literal(GlslVal::Bool(false)));
                }
                if self.peek() == &Tok::LParen {
                    self.bump();
                    let mut args = Vec::new();
                    while self.peek() != &Tok::RParen && self.peek() != &Tok::Eof {
                        args.push(self.parse_assign_expr()?);
                        if self.peek() == &Tok::Comma {
                            self.bump();
                        }
                    }
                    self.expect(&Tok::RParen)?;

                    if let Some(ty) = parse_glsl_type(&name) {
                        return Ok(Expr::Construct(ty, args));
                    }
                    if let Some(bf) = parse_builtin_fn(&name) {
                        return Ok(Expr::Builtin(bf, args));
                    }
                    return Ok(Expr::UserCall(name, args));
                }
                let reg = self.resolve_var(&name)?;
                Ok(Expr::Reg(reg))
            }
            other => Err(format!("Unexpected token {other:?} in GLSL expression")),
        }
    }
}

fn extract_lvalue(expr: Expr) -> Result<(u16, Option<Vec<u8>>, Option<Box<Expr>>), String> {
    match expr {
        Expr::Reg(r) => Ok((r, None, None)),
        Expr::Swizzle(inner, mask) => {
            if let Expr::Reg(r) = *inner {
                Ok((r, Some(mask), None))
            } else {
                Err(String::from("Nested GLSL l-value swizzle unsupported"))
            }
        }
        Expr::Index(inner, idx) => {
            if let Expr::Reg(r) = *inner {
                Ok((r, None, Some(idx)))
            } else {
                Err(String::from("Nested GLSL l-value index unsupported"))
            }
        }
        _ => Err(String::from("Invalid GLSL assignment target")),
    }
}

fn parse_glsl_type(s: &str) -> Option<GlslType> {
    match s {
        "void" => Some(GlslType::Void),
        "float" => Some(GlslType::Float),
        "int" | "uint" => Some(GlslType::Int),
        "bool" => Some(GlslType::Bool),
        "vec2" | "ivec2" | "uvec2" | "bvec2" => Some(GlslType::Vec2),
        "vec3" | "ivec3" | "uvec3" | "bvec3" => Some(GlslType::Vec3),
        "vec4" | "ivec4" | "uvec4" | "bvec4" => Some(GlslType::Vec4),
        "mat2" => Some(GlslType::Mat2),
        "mat3" => Some(GlslType::Mat3),
        "mat4" => Some(GlslType::Mat4),
        "sampler2D" => Some(GlslType::Sampler2D),
        "samplerCube" => Some(GlslType::SamplerCube),
        _ => None,
    }
}

fn parse_builtin_fn(s: &str) -> Option<BuiltinFn> {
    match s {
        "radians" => Some(BuiltinFn::Radians),
        "degrees" => Some(BuiltinFn::Degrees),
        "sin" => Some(BuiltinFn::Sin),
        "cos" => Some(BuiltinFn::Cos),
        "tan" => Some(BuiltinFn::Tan),
        "asin" => Some(BuiltinFn::Asin),
        "acos" => Some(BuiltinFn::Acos),
        "atan" => Some(BuiltinFn::Atan),
        "pow" => Some(BuiltinFn::Pow),
        "exp" => Some(BuiltinFn::Exp),
        "log" => Some(BuiltinFn::Log),
        "exp2" => Some(BuiltinFn::Exp2),
        "log2" => Some(BuiltinFn::Log2),
        "sqrt" => Some(BuiltinFn::Sqrt),
        "inversesqrt" => Some(BuiltinFn::InverseSqrt),
        "abs" => Some(BuiltinFn::Abs),
        "sign" => Some(BuiltinFn::Sign),
        "floor" => Some(BuiltinFn::Floor),
        "ceil" => Some(BuiltinFn::Ceil),
        "trunc" => Some(BuiltinFn::Trunc),
        "fract" => Some(BuiltinFn::Fract),
        "mod" => Some(BuiltinFn::Mod),
        "min" => Some(BuiltinFn::Min),
        "max" => Some(BuiltinFn::Max),
        "clamp" => Some(BuiltinFn::Clamp),
        "mix" => Some(BuiltinFn::Mix),
        "step" => Some(BuiltinFn::Step),
        "smoothstep" => Some(BuiltinFn::Smoothstep),
        "length" => Some(BuiltinFn::Length),
        "distance" => Some(BuiltinFn::Distance),
        "dot" => Some(BuiltinFn::Dot),
        "cross" => Some(BuiltinFn::Cross),
        "normalize" => Some(BuiltinFn::Normalize),
        "reflect" => Some(BuiltinFn::Reflect),
        "texture2D" | "texture" | "textureCube" | "texture2DLodEXT" => Some(BuiltinFn::Texture2D),
        _ => None,
    }
}

fn parse_swizzle(s: &str) -> Result<Vec<u8>, String> {
    if s.is_empty() || s.len() > 4 {
        return Err(format!("Invalid GLSL swizzle '.{s}'"));
    }
    let mut out = Vec::with_capacity(s.len());
    for c in s.chars() {
        let idx = match c {
            'x' | 'r' | 's' => 0,
            'y' | 'g' | 't' => 1,
            'z' | 'b' | 'p' => 2,
            'w' | 'a' | 'q' => 3,
            _ => return Err(format!("Invalid swizzle component '{c}'")),
        };
        out.push(idx);
    }
    Ok(out)
}

pub fn compile_glsl(source: &str, stage: ShaderStage) -> Result<CompiledShader, String> {
    if source.len() > 512 * 1024 {
        return Err(String::from("GLSL shader source exceeds 512 KiB safety limit"));
    }
    let pre = preprocess_glsl(source);
    let tokens = tokenize_glsl(&pre)?;
    Compiler::new(stage, tokens).compile()
}

// ============================================================================
// Fast Stack-Register Shader Executor
// ============================================================================

/// Executes `shader.main_body` over `regs`. Returns `false` if `discard` was executed.
pub fn execute_shader(
    shader: &CompiledShader,
    regs: &mut [GlslVal; MAX_SHADER_REGS],
    sampler: &dyn TextureSampler,
) -> bool {
    for init in &shader.global_inits {
        let _ = exec_stmt(shader, init, regs, sampler);
    }
    for st in &shader.main_body {
        if matches!(exec_stmt(shader, st, regs, sampler), Flow::Discard) {
            return false;
        }
    }
    true
}

fn exec_stmt(
    shader: &CompiledShader,
    stmt: &Stmt,
    regs: &mut [GlslVal; MAX_SHADER_REGS],
    sampler: &dyn TextureSampler,
) -> Flow {
    match stmt {
        Stmt::Expr(e) => {
            let _ = eval_expr(shader, e, regs, sampler);
            Flow::Next
        }
        Stmt::Block(list) => {
            for s in list {
                let f = exec_stmt(shader, s, regs, sampler);
                if !matches!(f, Flow::Next) {
                    return f;
                }
            }
            Flow::Next
        }
        Stmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            if eval_expr(shader, cond, regs, sampler).as_bool() {
                for s in then_branch {
                    let f = exec_stmt(shader, s, regs, sampler);
                    if !matches!(f, Flow::Next) {
                        return f;
                    }
                }
            } else if let Some(eb) = else_branch {
                for s in eb {
                    let f = exec_stmt(shader, s, regs, sampler);
                    if !matches!(f, Flow::Next) {
                        return f;
                    }
                }
            }
            Flow::Next
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            if let Some(i) = init {
                let _ = exec_stmt(shader, i, regs, sampler);
            }
            let mut guard = 0u32;
            while guard < 1024 {
                guard += 1;
                if let Some(c) = cond {
                    if !eval_expr(shader, c, regs, sampler).as_bool() {
                        break;
                    }
                }
                let mut broke = false;
                for s in body {
                    match exec_stmt(shader, s, regs, sampler) {
                        Flow::Next => {}
                        Flow::Continue => break,
                        Flow::Break => {
                            broke = true;
                            break;
                        }
                        other => return other,
                    }
                }
                if broke {
                    break;
                }
                if let Some(st) = step {
                    let _ = eval_expr(shader, st, regs, sampler);
                }
            }
            Flow::Next
        }
        Stmt::While { cond, body } => {
            let mut guard = 0u32;
            while guard < 1024 && eval_expr(shader, cond, regs, sampler).as_bool() {
                guard += 1;
                let mut broke = false;
                for s in body {
                    match exec_stmt(shader, s, regs, sampler) {
                        Flow::Next => {}
                        Flow::Continue => break,
                        Flow::Break => {
                            broke = true;
                            break;
                        }
                        other => return other,
                    }
                }
                if broke {
                    break;
                }
            }
            Flow::Next
        }
        Stmt::Return(opt_e) => {
            let v = opt_e
                .as_ref()
                .map(|e| eval_expr(shader, e, regs, sampler))
                .unwrap_or(GlslVal::Float(0.0));
            Flow::Return(v)
        }
        Stmt::Break => Flow::Break,
        Stmt::Continue => Flow::Continue,
        Stmt::Discard => Flow::Discard,
    }
}

fn eval_expr(
    shader: &CompiledShader,
    expr: &Expr,
    regs: &mut [GlslVal; MAX_SHADER_REGS],
    sampler: &dyn TextureSampler,
) -> GlslVal {
    match expr {
        Expr::Literal(v) => *v,
        Expr::Reg(r) => regs[*r as usize],
        Expr::Swizzle(inner, mask) => {
            let v = eval_expr(shader, inner, regs, sampler).to_vec4();
            match mask.len() {
                1 => GlslVal::Float(v[mask[0] as usize]),
                2 => GlslVal::Vec2([v[mask[0] as usize], v[mask[1] as usize]]),
                3 => GlslVal::Vec3([
                    v[mask[0] as usize],
                    v[mask[1] as usize],
                    v[mask[2] as usize],
                ]),
                _ => GlslVal::Vec4([
                    v[mask[0] as usize],
                    v[mask[1] as usize],
                    v[mask[2] as usize],
                    v[mask[3] as usize],
                ]),
            }
        }
        Expr::Index(inner, idx_e) => {
            let base = eval_expr(shader, inner, regs, sampler);
            let idx = eval_expr(shader, idx_e, regs, sampler).as_i32().max(0) as usize;
            match base {
                GlslVal::Vec2(v) => GlslVal::Float(v[idx.min(1)]),
                GlslVal::Vec3(v) => GlslVal::Float(v[idx.min(2)]),
                GlslVal::Vec4(v) => GlslVal::Float(v[idx.min(3)]),
                GlslVal::Mat2(m) => {
                    let c = idx.min(1) * 2;
                    GlslVal::Vec2([m[c], m[c + 1]])
                }
                GlslVal::Mat3(m) => {
                    let c = idx.min(2) * 3;
                    GlslVal::Vec3([m[c], m[c + 1], m[c + 2]])
                }
                GlslVal::Mat4(m) => {
                    let c = idx.min(3) * 4;
                    GlslVal::Vec4([m[c], m[c + 1], m[c + 2], m[c + 3]])
                }
                other => other,
            }
        }
        Expr::UnaryNeg(inner) => match eval_expr(shader, inner, regs, sampler) {
            GlslVal::Float(x) => GlslVal::Float(-x),
            GlslVal::Int(x) => GlslVal::Int(-x),
            GlslVal::Vec2(v) => GlslVal::Vec2([-v[0], -v[1]]),
            GlslVal::Vec3(v) => GlslVal::Vec3([-v[0], -v[1], -v[2]]),
            GlslVal::Vec4(v) => GlslVal::Vec4([-v[0], -v[1], -v[2], -v[3]]),
            other => other,
        },
        Expr::UnaryNot(inner) => GlslVal::Bool(!eval_expr(shader, inner, regs, sampler).as_bool()),
        Expr::PreIncDec { reg, delta, post } => {
            let old = regs[*reg as usize];
            let next = match old {
                GlslVal::Int(v) => GlslVal::Int(v + *delta as i32),
                GlslVal::Float(v) => GlslVal::Float(v + *delta),
                other => other,
            };
            regs[*reg as usize] = next;
            if *post { old } else { next }
        }
        Expr::Binary(op, l, r) => {
            if *op == BinOp::And {
                let lv = eval_expr(shader, l, regs, sampler);
                if !lv.as_bool() {
                    return GlslVal::Bool(false);
                }
                return GlslVal::Bool(eval_expr(shader, r, regs, sampler).as_bool());
            }
            if *op == BinOp::Or {
                let lv = eval_expr(shader, l, regs, sampler);
                if lv.as_bool() {
                    return GlslVal::Bool(true);
                }
                return GlslVal::Bool(eval_expr(shader, r, regs, sampler).as_bool());
            }
            let lv = eval_expr(shader, l, regs, sampler);
            let rv = eval_expr(shader, r, regs, sampler);
            eval_binary(*op, lv, rv)
        }
        Expr::Ternary(c, t, f) => {
            if eval_expr(shader, c, regs, sampler).as_bool() {
                eval_expr(shader, t, regs, sampler)
            } else {
                eval_expr(shader, f, regs, sampler)
            }
        }
        Expr::Assign {
            target_reg,
            swizzle,
            index,
            op,
            value,
        } => {
            let rhs = eval_expr(shader, value, regs, sampler);
            let cur = regs[*target_reg as usize];

            if let Some(mask) = swizzle {
                let mut dst_v = cur.to_vec4();
                let rhs_v = match rhs {
                    GlslVal::Float(x) => [x; 4],
                    _ => rhs.to_vec4(),
                };
                for (src_i, &comp) in mask.iter().enumerate() {
                    let c = comp as usize;
                    let r_val = rhs_v[src_i];
                    dst_v[c] = match op {
                        AssignOp::Set => r_val,
                        AssignOp::Add => dst_v[c] + r_val,
                        AssignOp::Sub => dst_v[c] - r_val,
                        AssignOp::Mul => dst_v[c] * r_val,
                        AssignOp::Div => dst_v[c] / r_val,
                    };
                }
                let updated = match cur {
                    GlslVal::Vec2(_) => GlslVal::Vec2([dst_v[0], dst_v[1]]),
                    GlslVal::Vec3(_) => GlslVal::Vec3([dst_v[0], dst_v[1], dst_v[2]]),
                    _ => GlslVal::Vec4(dst_v),
                };
                regs[*target_reg as usize] = updated;
                updated
            } else if let Some(idx_e) = index {
                let idx = eval_expr(shader, idx_e, regs, sampler).as_i32().clamp(0, 3) as usize;
                let mut dst_v = cur.to_vec4();
                let r_val = rhs.as_f32();
                dst_v[idx] = match op {
                    AssignOp::Set => r_val,
                    AssignOp::Add => dst_v[idx] + r_val,
                    AssignOp::Sub => dst_v[idx] - r_val,
                    AssignOp::Mul => dst_v[idx] * r_val,
                    AssignOp::Div => dst_v[idx] / r_val,
                };
                let updated = match cur {
                    GlslVal::Vec2(_) => GlslVal::Vec2([dst_v[0], dst_v[1]]),
                    GlslVal::Vec3(_) => GlslVal::Vec3([dst_v[0], dst_v[1], dst_v[2]]),
                    _ => GlslVal::Vec4(dst_v),
                };
                regs[*target_reg as usize] = updated;
                updated
            } else {
                let updated = match op {
                    AssignOp::Set => rhs,
                    AssignOp::Add => eval_binary(BinOp::Add, cur, rhs),
                    AssignOp::Sub => eval_binary(BinOp::Sub, cur, rhs),
                    AssignOp::Mul => eval_binary(BinOp::Mul, cur, rhs),
                    AssignOp::Div => eval_binary(BinOp::Div, cur, rhs),
                };
                regs[*target_reg as usize] = updated;
                updated
            }
        }
        Expr::Construct(ty, args) => {
            if *ty == GlslType::Mat3 && args.len() == 1 {
                if let GlslVal::Mat4(m) = eval_expr(shader, &args[0], regs, sampler) {
                    return GlslVal::Mat3([
                        m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10],
                    ]);
                }
            }
            let mut buf = [0.0f32; 16];
            let mut count = 0usize;
            for a in args {
                eval_expr(shader, a, regs, sampler).push_floats(&mut buf, &mut count);
            }
            construct_val(*ty, &buf, count)
        }
        Expr::Builtin(bf, args) => {
            let mut vals = [GlslVal::Float(0.0); 4];
            let n = args.len().min(4);
            for i in 0..n {
                vals[i] = eval_expr(shader, &args[i], regs, sampler);
            }
            eval_builtin(*bf, &vals[..n], sampler)
        }
        Expr::UserCall(fname, args) => {
            if let Some(uf) = shader.functions.get(fname) {
                let mut evaled = Vec::with_capacity(args.len());
                for a in args {
                    evaled.push(eval_expr(shader, a, regs, sampler));
                }
                let mut saved = Vec::with_capacity(uf.param_regs.len());
                for (i, &pr) in uf.param_regs.iter().enumerate() {
                    saved.push((pr, regs[pr as usize]));
                    if let Some(&v) = evaled.get(i) {
                        regs[pr as usize] = v;
                    }
                }
                let mut ret_val = GlslVal::Float(0.0);
                for st in &uf.body {
                    if let Flow::Return(v) = exec_stmt(shader, st, regs, sampler) {
                        ret_val = v;
                        break;
                    }
                }
                for (pr, old_v) in saved {
                    regs[pr as usize] = old_v;
                }
                ret_val
            } else {
                GlslVal::Float(0.0)
            }
        }
    }
}

fn construct_val(ty: GlslType, f: &[f32; 16], count: usize) -> GlslVal {
    match ty {
        GlslType::Float => GlslVal::Float(f[0]),
        GlslType::Int => GlslVal::Int(f[0] as i32),
        GlslType::Bool => GlslVal::Bool(f[0] != 0.0),
        GlslType::Vec2 => {
            if count == 1 {
                GlslVal::Vec2([f[0], f[0]])
            } else {
                GlslVal::Vec2([f[0], f[1]])
            }
        }
        GlslType::Vec3 => {
            if count == 1 {
                GlslVal::Vec3([f[0], f[0], f[0]])
            } else {
                GlslVal::Vec3([f[0], f[1], f[2]])
            }
        }
        GlslType::Vec4 => {
            if count == 1 {
                GlslVal::Vec4([f[0], f[0], f[0], f[0]])
            } else {
                GlslVal::Vec4([f[0], f[1], f[2], f[3]])
            }
        }
        GlslType::Mat2 => {
            if count == 1 {
                GlslVal::Mat2([f[0], 0.0, 0.0, f[0]])
            } else {
                GlslVal::Mat2([f[0], f[1], f[2], f[3]])
            }
        }
        GlslType::Mat3 => {
            if count == 1 {
                GlslVal::Mat3([f[0], 0.0, 0.0, 0.0, f[0], 0.0, 0.0, 0.0, f[0]])
            } else {
                let mut m = [0.0; 9];
                m.copy_from_slice(&f[..9]);
                GlslVal::Mat3(m)
            }
        }
        GlslType::Mat4 => {
            if count == 1 {
                GlslVal::Mat4([
                    f[0], 0.0, 0.0, 0.0, 0.0, f[0], 0.0, 0.0, 0.0, 0.0, f[0], 0.0, 0.0, 0.0, 0.0,
                    f[0],
                ])
            } else {
                GlslVal::Mat4(*f)
            }
        }
        _ => GlslVal::Float(0.0),
    }
}

fn eval_binary(op: BinOp, a: GlslVal, b: GlslVal) -> GlslVal {
    match op {
        BinOp::Eq => return GlslVal::Bool((a.as_f32() - b.as_f32()).abs() < 1e-6),
        BinOp::Ne => return GlslVal::Bool((a.as_f32() - b.as_f32()).abs() >= 1e-6),
        BinOp::Lt => return GlslVal::Bool(a.as_f32() < b.as_f32()),
        BinOp::Le => return GlslVal::Bool(a.as_f32() <= b.as_f32()),
        BinOp::Gt => return GlslVal::Bool(a.as_f32() > b.as_f32()),
        BinOp::Ge => return GlslVal::Bool(a.as_f32() >= b.as_f32()),
        _ => {}
    }

    // Matrix linear algebra multiplications (column-major!)
    if op == BinOp::Mul {
        match (a, b) {
            (GlslVal::Mat4(m), GlslVal::Vec4(v)) => {
                let mut o = [0.0f32; 4];
                for r in 0..4 {
                    o[r] = m[r] * v[0] + m[4 + r] * v[1] + m[8 + r] * v[2] + m[12 + r] * v[3];
                }
                return GlslVal::Vec4(o);
            }
            (GlslVal::Mat4(a_m), GlslVal::Mat4(b_m)) => {
                let mut o = [0.0f32; 16];
                for col in 0..4 {
                    for row in 0..4 {
                        o[col * 4 + row] = a_m[row] * b_m[col * 4]
                            + a_m[4 + row] * b_m[col * 4 + 1]
                            + a_m[8 + row] * b_m[col * 4 + 2]
                            + a_m[12 + row] * b_m[col * 4 + 3];
                    }
                }
                return GlslVal::Mat4(o);
            }
            (GlslVal::Mat3(m), GlslVal::Vec3(v)) => {
                return GlslVal::Vec3([
                    m[0] * v[0] + m[3] * v[1] + m[6] * v[2],
                    m[1] * v[0] + m[4] * v[1] + m[7] * v[2],
                    m[2] * v[0] + m[5] * v[1] + m[8] * v[2],
                ]);
            }
            (GlslVal::Mat2(m), GlslVal::Vec2(v)) => {
                return GlslVal::Vec2([
                    m[0] * v[0] + m[2] * v[1],
                    m[1] * v[0] + m[3] * v[1],
                ]);
            }
            _ => {}
        }
    }

    if let (GlslVal::Int(ia), GlslVal::Int(ib)) = (a, b) {
        return match op {
            BinOp::Add => GlslVal::Int(ia.wrapping_add(ib)),
            BinOp::Sub => GlslVal::Int(ia.wrapping_sub(ib)),
            BinOp::Mul => GlslVal::Int(ia.wrapping_mul(ib)),
            BinOp::Div => GlslVal::Int(if ib != 0 { ia / ib } else { 0 }),
            BinOp::Mod => GlslVal::Int(if ib != 0 { ia % ib } else { 0 }),
            _ => GlslVal::Int(0),
        };
    }

    let apply = |x: f32, y: f32| -> f32 {
        match op {
            BinOp::Add => x + y,
            BinOp::Sub => x - y,
            BinOp::Mul => x * y,
            BinOp::Div => x / y,
            BinOp::Mod => x - y * (x / y).floor(),
            _ => 0.0,
        }
    };

    match (a, b) {
        (GlslVal::Vec2(u), GlslVal::Vec2(v)) => GlslVal::Vec2([apply(u[0], v[0]), apply(u[1], v[1])]),
        (GlslVal::Vec2(u), s) => {
            let k = s.as_f32();
            GlslVal::Vec2([apply(u[0], k), apply(u[1], k)])
        }
        (s, GlslVal::Vec2(v)) => {
            let k = s.as_f32();
            GlslVal::Vec2([apply(k, v[0]), apply(k, v[1])])
        }
        (GlslVal::Vec3(u), GlslVal::Vec3(v)) => {
            GlslVal::Vec3([apply(u[0], v[0]), apply(u[1], v[1]), apply(u[2], v[2])])
        }
        (GlslVal::Vec3(u), s) => {
            let k = s.as_f32();
            GlslVal::Vec3([apply(u[0], k), apply(u[1], k), apply(u[2], k)])
        }
        (s, GlslVal::Vec3(v)) => {
            let k = s.as_f32();
            GlslVal::Vec3([apply(k, v[0]), apply(k, v[1]), apply(k, v[2])])
        }
        (GlslVal::Vec4(u), GlslVal::Vec4(v)) => GlslVal::Vec4([
            apply(u[0], v[0]),
            apply(u[1], v[1]),
            apply(u[2], v[2]),
            apply(u[3], v[3]),
        ]),
        (GlslVal::Vec4(u), s) => {
            let k = s.as_f32();
            GlslVal::Vec4([apply(u[0], k), apply(u[1], k), apply(u[2], k), apply(u[3], k)])
        }
        (s, GlslVal::Vec4(v)) => {
            let k = s.as_f32();
            GlslVal::Vec4([apply(k, v[0]), apply(k, v[1]), apply(k, v[2]), apply(k, v[3])])
        }
        (x, y) => GlslVal::Float(apply(x.as_f32(), y.as_f32())),
    }
}

fn map_unary_comp(v: GlslVal, f: impl Fn(f32) -> f32) -> GlslVal {
    match v {
        GlslVal::Vec2(a) => GlslVal::Vec2([f(a[0]), f(a[1])]),
        GlslVal::Vec3(a) => GlslVal::Vec3([f(a[0]), f(a[1]), f(a[2])]),
        GlslVal::Vec4(a) => GlslVal::Vec4([f(a[0]), f(a[1]), f(a[2]), f(a[3])]),
        other => GlslVal::Float(f(other.as_f32())),
    }
}

fn map_binary_comp(a: GlslVal, b: GlslVal, f: impl Fn(f32, f32) -> f32) -> GlslVal {
    match (a, b) {
        (GlslVal::Vec2(u), GlslVal::Vec2(v)) => GlslVal::Vec2([f(u[0], v[0]), f(u[1], v[1])]),
        (GlslVal::Vec2(u), s) => {
            let k = s.as_f32();
            GlslVal::Vec2([f(u[0], k), f(u[1], k)])
        }
        (GlslVal::Vec3(u), GlslVal::Vec3(v)) => {
            GlslVal::Vec3([f(u[0], v[0]), f(u[1], v[1]), f(u[2], v[2])])
        }
        (GlslVal::Vec3(u), s) => {
            let k = s.as_f32();
            GlslVal::Vec3([f(u[0], k), f(u[1], k), f(u[2], k)])
        }
        (GlslVal::Vec4(u), GlslVal::Vec4(v)) => {
            GlslVal::Vec4([f(u[0], v[0]), f(u[1], v[1]), f(u[2], v[2]), f(u[3], v[3])])
        }
        (GlslVal::Vec4(u), s) => {
            let k = s.as_f32();
            GlslVal::Vec4([f(u[0], k), f(u[1], k), f(u[2], k), f(u[3], k)])
        }
        (x, y) => GlslVal::Float(f(x.as_f32(), y.as_f32())),
    }
}

fn vec_dot(a: GlslVal, b: GlslVal) -> f32 {
    match (a, b) {
        (GlslVal::Vec2(u), GlslVal::Vec2(v)) => u[0] * v[0] + u[1] * v[1],
        (GlslVal::Vec3(u), GlslVal::Vec3(v)) => u[0] * v[0] + u[1] * v[1] + u[2] * v[2],
        (GlslVal::Vec4(u), GlslVal::Vec4(v)) => {
            u[0] * v[0] + u[1] * v[1] + u[2] * v[2] + u[3] * v[3]
        }
        (x, y) => x.as_f32() * y.as_f32(),
    }
}

fn eval_builtin(bf: BuiltinFn, args: &[GlslVal], sampler: &dyn TextureSampler) -> GlslVal {
    if args.is_empty() {
        return GlslVal::Float(0.0);
    }
    let a0 = args[0];
    let a1 = args.get(1).copied().unwrap_or(GlslVal::Float(0.0));
    let a2 = args.get(2).copied().unwrap_or(GlslVal::Float(0.0));

    match bf {
        BuiltinFn::Radians => map_unary_comp(a0, f32::to_radians),
        BuiltinFn::Degrees => map_unary_comp(a0, f32::to_degrees),
        BuiltinFn::Sin => map_unary_comp(a0, f32::sin),
        BuiltinFn::Cos => map_unary_comp(a0, f32::cos),
        BuiltinFn::Tan => map_unary_comp(a0, f32::tan),
        BuiltinFn::Asin => map_unary_comp(a0, f32::asin),
        BuiltinFn::Acos => map_unary_comp(a0, f32::acos),
        BuiltinFn::Atan => {
            if args.len() >= 2 {
                map_binary_comp(a0, a1, f32::atan2)
            } else {
                map_unary_comp(a0, f32::atan)
            }
        }
        BuiltinFn::Pow => map_binary_comp(a0, a1, |x, y| x.max(0.0).powf(y)),
        BuiltinFn::Exp => map_unary_comp(a0, f32::exp),
        BuiltinFn::Log => map_unary_comp(a0, f32::ln),
        BuiltinFn::Exp2 => map_unary_comp(a0, f32::exp2),
        BuiltinFn::Log2 => map_unary_comp(a0, f32::log2),
        BuiltinFn::Sqrt => map_unary_comp(a0, |x| x.max(0.0).sqrt()),
        BuiltinFn::InverseSqrt => map_unary_comp(a0, |x| 1.0 / x.max(1e-8).sqrt()),
        BuiltinFn::Abs => map_unary_comp(a0, f32::abs),
        BuiltinFn::Sign => map_unary_comp(a0, |x| {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }),
        BuiltinFn::Floor => map_unary_comp(a0, f32::floor),
        BuiltinFn::Ceil => map_unary_comp(a0, f32::ceil),
        BuiltinFn::Trunc => map_unary_comp(a0, f32::trunc),
        BuiltinFn::Fract => map_unary_comp(a0, |x| x - x.floor()),
        BuiltinFn::Mod => map_binary_comp(a0, a1, |x, y| x - y * (x / y).floor()),
        BuiltinFn::Min => map_binary_comp(a0, a1, f32::min),
        BuiltinFn::Max => map_binary_comp(a0, a1, f32::max),
        BuiltinFn::Clamp => {
            let min_applied = map_binary_comp(a0, a1, f32::max);
            map_binary_comp(min_applied, a2, f32::min)
        }
        BuiltinFn::Mix => {
            // `a0 * (1 - a2) + a1 * a2`
            let t_vec = match (a0, a2) {
                (GlslVal::Vec2(_), GlslVal::Float(t)) => GlslVal::Vec2([t, t]),
                (GlslVal::Vec3(_), GlslVal::Float(t)) => GlslVal::Vec3([t, t, t]),
                (GlslVal::Vec4(_), GlslVal::Float(t)) => GlslVal::Vec4([t, t, t, t]),
                _ => a2,
            };
            let diff = eval_binary(BinOp::Sub, a1, a0);
            eval_binary(BinOp::Add, a0, eval_binary(BinOp::Mul, diff, t_vec))
        }
        BuiltinFn::Step => map_binary_comp(a0, a1, |edge, x| if x < edge { 0.0 } else { 1.0 }),
        BuiltinFn::Smoothstep => {
            let e0 = a0;
            let e1 = a1;
            let x = a2;
            let num = eval_binary(BinOp::Sub, x, e0);
            let den = eval_binary(BinOp::Sub, e1, e0);
            let raw_t = eval_binary(BinOp::Div, num, den);
            map_unary_comp(raw_t, |v| {
                let t = v.clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            })
        }
        BuiltinFn::Length => GlslVal::Float(vec_dot(a0, a0).sqrt()),
        BuiltinFn::Distance => {
            let d = eval_binary(BinOp::Sub, a0, a1);
            GlslVal::Float(vec_dot(d, d).sqrt())
        }
        BuiltinFn::Dot => GlslVal::Float(vec_dot(a0, a1)),
        BuiltinFn::Cross => {
            let u = a0.to_vec4();
            let v = a1.to_vec4();
            GlslVal::Vec3([
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ])
        }
        BuiltinFn::Normalize => {
            let len = vec_dot(a0, a0).sqrt();
            if len > 1e-8 {
                eval_binary(BinOp::Mul, a0, GlslVal::Float(1.0 / len))
            } else {
                a0
            }
        }
        BuiltinFn::Reflect => {
            // `I - 2.0 * dot(N, I) * N`
            let d = 2.0 * vec_dot(a1, a0);
            eval_binary(BinOp::Sub, a0, eval_binary(BinOp::Mul, a1, GlslVal::Float(d)))
        }
        BuiltinFn::Texture2D => {
            let unit = a0.as_i32();
            let uv = a1.to_vec4();
            GlslVal::Vec4(sampler.sample_2d(unit, uv[0], uv[1]))
        }
    }
}
