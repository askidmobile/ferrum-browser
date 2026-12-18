//! AST, data model, and error types for the W3C DOM XPath 1.0 engine.

use ferrum_html::NodeId;

/// Errors produced during XPath parsing, namespace resolution, or evaluation.
#[derive(Debug, Clone)]
pub(crate) enum XPathError {
    /// Invalid XPath 1.0 syntax (maps to `DOMException` `"SyntaxError"`, code 12).
    Syntax(String),
    /// Unresolvable namespace prefix (maps to `DOMException` `"NamespaceError"`, code 14).
    Namespace(String),
    /// Type mismatch during evaluation (maps to `DOMException` `"TypeError"`, code 52).
    Type(String),
    /// Work/recursion limit exceeded (maps to JS `RangeError`).
    Limit(String),
}

/// XPath 1.0 node representation over `ferrum_html::Document`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum XPathNode {
    /// Any arena node (`Document`, `DocumentFragment`, `Element`, `Text`, `Comment`).
    Dom(NodeId),
    /// Attribute node attached to an element (`owner_element`, `attr_name`).
    Attr(NodeId, String),
}

/// XPath 1.0 runtime value.
#[derive(Debug, Clone)]
pub(crate) enum XPathValue {
    NodeSet(Vec<XPathNode>),
    Boolean(bool),
    Number(f64),
    String(String),
}

/// All 13 XPath 1.0 axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    Ancestor,
    AncestorOrSelf,
    Attribute,
    Child,
    Descendant,
    DescendantOrSelf,
    Following,
    FollowingSibling,
    Namespace,
    Parent,
    Preceding,
    PrecedingSibling,
    SelfAxis,
}

impl Axis {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "ancestor" => Axis::Ancestor,
            "ancestor-or-self" => Axis::AncestorOrSelf,
            "attribute" => Axis::Attribute,
            "child" => Axis::Child,
            "descendant" => Axis::Descendant,
            "descendant-or-self" => Axis::DescendantOrSelf,
            "following" => Axis::Following,
            "following-sibling" => Axis::FollowingSibling,
            "namespace" => Axis::Namespace,
            "parent" => Axis::Parent,
            "preceding" => Axis::Preceding,
            "preceding-sibling" => Axis::PrecedingSibling,
            "self" => Axis::SelfAxis,
            _ => return None,
        })
    }
}

/// XPath 1.0 node test in a location step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NodeTest {
    /// `*`
    Wildcard,
    /// `prefix:*`
    PrefixWildcard(String),
    /// `name` or `prefix:local`
    Name {
        prefix: Option<String>,
        local: String,
    },
    /// `node()`
    AnyNode,
    /// `text()`
    Text,
    /// `comment()`
    Comment,
    /// `processing-instruction()` or `processing-instruction('target')`
    ProcessingInstruction(Option<String>),
}

/// A single location step `axis::node_test[pred1][pred2]...`.
#[derive(Debug, Clone)]
pub(crate) struct Step {
    pub(crate) axis: Axis,
    pub(crate) test: NodeTest,
    pub(crate) predicates: Vec<Expr>,
}

/// Binary operators in XPath 1.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Or,
    And,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

/// XPath 1.0 expression AST.
#[derive(Debug, Clone)]
pub(crate) enum Expr {
    /// Location path (`absolute == true` starts from the document root).
    LocationPath {
        absolute: bool,
        steps: Vec<Step>,
    },
    /// Filter expression: `primary[p1][p2]...` optionally followed by `/rel_steps`.
    FilterPath {
        base: Box<Expr>,
        predicates: Vec<Expr>,
        steps: Vec<Step>,
    },
    /// Union of node-sets: `lhs | rhs`.
    Union(Box<Expr>, Box<Expr>),
    /// Binary operator expression.
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// Unary negation: `-expr`.
    Neg(Box<Expr>),
    /// Function call: `name(arg1, arg2, ...)`.
    FunctionCall {
        prefix: Option<String>,
        name: String,
        args: Vec<Expr>,
    },
    /// String literal.
    Literal(String),
    /// Numeric literal.
    Number(f64),
}

impl Expr {
    /// Collects all namespace prefixes referenced in this expression (in order of appearance).
    /// Iterative to avoid native stack growth regardless of AST shape.
    pub(crate) fn collect_prefixes<'a>(&'a self, out: &mut Vec<&'a str>) {
        enum Item<'a> {
            Expr(&'a Expr),
            Step(&'a Step),
        }
        let mut stack = vec![Item::Expr(self)];
        while let Some(item) = stack.pop() {
            match item {
                Item::Expr(Expr::LocationPath { steps, .. }) => {
                    for step in steps.iter().rev() {
                        stack.push(Item::Step(step));
                    }
                }
                Item::Expr(Expr::FilterPath {
                    base,
                    predicates,
                    steps,
                }) => {
                    for s in steps.iter().rev() {
                        stack.push(Item::Step(s));
                    }
                    for p in predicates.iter().rev() {
                        stack.push(Item::Expr(p));
                    }
                    stack.push(Item::Expr(base));
                }
                Item::Expr(Expr::Union(a, b) | Expr::Binary { lhs: a, rhs: b, .. }) => {
                    stack.push(Item::Expr(b));
                    stack.push(Item::Expr(a));
                }
                Item::Expr(Expr::Neg(e)) => {
                    stack.push(Item::Expr(e));
                }
                Item::Expr(Expr::FunctionCall { prefix, args, .. }) => {
                    if let Some(p) = prefix.as_deref()
                        && !out.contains(&p)
                    {
                        out.push(p);
                    }
                    for a in args.iter().rev() {
                        stack.push(Item::Expr(a));
                    }
                }
                Item::Expr(Expr::Literal(_) | Expr::Number(_)) => {}
                Item::Step(step) => {
                    match &step.test {
                        NodeTest::PrefixWildcard(p) => {
                            if !out.contains(&p.as_str()) {
                                out.push(p.as_str());
                            }
                        }
                        NodeTest::Name {
                            prefix: Some(p), ..
                        } => {
                            if !out.contains(&p.as_str()) {
                                out.push(p.as_str());
                            }
                        }
                        _ => {}
                    }
                    for pred in step.predicates.iter().rev() {
                        stack.push(Item::Expr(pred));
                    }
                }
            }
        }
    }
}
