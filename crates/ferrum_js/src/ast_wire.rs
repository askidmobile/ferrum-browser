//! Binary wire codec for cold [`PreParsedScript`] artifacts (T-030 L2 cache).
//!
//! The codec serializes only the runtime-independent (cold) AST: everything
//! [`PreParsedScript::cold_clone`] preserves, with per-site runtime caches
//! (`MemberIc`, `LoopIc`/`LoopHot`, `IdentExpr::slot`, `quick`, `v2`,
//! `numeric_fn`, `hoist_plan`, `coroutine_code`, `ClassExpr::suspended_scope`)
//! reset to their default state on decode.
//!
//! Format (`FRA1`, little-endian):
//!
//! ```text
//! Header (36 bytes):
//!   magic          [u8; 4]  = b"FRA1"
//!   version        u16      = 1
//!   flags          u16      = 0
//!   source_len     u32      bytes in the root ScriptOrigin text
//!   ast_bytes      u64      PreParsedScript::ast_bytes
//!   node_count     u32      AST nodes in the body
//!   root_origin_id u32      index of the script origin in the origin table
//!   origins_offset u32      byte offset of the origin table (body ends here)
//!   origin_count   u32      entries in the origin table
//! Body:
//!   statements  (the script's cold AST, tag-prefixed, origin ids inside
//!                FunctionSource records)
//! Origin table:
//!   origin_count entries with a parent index (parent-before-child), source
//!   text, optional explicit URL, optional sourceURL pragma, parent byte
//!   offset and serialized AST budget.
//! ```
//!
//! All lengths use unsigned LEB128 varints; enum variants use one-byte tags.
//! The decoder checks the magic, version and flags, requires exact consumption
//! of both the body and the origin table, bounds every length by the remaining
//! input, and enforces [`MAX_WIRE_NODES`], [`MAX_WIRE_BYTES`] and a nesting
//! depth of [`crate::parser::MAX_NESTING_DEPTH`] with a stack headroom check
//! (`ferrum_platform::stack_is_low`), so corrupt input yields an error rather
//! than a panic or overflow.

use crate::ast::*;
use crate::parser::{MAX_NESTING_DEPTH, PreParsedScript};
use crate::value::{BigInt, JsString};
use std::collections::HashMap;
use std::sync::Arc;

/// Four-byte header magic of the AST wire format.
pub const WIRE_MAGIC: [u8; 4] = *b"FRA1";
/// Current AST wire format version.
pub const WIRE_VERSION: u16 = 1;
/// Encoded blob limit in bytes. Fits one IPC packet (`MAX_PACKET` is 72 MiB).
pub const MAX_WIRE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of AST nodes in one encoded script.
pub const MAX_WIRE_NODES: usize = 8 * 1024 * 1024;
/// Maximum nesting depth of the codec, aligned with the parser's limit.
pub const MAX_WIRE_DEPTH: usize = MAX_NESTING_DEPTH;
/// Maximum number of distinct `ScriptOrigin`s in one encoded script.
pub const MAX_WIRE_ORIGINS: usize = 262_144;
/// Maximum depth of a `ScriptOrigin` parent chain, aligned with the parser's
/// nesting limit. Bound on both encode and decode so a damaged blob cannot
/// make recursive `Arc` drop or `ScriptOrigin::line_col` overflow the stack.
pub const MAX_WIRE_ORIGIN_DEPTH: usize = MAX_WIRE_DEPTH;
/// Maximum number of elements in one encoded sequence (list of statements,
/// expressions, arguments, cooked template parts, `fast_num` ops, etc.).
/// Derived from the blob byte limit so every emitted sequence is decodable:
/// each element takes at least one byte on the wire. UTF-16 string units have
/// their own byte-derived bound of `MAX_WIRE_BYTES / 2` (two bytes each),
/// independent of the AST node counter.
pub const MAX_WIRE_SEQUENCE: usize = MAX_WIRE_BYTES;

const HEADER_SIZE: usize = 36;

/// Error returned by [`encode_script`] and [`decode_script`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AstWireError {
    /// Input does not start with [`WIRE_MAGIC`].
    InvalidMagic,
    /// Format version is not [`WIRE_VERSION`].
    UnsupportedVersion(u16),
    /// Reserved header flags are non-zero.
    InvalidFlags(u16),
    /// A header field is inconsistent with the rest of the input.
    InvalidHeader(&'static str),
    /// Input ended before the expected value was complete.
    Truncated,
    /// Data remains after the body or the origin table ends.
    TrailingBytes,
    /// Encoded or input blob exceeds [`MAX_WIRE_BYTES`].
    TooLarge,
    /// AST node count exceeds [`MAX_WIRE_NODES`].
    TooManyNodes,
    /// Origin table exceeds [`MAX_WIRE_ORIGINS`].
    TooManyOrigins,
    /// Nesting depth exceeds [`MAX_WIRE_DEPTH`], the origin parent chain
    /// exceeds [`MAX_WIRE_ORIGIN_DEPTH`], or the stack headroom is low.
    TooDeep,
    /// Varint is malformed or overflows its integer type.
    InvalidVarint,
    /// A length field does not fit the remaining input or integer limits.
    InvalidLength,
    /// Unknown enum tag.
    InvalidTag { kind: &'static str, tag: u8 },
    /// A string is not valid UTF-8.
    InvalidUtf8,
    /// A regular expression literal failed to compile on decode.
    InvalidRegex,
    /// A BigInt magnitude exceeds the engine's maximum bit size.
    InvalidBigInt,
    /// A decoded boolean byte is not 0 or 1.
    InvalidBool(u8),
    /// A `FunctionSource` span is reversed, out of bounds, or not aligned to
    /// UTF-8 character boundaries of its origin text.
    InvalidSpan,
}

impl std::fmt::Display for AstWireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("AST wire: invalid magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "AST wire: unsupported version {version}")
            }
            Self::InvalidFlags(flags) => write!(f, "AST wire: invalid header flags {flags:#x}"),
            Self::InvalidHeader(name) => write!(f, "AST wire: invalid header field {name}"),
            Self::Truncated => f.write_str("AST wire: truncated input"),
            Self::TrailingBytes => f.write_str("AST wire: trailing bytes after payload"),
            Self::TooLarge => f.write_str("AST wire: encoded blob exceeds byte limit"),
            Self::TooManyNodes => f.write_str("AST wire: AST node limit exceeded"),
            Self::TooManyOrigins => f.write_str("AST wire: origin table limit exceeded"),
            Self::TooDeep => f.write_str("AST wire: nesting depth limit exceeded"),
            Self::InvalidVarint => f.write_str("AST wire: invalid varint"),
            Self::InvalidLength => f.write_str("AST wire: invalid length"),
            Self::InvalidTag { kind, tag } => write!(f, "AST wire: invalid {kind} tag {tag}"),
            Self::InvalidUtf8 => f.write_str("AST wire: invalid UTF-8 string"),
            Self::InvalidRegex => f.write_str("AST wire: invalid regular expression"),
            Self::InvalidBigInt => f.write_str("AST wire: invalid BigInt magnitude"),
            Self::InvalidBool(byte) => write!(f, "AST wire: invalid boolean byte {byte}"),
            Self::InvalidSpan => f.write_str("AST wire: invalid function source span"),
        }
    }
}

impl std::error::Error for AstWireError {}

/// Encodes a cold [`PreParsedScript`] into the wire format.
pub fn encode_script(script: &PreParsedScript) -> Result<Vec<u8>, AstWireError> {
    Encoder::new(MAX_WIRE_BYTES, MAX_WIRE_NODES, MAX_WIRE_DEPTH).encode(script)
}

