//! Binary fixtures for the supported core instructions. The optional
//! comparison runs validation only, never executes any code in Node.
use ferrum_wasm::{WasmImports, WasmInstance, WasmVal, decode_module, validate_wasm};
use std::rc::Rc;

const HEADER: &[u8] = b"\0asm\x01\0\0\0";
const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const F32: u8 = 0x7d;
const F64: u8 = 0x7c;

fn section(m: &mut Vec<u8>, tag: u8, data: &[u8]) {
    assert!(data.len() < 128);
    m.extend([tag, data.len() as u8]);
    m.extend(data);
}

fn function(params: &[u8], returns: &[u8], mid: &[u8], code: &[u8]) -> Vec<u8> {
    let mut m = HEADER.to_vec();
    let mut sig = vec![1, 96, params.len() as u8];
    sig.extend(params);
    sig.push(returns.len() as u8);
    sig.extend(returns);
    section(&mut m, 1, &sig);
    section(&mut m, 3, &[1, 0]);
    m.extend(mid);
    let mut b = vec![1, code.len() as u8 + 2, 0];
    b.extend(code);
    b.push(11);
    section(&mut m, 10, &b);
    m
}
fn instance(bytes: &[u8]) -> WasmInstance {
    WasmInstance::instantiate(Rc::new(decode_module(bytes).unwrap()), WasmImports::new()).unwrap()
}

#[test]
fn sections_immediates_and_expressions_are_checked_before_linking() {
    for bad in [
        &[1, 1, 0, 1, 1, 0][..],
        &[3, 1, 0, 1, 1, 0],
        &[1, 2, 0, 0],
        &[0, 0],
        &[0, 2, 1, 255],
        &[12, 1, 1],
        &[12, 1, 0, 10, 1, 0, 11, 3, 1, 1, 0],
        &[8, 1, 0],
        &[7, 4, 1, 0, 0, 1],
        &[5, 4, 1, 1, 5, 1],
        &[5, 3, 1, 2, 0],
        &[5, 4, 1, 0, 0x80, 0x80],
        &[4, 4, 1, I32, 0, 1],
        &[6, 6, 1, I32, 2, 65, 0, 11],
        &[6, 6, 1, I32, 0, 66, 0, 11],
        &[9, 8, 1, 1, 0, 255, 255, 255, 255, 15],
        &[1, 5, 128, 128, 128, 128, 16],
    ] {
        assert!(!validate_wasm(&[HEADER, bad].concat()), "accepted {bad:?}");
    }
    let custom = [HEADER, &[0, 3, 1, b'a', 42, 1, 1, 0, 0, 2, 1, b'a']].concat();
    let m = decode_module(&custom).unwrap();
    assert_eq!(
        m.custom_sections,
        vec![("a".into(), vec![42]), ("a".into(), vec![])]
    );
    for body in [
        &[][..],
        &[66, 0],
        &[65, 1, 65, 1],
        &[32, 1],
        &[35, 0],
        &[16, 1],
        &[106],
        &[65, 0, 40, 2, 0],
        &[65, 1, 4, I32, 65, 1, 11],
        &[65, 1, 4, I32, 65, 1, 5, 65, 2, 5, 65, 3, 11],
        &[65, 1, 2, 64, 26, 11],
        &[0, 12, 1],
        &[0, 66, 1],
        &[65, 1, 11, 1],
        &[65, 128, 128, 128, 128, 8],
        &[65, 255, 255, 255, 255, 119],
        &[0, 28, 0],
        &[0, 0xd0, I32, 26],
    ] {
        assert!(
            !validate_wasm(&function(&[], &[I32], &[], body)),
            "accepted {body:?}"
        );
    }
    for good in [
        &[0][..],
        &[0, 106],
        &[65, 1, 12, 0],
        &[65, 255, 255, 255, 255, 127],
        &[65, 128, 128, 128, 128, 120],
        &[65, 1, 4, I32, 65, 1, 5, 65, 2, 11],
        &[2, I32, 0, 11],
    ] {
        assert!(
            validate_wasm(&function(&[], &[I32], &[], good)),
            "rejected {good:?}"
        );
    }
    let mem = &[5, 3, 1, 0, 1];
    for (align, expect) in [(1, true), (2, true), (3, false)] {
        assert_eq!(
            validate_wasm(&function(&[], &[I32], mem, &[65, 0, 40, align, 0])),
            expect
        );
    }
}

