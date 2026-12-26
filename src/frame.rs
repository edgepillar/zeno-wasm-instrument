//! The size of a function's frame. Follows `frame.go`.

use alloc::{vec, vec::Vec};

use crate::{
    error::Reject,
    reader::Instr,
    validate::{Body, Module, Signature},
};

struct Block {
    height: u64,
    end_arity: u64,
    label_arity: u64,
    reachable: bool,
}

/// The operand stack of Core 1.0's validation algorithm, by height alone.
struct Operands {
    height: u64,
    max: u64,
    blocks: Vec<Block>,
}

impl Operands {
    fn top(&mut self) -> Result<&mut Block, Reject> {
        self.blocks.last_mut().ok_or(Reject::NotValidated)
    }

    /// Pops `pops` and pushes `pushes` operands. Unreachable code may pop what
    /// was never pushed, down to the height of its block.
    fn apply(&mut self, pops: u64, pushes: u64) -> Result<(), Reject> {
        let height = self.height;
        let block = self.top()?;
        let left = if pops <= height - block.height {
            height - pops
        } else if block.reachable {
            return Err(Reject::NotValidated);
        } else {
            block.height
        };
        self.height = left + pushes;
        self.max = self.max.max(self.height);
        Ok(())
    }

    /// Ends the reachable part of the block.
    fn diverge(&mut self) -> Result<(), Reject> {
        let block = self.top()?;
        block.reachable = false;
        self.height = block.height;
        Ok(())
    }
}

/// The parameters, the declared locals and the highest operand stack of the
/// body before instrumentation, unreachable code included.
pub(crate) fn slots(
    module: &Module<'_>,
    body: &Body<'_>,
    signature: Signature<'_>,
) -> Result<u64, Reject> {
    let arity = signature.result.is_some().into();
    let mut operands = Operands {
        height: 0,
        max: 0,
        blocks: vec![Block {
            height: 0,
            end_arity: arity,
            label_arity: arity,
            reachable: true,
        }],
    };
    for instr in &body.instrs {
        step(module, &mut operands, instr)?;
    }
    Ok(signature.params.len() as u64 + body.declared + operands.max)
}

fn step(module: &Module<'_>, operands: &mut Operands, instr: &Instr<'_>) -> Result<(), Reject> {
    let mut call = |signature: Signature<'_>| {
        operands.apply(
            signature.params.len() as u64,
            signature.result.is_some().into(),
        )
    };
    match instr.op {
        // unreachable, br, return
        0x00 | 0x0C | 0x0F => operands.diverge(),
        // br_table
        0x0E => {
            operands.apply(1, 0)?;
            operands.diverge()
        }
        // br_if reads the arity of the label it names, not of the innermost one
        0x0D => {
            operands.apply(1, 0)?;
            let depth = instr.arg as usize;
            let label = operands
                .blocks
                .iter()
                .rev()
                .nth(depth)
                .ok_or(Reject::NotValidated)?;
            let arity = label.label_arity;
            operands.apply(arity, arity)
        }
        // block, loop, if
        0x02..=0x04 => {
            if instr.op == 0x04 {
                operands.apply(1, 0)?;
            }
            let arity = instr.block_result().is_some().into();
            operands.blocks.push(Block {
                height: operands.height,
                end_arity: arity,
                label_arity: if instr.op == 0x03 { 0 } else { arity },
                reachable: true,
            });
            Ok(())
        }
        // else
        0x05 => {
            let block = operands.top()?;
            block.reachable = true;
            operands.height = block.height;
            Ok(())
        }
        // end: its result can be the highest point of the body
        0x0B => {
            let block = operands.blocks.pop().ok_or(Reject::NotValidated)?;
            operands.height = block.height + block.end_arity;
            operands.max = operands.max.max(operands.height);
            Ok(())
        }
        // call, call_indirect
        0x10 => call(module.signature(instr.arg)),
        0x11 => {
            operands.apply(1, 0)?;
            let signature = module.types[instr.arg as usize];
            operands.apply(
                signature.params.len() as u64,
                signature.result.is_some().into(),
            )
        }
        // nop
        0x01 => Ok(()),
        // drop, local.set, global.set
        0x1A | 0x21 | 0x24 => operands.apply(1, 0),
        // select
        0x1B => operands.apply(3, 1),
        // local.get, global.get, memory.size, the constants
        0x20 | 0x23 | 0x3F | 0x41 | 0x42 => operands.apply(0, 1),
        // local.tee, the loads, memory.grow, the unary operators and conversions
        0x22
        | 0x28..=0x35
        | 0x40
        | 0x45
        | 0x50
        | 0x67..=0x69
        | 0x79..=0x7B
        | 0xA7
        | 0xAC
        | 0xAD => operands.apply(1, 1),
        // the stores
        0x36..=0x3E => operands.apply(2, 0),
        // the comparisons and the binary operators
        0x46..=0x4F | 0x51..=0x5A | 0x6A..=0x78 | 0x7C..=0x8A => operands.apply(2, 1),
        _ => Err(Reject::NotValidated),
    }
}