/// Decodes a script produced by [`encode_script`], checking all limits and
/// requiring exact input consumption.
pub fn decode_script(bytes: &[u8]) -> Result<PreParsedScript, AstWireError> {
    if bytes.len() > MAX_WIRE_BYTES {
        return Err(AstWireError::TooLarge);
    }
    if bytes.len() < HEADER_SIZE {
        return Err(AstWireError::Truncated);
    }
    let header = Header::parse(bytes)?;
    let mut decoder = Decoder {
        bytes,
        pos: header.origins_offset,
        nodes: 0,
        origins: Vec::new(),
        origin_depths: Vec::new(),
        origin_limit: MAX_WIRE_ORIGINS,
        origin_depth_limit: MAX_WIRE_ORIGIN_DEPTH,
        node_limit: MAX_WIRE_NODES,
        depth_limit: MAX_WIRE_DEPTH,
    };
    decoder.decode_origins(header.origin_count)?;
    if decoder.pos != bytes.len() {
        return Err(AstWireError::TrailingBytes);
    }
    decoder.pos = HEADER_SIZE;
    let stmts = decoder.decode_stmts_list(0)?;
    if decoder.pos != header.origins_offset {
        return Err(AstWireError::TrailingBytes);
    }
    if decoder.nodes != header.node_count {
        return Err(AstWireError::InvalidHeader("node count"));
    }
    let origin = decoder
        .origins
        .get(header.root_origin_id)
        .cloned()
        .ok_or(AstWireError::InvalidHeader("root origin id"))?;
    if origin.text.len() != header.source_len {
        return Err(AstWireError::InvalidHeader("source length"));
    }
    Ok(PreParsedScript {
        stmts,
        origin,
        ast_bytes: header.ast_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{pre_parse_script, pre_parse_script_with_budget, pre_parse_script_with_url};
    use crate::vm::JsRuntime;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};
    use std::sync::Arc;

    fn parsed(source: &str) -> PreParsedScript {
        pre_parse_script(source).unwrap_or_else(|err| panic!("source must parse: {err}\n{source}"))
    }

    fn assert_round_trip(source: &str) {
        let original = parsed(source);
        let bytes = encode_script(&original).unwrap_or_else(|err| panic!("encode failed: {err}"));
        let decoded = decode_script(&bytes).unwrap_or_else(|err| panic!("decode failed: {err}"));
        assert_eq!(decoded.stmts().len(), original.stmts().len());
        assert_eq!(
            format!("{:?}", decoded.stmts()),
            format!("{:?}", original.stmts()),
            "decoded AST must match the cold source AST"
        );
        assert_eq!(decoded.ast_bytes(), original.ast_bytes());
        assert_eq!(decoded.ast_budget(), original.ast_budget());
        assert_eq!(
            decoded.origin.resolved_url(),
            original.origin.resolved_url()
        );
        let again = encode_script(&decoded).unwrap_or_else(|err| panic!("re-encode failed: {err}"));
        assert_eq!(bytes, again, "canonical round trip must be byte-for-byte");
    }

    fn run_source(source: &str) -> String {
        let doc = parse_html("<body></body>");
        let url = Url::parse("https://ast-wire.test/").unwrap();
        let mut rt = JsRuntime::new(doc, url, HttpClient::new());
        let value = rt.eval_script(source).unwrap_or_else(|err| panic!("eval failed: {err}\n{source}"));
        rt.val_to_string(&value)
    }

    fn run_decoded(source: &str) -> String {
        let doc = parse_html("<body></body>");
        let url = Url::parse("https://ast-wire.test/").unwrap();
        let mut rt = JsRuntime::new(doc, url, HttpClient::new());
        let original = parsed(source);
        let bytes = encode_script(&original).expect("encode");
        let decoded = decode_script(&bytes).expect("decode");
        let value = rt.eval_pre_parsed(decoded).unwrap_or_else(|err| panic!("eval failed: {err}\n{source}"));
        rt.val_to_string(&value)
    }

    fn roundtrip_corpus() -> Vec<&'static str> {
        vec![
            r#"async function f(){ return await 1; } f();"#,
            r#"function* g(){ yield 1; yield* [2,3]; } [...g()].join(',');"#,
            r#"let n=1; n+=2; n**=2; n>>>=1; n??=4; n&&=5; n||=6; n;"#,
            r#"class C { #x = 1; get x(){ return this.#x; } set x(v){ this.#x = v; } static #s = 2; has(o){ return #x in o; } } new C().x;"#,
            r#"class D extends C { constructor(v=1){ super(); this.v=v; } static { this.ready = true; } } new D().v;"#,
            r#"class E { @dec field = 1; @dec method(){ return 2; } } function dec(v,c){ return v; } 1;"#,
            r#"const {a: {b=2, ...rest}, ...other} = {a:{b:3,c:4},d:5}; [b,rest.c,other.d].join(',');"#,
            r#"const [x=1, , ...tail] = [undefined, 2, 3, 4]; [x,tail.join(',')].join(';');"#,
            r#"const t = `a${1}b${2}c`; const r = tag`x${3}y`; function tag(s){ return s.raw.join('|') + s[0]; } `${t}|${r}`;"#,
            r#"const re = /ab+c/gi; const m = 'ABBBC'.match(re); m ? m[0] : '';"#,
            r#"[0.1, 1e308, 0xffff, 1_000_000, 0b1010, 0o77, 123n, -0.5].map(String).join(',');"#,
            r#"var s = 2; switch(s){ case 1: 'one'; break; case 2: { 'two'; } default: 'd' } s;"#,
            r#"try { throw new Error('x'); } catch ({message}) { message; } finally { var z = 1; } z;"#,
            r#"outer: for (let i=0;i<3;i++){ for (let j=0;j<3;j++){ if(i===j) continue outer; } } i;"#,
            r#"const f = (a,b=2,...c) => a+b+c.length; f(1, 2, 3, 4);"#,
            r#"const o = {a:{b:null}}; o?.a?.b?.c; const q = o.a.b ?? 'd'; q;"#,
            r#"const k = 6; [2**k, (2**3)**2, 2**3**2].join(',');"#,
            r#"function outer(){ function inner(){ return 1; } return inner()+1; } outer();"#,
            r#""use strict"; function strictFn(){ return this === undefined; } strictFn();"#,
            r#"const obj = { get v(){ return 7; }, set v(x){ this._v=x; }, [1+1]: 'k', ...{s:1} }; [obj.v, obj[2], obj.s].join(',');"#,
            r#"const st = { a: 1 }; st.__proto__ = { inherited: 2 }; [st.a, st.inherited].join(',');"#,
            r#"var proto = { __proto__: null, x: 1 }; var obj2 = { ...proto, y: 2 }; [obj2.x, obj2.y].join(',');"#,
            r#"function F(){ return new.target; } new F() === F;"#,
            r#"class B { m(){ return 1; } } class S extends B { m(){ return super.m() + 1; } } new S().m();"#,
            r#"const key = 'k'; const { [key]: v = 9, ...rest } = { k: 3, o: 4 }; [v, rest.o].join(',');"#,
            r#"class Acc { accessor value = 1; } new Acc().value;"#,
            r#"function* gen(){ const x = yield; return x; } const it = gen(); it.next(); it.next(5).value;"#,
            r#"const fn2 = new Function('a','b','return a+b'); fn2(2,3);"#,
            r#"var e2 = eval('1+2'); e2;"#,
            r#"const p = Promise.resolve(1); typeof p.then;"#,
            r#"var s2 = 'a'; var o2 = { [s2]: 1, [`${s2}b`]: 2 }; [o2.a, o2.ab].join(',');"#,
            r#"const f2 = async function named(a){ return a; }; typeof f2;"#,
            r#"var n2 = 0; for (;;) { n2++; if (n2 > 1) break; } n2;"#,
            r#"for (var i2 = 0; i2 < 2; i2++) {} i2;"#,
            r#"var big = 0xffffffffffffffffffffffffffffffffn; big.toString(16);"#,
            r#"var t2 = `x\ny`; t2;"#,
            r#"var raw2 = String.raw`a\nb`; raw2;"#,
            r#"function f3({a = 1, b: [c = 2]} = {}) { return a + c; } f3();"#,
            r#"var u2 = undefined; var nn = null; [u2 ?? 1, nn?.x].join(',');"#,
            r#"class K { static get v(){ return 3; } static set v(x){} } K.v;"#,
            r#"var q2 = (()=>{ try { return 1; } finally { } })(); q2;"#,
            r#"function h(){ with ({a: 1}) { return a; } } h;"#,
            r#"var arr = [1, , 3]; arr.length;"#,
            r#"(async()=>{ for await (const x of [1,2]) { console.log(x); } })(); 'ok';"#,
            r#"import('./x.js'); 'ok';"#,
            r#"function useIt(){ using r = { [Symbol.dispose](){} }; return r; } useIt();"#,
            r#"async function f(){ await using r = { [Symbol.asyncDispose](){} }; return r; } f();"#,
            r#"const fn = async () => 1; const gn = function*(){ yield 1 }; const an = class { m(){} }; typeof fn + typeof gn + typeof an;"#,
            r#"const c = class Named extends Object { static s; #p = 4; m(){ return this.#p; } }; new c().m();"#,
            r#"for (const k in {a:1,b:2}) { var seen = k; } seen;"#,
            r#"for (const [a,b] of [[1,2]]) a+b;"#,
            r#"let x = 1; x++; ++x; x--; --x; x;"#,
            r#"const e = (function(){ return 9; })(); e;"#,
            r#"label: { break label; } 'done';"#,
            r#"if (1) { 'a'; } else if (2) { 'b'; } else { 'c'; }"#,
            r#"do { var d = 1; } while (false); d;"#,
            r#"var w = 0; while (w < 2) w++; w;"#,
            r#"var seq = (1, 2, 3); seq;"#,
            r#"var u = void 0; var t = typeof u; var n = !u; [t,n].join(',');"#,
            r#"var del = delete ({a:1}).a; del;"#,
            r#"var obj = { ['a' + 1]: 1, m(){ return 2; }, get g(){ return 3; } }; obj.a1 + obj.m() + obj.g;"#,
            r#"var a = 1; var b = {a: 1}; var c = b; var d = (a, b) => a; d(1,2);"#,
            r#"var s = 'x'; var v = `m${s}`; v;"#,
            r#"function f(a){ return a; } f(1) + 2;"#,
            r#"class A { static async *m(){} } 'ok';"#,
        ]
    }

    #[test]
    fn round_trip_sources() {
        for source in roundtrip_corpus() {
            assert_round_trip(source);
        }
    }

    #[test]
    fn decoded_ast_executes_like_source() {
        let cases = [
            r#"let out = []; for (let i=0;i<3;i++) out.push(i*i); out.join(',');"#,
            r#"class C { #x=3; m(){ return this.#x*2; } } new C().m();"#,
            r#"const {a=1,b: {c=2}={}} = {a:5}; [a,c].join(',');"#,
            r#"const tag=(s,...v)=>s.raw.join('|')+v.join(','); tag`a${1}b${2}c`;"#,
            r#"const re=/^(ab)+$/i; re.test('abAB');"#,
            r#"let n=1; n**=3; n??=2; n;"#,
            r#"var s=2; switch(s){case 1: 'a'; break; case 2: 'b'; break; default: 'c'} ;"#,
            r#"const g = function*(){ yield 1; yield 2; }; [...g()].join(',');"#,
            r#"const o = {a:{b:null}}; [o?.a?.b?.c, o.a.b ?? 'd'].join(',');"#,
        ];
        for source in cases {
            assert_eq!(run_decoded(source), run_source(source), "source: {source}");
        }
    }

    #[test]
    fn rejects_empty_and_bad_header() {
        assert!(matches!(decode_script(&[]), Err(AstWireError::Truncated)));
        let original = parsed("var a = 1;");
        let bytes = encode_script(&original).unwrap();
        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert_eq!(decode_script(&bad_magic).unwrap_err(), AstWireError::InvalidMagic);
        let mut bad_version = bytes.clone();
        bad_version[4] = 2;
        assert_eq!(
            decode_script(&bad_version).unwrap_err(),
            AstWireError::UnsupportedVersion(WIRE_VERSION + 1)
        );
        let mut bad_flags = bytes.clone();
        bad_flags[6] = 1;
        assert_eq!(decode_script(&bad_flags).unwrap_err(), AstWireError::InvalidFlags(1));
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(decode_script(&trailing).unwrap_err(), AstWireError::TrailingBytes);
    }

    #[test]
    fn truncated_prefix_never_panics() {
        let source = "function f(a=1){ return `${a}` + /x/.source; } f();";
        let bytes = encode_script(&parsed(source)).unwrap();
        for len in 0..bytes.len() {
            assert!(decode_script(&bytes[..len]).is_err(), "prefix {len} must fail");
        }
        for pos in 4..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[pos] ^= 0xff;
            let _ = decode_script(&damaged);
        }
    }

    #[test]
    fn rejects_corrupt_lengths_and_tags() {
        let original = parsed("var a = [1, 2, 3];");
        let bytes = encode_script(&original).unwrap();
        let origins_offset =
            u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]) as usize;
        for pos in HEADER_SIZE..origins_offset {
            let mut bad = bytes.clone();
            bad[pos] = 0xff;
            let _ = decode_script(&bad);
        }
        for pos in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[pos] = bad[pos].wrapping_add(0x5a);
            let _ = decode_script(&bad);
        }
        // A length field larger than the remaining input must be rejected.
        let mut bad = bytes.clone();
        bad[HEADER_SIZE] = 0xff;
        assert!(decode_script(&bad).is_err());
    }

    #[test]
    fn enforces_node_limit_and_depth_limit() {
        // Depth below MAX_WIRE_DEPTH round-trips. The parser checks both the
        // nesting counter and the remaining thread stack (`stack_is_low`), so
        // the 500-deep parse/encode/decode runs on an engine-sized 8 MiB stack
        // instead of the smaller libtest default.
        std::thread::Builder::new()
            .name("ast-wire-depth".to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let okay_source = format!("{}1{}", "[".repeat(500), "]".repeat(500));
                let okay =
                    pre_parse_script(&okay_source).expect("parser accept 500 nesting");
                let bytes = encode_script(&okay).expect("500 nesting must encode");
                decode_script(&bytes).expect("500 nesting must decode");
                // Deep nesting beyond MAX_WIRE_DEPTH: encode refuses under the
                // default limit, and a buffer from a higher-limit encoder is
                // refused on decode. Both walks are recursive, so they also run
                // on the engine-sized stack.
                let mut deep_expr = JsExpr::Number(1.0);
                for _ in 0..(MAX_WIRE_DEPTH + 8) {
                    deep_expr = JsExpr::Array(vec![ArrayElem::Single(deep_expr)]);
                }
                let deep_script = PreParsedScript {
                    stmts: vec![JsStmt::Expr(deep_expr)],
                    origin: ScriptOrigin::new(Arc::from("deep"), None),
                    ast_bytes: 0,
                };
                assert_eq!(
                    encode_script(&deep_script).unwrap_err(),
                    AstWireError::TooDeep
                );
                let deep_bytes =
                    Encoder::new(MAX_WIRE_BYTES, MAX_WIRE_NODES, MAX_WIRE_DEPTH + 100)
                        .encode(&deep_script)
                        .expect("encode above default depth limit");
                assert_eq!(
                    decode_script(&deep_bytes).unwrap_err(),
                    AstWireError::TooDeep
                );
            })
            .expect("spawn depth thread")
            .join()
            .expect("depth thread must not panic");
        // A nesting tree deeper than the configured codec limit is rejected
        // on encode and on decode.
        let nested_source = format!("{}1{}", "[".repeat(10), "]".repeat(10));
        let nested = pre_parse_script(&nested_source).expect("parse nested arrays");
        let err = Encoder::new(MAX_WIRE_BYTES, MAX_WIRE_NODES, 4)
            .encode(&nested)
            .expect_err("depth above codec limit must fail on encode");
        assert_eq!(err, AstWireError::TooDeep);
        let encoded = encode_script(&nested).unwrap();
        let header = Header::parse(&encoded).unwrap();
        let mut shallow = Decoder {
            bytes: &encoded,
            pos: header.origins_offset,
            nodes: 0,
            origins: Vec::new(),
            origin_depths: Vec::new(),
            origin_limit: MAX_WIRE_ORIGINS,
            origin_depth_limit: MAX_WIRE_ORIGIN_DEPTH,
            node_limit: MAX_WIRE_NODES,
            depth_limit: 4,
        };
        shallow.decode_origins(header.origin_count).unwrap();
        shallow.pos = HEADER_SIZE;
        assert_eq!(
            shallow.decode_stmts_list(0).unwrap_err(),
            AstWireError::TooDeep
        );
        // Node limit: a tiny limit is enforced by a custom decode path.
        let small = parsed("var a = 1;");
        let bytes = encode_script(&small).unwrap();
        let header = Header::parse(&bytes).unwrap();
        let mut decoder = Decoder {
            bytes: &bytes,
            pos: header.origins_offset,
            nodes: 0,
            origins: Vec::new(),
            origin_depths: Vec::new(),
            origin_limit: MAX_WIRE_ORIGINS,
            origin_depth_limit: MAX_WIRE_ORIGIN_DEPTH,
            node_limit: MAX_WIRE_NODES,
            depth_limit: MAX_WIRE_DEPTH,
        };
        decoder.decode_origins(header.origin_count).unwrap();
        decoder.pos = HEADER_SIZE;
        decoder.node_limit = 0;
        assert_eq!(
            decoder.decode_stmts_list(0).unwrap_err(),
            AstWireError::TooManyNodes
        );
    }

    #[test]
    fn rejects_origin_chain_deeper_than_limit() {
        use crate::parser::MAX_AST_BYTES;
        let nested = |depth: usize| {
            let mut origin = ScriptOrigin::new(Arc::from("root"), None);
            for level in 1..=depth {
                origin = ScriptOrigin::new_subslice(
                    Arc::from(format!("s{level}").as_str()),
                    origin,
                    level as u32,
                );
            }
            PreParsedScript {
                stmts: Vec::new(),
                origin,
                ast_bytes: 0,
            }
        };
        // A chain of exactly MAX_WIRE_ORIGIN_DEPTH nested subslice origins is
        // accepted on encode and decode.
        let at_limit = nested(MAX_WIRE_ORIGIN_DEPTH);
        let at_limit_bytes =
            encode_script(&at_limit).expect("origin chain at limit must encode");
        let decoded =
            decode_script(&at_limit_bytes).expect("origin chain at limit must decode");
        assert_eq!(
            decoded.origin.text.as_ref(),
            format!("s{MAX_WIRE_ORIGIN_DEPTH}").as_str()
        );
        assert_eq!(decoded.origin.ast_budget(), MAX_AST_BYTES);
        // One level deeper is rejected on encode, so no deeper blob is produced.
        let over_limit = nested(MAX_WIRE_ORIGIN_DEPTH + 1);
        assert_eq!(
            encode_script(&over_limit).unwrap_err(),
            AstWireError::TooDeep
        );
        // The decoder enforces the same depth limit independently: a blob with
        // a chain deeper than the configured limit is rejected while parsing
        // the origin table, before any origin entry is created.
        let chain5 = encode_script(&nested(5)).expect("depth-5 chain encodes");
        let header = Header::parse(&chain5).unwrap();
        let mut shallow = Decoder {
            bytes: &chain5,
            pos: header.origins_offset,
            nodes: 0,
            origins: Vec::new(),
            origin_depths: Vec::new(),
            origin_limit: MAX_WIRE_ORIGINS,
            origin_depth_limit: 4,
            node_limit: MAX_WIRE_NODES,
            depth_limit: MAX_WIRE_DEPTH,
        };
        assert_eq!(
            shallow.decode_origins(header.origin_count).unwrap_err(),
            AstWireError::TooDeep
        );
    }

    #[test]
    fn preserves_origin_fields_and_budget() {
        let source = "var a = 1; //# sourceURL=https://override.test/x.js";
        let budget = 7 * 1024 * 1024;
        let original = pre_parse_script_with_budget(source, Some("https://base.test/a.js"), budget).unwrap();
        let bytes = encode_script(&original).unwrap();
        let decoded = decode_script(&bytes).unwrap();
        assert_eq!(&*decoded.origin.text, &*original.origin.text);
        assert_eq!(decoded.origin.ast_budget(), budget);
        assert_eq!(
            decoded.origin.resolved_url(),
            original.origin.resolved_url()
        );
        assert_eq!(decoded.origin.line_col(0), original.origin.line_col(0));
        let default = pre_parse_script_with_url("var b = 2;", None).unwrap();
        let decoded_default = decode_script(&encode_script(&default).unwrap()).unwrap();
        assert_eq!(decoded_default.origin.resolved_url(), default.origin.resolved_url());
    }

    #[test]
    fn decodes_string_larger_than_node_limit() {
        // A Wide string whose ASCII prefix exceeds MAX_WIRE_NODES plus a lone
        // surrogate unit: its unit length is above the AST node counter but
        // well inside the byte limit. encode_script must produce a blob that
        // decode_script accepts (round trip must always converge).
        let ascii_len = MAX_WIRE_NODES + 1;
        let mut text = "a".repeat(ascii_len);
        text.push('\u{fffd}');
        let units = vec![0x0061u16; ascii_len]
            .into_iter()
            .chain(std::iter::once(0xD800))
            .collect();
        let wide = JsString::from_wire_wide(text, units);
        let script = PreParsedScript {
            stmts: vec![JsStmt::Expr(JsExpr::Str(wide))],
            origin: ScriptOrigin::new(Arc::from("wide"), None),
            ast_bytes: 0,
        };
        let bytes = encode_script(&script).expect("wide string must encode within byte limit");
        assert!(bytes.len() < MAX_WIRE_BYTES);
        let decoded = decode_script(&bytes).expect("wide string must decode");
        assert_eq!(decoded.stmts().len(), 1);
        let JsStmt::Expr(JsExpr::Str(decoded_string)) = &decoded.stmts()[0] else {
            panic!("decoded statement must be a string expression");
        };
        assert_eq!(
            decoded_string.raw_units().map(|raw| raw.len()),
            Some(ascii_len + 1)
        );
        assert_eq!(decoded_string.raw_units().and_then(|raw| raw.last().copied()), Some(0xD800));
        // Re-encode is byte-for-byte identical.
        let again = encode_script(&decoded).expect("re-encode must succeed");
        assert_eq!(bytes, again);
    }

    #[test]
    fn rejects_invalid_function_source_spans() {
        // A damaged blob with a reversed, out-of-bounds or non-UTF-8-boundary
        // function span must be rejected on decode rather than panic later in
        // `FunctionSource::as_str()`.
        let source = "let s = 'é'; function f(a, b) { return a + b; } f(1, 2);";
        let original = parsed(source);
        let good = encode_script(&original).unwrap();
        decode_script(&good).expect("uncorrupted blob must decode");

        let header = Header::parse(&good).unwrap();
        let start_pos = source.find("function f").expect("source has function f") as u32;
        let params_start = (start_pos as usize
            + source[start_pos as usize..]
                .find('(')
                .expect("source has parameter list")) as u32;
        let end_pos = source.find("} f").expect("source has function closing brace") as u32 + 1;
        // `encode_function_source` writes params_start, start and end as three
        // adjacent u32 LE words; this triple locates the record uniquely.
        let mut pattern = Vec::with_capacity(12);
        pattern.extend_from_slice(&params_start.to_le_bytes());
        pattern.extend_from_slice(&start_pos.to_le_bytes());
        pattern.extend_from_slice(&end_pos.to_le_bytes());
        let body_end = header.origins_offset;
        let spans: Vec<usize> = (HEADER_SIZE..body_end.saturating_sub(12))
            .filter(|&cursor| &good[cursor..cursor + 12] == pattern.as_slice())
            .collect();
        assert!(!spans.is_empty(), "encoded body must contain the span triple");
        for &span in &spans {
            let start_field = span + 4;
            let end_field = span + 8;
            // Reversed span: start > params_start.
            let mut reversed = good.clone();
            reversed[start_field..start_field + 4]
                .copy_from_slice(&(params_start + 100).to_le_bytes());
            assert_eq!(
                decode_script(&reversed).unwrap_err(),
                AstWireError::InvalidSpan,
                "reversed span at {span} must fail"
            );
            // Out-of-bounds end.
            let mut oob = good.clone();
            oob[end_field..end_field + 4]
                .copy_from_slice(&(source.len() as u32 + 1).to_le_bytes());
            assert_eq!(
                decode_script(&oob).unwrap_err(),
                AstWireError::InvalidSpan,
                "out-of-bounds span at {span} must fail"
            );
            // Start on the UTF-8 continuation byte of 'é' (byte 10 in the
            // source): still <= params_start, but not a character boundary.
            let mut boundary = good.clone();
            boundary[start_field..start_field + 4].copy_from_slice(&10u32.to_le_bytes());
            assert_eq!(
                decode_script(&boundary).unwrap_err(),
                AstWireError::InvalidSpan,
                "non-UTF-8 boundary span at {span} must fail"
            );
        }
    }
}


