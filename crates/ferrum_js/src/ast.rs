//! ES6+ JavaScript Abstract Syntax Tree (AST) definitions.

use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
}

#[derive(Debug, Clone)]
pub enum BindingPattern {
    Ident(String),
    Target(Box<JsExpr>),
    Array(Vec<Option<(BindingPattern, Option<JsExpr>)>>, Option<String>),
    Object(Vec<(PropKey, BindingPattern, Option<JsExpr>)>, Option<String>),
}

#[derive(Debug, Clone)]
pub struct ParamSpec {
    pub pattern: BindingPattern,
    pub default: Option<JsExpr>,
    pub is_rest: bool,
}

#[derive(Debug, Clone)]
pub struct ClassField {
    pub key: PropKey,
    pub init: Option<JsExpr>,
    pub is_static: bool,
}

#[derive(Debug, Clone)]
pub struct FunctionAst {
    pub name: Option<String>,
    pub params: Vec<ParamSpec>,
    pub body: Vec<JsStmt>,
    pub is_arrow: bool,
    pub is_async: bool,
    pub class_fields: Vec<ClassField>,
}

#[derive(Debug, Clone)]
pub struct ClassMethod {
    pub key: PropKey,
    pub func: Rc<FunctionAst>,
    pub is_static: bool,
    pub kind: MethodKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Getter,
    Setter,
}

#[derive(Debug, Clone)]
pub enum PropDef {
    KeyVal {
        key: PropKey,
        val: JsExpr,
        kind: MethodKind,
    },
    Spread(JsExpr),
}

#[derive(Debug, Clone)]
pub enum PropKey {
    Static(String),
    Computed(JsExpr),
}

#[derive(Debug, Clone)]
pub enum ArrayElem {
    Single(JsExpr),
    Spread(JsExpr),
    Hole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsUnaryOp {
    Plus,
    Minus,
    Not,
    BitNot,
    Typeof,
    Void,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Instanceof,
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsAssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone)]
pub enum JsExpr {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Regex {
        pattern: String,
        flags: String,
    },
    This,
    Super,
    Ident(String),
    Template {
        parts: Vec<String>,
        exprs: Vec<JsExpr>,
    },
    TaggedTemplate {
        tag: Box<JsExpr>,
        parts: Vec<String>,
        raw_parts: Vec<String>,
        exprs: Vec<JsExpr>,
    },
    Array(Vec<ArrayElem>),
    Object(Vec<PropDef>),
    Function(Rc<FunctionAst>),
    Class {
        name: Option<String>,
        super_class: Option<Box<JsExpr>>,
        constructor: Option<Rc<FunctionAst>>,
        methods: Vec<ClassMethod>,
        fields: Vec<ClassField>,
        static_blocks: Vec<Vec<JsStmt>>,
    },
    Member {
        object: Box<JsExpr>,
        prop: String,
        optional: bool,
    },
    Index {
        object: Box<JsExpr>,
        index: Box<JsExpr>,
        optional: bool,
    },
    Call {
        callee: Box<JsExpr>,
        args: Vec<ArrayElem>,
        optional: bool,
    },
    New {
        callee: Box<JsExpr>,
        args: Vec<ArrayElem>,
    },
    Unary(JsUnaryOp, Box<JsExpr>),
    Delete(Box<JsExpr>),
    Await(Box<JsExpr>),
    Update {
        target: Box<JsExpr>,
        delta: f64,
        prefix: bool,
    },
    Binary(JsBinOp, Box<JsExpr>, Box<JsExpr>),
    Ternary(Box<JsExpr>, Box<JsExpr>, Box<JsExpr>),
    Assign {
        op: JsAssignOp,
        target: Box<JsExpr>,
        value: Box<JsExpr>,
    },
    DestructureAssign {
        pattern: BindingPattern,
        value: Box<JsExpr>,
    },
    Sequence(Vec<JsExpr>),
}

#[derive(Debug, Clone)]
pub enum JsStmt {
    Empty,
    Block(Vec<JsStmt>),
    Labeled(String, Box<JsStmt>),
    VarDecl {
        kind: VarKind,
        decls: Vec<(BindingPattern, Option<JsExpr>)>,
    },
    FuncDecl(Rc<FunctionAst>),
    ClassDecl {
        name: String,
        expr: JsExpr,
    },
    Expr(JsExpr),
    If {
        cond: JsExpr,
        then_branch: Box<JsStmt>,
        else_branch: Option<Box<JsStmt>>,
    },
    While {
        label: Option<String>,
        cond: JsExpr,
        body: Box<JsStmt>,
    },
    DoWhile {
        label: Option<String>,
        body: Box<JsStmt>,
        cond: JsExpr,
    },
    For {
        label: Option<String>,
        init: Option<Box<JsStmt>>,
        cond: Option<JsExpr>,
        step: Option<JsExpr>,
        body: Box<JsStmt>,
    },
    ForInOf {
        label: Option<String>,
        is_of: bool,
        var_kind: Option<VarKind>,
        pattern: BindingPattern,
        iterable: JsExpr,
        body: Box<JsStmt>,
    },
    Switch {
        discriminant: JsExpr,
        cases: Vec<(Option<JsExpr>, Vec<JsStmt>)>,
    },
    Return(Option<JsExpr>),
    Break(Option<String>),
    Continue(Option<String>),
    Throw(JsExpr),
    Try {
        try_block: Vec<JsStmt>,
        catch_param: Option<BindingPattern>,
        catch_block: Option<Vec<JsStmt>>,
        finally_block: Option<Vec<JsStmt>>,
    },
}
