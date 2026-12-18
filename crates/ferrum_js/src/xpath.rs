//! W3C DOM XPath 1.0 (`Document.prototype.evaluate`, `XPathResult`, `XPathExpression`, `XPathEvaluator`).

mod ast;
mod eval;
mod parser;

use std::collections::HashMap;

use ferrum_html::{Document, NodeId, NodeKind};

use crate::{
    JsRuntime, JsVal, ObjId, channels,
    value::ObjectKind,
    web_apis::{unwrap_dom_node, wrap_dom_node, wrap_sub_document},
};

use ast::{XPathError, XPathNode, XPathValue};
use eval::EvalContext;

// XPathResult type constants (W3C DOM Level 3 XPath)
const ANY_TYPE: u16 = 0;
const NUMBER_TYPE: u16 = 1;
const STRING_TYPE: u16 = 2;
const BOOLEAN_TYPE: u16 = 3;
const UNORDERED_NODE_ITERATOR_TYPE: u16 = 4;
const ORDERED_NODE_ITERATOR_TYPE: u16 = 5;
const UNORDERED_NODE_SNAPSHOT_TYPE: u16 = 6;
const ORDERED_NODE_SNAPSHOT_TYPE: u16 = 7;
const ANY_UNORDERED_NODE_TYPE: u16 = 8;
const FIRST_ORDERED_NODE_TYPE: u16 = 9;

const XPATH_RESULT_CONSTANTS: &[(&str, f64)] = &[
    ("ANY_TYPE", 0.0),
    ("NUMBER_TYPE", 1.0),
    ("STRING_TYPE", 2.0),
    ("BOOLEAN_TYPE", 3.0),
    ("UNORDERED_NODE_ITERATOR_TYPE", 4.0),
    ("ORDERED_NODE_ITERATOR_TYPE", 5.0),
    ("UNORDERED_NODE_SNAPSHOT_TYPE", 6.0),
    ("ORDERED_NODE_SNAPSHOT_TYPE", 7.0),
    ("ANY_UNORDERED_NODE_TYPE", 8.0),
    ("FIRST_ORDERED_NODE_TYPE", 9.0),
];

// Hidden internal slot names (NUL-prefixed, non-enumerable; traced automatically by GC).
const SLOT_RESULT_BRAND: &str = "\0xpath_result";
const SLOT_RESULT_TYPE: &str = "\0xpath_type";
const SLOT_RESULT_NUM: &str = "\0xpath_num";
const SLOT_RESULT_STR: &str = "\0xpath_str";
const SLOT_RESULT_BOOL: &str = "\0xpath_bool";
const SLOT_RESULT_NODES: &str = "\0xpath_nodes";
const SLOT_RESULT_INDEX: &str = "\0xpath_index";
const SLOT_RESULT_DOC_GEN: &str = "\0xpath_doc_gen";
const SLOT_RESULT_TREE_ROOT: &str = "\0xpath_tree_root";

const SLOT_EXPR_BRAND: &str = "\0xpath_expr";
const SLOT_EXPR_SOURCE: &str = "\0xpath_source";
const SLOT_EXPR_NSMAP: &str = "\0xpath_nsmap";

const SLOT_NS_NODE: &str = "\0xpath_ns_node";

fn dom_type_error(rt: &mut JsRuntime, msg: &str) -> JsVal {
    crate::errors::dom(rt, "TypeError", msg, Some(52))
}

fn dom_syntax_error(rt: &mut JsRuntime, msg: &str) -> JsVal {
    crate::errors::dom(rt, "SyntaxError", msg, Some(12))
}

fn dom_namespace_error(rt: &mut JsRuntime, msg: &str) -> JsVal {
    crate::errors::dom(rt, "NamespaceError", msg, Some(14))
}

fn dom_invalid_state_error(rt: &mut JsRuntime, msg: &str) -> JsVal {
    crate::errors::dom(rt, "InvalidStateError", msg, Some(11))
}

fn dom_not_supported_error(rt: &mut JsRuntime, msg: &str) -> JsVal {
    crate::errors::dom(rt, "NotSupportedError", msg, Some(9))
}

fn map_xpath_error(rt: &mut JsRuntime, err: XPathError) -> JsVal {
    match err {
        XPathError::Syntax(m) => dom_syntax_error(rt, &m),
        XPathError::Namespace(m) => dom_namespace_error(rt, &m),
        XPathError::Type(m) => dom_type_error(rt, &m),
        XPathError::Limit(m) => rt.throw_str(format!("RangeError: {m}")),
    }
}

