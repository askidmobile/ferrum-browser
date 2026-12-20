//! Pure-Rust XPath 1.0 evaluator over `ferrum_html::Document`.

use std::collections::{HashMap, HashSet};

use ferrum_html::{Document, NodeId, NodeKind};

use super::ast::{Axis, BinaryOp, Expr, NodeTest, Step, XPathError, XPathNode, XPathValue};

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

const MAX_EVAL_DEPTH: usize = 128;
const MAX_EVAL_STEPS: usize = 500_000;
const MAX_NODESET_LEN: usize = 250_000;

pub(crate) struct EvalContext<'a> {
    doc: &'a Document,
    root: NodeId,
    namespaces: &'a HashMap<String, String>,
    is_html_doc: bool,
    preorder: Option<HashMap<NodeId, usize>>,
    depth: usize,
    steps: usize,
}

#[derive(Clone)]
struct StepCtx {
    node: XPathNode,
    position: usize,
    size: usize,
}

impl<'a> EvalContext<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        context_node: &XPathNode,
        namespaces: &'a HashMap<String, String>,
        is_html_doc: bool,
    ) -> Self {
        let root = tree_root(doc, context_node);
        Self {
            doc,
            root,
            namespaces,
            is_html_doc,
            preorder: None,
            depth: 0,
            steps: 0,
        }
    }

    pub(crate) fn evaluate(
        &mut self,
        expr: &Expr,
        context_node: XPathNode,
    ) -> Result<XPathValue, XPathError> {
        let context_node = match context_node {
            XPathNode::Dom(id) => XPathNode::Dom(canonical_text_node(self.doc, id)),
            other => other,
        };
        let ctx = StepCtx {
            node: context_node,
            position: 1,
            size: 1,
        };
        self.eval_expr(expr, &ctx)
    }

    #[inline]
    fn tick(&mut self, cost: usize) -> Result<(), XPathError> {
        self.steps = self.steps.saturating_add(cost);
        if self.steps > MAX_EVAL_STEPS {
            return Err(XPathError::Limit(String::from(
                "XPath evaluation step limit exceeded",
            )));
        }
        Ok(())
    }

    #[inline]
    fn enter(&mut self) -> Result<(), XPathError> {
        self.depth += 1;
        if self.depth > MAX_EVAL_DEPTH || ferrum_platform::stack_is_low() {
            return Err(XPathError::Limit(String::from(
                "XPath evaluation recursion depth limit exceeded",
            )));
        }
        Ok(())
    }

    #[inline]
    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn resolve_prefix(&self, prefix: &str) -> Result<&str, XPathError> {
        if let Some(uri) = self.namespaces.get(prefix) {
            return Ok(uri.as_str());
        }
        if prefix == "xml" {
            return Ok(XML_NS);
        }
        Err(XPathError::Namespace(format!(
            "Unresolvable namespace prefix '{prefix}'"
        )))
    }

    fn eval_expr(&mut self, expr: &Expr, ctx: &StepCtx) -> Result<XPathValue, XPathError> {
        self.tick(1)?;
        self.enter()?;
        let res = self.eval_expr_inner(expr, ctx);
        self.leave();
        res
    }

    fn eval_expr_inner(&mut self, expr: &Expr, ctx: &StepCtx) -> Result<XPathValue, XPathError> {
        match expr {
            Expr::Literal(s) => Ok(XPathValue::String(s.clone())),
            Expr::Number(n) => Ok(XPathValue::Number(*n)),
            Expr::Neg(inner) => {
                let v = self.eval_expr(inner, ctx)?;
                Ok(XPathValue::Number(-self.to_number(&v)))
            }
            Expr::Union(lhs, rhs) => {
                let lv = self.eval_expr(lhs, ctx)?;
                let rv = self.eval_expr(rhs, ctx)?;
                let XPathValue::NodeSet(mut a) = lv else {
                    return Err(XPathError::Type(String::from(
                        "Union '|' operand is not a node-set",
                    )));
                };
                let XPathValue::NodeSet(b) = rv else {
                    return Err(XPathError::Type(String::from(
                        "Union '|' operand is not a node-set",
                    )));
                };
                if a.len().saturating_add(b.len()) > MAX_NODESET_LEN {
                    return Err(XPathError::Limit(String::from(
                        "XPath node-set size limit exceeded",
                    )));
                }
                a.extend(b);
                self.sort_and_dedup(&mut a);
                Ok(XPathValue::NodeSet(a))
            }
            Expr::Binary { op, lhs, rhs } => self.eval_binary(*op, lhs, rhs, ctx),
            Expr::LocationPath { absolute, steps } => {
                let start = if *absolute {
                    vec![XPathNode::Dom(self.root)]
                } else {
                    vec![ctx.node.clone()]
                };
                let nodes = self.eval_steps(start, steps)?;
                Ok(XPathValue::NodeSet(nodes))
            }
            Expr::FilterPath {
                base,
                predicates,
                steps,
            } => {
                let val = self.eval_expr(base, ctx)?;
                let XPathValue::NodeSet(mut nodes) = val else {
                    return Err(XPathError::Type(String::from(
                        "Filter expression base is not a node-set",
                    )));
                };
                self.sort_and_dedup(&mut nodes);
                // FilterExpr predicates always evaluate in document order.
                for pred in predicates {
                    nodes = self.apply_predicate(nodes, pred)?;
                }
                if !steps.is_empty() {
                    nodes = self.eval_steps(nodes, steps)?;
                }
                Ok(XPathValue::NodeSet(nodes))
            }
            Expr::FunctionCall { prefix, name, args } => {
                self.eval_function(prefix.as_deref(), name, args, ctx)
            }
        }
    }

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        lhs: &Expr,
        rhs: &Expr,
        ctx: &StepCtx,
    ) -> Result<XPathValue, XPathError> {
        match op {
            BinaryOp::Or => {
                let lv = self.eval_expr(lhs, ctx)?;
                if self.to_bool(&lv) {
                    return Ok(XPathValue::Boolean(true));
                }
                let rv = self.eval_expr(rhs, ctx)?;
                Ok(XPathValue::Boolean(self.to_bool(&rv)))
            }
            BinaryOp::And => {
                let lv = self.eval_expr(lhs, ctx)?;
                if !self.to_bool(&lv) {
                    return Ok(XPathValue::Boolean(false));
                }
                let rv = self.eval_expr(rhs, ctx)?;
                Ok(XPathValue::Boolean(self.to_bool(&rv)))
            }
            BinaryOp::Eq
            | BinaryOp::Neq
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let lv = self.eval_expr(lhs, ctx)?;
                let rv = self.eval_expr(rhs, ctx)?;
                Ok(XPathValue::Boolean(self.compare_values(op, &lv, &rv)?))
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                let lv = self.eval_expr(lhs, ctx)?;
                let rv = self.eval_expr(rhs, ctx)?;
                let a = self.to_number(&lv);
                let b = self.to_number(&rv);
                let n = match op {
                    BinaryOp::Add => a + b,
                    BinaryOp::Sub => a - b,
                    BinaryOp::Mul => a * b,
                    BinaryOp::Div => a / b,
                    BinaryOp::Mod => a % b,
                    _ => unreachable!(),
                };
                Ok(XPathValue::Number(n))
            }
        }
    }

    fn eval_steps(
        &mut self,
        mut current: Vec<XPathNode>,
        steps: &[Step],
    ) -> Result<Vec<XPathNode>, XPathError> {
        for step in steps {
            if current.is_empty() {
                break;
            }
            let mut next_nodes = Vec::new();
            for node in &current {
                let mut candidates = self.collect_axis(step.axis, node, &step.test)?;
                // Note: `collect_axis` returns candidates in proximity order:
                // document order for forward axes, reverse document order for reverse axes.
                for pred in &step.predicates {
                    candidates = self.apply_predicate(candidates, pred)?;
                    if candidates.is_empty() {
                        break;
                    }
                }
                if next_nodes.len().saturating_add(candidates.len()) > MAX_NODESET_LEN {
                    return Err(XPathError::Limit(String::from(
                        "XPath node-set size limit exceeded",
                    )));
                }
                next_nodes.extend(candidates);
            }
            self.sort_and_dedup(&mut next_nodes);
            current = next_nodes;
        }
        Ok(current)
    }

    fn apply_predicate(
        &mut self,
        candidates: Vec<XPathNode>,
        pred: &Expr,
    ) -> Result<Vec<XPathNode>, XPathError> {
        let size = candidates.len();
        let mut kept = Vec::with_capacity(size.min(64));
        for (idx, node) in candidates.into_iter().enumerate() {
            let step_ctx = StepCtx {
                node: node.clone(),
                position: idx + 1,
                size,
            };
            let val = self.eval_expr(pred, &step_ctx)?;
            let matched = match val {
                XPathValue::Number(n) => n == (idx + 1) as f64,
                other => self.to_bool(&other),
            };
            if matched {
                kept.push(node);
            }
        }
        Ok(kept)
    }

    fn collect_axis(
        &mut self,
        axis: Axis,
        node: &XPathNode,
        test: &NodeTest,
    ) -> Result<Vec<XPathNode>, XPathError> {
        let mut out = Vec::new();
        match axis {
            Axis::SelfAxis => {
                self.tick(1)?;
                if self.matches_test(axis, node, test)? {
                    out.push(node.clone());
                }
            }
            Axis::Parent => {
                self.tick(1)?;
                if let Some(p) = self.parent_of(node)
                    && self.matches_test(axis, &p, test)?
                {
                    out.push(p);
                }
            }
            Axis::Child => {
                if let XPathNode::Dom(id) = *node {
                    let mut cur = self.doc.nodes.get(id.0).and_then(|n| n.first_child);
                    while let Some(cid) = cur {
                        self.tick(1)?;
                        if !is_skipped_dom_node(self.doc, cid) {
                            let cand = XPathNode::Dom(cid);
                            if self.matches_test(axis, &cand, test)? {
                                out.push(cand);
                            }
                        }
                        cur = self.doc.nodes[cid.0].next_sibling;
                    }
                }
            }
            Axis::Descendant => {
                if let XPathNode::Dom(id) = *node {
                    self.collect_descendants(axis, id, test, &mut out)?;
                }
            }
            Axis::DescendantOrSelf => {
                self.tick(1)?;
                if self.matches_test(axis, node, test)? {
                    out.push(node.clone());
                }
                if let XPathNode::Dom(id) = *node {
                    self.collect_descendants(axis, id, test, &mut out)?;
                }
            }
            Axis::Ancestor => {
                // Reverse axis: closest ancestor first.
                let mut cur = self.parent_of(node);
                while let Some(anc) = cur {
                    self.tick(1)?;
                    if self.matches_test(axis, &anc, test)? {
                        out.push(anc.clone());
                    }
                    cur = self.parent_of(&anc);
                }
            }
            Axis::AncestorOrSelf => {
                // Reverse axis: self, then closest ancestor up to root.
                self.tick(1)?;
                if self.matches_test(axis, node, test)? {
                    out.push(node.clone());
                }
                let mut cur = self.parent_of(node);
                while let Some(anc) = cur {
                    self.tick(1)?;
                    if self.matches_test(axis, &anc, test)? {
                        out.push(anc.clone());
                    }
                    cur = self.parent_of(&anc);
                }
            }
            Axis::FollowingSibling => {
                if let XPathNode::Dom(id) = *node {
                    let mut cur = self.doc.nodes.get(id.0).and_then(|n| n.next_sibling);
                    while let Some(sid) = cur {
                        self.tick(1)?;
                        if !is_skipped_dom_node(self.doc, sid) {
                            let cand = XPathNode::Dom(sid);
                            if self.matches_test(axis, &cand, test)? {
                                out.push(cand);
                            }
                        }
                        cur = self.doc.nodes[sid.0].next_sibling;
                    }
                }
            }
            Axis::PrecedingSibling => {
                // Reverse axis: immediately preceding sibling first.
                if let XPathNode::Dom(id) = *node {
                    let mut cur = self.doc.nodes.get(id.0).and_then(|n| n.prev_sibling);
                    while let Some(sid) = cur {
                        self.tick(1)?;
                        if !is_skipped_dom_node(self.doc, sid) {
                            let cand = XPathNode::Dom(sid);
                            if self.matches_test(axis, &cand, test)? {
                                out.push(cand);
                            }
                        }
                        cur = self.doc.nodes[sid.0].prev_sibling;
                    }
                }
            }
            Axis::Following => {
                // Document order: excludes descendants of `node` (except for Attr, which includes owner's descendants).
                let start_id = match *node {
                    XPathNode::Dom(id) => id,
                    XPathNode::Attr(owner, _) => {
                        self.collect_descendants(axis, owner, test, &mut out)?;
                        owner
                    }
                };
                let mut cur = Some(start_id);
                while let Some(id) = cur {
                    let mut sib = self.doc.nodes.get(id.0).and_then(|n| n.next_sibling);
                    while let Some(sid) = sib {
                        self.tick(1)?;
                        if !is_skipped_dom_node(self.doc, sid) {
                            let cand = XPathNode::Dom(sid);
                            if self.matches_test(axis, &cand, test)? {
                                out.push(cand);
                            }
                        }
                        self.collect_descendants(axis, sid, test, &mut out)?;
                        sib = self.doc.nodes[sid.0].next_sibling;
                    }
                    cur = self.doc.nodes.get(id.0).and_then(|n| n.parent);
                }
            }
            Axis::Preceding => {
                // Reverse document order: excludes ancestors of `node`.
                let start_id = match *node {
                    XPathNode::Dom(id) | XPathNode::Attr(id, _) => id,
                };
                let mut cur = Some(start_id);
                while let Some(id) = cur {
                    let mut sib = self.doc.nodes.get(id.0).and_then(|n| n.prev_sibling);
                    while let Some(sid) = sib {
                        self.collect_descendants_reverse(axis, sid, test, &mut out)?;
                        self.tick(1)?;
                        if !is_skipped_dom_node(self.doc, sid) {
                            let cand = XPathNode::Dom(sid);
                            if self.matches_test(axis, &cand, test)? {
                                out.push(cand);
                            }
                        }
                        sib = self.doc.nodes[sid.0].prev_sibling;
                    }
                    cur = self.doc.nodes.get(id.0).and_then(|n| n.parent);
                }
            }
            Axis::Attribute => {
                if let XPathNode::Dom(id) = *node
                    && let Some(el) = self.doc.as_element(id)
                {
                    for (attr_name, _) in &el.attributes {
                        // XPath 1.0 §5.3: namespace declarations are not attribute nodes.
                        if attr_name == "xmlns" || attr_name.starts_with("xmlns:") {
                            continue;
                        }
                        self.tick(1)?;
                        let cand = XPathNode::Attr(id, attr_name.clone());
                        if self.matches_test(axis, &cand, test)? {
                            out.push(cand);
                        }
                    }
                }
            }
            Axis::Namespace => {
                // Namespace axis is optional in DOM XPath and returns empty.
            }
        }
        if out.len() > MAX_NODESET_LEN {
            return Err(XPathError::Limit(String::from(
                "XPath node-set size limit exceeded",
            )));
        }
        Ok(out)
    }

    fn collect_descendants(
        &mut self,
        axis: Axis,
        root: NodeId,
        test: &NodeTest,
        out: &mut Vec<XPathNode>,
    ) -> Result<(), XPathError> {
        let mut stack = Vec::new();
        if let Some(first) = self.doc.nodes.get(root.0).and_then(|n| n.first_child) {
            stack.push(first);
        }
        while let Some(id) = stack.pop() {
            self.tick(1)?;
            if let Some(next) = self.doc.nodes[id.0].next_sibling {
                stack.push(next);
            }
            if let Some(child) = self.doc.nodes[id.0].first_child {
                stack.push(child);
            }
            if !is_skipped_dom_node(self.doc, id) {
                let cand = XPathNode::Dom(id);
                if self.matches_test(axis, &cand, test)? {
                    out.push(cand);
                    if out.len() > MAX_NODESET_LEN {
                        return Err(XPathError::Limit(String::from(
                            "XPath node-set size limit exceeded",
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    fn collect_descendants_reverse(
        &mut self,
        axis: Axis,
        root: NodeId,
        test: &NodeTest,
        out: &mut Vec<XPathNode>,
    ) -> Result<(), XPathError> {
        // Post-order right-to-left traversal produces exact reverse document order.
        let mut stack: Vec<(NodeId, bool)> = Vec::new();
        if let Some(last) = self.doc.nodes.get(root.0).and_then(|n| n.last_child) {
            stack.push((last, false));
        }
        while let Some((id, visited_children)) = stack.pop() {
            self.tick(1)?;
            if visited_children {
                if !is_skipped_dom_node(self.doc, id) {
                    let cand = XPathNode::Dom(id);
                    if self.matches_test(axis, &cand, test)? {
                        out.push(cand);
                        if out.len() > MAX_NODESET_LEN {
                            return Err(XPathError::Limit(String::from(
                                "XPath node-set size limit exceeded",
                            )));
                        }
                    }
                }
            } else {
                if let Some(prev) = self.doc.nodes[id.0].prev_sibling {
                    stack.push((prev, false));
                }
                stack.push((id, true));
                if let Some(last_child) = self.doc.nodes[id.0].last_child {
                    stack.push((last_child, false));
                }
            }
        }
        Ok(())
    }

    fn parent_of(&self, node: &XPathNode) -> Option<XPathNode> {
        match *node {
            XPathNode::Dom(id) => self
                .doc
                .nodes
                .get(id.0)
                .and_then(|n| n.parent)
                .map(XPathNode::Dom),
            XPathNode::Attr(owner, _) => Some(XPathNode::Dom(owner)),
        }
    }

    fn matches_test(
        &self,
        axis: Axis,
        node: &XPathNode,
        test: &NodeTest,
    ) -> Result<bool, XPathError> {
        match test {
            NodeTest::AnyNode => Ok(true),
            NodeTest::Text => Ok(matches!(
                node,
                XPathNode::Dom(id)
                    if matches!(self.doc.nodes.get(id.0).map(|n| &n.kind), Some(NodeKind::Text(_)))
            )),
            NodeTest::Comment => Ok(matches!(
                node,
                XPathNode::Dom(id)
                    if matches!(self.doc.nodes.get(id.0).map(|n| &n.kind), Some(NodeKind::Comment(_)))
                        && self.doc.pi_target(*id).is_none()
            )),
            NodeTest::ProcessingInstruction(expected_target) => Ok(matches!(
                node,
                XPathNode::Dom(id)
                    if matches!(self.doc.nodes.get(id.0).map(|n| &n.kind), Some(NodeKind::Comment(_)))
                        && self.doc.pi_target(*id).is_some_and(|t| {
                            expected_target.as_deref().is_none_or(|exp| t == exp)
                        })
            )),
            NodeTest::Wildcard => match axis {
                Axis::Attribute => Ok(matches!(node, XPathNode::Attr(_, _))),
                Axis::Namespace => Ok(false),
                _ => Ok(matches!(
                    node,
                    XPathNode::Dom(id) if self.doc.as_element(*id).is_some()
                )),
            },
            NodeTest::PrefixWildcard(prefix) => {
                let uri = self.resolve_prefix(prefix)?;
                match (axis, node) {
                    (Axis::Attribute, XPathNode::Attr(owner, attr_name)) => Ok(
                        attr_namespace_uri(self.doc, *owner, attr_name).as_deref() == Some(uri),
                    ),
                    (Axis::Attribute | Axis::Namespace, _) => Ok(false),
                    (_, XPathNode::Dom(id)) => Ok(self
                        .doc
                        .as_element(*id)
                        .is_some_and(|el| el.namespace_uri.as_deref() == Some(uri))),
                    (_, XPathNode::Attr(..)) => Ok(false),
                }
            }
            NodeTest::Name { prefix, local } => match (axis, node) {
                (Axis::Attribute, XPathNode::Attr(owner, attr_name)) => {
                    if let Some(p) = prefix.as_deref() {
                        let uri = self.resolve_prefix(p)?;
                        if let Some((_, al)) = attr_name.split_once(':') {
                            Ok(al == local
                                && attr_namespace_uri(self.doc, *owner, attr_name).as_deref()
                                    == Some(uri))
                        } else {
                            Ok(false)
                        }
                    } else if attr_name.contains(':') {
                        Ok(false)
                    } else if self.is_html_doc
                        && self
                            .doc
                            .as_element(*owner)
                            .is_some_and(|e| e.namespace_uri.as_deref() == Some(HTML_NS))
                    {
                        Ok(attr_name.eq_ignore_ascii_case(local))
                    } else {
                        Ok(attr_name == local)
                    }
                }
                (Axis::Attribute | Axis::Namespace, _) => Ok(false),
                (_, XPathNode::Dom(id)) => {
                    let Some(el) = self.doc.as_element(*id) else {
                        return Ok(false);
                    };
                    if let Some(p) = prefix.as_deref() {
                        let uri = self.resolve_prefix(p)?;
                        Ok(el.namespace_uri.as_deref() == Some(uri) && el.local_name() == local)
                    } else if self.is_html_doc && el.namespace_uri.as_deref() == Some(HTML_NS) {
                        // Per DOM spec for HTML documents: unprefixed name tests match
                        // HTML-namespace elements ASCII case-insensitively.
                        Ok(el.local_name().eq_ignore_ascii_case(local))
                    } else if el.namespace_uri.is_none() {
                        Ok(el.local_name() == local)
                    } else {
                        Ok(false)
                    }
                }
                (_, XPathNode::Attr(..)) => Ok(false),
            },
        }
    }

    // ------------------------------------------------------------------------
    // Document order sorting & deduplication
    // ------------------------------------------------------------------------

    fn ensure_preorder(&mut self) {
        if self.preorder.is_some() {
            return;
        }
        let mut map = HashMap::new();
        let mut stack = vec![self.root];
        let mut rank = 0usize;
        while let Some(id) = stack.pop() {
            map.insert(id, rank);
            rank += 1;
            if let Some(next) = self.doc.nodes.get(id.0).and_then(|n| n.next_sibling) {
                if id != self.root {
                    stack.push(next);
                }
            }
            if let Some(first) = self.doc.nodes.get(id.0).and_then(|n| n.first_child) {
                stack.push(first);
            }
        }
        self.preorder = Some(map);
    }

    fn sort_and_dedup(&mut self, nodes: &mut Vec<XPathNode>) {
        if nodes.len() <= 1 {
            return;
        }
        self.ensure_preorder();
        let preorder = self.preorder.as_ref().unwrap();
        let doc = self.doc;
        nodes.sort_by_cached_key(|n| node_order_key(doc, preorder, n));
        nodes.dedup();
    }

    // ------------------------------------------------------------------------
    // Type conversions & comparisons (XPath 1.0 §3.4, §4)
    // ------------------------------------------------------------------------

    pub(crate) fn node_string_value(&self, node: &XPathNode) -> String {
        match node {
            XPathNode::Dom(id) => match self.doc.nodes.get(id.0).map(|n| &n.kind) {
                Some(NodeKind::Text(_)) => {
                    let head = canonical_text_node(self.doc, *id);
                    let mut combined = String::new();
                    let mut cur = Some(head);
                    while let Some(tid) = cur {
                        match self.doc.nodes.get(tid.0).map(|n| &n.kind) {
                            Some(NodeKind::Text(s)) => {
                                combined.push_str(s);
                                cur = self.doc.nodes[tid.0].next_sibling;
                            }
                            _ => break,
                        }
                    }
                    combined
                }
                Some(NodeKind::Comment(s)) => s.clone(),
                Some(NodeKind::Element(_) | NodeKind::Document | NodeKind::DocumentFragment) => {
                    self.doc.text_content(*id)
                }
                _ => String::new(),
            },
            XPathNode::Attr(owner, name) => self
                .doc
                .get_attribute(*owner, name)
                .unwrap_or_default(),
        }
    }

    pub(crate) fn to_string(&self, val: &XPathValue) -> String {
        match val {
            XPathValue::String(s) => s.clone(),
            XPathValue::Boolean(b) => {
                if *b {
                    String::from("true")
                } else {
                    String::from("false")
                }
            }
            XPathValue::Number(n) => format_xpath_number(*n),
            XPathValue::NodeSet(ns) => ns
                .first()
                .map(|n| self.node_string_value(n))
                .unwrap_or_default(),
        }
    }

    pub(crate) fn to_bool(&self, val: &XPathValue) -> bool {
        match val {
            XPathValue::Boolean(b) => *b,
            XPathValue::Number(n) => !n.is_nan() && *n != 0.0,
            XPathValue::String(s) => !s.is_empty(),
            XPathValue::NodeSet(ns) => !ns.is_empty(),
        }
    }

    pub(crate) fn to_number(&self, val: &XPathValue) -> f64 {
        match val {
            XPathValue::Number(n) => *n,
            XPathValue::Boolean(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            XPathValue::String(s) => parse_xpath_number(s),
            XPathValue::NodeSet(_) => parse_xpath_number(&self.to_string(val)),
        }
    }

    fn compare_values(
        &mut self,
        op: BinaryOp,
        lhs: &XPathValue,
        rhs: &XPathValue,
    ) -> Result<bool, XPathError> {
        let is_eq = matches!(op, BinaryOp::Eq | BinaryOp::Neq);
        match (lhs, rhs) {
            (XPathValue::NodeSet(a), XPathValue::NodeSet(b)) => {
                // Pre-extract strings for `b` to avoid repeated text_content walks.
                let b_strs: Vec<String> = b.iter().map(|n| self.node_string_value(n)).collect();
                for na in a {
                    self.tick(1)?;
                    let sa = self.node_string_value(na);
                    for sb in &b_strs {
                        self.tick(1)?;
                        let ok = if is_eq {
                            cmp_str(op, &sa, sb)
                        } else {
                            cmp_num(op, parse_xpath_number(&sa), parse_xpath_number(sb))
                        };
                        if ok {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            }
            (XPathValue::NodeSet(ns), XPathValue::Boolean(b)) => {
                if is_eq {
                    Ok(cmp_bool(op, !ns.is_empty(), *b))
                } else {
                    let bnum = if *b { 1.0 } else { 0.0 };
                    for n in ns {
                        self.tick(1)?;
                        let a = parse_xpath_number(&self.node_string_value(n));
                        if cmp_num(op, a, bnum) {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                }
            }
            (XPathValue::Boolean(b), XPathValue::NodeSet(ns)) => {
                if is_eq {
                    Ok(cmp_bool(op, *b, !ns.is_empty()))
                } else {
                    let bnum = if *b { 1.0 } else { 0.0 };
                    for n in ns {
                        self.tick(1)?;
                        let a = parse_xpath_number(&self.node_string_value(n));
                        if cmp_num(op, bnum, a) {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                }
            }
            (XPathValue::NodeSet(ns), XPathValue::Number(num)) => {
                for n in ns {
                    self.tick(1)?;
                    let a = parse_xpath_number(&self.node_string_value(n));
                    if cmp_num(op, a, *num) {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            (XPathValue::Number(num), XPathValue::NodeSet(ns)) => {
                for n in ns {
                    self.tick(1)?;
                    let b = parse_xpath_number(&self.node_string_value(n));
                    if cmp_num(op, *num, b) {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            (XPathValue::NodeSet(ns), XPathValue::String(s)) => {
                for n in ns {
                    self.tick(1)?;
                    let a = self.node_string_value(n);
                    let ok = if is_eq {
                        cmp_str(op, &a, s)
                    } else {
                        cmp_num(op, parse_xpath_number(&a), parse_xpath_number(s))
                    };
                    if ok {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            (XPathValue::String(s), XPathValue::NodeSet(ns)) => {
                for n in ns {
                    self.tick(1)?;
                    let b = self.node_string_value(n);
                    let ok = if is_eq {
                        cmp_str(op, s, &b)
                    } else {
                        cmp_num(op, parse_xpath_number(s), parse_xpath_number(&b))
                    };
                    if ok {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            _ => {
                if is_eq {
                    if matches!(lhs, XPathValue::Boolean(_))
                        || matches!(rhs, XPathValue::Boolean(_))
                    {
                        Ok(cmp_bool(op, self.to_bool(lhs), self.to_bool(rhs)))
                    } else if matches!(lhs, XPathValue::Number(_))
                        || matches!(rhs, XPathValue::Number(_))
                    {
                        Ok(cmp_num(op, self.to_number(lhs), self.to_number(rhs)))
                    } else {
                        Ok(cmp_str(op, &self.to_string(lhs), &self.to_string(rhs)))
                    }
                } else {
                    Ok(cmp_num(op, self.to_number(lhs), self.to_number(rhs)))
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Core Function Library (XPath 1.0 §4 — all 27 functions)
    // ------------------------------------------------------------------------

    fn eval_function(
        &mut self,
        prefix: Option<&str>,
        name: &str,
        args: &[Expr],
        ctx: &StepCtx,
    ) -> Result<XPathValue, XPathError> {
        if let Some(p) = prefix {
            // Ensure prefix resolves (throws NamespaceError if unbound), then unknown function.
            let _ = self.resolve_prefix(p)?;
            return Err(XPathError::Syntax(format!(
                "Unknown XPath function '{p}:{name}()'"
            )));
        }
        match name {
            // --- Node Set Functions ---
            "last" => {
                check_arity(name, args.len(), 0, 0)?;
                Ok(XPathValue::Number(ctx.size as f64))
            }
            "position" => {
                check_arity(name, args.len(), 0, 0)?;
                Ok(XPathValue::Number(ctx.position as f64))
            }
            "count" => {
                check_arity(name, args.len(), 1, 1)?;
                let val = self.eval_expr(&args[0], ctx)?;
                let XPathValue::NodeSet(ns) = val else {
                    return Err(XPathError::Type(String::from(
                        "count() argument must be a node-set",
                    )));
                };
                Ok(XPathValue::Number(ns.len() as f64))
            }
            "id" => {
                check_arity(name, args.len(), 1, 1)?;
                let val = self.eval_expr(&args[0], ctx)?;
                let mut ids: HashSet<String> = HashSet::new();
                match val {
                    XPathValue::NodeSet(ns) => {
                        for n in &ns {
                            for tok in split_xpath_ws(&self.node_string_value(n)) {
                                ids.insert(tok.to_owned());
                            }
                        }
                    }
                    other => {
                        for tok in split_xpath_ws(&self.to_string(&other)) {
                            ids.insert(tok.to_owned());
                        }
                    }
                }
                if ids.is_empty() {
                    return Ok(XPathValue::NodeSet(Vec::new()));
                }
                let mut found = Vec::new();
                let mut stack = vec![self.root];
                while let Some(id) = stack.pop() {
                    self.tick(1)?;
                    if let Some(next) = self.doc.nodes.get(id.0).and_then(|n| n.next_sibling)
                        && id != self.root
                    {
                        stack.push(next);
                    }
                    if let Some(first) = self.doc.nodes.get(id.0).and_then(|n| n.first_child) {
                        stack.push(first);
                    }
                    if let Some(el) = self.doc.as_element(id)
                        && let Some(el_id) = el.id.as_deref()
                        && ids.contains(el_id)
                    {
                        found.push(XPathNode::Dom(id));
                    }
                }
                Ok(XPathValue::NodeSet(found))
            }
            "local-name" => {
                check_arity(name, args.len(), 0, 1)?;
                let target = self.first_node_or_context(args, ctx)?;
                let s = target
                    .map(|n| self.node_local_name(&n))
                    .unwrap_or_default();
                Ok(XPathValue::String(s))
            }
            "namespace-uri" => {
                check_arity(name, args.len(), 0, 1)?;
                let target = self.first_node_or_context(args, ctx)?;
                let s = target
                    .map(|n| self.node_namespace_uri(&n))
                    .unwrap_or_default();
                Ok(XPathValue::String(s))
            }
            "name" => {
                check_arity(name, args.len(), 0, 1)?;
                let target = self.first_node_or_context(args, ctx)?;
                let s = target.map(|n| self.node_name(&n)).unwrap_or_default();
                Ok(XPathValue::String(s))
            }

            // --- String Functions ---
            "string" => {
                check_arity(name, args.len(), 0, 1)?;
                if args.is_empty() {
                    Ok(XPathValue::String(self.node_string_value(&ctx.node)))
                } else {
                    let v = self.eval_expr(&args[0], ctx)?;
                    Ok(XPathValue::String(self.to_string(&v)))
                }
            }
            "concat" => {
                check_arity(name, args.len(), 2, usize::MAX)?;
                let mut out = String::new();
                for arg in args {
                    let v = self.eval_expr(arg, ctx)?;
                    out.push_str(&self.to_string(&v));
                }
                Ok(XPathValue::String(out))
            }
            "starts-with" => {
                check_arity(name, args.len(), 2, 2)?;
                let a = self.eval_str(&args[0], ctx)?;
                let b = self.eval_str(&args[1], ctx)?;
                Ok(XPathValue::Boolean(a.starts_with(&b)))
            }
            "contains" => {
                check_arity(name, args.len(), 2, 2)?;
                let a = self.eval_str(&args[0], ctx)?;
                let b = self.eval_str(&args[1], ctx)?;
                Ok(XPathValue::Boolean(a.contains(&b)))
            }
            "substring-before" => {
                check_arity(name, args.len(), 2, 2)?;
                let a = self.eval_str(&args[0], ctx)?;
                let b = self.eval_str(&args[1], ctx)?;
                let res = match a.find(&b) {
                    Some(idx) => a[..idx].to_owned(),
                    None => String::new(),
                };
                Ok(XPathValue::String(res))
            }
            "substring-after" => {
                check_arity(name, args.len(), 2, 2)?;
                let a = self.eval_str(&args[0], ctx)?;
                let b = self.eval_str(&args[1], ctx)?;
                let res = match a.find(&b) {
                    Some(idx) => a[idx + b.len()..].to_owned(),
                    None => String::new(),
                };
                Ok(XPathValue::String(res))
            }
            "substring" => {
                check_arity(name, args.len(), 2, 3)?;
                let s = self.eval_str(&args[0], ctx)?;
                let start_v = self.eval_expr(&args[1], ctx)?;
                let start = xpath_round(self.to_number(&start_v));
                let end = if args.len() == 3 {
                    let len_v = self.eval_expr(&args[2], ctx)?;
                    Some(start + xpath_round(self.to_number(&len_v)))
                } else {
                    None
                };
                let mut out = String::new();
                if !start.is_nan() && !end.is_some_and(f64::is_nan) {
                    for (idx, ch) in s.chars().enumerate() {
                        let pos = (idx + 1) as f64;
                        if pos >= start && end.is_none_or(|e| pos < e) {
                            out.push(ch);
                        }
                    }
                }
                Ok(XPathValue::String(out))
            }
            "string-length" => {
                check_arity(name, args.len(), 0, 1)?;
                let s = if args.is_empty() {
                    self.node_string_value(&ctx.node)
                } else {
                    self.eval_str(&args[0], ctx)?
                };
                Ok(XPathValue::Number(s.chars().count() as f64))
            }
            "normalize-space" => {
                check_arity(name, args.len(), 0, 1)?;
                let s = if args.is_empty() {
                    self.node_string_value(&ctx.node)
                } else {
                    self.eval_str(&args[0], ctx)?
                };
                let normalized = split_xpath_ws(&s).collect::<Vec<_>>().join(" ");
                Ok(XPathValue::String(normalized))
            }
            "translate" => {
                check_arity(name, args.len(), 3, 3)?;
                let s = self.eval_str(&args[0], ctx)?;
                let from: Vec<char> = self.eval_str(&args[1], ctx)?.chars().collect();
                let to: Vec<char> = self.eval_str(&args[2], ctx)?.chars().collect();
                let mut out = String::with_capacity(s.len());
                for ch in s.chars() {
                    if let Some(pos) = from.iter().position(|&c| c == ch) {
                        if let Some(&rep) = to.get(pos) {
                            out.push(rep);
                        }
                    } else {
                        out.push(ch);
                    }
                }
                Ok(XPathValue::String(out))
            }

            // --- Boolean Functions ---
            "boolean" => {
                check_arity(name, args.len(), 1, 1)?;
                let v = self.eval_expr(&args[0], ctx)?;
                Ok(XPathValue::Boolean(self.to_bool(&v)))
            }
            "not" => {
                check_arity(name, args.len(), 1, 1)?;
                let v = self.eval_expr(&args[0], ctx)?;
                Ok(XPathValue::Boolean(!self.to_bool(&v)))
            }
            "true" => {
                check_arity(name, args.len(), 0, 0)?;
                Ok(XPathValue::Boolean(true))
            }
            "false" => {
                check_arity(name, args.len(), 0, 0)?;
                Ok(XPathValue::Boolean(false))
            }
            "lang" => {
                check_arity(name, args.len(), 1, 1)?;
                let target = self.eval_str(&args[0], ctx)?.to_ascii_lowercase();
                let mut cur = match ctx.node {
                    XPathNode::Dom(id) | XPathNode::Attr(id, _) => Some(id),
                };
                let mut found_lang: Option<String> = None;
                while let Some(id) = cur {
                    if let Some(el) = self.doc.as_element(id) {
                        if let Some(l) = el.get_attr("xml:lang").or_else(|| el.get_attr("lang")) {
                            found_lang = Some(l.to_ascii_lowercase());
                            break;
                        }
                    }
                    cur = self.doc.nodes.get(id.0).and_then(|n| n.parent);
                }
                let matched = found_lang.is_some_and(|l| {
                    l == target
                        || (l.len() > target.len()
                            && l.starts_with(&target)
                            && l.as_bytes()[target.len()] == b'-')
                });
                Ok(XPathValue::Boolean(matched))
            }

            // --- Number Functions ---
            "number" => {
                check_arity(name, args.len(), 0, 1)?;
                if args.is_empty() {
                    let s = self.node_string_value(&ctx.node);
                    Ok(XPathValue::Number(parse_xpath_number(&s)))
                } else {
                    let v = self.eval_expr(&args[0], ctx)?;
                    Ok(XPathValue::Number(self.to_number(&v)))
                }
            }
            "sum" => {
                check_arity(name, args.len(), 1, 1)?;
                let v = self.eval_expr(&args[0], ctx)?;
                let XPathValue::NodeSet(ns) = v else {
                    return Err(XPathError::Type(String::from(
                        "sum() argument must be a node-set",
                    )));
                };
                let mut total = 0.0;
                for n in &ns {
                    total += parse_xpath_number(&self.node_string_value(n));
                }
                Ok(XPathValue::Number(total))
            }
            "floor" => {
                check_arity(name, args.len(), 1, 1)?;
                let v = self.eval_expr(&args[0], ctx)?;
                Ok(XPathValue::Number(self.to_number(&v).floor()))
            }
            "ceiling" => {
                check_arity(name, args.len(), 1, 1)?;
                let v = self.eval_expr(&args[0], ctx)?;
                Ok(XPathValue::Number(self.to_number(&v).ceil()))
            }
            "round" => {
                check_arity(name, args.len(), 1, 1)?;
                let v = self.eval_expr(&args[0], ctx)?;
                Ok(XPathValue::Number(xpath_round(self.to_number(&v))))
            }

            _ => Err(XPathError::Syntax(format!(
                "Unknown XPath function '{name}()'"
            ))),
        }
    }

    fn eval_str(&mut self, expr: &Expr, ctx: &StepCtx) -> Result<String, XPathError> {
        let v = self.eval_expr(expr, ctx)?;
        Ok(self.to_string(&v))
    }

    fn first_node_or_context(
        &mut self,
        args: &[Expr],
        ctx: &StepCtx,
    ) -> Result<Option<XPathNode>, XPathError> {
        if args.is_empty() {
            Ok(Some(ctx.node.clone()))
        } else {
            let v = self.eval_expr(&args[0], ctx)?;
            let XPathValue::NodeSet(ns) = v else {
                return Err(XPathError::Type(String::from(
                    "Function argument must be a node-set",
                )));
            };
            Ok(ns.into_iter().next())
        }
    }

    fn node_local_name(&self, node: &XPathNode) -> String {
        match node {
            XPathNode::Dom(id) => self
                .doc
                .as_element(*id)
                .map(|el| el.local_name().to_owned())
                .or_else(|| self.doc.pi_target(*id).map(str::to_owned))
                .unwrap_or_default(),
            XPathNode::Attr(_, name) => name.rsplit(':').next().unwrap_or(name).to_owned(),
        }
    }

    fn node_name(&self, node: &XPathNode) -> String {
        match node {
            XPathNode::Dom(id) => self
                .doc
                .as_element(*id)
                .map(|el| el.qualified_name.clone())
                .or_else(|| self.doc.pi_target(*id).map(str::to_owned))
                .unwrap_or_default(),
            XPathNode::Attr(_, name) => name.clone(),
        }
    }

    fn node_namespace_uri(&self, node: &XPathNode) -> String {
        match node {
            XPathNode::Dom(id) => self
                .doc
                .as_element(*id)
                .and_then(|el| el.namespace_uri.as_deref().map(str::to_owned))
                .unwrap_or_default(),
            XPathNode::Attr(owner, name) => {
                attr_namespace_uri(self.doc, *owner, name).unwrap_or_default()
            }
        }
    }
}

// ----------------------------------------------------------------------------
// Standalone helpers
// ----------------------------------------------------------------------------

fn attr_namespace_uri(doc: &Document, owner: NodeId, attr_name: &str) -> Option<String> {
    let (prefix, _) = attr_name.split_once(':')?;
    if prefix == "xml" {
        return Some(String::from(XML_NS));
    }
    if prefix == "xmlns" {
        return Some(String::from("http://www.w3.org/2000/xmlns/"));
    }
    let decl_key = format!("xmlns:{prefix}");
    let mut cur = Some(owner);
    while let Some(id) = cur {
        if let Some(el) = doc.as_element(id) {
            if let Some((_, val)) = el.attributes.iter().find(|(k, _)| k == &decl_key) {
                return if val.is_empty() {
                    None
                } else {
                    Some(val.clone())
                };
            }
            if el.prefix() == Some(prefix)
                && let Some(uri) = el.namespace_uri.as_deref()
                && !uri.is_empty()
            {
                return Some(uri.to_owned());
            }
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    None
}

fn is_text_node(doc: &Document, id: NodeId) -> bool {
    matches!(doc.nodes.get(id.0).map(|n| &n.kind), Some(NodeKind::Text(_)))
}

fn canonical_text_node(doc: &Document, id: NodeId) -> NodeId {
    if !is_text_node(doc, id) {
        return id;
    }
    let mut head = id;
    while let Some(prev) = doc.nodes.get(head.0).and_then(|n| n.prev_sibling) {
        if is_text_node(doc, prev) {
            head = prev;
        } else {
            break;
        }
    }
    head
}

fn text_run_is_empty(doc: &Document, head: NodeId) -> bool {
    let mut cur = Some(head);
    while let Some(id) = cur {
        match doc.nodes.get(id.0).map(|n| &n.kind) {
            Some(NodeKind::Text(s)) => {
                if !s.is_empty() {
                    return false;
                }
                cur = doc.nodes[id.0].next_sibling;
            }
            _ => break,
        }
    }
    true
}

/// Returns true for DOM nodes not exposed as distinct XPath nodes:
/// `DocumentType` nodes, continuation `Text` nodes inside an adjacent text run,
/// and all-empty text runs (XPath 1.0 §5.7 / DOM Level 3 XPath §1.3).
fn is_skipped_dom_node(doc: &Document, id: NodeId) -> bool {
    match doc.nodes.get(id.0).map(|n| &n.kind) {
        Some(NodeKind::Doctype(_)) => true,
        Some(NodeKind::Text(_)) => {
            doc.nodes[id.0]
                .prev_sibling
                .is_some_and(|p| is_text_node(doc, p))
                || text_run_is_empty(doc, id)
        }
        _ => false,
    }
}

fn tree_root(doc: &Document, node: &XPathNode) -> NodeId {
    let mut cur = match *node {
        XPathNode::Dom(id) | XPathNode::Attr(id, _) => id,
    };
    while let Some(parent) = doc.nodes.get(cur.0).and_then(|n| n.parent) {
        cur = parent;
    }
    cur
}

fn node_order_key(
    doc: &Document,
    preorder: &HashMap<NodeId, usize>,
    node: &XPathNode,
) -> (usize, usize) {
    match node {
        XPathNode::Dom(id) => (*preorder.get(id).unwrap_or(&usize::MAX), 0),
        XPathNode::Attr(owner, name) => {
            let base = *preorder.get(owner).unwrap_or(&usize::MAX);
            let attr_idx = doc
                .as_element(*owner)
                .and_then(|el| el.attributes.iter().position(|(k, _)| k == name))
                .unwrap_or(usize::MAX - 1);
            (base, attr_idx.saturating_add(1))
        }
    }
}

fn check_arity(name: &str, got: usize, min: usize, max: usize) -> Result<(), XPathError> {
    if got < min || got > max {
        return Err(XPathError::Syntax(format!(
            "Invalid number of arguments ({got}) for XPath function '{name}()'"
        )));
    }
    Ok(())
}

fn split_xpath_ws(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'))
        .filter(|part| !part.is_empty())
}

fn cmp_bool(op: BinaryOp, a: bool, b: bool) -> bool {
    match op {
        BinaryOp::Eq => a == b,
        BinaryOp::Neq => a != b,
        _ => cmp_num(op, f64::from(u8::from(a)), f64::from(u8::from(b))),
    }
}

fn cmp_str(op: BinaryOp, a: &str, b: &str) -> bool {
    match op {
        BinaryOp::Eq => a == b,
        BinaryOp::Neq => a != b,
        _ => cmp_num(op, parse_xpath_number(a), parse_xpath_number(b)),
    }
}

fn cmp_num(op: BinaryOp, a: f64, b: f64) -> bool {
    match op {
        BinaryOp::Eq => a == b,
        BinaryOp::Neq => a != b,
        BinaryOp::Lt => a < b,
        BinaryOp::Le => a <= b,
        BinaryOp::Gt => a > b,
        BinaryOp::Ge => a >= b,
        _ => false,
    }
}

/// XPath 1.0 §4.4 `number()` string-to-number conversion.
pub(crate) fn parse_xpath_number(s: &str) -> f64 {
    let trimmed = s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if trimmed.is_empty() {
        return f64::NAN;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    if bytes[i] == b'-' {
        i += 1;
        if i >= bytes.len() {
            return f64::NAN;
        }
    }
    let mut has_digit = false;
    let mut has_dot = false;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => has_digit = true,
            b'.' if !has_dot => has_dot = true,
            _ => return f64::NAN,
        }
        i += 1;
    }
    if !has_digit {
        return f64::NAN;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

/// XPath 1.0 §4.2 `string()` number-to-string conversion.
pub(crate) fn format_xpath_number(n: f64) -> String {
    if n.is_nan() {
        return String::from("NaN");
    }
    if n == 0.0 {
        return String::from("0");
    }
    if n.is_infinite() {
        return if n.is_sign_negative() {
            String::from("-Infinity")
        } else {
            String::from("Infinity")
        };
    }
    if n.fract() == 0.0 && n.abs() < 1e20 {
        return format!("{n:.0}");
    }
    format!("{n}")
}

/// XPath 1.0 §4.4 `round()` — rounds half toward +Infinity, preserving `-0.0`.
pub(crate) fn xpath_round(n: f64) -> f64 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return n;
    }
    if (-0.5..0.0).contains(&n) {
        return -0.0;
    }
    let f = n.floor();
    if n - f >= 0.5 { f + 1.0 } else { f }
}
