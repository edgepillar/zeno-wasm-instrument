//! The structural validator. Follows `validate.go` and the caps of
//! `plugins/wasm/limits.go`.
//!
//! It checks no types: operand types, block signatures and `call_indirect`
//! agreement are the engine's. The checks run in the order of the Go code, so
//! a module that breaks several rules is refused for the same one.

use alloc::{vec, vec::Vec};

use crate::{
    error::Reject,
    reader::{Bounds, I32, I64, Instr, Reader, instructions},
};

type Result<T> = core::result::Result<T, Reject>;

const MAX_CODE_SIZE: usize = 256 << 10;
pub(crate) const MAX_MEMORY_PAGES: u32 = 64;
const MAX_LOCALS_PER_FUNCTION: u64 = 8192;
const MAX_TOTAL_LOCALS: u64 = 1 << 20;
const MAX_TABLE_ENTRIES: u32 = 10_000;
const MAX_TYPE_PARAMS: usize = 1000;
const MAX_TOTAL_PARAMS: usize = 1 << 16;
const MAX_GLOBALS: u32 = 1024;
const MAX_DATA_SEGMENTS: u32 = 1024;
const MAX_FUNCTIONS: u32 = 8192;
const MAX_TOTAL_ELEMENT_ENTRIES: u64 = 16_384;
const MAX_TYPE_COUNT: u32 = 1024;
const MAX_EXPORT_NAME_LENGTH: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Signature<'a> {
    pub(crate) params: &'a [u8],
    pub(crate) result: Option<u8>,
}

const RUN: Signature<'_> = Signature {
    params: &[I32, I32],
    result: Some(I64),
};

fn host_function(name: &[u8]) -> Option<Signature<'static>> {
    let (params, result): (&[u8], _) = match name {
        b"storage_len" => (&[I32; 2], Some(I64)),
        b"storage_read" => (&[I32; 4], Some(I64)),
        b"abort" => (&[I32; 3], None),
        _ => return None,
    };
    Some(Signature { params, result })
}

/// One function body: its locals as written, their number, its instructions.
pub(crate) struct Body<'a> {
    pub(crate) locals: &'a [u8],
    pub(crate) declared: u64,
    pub(crate) instrs: Vec<Instr<'a>>,
}

/// A module that passed [`validate`].
pub struct Module<'a> {
    /// Each section's payload, by id.
    pub(crate) sections: [Option<&'a [u8]>; 12],
    pub(crate) types: Vec<Signature<'a>>,
    /// The type of every function, imports first.
    pub(crate) functions: Vec<u32>,
    pub(crate) imports: u32,
    pub(crate) memory: (u32, Option<u32>),
    pub(crate) bodies: Vec<Body<'a>>,
}

impl<'a> Module<'a> {
    pub(crate) fn signature(&self, function: u32) -> Signature<'a> {
        self.types[self.functions[function as usize] as usize]
    }

    /// Whether the labels of every `br_table` have one type, as Core 1.0 wants.
    ///
    /// wazero checks it under the executor's configuration. wasmparser, and wasmi
    /// with it, follows the later rule: after an instruction that never falls
    /// through, one table may name labels of different types.
    pub(crate) fn branch_tables_agree(&self) -> bool {
        let local = &self.functions[self.imports as usize..];
        self.bodies.iter().zip(local).all(|(body, type_index)| {
            let mut labels = vec![self.types[*type_index as usize].result];
            body.instrs.iter().all(|instr| {
                match instr.op {
                    0x02 | 0x04 => labels.push(instr.block_result()),
                    0x03 => labels.push(None),
                    0x0B => drop(labels.pop()),
                    0x0E => {
                        let mut targets =
                            instr.targets().map(|depth| labels.iter().rev().nth(depth));
                        let first = targets.next();
                        return targets.all(|label| Some(label) == first);
                    }
                    _ => {}
                }
                true
            })
        })
    }
}