struct Header {
    source_len: usize,
    ast_bytes: usize,
    node_count: usize,
    root_origin_id: usize,
    origins_offset: usize,
    origin_count: usize,
}

impl Header {
    fn parse(bytes: &[u8]) -> Result<Self, AstWireError> {
        if bytes.len() < HEADER_SIZE {
            return Err(AstWireError::Truncated);
        }
        if &bytes[..4] != &WIRE_MAGIC[..] {
            return Err(AstWireError::InvalidMagic);
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != WIRE_VERSION {
            return Err(AstWireError::UnsupportedVersion(version));
        }
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        if flags != 0 {
            return Err(AstWireError::InvalidFlags(flags));
        }
        let source_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let ast_bytes = u64::from_le_bytes([
            bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19],
        ]);
        let node_count = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let root_origin_id = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        let origins_offset = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
        let origin_count = u32::from_le_bytes([bytes[32], bytes[33], bytes[34], bytes[35]]);
        let node_count = usize::try_from(node_count)
            .map_err(|_| AstWireError::InvalidHeader("node count"))?;
        if node_count > MAX_WIRE_NODES {
            return Err(AstWireError::TooManyNodes);
        }
        let origins_offset = usize::try_from(origins_offset)
            .map_err(|_| AstWireError::InvalidHeader("origins offset"))?;
        if origins_offset < HEADER_SIZE || origins_offset > bytes.len() {
            return Err(AstWireError::InvalidHeader("origins offset"));
        }
        let origin_count = usize::try_from(origin_count)
            .map_err(|_| AstWireError::InvalidHeader("origin count"))?;
        if origin_count == 0 || origin_count > MAX_WIRE_ORIGINS {
            return Err(AstWireError::TooManyOrigins);
        }
        let root_origin_id = usize::try_from(root_origin_id)
            .map_err(|_| AstWireError::InvalidHeader("root origin id"))?;
        if root_origin_id >= origin_count {
            return Err(AstWireError::InvalidHeader("root origin id"));
        }
        let source_len = usize::try_from(source_len)
            .map_err(|_| AstWireError::InvalidHeader("source length"))?;
        let ast_bytes =
            usize::try_from(ast_bytes).map_err(|_| AstWireError::InvalidHeader("ast bytes"))?;
        Ok(Self {
            source_len,
            ast_bytes,
            node_count,
            root_origin_id,
            origins_offset,
            origin_count,
        })
    }
}

// One-byte variant tags. Keep each list in the same order as the AST enum
// definitions so the encode/decode tables can be audited side by side.
const EXPR_UNDEFINED: u8 = 0;
const EXPR_NULL: u8 = 1;
const EXPR_BOOL: u8 = 2;
const EXPR_NUMBER: u8 = 3;
const EXPR_BIGINT: u8 = 4;
const EXPR_STR: u8 = 5;
const EXPR_REGEX: u8 = 6;
const EXPR_THIS: u8 = 7;
const EXPR_NEW_TARGET: u8 = 8;
const EXPR_SUPER: u8 = 9;
const EXPR_PRIVATE_IN: u8 = 10;
const EXPR_IDENT: u8 = 11;
const EXPR_TEMPLATE: u8 = 12;
const EXPR_TAGGED_TEMPLATE: u8 = 13;
const EXPR_ARRAY: u8 = 14;
const EXPR_OBJECT: u8 = 15;
const EXPR_FUNCTION: u8 = 16;
const EXPR_CLASS: u8 = 17;
const EXPR_MEMBER: u8 = 18;
const EXPR_INDEX: u8 = 19;
const EXPR_CALL: u8 = 20;
const EXPR_NEW: u8 = 21;
const EXPR_UNARY: u8 = 22;
const EXPR_DELETE: u8 = 23;
const EXPR_OPTIONAL_CHAIN: u8 = 24;
const EXPR_AWAIT: u8 = 25;
const EXPR_YIELD: u8 = 26;
const EXPR_UPDATE: u8 = 27;
const EXPR_BINARY: u8 = 28;
const EXPR_TERNARY: u8 = 29;
const EXPR_ASSIGN: u8 = 30;
const EXPR_DESTRUCTURE_ASSIGN: u8 = 31;
const EXPR_SEQUENCE: u8 = 32;

const STMT_EMPTY: u8 = 0;
const STMT_STRICT: u8 = 1;
const STMT_WITH: u8 = 2;
const STMT_BLOCK: u8 = 3;
const STMT_LABELED: u8 = 4;
const STMT_VAR_DECL: u8 = 5;
const STMT_FUNC_DECL: u8 = 6;
const STMT_CLASS_DECL: u8 = 7;
const STMT_EXPR: u8 = 8;
const STMT_IF: u8 = 9;
const STMT_WHILE: u8 = 10;
const STMT_DO_WHILE: u8 = 11;
const STMT_FOR: u8 = 12;
const STMT_FOR_IN_OF: u8 = 13;
const STMT_SWITCH: u8 = 14;
const STMT_RETURN: u8 = 15;
const STMT_BREAK: u8 = 16;
const STMT_CONTINUE: u8 = 17;
const STMT_THROW: u8 = 18;
const STMT_TRY: u8 = 19;

const PAT_IDENT: u8 = 0;
const PAT_TARGET: u8 = 1;
const PAT_ARRAY: u8 = 2;
const PAT_OBJECT: u8 = 3;

const PROP_PROTOTYPE: u8 = 0;
const PROP_KEY_VAL: u8 = 1;
const PROP_SPREAD: u8 = 2;

const KEY_STATIC: u8 = 0;
const KEY_COMPUTED: u8 = 1;

const ELEM_SINGLE: u8 = 0;
const ELEM_SPREAD: u8 = 1;
const ELEM_HOLE: u8 = 2;

const CLASS_KEY_PUBLIC: u8 = 0;
const CLASS_KEY_COMPUTED: u8 = 1;
const CLASS_KEY_PRIVATE: u8 = 2;

const CLASS_ELEM_FIELD: u8 = 0;
const CLASS_ELEM_METHOD: u8 = 1;
const CLASS_ELEM_STATIC_BLOCK: u8 = 2;

const NUM_OP_CONST: u8 = 0;
const NUM_OP_PARAM: u8 = 1;
const NUM_OP_BIN: u8 = 2;
const NUM_OP_UNARY: u8 = 3;
const NUM_OP_CALL: u8 = 4;

struct Encoder {
    bytes: Vec<u8>,
    nodes: usize,
    origins: Vec<Arc<ScriptOrigin>>,
    origin_parents: Vec<Option<u32>>,
    origin_depths: Vec<usize>,
    origin_ids: HashMap<usize, u32>,
    byte_limit: usize,
    node_limit: usize,
    depth_limit: usize,
    origin_depth_limit: usize,
}

impl Encoder {
    fn new(byte_limit: usize, node_limit: usize, depth_limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            nodes: 0,
            origins: Vec::new(),
            origin_parents: Vec::new(),
            origin_depths: Vec::new(),
            origin_ids: HashMap::new(),
            byte_limit,
            node_limit,
            depth_limit,
            origin_depth_limit: MAX_WIRE_ORIGIN_DEPTH,
        }
    }

    fn encode(mut self, script: &PreParsedScript) -> Result<Vec<u8>, AstWireError> {
        let source_len = u32::try_from(script.origin.text.len())
            .map_err(|_| AstWireError::TooLarge)?;
        let ast_bytes = u64::try_from(script.ast_bytes).map_err(|_| AstWireError::TooLarge)?;
        self.write_bytes(&[0u8; HEADER_SIZE])?;
        let root_origin_id = self.intern_origin(&script.origin)?;
        self.encode_stmts_list(&script.stmts, 0)?;
        let origins_offset = u32::try_from(self.bytes.len())
            .map_err(|_| AstWireError::TooLarge)?;
        let origin_count =
            u32::try_from(self.origins.len()).map_err(|_| AstWireError::TooManyOrigins)?;
        self.write_origin_table()?;
        let node_count =
            u32::try_from(self.nodes).map_err(|_| AstWireError::TooManyNodes)?;
        if self.bytes.len() > self.byte_limit {
            return Err(AstWireError::TooLarge);
        }
        if self.nodes > self.node_limit {
            return Err(AstWireError::TooManyNodes);
        }
        {
            let header = &mut self.bytes[..HEADER_SIZE];
            header[0..4].copy_from_slice(&WIRE_MAGIC);
            header[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
            header[6..8].copy_from_slice(&0u16.to_le_bytes());
            header[8..12].copy_from_slice(&source_len.to_le_bytes());
            header[12..20].copy_from_slice(&ast_bytes.to_le_bytes());
            header[20..24].copy_from_slice(&node_count.to_le_bytes());
            header[24..28].copy_from_slice(&root_origin_id.to_le_bytes());
            header[28..32].copy_from_slice(&origins_offset.to_le_bytes());
            header[32..36].copy_from_slice(&origin_count.to_le_bytes());
        }
        Ok(self.bytes)
    }

    fn write_bytes(&mut self, data: &[u8]) -> Result<(), AstWireError> {
        let new_len = self
            .bytes
            .len()
            .checked_add(data.len())
            .ok_or(AstWireError::TooLarge)?;
        if new_len > self.byte_limit {
            return Err(AstWireError::TooLarge);
        }
        self.bytes.extend_from_slice(data);
        Ok(())
    }

    fn write_u8(&mut self, value: u8) -> Result<(), AstWireError> {
        self.write_bytes(&[value])
    }

    fn write_bool(&mut self, value: bool) -> Result<(), AstWireError> {
        self.write_u8(u8::from(value))
    }

    fn write_u32_le(&mut self, value: u32) -> Result<(), AstWireError> {
        self.write_bytes(&value.to_le_bytes())
    }

    fn write_u16_le(&mut self, value: u16) -> Result<(), AstWireError> {
        self.write_bytes(&value.to_le_bytes())
    }

    fn write_f64(&mut self, value: f64) -> Result<(), AstWireError> {
        self.write_bytes(&value.to_bits().to_le_bytes())
    }

    fn write_var_u32(&mut self, value: u32) -> Result<(), AstWireError> {
        let mut buf = [0u8; 5];
        let mut len = 0usize;
        let mut value = value;
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                buf[len] = byte;
                len += 1;
                break;
            }
            buf[len] = byte | 0x80;
            len += 1;
        }
        self.write_bytes(&buf[..len])
    }

    fn write_var_u64(&mut self, value: u64) -> Result<(), AstWireError> {
        let mut buf = [0u8; 10];
        let mut len = 0usize;
        let mut value = value;
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                buf[len] = byte;
                len += 1;
                break;
            }
            buf[len] = byte | 0x80;
            len += 1;
        }
        self.write_bytes(&buf[..len])
    }

    fn write_str(&mut self, value: &str) -> Result<(), AstWireError> {
        let len = u32::try_from(value.len()).map_err(|_| AstWireError::TooLarge)?;
        self.write_var_u32(len)?;
        self.write_bytes(value.as_bytes())
    }

    fn write_opt_str(&mut self, value: Option<&str>) -> Result<(), AstWireError> {
        match value {
            Some(text) => {
                self.write_bool(true)?;
                self.write_str(text)
            }
            None => self.write_bool(false),
        }
    }

    fn node(&mut self) -> Result<(), AstWireError> {
        let next = self
            .nodes
            .checked_add(1)
            .ok_or(AstWireError::TooManyNodes)?;
        if next > self.node_limit {
            return Err(AstWireError::TooManyNodes);
        }
        self.nodes = next;
        Ok(())
    }

    fn check_depth(&self, depth: usize) -> Result<(), AstWireError> {
        if depth > self.depth_limit {
            return Err(AstWireError::TooDeep);
        }
        if ferrum_platform::stack_is_low() {
            return Err(AstWireError::TooDeep);
        }
        Ok(())
    }

    fn write_list_len(&mut self, len: usize) -> Result<(), AstWireError> {
        if len > MAX_WIRE_SEQUENCE {
            return Err(AstWireError::InvalidLength);
        }
        let value = u32::try_from(len).map_err(|_| AstWireError::InvalidLength)?;
        self.write_var_u32(value)
    }
}

struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    nodes: usize,
    origins: Vec<Arc<ScriptOrigin>>,
    origin_depths: Vec<usize>,
    origin_limit: usize,
    origin_depth_limit: usize,
    node_limit: usize,
    depth_limit: usize,
}

impl<'a> Decoder<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, AstWireError> {
        if self.remaining() == 0 {
            return Err(AstWireError::Truncated);
        }
        let byte = self.bytes[self.pos];
        self.pos += 1;
        Ok(byte)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], AstWireError> {
        if len > self.remaining() {
            return Err(AstWireError::Truncated);
        }
        let start = self.pos;
        let end = start + len;
        self.pos = end;
        Ok(&self.bytes[start..end])
    }

    fn read_bool(&mut self) -> Result<bool, AstWireError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(AstWireError::InvalidBool(other)),
        }
    }

    fn read_u32_le(&mut self) -> Result<u32, AstWireError> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u16_le(&mut self) -> Result<u16, AstWireError> {
        let bytes = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_f64(&mut self) -> Result<f64, AstWireError> {
        let bytes = self.read_bytes(8)?;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(bytes);
        Ok(f64::from_bits(u64::from_le_bytes(raw)))
    }

    fn read_var_u32(&mut self) -> Result<u32, AstWireError> {
        let mut result = 0u32;
        for index in 0..5u32 {
            let byte = self.read_u8()?;
            if index == 4 {
                if (byte & 0xf0) != 0 {
                    return Err(AstWireError::InvalidVarint);
                }
                result |= u32::from(byte) << 28;
                return Ok(result);
            }
            result |= u32::from(byte & 0x7f) << (7 * index);
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
        }
        Err(AstWireError::InvalidVarint)
    }

    fn read_var_u64(&mut self) -> Result<u64, AstWireError> {
        let mut result = 0u64;
        for index in 0..10u32 {
            let byte = self.read_u8()?;
            if index == 9 {
                if (byte & 0xfe) != 0 {
                    return Err(AstWireError::InvalidVarint);
                }
                result |= u64::from(byte) << 63;
                return Ok(result);
            }
            result |= u64::from(byte & 0x7f) << (7 * index);
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
        }
        Err(AstWireError::InvalidVarint)
    }

    fn read_str(&mut self) -> Result<String, AstWireError> {
        let len = self.read_var_u32()? as usize;
        if len > self.remaining() {
            return Err(AstWireError::InvalidLength);
        }
        let bytes = self.read_bytes(len)?;
        let text = std::str::from_utf8(bytes).map_err(|_| AstWireError::InvalidUtf8)?;
        Ok(text.to_owned())
    }

    fn read_opt_str(&mut self) -> Result<Option<String>, AstWireError> {
        if self.read_bool()? {
            Ok(Some(self.read_str()?))
        } else {
            Ok(None)
        }
    }

    fn node(&mut self) -> Result<(), AstWireError> {
        let next = self
            .nodes
            .checked_add(1)
            .ok_or(AstWireError::TooManyNodes)?;
        if next > self.node_limit {
            return Err(AstWireError::TooManyNodes);
        }
        self.nodes = next;
        Ok(())
    }

    fn check_depth(&self, depth: usize) -> Result<(), AstWireError> {
        if depth > self.depth_limit {
            return Err(AstWireError::TooDeep);
        }
        if ferrum_platform::stack_is_low() {
            return Err(AstWireError::TooDeep);
        }
        Ok(())
    }

    fn reserve_hint(&self, len: usize) -> usize {
        len.min(1024)
    }
}

impl Encoder {
    /// Interns `origin` and its ancestor chain into the origin table, returning
    /// the entry id. Parents are always inserted before their children.
    fn intern_origin(&mut self, origin: &Arc<ScriptOrigin>) -> Result<u32, AstWireError> {
        let root_key = Arc::as_ptr(origin) as usize;
        if let Some(&id) = self.origin_ids.get(&root_key) {
            return Ok(id);
        }
        let mut chain: Vec<Arc<ScriptOrigin>> = Vec::new();
        let mut cursor = Some(Arc::clone(origin));
        while let Some(current) = cursor {
            let key = Arc::as_ptr(&current) as usize;
            if self.origin_ids.contains_key(&key) {
                break;
            }
            if chain.len() > self.origin_depth_limit {
                return Err(AstWireError::TooDeep);
            }
            let parent = current.wire_url_parent();
            chain.push(current);
            cursor = parent;
        }
        for current in chain.into_iter().rev() {
            let key = Arc::as_ptr(&current) as usize;
            if self.origin_ids.contains_key(&key) {
                continue;
            }
            let parent_id = match current.wire_url_parent() {
                Some(parent) => {
                    let parent_key = Arc::as_ptr(&parent) as usize;
                    Some(
                        self.origin_ids
                            .get(&parent_key)
                            .copied()
                            .ok_or(AstWireError::InvalidHeader("origin parent"))?,
                    )
                }
                None => None,
            };
            if self.origins.len() >= MAX_WIRE_ORIGINS {
                return Err(AstWireError::TooManyOrigins);
            }
            let depth = match parent_id {
                Some(id) => {
                    let parent_depth = self
                        .origin_depths
                        .get(id as usize)
                        .copied()
                        .ok_or(AstWireError::InvalidHeader("origin parent depth"))?;
                    parent_depth.checked_add(1).ok_or(AstWireError::TooDeep)?
                }
                None => 0,
            };
            if depth > self.origin_depth_limit {
                return Err(AstWireError::TooDeep);
            }
            let id = self.origins.len() as u32;
            self.origins.push(Arc::clone(&current));
            self.origin_parents.push(parent_id);
            self.origin_depths.push(depth);
            self.origin_ids.insert(key, id);
        }
        self.origin_ids
            .get(&root_key)
            .copied()
            .ok_or(AstWireError::InvalidHeader("root origin id"))
    }

    fn write_origin_table(&mut self) -> Result<(), AstWireError> {
        let origins = std::mem::take(&mut self.origins);
        let parents = std::mem::take(&mut self.origin_parents);
        for (origin, parent) in origins.iter().zip(parents.iter()) {
            match parent {
                Some(id) => {
                    self.write_u8(1)?;
                    self.write_var_u32(*id)?;
                }
                None => self.write_u8(0)?,
            }
            self.write_str(&origin.text)?;
            let url = origin.wire_url();
            self.write_opt_str(url.as_deref())?;
            let pragma = origin.wire_pragma();
            self.write_opt_str(pragma.as_deref())?;
            self.write_u32_le(origin.wire_parent_byte_offset())?;
            let budget =
                u64::try_from(origin.wire_scope_budget()).map_err(|_| AstWireError::TooLarge)?;
            self.write_var_u64(budget)?;
        }
        Ok(())
    }
}

impl Decoder<'_> {
    /// Parses the origin table located at `origins_offset` into `self.origins`.
    fn decode_origins(&mut self, count: usize) -> Result<(), AstWireError> {
        if count == 0 || count > self.origin_limit {
            return Err(AstWireError::TooManyOrigins);
        }
        let hint = self.reserve_hint(count);
        self.origins.reserve(hint);
        self.origin_depths.reserve(hint);
        for _ in 0..count {
            let (origin, depth) = self.decode_origin_entry()?;
            self.origins.push(origin);
            self.origin_depths.push(depth);
        }
        Ok(())
    }

    fn origin(&self, id: u32) -> Result<Arc<ScriptOrigin>, AstWireError> {
        self.origins
            .get(id as usize)
            .cloned()
            .ok_or(AstWireError::InvalidHeader("origin id"))
    }

    /// Reads one origin-table entry from the end of the blob (origin ids are
    /// resolved against entries already parsed in parent-before-child order).
    /// Returns the entry and its parent-chain depth, rejecting chains deeper
    /// than [`Decoder::origin_depth_limit`] so recursive drop and
    /// `ScriptOrigin::line_col` stay bounded for damaged input.
    fn decode_origin_entry(&mut self) -> Result<(Arc<ScriptOrigin>, usize), AstWireError> {
        let (parent, depth) = if self.read_bool()? {
            let index = self.read_var_u32()? as usize;
            if index >= self.origins.len() {
                return Err(AstWireError::InvalidHeader("origin parent"));
            }
            let parent_depth = self
                .origin_depths
                .get(index)
                .copied()
                .ok_or(AstWireError::InvalidHeader("origin parent depth"))?;
            let depth = parent_depth
                .checked_add(1)
                .ok_or(AstWireError::TooDeep)?;
            if depth > self.origin_depth_limit {
                return Err(AstWireError::TooDeep);
            }
            (Some(Arc::clone(&self.origins[index])), depth)
        } else {
            (None, 0)
        };
        let text: Arc<str> = Arc::from(self.read_str()?);
        let url = self.read_opt_str()?.map(Arc::<str>::from);
        let pragma = self.read_opt_str()?.map(Arc::<str>::from);
        let parent_byte_offset = self.read_u32_le()?;
        let budget = self.read_var_u64()?;
        let budget = usize::try_from(budget).map_err(|_| AstWireError::InvalidLength)?;
        Ok((
            ScriptOrigin::from_wire(
                text,
                url,
                pragma,
                parent,
                parent_byte_offset,
                budget,
            ),
            depth,
        ))
    }
}

fn unary_tag(op: JsUnaryOp) -> u8 {
    match op {
        JsUnaryOp::Plus => 0,
        JsUnaryOp::Minus => 1,
        JsUnaryOp::Not => 2,
        JsUnaryOp::BitNot => 3,
        JsUnaryOp::Typeof => 4,
        JsUnaryOp::Void => 5,
    }
}

fn unary_from_tag(tag: u8) -> Result<JsUnaryOp, AstWireError> {
    match tag {
        0 => Ok(JsUnaryOp::Plus),
        1 => Ok(JsUnaryOp::Minus),
        2 => Ok(JsUnaryOp::Not),
        3 => Ok(JsUnaryOp::BitNot),
        4 => Ok(JsUnaryOp::Typeof),
        5 => Ok(JsUnaryOp::Void),
        other => Err(AstWireError::InvalidTag {
            kind: "unary operator",
            tag: other,
        }),
    }
}

fn bin_tag(op: JsBinOp) -> u8 {
    match op {
        JsBinOp::Add => 0,
        JsBinOp::Sub => 1,
        JsBinOp::Mul => 2,
        JsBinOp::Div => 3,
        JsBinOp::Rem => 4,
        JsBinOp::Pow => 5,
        JsBinOp::BitAnd => 6,
        JsBinOp::BitOr => 7,
        JsBinOp::BitXor => 8,
        JsBinOp::Shl => 9,
        JsBinOp::Shr => 10,
        JsBinOp::UShr => 11,
        JsBinOp::Eq => 12,
        JsBinOp::Ne => 13,
        JsBinOp::StrictEq => 14,
        JsBinOp::StrictNe => 15,
        JsBinOp::Lt => 16,
        JsBinOp::Le => 17,
        JsBinOp::Gt => 18,
        JsBinOp::Ge => 19,
        JsBinOp::In => 20,
        JsBinOp::Instanceof => 21,
        JsBinOp::And => 22,
        JsBinOp::Or => 23,
        JsBinOp::Nullish => 24,
    }
}

fn bin_from_tag(tag: u8) -> Result<JsBinOp, AstWireError> {
    match tag {
        0 => Ok(JsBinOp::Add),
        1 => Ok(JsBinOp::Sub),
        2 => Ok(JsBinOp::Mul),
        3 => Ok(JsBinOp::Div),
        4 => Ok(JsBinOp::Rem),
        5 => Ok(JsBinOp::Pow),
        6 => Ok(JsBinOp::BitAnd),
        7 => Ok(JsBinOp::BitOr),
        8 => Ok(JsBinOp::BitXor),
        9 => Ok(JsBinOp::Shl),
        10 => Ok(JsBinOp::Shr),
        11 => Ok(JsBinOp::UShr),
        12 => Ok(JsBinOp::Eq),
        13 => Ok(JsBinOp::Ne),
        14 => Ok(JsBinOp::StrictEq),
        15 => Ok(JsBinOp::StrictNe),
        16 => Ok(JsBinOp::Lt),
        17 => Ok(JsBinOp::Le),
        18 => Ok(JsBinOp::Gt),
        19 => Ok(JsBinOp::Ge),
        20 => Ok(JsBinOp::In),
        21 => Ok(JsBinOp::Instanceof),
        22 => Ok(JsBinOp::And),
        23 => Ok(JsBinOp::Or),
        24 => Ok(JsBinOp::Nullish),
        other => Err(AstWireError::InvalidTag {
            kind: "binary operator",
            tag: other,
        }),
    }
}

