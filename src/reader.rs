//! The binary format: canonical LEB128, vectors, names, and one instruction
//! at a time. Follows `leb128.go` and `binary.go`.

use alloc::{vec, vec::Vec};

use crate::{error::Reject, gas};

pub(crate) const I32: u8 = 0x7F;
pub(crate) const I64: u8 = 0x7E;
pub(crate) const VOID: u8 = 0x40;

type Result<T> = core::result::Result<T, Reject>;

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub(crate) fn rest(&self) -> &'a [u8] {
        &self.bytes[self.pos..]
    }

    /// Fails unless the section ends here.
    pub(crate) fn end(&self) -> Result<()> {
        if self.rest().is_empty() {
            Ok(())
        } else {
            Err(Reject::SectionSizeMismatch)
        }
    }

    pub(crate) fn byte(&mut self) -> Result<u8> {
        let byte = *self.rest().first().ok_or(Reject::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    /// The payload bits of one LEB128 integer of at most `max_len` bytes, and
    /// its length. The last byte may carry bits above the integer's width.
    fn leb(&mut self, max_len: usize) -> Result<(u128, usize)> {
        let mut value = 0;
        for index in 0..max_len {
            let byte = self.byte()?;
            value |= u128::from(byte & 0x7F) << (7 * index);
            if byte < 0x80 {
                return Ok((value, index + 1));
            }
        }
        Err(Reject::IntegerTooLarge)
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        let (value, len) = self.leb(5)?;
        let value = u32::try_from(value).map_err(|_| Reject::IntegerTooLarge)?;
        if len > 1 && value >> (7 * (len - 1)) == 0 {
            return Err(Reject::NonCanonicalLEB128);
        }
        Ok(value)
    }

    fn signed(&mut self, bits: u32) -> Result<i64> {
        let (value, len) = self.leb(bits.div_ceil(7) as usize)?;
        let unused = 128 - 7 * len as u32;
        let value = (value << unused) as i128 >> unused;
        if value >> (bits - 1) != 0 && value >> (bits - 1) != -1 {
            return Err(Reject::IntegerTooLarge);
        }
        // Without its last byte the value must no longer fit.
        if len > 1 && matches!(value >> (7 * (len - 1) - 1), 0 | -1) {
            return Err(Reject::NonCanonicalLEB128);
        }
        Ok(value as i64)
    }

    /// A vector's count. Every entry takes at least one byte, so a count above
    /// what is left is refused before anything is read or allocated.
    pub(crate) fn count(&mut self) -> Result<u32> {
        let count = self.u32()?;
        if count as usize > self.rest().len() {
            return Err(Reject::SectionSizeMismatch);
        }
        Ok(count)
    }

    /// The bytes behind a length: a name, a function body, a data segment.
    pub(crate) fn sized(&mut self) -> Result<&'a [u8]> {
        let len = self.count()? as usize;
        let bytes = &self.rest()[..len];
        self.pos += len;
        Ok(bytes)
    }

    pub(crate) fn value_type(&mut self) -> Result<u8> {
        let byte = self.byte()?;
        match byte {
            I32 | I64 => Ok(byte),
            0x7C | 0x7D => Err(Reject::FloatType),
            0x7B => Err(Reject::SIMD),
            0x6F | 0x70 => Err(Reject::ReferenceType),
            _ => Err(Reject::InvalidValType),
        }
    }

    pub(crate) fn value_types(&mut self) -> Result<&'a [u8]> {
        let count = self.count()? as usize;
        let types = &self.rest()[..count];
        for _ in 0..count {
            self.value_type()?;
        }
        Ok(types)
    }

    fn block_type(&mut self) -> Result<u8> {
        let byte = self.byte()?;
        match byte {
            VOID | I32 | I64 => Ok(byte),
            0x7C | 0x7D => Err(Reject::FloatType),
            0x7B => Err(Reject::SIMD),
            0x6F | 0x70 => Err(Reject::ReferenceType),
            0x40..=0x7F => Err(Reject::InvalidValType),
            _ => Err(Reject::BlockTypeIndex),
        }
    }

    /// `i32.const n end` or `i64.const n end`. `None` is any other shape.
    pub(crate) fn constant(&mut self, value_type: u8) -> Result<Option<i64>> {
        let (opcode, bits) = if value_type == I32 {
            (0x41, 32)
        } else {
            (0x42, 64)
        };
        if self.byte()? != opcode {
            return Ok(None);
        }
        let value = self.signed(bits)?;
        Ok((self.byte()? == 0x0B).then_some(value))
    }

    /// The flags, the minimum and, when the flags' lowest bit is set, the maximum.
    pub(crate) fn limits(&mut self) -> Result<(u8, u32, Option<u32>)> {
        let flags = self.byte()?;
        let min = self.u32()?;
        let max = if flags & 1 != 0 {
            Some(self.u32()?)
        } else {
            None
        };
        Ok((flags, min, max))
    }
}

/// The targets of one `br_table`, its default not counted.
const MAX_BR_TABLE_TARGETS: u32 = 1 << 16;

/// How many entries each index space of the module has, and what the function
/// returns.
pub(crate) struct Bounds {
    pub(crate) types: u32,
    pub(crate) functions: u32,
    pub(crate) tables: u32,
    pub(crate) memories: u32,
    pub(crate) globals: u32,
    pub(crate) locals: u32,
    pub(crate) result: Option<u8>,
}