#[test]
fn recursive_calls_are_bounded_and_do_not_use_native_recursion() {
    let m = instance(&function(
        &[I32],
        &[I32],
        &[],
        &[32, 0, 4, I32, 32, 0, 65, 1, 107, 16, 0, 5, 65, 42, 11],
    ));
    let call = |depth| m.call_func_by_index(0, &[WasmVal::I32(depth)], 100_000);
    assert_eq!(call(3500).unwrap(), [WasmVal::I32(42)]);
    assert!(call(8000).unwrap_err().contains("call stack"));
    assert_eq!(call(2).unwrap(), [WasmVal::I32(42)]);
    assert!(m.call_func_by_index(0, &[WasmVal::F32(0.)], 64).is_err());
}

#[test]
fn trunc_and_saturating_trunc_have_distinct_boundary_behavior() {
    for (op, sat, ty, signed) in [
        (0xaa, 2, I32, true),
        (0xab, 3, I32, false),
        (0xb0, 6, I64, true),
        (0xb1, 7, I64, false),
    ] {
        let plain = instance(&function(&[F64], &[ty], &[], &[32, 0, op]));
        let clamp = instance(&function(&[F64], &[ty], &[], &[32, 0, 252, sat]));
        let call = |m: &WasmInstance, v| m.call_func_by_index(0, &[WasmVal::F64(v)], 100);
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 2.0_f64.powi(80)] {
            assert!(call(&plain, invalid).is_err());
            assert!(call(&clamp, invalid).is_ok());
        }
        assert!(call(&plain, -0.9).is_ok());
        assert_eq!(call(&plain, -1.).is_ok(), signed);
    }
}

#[test]
fn passive_table_segment_is_copied_and_dropped() {
    // funcref table min=3, passive segment [function 0].
    let mid = &[4, 4, 1, 112, 0, 3, 9, 5, 1, 1, 0, 1, 0];
    let body = &[
        65, 0, 65, 0, 65, 1, 252, 12, 0, 0, 252, 13, 0, 65, 1, 65, 0, 65, 1, 252, 14, 0, 0, 65, 1,
        37, 0, 209,
    ];
    let m = instance(&function(&[], &[I32], mid, body));
    assert_eq!(
        m.call_func_by_index(0, &[], 100).unwrap(),
        [WasmVal::I32(0)]
    );
    assert!(m.call_func_by_index(0, &[], 100).is_err());
}

#[test]
#[ignore = "Optional cross-check against a locally installed Node/V8, no JS dependencies"]
fn compare_numeric_and_control_validation_to_v8() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut cases = Vec::new();
    let types = [I32, I64, F32, F64];
    for opcode in 0x45..=0xc4 {
        for result in types {
            for lhs in types {
                cases.push(function(&[lhs], &[result], &[], &[32, 0, opcode]));
                for rhs in types {
                    cases.push(function(
                        &[lhs, rhs],
                        &[result],
                        &[],
                        &[32, 0, 32, 1, opcode],
                    ));
                }
            }
        }
    }
    for ty in types {
        for expected in types {
            for body in [
                vec![0, 12, 0],
                vec![0, 12, 1],
                vec![0, 32, 0],
                vec![32, 0, 2, 0, 11],
                vec![32, 0, 3, 0, 11],
                vec![32, 0, 65, 1, 4, 0, 11],
                vec![2, expected, 32, 0, 12, 0, 11],
                vec![2, expected, 32, 0, 65, 0, 13, 0, 11],
                vec![32, 0, 32, 0, 65, 0, 28, 1, expected],
                vec![32, 0, 32, 0, 65, 1, 27],
                vec![32, 0, 65, 1, 14, 1, 0, 0],
                vec![65, 0, 4, expected, 32, 0, 5, 32, 0, 11],
            ] {
                cases.push(function(&[ty], &[expected], &[], &body));
            }
        }
    }
    let script = "const lines=require('fs').readFileSync(0,'utf8').trim().split('\\n');process.stdout.write(lines.map(line=>Number(WebAssembly.validate(Buffer.from(line,'hex')))).join(''))";
    let mut child = Command::new("node")
        .args(["-e", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut data = String::new();
    for bytes in &cases {
        use std::fmt::Write;
        for b in bytes {
            write!(data, "{b:02x}").unwrap();
        }
        data.push('\n');
    }
    child
        .stdin
        .take()
        .unwrap()
        .write_all(data.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout.len(), cases.len());
    let mut ok = 0;
    for (v8, bytes) in out.stdout.iter().zip(&cases) {
        let val = decode_module(bytes);
        if val.is_ok() != (*v8 == b'1') {
            panic!("V8 {} vs Ferrum {:?}, {bytes:?}", *v8 as char, val.err());
        }
        ok += usize::from(val.is_ok());
    }
    println!(
        "Agreed on {} modules ({} accepted, {} rejected)",
        cases.len(),
        ok,
        cases.len() - ok
    );
}
