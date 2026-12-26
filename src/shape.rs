//! What a call pays for before its module loads. Follows `ShapeOf` of
//! `instrument.go`.

use crate::{
    error::Reject,
    instrument::{GLOBALS, HELPERS},
    reader::{I32, Reader},
    validate::sections_of,
};

/// The counts of a deployed module, without what the instrumenter added.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// The length of the instrumented module.
    pub instrumented_bytes: u32,
    pub globals: u32,
    pub functions: u32,
    pub data_segments: u32,
    /// The function indices of all element segments together.
    pub element_entries: u32,
    /// The declared minimum of the table.
    pub table_entries: u32,
}

impl Shape {
    /// Reads the shape of a module the instrumenter wrote.
    pub fn of(instrumented: &[u8]) -> Result<Self, Reject> {
        let mut shape = Self {
            instrumented_bytes: u32::try_from(instrumented.len())
                .map_err(|_| Reject::NotValidated)?,
            ..Self::default()
        };
        let without = |count: u32, added| count.checked_sub(added).ok_or(Reject::NotValidated);
        let (mut functions, mut globals) = (None, None);
        for (id, payload) in sections_of(instrumented)? {
            let mut reader = Reader::new(payload);
            let count = reader.count()?;
            match id {
                3 => functions = Some(without(count, HELPERS)?),
                4 if count != 0 => {
                    reader.byte()?;
                    shape.table_entries = reader.limits()?.1;
                }
                6 => globals = Some(without(count, GLOBALS)?),
                9 => {
                    for _ in 0..count {
                        if reader.byte()? != 0 {
                            return Err(Reject::NotValidated);
                        }
                        reader.constant(I32)?.ok_or(Reject::NotValidated)?;
                        let entries = reader.count()?;
                        for _ in 0..entries {
                            reader.u32()?;
                        }
                        // Each entry is a byte of the section at least.
                        shape.element_entries += entries;
                    }
                    reader.end()?;
                }
                11 => shape.data_segments = count,
                _ => {}
            }
        }
        shape.functions = functions.ok_or(Reject::NotValidated)?;
        shape.globals = globals.ok_or(Reject::NotValidated)?;
        Ok(shape)
    }
}