fn wrap_xpath_node(rt: &mut JsRuntime, node: &XPathNode) -> JsVal {
    match node {
        XPathNode::Dom(id) => {
            if *id != rt.doc.root()
                && matches!(rt.doc.nodes.get(id.0).map(|n| &n.kind), Some(NodeKind::Document))
            {
                wrap_sub_document(rt, *id)
            } else {
                wrap_dom_node(rt, *id)
            }
        }
        XPathNode::Attr(owner, name) => {
            if let Some(&o) = rt.attributes.get(&(*owner, name.clone())) {
                return JsVal::Object(o);
            }
            let val = rt.doc.get_attribute(*owner, name).unwrap_or_default();
            let o = rt.alloc_obj(
                Some(rt.dom_interfaces["Attr"]),
                ObjectKind::Attribute(Box::new((Some(*owner), name.clone(), val))),
            );
            rt.attributes.insert((*owner, name.clone()), o);
            JsVal::Object(o)
        }
    }
}

fn unwrap_context_node(rt: &mut JsRuntime, val: &JsVal) -> Result<XPathNode, JsVal> {
    if let Some(nid) = unwrap_dom_node(rt, val) {
        return Ok(XPathNode::Dom(nid));
    }
    if let JsVal::Object(oid) = val
        && let ObjectKind::Attribute(attr_data) = &rt.heap[oid.0].kind
        && let Some(owner) = attr_data.0
    {
        return Ok(XPathNode::Attr(owner, attr_data.1.clone()));
    }
    Err(rt.throw_str("TypeError: contextNode is not a Node"))
}

