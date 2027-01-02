//! Scratch-built WebAssembly 1.0 + extensions binary decoder, validator, and VM.

pub mod decoder;
pub mod shared;
mod simd;
pub mod types;
pub mod vm;
mod validate;

pub use decoder::{decode_module, validate_wasm};
pub use shared::{MAX_PENDING_WAITERS, MAX_SHARED_BYTES, SharedBlock, WaitList, Waiter};
pub use types::{
    AtomicRmwOp, CatchClause, CompositeType, ExportEntry, ExportKind, FieldType, FuncType,
    GcFieldVal, GcObject, GlobalType, HeapType, ImportEntry, ImportKind, LegacyCatch, Limits,
    MemArg,
    MAX_EXN_OBJECTS, MAX_GC_OBJECTS, MAX_MEMORY64_PAGES, MAX_MEMORY_PAGES, MAX_TABLE_SLOTS,
    SimdOp, StorageType, SubType, TableRefKind, TableType, ValType, WASM_PAGE_SIZE,
    WasmException, WasmExecError, WasmGlobal, WasmMemory, WasmModule, WasmTable, WasmTag, WasmVal,
    canonical_type_eq_across, func_type_eq_across, is_type_subtype_across,
};
pub use vm::{ExportValue, HostFunc, WasmImports, WasmInstance};

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn test_wasm_recursive_fibonacci_and_linear_memory_and_host_imports() {
        // Hand-assembled valid Wasm 1.0 binary:
        // - Import 0: `env.log_val(i32) -> ()`
        // - Memory 0: 1 page (exported as "memory")
        // - Func 1 (exported as "fib"): recursive `fib(n: i32) -> i32`
        // - Func 2 (exported as "write_sum"): writes `a + b` to `memory[0]` and calls `env.log_val(a + b)`
        let wasm_bytes: &[u8] = &[
            0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, // magic + version 1
            // Section 1: Type (3 types) => 1 + 4 + 5 + 6 = 16 (0x10)
            0x01, 0x10, 0x03,
            0x60, 0x01, 0x7F, 0x00,             // type 0: (i32) -> ()
            0x60, 0x01, 0x7F, 0x01, 0x7F,       // type 1: (i32) -> i32
            0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F, // type 2: (i32, i32) -> i32
            // Section 2: Import (1 import: env.log_val : type 0) => 15 (0x0F)
            0x02, 0x0F, 0x01,
            0x03, b'e', b'n', b'v',
            0x07, b'l', b'o', b'g', b'_', b'v', b'a', b'l',
            0x00, 0x00,
            // Section 3: Function (2 defined funcs: fib=type 1, write_sum=type 2)
            0x03, 0x03, 0x02, 0x01, 0x02,
            // Section 5: Memory (1 memory, min 1 page)
            0x05, 0x03, 0x01, 0x00, 0x01,
            // Section 7: Export (3 exports: "memory", "fib", "write_sum") => 1 + 9 + 6 + 12 = 28 (0x1C)
            0x07, 0x1C, 0x03,
            0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00,
            0x03, b'f', b'i', b'b', 0x00, 0x01,
            0x09, b'w', b'r', b'i', b't', b'e', b'_', b's', b'u', b'm', 0x00, 0x02,
            // Section 10: Code (2 bodies) => 1 + (1 + 28) + (1 + 22) = 53 (0x35)
            0x0A, 0x35, 0x02,
            // Body 0 (func 1 `fib`, 28 = 0x1C bytes):
            0x1C, 0x00,
            0x20, 0x00, // local.get 0
            0x41, 0x01, // i32.const 1
            0x4C,       // i32.le_s
            0x04, 0x7F, // if (result i32)
            0x20, 0x00, //   local.get 0
            0x05,       // else
            0x20, 0x00, 0x41, 0x01, 0x6B, 0x10, 0x01, // fib(n - 1)
            0x20, 0x00, 0x41, 0x02, 0x6B, 0x10, 0x01, // fib(n - 2)
            0x6A,       // i32.add
            0x0B,       // end if
            0x0B,       // end func
            // Body 1 (func 2 `write_sum(a, b)`, 22 = 0x16 bytes):
            0x16, 0x01, 0x01, 0x7F,
            0x20, 0x00, 0x20, 0x01, 0x6A, 0x22, 0x02, // local.tee 2 = a + b
            0x10, 0x00, // call env.log_val(sum)
            0x41, 0x00, 0x20, 0x02, 0x36, 0x02, 0x00, // i32.store offset=0
            0x20, 0x02, // return sum
            0x0B,
        ];

        let module = Rc::new(decode_module(wasm_bytes).expect("Should decode Wasm binary"));
        assert!(validate_wasm(wasm_bytes));

        let logged = Rc::new(std::cell::RefCell::new(Vec::new()));
        let logged_clone = Rc::clone(&logged);
        let mut imports = WasmImports::new();
        imports.add_func("env", "log_val", move |args, _| {
            logged_clone.borrow_mut().push(args[0].as_i32()?);
            Ok(Vec::new())
        });

        let instance =
            WasmInstance::instantiate(module, imports).expect("Should instantiate Wasm module");

        let fib10 = instance
            .call_export("fib", &[WasmVal::I32(10)], 100_000)
            .expect("fib(10) should succeed");
        assert_eq!(fib10, vec![WasmVal::I32(55)]);

        let sum = instance
            .call_export("write_sum", &[WasmVal::I32(130), WasmVal::I32(290)], 100_000)
            .expect("write_sum should succeed");
        assert_eq!(sum, vec![WasmVal::I32(420)]);
        assert_eq!(*logged.borrow(), vec![420]);

        let mem = instance.primary_memory().unwrap();
        let bytes=mem.data();
        let mem_buf = bytes.borrow();
        assert_eq!(
            i32::from_le_bytes([mem_buf[0], mem_buf[1], mem_buf[2], mem_buf[3]]),
            420
        );
    }

    fn leb_u32(mut v: u32, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn section(id: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        leb_u32(body.len() as u32, &mut out);
        out.extend_from_slice(body);
        out
    }

    fn fn_body(locals: &[(u32, u8)], code: &[u8]) -> Vec<u8> {
        let mut inner = Vec::new();
        leb_u32(locals.len() as u32, &mut inner);
        for &(n, ty) in locals {
            leb_u32(n, &mut inner);
            inner.push(ty);
        }
        inner.extend_from_slice(code);
        inner.push(0x0B); // end
        let mut out = Vec::new();
        leb_u32(inner.len() as u32, &mut out);
        out.extend_from_slice(&inner);
        out
    }

    fn wasm_mod(sections: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        for s in sections {
            out.extend_from_slice(s);
        }
        out
    }

    #[test]
    fn test_wasm_tail_calls_constant_stack() {
        let type_sec = section(1, &[0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F]);
        let func_sec = section(3, &[0x02, 0x00, 0x00]);
        let table_sec = section(4, &[0x01, 0x70, 0x00, 0x01]);
        let export_sec = section(
            7,
            &[
                0x02,
                0x08, b's', b'u', b'm', b'_', b't', b'a', b'i', b'l', 0x00, 0x00,
                0x07, b's', b'u', b'm', b'_', b'i', b'n', b'd', 0x00, 0x01,
            ],
        );
        let elem_sec = section(9, &[0x01, 0x00, 0x41, 0x00, 0x0B, 0x01, 0x01]);
        let mut code_payload = vec![0x02];
        code_payload.extend(fn_body(
            &[],
            &[
                0x20, 0x00, 0x45, // local.get 0; i32.eqz
                0x04, 0x7F,       // if (result i32)
                0x20, 0x01,       //   local.get 1
                0x05,             // else
                0x20, 0x00, 0x41, 0x01, 0x6B, // n - 1
                0x20, 0x01, 0x20, 0x00, 0x6A, // acc + n
                0x12, 0x00,       // return_call 0
                0x0B,
            ],
        ));
        code_payload.extend(fn_body(
            &[],
            &[
                0x20, 0x00, 0x45,
                0x04, 0x7F,
                0x20, 0x01,
                0x05,
                0x20, 0x00, 0x41, 0x01, 0x6B,
                0x20, 0x01, 0x20, 0x00, 0x6A,
                0x41, 0x00,       // table elem 0
                0x13, 0x00, 0x00, // return_call_indirect type=0 table=0
                0x0B,
            ],
        ));
        let wasm = wasm_mod(&[type_sec, func_sec, table_sec, export_sec, elem_sec, section(10, &code_payload)]);
        let module = Rc::new(decode_module(&wasm).expect("tail-call module should decode"));
        let inst = WasmInstance::instantiate(module, WasmImports::new()).expect("instantiate");
        assert_eq!(
            inst.call_export("sum_tail", &[WasmVal::I32(10_000), WasmVal::I32(0)], 1_000_000)
                .unwrap(),
            vec![WasmVal::I32(50_005_000)]
        );
        assert_eq!(
            inst.call_export("sum_ind", &[WasmVal::I32(6_000), WasmVal::I32(0)], 1_000_000)
                .unwrap(),
            vec![WasmVal::I32(18_003_000)]
        );
    }

    #[test]
    fn test_wasm_multi_memory_and_cross_copy() {
        let type_sec = section(
            1,
            &[
                0x02,
                0x60, 0x01, 0x7F, 0x00, // (i32) -> ()
                0x60, 0x00, 0x01, 0x7F, // () -> i32
            ],
        );
        let func_sec = section(3, &[0x03, 0x00, 0x01, 0x01]);
        let mem_sec = section(5, &[0x02, 0x00, 0x01, 0x00, 0x01]);
        let export_sec = section(
            7,
            &[
                0x03,
                0x02, b'c', b'p', 0x00, 0x00,
                0x02, b'r', b'1', 0x00, 0x01,
                0x02, b's', b'1', 0x00, 0x02,
            ],
        );
        let mut code_payload = vec![0x03];
        code_payload.extend(fn_body(
            &[],
            &[
                0x41, 0x00, 0x20, 0x00, 0x36, 0x02, 0x00, // m0[0] = val
                0x41, 0x08, 0x41, 0x00, 0x41, 0x04,       // dst=8, src=0, n=4
                0xFC, 0x0A, 0x01, 0x00,                   // memory.copy dst=1 src=0
            ],
        ));
        code_payload.extend(fn_body(
            &[],
            &[
                0x41, 0x08,
                0x28, 0x42, 0x01, 0x00, // i32.load mem=1 align=2 offset=0
            ],
        ));
        code_payload.extend(fn_body(&[], &[0x3F, 0x01])); // memory.size 1
        let wasm = wasm_mod(&[type_sec, func_sec, mem_sec, export_sec, section(10, &code_payload)]);
        let module = Rc::new(decode_module(&wasm).expect("multi-memory decode"));
        let inst = WasmInstance::instantiate(module, WasmImports::new()).expect("instantiate");
        inst.call_export("cp", &[WasmVal::I32(0x1234_5678)], 100_000)
            .unwrap();
        assert_eq!(
            inst.call_export("r1", &[], 100_000).unwrap(),
            vec![WasmVal::I32(0x1234_5678)]
        );
        assert_eq!(
            inst.call_export("s1", &[], 100_000).unwrap(),
            vec![WasmVal::I32(1)]
        );
        let mut buf = [0u8; 4];
        inst.memories[0].read_bytes(8, &mut buf).unwrap();
        assert_eq!(buf, [0; 4]);
    }

    #[test]
    fn test_wasm_memory64_basic() {
        let type_sec = section(
            1,
            &[
                0x03,
                0x60, 0x00, 0x01, 0x7E,       // () -> i64
                0x60, 0x02, 0x7E, 0x7E, 0x01, 0x7E, // (i64, i64) -> i64
                0x60, 0x01, 0x7E, 0x01, 0x7E, // (i64) -> i64
            ],
        );
        let func_sec = section(3, &[0x03, 0x00, 0x01, 0x02]);
        let mem_sec = section(5, &[0x01, 0x05, 0x01, 0x04]); // flags=mem64|max, min=1, max=4
        let export_sec = section(
            7,
            &[
                0x03,
                0x04, b's', b'i', b'z', b'e', 0x00, 0x00,
                0x02, b'r', b'w', 0x00, 0x01,
                0x04, b'g', b'r', b'o', b'w', 0x00, 0x02,
            ],
        );
        let mut code_payload = vec![0x03];
        code_payload.extend(fn_body(&[], &[0x3F, 0x00]));
        code_payload.extend(fn_body(
            &[],
            &[
                0x20, 0x00, 0x20, 0x01, 0x37, 0x03, 0x00, // i64.store
                0x20, 0x00, 0x29, 0x03, 0x00,             // i64.load
            ],
        ));
        code_payload.extend(fn_body(&[], &[0x20, 0x00, 0x40, 0x00]));
        let wasm = wasm_mod(&[type_sec, func_sec, mem_sec, export_sec, section(10, &code_payload)]);
        let module = Rc::new(decode_module(&wasm).expect("memory64 decode"));
        let inst = WasmInstance::instantiate(module, WasmImports::new()).expect("instantiate");
        assert_eq!(inst.call_export("size", &[], 100_000).unwrap(), vec![WasmVal::I64(1)]);
        assert_eq!(
            inst.call_export("rw", &[WasmVal::I64(16), WasmVal::I64(0x0102_0304_0506_0708)], 100_000)
                .unwrap(),
            vec![WasmVal::I64(0x0102_0304_0506_0708)]
        );
        assert_eq!(
            inst.call_export("grow", &[WasmVal::I64(1)], 100_000).unwrap(),
            vec![WasmVal::I64(1)]
        );
        assert_eq!(
            inst.call_export("rw", &[WasmVal::I64(70_000), WasmVal::I64(99)], 100_000).unwrap(),
            vec![WasmVal::I64(99)]
        );
        assert!(inst.call_export("rw", &[WasmVal::I64(-1), WasmVal::I64(1)], 100_000).is_err());
    }

    #[test]
    fn test_wasm_exception_handling_try_table_and_legacy() {
        let type_sec = section(
            1,
            &[
                0x02,
                0x60, 0x01, 0x7F, 0x00,       // type 0: (i32) -> ()
                0x60, 0x01, 0x7F, 0x01, 0x7F, // type 1: (i32) -> i32
            ],
        );
        let func_sec = section(3, &[0x03, 0x01, 0x01, 0x01]);
        let tag_sec = section(13, &[0x01, 0x00, 0x00]); // 1 tag, attr 0, type 0
        let export_sec = section(
            7,
            &[
                0x03,
                0x06, b'm', b'o', b'd', b'e', b'r', b'n', 0x00, 0x00,
                0x06, b'l', b'e', b'g', b'a', b'c', b'y', 0x00, 0x01,
                0x05, b'r', b'e', b't', b'h', b'r', 0x00, 0x02,
            ],
        );
        let mut code_payload = vec![0x03];
        code_payload.extend(fn_body(
            &[],
            &[
                0x02, 0x7F,             // block (result i32)
                0x1F, 0x7F,             // try_table (result i32)
                0x01, 0x00, 0x00, 0x00, // 1 clause: catch tag=0 label=0
                0x20, 0x00, 0x41, 0x00, 0x48, // local.get 0 < 0
                0x04, 0x40,
                0x20, 0x00, 0x08, 0x00, // throw 0
                0x0B,
                0x20, 0x00, 0x41, 0x0A, 0x6A, // x + 10
                0x0B,
                0x0B,
            ],
        ));
        code_payload.extend(fn_body(
            &[],
            &[
                0x06, 0x7F, // try (result i32)
                0x20, 0x00, 0x41, 0x00, 0x48,
                0x04, 0x40,
                0x20, 0x00, 0x08, 0x00,
                0x0B,
                0x20, 0x00,
                0x07, 0x00, // catch 0
                0x41, 0x2A, 0x6A, // payload + 42
                0x0B,
            ],
        ));
        code_payload.extend(fn_body(
            &[],
            &[
                0x02, 0x69,             // block (result exnref)
                0x1F, 0x7F,             // try_table (result i32)
                0x01, 0x03, 0x00,       // 1 clause: catch_all_ref label=0
                0x20, 0x00, 0x08, 0x00, // throw 0
                0x0B,
                0x00,                   // unreachable
                0x0B,
                0x0A,                   // throw_ref
            ],
        ));
        let wasm = wasm_mod(&[type_sec, func_sec, tag_sec, export_sec, section(10, &code_payload)]);
        let module = Rc::new(decode_module(&wasm).expect("EH module decode"));
        let inst = WasmInstance::instantiate(module, WasmImports::new()).expect("instantiate");
        assert_eq!(inst.call_export("modern", &[WasmVal::I32(-7)], 100_000).unwrap(), vec![WasmVal::I32(-7)]);
        assert_eq!(inst.call_export("modern", &[WasmVal::I32(5)], 100_000).unwrap(), vec![WasmVal::I32(15)]);
        assert_eq!(inst.call_export("legacy", &[WasmVal::I32(-7)], 100_000).unwrap(), vec![WasmVal::I32(35)]);
        assert_eq!(inst.call_export("legacy", &[WasmVal::I32(5)], 100_000).unwrap(), vec![WasmVal::I32(5)]);
        let Err(WasmExecError::Exception(exn)) =
            inst.call_with_eh(2, &[WasmVal::I32(77)], 100_000, true, || false, |_, _, _, _| unreachable!())
        else {
            panic!("expected rethrown exception");
        };
        assert_eq!(exn.payload, vec![WasmVal::I32(77)]);
    }

    #[test]
    fn test_wasm_simd_v128_ops() {
        let type_sec = section(
            1,
            &[
                0x02,
                0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F, // (i32, i32) -> i32
                0x60, 0x00, 0x01, 0x7D,             // () -> f32
            ],
        );
        let func_sec = section(3, &[0x02, 0x00, 0x01]);
        let export_sec = section(
            7,
            &[
                0x02,
                0x03, b'a', b'd', b'd', 0x00, 0x00,
                0x03, b'f', b'm', b'u', 0x00, 0x01,
            ],
        );
        let mut add_code = vec![0x20, 0x00, 0xFD, 0x11, 0x20, 0x01, 0xFD, 0x11, 0xFD];
        leb_u32(174, &mut add_code); // i32x4.add
        add_code.extend_from_slice(&[0xFD, 0x1B, 0x02]); // i32x4.extract_lane 2

        let mut fmu_code = vec![0xFD, 0x0C];
        for f in [1.0f32, 2.0, 3.0, 4.0] {
            fmu_code.extend_from_slice(&f.to_le_bytes());
        }
        fmu_code.push(0x43);
        fmu_code.extend_from_slice(&2.0f32.to_le_bytes());
        fmu_code.extend_from_slice(&[0xFD, 0x13, 0xFD]); // f32x4.splat
        leb_u32(230, &mut fmu_code); // f32x4.mul
        fmu_code.extend_from_slice(&[0xFD, 0x1F, 0x03]); // f32x4.extract_lane 3

        let mut code_payload = vec![0x02];
        code_payload.extend(fn_body(&[], &add_code));
        code_payload.extend(fn_body(&[], &fmu_code));
        let wasm = wasm_mod(&[type_sec, func_sec, export_sec, section(10, &code_payload)]);
        let module = Rc::new(decode_module(&wasm).expect("SIMD decode"));
        let inst = WasmInstance::instantiate(module, WasmImports::new()).expect("instantiate");
        assert_eq!(
            inst.call_export("add", &[WasmVal::I32(19), WasmVal::I32(23)], 100_000)
                .unwrap(),
            vec![WasmVal::I32(42)]
        );
        assert_eq!(
            inst.call_export("fmu", &[], 100_000).unwrap(),
            vec![WasmVal::F32(8.0)]
        );
    }

    #[test]
    fn test_wasm_gc_struct_array_i31_cast_and_call_ref() {
        let type_sec = section(
            1,
            &[
                0x04,
                0x5F, 0x02, 0x7F, 0x01, 0x78, 0x00, // type 0: struct { mut i32, i8 }
                0x5E, 0x7F, 0x01,                   // type 1: array (mut i32)
                0x60, 0x01, 0x7F, 0x01, 0x7F,       // type 2: (i32) -> i32
                0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F, // type 3: (i32, i32) -> i32
            ],
        );
        let func_sec = section(3, &[0x02, 0x02, 0x03]);
        let export_sec = section(7, &[0x01, 0x04, b'd', b'e', b'm', b'o', 0x00, 0x01]);
        let elem_sec = section(9, &[0x01, 0x03, 0x00, 0x01, 0x00]); // declarative elem [func 0]
        let mut code_payload = vec![0x02];
        code_payload.extend(fn_body(&[], &[0x20, 0x00, 0x41, 0x02, 0x6C])); // double(x)
        let mut inner = vec![
            0x02,             // 2 local groups
            0x01, 0x63, 0x00, // local 2: (ref null 0)
            0x01, 0x63, 0x01, // local 3: (ref null 1)
        ];
        inner.extend_from_slice(&[
            // s = struct.new 0 (a, b)
            0x20, 0x00, 0x20, 0x01, 0xFB, 0x00, 0x00, 0x21, 0x02,
            // s.0 = s.0 + 10
            0x20, 0x02, 0x20, 0x02, 0xFB, 0x02, 0x00, 0x00, 0x41, 0x0A, 0x6A, 0xFB, 0x05, 0x00, 0x00,
            // arr = array.new_fixed 1 3 (10, 20, 30)
            0x41, 0x0A, 0x41, 0x14, 0x41, 0x1E, 0xFB, 0x08, 0x01, 0x03, 0x21, 0x03,
            // arr[1] = 50
            0x20, 0x03, 0x41, 0x01, 0x41, 0x32, 0xFB, 0x0E, 0x01,
            // s.0 + struct.get_s 0 1 + array.len(arr) + i31.get_s(ref.i31(-5))
            0x20, 0x02, 0xFB, 0x02, 0x00, 0x00,
            0x20, 0x02, 0xFB, 0x03, 0x00, 0x01, 0x6A,
            0x20, 0x03, 0xFB, 0x0F, 0x6A,
            0x41, 0x7B, 0xFB, 0x1C, 0xFB, 0x1D, 0x6A,
            // + ref.test (ref 0) s + ref.test (ref 1) s
            0x20, 0x02, 0xFB, 0x14, 0x00, 0x6A,
            0x20, 0x02, 0xFB, 0x14, 0x01, 0x6A,
            // + call_ref 2 (arr[1], ref.func 0)
            0x20, 0x03, 0x41, 0x01, 0xFB, 0x0B, 0x01, 0xD2, 0x00, 0x14, 0x02, 0x6A,
            0x0B,
        ]);
        leb_u32(inner.len() as u32, &mut code_payload);
        code_payload.extend_from_slice(&inner);
        let wasm = wasm_mod(&[type_sec, func_sec, export_sec, elem_sec, section(10, &code_payload)]);
        let module = Rc::new(decode_module(&wasm).expect("GC module decode"));
        let inst = WasmInstance::instantiate(module, WasmImports::new()).expect("instantiate");
        assert_eq!(
            inst.call_export("demo", &[WasmVal::I32(5), WasmVal::I32(-3)], 100_000)
                .unwrap(),
            vec![WasmVal::I32(111)]
        );
    }

    #[test]
    fn test_wasm_table_preserves_i31_and_rejects_cross_hierarchy_casts() {
        let type_sec = section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F]);
        let func_sec = section(3, &[0x01, 0x00]);
        let table_sec = section(4, &[0x01, 0x6D, 0x00, 0x01]); // eqref table, min 1
        let export_sec = section(7, &[0x01, 0x01, b'f', 0x00, 0x00]);
        let mut code_payload = vec![0x01];
        code_payload.extend(fn_body(
            &[],
            &[
                0x41, 0x00, 0x41, 0x07, 0xFB, 0x1C, 0x26, 0x00, // table.set 0 (0, ref.i31 7)
                0x41, 0x00, 0x25, 0x00, 0xFB, 0x16, 0x6C, 0xFB, 0x1E, // table.get 0 -> ref.cast i31 -> i31.get_u
            ],
        ));
        let wasm = wasm_mod(&[type_sec, func_sec.clone(), table_sec, export_sec.clone(), section(10, &code_payload)]);
        let module = Rc::new(decode_module(&wasm).expect("i31 eqref table decode"));
        let inst = WasmInstance::instantiate(module, WasmImports::new()).expect("instantiate");
        assert_eq!(
            inst.call_export("f", &[], 100_000).unwrap(),
            vec![WasmVal::I32(7)]
        );

        let bad_cast_type = section(1, &[0x01, 0x60, 0x01, 0x6F, 0x01, 0x70]); // (externref)->funcref
        let mut bad_code = vec![0x01];
        bad_code.extend(fn_body(&[], &[0x20, 0x00, 0xFB, 0x17, 0x70])); // ref.cast null func
        let bad_cast = wasm_mod(&[bad_cast_type, func_sec, section(10, &bad_code)]);
        assert!(decode_module(&bad_cast).is_err(), "externref -> func cast must fail validation");

        // Codex r2-1: equivalent structural struct types in distinct rec groups match.
        let eq_type = section(
            1,
            &[0x03, 0x5F, 0x00, 0x5F, 0x00, 0x60, 0x00, 0x01, 0x7F],
        );
        let eq_func = section(3, &[0x01, 0x02]);
        let mut eq_code = vec![0x01];
        eq_code.extend(fn_body(&[], &[0xFB, 0x00, 0x00, 0xFB, 0x14, 0x01]));
        let eq_mod = wasm_mod(&[eq_type, eq_func, export_sec.clone(), section(10, &eq_code)]);
        let eq_inst = WasmInstance::instantiate(
            Rc::new(decode_module(&eq_mod).expect("canon eq decode")),
            WasmImports::new(),
        )
        .expect("canon eq instantiate");
        assert_eq!(eq_inst.call_export("f", &[], 100_000).unwrap(), vec![WasmVal::I32(1)]);

        // Codex r2-5: passive element segment with ref.i31(7) initializes array.new_elem.
        let ae_type = section(1, &[0x02, 0x5E, 0x6D, 0x00, 0x60, 0x00, 0x01, 0x7F]);
        let ae_func = section(3, &[0x01, 0x01]);
        let ae_elem = section(9, &[0x01, 0x05, 0x6D, 0x01, 0x41, 0x07, 0xFB, 0x1C, 0x0B]);
        let mut ae_code = vec![0x01];
        ae_code.extend(fn_body(
            &[],
            &[
                0x41, 0x00, 0x41, 0x01, 0xFB, 0x0A, 0x00, 0x00, // array.new_elem 0 0
                0x41, 0x00, 0xFB, 0x0B, 0x00, // array.get 0
                0xFB, 0x16, 0x6C, 0xFB, 0x1E, // ref.cast i31; i31.get_u
            ],
        ));
        let ae_mod = wasm_mod(&[ae_type, ae_func, export_sec, ae_elem, section(10, &ae_code)]);
        let ae_inst = WasmInstance::instantiate(
            Rc::new(decode_module(&ae_mod).expect("array.new_elem decode")),
            WasmImports::new(),
        )
        .expect("array.new_elem instantiate");
        assert_eq!(ae_inst.call_export("f", &[], 100_000).unwrap(), vec![WasmVal::I32(7)]);
    }

    #[test]
    fn codex_r6_extern_convert_any_and_const_expr() {
        let u_mod: &[u8] = &[
            0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x11, 0x04, 0x5F, 0x01, 0x7F, 0x00, 0x60,
            0x00, 0x01, 0x6F, 0x60, 0x00, 0x01, 0x6E, 0x60, 0x00, 0x01, 0x7F, 0x03, 0x06, 0x05, 0x01, 0x01,
            0x03, 0x03, 0x03, 0x06, 0x28, 0x05, 0x63, 0x00, 0x00, 0x41, 0x2A, 0xFB, 0x00, 0x00, 0x0B, 0x6F,
            0x00, 0x23, 0x00, 0xFB, 0x1B, 0x0B, 0x6E, 0x00, 0x23, 0x01, 0xFB, 0x1A, 0x0B, 0x6F, 0x00, 0x41,
            0x07, 0xFB, 0x1C, 0xFB, 0x1B, 0x0B, 0x6E, 0x00, 0x23, 0x03, 0xFB, 0x1A, 0x0B, 0x07, 0x1A, 0x05,
            0x02, 0x65, 0x73, 0x00, 0x00, 0x02, 0x65, 0x69, 0x00, 0x01, 0x02, 0x65, 0x71, 0x00, 0x02, 0x02,
            0x67, 0x69, 0x00, 0x03, 0x02, 0x72, 0x74, 0x00, 0x04, 0x0A, 0x2D, 0x05, 0x04, 0x00, 0x23, 0x01,
            0x0B, 0x04, 0x00, 0x23, 0x03, 0x0B, 0x0A, 0x00, 0x23, 0x00, 0x23, 0x02, 0xFB, 0x17, 0x6D, 0xD3,
            0x0B, 0x09, 0x00, 0x23, 0x04, 0xFB, 0x16, 0x6C, 0xFB, 0x1D, 0x0B, 0x0C, 0x00, 0x41, 0x2A, 0xFB,
            0x00, 0x00, 0xFB, 0x1B, 0xFB, 0x14, 0x6F, 0x0B,
        ];
        let inst = WasmInstance::instantiate(
            Rc::new(decode_module(u_mod).expect("r6 extern.convert_any decode")),
            WasmImports::new(),
        )
        .expect("r6 extern.convert_any instantiate");
        let ext_struct = inst.call_export("es", &[], 100_000).unwrap()[0];
        let ext_i31 = inst.call_export("ei", &[], 100_000).unwrap()[0];
        assert!(inst.matches_heap_type(ext_struct, HeapType::Extern, false));
        assert!(!inst.matches_heap_type(ext_struct, HeapType::Any, false));
        assert!(!inst.matches_heap_type(ext_struct, HeapType::Struct, false));
        assert!(inst.matches_heap_type(ext_i31, HeapType::Extern, false));
        assert!(!inst.matches_heap_type(ext_i31, HeapType::Any, false));
        assert!(!inst.matches_heap_type(ext_i31, HeapType::I31, false));
        assert_eq!(inst.call_export("eq", &[], 100_000).unwrap(), vec![WasmVal::I32(1)]);
        assert_eq!(inst.call_export("gi", &[], 100_000).unwrap(), vec![WasmVal::I32(7)]);
        assert_eq!(inst.call_export("rt", &[], 100_000).unwrap(), vec![WasmVal::I32(1)]);
    }

    #[test]
    fn codex_r7_mutable_field_invariance_uses_canonical_types() {
        let mut_inv_ok: &[u8] = &[
            0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x21, 0x06, 0x5F, 0x00, 0x5F, 0x00, 0x50,
            0x00, 0x5F, 0x01, 0x63, 0x00, 0x01, 0x4F, 0x01, 0x02, 0x5F, 0x01, 0x63, 0x01, 0x01, 0x50, 0x00,
            0x5E, 0x63, 0x00, 0x01, 0x4F, 0x01, 0x04, 0x5E, 0x63, 0x01, 0x01,
        ];
        let mut_inv_bad_struct: &[u8] = &[
            0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x1B, 0x04, 0x50, 0x00, 0x5F, 0x00, 0x4F,
            0x01, 0x00, 0x5F, 0x01, 0x7F, 0x00, 0x50, 0x00, 0x5F, 0x01, 0x63, 0x00, 0x01, 0x4F, 0x01, 0x02,
            0x5F, 0x01, 0x63, 0x01, 0x01,
        ];
        let mut_inv_bad_array: &[u8] = &[
            0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x19, 0x04, 0x50, 0x00, 0x5F, 0x00, 0x4F,
            0x01, 0x00, 0x5F, 0x01, 0x7F, 0x00, 0x50, 0x00, 0x5E, 0x63, 0x00, 0x01, 0x4F, 0x01, 0x02, 0x5E,
            0x63, 0x01, 0x01,
        ];
        decode_module(mut_inv_ok).expect("canonically equal mutable struct/array fields must validate");
        assert!(
            decode_module(mut_inv_bad_struct).is_err(),
            "mutable struct field must reject strict subtype"
        );
        assert!(
            decode_module(mut_inv_bad_array).is_err(),
            "mutable array element must reject strict subtype"
        );
    }
}
