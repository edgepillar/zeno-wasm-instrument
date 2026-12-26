//! The instrumenter. Follows `instrument.go`.
//!
//! It splices the module and does not encode it again: every entry the module
//! already has is copied as it stands, and only counts and lengths change.

use alloc::vec::Vec;

use crate::{
    error::Reject,
    frame, gas,
    reader::{I32, I64, Instr, Reader, VOID},
    validate::{Body, MAX_MEMORY_PAGES, Module, Signature},
};

const MAX_STACK_DEPTH: i64 = 512;
const MAX_FRAME_SLOTS: u64 = 32_768;
const MAX_OPERAND_STACK_VALUES: i64 = 1 << 20;
const MAX_INSTRUMENTED_CODE_SIZE: usize = 1 << 20;

/// The appended functions, by their distance from the first one.
const CHARGE: u32 = 0;
const ENTER: u32 = 1;
const EXIT: u32 = 2;
const GROW: u32 = 3;
const GAS_GET: u32 = 4;
const GAS_SET: u32 = 5;
pub(crate) const HELPERS: u32 = 6;
/// The appended globals: the gas counter, the call depth and the live slots.
pub(crate) const GLOBALS: u32 = 3;

fn put_u32(out: &mut Vec<u8>, mut value: u32) {
    while value > 0x7F {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_i64(out: &mut Vec<u8>, mut value: i64) {
    while !(-0x40..0x40).contains(&value) {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8 & 0x7F);
}

fn put_sized(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

/// An opcode with an unsigned immediate: a call, a local or a global.
fn put_op(out: &mut Vec<u8>, op: u8, index: u32) {
    out.push(op);
    put_u32(out, index);
}

fn put_call(out: &mut Vec<u8>, function: u32) {
    put_op(out, 0x10, function);
}

fn put_i32_const(out: &mut Vec<u8>, value: i64) {
    out.push(0x41);
    put_i64(out, value);
}

fn put_i64_const(out: &mut Vec<u8>, value: u64) {
    out.push(0x42);
    put_i64(out, value as i64);
}

fn put_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    put_sized(out, payload);
}

/// Whether a gas segment ends after `instr`: at every instruction that can
/// leave the straight line, and at `loop`, which a branch can come back to.
fn ends_segment(instr: &Instr<'_>) -> bool {
    matches!(instr.op, 0x00 | 0x03..=0x05 | 0x0B..=0x0F)
}

fn cost(instr: &Instr<'_>) -> u64 {
    let targets = if instr.op == 0x0E {
        u64::from(instr.arg) + 1
    } else {
        0
    };
    gas::OPCODE[usize::from(instr.op)] + gas::PER_BR_TABLE_TARGET * targets
}

impl Module<'_> {
    /// Appends the gas counter, the depth and slot limiters and the memory
    /// limiter, and rewrites every function body to call them.
    pub fn instrument(&self) -> Result<Vec<u8>, Reject> {
        let first_helper = self.functions.len() as u32;
        let first_type = self.types.len() as u32;
        let (min_pages, max_pages) = self.memory;
        let max_pages = max_pages.map_or(MAX_MEMORY_PAGES, |max| max.min(MAX_MEMORY_PAGES));

        // A section whose count grows: the new count, then its entries as they stand.
        let grown = |id: u8, added: u32| {
            let mut reader = Reader::new(self.sections[usize::from(id)].unwrap_or(&[0]));
            let count = reader.count()?;
            let mut payload = Vec::new();
            put_u32(&mut payload, count + added);
            payload.extend_from_slice(reader.rest());
            Ok((count, payload))
        };
        let copy = |out: &mut Vec<u8>, id: u8| {
            if let Some(payload) = self.sections[usize::from(id)] {
                put_section(out, id, payload);
            }
        };

        let mut out = b"\0asm\x01\0\0\0".to_vec();

        let (_, mut types) = grown(1, 4)?;
        let appended: [(&[u8], &[u8]); 4] = [
            (&[I64], &[]),
            (&[I32], &[]),
            (&[I32], &[I32]),
            (&[], &[I64]),
        ];
        for (params, results) in appended {
            types.push(0x60);
            put_sized(&mut types, params);
            put_sized(&mut types, results);
        }
        put_section(&mut out, 1, &types);
        copy(&mut out, 2);

        let (_, mut functions) = grown(3, HELPERS)?;
        for helper_type in [0, 1, 1, 2, 3, 0] {
            put_u32(&mut functions, first_type + helper_type);
        }
        put_section(&mut out, 3, &functions);
        copy(&mut out, 4);

        let mut memory = [1, 1].to_vec();
        put_u32(&mut memory, min_pages);
        put_u32(&mut memory, max_pages);
        put_section(&mut out, 5, &memory);

        // None of the three is exported.
        let (gas_global, mut globals) = grown(6, GLOBALS)?;
        globals.extend_from_slice(&[I64, 1, 0x42, 0, 0x0B]);
        globals.extend_from_slice(&[I32, 1, 0x41, 0, 0x0B]);
        globals.extend_from_slice(&[I32, 1, 0x41, 0, 0x0B]);
        put_section(&mut out, 6, &globals);

        let (_, mut exports) = grown(7, 2)?;
        for (name, helper) in [(b"__zenon_gas_get", GAS_GET), (b"__zenon_gas_set", GAS_SET)] {
            put_sized(&mut exports, name);
            put_op(&mut exports, 0, first_helper + helper);
        }
        put_section(&mut out, 7, &exports);
        copy(&mut out, 9);

        let mut code = Vec::new();
        put_u32(&mut code, self.bodies.len() as u32 + HELPERS);
        for (index, body) in self.bodies.iter().enumerate() {
            let signature = self.signature(self.imports + index as u32);
            put_sized(&mut code, &self.rewrite(body, signature)?);
        }
        for helper in helpers(first_helper, gas_global, max_pages) {
            put_sized(&mut code, &helper);
        }
        put_section(&mut out, 10, &code);
        copy(&mut out, 11);

        if out.len() > MAX_INSTRUMENTED_CODE_SIZE {
            return Err(Reject::InstrumentedTooLarge);
        }
        Ok(out)
    }

    /// Wraps a body in a block between the entry and the exit helper, and
    /// charges each gas segment before its first instruction.
    fn rewrite(&self, body: &Body<'_>, signature: Signature<'_>) -> Result<Vec<u8>, Reject> {
        let frame = frame::slots(self, body, signature)?;
        if frame > MAX_FRAME_SLOTS {
            return Err(Reject::FrameTooLarge);
        }
        let first_helper = self.functions.len() as u32;
        let put_frame_call = |out: &mut Vec<u8>, helper: u32| {
            put_i32_const(out, frame as i64);
            put_call(out, first_helper + helper);
        };

        let mut out = body.locals.to_vec();
        put_frame_call(&mut out, ENTER);
        out.extend_from_slice(&[0x02, signature.result.unwrap_or(VOID)]);

        // The declared locals are paid with the first segment.
        let mut total = gas::PER_DECLARED_LOCAL * body.declared;
        let mut left = body.instrs.len();
        for segment in body.instrs.split_inclusive(ends_segment) {
            total += segment.iter().map(cost).sum::<u64>();
            put_i64_const(&mut out, total);
            put_call(&mut out, first_helper + CHARGE);
            total = 0;
            for instr in segment {
                left -= 1;
                match instr.op {
                    0x40 => put_call(&mut out, first_helper + GROW),
                    0x0F => {
                        put_frame_call(&mut out, EXIT);
                        out.push(0x0F);
                    }
                    // The function's own `end`. Falling through pays for it here,
                    // inside the block. A branch to the outermost label lands
                    // behind the block and does not.
                    0x0B if left == 0 => {}
                    _ => out.extend_from_slice(instr.bytes),
                }
            }
        }

        out.push(0x0B);
        put_frame_call(&mut out, EXIT);
        out.push(0x0B);
        Ok(out)
    }
}

fn helpers(first_helper: u32, gas: u32, max_pages: u32) -> [Vec<u8>; HELPERS as usize] {
    const LOCAL_GET_0: [u8; 2] = [0x20, 0];
    const TRAP_IF: [u8; 4] = [0x04, VOID, 0x00, 0x0B];
    let (depth, slots) = (gas + 1, gas + 2);
    // Every body starts with an empty list of locals.
    let body = |write: &dyn Fn(&mut Vec<u8>)| {
        let mut out = [0].to_vec();
        write(&mut out);
        out.push(0x0B);
        out
    };
    // global = global <op> operand
    let update = |out: &mut Vec<u8>, global: u32, operand: [u8; 2], op: u8| {
        put_op(out, 0x23, global);
        out.extend_from_slice(&operand);
        out.push(op);
        put_op(out, 0x24, global);
    };
    // Traps when the global compares above the limit.
    let limit = |out: &mut Vec<u8>, global: u32, limit: i64, compare: u8| {
        put_op(out, 0x23, global);
        put_i32_const(out, limit);
        out.push(compare);
        out.extend_from_slice(&TRAP_IF);
    };

    [
        // charge(cost): out of gas leaves -1 in the counter, then traps
        body(&|out| {
            put_op(out, 0x23, gas);
            out.extend_from_slice(&LOCAL_GET_0);
            out.extend_from_slice(&[0x53, 0x04, VOID, 0x42, 0x7F]);
            put_op(out, 0x24, gas);
            out.extend_from_slice(&[0x00, 0x0B]);
            update(out, gas, LOCAL_GET_0, 0x7D);
        }),
        // enter(frame)
        body(&|out| {
            update(out, depth, [0x41, 1], 0x6A);
            limit(out, depth, MAX_STACK_DEPTH, 0x4A);
            update(out, slots, LOCAL_GET_0, 0x6A);
            limit(out, slots, MAX_OPERAND_STACK_VALUES, 0x4B);
        }),
        // exit(frame)
        body(&|out| {
            update(out, depth, [0x41, 1], 0x6B);
            update(out, slots, LOCAL_GET_0, 0x6B);
        }),
        // grow(pages): -1 above the limit, else the charge for the pages and the growth
        body(&|out| {
            out.extend_from_slice(&LOCAL_GET_0);
            put_i32_const(out, max_pages.into());
            out.extend_from_slice(&[0x3F, 0, 0x6B, 0x4B, 0x04, VOID, 0x41, 0x7F, 0x0F, 0x0B]);
            out.extend_from_slice(&LOCAL_GET_0);
            out.push(0xAD);
            put_i64_const(out, gas::PER_GROWN_PAGE);
            out.push(0x7E);
            put_call(out, first_helper + CHARGE);
            out.extend_from_slice(&LOCAL_GET_0);
            out.extend_from_slice(&[0x40, 0]);
        }),
        // gas_get()
        body(&|out| put_op(out, 0x23, gas)),
        // gas_set(gas)
        body(&|out| {
            out.extend_from_slice(&LOCAL_GET_0);
            put_op(out, 0x24, gas);
        }),
    ]
}