fn node_lookup_namespace_uri(doc: &Document, node: NodeId, prefix: &str) -> Option<String> {
    if prefix == "xml" {
        return Some(String::from("http://www.w3.org/XML/1998/namespace"));
    }
    if prefix == "xmlns" {
        return Some(String::from("http://www.w3.org/2000/xmlns/"));
    }
    let start = match doc.nodes.get(node.0).map(|n| &n.kind) {
        Some(NodeKind::Document) => doc
            .child_ids(node)
            .find(|&c| doc.as_element(c).is_some()),
        Some(NodeKind::Element(_)) => Some(node),
        _ => doc.nodes.get(node.0).and_then(|n| n.parent),
    };
    let mut cur = start;
    while let Some(id) = cur {
        if let Some(el) = doc.as_element(id) {
            if prefix.is_empty() {
                if el.prefix().is_none()
                    && let Some(uri) = el.namespace_uri.as_deref()
                    && !uri.is_empty()
                {
                    return Some(uri.to_owned());
                }
                if let Some((_, val)) = el.attributes.iter().find(|(k, _)| k == "xmlns") {
                    return if val.is_empty() {
                        None
                    } else {
                        Some(val.clone())
                    };
                }
            } else {
                if el.prefix() == Some(prefix)
                    && let Some(uri) = el.namespace_uri.as_deref()
                    && !uri.is_empty()
                {
                    return Some(uri.to_owned());
                }
                let attr_key = format!("xmlns:{prefix}");
                if let Some((_, val)) = el.attributes.iter().find(|(k, _)| k == &attr_key) {
                    return if val.is_empty() {
                        None
                    } else {
                        Some(val.clone())
                    };
                }
            }
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    None
}

fn resolve_prefixes(
    rt: &mut JsRuntime,
    expr: &ast::Expr,
    resolver: Option<&JsVal>,
) -> Result<HashMap<String, String>, JsVal> {
    let mut prefixes = Vec::new();
    expr.collect_prefixes(&mut prefixes);
    let mut map = HashMap::new();
    for prefix in prefixes {
        if prefix == "xml" {
            map.insert(
                String::from("xml"),
                String::from("http://www.w3.org/XML/1998/namespace"),
            );
            continue;
        }
        let resolved = match resolver {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(res_val) => call_ns_resolver(rt, res_val, prefix)?,
        };
        let Some(uri) = resolved.filter(|u| !u.is_empty()) else {
            return Err(dom_namespace_error(
                rt,
                &format!("Unresolvable namespace prefix '{prefix}'"),
            ));
        };
        map.insert(prefix.to_owned(), uri);
    }
    Ok(map)
}

fn call_ns_resolver(
    rt: &mut JsRuntime,
    resolver: &JsVal,
    prefix: &str,
) -> Result<Option<String>, JsVal> {
    let JsVal::Object(oid) = *resolver else {
        return Err(rt.throw_str(
            "TypeError: XPathNSResolver must be a function or an object with lookupNamespaceURI",
        ));
    };
    let ret = if rt.is_callable(oid) {
        rt.call_function(oid, JsVal::Undefined, &[JsVal::str(prefix)])?
    } else {
        let lookup = rt.get_prop(resolver, "lookupNamespaceURI")?;
        if let JsVal::Object(fn_id) = lookup
            && rt.is_callable(fn_id)
        {
            rt.call_function(fn_id, resolver.clone(), &[JsVal::str(prefix)])?
        } else if let Some(nid) = unwrap_dom_node(rt, resolver) {
            return Ok(node_lookup_namespace_uri(&rt.doc, nid, prefix));
        } else {
            return Err(rt.throw_str(
                "TypeError: XPathNSResolver does not have a callable lookupNamespaceURI method",
            ));
        }
    };
    match ret {
        JsVal::Null | JsVal::Undefined => Ok(None),
        other => Ok(Some(rt.checked_text(&other)?.to_string())),
    }
}

fn is_xpath_result(rt: &JsRuntime, oid: ObjId) -> bool {
    matches!(
        rt.heap[oid.0].props.get(SLOT_RESULT_BRAND).map(|s| &s.value),
        Some(JsVal::Bool(true))
    )
}

fn require_xpath_result(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(oid) = *this
        && is_xpath_result(rt, oid)
    {
        return Ok(oid);
    }
    Err(rt.throw_str("TypeError: Illegal invocation (expected XPathResult)"))
}

fn result_type_of(rt: &JsRuntime, oid: ObjId) -> u16 {
    match rt.heap[oid.0].props.get(SLOT_RESULT_TYPE).map(|s| &s.value) {
        Some(JsVal::Number(n)) => *n as u16,
        _ => 0,
    }
}

fn result_doc_gen(rt: &JsRuntime, oid: ObjId) -> u64 {
    match rt.heap[oid.0].props.get(SLOT_RESULT_DOC_GEN).map(|s| &s.value) {
        Some(JsVal::Number(n)) => *n as u64,
        _ => 0,
    }
}

fn result_tree_root(rt: &JsRuntime, oid: ObjId) -> NodeId {
    match rt.heap[oid.0]
        .props
        .get(SLOT_RESULT_TREE_ROOT)
        .map(|s| &s.value)
    {
        Some(JsVal::Number(n)) => NodeId(*n as usize),
        _ => rt.doc.root(),
    }
}

fn iterator_invalidated(rt: &JsRuntime, oid: ObjId) -> bool {
    let saved_root = result_tree_root(rt, oid);
    rt.doc.tree_root_id(saved_root) != saved_root
        || rt.doc.tree_mutation_generation(saved_root) != result_doc_gen(rt, oid)
}

fn context_is_html_document(rt: &JsRuntime, context_node: &XPathNode) -> bool {
    let nid = match *context_node {
        XPathNode::Dom(id) | XPathNode::Attr(id, _) => id,
    };
    let doc_id = if matches!(rt.doc.nodes.get(nid.0).map(|n| &n.kind), Some(NodeKind::Document)) {
        nid
    } else {
        rt.doc
            .nodes
            .get(nid.0)
            .map(|n| n.owner_doc)
            .unwrap_or_else(|| rt.doc.root())
    };
    let wrapper = rt.dom_wrappers.get(&doc_id).copied();
    if let Some(oid) = wrapper
        && let Some(JsVal::Str(ct)) = rt.heap[oid.0].props.get("contentType").map(|s| &s.value)
    {
        return ct.eq_ignore_ascii_case("text/html");
    }
    // Main documents and HTML iframe subdocuments default to HTML unless explicitly
    // marked with an XML `contentType` (via `createDocument` or `DOMParser`).
    true
}

fn eval_compiled(
    rt: &mut JsRuntime,
    expr: &ast::Expr,
    namespaces: &HashMap<String, String>,
    context_val: &JsVal,
    req_type: u16,
    result_arg: Option<&JsVal>,
) -> Result<JsVal, JsVal> {
    let context_node = unwrap_context_node(rt, context_val)?;
    let context_nid = match &context_node {
        XPathNode::Dom(id) | XPathNode::Attr(id, _) => *id,
    };
    let tree_root = rt.doc.tree_root_id(context_nid);
    let doc_gen = rt.doc.tree_mutation_generation(tree_root) as f64;
    let is_html_doc = context_is_html_document(rt, &context_node);
    // Evaluate in a sub-scope so the immutable borrow of `rt.doc` ends before allocating JS objects.
    let eval_res: Result<(XPathValue, f64, String, bool), XPathError> = (|| {
        let mut ctx = EvalContext::new(&rt.doc, &context_node, namespaces, is_html_doc);
        let val = ctx.evaluate(expr, context_node)?;
        let n = ctx.to_number(&val);
        let s = ctx.to_string(&val);
        let b = ctx.to_bool(&val);
        Ok((val, n, s, b))
    })();
    let (value, num_if_needed, str_if_needed, bool_if_needed) =
        eval_res.map_err(|e| map_xpath_error(rt, e))?;

    if req_type > FIRST_ORDERED_NODE_TYPE {
        return Err(dom_not_supported_error(
            rt,
            &format!("Unsupported XPathResult type: {req_type}"),
        ));
    }

    let resolved_type = if req_type == ANY_TYPE {
        match &value {
            XPathValue::Number(_) => NUMBER_TYPE,
            XPathValue::String(_) => STRING_TYPE,
            XPathValue::Boolean(_) => BOOLEAN_TYPE,
            XPathValue::NodeSet(_) => UNORDERED_NODE_ITERATOR_TYPE,
        }
    } else {
        req_type
    };

    let (num_val, str_val, bool_val, nodes_vec) = match resolved_type {
        NUMBER_TYPE => (num_if_needed, String::new(), false, Vec::new()),
        STRING_TYPE => (0.0, str_if_needed, false, Vec::new()),
        BOOLEAN_TYPE => (0.0, String::new(), bool_if_needed, Vec::new()),
        UNORDERED_NODE_ITERATOR_TYPE
        | ORDERED_NODE_ITERATOR_TYPE
        | UNORDERED_NODE_SNAPSHOT_TYPE
        | ORDERED_NODE_SNAPSHOT_TYPE
        | ANY_UNORDERED_NODE_TYPE
        | FIRST_ORDERED_NODE_TYPE => {
            let XPathValue::NodeSet(ns) = value else {
                return Err(dom_type_error(
                    rt,
                    "The XPath expression did not evaluate to a node-set.",
                ));
            };
            (0.0, String::new(), false, ns)
        }
        _ => unreachable!(),
    };

    let res_obj = match result_arg {
        None | Some(JsVal::Null) | Some(JsVal::Undefined) => {
            let proto = rt.dom_interfaces["XPathResult"];
            let oid = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
            rt.set_hidden(oid, SLOT_RESULT_BRAND, JsVal::Bool(true));
            oid
        }
        Some(JsVal::Object(oid)) if is_xpath_result(rt, *oid) => *oid,
        Some(_) => {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'evaluate': parameter 'result' is not of type 'XPathResult'.",
            ));
        }
    };

    let wrapped_nodes: Vec<JsVal> = match resolved_type {
        ANY_UNORDERED_NODE_TYPE | FIRST_ORDERED_NODE_TYPE => nodes_vec
            .first()
            .map(|n| wrap_xpath_node(rt, n))
            .into_iter()
            .collect(),
        _ => nodes_vec.iter().map(|n| wrap_xpath_node(rt, n)).collect(),
    };
    let nodes_arr = rt.alloc_array(wrapped_nodes);

    rt.set_hidden(
        res_obj,
        SLOT_RESULT_TYPE,
        JsVal::Number(f64::from(resolved_type)),
    );
    rt.set_hidden(res_obj, SLOT_RESULT_NUM, JsVal::Number(num_val));
    rt.set_hidden(res_obj, SLOT_RESULT_STR, JsVal::str(str_val));
    rt.set_hidden(res_obj, SLOT_RESULT_BOOL, JsVal::Bool(bool_val));
    rt.set_hidden(res_obj, SLOT_RESULT_NODES, JsVal::Object(nodes_arr));
    rt.set_hidden(res_obj, SLOT_RESULT_INDEX, JsVal::Number(0.0));
    rt.set_hidden(res_obj, SLOT_RESULT_DOC_GEN, JsVal::Number(doc_gen));
    rt.set_hidden(
        res_obj,
        SLOT_RESULT_TREE_ROOT,
        JsVal::Number(tree_root.0 as f64),
    );

    Ok(JsVal::Object(res_obj))
}

