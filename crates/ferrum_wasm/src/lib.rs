//! Scratch-built WebAssembly 1.0 + extensions binary decoder, validator, and VM.

pub mod decoder;
pub mod shared;
pub mod types;
pub mod vm;
mod validate;

pub use decoder::{decode_module, validate_wasm};
pub use shared::{MAX_PENDING_WAITERS, MAX_SHARED_BYTES, SharedBlock, WaitList, Waiter};
pub use types::{
    AtomicRmwOp, MAX_TABLE_SLOTS, MAX_MEMORY_PAGES, ExportEntry, ExportKind, FuncType, GlobalType,
    ImportEntry, ImportKind, Limits, TableType, ValType, WasmGlobal, WasmMemory, WasmModule,
    WasmTable, WasmVal, WASM_PAGE_SIZE,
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
}