/// The id and the payload of each section, in the order Core 1.0 wants.
pub(crate) fn sections_of(module: &[u8]) -> Result<Vec<(u8, &[u8])>> {
    let rest = module.strip_prefix(b"\0asm").ok_or(Reject::BadMagic)?;
    let rest = rest.strip_prefix(&[1, 0, 0, 0]).ok_or(Reject::BadVersion)?;
    let mut reader = Reader::new(rest);
    let mut sections: Vec<(u8, &[u8])> = Vec::new();
    while let Ok(id) = reader.byte() {
        let len = reader.u32().map_err(|reason| match reason {
            Reject::Truncated => Reject::TrailingBytes,
            other => other,
        })?;
        let payload = reader.rest().get(..len as usize).ok_or(Reject::Truncated)?;
        reader.pos += payload.len();
        match (id, sections.last()) {
            (0, _) => return Err(Reject::CustomSection),
            (12.., _) => return Err(Reject::UnknownSection),
            (_, Some((last, _))) if id == *last => return Err(Reject::DuplicateSection),
            (_, Some((last, _))) if id < *last => return Err(Reject::SectionOrder),
            _ => sections.push((id, payload)),
        }
    }
    Ok(sections)
}

/// What the later sections are checked against, filled section by section.
#[derive(Default)]
struct Seen<'a> {
    types: Vec<Signature<'a>>,
    functions: Vec<u32>,
    imports: u32,
    table_min: Option<u32>,
    memory: Option<(u32, Option<u32>)>,
    /// Whether each global is mutable.
    globals: Vec<bool>,
    memory_export: bool,
    run_export: bool,
    bodies: Option<Vec<Body<'a>>>,
}

/// Checks `source` against every rule of the executor that is not the engine's.
pub fn validate(source: &[u8]) -> Result<Module<'_>> {
    if source.len() > MAX_CODE_SIZE {
        return Err(Reject::ModuleTooLarge);
    }
    let sections = sections_of(source)?;
    let mut seen = Seen::default();
    // The required exports are checked where the export section belongs, so a
    // module without them is refused for that and not for a later section.
    let (before, after) = sections.split_at(sections.partition_point(|(id, _)| *id <= 7));
    for (id, payload) in before {
        seen.section(*id, Reader::new(payload))?;
    }
    if !(seen.memory_export && seen.run_export) {
        return Err(Reject::MissingExport);
    }
    for (id, payload) in after {
        seen.section(*id, Reader::new(payload))?;
    }

    // An export of the memory and of `run` were found, so both exist.
    let memory = seen.memory.ok_or(Reject::NotValidated)?;
    let bodies = seen.bodies.ok_or(Reject::FunctionCodeMismatch)?;
    let mut payloads = [None; 12];
    for (id, payload) in sections {
        payloads[usize::from(id)] = Some(payload);
    }
    Ok(Module {
        sections: payloads,
        types: seen.types,
        functions: seen.functions,
        imports: seen.imports,
        memory,
        bodies,
    })
}

impl<'a> Seen<'a> {
    fn section(&mut self, id: u8, mut reader: Reader<'a>) -> Result<()> {
        if id == 8 {
            return Err(Reject::StartSection);
        }
        let count = reader.count()?;
        match id {
            1 => self.types(count, &mut reader)?,
            2 => self.imports(count, &mut reader)?,
            3 => self.functions(count, &mut reader)?,
            4 => self.tables(count, &mut reader)?,
            5 => self.memories(count, &mut reader)?,
            6 => self.globals(count, &mut reader)?,
            7 => self.exports(count, &mut reader)?,
            9 => self.elements(count, &mut reader)?,
            10 => self.code(count, &mut reader)?,
            _ => self.data(count, &mut reader)?,
        }
        reader.end()
    }

    fn types(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        if count > MAX_TYPE_COUNT {
            return Err(Reject::TooManyTypes);
        }
        let mut total = 0;
        for _ in 0..count {
            if reader.byte()? != 0x60 {
                return Err(Reject::MalformedSection);
            }
            let params = reader.value_types()?;
            if params.len() > MAX_TYPE_PARAMS {
                return Err(Reject::TooManyParams);
            }
            total += params.len();
            if total > MAX_TOTAL_PARAMS {
                return Err(Reject::TotalParamsExceeded);
            }
            let results = reader.value_types()?;
            if results.len() > 1 {
                return Err(Reject::MultiValueResult);
            }
            self.types.push(Signature {
                params,
                result: results.first().copied(),
            });
        }
        Ok(())
    }