fn parse_result_type_arg(val: Option<&JsVal>) -> u16 {
    match val {
        None | Some(JsVal::Undefined) | Some(JsVal::Null) => ANY_TYPE,
        Some(v) => v.to_u32() as u16,
    }
}

fn method_evaluate(rt: &mut JsRuntime, _this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    if args.len() < 2 {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'evaluate': 2 arguments required.",
        ));
    }
    let expr_src = rt.checked_text(&args[0])?.to_string();
    let parsed = parser::parse(&expr_src).map_err(|e| map_xpath_error(rt, e))?;
    let namespaces = resolve_prefixes(rt, &parsed, args.get(2))?;
    let req_type = parse_result_type_arg(args.get(3));
    eval_compiled(rt, &parsed, &namespaces, &args[1], req_type, args.get(4))
}

fn method_create_expression(
    rt: &mut JsRuntime,
    _this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(expr_val) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'createExpression': 1 argument required.",
        ));
    };
    let expr_src = rt.checked_text(expr_val)?.to_string();
    let parsed = parser::parse(&expr_src).map_err(|e| map_xpath_error(rt, e))?;
    let namespaces = resolve_prefixes(rt, &parsed, args.get(1))?;

    let ns_obj = rt.alloc_obj(None, ObjectKind::Ordinary);
    for (k, v) in namespaces {
        rt.set_prop_raw(ns_obj, &k, JsVal::str(v));
    }

    let proto = rt.dom_interfaces["XPathExpression"];
    let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.set_hidden(obj, SLOT_EXPR_BRAND, JsVal::Bool(true));
    rt.set_hidden(obj, SLOT_EXPR_SOURCE, JsVal::str(expr_src));
    rt.set_hidden(obj, SLOT_EXPR_NSMAP, JsVal::Object(ns_obj));
    Ok(JsVal::Object(obj))
}