fn assign_tag(op: JsAssignOp) -> u8 {
    match op {
        JsAssignOp::Assign => 0,
        JsAssignOp::Add => 1,
        JsAssignOp::Sub => 2,
        JsAssignOp::Mul => 3,
        JsAssignOp::Div => 4,
        JsAssignOp::Rem => 5,
        JsAssignOp::Pow => 6,
        JsAssignOp::BitAnd => 7,
        JsAssignOp::BitOr => 8,
        JsAssignOp::BitXor => 9,
        JsAssignOp::Shl => 10,
        JsAssignOp::Shr => 11,
        JsAssignOp::UShr => 12,
        JsAssignOp::And => 13,
        JsAssignOp::Or => 14,
        JsAssignOp::Nullish => 15,
    }
}

fn assign_from_tag(tag: u8) -> Result<JsAssignOp, AstWireError> {
    match tag {
        0 => Ok(JsAssignOp::Assign),
        1 => Ok(JsAssignOp::Add),
        2 => Ok(JsAssignOp::Sub),
        3 => Ok(JsAssignOp::Mul),
        4 => Ok(JsAssignOp::Div),
        5 => Ok(JsAssignOp::Rem),
        6 => Ok(JsAssignOp::Pow),
        7 => Ok(JsAssignOp::BitAnd),
        8 => Ok(JsAssignOp::BitOr),
        9 => Ok(JsAssignOp::BitXor),
        10 => Ok(JsAssignOp::Shl),
        11 => Ok(JsAssignOp::Shr),
        12 => Ok(JsAssignOp::UShr),
        13 => Ok(JsAssignOp::And),
        14 => Ok(JsAssignOp::Or),
        15 => Ok(JsAssignOp::Nullish),
        other => Err(AstWireError::InvalidTag {
            kind: "assignment operator",
            tag: other,
        }),
    }
}

fn var_kind_tag(kind: VarKind) -> u8 {
    match kind {
        VarKind::Var => 0,
        VarKind::Let => 1,
        VarKind::Const => 2,
        VarKind::Using => 3,
        VarKind::AwaitUsing => 4,
    }
}

fn var_kind_from_tag(tag: u8) -> Result<VarKind, AstWireError> {
    match tag {
        0 => Ok(VarKind::Var),
        1 => Ok(VarKind::Let),
        2 => Ok(VarKind::Const),
        3 => Ok(VarKind::Using),
        4 => Ok(VarKind::AwaitUsing),
        other => Err(AstWireError::InvalidTag {
            kind: "declaration kind",
            tag: other,
        }),
    }
}

fn method_kind_tag(kind: MethodKind) -> u8 {
    match kind {
        MethodKind::Method => 0,
        MethodKind::Getter => 1,
        MethodKind::Setter => 2,
    }
}

fn method_kind_from_tag(tag: u8) -> Result<MethodKind, AstWireError> {
    match tag {
        0 => Ok(MethodKind::Method),
        1 => Ok(MethodKind::Getter),
        2 => Ok(MethodKind::Setter),
        other => Err(AstWireError::InvalidTag {
            kind: "method kind",
            tag: other,
        }),
    }
}

impl Encoder {
    fn encode_stmts_list(&mut self, stmts: &[JsStmt], depth: usize) -> Result<(), AstWireError> {
        self.write_list_len(stmts.len())?;
        for stmt in stmts {
            self.encode_stmt(stmt, depth)?;
        }
        Ok(())
    }