    fn imports(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        let mut names = Vec::new();
        for _ in 0..count {
            let module = reader.sized()?;
            let name = reader.sized()?;
            match reader.byte()? {
                0 => {}
                1..=3 => return Err(Reject::DisallowedImport),
                _ => return Err(Reject::MalformedSection),
            }
            let type_index = reader.u32()?;
            let wanted = host_function(name).ok_or(Reject::DisallowedImport)?;
            if module != b"env" || names.contains(&name) {
                return Err(Reject::DisallowedImport);
            }
            let found = self
                .types
                .get(type_index as usize)
                .ok_or(Reject::TypeIndexOutOfBounds)?;
            if *found != wanted {
                return Err(Reject::ImportSignature);
            }
            names.push(name);
            self.functions.push(type_index);
            self.imports += 1;
        }
        Ok(())
    }

    fn functions(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        if count > MAX_FUNCTIONS {
            return Err(Reject::TooManyFunctions);
        }
        for _ in 0..count {
            let type_index = reader.u32()?;
            if type_index as usize >= self.types.len() {
                return Err(Reject::TypeIndexOutOfBounds);
            }
            self.functions.push(type_index);
        }
        Ok(())
    }

    fn tables(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        if count > 1 {
            return Err(Reject::TooManyTables);
        }
        for _ in 0..count {
            if reader.byte()? != 0x70 {
                return Err(Reject::ReferenceType);
            }
            let (flags, min, max) = reader.limits()?;
            if flags > 1 {
                return Err(Reject::InvalidLimits);
            }
            if min > MAX_TABLE_ENTRIES {
                return Err(Reject::TableTooLarge);
            }
            if max.is_some_and(|max| max < min) {
                return Err(Reject::InvalidLimits);
            }
            self.table_min = Some(min);
        }
        Ok(())
    }

    fn memories(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        if count > 1 {
            return Err(Reject::TooManyMemories);
        }
        for _ in 0..count {
            let (flags, min, max) = reader.limits()?;
            match flags {
                0 | 1 => {}
                2 | 3 => return Err(Reject::SharedMemory),
                _ => return Err(Reject::InvalidLimits),
            }
            if min > MAX_MEMORY_PAGES {
                return Err(Reject::MemoryTooLarge);
            }
            if max.is_some_and(|max| max < min) {
                return Err(Reject::InvalidLimits);
            }
            self.memory = Some((min, max));
        }
        Ok(())
    }

    fn globals(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        if count > MAX_GLOBALS {
            return Err(Reject::TooManyGlobals);
        }
        for _ in 0..count {
            let value_type = reader.value_type()?;
            let mutable = match reader.byte()? {
                0 => false,
                1 => true,
                _ => return Err(Reject::InvalidMutability),
            };
            reader
                .constant(value_type)?
                .ok_or(Reject::NonConstantInitializer)?;
            self.globals.push(mutable);
        }
        Ok(())
    }

    fn exports(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        for _ in 0..count {
            let name = reader.sized()?;
            if name.len() > MAX_EXPORT_NAME_LENGTH {
                return Err(Reject::ExportNameTooLong);
            }
            let kind = reader.byte()?;
            let index = reader.u32()?;
            if name == b"_start" || name.starts_with(b"__zenon_") {
                return Err(Reject::ReservedExport);
            }
            match kind {
                0 => {
                    let type_index = self
                        .functions
                        .get(index as usize)
                        .ok_or(Reject::FunctionIndexOutOfBounds)?;
                    if name == b"run" {
                        if index < self.imports {
                            return Err(Reject::RunImported);
                        }
                        if self.types[*type_index as usize] != RUN {
                            return Err(Reject::RunSignature);
                        }
                        self.run_export = true;
                    }
                }
                1 if self.table_min.is_none() || index != 0 => {
                    return Err(Reject::TableIndexOutOfBounds);
                }
                1 => {}
                2 if self.memory.is_none() || index != 0 => {
                    return Err(Reject::MemoryIndexOutOfBounds);
                }
                2 => self.memory_export |= name == b"memory",
                3 => {
                    if *self
                        .globals
                        .get(index as usize)
                        .ok_or(Reject::GlobalIndexOutOfBounds)?
                    {
                        return Err(Reject::MutableGlobalExport);
                    }
                }
                _ => return Err(Reject::MalformedSection),
            }
        }
        Ok(())
    }