fn method_create_ns_resolver(
    rt: &mut JsRuntime,
    _this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(node_val) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'createNSResolver': 1 argument required.",
        ));
    };
    if matches!(node_val, JsVal::Null | JsVal::Undefined) {
        return Ok(JsVal::Null);
    }
    let Some(_nid) = unwrap_dom_node(rt, node_val) else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'createNSResolver': parameter 1 is not of type 'Node'.",
        ));
    };
    let obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
    rt.set_hidden(obj, SLOT_NS_NODE, node_val.clone());
    rt.set_native_method(obj, "lookupNamespaceURI", |rt, this, args| {
        let JsVal::Object(oid) = this else {
            return Ok(JsVal::Null);
        };
        let Some(node_val) = rt.heap[oid.0].props.get(SLOT_NS_NODE).map(|s| s.value.clone()) else {
            return Ok(JsVal::Null);
        };
        let Some(nid) = unwrap_dom_node(rt, &node_val) else {
            return Ok(JsVal::Null);
        };
        let prefix = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => String::new(),
            Some(v) => rt.val_to_string(v),
        };
        Ok(node_lookup_namespace_uri(&rt.doc, nid, &prefix)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    Ok(JsVal::Object(obj))
}

fn expr_evaluate(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(oid) = this else {
        return Err(rt.throw_str("TypeError: Illegal invocation (expected XPathExpression)"));
    };
    if !matches!(
        rt.heap[oid.0].props.get(SLOT_EXPR_BRAND).map(|s| &s.value),
        Some(JsVal::Bool(true))
    ) {
        return Err(rt.throw_str("TypeError: Illegal invocation (expected XPathExpression)"));
    }
    let Some(context_val) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'evaluate' on 'XPathExpression': 1 argument required.",
        ));
    };
    let expr_src = match rt.heap[oid.0].props.get(SLOT_EXPR_SOURCE).map(|s| &s.value) {
        Some(JsVal::Str(s)) => s.to_string(),
        _ => return Err(rt.throw_str("TypeError: Invalid XPathExpression")),
    };
    let mut namespaces = HashMap::new();
    if let Some(JsVal::Object(ns_id)) = rt.heap[oid.0].props.get(SLOT_EXPR_NSMAP).map(|s| &s.value)
    {
        for (k, slot) in rt.heap[ns_id.0].props.iter() {
            if let JsVal::Str(v) = &slot.value {
                namespaces.insert(k.to_string(), v.to_string());
            }
        }
    }
    let parsed = parser::parse(&expr_src).map_err(|e| map_xpath_error(rt, e))?;
    let req_type = parse_result_type_arg(args.get(1));
    eval_compiled(rt, &parsed, &namespaces, context_val, req_type, args.get(2))
}