    fn encode_stmt(&mut self, stmt: &JsStmt, depth: usize) -> Result<(), AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        match stmt {
            JsStmt::Empty => self.write_u8(STMT_EMPTY),
            JsStmt::Strict => self.write_u8(STMT_STRICT),
            JsStmt::With(pair) => {
                self.write_u8(STMT_WITH)?;
                self.encode_expr(&pair.0, depth + 1)?;
                self.encode_stmt(&pair.1, depth + 1)
            }
            JsStmt::Block(list) => {
                self.write_u8(STMT_BLOCK)?;
                self.encode_stmts_list(list, depth + 1)
            }
            JsStmt::Labeled(label, inner) => {
                self.write_u8(STMT_LABELED)?;
                self.write_str(label)?;
                self.encode_stmt(inner, depth + 1)
            }
            JsStmt::VarDecl { kind, decls } => {
                self.write_u8(STMT_VAR_DECL)?;
                self.write_u8(var_kind_tag(*kind))?;
                self.write_list_len(decls.len())?;
                for (pattern, init) in decls {
                    self.encode_pattern(pattern, depth + 1)?;
                    match init {
                        Some(expr) => {
                            self.write_bool(true)?;
                            self.encode_expr(expr, depth + 1)?;
                        }
                        None => self.write_bool(false)?,
                    }
                }
                Ok(())
            }
            JsStmt::FuncDecl(func) => {
                self.write_u8(STMT_FUNC_DECL)?;
                self.encode_function(func, depth + 1)
            }
            JsStmt::ClassDecl(class) => {
                self.write_u8(STMT_CLASS_DECL)?;
                self.write_str(&class.name)?;
                self.encode_expr(&class.expr, depth + 1)
            }
            JsStmt::Expr(expr) => {
                self.write_u8(STMT_EXPR)?;
                self.encode_expr(expr, depth + 1)
            }
            JsStmt::If(if_stmt) => {
                self.write_u8(STMT_IF)?;
                self.encode_expr(&if_stmt.cond, depth + 1)?;
                self.encode_stmt(&if_stmt.then_branch, depth + 1)?;
                match &if_stmt.else_branch {
                    Some(branch) => {
                        self.write_bool(true)?;
                        self.encode_stmt(branch, depth + 1)
                    }
                    None => self.write_bool(false),
                }
            }
            JsStmt::While(while_stmt) => {
                self.write_u8(STMT_WHILE)?;
                self.write_opt_str(while_stmt.label.as_deref())?;
                self.encode_expr(&while_stmt.cond, depth + 1)?;
                self.encode_stmt(&while_stmt.body, depth + 1)
            }
            JsStmt::DoWhile(do_while) => {
                self.write_u8(STMT_DO_WHILE)?;
                self.write_opt_str(do_while.label.as_deref())?;
                self.encode_stmt(&do_while.body, depth + 1)?;
                self.encode_expr(&do_while.cond, depth + 1)
            }
            JsStmt::For(for_stmt) => {
                self.write_u8(STMT_FOR)?;
                self.write_opt_str(for_stmt.label.as_deref())?;
                match &for_stmt.init {
                    Some(init) => {
                        self.write_bool(true)?;
                        self.encode_stmt(init, depth + 1)?;
                    }
                    None => self.write_bool(false)?,
                }
                match &for_stmt.cond {
                    Some(cond) => {
                        self.write_bool(true)?;
                        self.encode_expr(cond, depth + 1)?;
                    }
                    None => self.write_bool(false)?,
                }
                match &for_stmt.step {
                    Some(step) => {
                        self.write_bool(true)?;
                        self.encode_expr(step, depth + 1)?;
                    }
                    None => self.write_bool(false)?,
                }
                self.encode_stmt(&for_stmt.body, depth + 1)
            }
            JsStmt::ForInOf(for_in_of) => {
                self.write_u8(STMT_FOR_IN_OF)?;
                self.write_opt_str(for_in_of.label.as_deref())?;
                self.write_bool(for_in_of.is_of)?;
                self.write_bool(for_in_of.is_await)?;
                match for_in_of.var_kind {
                    Some(kind) => {
                        self.write_bool(true)?;
                        self.write_u8(var_kind_tag(kind))?;
                    }
                    None => self.write_bool(false)?,
                }
                self.encode_pattern(&for_in_of.pattern, depth + 1)?;
                self.encode_expr(&for_in_of.iterable, depth + 1)?;
                self.encode_stmt(&for_in_of.body, depth + 1)
            }
            JsStmt::Switch(switch) => {
                self.write_u8(STMT_SWITCH)?;
                self.encode_expr(&switch.discriminant, depth + 1)?;
                self.write_list_len(switch.cases.len())?;
                for (test, body) in &switch.cases {
                    match test {
                        Some(expr) => {
                            self.write_bool(true)?;
                            self.encode_expr(expr, depth + 1)?;
                        }
                        None => self.write_bool(false)?,
                    }
                    self.encode_stmts_list(body, depth + 1)?;
                }
                Ok(())
            }
            JsStmt::Return(expr) => {
                self.write_u8(STMT_RETURN)?;
                match expr {
                    Some(expr) => {
                        self.write_bool(true)?;
                        self.encode_expr(expr, depth + 1)
                    }
                    None => self.write_bool(false),
                }
            }
            JsStmt::Break(label) => {
                self.write_u8(STMT_BREAK)?;
                self.write_opt_str(label.as_deref())
            }
            JsStmt::Continue(label) => {
                self.write_u8(STMT_CONTINUE)?;
                self.write_opt_str(label.as_deref())
            }
            JsStmt::Throw(expr) => {
                self.write_u8(STMT_THROW)?;
                self.encode_expr(expr, depth + 1)
            }
            JsStmt::Try(try_stmt) => {
                self.write_u8(STMT_TRY)?;
                self.encode_stmts_list(&try_stmt.try_block, depth + 1)?;
                match &try_stmt.catch_param {
                    Some(pattern) => {
                        self.write_bool(true)?;
                        self.encode_pattern(pattern, depth + 1)?;
                    }
                    None => self.write_bool(false)?,
                }
                match &try_stmt.catch_block {
                    Some(block) => {
                        self.write_bool(true)?;
                        self.encode_stmts_list(block, depth + 1)?;
                    }
                    None => self.write_bool(false)?,
                }
                match &try_stmt.finally_block {
                    Some(block) => {
                        self.write_bool(true)?;
                        self.encode_stmts_list(block, depth + 1)
                    }
                    None => self.write_bool(false),
                }
            }
        }
    }

    fn encode_pattern(
        &mut self,
        pattern: &BindingPattern,
        depth: usize,
    ) -> Result<(), AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        match pattern {
            BindingPattern::Ident(name) => {
                self.write_u8(PAT_IDENT)?;
                self.write_str(name)
            }
            BindingPattern::Target(expr) => {
                self.write_u8(PAT_TARGET)?;
                self.encode_expr(expr, depth + 1)
            }
            BindingPattern::Array(items, rest) => {
                self.write_u8(PAT_ARRAY)?;
                self.write_list_len(items.len())?;
                for item in items {
                    match item {
                        Some((pattern, default)) => {
                            self.write_bool(true)?;
                            self.encode_pattern(pattern, depth + 1)?;
                            match default {
                                Some(expr) => {
                                    self.write_bool(true)?;
                                    self.encode_expr(expr, depth + 1)?;
                                }
                                None => self.write_bool(false)?,
                            }
                        }
                        None => self.write_bool(false)?,
                    }
                }
                match rest {
                    Some(rest) => {
                        self.write_bool(true)?;
                        self.encode_pattern(rest, depth + 1)
                    }
                    None => self.write_bool(false),
                }
            }
            BindingPattern::Object(fields, rest) => {
                self.write_u8(PAT_OBJECT)?;
                self.write_list_len(fields.len())?;
                for (key, pattern, default) in fields {
                    self.encode_prop_key(key, depth + 1)?;
                    self.encode_pattern(pattern, depth + 1)?;
                    match default {
                        Some(expr) => {
                            self.write_bool(true)?;
                            self.encode_expr(expr, depth + 1)?;
                        }
                        None => self.write_bool(false)?,
                    }
                }
                match rest {
                    Some(rest) => {
                        self.write_bool(true)?;
                        self.encode_pattern(rest, depth + 1)
                    }
                    None => self.write_bool(false),
                }
            }
        }
    }

    fn encode_prop_key(&mut self, key: &PropKey, child_depth: usize) -> Result<(), AstWireError> {
        match key {
            PropKey::Static(name) => {
                self.write_u8(KEY_STATIC)?;
                self.write_str(name)
            }
            PropKey::Computed(expr) => {
                self.write_u8(KEY_COMPUTED)?;
                self.encode_expr(expr, child_depth)
            }
        }
    }

    fn encode_class_key(&mut self, key: &ClassKey, child_depth: usize) -> Result<(), AstWireError> {
        match key {
            ClassKey::Public(name) => {
                self.write_u8(CLASS_KEY_PUBLIC)?;
                self.write_str(name)
            }
            ClassKey::Computed(expr) => {
                self.write_u8(CLASS_KEY_COMPUTED)?;
                self.encode_expr(expr, child_depth)
            }
            ClassKey::Private(name) => {
                self.write_u8(CLASS_KEY_PRIVATE)?;
                self.write_str(name)
            }
        }
    }

    fn encode_array_elem(
        &mut self,
        elem: &ArrayElem,
        child_depth: usize,
    ) -> Result<(), AstWireError> {
        match elem {
            ArrayElem::Single(expr) => {
                self.write_u8(ELEM_SINGLE)?;
                self.encode_expr(expr, child_depth)
            }
            ArrayElem::Spread(expr) => {
                self.write_u8(ELEM_SPREAD)?;
                self.encode_expr(expr, child_depth)
            }
            ArrayElem::Hole => self.write_u8(ELEM_HOLE),
        }
    }

    fn encode_prop_def(&mut self, prop: &PropDef, depth: usize) -> Result<(), AstWireError> {
        match prop {
            PropDef::Prototype(expr) => {
                self.write_u8(PROP_PROTOTYPE)?;
                self.encode_expr(expr, depth)
            }
            PropDef::KeyVal { key, val, kind } => {
                self.write_u8(PROP_KEY_VAL)?;
                self.encode_prop_key(key, depth)?;
                self.write_u8(method_kind_tag(*kind))?;
                self.encode_expr(val, depth)
            }
            PropDef::Spread(expr) => {
                self.write_u8(PROP_SPREAD)?;
                self.encode_expr(expr, depth)
            }
        }
    }

    fn encode_decorator(&mut self, decorator: &Decorator, child_depth: usize) -> Result<(), AstWireError> {
        self.encode_expr(&decorator.expr, child_depth)?;
        match &decorator.receiver {
            Some(expr) => {
                self.write_bool(true)?;
                self.encode_expr(expr, child_depth)
            }
            None => self.write_bool(false),
        }
    }

    fn encode_class(&mut self, class: &ClassExpr, depth: usize) -> Result<(), AstWireError> {
        self.write_list_len(class.decorators.len())?;
        for decorator in &class.decorators {
            self.encode_decorator(decorator, depth + 1)?;
        }
        self.write_str(class.name.as_deref().unwrap_or(""))?;
        self.write_bool(class.name.is_some())?;
        self.encode_function_source(class.source.as_ref())?;
        match &class.super_class {
            Some(expr) => {
                self.write_bool(true)?;
                self.encode_expr(expr, depth + 1)?;
            }
            None => self.write_bool(false)?,
        }
        match &class.constructor {
            Some(func) => {
                self.write_bool(true)?;
                self.encode_function(func, depth + 1)?;
            }
            None => self.write_bool(false)?,
        }
        self.write_list_len(class.elements.len())?;
        for element in &class.elements {
            self.encode_class_element(element, depth + 1)?;
        }
        self.write_list_len(class.private_names.len())?;
        for name in &class.private_names {
            self.write_str(name)?;
        }
        Ok(())
    }

    fn encode_class_element(
        &mut self,
        element: &ClassElement,
        depth: usize,
    ) -> Result<(), AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        match element {
            ClassElement::Field {
                decorators,
                key,
                init,
                is_static,
                auto,
            } => {
                self.write_u8(CLASS_ELEM_FIELD)?;
                self.write_list_len(decorators.len())?;
                for decorator in decorators {
                    self.encode_decorator(decorator, depth + 1)?;
                }
                self.encode_class_key(key, depth + 1)?;
                match init {
                    Some(expr) => {
                        self.write_bool(true)?;
                        self.encode_expr(expr, depth + 1)?;
                    }
                    None => self.write_bool(false)?,
                }
                self.write_bool(*is_static)?;
                self.write_bool(*auto)
            }
            ClassElement::Method {
                decorators,
                key,
                func,
                is_static,
                kind,
            } => {
                self.write_u8(CLASS_ELEM_METHOD)?;
                self.write_list_len(decorators.len())?;
                for decorator in decorators {
                    self.encode_decorator(decorator, depth + 1)?;
                }
                self.encode_class_key(key, depth + 1)?;
                self.write_bool(*is_static)?;
                self.write_u8(method_kind_tag(*kind))?;
                self.encode_function(func, depth + 1)
            }
            ClassElement::StaticBlock(stmts) => {
                self.write_u8(CLASS_ELEM_STATIC_BLOCK)?;
                self.encode_stmts_list(stmts, depth + 1)
            }
        }
    }

    fn encode_function(
        &mut self,
        func: &FunctionAst,
        depth: usize,
    ) -> Result<(), AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        match func.constructor {
            Some(ClassConstructor::Base) => self.write_u8(1)?,
            Some(ClassConstructor::Derived) => self.write_u8(2)?,
            None => self.write_u8(0)?,
        }
        self.write_bool(func.implicit)?;
        self.write_bool(func.strict)?;
        self.encode_function_source(func.source.as_ref())?;
        match &func.name {
            Some(name) => {
                self.write_bool(true)?;
                self.write_str(name)?;
            }
            None => self.write_bool(false)?,
        }
        self.write_list_len(func.params.len())?;
        for param in &func.params {
            self.encode_param(param, depth + 1)?;
        }
        self.encode_stmts_list(&func.body, depth + 1)?;
        self.write_bool(func.is_arrow)?;
        self.write_bool(func.is_method)?;
        self.write_bool(func.is_async)?;
        self.write_bool(func.is_generator)?;
        self.write_bool(func.has_declarations)?;
        self.write_bool(func.simple_params)?;
        match &func.fast_num {
            Some(code) => {
                self.write_bool(true)?;
                self.encode_num_code(code, depth + 1)?;
            }
            None => self.write_bool(false)?,
        }
        Ok(())
    }

    fn encode_param(&mut self, param: &ParamSpec, depth: usize) -> Result<(), AstWireError> {
        self.encode_pattern(&param.pattern, depth)?;
        match &param.default {
            Some(expr) => {
                self.write_bool(true)?;
                self.encode_expr(expr, depth + 1)?;
            }
            None => self.write_bool(false)?,
        }
        self.write_bool(param.is_rest)
    }

    fn encode_num_code(&mut self, code: &crate::fastnum::NumCode, depth: usize) -> Result<(), AstWireError> {
        self.check_depth(depth)?;
        self.write_list_len(code.ops.len())?;
        for op in &code.ops {
            match op {
                crate::fastnum::NumOp::Const(value) => {
                    self.write_u8(NUM_OP_CONST)?;
                    self.write_f64(*value)?;
                }
                crate::fastnum::NumOp::Param(index) => {
                    self.write_u8(NUM_OP_PARAM)?;
                    self.write_u16_le(*index)?;
                }
                crate::fastnum::NumOp::Bin(op) => {
                    self.write_u8(NUM_OP_BIN)?;
                    self.write_u8(bin_tag(*op))?;
                }
                crate::fastnum::NumOp::Unary(op) => {
                    self.write_u8(NUM_OP_UNARY)?;
                    self.write_u8(unary_tag(*op))?;
                }
                crate::fastnum::NumOp::Call(index) => {
                    self.write_u8(NUM_OP_CALL)?;
                    self.write_u16_le(*index)?;
                }
            }
        }
        self.write_list_len(code.arity)?;
        self.write_list_len(code.callees.len())?;
        for callee in &code.callees {
            self.encode_num_code(callee, depth + 1)?;
        }
        Ok(())
    }

    fn encode_function_source(
        &mut self,
        source: Option<&FunctionSource>,
    ) -> Result<(), AstWireError> {
        match source {
            Some(source) => {
                self.write_bool(true)?;
                let origin_id = self.intern_origin(&source.origin)?;
                self.write_var_u32(origin_id)?;
                self.write_bool(source.needs_arguments)?;
                self.write_bool(source.needs_target)?;
                self.write_bool(source.may_eval)?;
                self.write_u32_le(source.params_start)?;
                self.write_u32_le(source.start)?;
                self.write_u32_le(source.end)?;
            }
            None => self.write_bool(false)?,
        }
        Ok(())
    }

    fn encode_template_parts(&mut self, parts: &TemplateParts) -> Result<(), AstWireError> {
        self.write_list_len(parts.cooked.len())?;
        for part in &parts.cooked {
            match part {
                Some(text) => {
                    self.write_bool(true)?;
                    self.encode_js_string(text)?;
                }
                None => self.write_bool(false)?,
            }
        }
        self.write_list_len(parts.raw.len())?;
        for raw in &parts.raw {
            self.write_str(raw)?;
        }
        Ok(())
    }

    fn encode_js_string(&mut self, value: &JsString) -> Result<(), AstWireError> {
        match value.wire_wide() {
            Some((text, units)) => {
                self.write_u8(1)?;
                self.write_str(text)?;
                self.write_list_len(units.len())?;
                for unit in units {
                    self.write_u16_le(*unit)?;
                }
            }
            None => {
                self.write_u8(0)?;
                self.write_str(value)?;
            }
        }
        Ok(())
    }

    fn encode_bigint(&mut self, value: &BigInt) -> Result<(), AstWireError> {
        let (negative, limbs) = value.wire_limbs();
        self.write_bool(negative)?;
        self.write_list_len(limbs.len())?;
        for limb in limbs {
            self.write_u32_le(*limb)?;
        }
        Ok(())
    }

    fn encode_regex(&mut self, pattern: &crate::regexp::Pattern) -> Result<(), AstWireError> {
        self.write_str(&pattern.source)?;
        self.write_str(&pattern.flags)
    }

    fn encode_expr(&mut self, expr: &JsExpr, depth: usize) -> Result<(), AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        match expr {
            JsExpr::Undefined => self.write_u8(EXPR_UNDEFINED),
            JsExpr::Null => self.write_u8(EXPR_NULL),
            JsExpr::Bool(value) => {
                self.write_u8(EXPR_BOOL)?;
                self.write_bool(*value)
            }
            JsExpr::Number(value) => {
                self.write_u8(EXPR_NUMBER)?;
                self.write_f64(*value)
            }
            JsExpr::BigInt(value) => {
                self.write_u8(EXPR_BIGINT)?;
                self.encode_bigint(value)
            }
            JsExpr::Str(value) => {
                self.write_u8(EXPR_STR)?;
                self.encode_js_string(value)
            }
            JsExpr::Regex(value) => {
                self.write_u8(EXPR_REGEX)?;
                self.encode_regex(value)
            }
            JsExpr::This => self.write_u8(EXPR_THIS),
            JsExpr::NewTarget => self.write_u8(EXPR_NEW_TARGET),
            JsExpr::Super => self.write_u8(EXPR_SUPER),
            JsExpr::PrivateIn(pair) => {
                self.write_u8(EXPR_PRIVATE_IN)?;
                self.write_str(&pair.0)?;
                self.encode_expr(&pair.1, depth + 1)
            }
            JsExpr::Ident(ident) => {
                self.write_u8(EXPR_IDENT)?;
                self.write_str(ident.as_str())?;
                self.write_u32_le(ident.pos)
            }
            JsExpr::Template(template) => {
                self.write_u8(EXPR_TEMPLATE)?;
                self.write_list_len(template.parts.len())?;
                for part in template.parts.iter() {
                    self.encode_js_string(part)?;
                }
                self.write_list_len(template.exprs.len())?;
                for child in template.exprs.iter() {
                    self.encode_expr(child, depth + 1)?;
                }
                Ok(())
            }
            JsExpr::TaggedTemplate(template) => {
                self.write_u8(EXPR_TAGGED_TEMPLATE)?;
                self.encode_expr(&template.tag, depth + 1)?;
                self.encode_template_parts(&template.parts)?;
                self.write_u32_le(template.pos)?;
                self.write_list_len(template.exprs.len())?;
                for child in template.exprs.iter() {
                    self.encode_expr(child, depth + 1)?;
                }
                Ok(())
            }
            JsExpr::Array(elements) => {
                self.write_u8(EXPR_ARRAY)?;
                self.write_list_len(elements.len())?;
                for elem in elements {
                    self.encode_array_elem(elem, depth + 1)?;
                }
                Ok(())
            }
            JsExpr::Object(props) => {
                self.write_u8(EXPR_OBJECT)?;
                self.write_list_len(props.len())?;
                for prop in props {
                    self.encode_prop_def(prop, depth + 1)?;
                }
                Ok(())
            }
            JsExpr::Function(func) => {
                self.write_u8(EXPR_FUNCTION)?;
                self.encode_function(func, depth + 1)
            }
            JsExpr::Class(class) => {
                self.write_u8(EXPR_CLASS)?;
                self.encode_class(class, depth + 1)
            }
            JsExpr::Member(member) => {
                self.write_u8(EXPR_MEMBER)?;
                self.encode_expr(&member.object, depth + 1)?;
                self.write_str(&member.prop)?;
                self.write_bool(member.optional)?;
                self.write_u32_le(member.pos)
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                self.write_u8(EXPR_INDEX)?;
                self.encode_expr(object, depth + 1)?;
                self.encode_expr(index, depth + 1)?;
                self.write_bool(*optional)?;
                self.write_u32_le(*pos)
            }
            JsExpr::Call(call) => {
                self.write_u8(EXPR_CALL)?;
                self.encode_expr(&call.callee, depth + 1)?;
                self.write_list_len(call.args.len())?;
                for arg in call.args.iter() {
                    self.encode_array_elem(arg, depth + 1)?;
                }
                self.write_bool(call.optional)?;
                self.write_u32_le(call.pos)
            }
            JsExpr::New(new_expr) => {
                self.write_u8(EXPR_NEW)?;
                self.encode_expr(&new_expr.callee, depth + 1)?;
                self.write_list_len(new_expr.args.len())?;
                for arg in new_expr.args.iter() {
                    self.encode_array_elem(arg, depth + 1)?;
                }
                self.write_u32_le(new_expr.pos)
            }
            JsExpr::Unary(op, inner) => {
                self.write_u8(EXPR_UNARY)?;
                self.write_u8(unary_tag(*op))?;
                self.encode_expr(inner, depth + 1)
            }
            JsExpr::Delete(inner) => {
                self.write_u8(EXPR_DELETE)?;
                self.encode_expr(inner, depth + 1)
            }
            JsExpr::OptionalChain(inner) => {
                self.write_u8(EXPR_OPTIONAL_CHAIN)?;
                self.encode_expr(inner, depth + 1)
            }
            JsExpr::Await(inner) => {
                self.write_u8(EXPR_AWAIT)?;
                self.encode_expr(inner, depth + 1)
            }
            JsExpr::Yield(inner, delegate) => {
                self.write_u8(EXPR_YIELD)?;
                self.write_bool(*delegate)?;
                self.encode_expr(inner, depth + 1)
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                self.write_u8(EXPR_UPDATE)?;
                self.encode_expr(target, depth + 1)?;
                self.write_f64(*delta)?;
                self.write_bool(*prefix)
            }
            JsExpr::Binary(op, left, right) => {
                self.write_u8(EXPR_BINARY)?;
                self.write_u8(bin_tag(*op))?;
                self.encode_expr(left, depth + 1)?;
                self.encode_expr(right, depth + 1)
            }
            JsExpr::Ternary(cond, then_expr, else_expr) => {
                self.write_u8(EXPR_TERNARY)?;
                self.encode_expr(cond, depth + 1)?;
                self.encode_expr(then_expr, depth + 1)?;
                self.encode_expr(else_expr, depth + 1)
            }
            JsExpr::Assign {
                op,
                infer_name,
                pos,
                target,
                value,
            } => {
                self.write_u8(EXPR_ASSIGN)?;
                self.write_u8(assign_tag(*op))?;
                self.write_bool(*infer_name)?;
                self.write_u32_le(*pos)?;
                self.encode_expr(target, depth + 1)?;
                self.encode_expr(value, depth + 1)
            }
            JsExpr::DestructureAssign { pattern, value } => {
                self.write_u8(EXPR_DESTRUCTURE_ASSIGN)?;
                self.encode_pattern(pattern, depth + 1)?;
                self.encode_expr(value, depth + 1)
            }
            JsExpr::Sequence(list) => {
                self.write_u8(EXPR_SEQUENCE)?;
                self.write_list_len(list.len())?;
                for expr in list {
                    self.encode_expr(expr, depth + 1)?;
                }
                Ok(())
            }
        }
    }
}

