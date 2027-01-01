//! Binary decoding, section checks and control-flow jump resolution.
//! The separate validation pass checks operand and control stack types.

use crate::types::*;

// Bounds on decoded (expanded) data shared by all functions and segments.
// A small run-length encoded locals vector can otherwise allocate many MiB.
struct Budget {
    code: usize,
    locals: usize,
    slots: usize,
}

fn charge(left: &mut usize, n: usize) -> Result<(), String> {
    *left = left
        .checked_sub(n)
        .ok_or("WebAssembly expanded module size limit exceeded")?;
    Ok(())
}

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_checked_count(
        &mut self,
        min_bytes_per_elem: usize,
        hard_cap: usize,
    ) -> Result<usize, String> {
        let count = self.read_u32_leb()? as usize;
        let max_possible = self.remaining() / min_bytes_per_elem.max(1);
        if count > hard_cap || count > max_possible {
            return Err(format!(
                "WebAssembly vector length {count} exceeds remaining section bytes"
            ));
        }
        Ok(count)
    }

    pub(crate) fn read_byte(&mut self) -> Result<u8, String> {
        if self.pos >= self.bytes.len() {
            return Err(String::from("Unexpected EOF in WebAssembly binary"));
        }
        let b = self.bytes[self.pos];
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn read_slice(&mut self, len: usize) -> Result<&'a [u8], String> {
        if len > self.remaining() {
            return Err(String::from(
                "Unexpected EOF reading WebAssembly section slice",
            ));
        }
        let s = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(s)
    }

    fn read_u32_leb(&mut self) -> Result<u32, String> {
        let mut res = 0u32;
        let mut shift = 0u32;
        for _ in 0..5 {
            let b = self.read_byte()?;
            if shift == 28 && b > 0x0f {
                return Err("Invalid high bits in unsigned LEB128".into());
            }
            res |= ((b & 0x7F) as u32) << shift;
            if (b & 0x80) == 0 {
                return Ok(res);
            }
            shift += 7;
        }
        Err(String::from("Invalid u32 LEB128 in WebAssembly binary"))
    }

    fn read_u64_leb(&mut self) -> Result<u64, String> {
        let mut res = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let b = self.read_byte()?;
            if shift == 63 && b > 0x01 {
                return Err("Invalid high bits in unsigned 64-bit LEB128".into());
            }
            res |= ((b & 0x7F) as u64) << shift;
            if (b & 0x80) == 0 {
                return Ok(res);
            }
            shift += 7;
        }
        Err(String::from("Invalid u64 LEB128 in WebAssembly binary"))
    }

    // Padded LEB128 is valid within the requested width. Unused bits of
    // the final byte must still be a proper extension of its sign bit.
    fn signed(&mut self, bits: u32) -> Result<i64, String> {
        let mut value = 0u64;
        for shift in (0..bits).step_by(7) {
            let byte = self.read_byte()?;
            let payload = byte & 127;
            let left = bits - shift;
            if left < 7 {
                let sign = 1u8 << (left - 1);
                if (sign..(128 - sign)).contains(&payload) {
                    return Err("Invalid high bits in signed LEB128".into());
                }
            }
            value |= u64::from(payload) << shift;
            if byte & 128 == 0 {
                if shift + 7 < 64 && payload & 64 != 0 {
                    value |= u64::MAX << (shift + 7);
                }
                return Ok(value as i64);
            }
        }
        Err("Invalid signed LEB128 length".into())
    }

    fn read_i32_leb(&mut self) -> Result<i32, String> {
        Ok(self.signed(32)? as i32)
    }
    fn read_i64_leb(&mut self) -> Result<i64, String> {
        self.signed(64)
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        let s = self.read_slice(4)?;
        Ok(f32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_f64(&mut self) -> Result<f64, String> {
        let s = self.read_slice(8)?;
        Ok(f64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn read_name(&mut self) -> Result<String, String> {
        let len = self.read_u32_leb()? as usize;
        let s = self.read_slice(len)?;
        std::str::from_utf8(s)
            .map(str::to_owned)
            .map_err(|_| String::from("Invalid UTF-8 name in WebAssembly module"))
    }

    fn read_heap_type(&mut self) -> Result<HeapType, String> {
        let v = self.signed(33)?;
        match v {
            -16 => Ok(HeapType::Func),
            -17 => Ok(HeapType::Extern),
            -18 => Ok(HeapType::Any),
            -19 => Ok(HeapType::Eq),
            -20 => Ok(HeapType::I31),
            -21 => Ok(HeapType::Struct),
            -22 => Ok(HeapType::Array),
            -23 => Ok(HeapType::Exn),
            -15 => Ok(HeapType::None),
            -14 => Ok(HeapType::NoExtern),
            -13 => Ok(HeapType::NoFunc),
            -12 => Ok(HeapType::NoExn),
            x if x >= 0 && x <= u32::MAX as i64 => Ok(HeapType::TypeIdx(x as u32)),
            _ => Err(format!("Unsupported WebAssembly heap type {v}")),
        }
    }

    fn read_val_type(&mut self) -> Result<ValType, String> {
        let b = self.read_byte()?;
        match b {
            0x63 => Ok(ValType::canonical_ref(self.read_heap_type()?, true)),
            0x64 => Ok(ValType::canonical_ref(self.read_heap_type()?, false)),
            other => decode_val_type(other),
        }
    }

    fn read_storage_type(&mut self) -> Result<StorageType, String> {
        let peek = self
            .bytes
            .get(self.pos)
            .copied()
            .ok_or("Unexpected EOF reading storage type")?;
        match peek {
            0x78 => {
                self.pos += 1;
                Ok(StorageType::I8)
            }
            0x77 => {
                self.pos += 1;
                Ok(StorageType::I16)
            }
            _ => Ok(StorageType::Val(self.read_val_type()?)),
        }
    }

    fn read_field_type(&mut self) -> Result<FieldType, String> {
        let storage = self.read_storage_type()?;
        let mut_b = self.read_byte()?;
        if mut_b > 1 {
            return Err("Invalid field mutability flag".into());
        }
        Ok(FieldType {
            storage,
            mutable: mut_b != 0,
        })
    }

    fn read_composite_type(&mut self, tag: u8) -> Result<CompositeType, String> {
        match tag {
            0x60 => {
                let np = self.read_checked_count(1, 1024)?;
                let mut params = Vec::with_capacity(np);
                for _ in 0..np {
                    params.push(self.read_val_type()?);
                }
                let nr = self.read_checked_count(1, 1024)?;
                let mut results = Vec::with_capacity(nr);
                for _ in 0..nr {
                    results.push(self.read_val_type()?);
                }
                Ok(CompositeType::Func(FuncType { params, results }))
            }
            0x5F => {
                let nf = self.read_checked_count(2, 4096)?;
                let mut fields = Vec::with_capacity(nf);
                for _ in 0..nf {
                    fields.push(self.read_field_type()?);
                }
                Ok(CompositeType::Struct(fields))
            }
            0x5E => Ok(CompositeType::Array(self.read_field_type()?)),
            other => Err(format!("Invalid composite type tag 0x{other:02X}")),
        }
    }

    fn read_sub_type(&mut self, rec_group: u32, rec_index: u32) -> Result<SubType, String> {
        let tag = self.read_byte()?;
        match tag {
            0x4F | 0x50 => {
                let is_final = tag == 0x4F;
                let ns = self.read_checked_count(1, 64)?;
                let mut supers = Vec::with_capacity(ns);
                for _ in 0..ns {
                    supers.push(self.read_u32_leb()?);
                }
                let comp_tag = self.read_byte()?;
                let composite = self.read_composite_type(comp_tag)?;
                Ok(SubType {
                    is_final,
                    supers,
                    composite,
                    rec_group,
                    rec_index,
                })
            }
            _ => Ok(SubType {
                is_final: true,
                supers: Vec::new(),
                composite: self.read_composite_type(tag)?,
                rec_group,
                rec_index,
            }),
        }
    }

    fn read_limits(&mut self, allow_shared: bool, allow_mem64: bool) -> Result<Limits, String> {
        let flags = self.read_byte()?;
        let allowed_mask =
            0x01 | if allow_shared { 0x02 } else { 0x00 } | if allow_mem64 { 0x04 } else { 0x00 };
        if (flags & !allowed_mask) != 0 {
            return Err("Unsupported memory/table flags".into());
        }
        let shared = (flags & 0x02) != 0;
        let has_max = (flags & 0x01) != 0;
        let memory64 = (flags & 0x04) != 0;
        if shared && !has_max {
            return Err("Shared memory requires a maximum limit".into());
        }
        let (min, max) = if memory64 {
            let min = self.read_u64_leb()?;
            let max = if has_max {
                Some(self.read_u64_leb()?)
            } else {
                None
            };
            (min, max)
        } else {
            let min = u64::from(self.read_u32_leb()?);
            let max = if has_max {
                Some(u64::from(self.read_u32_leb()?))
            } else {
                None
            };
            (min, max)
        };
        if max.is_some_and(|n| n < min) {
            return Err("Limits maximum below minimum".into());
        }
        Ok(Limits {
            min,
            max,
            shared,
            memory64,
        })
    }

    fn ref_type(&mut self) -> Result<ValType, String> {
        let v = self.read_val_type()?;
        if v.is_ref() {
            Ok(v)
        } else {
            Err("Expected reference type".into())
        }
    }

    fn memory_index(&mut self) -> Result<u32, String> {
        self.read_u32_leb()
    }

    fn read_table_type(&mut self) -> Result<TableType, String> {
        let elem_type = self.ref_type()?;
        let limits = self.read_limits(false, false)?;
        Ok(TableType { elem_type, limits })
    }

    fn read_global_type(&mut self) -> Result<GlobalType, String> {
        let val_type = self.read_val_type()?;
        let mut_b = self.read_byte()?;
        if mut_b > 1 {
            return Err("Invalid global mutability flag".into());
        }
        Ok(GlobalType {
            val_type,
            mutable: mut_b != 0,
        })
    }

    fn read_tag_type(&mut self) -> Result<u32, String> {
        let attr = self.read_byte()?;
        if attr != 0x00 {
            return Err("Unsupported tag attribute (expected 0x00)".into());
        }
        self.read_u32_leb()
    }

    pub(crate) fn read_memarg(&mut self, max_align: u32) -> Result<MemArg, String> {
        let raw_align = self.read_u32_leb()?;
        let has_mem_idx = (raw_align & 0x40) != 0;
        let align = raw_align & !0x40;
        if align > max_align {
            return Err("Overaligned memory access".into());
        }
        let mem_idx = if has_mem_idx {
            self.read_u32_leb()?
        } else {
            0
        };
        let offset = self.read_u64_leb()?;
        Ok(MemArg { mem_idx, offset })
    }

    fn read_atomic_memarg(&mut self, exact_align: u32) -> Result<MemArg, String> {
        let raw_align = self.read_u32_leb()?;
        let has_mem_idx = (raw_align & 0x40) != 0;
        let align = raw_align & !0x40;
        if align != exact_align {
            return Err("Atomic memory access requires natural alignment".into());
        }
        let mem_idx = if has_mem_idx {
            self.read_u32_leb()?
        } else {
            0
        };
        let offset = self.read_u64_leb()?;
        Ok(MemArg { mem_idx, offset })
    }
}

fn decode_val_type(b: u8) -> Result<ValType, String> {
    match b {
        0x7F => Ok(ValType::I32),
        0x7E => Ok(ValType::I64),
        0x7D => Ok(ValType::F32),
        0x7C => Ok(ValType::F64),
        0x7B => Ok(ValType::V128),
        0x70 => Ok(ValType::FuncRef),
        0x6F => Ok(ValType::ExternRef),
        0x6E => Ok(ValType::Ref(HeapType::Any, true)),
        0x6D => Ok(ValType::Ref(HeapType::Eq, true)),
        0x6C => Ok(ValType::Ref(HeapType::I31, true)),
        0x6B => Ok(ValType::Ref(HeapType::Struct, true)),
        0x6A => Ok(ValType::Ref(HeapType::Array, true)),
        0x69 => Ok(ValType::Ref(HeapType::Exn, true)),
        0x71 => Ok(ValType::Ref(HeapType::None, true)),
        0x72 => Ok(ValType::Ref(HeapType::NoExtern, true)),
        0x73 => Ok(ValType::Ref(HeapType::NoFunc, true)),
        0x74 => Ok(ValType::Ref(HeapType::NoExn, true)),
        other => Err(format!("Unsupported WebAssembly ValType 0x{other:02X}")),
    }
}

pub fn validate_wasm(bytes: &[u8]) -> bool {
    decode_module(bytes).is_ok()
}

pub fn decode_module(bytes: &[u8]) -> Result<WasmModule, String> {
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" {
        return Err(String::from(
            "Invalid WebAssembly magic header (expected \\0asm)",
        ));
    }
    if bytes[4..8] != [1, 0, 0, 0] {
        return Err(String::from(
            "Unsupported WebAssembly binary version (expected 1)",
        ));
    }

    if bytes.len() > 64 * 1024 * 1024 {
        return Err("WebAssembly source size limit".into());
    }
    let mut budget = Budget {
        code: 4_000_000,
        locals: 8_000_000,
        slots: 4_000_000,
    };
    let mut previous = 0;
    let mut r = Reader::new(&bytes[8..]);
    let mut module = WasmModule {
        custom_sections: Vec::new(),
        data_count: None,
        types: Vec::new(),
        type_defs: Vec::new(),
        imports: Vec::new(),
        func_types: Vec::new(),
        tables: Vec::new(),
        memories: Vec::new(),
        tags: Vec::new(),
        globals: Vec::new(),
        exports: Vec::new(),
        start: None,
        elements: Vec::new(),
        codes: Vec::new(),
        datas: Vec::new(),
    };

    while !r.is_eof() {
        let sec_id = r.read_byte()?;
        let sec_len = r.read_u32_leb()? as usize;
        let sec_bytes = r.read_slice(sec_len)?;
        let mut sr = Reader::new(sec_bytes);

        if sec_id != 0 {
            let rank = match sec_id {
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 4,
                5 => 5,
                13 => 6, // Tag section precedes Global
                6 => 7,
                7 => 8,
                8 => 9,
                9 => 10,
                12 => 11, // DataCount precedes Code
                10 => 12,
                11 => 13,
                other => return Err(format!("Invalid WebAssembly section ID {other}")),
            };
            if rank <= previous {
                return Err("Duplicate or out-of-order WebAssembly section".into());
            }
            previous = rank;
        }
        match sec_id {
            0 => {
                if module.custom_sections.len() >= 65536 {
                    return Err("Too many custom sections".into());
                }
                let name = sr.read_name()?;
                module
                    .custom_sections
                    .push((name, sr.read_slice(sr.remaining())?.to_vec()));
            }
            1 => {
                // Type section (supports func, struct, array, sub, sub final, rec groups)
                let count = sr.read_checked_count(2, 65_536)?;
                let mut rec_group = 0u32;
                for _ in 0..count {
                    if module.type_defs.len() >= 65_536 {
                        return Err("Too many WebAssembly type definitions".into());
                    }
                    let peek = sr
                        .bytes
                        .get(sr.pos)
                        .copied()
                        .ok_or("EOF reading type definition")?;
                    if peek == 0x4E {
                        sr.pos += 1;
                        let gcount = sr.read_checked_count(2, 65_536)?;
                        for gi in 0..gcount {
                            if module.type_defs.len() >= 65_536 {
                                return Err("Too many WebAssembly type definitions".into());
                            }
                            let st = sr.read_sub_type(rec_group, gi as u32)?;
                            let ft = match &st.composite {
                                CompositeType::Func(f) => f.clone(),
                                _ => FuncType {
                                    params: Vec::new(),
                                    results: Vec::new(),
                                },
                            };
                            module.types.push(ft);
                            module.type_defs.push(st);
                        }
                    } else {
                        let st = sr.read_sub_type(rec_group, 0)?;
                        let ft = match &st.composite {
                            CompositeType::Func(f) => f.clone(),
                            _ => FuncType {
                                params: Vec::new(),
                                results: Vec::new(),
                            },
                        };
                        module.types.push(ft);
                        module.type_defs.push(st);
                    }
                    rec_group = rec_group.wrapping_add(1);
                }
            }
            2 => {
                // Import section
                let count = sr.read_checked_count(4, 65_536)?;
                for _ in 0..count {
                    let mod_name = sr.read_name()?;
                    let field_name = sr.read_name()?;
                    let kind = match sr.read_byte()? {
                        0x00 => ImportKind::Func(sr.read_u32_leb()?),
                        0x01 => ImportKind::Table(sr.read_table_type()?),
                        0x02 => ImportKind::Memory(sr.read_limits(true, true)?),
                        0x03 => ImportKind::Global(sr.read_global_type()?),
                        0x04 => ImportKind::Tag(sr.read_tag_type()?),
                        other => return Err(format!("Invalid import kind 0x{other:02X}")),
                    };
                    module.imports.push(ImportEntry {
                        module: mod_name,
                        name: field_name,
                        kind,
                    });
                }
            }
            3 => {
                // Function section
                let count = sr.read_checked_count(1, 100_000)?;
                for _ in 0..count {
                    module.func_types.push(sr.read_u32_leb()?);
                }
            }
            4 => {
                // Table section
                let count = sr.read_checked_count(2, 1024)?;
                for _ in 0..count {
                    module.tables.push(sr.read_table_type()?);
                }
            }
            5 => {
                // Memory section (multi-memory + memory64)
                let count = sr.read_checked_count(2, 1024)?;
                for _ in 0..count {
                    module.memories.push(sr.read_limits(true, true)?);
                }
            }
            13 => {
                // Tag section (exception handling)
                let count = sr.read_checked_count(2, 65_536)?;
                for _ in 0..count {
                    module.tags.push(sr.read_tag_type()?);
                }
            }
            6 => {
                // Global section
                let count = sr.read_checked_count(3, 65_536)?;
                for _ in 0..count {
                    let gt = sr.read_global_type()?;
                    let init = decode_expr(&mut sr, &module.type_defs, &mut budget)?;
                    module.globals.push((gt, init));
                }
            }
            7 => {
                // Export section
                let count = sr.read_checked_count(3, 65_536)?;
                for _ in 0..count {
                    let name = sr.read_name()?;
                    let desc = sr.read_byte()?;
                    let idx = sr.read_u32_leb()?;
                    let kind = match desc {
                        0x00 => ExportKind::Func(idx),
                        0x01 => ExportKind::Table(idx),
                        0x02 => ExportKind::Memory(idx),
                        0x03 => ExportKind::Global(idx),
                        0x04 => ExportKind::Tag(idx),
                        other => return Err(format!("Invalid export kind 0x{other:02X}")),
                    };
                    module.exports.push(ExportEntry { name, kind });
                }
            }
            8 => {
                // Start section
                module.start = Some(sr.read_u32_leb()?);
            }
            9 => {
                let count = sr.read_checked_count(2, 65536)?;
                for _ in 0..count {
                    let flags = sr.read_u32_leb()?;
                    if flags > 7 {
                        return Err("Invalid element segment flags".into());
                    }
                    let active_table = if flags & 1 == 0 {
                        let tidx = if flags & 2 == 0 {
                            0
                        } else {
                            sr.read_u32_leb()?
                        };
                        Some((tidx, decode_expr(&mut sr, &module.type_defs, &mut budget)?))
                    } else {
                        None
                    };
                    let elem_type = if flags & 3 == 0 {
                        ValType::FuncRef
                    } else if flags & 4 == 0 {
                        if sr.read_byte()? != 0 {
                            return Err("Invalid element segment kind".into());
                        }
                        ValType::FuncRef
                    } else {
                        sr.ref_type()?
                    };
                    let n = sr.read_checked_count(1, MAX_TABLE_SLOTS as usize)?;
                    charge(&mut budget.slots, n)?;
                    let mut func_indices = Vec::with_capacity(n);
                    let mut exprs = if flags & 4 != 0 {
                        Some(Vec::with_capacity(n))
                    } else {
                        None
                    };
                    for _ in 0..n {
                        if flags & 4 == 0 {
                            func_indices.push(Some(sr.read_u32_leb()?));
                        } else {
                            let expr = decode_expr(&mut sr, &module.type_defs, &mut budget)?;
                            let fidx = match expr.as_slice() {
                                [Instr::RefFunc(f), Instr::End] => Some(*f),
                                _ => None,
                            };
                            func_indices.push(fidx);
                            if let Some(ref mut v) = exprs {
                                v.push(expr);
                            }
                        }
                    }
                    module.elements.push(ElementSegment {
                        active_table,
                        func_indices,
                        elem_type,
                        declarative: flags & 3 == 3,
                        exprs,
                    });
                }
            }
            10 => {
                // Code section
                let count = sr.read_checked_count(2, 100_000)?;
                for _ in 0..count {
                    let body_len = sr.read_u32_leb()? as usize;
                    let body_slice = sr.read_slice(body_len)?;
                    let mut br = Reader::new(body_slice);
                    let decl_count = br.read_checked_count(2, 65_536)?;
                    let mut locals = Vec::new();
                    for _ in 0..decl_count {
                        let n = br.read_u32_leb()? as usize;
                        let ty = br.read_val_type()?;
                        if locals.len().saturating_add(n) > 65536 {
                            return Err(String::from("Too many local variables in Wasm function"));
                        }
                        charge(&mut budget.locals, n)?;
                        locals.resize(locals.len() + n, ty);
                    }
                    let code = decode_expr(&mut br, &module.type_defs, &mut budget)?;
                    if !br.is_eof() {
                        return Err("Trailing bytes in WebAssembly function".into());
                    }
                    module.codes.push(WasmCodeBody { locals, code });
                }
            }
            11 => {
                // Data section
                let count = sr.read_checked_count(2, 65_536)?;
                for _ in 0..count {
                    let mode = sr.read_u32_leb()?;
                    let active_memory = match mode {
                        0 => Some((0, decode_expr(&mut sr, &module.type_defs, &mut budget)?)),
                        1 => None,
                        2 => {
                            let midx = sr.read_u32_leb()?;
                            Some((midx, decode_expr(&mut sr, &module.type_defs, &mut budget)?))
                        }
                        _ => return Err(format!("Invalid data segment mode {mode}")),
                    };
                    let dlen = sr.read_u32_leb()? as usize;
                    let dbytes = sr.read_slice(dlen)?.to_vec();
                    module.datas.push(DataSegment {
                        active_memory,
                        bytes: dbytes,
                    });
                }
            }
            12 => {
                // DataCount section
                module.data_count = Some(sr.read_u32_leb()?);
            }
            other => return Err(format!("Invalid WebAssembly section ID {other}")),
        }
        if !sr.is_eof() {
            return Err("Trailing bytes in WebAssembly section".into());
        }
    }

    if module.func_types.len() != module.codes.len() {
        return Err(String::from(
            "WebAssembly function section and code section length mismatch",
        ));
    }

    crate::validate::module(&module).map_err(String::from)?;
    Ok(module)
}

enum OpenCtrl {
    Block(usize),
    Loop(usize),
    If(usize, Option<usize>),
    Try {
        pc: usize,
        catches: Vec<LegacyCatch>,
        has_catch_all: bool,
        catch_pcs: Vec<usize>,
    },
    TryTable(usize),
}

fn read_block_arity(r: &mut Reader<'_>, type_defs: &[SubType]) -> Result<BlockArity, String> {
    let peek = r.bytes.get(r.pos).copied().ok_or("EOF reading blocktype")?;
    match peek {
        0x40 => {
            r.pos += 1;
            Ok(BlockArity {
                params: 0,
                results: 0,
                ty: BlockType::Empty,
            })
        }
        0x63 | 0x64 => {
            let vt = r.read_val_type()?;
            Ok(BlockArity {
                params: 0,
                results: 1,
                ty: BlockType::Value(vt),
            })
        }
        0x7F | 0x7E | 0x7D | 0x7C | 0x7B | 0x70 | 0x6F | 0x6E | 0x6D | 0x6C | 0x6B | 0x6A
        | 0x69 | 0x71 | 0x72 | 0x73 | 0x74 => {
            r.pos += 1;
            Ok(BlockArity {
                params: 0,
                results: 1,
                ty: BlockType::Value(decode_val_type(peek)?),
            })
        }
        _ => {
            let tidx = r.signed(33)?;
            if tidx < 0 {
                return Err(format!("Invalid block type {tidx}"));
            }
            let tidx = tidx as usize;
            let ft = match type_defs.get(tidx).map(|d| &d.composite) {
                Some(CompositeType::Func(f)) => f,
                _ => return Err(format!("Invalid block type index {tidx}")),
            };
            Ok(BlockArity {
                params: ft.params.len() as u16,
                results: ft.results.len() as u16,
                ty: BlockType::Index(tidx as u32),
            })
        }
    }
}

fn decode_expr(
    r: &mut Reader<'_>,
    type_defs: &[SubType],
    budget: &mut Budget,
) -> Result<Vec<Instr>, String> {
    let mut code: Vec<Instr> = Vec::new();
    let mut ctrl_stack: Vec<OpenCtrl> = Vec::new();

    loop {
        if ctrl_stack.len() > 2048 || code.len() > 1_000_000 {
            return Err(String::from(
                "WebAssembly control-flow or code size limit exceeded",
            ));
        }
        charge(&mut budget.code, 1)?;
        let op = r.read_byte()?;
        let ins = match op {
            0x00 => Instr::Unreachable,
            0x01 => Instr::Nop,
            0x02 => {
                let arity = read_block_arity(r, type_defs)?;
                let pc = code.len();
                ctrl_stack.push(OpenCtrl::Block(pc));
                Instr::Block { arity, end_pc: 0 }
            }
            0x03 => {
                let arity = read_block_arity(r, type_defs)?;
                let pc = code.len();
                ctrl_stack.push(OpenCtrl::Loop(pc));
                Instr::Loop {
                    arity,
                    start_pc: pc + 1,
                    end_pc: 0,
                }
            }
            0x04 => {
                let arity = read_block_arity(r, type_defs)?;
                let pc = code.len();
                ctrl_stack.push(OpenCtrl::If(pc, None));
                Instr::If {
                    arity,
                    else_pc: None,
                    end_pc: 0,
                }
            }
            0x05 => {
                let else_idx = code.len();
                match ctrl_stack.last_mut() {
                    Some(OpenCtrl::If(if_pc, slot)) if slot.is_none() => {
                        *slot = Some(else_idx);
                        if let Instr::If { else_pc, .. } = &mut code[*if_pc] {
                            *else_pc = Some(else_idx + 1);
                        }
                    }
                    _ => return Err(String::from("WebAssembly 'else' without matching 'if'")),
                }
                Instr::Else { end_pc: 0 }
            }
            0x06 => {
                let arity = read_block_arity(r, type_defs)?;
                let pc = code.len();
                ctrl_stack.push(OpenCtrl::Try {
                    pc,
                    catches: Vec::new(),
                    has_catch_all: false,
                    catch_pcs: Vec::new(),
                });
                Instr::Try {
                    arity,
                    catches: Vec::new(),
                    delegate_depth: None,
                    end_pc: 0,
                }
            }
            0x07 => {
                let tag_idx = r.read_u32_leb()?;
                let catch_ins_pc = code.len();
                match ctrl_stack.last_mut() {
                    Some(OpenCtrl::Try {
                        catches,
                        has_catch_all,
                        catch_pcs,
                        ..
                    }) if !*has_catch_all => {
                        catches.push(LegacyCatch {
                            tag_idx: Some(tag_idx),
                            handler_pc: catch_ins_pc + 1,
                        });
                        catch_pcs.push(catch_ins_pc);
                    }
                    _ => return Err(String::from("WebAssembly 'catch' without matching 'try'")),
                }
                Instr::Catch { tag_idx, end_pc: 0 }
            }
            0x08 => Instr::Throw(r.read_u32_leb()?),
            0x09 => Instr::Rethrow(r.read_u32_leb()?),
            0x0A => Instr::ThrowRef,
            0x18 => {
                let depth = r.read_u32_leb()?;
                let delegate_pc = code.len();
                let after = delegate_pc + 1;
                match ctrl_stack.pop() {
                    Some(OpenCtrl::Try { pc, catches, .. }) if catches.is_empty() => {
                        if let Instr::Try {
                            delegate_depth,
                            end_pc,
                            ..
                        } = &mut code[pc]
                        {
                            *delegate_depth = Some(depth);
                            *end_pc = after;
                        }
                    }
                    _ => {
                        return Err(String::from(
                            "WebAssembly 'delegate' without matching catch-free 'try'",
                        ));
                    }
                }
                Instr::Delegate {
                    depth,
                    end_pc: after,
                }
            }
            0x19 => {
                let catch_ins_pc = code.len();
                match ctrl_stack.last_mut() {
                    Some(OpenCtrl::Try {
                        catches,
                        has_catch_all,
                        catch_pcs,
                        ..
                    }) if !*has_catch_all => {
                        *has_catch_all = true;
                        catches.push(LegacyCatch {
                            tag_idx: None,
                            handler_pc: catch_ins_pc + 1,
                        });
                        catch_pcs.push(catch_ins_pc);
                    }
                    _ => {
                        return Err(String::from(
                            "WebAssembly 'catch_all' without matching 'try'",
                        ));
                    }
                }
                Instr::CatchAll { end_pc: 0 }
            }
            0x1F => {
                let arity = read_block_arity(r, type_defs)?;
                let n = r.read_checked_count(2, 65_536)?;
                charge(&mut budget.slots, n)?;
                let mut clauses = Vec::with_capacity(n);
                for _ in 0..n {
                    let kind = r.read_byte()?;
                    let clause = match kind {
                        0x00 => CatchClause::Catch {
                            tag_idx: r.read_u32_leb()?,
                            label_idx: r.read_u32_leb()?,
                        },
                        0x01 => CatchClause::CatchRef {
                            tag_idx: r.read_u32_leb()?,
                            label_idx: r.read_u32_leb()?,
                        },
                        0x02 => CatchClause::CatchAll {
                            label_idx: r.read_u32_leb()?,
                        },
                        0x03 => CatchClause::CatchAllRef {
                            label_idx: r.read_u32_leb()?,
                        },
                        _ => return Err(format!("Invalid try_table catch kind 0x{kind:02X}")),
                    };
                    clauses.push(clause);
                }
                let pc = code.len();
                ctrl_stack.push(OpenCtrl::TryTable(pc));
                Instr::TryTable {
                    arity,
                    clauses,
                    end_pc: 0,
                }
            }
            0x0B => {
                let end_idx = code.len();
                code.push(Instr::End);
                if let Some(open) = ctrl_stack.pop() {
                    let after_end = end_idx + 1;
                    match open {
                        OpenCtrl::Block(pc) => {
                            if let Instr::Block { end_pc, .. } = &mut code[pc] {
                                *end_pc = after_end;
                            }
                        }
                        OpenCtrl::Loop(pc) => {
                            if let Instr::Loop { end_pc, .. } = &mut code[pc] {
                                *end_pc = after_end;
                            }
                        }
                        OpenCtrl::If(if_pc, opt_else) => {
                            if let Instr::If { end_pc, .. } = &mut code[if_pc] {
                                *end_pc = after_end;
                            }
                            if let Some(epc) = opt_else {
                                if let Instr::Else { end_pc } = &mut code[epc] {
                                    *end_pc = after_end;
                                }
                            }
                        }
                        OpenCtrl::Try {
                            pc,
                            catches,
                            catch_pcs,
                            ..
                        } => {
                            if let Instr::Try {
                                catches: dst,
                                end_pc,
                                ..
                            } = &mut code[pc]
                            {
                                *dst = catches;
                                *end_pc = after_end;
                            }
                            for cpc in catch_pcs {
                                match &mut code[cpc] {
                                    Instr::Catch { end_pc, .. } | Instr::CatchAll { end_pc } => {
                                        *end_pc = after_end;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        OpenCtrl::TryTable(pc) => {
                            if let Instr::TryTable { end_pc, .. } = &mut code[pc] {
                                *end_pc = after_end;
                            }
                        }
                    }
                    continue;
                } else {
                    break;
                }
            }
            0x0C => Instr::Br(r.read_u32_leb()?),
            0x0D => Instr::BrIf(r.read_u32_leb()?),
            0x0E => {
                let n = r.read_checked_count(1, 65_536)?;
                charge(&mut budget.slots, n)?;
                let mut targets = Vec::with_capacity(n);
                for _ in 0..n {
                    targets.push(r.read_u32_leb()?);
                }
                let def = r.read_u32_leb()?;
                Instr::BrTable(targets, def)
            }
            0x0F => Instr::Return,
            0x10 => Instr::Call(r.read_u32_leb()?),
            0x11 => Instr::CallIndirect {
                type_idx: r.read_u32_leb()?,
                table_idx: r.read_u32_leb()?,
            },
            0x12 => Instr::ReturnCall(r.read_u32_leb()?),
            0x13 => Instr::ReturnCallIndirect {
                type_idx: r.read_u32_leb()?,
                table_idx: r.read_u32_leb()?,
            },
            0x14 => Instr::CallRef(r.read_u32_leb()?),
            0x15 => Instr::ReturnCallRef(r.read_u32_leb()?),
            0x1A => Instr::Drop,
            0x1B => Instr::Select(None),
            0x1C => {
                if r.read_u32_leb()? != 1 {
                    return Err("Expected one select result type".into());
                }
                Instr::Select(Some(r.read_val_type()?))
            }
            0x20 => Instr::LocalGet(r.read_u32_leb()?),
            0x21 => Instr::LocalSet(r.read_u32_leb()?),
            0x22 => Instr::LocalTee(r.read_u32_leb()?),
            0x23 => Instr::GlobalGet(r.read_u32_leb()?),
            0x24 => Instr::GlobalSet(r.read_u32_leb()?),
            0x25 => Instr::TableGet(r.read_u32_leb()?),
            0x26 => Instr::TableSet(r.read_u32_leb()?),

            0x28 => Instr::I32Load(r.read_memarg(2)?),
            0x29 => Instr::I64Load(r.read_memarg(3)?),
            0x2A => Instr::F32Load(r.read_memarg(2)?),
            0x2B => Instr::F64Load(r.read_memarg(3)?),
            0x2C => Instr::I32Load8S(r.read_memarg(0)?),
            0x2D => Instr::I32Load8U(r.read_memarg(0)?),
            0x2E => Instr::I32Load16S(r.read_memarg(1)?),
            0x2F => Instr::I32Load16U(r.read_memarg(1)?),
            0x30 => Instr::I64Load8S(r.read_memarg(0)?),
            0x31 => Instr::I64Load8U(r.read_memarg(0)?),
            0x32 => Instr::I64Load16S(r.read_memarg(1)?),
            0x33 => Instr::I64Load16U(r.read_memarg(1)?),
            0x34 => Instr::I64Load32S(r.read_memarg(2)?),
            0x35 => Instr::I64Load32U(r.read_memarg(2)?),
            0x36 => Instr::I32Store(r.read_memarg(2)?),
            0x37 => Instr::I64Store(r.read_memarg(3)?),
            0x38 => Instr::F32Store(r.read_memarg(2)?),
            0x39 => Instr::F64Store(r.read_memarg(3)?),
            0x3A => Instr::I32Store8(r.read_memarg(0)?),
            0x3B => Instr::I32Store16(r.read_memarg(1)?),
            0x3C => Instr::I64Store8(r.read_memarg(0)?),
            0x3D => Instr::I64Store16(r.read_memarg(1)?),
            0x3E => Instr::I64Store32(r.read_memarg(2)?),
            0x3F => Instr::MemorySize(r.memory_index()?),
            0x40 => Instr::MemoryGrow(r.memory_index()?),

            0x41 => Instr::I32Const(r.read_i32_leb()?),
            0x42 => Instr::I64Const(r.read_i64_leb()?),
            0x43 => Instr::F32Const(r.read_f32()?),
            0x44 => Instr::F64Const(r.read_f64()?),

            0x45 => Instr::I32Eqz,
            0x46 => Instr::I32Eq,
            0x47 => Instr::I32Ne,
            0x48 => Instr::I32LtS,
            0x49 => Instr::I32LtU,
            0x4A => Instr::I32GtS,
            0x4B => Instr::I32GtU,
            0x4C => Instr::I32LeS,
            0x4D => Instr::I32LeU,
            0x4E => Instr::I32GeS,
            0x4F => Instr::I32GeU,

            0x50 => Instr::I64Eqz,
            0x51 => Instr::I64Eq,
            0x52 => Instr::I64Ne,
            0x53 => Instr::I64LtS,
            0x54 => Instr::I64LtU,
            0x55 => Instr::I64GtS,
            0x56 => Instr::I64GtU,
            0x57 => Instr::I64LeS,
            0x58 => Instr::I64LeU,
            0x59 => Instr::I64GeS,
            0x5A => Instr::I64GeU,

            0x5B => Instr::F32Eq,
            0x5C => Instr::F32Ne,
            0x5D => Instr::F32Lt,
            0x5E => Instr::F32Gt,
            0x5F => Instr::F32Le,
            0x60 => Instr::F32Ge,

            0x61 => Instr::F64Eq,
            0x62 => Instr::F64Ne,
            0x63 => Instr::F64Lt,
            0x64 => Instr::F64Gt,
            0x65 => Instr::F64Le,
            0x66 => Instr::F64Ge,

            0x67 => Instr::I32Clz,
            0x68 => Instr::I32Ctz,
            0x69 => Instr::I32Popcnt,
            0x6A => Instr::I32Add,
            0x6B => Instr::I32Sub,
            0x6C => Instr::I32Mul,
            0x6D => Instr::I32DivS,
            0x6E => Instr::I32DivU,
            0x6F => Instr::I32RemS,
            0x70 => Instr::I32RemU,
            0x71 => Instr::I32And,
            0x72 => Instr::I32Or,
            0x73 => Instr::I32Xor,
            0x74 => Instr::I32Shl,
            0x75 => Instr::I32ShrS,
            0x76 => Instr::I32ShrU,
            0x77 => Instr::I32Rotl,
            0x78 => Instr::I32Rotr,

            0x79 => Instr::I64Clz,
            0x7A => Instr::I64Ctz,
            0x7B => Instr::I64Popcnt,
            0x7C => Instr::I64Add,
            0x7D => Instr::I64Sub,
            0x7E => Instr::I64Mul,
            0x7F => Instr::I64DivS,
            0x80 => Instr::I64DivU,
            0x81 => Instr::I64RemS,
            0x82 => Instr::I64RemU,
            0x83 => Instr::I64And,
            0x84 => Instr::I64Or,
            0x85 => Instr::I64Xor,
            0x86 => Instr::I64Shl,
            0x87 => Instr::I64ShrS,
            0x88 => Instr::I64ShrU,
            0x89 => Instr::I64Rotl,
            0x8A => Instr::I64Rotr,

            0x8B => Instr::F32Abs,
            0x8C => Instr::F32Neg,
            0x8D => Instr::F32Ceil,
            0x8E => Instr::F32Floor,
            0x8F => Instr::F32Trunc,
            0x90 => Instr::F32Nearest,
            0x91 => Instr::F32Sqrt,
            0x92 => Instr::F32Add,
            0x93 => Instr::F32Sub,
            0x94 => Instr::F32Mul,
            0x95 => Instr::F32Div,
            0x96 => Instr::F32Min,
            0x97 => Instr::F32Max,
            0x98 => Instr::F32Copysign,

            0x99 => Instr::F64Abs,
            0x9A => Instr::F64Neg,
            0x9B => Instr::F64Ceil,
            0x9C => Instr::F64Floor,
            0x9D => Instr::F64Trunc,
            0x9E => Instr::F64Nearest,
            0x9F => Instr::F64Sqrt,
            0xA0 => Instr::F64Add,
            0xA1 => Instr::F64Sub,
            0xA2 => Instr::F64Mul,
            0xA3 => Instr::F64Div,
            0xA4 => Instr::F64Min,
            0xA5 => Instr::F64Max,
            0xA6 => Instr::F64Copysign,

            0xA7 => Instr::I32WrapI64,
            0xA8 => Instr::I32TruncF32S,
            0xA9 => Instr::I32TruncF32U,
            0xAA => Instr::I32TruncF64S,
            0xAB => Instr::I32TruncF64U,
            0xAC => Instr::I64ExtendI32S,
            0xAD => Instr::I64ExtendI32U,
            0xAE => Instr::I64TruncF32S,
            0xAF => Instr::I64TruncF32U,
            0xB0 => Instr::I64TruncF64S,
            0xB1 => Instr::I64TruncF64U,
            0xB2 => Instr::F32ConvertI32S,
            0xB3 => Instr::F32ConvertI32U,
            0xB4 => Instr::F32ConvertI64S,
            0xB5 => Instr::F32ConvertI64U,
            0xB6 => Instr::F32DemoteF64,
            0xB7 => Instr::F64ConvertI32S,
            0xB8 => Instr::F64ConvertI32U,
            0xB9 => Instr::F64ConvertI64S,
            0xBA => Instr::F64ConvertI64U,
            0xBB => Instr::F64PromoteF32,
            0xBC => Instr::I32ReinterpretF32,
            0xBD => Instr::I64ReinterpretF64,
            0xBE => Instr::F32ReinterpretI32,
            0xBF => Instr::F64ReinterpretI64,

            0xC0 => Instr::I32Extend8S,
            0xC1 => Instr::I32Extend16S,
            0xC2 => Instr::I64Extend8S,
            0xC3 => Instr::I64Extend16S,
            0xC4 => Instr::I64Extend32S,

            0xD0 => Instr::RefNull(r.read_heap_type()?),
            0xD1 => Instr::RefIsNull,
            0xD2 => Instr::RefFunc(r.read_u32_leb()?),
            0xD3 => Instr::RefEq,
            0xD4 => Instr::RefAsNonNull,
            0xD5 => Instr::BrOnNull(r.read_u32_leb()?),
            0xD6 => Instr::BrOnNonNull(r.read_u32_leb()?),

            0xFB => {
                let sub = r.read_u32_leb()?;
                match sub {
                    0 => Instr::StructNew(r.read_u32_leb()?),
                    1 => Instr::StructNewDefault(r.read_u32_leb()?),
                    2 => Instr::StructGet(r.read_u32_leb()?, r.read_u32_leb()?),
                    3 => Instr::StructGetS(r.read_u32_leb()?, r.read_u32_leb()?),
                    4 => Instr::StructGetU(r.read_u32_leb()?, r.read_u32_leb()?),
                    5 => Instr::StructSet(r.read_u32_leb()?, r.read_u32_leb()?),
                    6 => Instr::ArrayNew(r.read_u32_leb()?),
                    7 => Instr::ArrayNewDefault(r.read_u32_leb()?),
                    8 => Instr::ArrayNewFixed(r.read_u32_leb()?, r.read_u32_leb()?),
                    9 => Instr::ArrayNewData(r.read_u32_leb()?, r.read_u32_leb()?),
                    10 => Instr::ArrayNewElem(r.read_u32_leb()?, r.read_u32_leb()?),
                    11 => Instr::ArrayGet(r.read_u32_leb()?),
                    12 => Instr::ArrayGetS(r.read_u32_leb()?),
                    13 => Instr::ArrayGetU(r.read_u32_leb()?),
                    14 => Instr::ArraySet(r.read_u32_leb()?),
                    15 => Instr::ArrayLen,
                    16 => Instr::ArrayFill(r.read_u32_leb()?),
                    17 => Instr::ArrayCopy(r.read_u32_leb()?, r.read_u32_leb()?),
                    18 => Instr::ArrayInitData(r.read_u32_leb()?, r.read_u32_leb()?),
                    19 => Instr::ArrayInitElem(r.read_u32_leb()?, r.read_u32_leb()?),
                    20 => Instr::RefTest {
                        heap_type: r.read_heap_type()?,
                        nullable: false,
                    },
                    21 => Instr::RefTest {
                        heap_type: r.read_heap_type()?,
                        nullable: true,
                    },
                    22 => Instr::RefCast {
                        heap_type: r.read_heap_type()?,
                        nullable: false,
                    },
                    23 => Instr::RefCast {
                        heap_type: r.read_heap_type()?,
                        nullable: true,
                    },
                    24 => {
                        let flags = r.read_byte()?;
                        if flags > 3 {
                            return Err("Invalid br_on_cast flags".into());
                        }
                        Instr::BrOnCast {
                            flags,
                            label_idx: r.read_u32_leb()?,
                            src_ht: r.read_heap_type()?,
                            dst_ht: r.read_heap_type()?,
                        }
                    }
                    25 => {
                        let flags = r.read_byte()?;
                        if flags > 3 {
                            return Err("Invalid br_on_cast_fail flags".into());
                        }
                        Instr::BrOnCastFail {
                            flags,
                            label_idx: r.read_u32_leb()?,
                            src_ht: r.read_heap_type()?,
                            dst_ht: r.read_heap_type()?,
                        }
                    }
                    26 => Instr::AnyConvertExtern,
                    27 => Instr::ExternConvertAny,
                    28 => Instr::RefI31,
                    29 => Instr::I31GetS,
                    30 => Instr::I31GetU,
                    _ => return Err(format!("Unsupported 0xFB GC sub-opcode {sub}")),
                }
            }
            0xFC => {
                let sub = r.read_u32_leb()?;
                match sub {
                    0 => Instr::I32TruncSatF32S,
                    1 => Instr::I32TruncSatF32U,
                    2 => Instr::I32TruncSatF64S,
                    3 => Instr::I32TruncSatF64U,
                    4 => Instr::I64TruncSatF32S,
                    5 => Instr::I64TruncSatF32U,
                    6 => Instr::I64TruncSatF64S,
                    7 => Instr::I64TruncSatF64U,
                    8 => Instr::MemoryInit {
                        data_idx: r.read_u32_leb()?,
                        mem_idx: r.memory_index()?,
                    },
                    9 => Instr::DataDrop(r.read_u32_leb()?),
                    10 => Instr::MemoryCopy {
                        dst_mem: r.memory_index()?,
                        src_mem: r.memory_index()?,
                    },
                    11 => Instr::MemoryFill(r.memory_index()?),
                    12 => Instr::TableInit(r.read_u32_leb()?, r.read_u32_leb()?),
                    13 => Instr::ElemDrop(r.read_u32_leb()?),
                    14 => Instr::TableCopy(r.read_u32_leb()?, r.read_u32_leb()?),
                    15 => Instr::TableGrow(r.read_u32_leb()?),
                    16 => Instr::TableSize(r.read_u32_leb()?),
                    17 => Instr::TableFill(r.read_u32_leb()?),
                    _ => return Err(format!("Unsupported 0xFC sub-opcode {sub}")),
                }
            }
            0xFD => {
                let sub = r.read_u32_leb()?;
                Instr::Simd(Box::new(crate::simd::decode_simd(sub, r)?))
            }
            0xFE => {
                let sub = r.read_u32_leb()?;
                let shape = |slot: u32| -> (u8, bool, u32) {
                    match slot {
                        0 => (4, false, 2),
                        1 => (8, true, 3),
                        2 => (1, false, 0),
                        3 => (2, false, 1),
                        4 => (1, true, 0),
                        5 => (2, true, 1),
                        6 => (4, true, 2),
                        _ => unreachable!(),
                    }
                };
                match sub {
                    0x00 => Instr::MemoryAtomicNotify(r.read_atomic_memarg(2)?),
                    0x01 => Instr::MemoryAtomicWait32(r.read_atomic_memarg(2)?),
                    0x02 => Instr::MemoryAtomicWait64(r.read_atomic_memarg(3)?),
                    0x03 => {
                        if r.read_byte()? != 0 {
                            return Err("Invalid atomic.fence reserved byte".into());
                        }
                        Instr::AtomicFence
                    }
                    0x10..=0x16 => {
                        let (width, i64, align) = shape(sub - 0x10);
                        Instr::AtomicLoad {
                            width,
                            i64,
                            memarg: r.read_atomic_memarg(align)?,
                        }
                    }
                    0x17..=0x1D => {
                        let (width, i64, align) = shape(sub - 0x17);
                        Instr::AtomicStore {
                            width,
                            i64,
                            memarg: r.read_atomic_memarg(align)?,
                        }
                    }
                    0x1E..=0x47 => {
                        let group = (sub - 0x1E) / 7;
                        let (width, i64, align) = shape((sub - 0x1E) % 7);
                        let op = match group {
                            0 => AtomicRmwOp::Add,
                            1 => AtomicRmwOp::Sub,
                            2 => AtomicRmwOp::And,
                            3 => AtomicRmwOp::Or,
                            4 => AtomicRmwOp::Xor,
                            5 => AtomicRmwOp::Xchg,
                            _ => unreachable!(),
                        };
                        Instr::AtomicRmw {
                            op,
                            width,
                            i64,
                            memarg: r.read_atomic_memarg(align)?,
                        }
                    }
                    0x48..=0x4E => {
                        let (width, i64, align) = shape(sub - 0x48);
                        Instr::AtomicCmpxchg {
                            width,
                            i64,
                            memarg: r.read_atomic_memarg(align)?,
                        }
                    }
                    _ => return Err(format!("Unsupported 0xFE sub-opcode {sub}")),
                }
            }
            other => return Err(format!("Unsupported WebAssembly opcode 0x{other:02X}")),
        };
        code.push(ins);
    }

    Ok(code)
}