/// Installs `XPathResult`, `XPathExpression`, `XPathEvaluator`, and `Document.prototype` XPath methods.
pub(crate) fn install(rt: &mut JsRuntime) {
    // 1. XPathResult
    let (res_ctor, res_proto) = channels::interface(
        rt,
        "XPathResult",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    for &(name, val) in XPATH_RESULT_CONSTANTS {
        rt.set_prop_raw(res_ctor, name, JsVal::Number(val));
        rt.set_prop_raw(res_proto, name, JsVal::Number(val));
    }

    let get_result_type = rt.alloc_native_fn("get resultType", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        Ok(JsVal::Number(f64::from(result_type_of(rt, oid))))
    });
    rt.heap[res_proto.0].accessor("resultType", get_result_type, true, true);

    let get_number_value = rt.alloc_native_fn("get numberValue", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        if result_type_of(rt, oid) != NUMBER_TYPE {
            return Err(dom_type_error(rt, "The result type is not a number."));
        }
        Ok(rt.heap[oid.0]
            .props
            .get(SLOT_RESULT_NUM)
            .map(|s| s.value.clone())
            .unwrap_or(JsVal::Number(f64::NAN)))
    });
    rt.heap[res_proto.0].accessor("numberValue", get_number_value, true, true);

    let get_string_value = rt.alloc_native_fn("get stringValue", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        if result_type_of(rt, oid) != STRING_TYPE {
            return Err(dom_type_error(rt, "The result type is not a string."));
        }
        Ok(rt.heap[oid.0]
            .props
            .get(SLOT_RESULT_STR)
            .map(|s| s.value.clone())
            .unwrap_or_else(|| JsVal::str("")))
    });
    rt.heap[res_proto.0].accessor("stringValue", get_string_value, true, true);

    let get_boolean_value = rt.alloc_native_fn("get booleanValue", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        if result_type_of(rt, oid) != BOOLEAN_TYPE {
            return Err(dom_type_error(rt, "The result type is not a boolean."));
        }
        Ok(rt.heap[oid.0]
            .props
            .get(SLOT_RESULT_BOOL)
            .map(|s| s.value.clone())
            .unwrap_or(JsVal::Bool(false)))
    });
    rt.heap[res_proto.0].accessor("booleanValue", get_boolean_value, true, true);

    let get_single_node_value = rt.alloc_native_fn("get singleNodeValue", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        let rtype = result_type_of(rt, oid);
        if rtype != ANY_UNORDERED_NODE_TYPE && rtype != FIRST_ORDERED_NODE_TYPE {
            return Err(dom_type_error(rt, "The result type is not a single node."));
        }
        if let Some(JsVal::Object(arr_id)) = rt.heap[oid.0].props.get(SLOT_RESULT_NODES).map(|s| &s.value)
            && let ObjectKind::Array(items) = &rt.heap[arr_id.0].kind
        {
            return Ok(items.first().cloned().unwrap_or(JsVal::Null));
        }
        Ok(JsVal::Null)
    });
    rt.heap[res_proto.0].accessor("singleNodeValue", get_single_node_value, true, true);

    let get_invalid_iter = rt.alloc_native_fn("get invalidIteratorState", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        let rtype = result_type_of(rt, oid);
        if rtype != UNORDERED_NODE_ITERATOR_TYPE && rtype != ORDERED_NODE_ITERATOR_TYPE {
            return Ok(JsVal::Bool(false));
        }
        Ok(JsVal::Bool(iterator_invalidated(rt, oid)))
    });
    rt.heap[res_proto.0].accessor("invalidIteratorState", get_invalid_iter, true, true);

    let get_snapshot_len = rt.alloc_native_fn("get snapshotLength", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        let rtype = result_type_of(rt, oid);
        if rtype != UNORDERED_NODE_SNAPSHOT_TYPE && rtype != ORDERED_NODE_SNAPSHOT_TYPE {
            return Err(dom_type_error(rt, "The result type is not a snapshot."));
        }
        let len = if let Some(JsVal::Object(arr_id)) =
            rt.heap[oid.0].props.get(SLOT_RESULT_NODES).map(|s| &s.value)
            && let ObjectKind::Array(items) = &rt.heap[arr_id.0].kind
        {
            items.len()
        } else {
            0
        };
        Ok(JsVal::Number(len as f64))
    });
    rt.heap[res_proto.0].accessor("snapshotLength", get_snapshot_len, true, true);

    rt.set_native_method(res_proto, "iterateNext", |rt, this, _| {
        let oid = require_xpath_result(rt, &this)?;
        let rtype = result_type_of(rt, oid);
        if rtype != UNORDERED_NODE_ITERATOR_TYPE && rtype != ORDERED_NODE_ITERATOR_TYPE {
            return Err(dom_type_error(rt, "The result type is not an iterator."));
        }
        if iterator_invalidated(rt, oid) {
            return Err(dom_invalid_state_error(
                rt,
                "The document has mutated since the result was returned.",
            ));
        }
        let idx = match rt.heap[oid.0].props.get(SLOT_RESULT_INDEX).map(|s| &s.value) {
            Some(JsVal::Number(n)) => *n as usize,
            _ => 0,
        };
        let next_item = if let Some(JsVal::Object(arr_id)) =
            rt.heap[oid.0].props.get(SLOT_RESULT_NODES).map(|s| &s.value)
            && let ObjectKind::Array(items) = &rt.heap[arr_id.0].kind
        {
            items.get(idx).cloned()
        } else {
            None
        };
        if let Some(item) = next_item {
            rt.set_hidden(oid, SLOT_RESULT_INDEX, JsVal::Number((idx + 1) as f64));
            Ok(item)
        } else {
            Ok(JsVal::Null)
        }
    });

    rt.set_native_method(res_proto, "snapshotItem", |rt, this, args| {
        let oid = require_xpath_result(rt, &this)?;
        let rtype = result_type_of(rt, oid);
        if rtype != UNORDERED_NODE_SNAPSHOT_TYPE && rtype != ORDERED_NODE_SNAPSHOT_TYPE {
            return Err(dom_type_error(rt, "The result type is not a snapshot."));
        }
        let idx = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
        if let Some(JsVal::Object(arr_id)) =
            rt.heap[oid.0].props.get(SLOT_RESULT_NODES).map(|s| &s.value)
            && let ObjectKind::Array(items) = &rt.heap[arr_id.0].kind
        {
            return Ok(items.get(idx).cloned().unwrap_or(JsVal::Null));
        }
        Ok(JsVal::Null)
    });

    // 2. XPathExpression
    let (_expr_ctor, expr_proto) = channels::interface(
        rt,
        "XPathExpression",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    rt.set_native_method(expr_proto, "evaluate", expr_evaluate);

    // 3. XPathEvaluator (constructible)
    let (_eval_ctor, eval_proto) = channels::interface(
        rt,
        "XPathEvaluator",
        |rt, this, _| {
            if matches!(this, JsVal::Object(o) if o != rt.global_obj) {
                Ok(this)
            } else {
                let proto = rt.dom_interfaces["XPathEvaluator"];
                let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
                Ok(JsVal::Object(obj))
            }
        },
        false,
    );
    rt.set_native_method(eval_proto, "evaluate", method_evaluate);
    rt.set_native_method(eval_proto, "createExpression", method_create_expression);
    rt.set_native_method(eval_proto, "createNSResolver", method_create_ns_resolver);

    // 4. Document.prototype (inherited by main document, HTMLDocument, DOMParser / createHTMLDocument / createDocument docs)
    if let Some(&doc_proto) = rt.dom_interfaces.get("Document") {
        rt.set_native_method(doc_proto, "evaluate", method_evaluate);
        rt.set_native_method(doc_proto, "createExpression", method_create_expression);
        rt.set_native_method(doc_proto, "createNSResolver", method_create_ns_resolver);
    }
}