impl Decoder<'_> {
    fn read_count_min(&mut self, min_bytes: usize) -> Result<usize, AstWireError> {
        let len = self.read_var_u32()? as usize;
        if len > MAX_WIRE_SEQUENCE {
            return Err(AstWireError::InvalidLength);
        }
        let need = len
            .checked_mul(min_bytes)
            .ok_or(AstWireError::InvalidLength)?;
        if need > self.remaining() {
            return Err(AstWireError::InvalidLength);
        }
        Ok(len)
    }

    fn read_count(&mut self) -> Result<usize, AstWireError> {
        self.read_count_min(1)
    }

    fn decode_stmts_list(&mut self, depth: usize) -> Result<Vec<JsStmt>, AstWireError> {
        let len = self.read_count()?;
        let mut out = Vec::with_capacity(self.reserve_hint(len));
        for _ in 0..len {
            out.push(self.decode_stmt(depth)?);
        }
        Ok(out)
    }

    fn decode_stmt(&mut self, depth: usize) -> Result<JsStmt, AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        let tag = self.read_u8()?;
        match tag {
            STMT_EMPTY => Ok(JsStmt::Empty),
            STMT_STRICT => Ok(JsStmt::Strict),
            STMT_WITH => {
                let expr = self.decode_expr(depth + 1)?;
                let body = self.decode_stmt(depth + 1)?;
                Ok(JsStmt::With(Box::new((expr, body))))
            }
            STMT_BLOCK => Ok(JsStmt::Block(self.decode_stmts_list(depth + 1)?)),
            STMT_LABELED => {
                let label = self.read_str()?;
                let inner = self.decode_stmt(depth + 1)?;
                Ok(JsStmt::Labeled(label, Box::new(inner)))
            }
            STMT_VAR_DECL => {
                let kind = var_kind_from_tag(self.read_u8()?)?;
                let len = self.read_count()?;
                let mut decls = Vec::with_capacity(self.reserve_hint(len));
                for _ in 0..len {
                    let pattern = self.decode_pattern(depth + 1)?;
                    let init = if self.read_bool()? {
                        Some(self.decode_expr(depth + 1)?)
                    } else {
                        None
                    };
                    decls.push((pattern, init));
                }
                Ok(JsStmt::VarDecl { kind, decls })
            }
            STMT_FUNC_DECL => Ok(JsStmt::FuncDecl(Arc::new(self.decode_function(depth + 1)?))),
            STMT_CLASS_DECL => {
                let name = self.read_str()?;
                let expr = self.decode_expr(depth + 1)?;
                Ok(JsStmt::ClassDecl(Box::new(ClassDeclStmt { name, expr })))
            }
            STMT_EXPR => Ok(JsStmt::Expr(self.decode_expr(depth + 1)?)),
            STMT_IF => {
                let cond = self.decode_expr(depth + 1)?;
                let then_branch = self.decode_stmt(depth + 1)?;
                let else_branch = if self.read_bool()? {
                    Some(self.decode_stmt(depth + 1)?)
                } else {
                    None
                };
                Ok(JsStmt::If(Box::new(IfStmt {
                    cond,
                    then_branch,
                    else_branch,
                })))
            }
            STMT_WHILE => {
                let label = self.read_opt_str()?;
                let cond = self.decode_expr(depth + 1)?;
                let body = self.decode_stmt(depth + 1)?;
                Ok(JsStmt::While(Box::new(WhileStmt {
                    label,
                    cond,
                    body,
                    hot: LoopHot::new(),
                })))
            }
            STMT_DO_WHILE => {
                let label = self.read_opt_str()?;
                let body = self.decode_stmt(depth + 1)?;
                let cond = self.decode_expr(depth + 1)?;
                Ok(JsStmt::DoWhile(Box::new(DoWhileStmt {
                    label,
                    body,
                    cond,
                })))
            }
            STMT_FOR => {
                let label = self.read_opt_str()?;
                let init = if self.read_bool()? {
                    Some(self.decode_stmt(depth + 1)?)
                } else {
                    None
                };
                let cond = if self.read_bool()? {
                    Some(self.decode_expr(depth + 1)?)
                } else {
                    None
                };
                let step = if self.read_bool()? {
                    Some(self.decode_expr(depth + 1)?)
                } else {
                    None
                };
                let body = self.decode_stmt(depth + 1)?;
                Ok(JsStmt::For(Box::new(ForStmt {
                    label,
                    init,
                    cond,
                    step,
                    body,
                    ic: LoopIc::new(),
                })))
            }
            STMT_FOR_IN_OF => {
                let label = self.read_opt_str()?;
                let is_of = self.read_bool()?;
                let is_await = self.read_bool()?;
                let var_kind = if self.read_bool()? {
                    Some(var_kind_from_tag(self.read_u8()?)?)
                } else {
                    None
                };
                let pattern = self.decode_pattern(depth + 1)?;
                let iterable = self.decode_expr(depth + 1)?;
                let body = self.decode_stmt(depth + 1)?;
                Ok(JsStmt::ForInOf(Box::new(ForInOfStmt {
                    label,
                    is_of,
                    is_await,
                    var_kind,
                    pattern,
                    iterable,
                    body,
                    ic: LoopIc::new(),
                })))
            }
            STMT_SWITCH => {
                let discriminant = self.decode_expr(depth + 1)?;
                let len = self.read_count()?;
                let mut cases = Vec::with_capacity(self.reserve_hint(len));
                for _ in 0..len {
                    let test = if self.read_bool()? {
                        Some(self.decode_expr(depth + 1)?)
                    } else {
                        None
                    };
                    let body = self.decode_stmts_list(depth + 1)?;
                    cases.push((test, body));
                }
                Ok(JsStmt::Switch(Box::new(SwitchStmt {
                    discriminant,
                    cases,
                })))
            }
            STMT_RETURN => {
                let expr = if self.read_bool()? {
                    Some(self.decode_expr(depth + 1)?)
                } else {
                    None
                };
                Ok(JsStmt::Return(expr))
            }
            STMT_BREAK => Ok(JsStmt::Break(self.read_opt_str()?)),
            STMT_CONTINUE => Ok(JsStmt::Continue(self.read_opt_str()?)),
            STMT_THROW => Ok(JsStmt::Throw(self.decode_expr(depth + 1)?)),
            STMT_TRY => {
                let try_block = self.decode_stmts_list(depth + 1)?;
                let catch_param = if self.read_bool()? {
                    Some(Box::new(self.decode_pattern(depth + 1)?))
                } else {
                    None
                };
                let catch_block = if self.read_bool()? {
                    Some(self.decode_stmts_list(depth + 1)?)
                } else {
                    None
                };
                let finally_block = if self.read_bool()? {
                    Some(self.decode_stmts_list(depth + 1)?)
                } else {
                    None
                };
                Ok(JsStmt::Try(Box::new(TryStmt {
                    try_block,
                    catch_param,
                    catch_block,
                    finally_block,
                })))
            }
            other => Err(AstWireError::InvalidTag {
                kind: "statement",
                tag: other,
            }),
        }
    }

    fn decode_pattern(&mut self, depth: usize) -> Result<BindingPattern, AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        let tag = self.read_u8()?;
        match tag {
            PAT_IDENT => Ok(BindingPattern::Ident(self.read_str()?)),
            PAT_TARGET => Ok(BindingPattern::Target(Box::new(
                self.decode_expr(depth + 1)?,
            ))),
            PAT_ARRAY => {
                let len = self.read_count()?;
                let mut items = Vec::with_capacity(self.reserve_hint(len));
                for _ in 0..len {
                    if self.read_bool()? {
                        let pattern = self.decode_pattern(depth + 1)?;
                        let default = if self.read_bool()? {
                            Some(self.decode_expr(depth + 1)?)
                        } else {
                            None
                        };
                        items.push(Some((pattern, default)));
                    } else {
                        items.push(None);
                    }
                }
                let rest = if self.read_bool()? {
                    Some(Box::new(self.decode_pattern(depth + 1)?))
                } else {
                    None
                };
                Ok(BindingPattern::Array(items, rest))
            }
            PAT_OBJECT => {
                let len = self.read_count()?;
                let mut fields = Vec::with_capacity(self.reserve_hint(len));
                for _ in 0..len {
                    let key = self.decode_prop_key(depth + 1)?;
                    let pattern = self.decode_pattern(depth + 1)?;
                    let default = if self.read_bool()? {
                        Some(self.decode_expr(depth + 1)?)
                    } else {
                        None
                    };
                    fields.push((key, pattern, default));
                }
                let rest = if self.read_bool()? {
                    Some(Box::new(self.decode_pattern(depth + 1)?))
                } else {
                    None
                };
                Ok(BindingPattern::Object(fields, rest))
            }
            other => Err(AstWireError::InvalidTag {
                kind: "binding pattern",
                tag: other,
            }),
        }
    }

    fn decode_prop_key(&mut self, child_depth: usize) -> Result<PropKey, AstWireError> {
        match self.read_u8()? {
            KEY_STATIC => Ok(PropKey::Static(self.read_str()?)),
            KEY_COMPUTED => Ok(PropKey::Computed(self.decode_expr(child_depth)?)),
            other => Err(AstWireError::InvalidTag {
                kind: "property key",
                tag: other,
            }),
        }
    }

    fn decode_class_key(&mut self, child_depth: usize) -> Result<ClassKey, AstWireError> {
        match self.read_u8()? {
            CLASS_KEY_PUBLIC => Ok(ClassKey::Public(self.read_str()?)),
            CLASS_KEY_COMPUTED => Ok(ClassKey::Computed(self.decode_expr(child_depth)?)),
            CLASS_KEY_PRIVATE => Ok(ClassKey::Private(self.read_str()?)),
            other => Err(AstWireError::InvalidTag {
                kind: "class key",
                tag: other,
            }),
        }
    }

    fn decode_array_elem(&mut self, child_depth: usize) -> Result<ArrayElem, AstWireError> {
        match self.read_u8()? {
            ELEM_SINGLE => Ok(ArrayElem::Single(self.decode_expr(child_depth)?)),
            ELEM_SPREAD => Ok(ArrayElem::Spread(self.decode_expr(child_depth)?)),
            ELEM_HOLE => Ok(ArrayElem::Hole),
            other => Err(AstWireError::InvalidTag {
                kind: "array element",
                tag: other,
            }),
        }
    }

    fn decode_array_elems(
        &mut self,
        depth: usize,
    ) -> Result<Box<[ArrayElem]>, AstWireError> {
        let len = self.read_count()?;
        let mut out = Vec::with_capacity(self.reserve_hint(len));
        for _ in 0..len {
            out.push(self.decode_array_elem(depth)?);
        }
        Ok(out.into_boxed_slice())
    }

    fn decode_prop_def(&mut self, depth: usize) -> Result<PropDef, AstWireError> {
        match self.read_u8()? {
            PROP_PROTOTYPE => Ok(PropDef::Prototype(self.decode_expr(depth)?)),
            PROP_KEY_VAL => {
                let key = self.decode_prop_key(depth)?;
                let kind = method_kind_from_tag(self.read_u8()?)?;
                let val = self.decode_expr(depth)?;
                Ok(PropDef::KeyVal { key, val, kind })
            }
            PROP_SPREAD => Ok(PropDef::Spread(self.decode_expr(depth)?)),
            other => Err(AstWireError::InvalidTag {
                kind: "property definition",
                tag: other,
            }),
        }
    }

    fn decode_decorator(&mut self, child_depth: usize) -> Result<Decorator, AstWireError> {
        let expr = self.decode_expr(child_depth)?;
        let receiver = if self.read_bool()? {
            Some(self.decode_expr(child_depth)?)
        } else {
            None
        };
        Ok(Decorator { expr, receiver })
    }

    fn decode_decorators(&mut self, child_depth: usize) -> Result<Vec<Decorator>, AstWireError> {
        let len = self.read_count()?;
        let mut out = Vec::with_capacity(self.reserve_hint(len));
        for _ in 0..len {
            out.push(self.decode_decorator(child_depth)?);
        }
        Ok(out)
    }

    fn decode_class(&mut self, depth: usize) -> Result<ClassExpr, AstWireError> {
        let decorators = self.decode_decorators(depth + 1)?;
        let name_text = self.read_str()?;
        let has_name = self.read_bool()?;
        let name = if has_name { Some(name_text) } else { None };
        let source = self.decode_function_source()?;
        let super_class = if self.read_bool()? {
            Some(Box::new(self.decode_expr(depth + 1)?))
        } else {
            None
        };
        let constructor = if self.read_bool()? {
            Some(Arc::new(self.decode_function(depth + 1)?))
        } else {
            None
        };
        let len = self.read_count()?;
        let mut elements = Vec::with_capacity(self.reserve_hint(len));
        for _ in 0..len {
            elements.push(self.decode_class_element(depth + 1)?);
        }
        let names_len = self.read_count()?;
        let mut private_names = Vec::with_capacity(self.reserve_hint(names_len));
        for _ in 0..names_len {
            private_names.push(self.read_str()?);
        }
        Ok(ClassExpr {
            decorators,
            suspended_scope: None,
            source,
            name,
            super_class,
            constructor,
            elements,
            private_names,
        })
    }

    fn decode_class_element(&mut self, depth: usize) -> Result<ClassElement, AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        let tag = self.read_u8()?;
        match tag {
            CLASS_ELEM_FIELD => {
                let decorators = self.decode_decorators(depth + 1)?;
                let key = self.decode_class_key(depth + 1)?;
                let init = if self.read_bool()? {
                    Some(self.decode_expr(depth + 1)?)
                } else {
                    None
                };
                let is_static = self.read_bool()?;
                let auto = self.read_bool()?;
                Ok(ClassElement::Field {
                    decorators,
                    key,
                    init,
                    is_static,
                    auto,
                })
            }
            CLASS_ELEM_METHOD => {
                let decorators = self.decode_decorators(depth + 1)?;
                let key = self.decode_class_key(depth + 1)?;
                let is_static = self.read_bool()?;
                let kind = method_kind_from_tag(self.read_u8()?)?;
                let func = Arc::new(self.decode_function(depth + 1)?);
                Ok(ClassElement::Method {
                    decorators,
                    key,
                    func,
                    is_static,
                    kind,
                })
            }
            CLASS_ELEM_STATIC_BLOCK => {
                Ok(ClassElement::StaticBlock(self.decode_stmts_list(depth + 1)?))
            }
            other => Err(AstWireError::InvalidTag {
                kind: "class element",
                tag: other,
            }),
        }
    }

    fn decode_function(&mut self, depth: usize) -> Result<FunctionAst, AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        let constructor = match self.read_u8()? {
            0 => None,
            1 => Some(ClassConstructor::Base),
            2 => Some(ClassConstructor::Derived),
            other => {
                return Err(AstWireError::InvalidTag {
                    kind: "class constructor",
                    tag: other,
                });
            }
        };
        let implicit = self.read_bool()?;
        let strict = self.read_bool()?;
        let source = self.decode_function_source()?;
        let name = if self.read_bool()? {
            Some(self.read_str()?)
        } else {
            None
        };
        let len = self.read_count()?;
        let mut params = Vec::with_capacity(self.reserve_hint(len));
        for _ in 0..len {
            params.push(self.decode_param(depth + 1)?);
        }
        let body = self.decode_stmts_list(depth + 1)?;
        let is_arrow = self.read_bool()?;
        let is_method = self.read_bool()?;
        let is_async = self.read_bool()?;
        let is_generator = self.read_bool()?;
        let has_declarations = self.read_bool()?;
        let simple_params = self.read_bool()?;
        let fast_num = if self.read_bool()? {
            Some(self.decode_num_code(depth + 1)?)
        } else {
            None
        };
        Ok(FunctionAst {
            constructor,
            implicit,
            strict,
            source,
            name,
            params,
            body,
            is_arrow,
            is_method,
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

    fn decode_param(&mut self, depth: usize) -> Result<ParamSpec, AstWireError> {
        let pattern = self.decode_pattern(depth)?;
        let default = if self.read_bool()? {
            Some(Box::new(self.decode_expr(depth + 1)?))
        } else {
            None
        };
        let is_rest = self.read_bool()?;
        Ok(ParamSpec {
            pattern,
            default,
            is_rest,
        })
    }

    fn decode_num_code(&mut self, depth: usize) -> Result<crate::fastnum::NumCode, AstWireError> {
        self.check_depth(depth)?;
        let ops_len = self.read_count_min(2)?;
        let mut ops = Vec::with_capacity(self.reserve_hint(ops_len));
        for _ in 0..ops_len {
            let tag = self.read_u8()?;
            let op = match tag {
                NUM_OP_CONST => crate::fastnum::NumOp::Const(self.read_f64()?),
                NUM_OP_PARAM => crate::fastnum::NumOp::Param(self.read_u16_le()?),
                NUM_OP_BIN => crate::fastnum::NumOp::Bin(bin_from_tag(self.read_u8()?)?),
                NUM_OP_UNARY => crate::fastnum::NumOp::Unary(unary_from_tag(self.read_u8()?)?),
                NUM_OP_CALL => crate::fastnum::NumOp::Call(self.read_u16_le()?),
                other => {
                    return Err(AstWireError::InvalidTag {
                        kind: "numeric op",
                        tag: other,
                    });
                }
            };
            ops.push(op);
        }
        let arity = self.read_var_u32()? as usize;
        let callees_len = self.read_count_min(3)?;
        let mut callees = Vec::with_capacity(self.reserve_hint(callees_len));
        for _ in 0..callees_len {
            callees.push(self.decode_num_code(depth + 1)?);
        }
        Ok(crate::fastnum::NumCode {
            ops,
            arity,
            callees,
        })
    }

    fn decode_function_source(&mut self) -> Result<Option<FunctionSource>, AstWireError> {
        if !self.read_bool()? {
            return Ok(None);
        }
        let origin_id = self.read_var_u32()?;
        let origin = self.origin(origin_id)?;
        let needs_arguments = self.read_bool()?;
        let needs_target = self.read_bool()?;
        let may_eval = self.read_bool()?;
        let params_start = self.read_u32_le()?;
        let start = self.read_u32_le()?;
        let end = self.read_u32_le()?;
        // `FunctionSource::as_str()` slices `origin.text[start..end]` and the
        // VM tokenizes `start..params_start`; reject spans that would panic or
        // point outside the origin text. The parser always produces
        // `start <= params_start <= end`, both at UTF-8 boundaries.
        let text = &*origin.text;
        if start > params_start || params_start > end || end as usize > text.len() {
            return Err(AstWireError::InvalidSpan);
        }
        if !text.is_char_boundary(start as usize)
            || !text.is_char_boundary(params_start as usize)
            || !text.is_char_boundary(end as usize)
        {
            return Err(AstWireError::InvalidSpan);
        }
        Ok(Some(FunctionSource {
            origin,
            needs_arguments,
            needs_target,
            may_eval,
            params_start,
            start,
            end,
        }))
    }

    fn decode_template_parts(&mut self) -> Result<TemplateParts, AstWireError> {
        let cooked_len = self.read_count()?;
        let mut cooked = Vec::with_capacity(self.reserve_hint(cooked_len));
        for _ in 0..cooked_len {
            let part = if self.read_bool()? {
                Some(self.decode_js_string()?)
            } else {
                None
            };
            cooked.push(part);
        }
        let raw_len = self.read_count()?;
        let mut raw = Vec::with_capacity(self.reserve_hint(raw_len));
        for _ in 0..raw_len {
            raw.push(self.read_str()?);
        }
        Ok(TemplateParts { cooked, raw })
    }

    fn decode_js_string(&mut self) -> Result<JsString, AstWireError> {
        match self.read_u8()? {
            0 => Ok(JsString::from(self.read_str()?)),
            1 => {
                let text = self.read_str()?;
                let unit_count = self.read_count_min(2)?;
                let mut units = Vec::with_capacity(self.reserve_hint(unit_count));
                for _ in 0..unit_count {
                    units.push(self.read_u16_le()?);
                }
                Ok(JsString::from_wire_wide(text, units))
            }
            other => Err(AstWireError::InvalidTag {
                kind: "string storage",
                tag: other,
            }),
        }
    }

    fn decode_bigint(&mut self) -> Result<BigInt, AstWireError> {
        let negative = self.read_bool()?;
        let limb_count = self.read_count_min(4)?;
        let mut limbs = Vec::with_capacity(self.reserve_hint(limb_count));
        for _ in 0..limb_count {
            limbs.push(self.read_u32_le()?);
        }
        BigInt::from_wire_limbs(negative, limbs).map_err(|_| AstWireError::InvalidBigInt)
    }

    fn decode_regex(&mut self) -> Result<Arc<crate::regexp::Pattern>, AstWireError> {
        let source = self.read_str()?;
        let flags = self.read_str()?;
        crate::regexp::Pattern::new(source, flags).map_err(|_| AstWireError::InvalidRegex)
    }

    fn decode_expr(&mut self, depth: usize) -> Result<JsExpr, AstWireError> {
        self.node()?;
        self.check_depth(depth)?;
        let tag = self.read_u8()?;
        match tag {
            EXPR_UNDEFINED => Ok(JsExpr::Undefined),
            EXPR_NULL => Ok(JsExpr::Null),
            EXPR_BOOL => Ok(JsExpr::Bool(self.read_bool()?)),
            EXPR_NUMBER => Ok(JsExpr::Number(self.read_f64()?)),
            EXPR_BIGINT => Ok(JsExpr::BigInt(self.decode_bigint()?)),
            EXPR_STR => Ok(JsExpr::Str(self.decode_js_string()?)),
            EXPR_REGEX => Ok(JsExpr::Regex(self.decode_regex()?)),
            EXPR_THIS => Ok(JsExpr::This),
            EXPR_NEW_TARGET => Ok(JsExpr::NewTarget),
            EXPR_SUPER => Ok(JsExpr::Super),
            EXPR_PRIVATE_IN => {
                let name = self.read_str()?;
                let expr = self.decode_expr(depth + 1)?;
                Ok(JsExpr::PrivateIn(Box::new((name, expr))))
            }
            EXPR_IDENT => {
                let name = self.read_str()?;
                let pos = self.read_u32_le()?;
                Ok(JsExpr::Ident(IdentExpr::new(name, pos)))
            }
            EXPR_TEMPLATE => {
                let part_len = self.read_count()?;
                let mut parts = Vec::with_capacity(self.reserve_hint(part_len));
                for _ in 0..part_len {
                    parts.push(self.decode_js_string()?);
                }
                let expr_len = self.read_count()?;
                let mut exprs = Vec::with_capacity(self.reserve_hint(expr_len));
                for _ in 0..expr_len {
                    exprs.push(self.decode_expr(depth + 1)?);
                }
                Ok(JsExpr::Template(Box::new(TemplateExpr {
                    parts: parts.into_boxed_slice(),
                    exprs: exprs.into_boxed_slice(),
                })))
            }
            EXPR_TAGGED_TEMPLATE => {
                let tag_expr = self.decode_expr(depth + 1)?;
                let parts = Arc::new(self.decode_template_parts()?);
                let pos = self.read_u32_le()?;
                let expr_len = self.read_count()?;
                let mut exprs = Vec::with_capacity(self.reserve_hint(expr_len));
                for _ in 0..expr_len {
                    exprs.push(self.decode_expr(depth + 1)?);
                }
                Ok(JsExpr::TaggedTemplate(Box::new(TaggedTemplateExpr {
                    tag: tag_expr,
                    parts,
                    exprs: exprs.into_boxed_slice(),
                    pos,
                })))
            }
            EXPR_ARRAY => {
                let len = self.read_count()?;
                let mut elements = Vec::with_capacity(self.reserve_hint(len));
                for _ in 0..len {
                    elements.push(self.decode_array_elem(depth + 1)?);
                }
                Ok(JsExpr::Array(elements))
            }
            EXPR_OBJECT => {
                let len = self.read_count()?;
                let mut props = Vec::with_capacity(self.reserve_hint(len));
                for _ in 0..len {
                    props.push(self.decode_prop_def(depth + 1)?);
                }
                Ok(JsExpr::Object(props))
            }
            EXPR_FUNCTION => Ok(JsExpr::Function(Arc::new(self.decode_function(depth + 1)?))),
            EXPR_CLASS => Ok(JsExpr::Class(Box::new(self.decode_class(depth + 1)?))),
            EXPR_MEMBER => {
                let object = self.decode_expr(depth + 1)?;
                let prop = self.read_str()?;
                let optional = self.read_bool()?;
                let pos = self.read_u32_le()?;
                Ok(JsExpr::Member(Box::new(MemberExpr {
                    object,
                    prop,
                    optional,
                    pos,
                    ic: MemberIc::new(),
                })))
            }
            EXPR_INDEX => {
                let object = self.decode_expr(depth + 1)?;
                let index = self.decode_expr(depth + 1)?;
                let optional = self.read_bool()?;
                let pos = self.read_u32_le()?;
                Ok(JsExpr::Index {
                    object: Box::new(object),
                    index: Box::new(index),
                    optional,
                    pos,
                })
            }
            EXPR_CALL => {
                let callee = self.decode_expr(depth + 1)?;
                let args = self.decode_array_elems(depth + 1)?;
                let optional = self.read_bool()?;
                let pos = self.read_u32_le()?;
                Ok(JsExpr::Call(Box::new(CallExpr {
                    callee,
                    args,
                    optional,
                    pos,
                })))
            }
            EXPR_NEW => {
                let callee = self.decode_expr(depth + 1)?;
                let args = self.decode_array_elems(depth + 1)?;
                let pos = self.read_u32_le()?;
                Ok(JsExpr::New(Box::new(NewExpr { callee, args, pos })))
            }
            EXPR_UNARY => {
                let op = unary_from_tag(self.read_u8()?)?;
                let inner = self.decode_expr(depth + 1)?;
                Ok(JsExpr::Unary(op, Box::new(inner)))
            }
            EXPR_DELETE => Ok(JsExpr::Delete(Box::new(self.decode_expr(depth + 1)?))),
            EXPR_OPTIONAL_CHAIN => {
                Ok(JsExpr::OptionalChain(Box::new(self.decode_expr(depth + 1)?)))
            }
            EXPR_AWAIT => Ok(JsExpr::Await(Box::new(self.decode_expr(depth + 1)?))),
            EXPR_YIELD => {
                let delegate = self.read_bool()?;
                let inner = self.decode_expr(depth + 1)?;
                Ok(JsExpr::Yield(Box::new(inner), delegate))
            }
            EXPR_UPDATE => {
                let target = self.decode_expr(depth + 1)?;
                let delta = self.read_f64()?;
                let prefix = self.read_bool()?;
                Ok(JsExpr::Update {
                    target: Box::new(target),
                    delta,
                    prefix,
                })
            }
            EXPR_BINARY => {
                let op = bin_from_tag(self.read_u8()?)?;
                let left = self.decode_expr(depth + 1)?;
                let right = self.decode_expr(depth + 1)?;
                Ok(JsExpr::Binary(op, Box::new(left), Box::new(right)))
            }
            EXPR_TERNARY => {
                let cond = self.decode_expr(depth + 1)?;
                let then_expr = self.decode_expr(depth + 1)?;
                let else_expr = self.decode_expr(depth + 1)?;
                Ok(JsExpr::Ternary(
                    Box::new(cond),
                    Box::new(then_expr),
                    Box::new(else_expr),
                ))
            }
            EXPR_ASSIGN => {
                let op = assign_from_tag(self.read_u8()?)?;
                let infer_name = self.read_bool()?;
                let pos = self.read_u32_le()?;
                let target = self.decode_expr(depth + 1)?;
                let value = self.decode_expr(depth + 1)?;
                Ok(JsExpr::Assign {
                    op,
                    infer_name,
                    pos,
                    target: Box::new(target),
                    value: Box::new(value),
                })
            }
            EXPR_DESTRUCTURE_ASSIGN => {
                let pattern = self.decode_pattern(depth + 1)?;
                let value = self.decode_expr(depth + 1)?;
                Ok(JsExpr::DestructureAssign {
                    pattern: Box::new(pattern),
                    value: Box::new(value),
                })
            }
            EXPR_SEQUENCE => {
                let len = self.read_count()?;
                let mut list = Vec::with_capacity(self.reserve_hint(len));
                for _ in 0..len {
                    list.push(self.decode_expr(depth + 1)?);
                }
                Ok(JsExpr::Sequence(list))
            }
            other => Err(AstWireError::InvalidTag {
                kind: "expression",
                tag: other,
            }),
        }
    }
}