/// One instruction of a function body.
pub(crate) struct Instr<'a> {
    pub(crate) op: u8,
    /// The first immediate where a rule needs it: the block type, the label,
    /// the number of branch targets, the function or the type.
    pub(crate) arg: u32,
    /// The instruction as it stands in the module.
    pub(crate) bytes: &'a [u8],
}

impl Instr<'_> {
    /// The result of a `block`, a `loop` or an `if`.
    pub(crate) fn block_result(&self) -> Option<u8> {
        (self.arg != u32::from(VOID)).then_some(self.arg as u8)
    }
}

/// The widest alignment exponent of each load and store, 0x28 to 0x3E.
const MAX_ALIGN: [u8; 23] = [
    2, 3, 2, 3, 0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 2, 3, 2, 3, 0, 1, 0, 1, 2,
];

fn check_opcode(reader: &mut Reader<'_>, op: u8) -> Result<()> {
    Err(match op {
        _ if gas::OPCODE[usize::from(op)] != 0 => return Ok(()),
        0x06..=0x08 => Reject::ExceptionHandling,
        0x1C => Reject::TypedSelect,
        0x2A
        | 0x2B
        | 0x38
        | 0x39
        | 0x43
        | 0x44
        | 0x5B..=0x66
        | 0x8B..=0xA6
        | 0xA8..=0xAB
        | 0xAE..=0xBF => Reject::FloatInstruction,
        0xC0..=0xC4 => Reject::SignExtension,
        0xD0..=0xD2 => Reject::ReferenceType,
        0xFC if reader.u32()? <= 7 => Reject::SaturatingConversion,
        0xFC => Reject::BulkMemory,
        0xFD => Reject::SIMD,
        0xFE => Reject::Atomics,
        _ => Reject::UnmeteredOpcode,
    })
}

/// Decodes a function body's instructions, each index checked against `bounds`.
/// The body ends with the `end` that closes the function, at its last byte.
///
/// Core 1.0 gives the labels of one `br_table` one type. wasmi does not check it
/// in unreachable code, so it is checked here.
pub(crate) fn instructions<'a>(body: &'a [u8], bounds: &Bounds) -> Result<Vec<Instr<'a>>> {
    fn index(reader: &mut Reader<'_>, count: u32, reason: Reject) -> Result<u32> {
        let index = reader.u32()?;
        if index < count {
            Ok(index)
        } else {
            Err(reason)
        }
    }

    let mut reader = Reader::new(body);
    let mut instrs = Vec::new();
    // What a branch to each open block carries: its result, and nothing for a loop.
    let mut labels = vec![bounds.result];
    while !labels.is_empty() {
        let depth = labels.len() as u32;
        let start = reader.pos;
        let op = reader.byte().map_err(|_| Reject::MalformedFunctionBody)?;
        check_opcode(&mut reader, op)?;
        let mut arg = 0;
        match op {
            0x02..=0x04 => {
                let block_type = reader.block_type()?;
                arg = block_type.into();
                labels.push((op != 0x03 && block_type != VOID).then_some(block_type));
            }
            0x0B => drop(labels.pop()),
            0x0C | 0x0D => arg = index(&mut reader, depth, Reject::LabelOutOfBounds)?,
            0x0E => {
                arg = reader.count()?;
                if arg > MAX_BR_TABLE_TARGETS {
                    return Err(Reject::BrTableTooLarge);
                }
                let mut wanted = None;
                let mut mixed = false;
                for _ in 0..=arg {
                    let label = index(&mut reader, depth, Reject::LabelOutOfBounds)?;
                    let found = labels[(depth - 1 - label) as usize];
                    mixed |= *wanted.get_or_insert(found) != found;
                }
                if mixed {
                    return Err(Reject::BrTableLabelTypes);
                }
            }
            0x10 => {
                arg = index(
                    &mut reader,
                    bounds.functions,
                    Reject::FunctionIndexOutOfBounds,
                )?
            }
            0x11 => {
                arg = index(&mut reader, bounds.types, Reject::TypeIndexOutOfBounds)?;
                index(&mut reader, bounds.tables, Reject::TableIndexOutOfBounds)?;
            }
            0x20..=0x22 => {
                index(&mut reader, bounds.locals, Reject::LocalIndexOutOfBounds)?;
            }
            0x23 | 0x24 => {
                index(&mut reader, bounds.globals, Reject::GlobalIndexOutOfBounds)?;
            }
            0x28..=0x3E => {
                let align = reader.u32()?;
                reader.u32()?;
                if bounds.memories == 0 {
                    return Err(Reject::MemoryIndexOutOfBounds);
                }
                if align > MAX_ALIGN[usize::from(op - 0x28)].into() {
                    return Err(Reject::AlignmentTooLarge);
                }
            }
            0x3F | 0x40 => {
                if reader.byte()? != 0 || bounds.memories == 0 {
                    return Err(Reject::MemoryIndexOutOfBounds);
                }
            }
            0x41 => {
                reader.signed(32)?;
            }
            0x42 => {
                reader.signed(64)?;
            }
            _ => {}
        }
        instrs.push(Instr {
            op,
            arg,
            bytes: &body[start..reader.pos],
        });
    }
    reader.end().map_err(|_| Reject::MalformedFunctionBody)?;
    Ok(instrs)
}