    fn elements(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        let mut total = 0;
        for _ in 0..count {
            match reader.byte()? {
                0 => {}
                1..=7 => return Err(Reject::BulkMemory),
                _ => return Err(Reject::MalformedSection),
            }
            let offset = reader
                .constant(I32)?
                .ok_or(Reject::NonConstantSegmentOffset)?;
            let entries = reader.count()?;
            total += u64::from(entries);
            if total > MAX_TOTAL_ELEMENT_ENTRIES {
                return Err(Reject::TotalElementEntriesExceeded);
            }
            for _ in 0..entries {
                if reader.u32()? as usize >= self.functions.len() {
                    return Err(Reject::FunctionIndexOutOfBounds);
                }
            }
            let table_min = self.table_min.ok_or(Reject::TableIndexOutOfBounds)?;
            if u64::from(offset as u32) + u64::from(entries) > table_min.into() {
                return Err(Reject::ElementSegmentOutOfBounds);
            }
        }
        Ok(())
    }

    fn code(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        let local = &self.functions[self.imports as usize..];
        if count as usize != local.len() {
            return Err(Reject::FunctionCodeMismatch);
        }
        let mut bodies = Vec::new();
        let mut total = 0;
        for type_index in local {
            let mut body = Reader::new(reader.sized()?);
            let bytes = body.rest();
            let params = self.types[*type_index as usize].params.len() as u64;
            let declared = declared_locals(&mut body, params)?;
            total += params + declared;
            if total > MAX_TOTAL_LOCALS {
                return Err(Reject::TotalLocalsExceeded);
            }
            let bounds = Bounds {
                types: self.types.len() as u32,
                functions: self.functions.len() as u32,
                tables: self.table_min.is_some().into(),
                memories: self.memory.is_some().into(),
                globals: self.globals.len() as u32,
                locals: (params + declared) as u32,
            };
            bodies.push(Body {
                locals: &bytes[..body.pos],
                declared,
                instrs: instructions(body.rest(), &bounds)?,
            });
        }
        self.bodies = Some(bodies);
        Ok(())
    }

    fn data(&mut self, count: u32, reader: &mut Reader<'a>) -> Result<()> {
        if count > MAX_DATA_SEGMENTS {
            return Err(Reject::TooManyDataSegments);
        }
        for _ in 0..count {
            match reader.byte()? {
                0 => {}
                1 | 2 => return Err(Reject::BulkMemory),
                _ => return Err(Reject::MalformedSection),
            }
            let offset = reader
                .constant(I32)?
                .ok_or(Reject::NonConstantSegmentOffset)?;
            let bytes = reader.sized()?;
            let (min, _) = self.memory.ok_or(Reject::MemoryIndexOutOfBounds)?;
            if u64::from(offset as u32) + bytes.len() as u64 > u64::from(min) * 65_536 {
                return Err(Reject::DataSegmentOutOfBounds);
            }
        }
        Ok(())
    }
}

/// Reads a body's locals and returns how many it declares. The cap counts the
/// parameters too, and is checked entry by entry so no count can overflow.
fn declared_locals(reader: &mut Reader<'_>, params: u64) -> Result<u64> {
    let mut declared = 0;
    for _ in 0..reader.count()? {
        let count = reader.u32()?;
        reader.value_type()?;
        declared += u64::from(count);
        if params + declared > MAX_LOCALS_PER_FUNCTION {
            return Err(Reject::TooManyLocals);
        }
    }
    Ok(declared)
}
