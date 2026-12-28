//! The modules both pipelines are compared on: the ones of the execution
//! vectors, generated ones and mutants of both, and hand-built ones at the edge
//! of each rule.

// Every program that includes this file uses a part of it.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

pub mod grid;
pub mod programs;

/// SplitMix64. `go/outcomes_test.go` has the same generator, so both sides
/// build the same mutants from a number.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// Every module of `execution-conformance-v1.json` once, with the
/// `CodeHash` beside it where the pipeline derives one.
pub fn vector_modules(json: &[u8]) -> Vec<(Vec<u8>, Option<String>)> {
    let file: serde_json::Value = serde_json::from_slice(json).expect("the vectors are JSON");
    let mut modules: Vec<(Vec<u8>, Option<String>)> = Vec::new();
    for vector in file["vectors"].as_array().expect("a list of vectors") {
        let text = |name: &str| vector[name].as_str().filter(|text| !text.is_empty());
        let Some(module) = text("module_wasm_hex") else {
            continue;
        };
        let bytes = (0..module.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&module[at..at + 2], 16).expect("hex"))
            .collect::<Vec<_>>();
        // This upgrade is refused because its module derives the CodeHash the
        // contract already has, so the vector names the hash in its receipt only.
        let hash = if vector["id"] == "CV-UPGRADE-SAMEHASH-2" {
            vector["receipt"]["code_hash"].as_str()
        } else {
            text("instrumented_code_hash")
        };
        let hash = hash.map(str::to_owned);
        match modules.iter_mut().find(|(known, _)| *known == bytes) {
            Some((_, known)) => *known = known.take().or(hash),
            None => modules.push((bytes, hash)),
        }
    }
    modules
}

/// The modules of a file of `outcomes bases`: each behind its length.
pub fn read_bases(path: &str) -> Vec<Vec<u8>> {
    let file = std::fs::read(path).expect("read the bases");
    let mut rest = &file[..];
    let mut bases = Vec::new();
    while !rest.is_empty() {
        let (len, tail) = rest.split_at(4);
        let (module, tail) = tail.split_at(u32::from_be_bytes(len.try_into().unwrap()) as usize);
        bases.push(module.to_vec());
        rest = tail;
    }
    bases
}

/// One to three bytes of one base module replaced.
pub fn mutant(bases: &[Vec<u8>], number: u64) -> Vec<u8> {
    let mut random = Random(number);
    let mut module = bases[random.below(bases.len())].clone();
    for _ in 0..1 + random.below(3) {
        let at = random.below(module.len());
        module[at] = random.next() as u8;
    }
    module
}

const I32: u8 = 0x7F;
const I64: u8 = 0x7E;
const VOID: u8 = 0x40;
/// The type of an operand of unreachable code that nothing has fixed.
const UNKNOWN: u8 = 0;

fn alike(found: &[u8], wanted: &[u8]) -> bool {
    found
        .iter()
        .zip(wanted)
        .all(|(found, wanted)| *found == UNKNOWN || found == wanted)
}

#[derive(Clone, PartialEq)]
struct Type {
    params: Vec<u8>,
    result: Option<u8>,
}

fn put_u32(out: &mut Vec<u8>, mut value: usize) {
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

fn vector(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, items.len());
    out.extend(items.concat());
    out
}

fn number(value: usize) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, value);
    out
}

fn sized(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, bytes.len());
    out.extend_from_slice(bytes);
    out
}

fn value_type(random: &mut Random) -> u8 {
    if random.chance(50) { I32 } else { I64 }
}

struct Block {
    height: usize,
    end: Option<u8>,
    label: Option<u8>,
    unreachable: bool,
}

/// Writes one body of valid code. It tracks the operand types the way the
/// validation algorithm does, and pushes what an instruction needs when the
/// stack does not have it.
struct Body<'a> {
    random: &'a mut Random,
    out: Vec<u8>,
    stack: Vec<u8>,
    blocks: Vec<Block>,
    locals: Vec<u8>,
    globals: &'a [(u8, bool)],
    types: &'a [Type],
    functions: &'a [usize],
    table: bool,
    /// Whether unreachable code uses operands of unknown type wherever it may.
    unknown: bool,
    /// Set for a program: `programs.rs` writes its steps.
    program: Option<&'a programs::Program>,
}

impl Body<'_> {
    fn index(&mut self, op: u8, index: usize) {
        self.out.push(op);
        put_u32(&mut self.out, index);
    }

    fn constant(&mut self, value_type: u8) {
        let shift = self.random.below(64);
        let value = self.random.next() as i64 >> shift;
        self.out.push(if value_type == I32 { 0x41 } else { 0x42 });
        put_i64(
            &mut self.out,
            if value_type == I32 {
                value as i32 as i64
            } else {
                value
            },
        );
        self.stack.push(value_type);
    }

    /// Puts operands of these types on top: the ones that lie there, the
    /// unknown ones of unreachable code, or constants. Then takes them away.
    fn take(&mut self, wanted: &[u8]) {
        let block = self.blocks.last().unwrap();
        let known = (self.stack.len() - block.height).min(wanted.len());
        let bottom = block.unreachable && self.stack.len() == block.height + known;
        if alike(
            &self.stack[self.stack.len() - known..],
            &wanted[wanted.len() - known..],
        ) && (known == wanted.len() || bottom)
        {
            self.stack.truncate(self.stack.len() - known);
            return;
        }
        for value_type in wanted {
            if self.program.is_some() {
                self.operand(*value_type);
            } else {
                self.constant(*value_type);
            }
        }
        self.stack.truncate(self.stack.len() - wanted.len());
    }

    /// Whether to use an operand of unknown type: the code is unreachable, and
    /// nothing lies on the stack of its block or something unknown on top.
    fn takes_unknown(&mut self) -> bool {
        let block = self.blocks.last().unwrap();
        self.unknown
            && block.unreachable
            && self.stack[block.height..]
                .last()
                .is_none_or(|top| *top == UNKNOWN)
            && self.random.chance(70)
    }

    fn diverge(&mut self) {
        let block = self.blocks.last_mut().unwrap();
        block.unreachable = true;
        self.stack.truncate(block.height);
    }

    fn open(&mut self, op: u8) {
        let end = [None, None, Some(I32), Some(I64)][self.random.below(4)];
        if op == 0x04 {
            self.take(&[I32]);
        }
        self.out.extend_from_slice(&[op, end.unwrap_or(VOID)]);
        let label = if op == 0x03 { None } else { end };
        self.blocks.push(Block {
            height: self.stack.len(),
            end,
            label,
            unreachable: false,
        });
    }

    /// Leaves exactly the block's result on the stack, or nothing at all where
    /// the code is unreachable and may leave it out.
    fn settle(&mut self) {
        let block = self.blocks.last().unwrap();
        let (height, end, unreachable) = (block.height, block.end, block.unreachable);
        let result: &[u8] = end.as_slice();
        let left = &self.stack[height..];
        let fits =
            (left.len() == result.len() && alike(left, result)) || (unreachable && left.is_empty());
        if !fits {
            while self.stack.len() > height {
                let top = self.stack.pop().unwrap();
                if self.program.is_some() {
                    self.keep(top);
                } else {
                    self.out.push(0x1A);
                }
            }
            if !unreachable || self.random.chance(50) {
                for value_type in result {
                    self.constant(*value_type);
                }
            }
        }
        self.stack.truncate(height);
    }

    fn close(&mut self, op: u8) {
        self.settle();
        if op == 0x04 && (self.blocks.last().unwrap().end.is_some() || self.random.chance(50)) {
            self.out.push(0x05);
            self.blocks.last_mut().unwrap().unreachable = false;
            self.run(6);
            self.settle();
        }
        self.out.push(0x0B);
        let block = self.blocks.pop().unwrap();
        self.stack.extend(block.end);
    }

    fn run(&mut self, budget: usize) {
        for _ in 0..self.random.below(budget + 1) {
            if self.program.is_some() {
                self.program_step(budget);
            } else {
                self.step(budget);
            }
        }
    }

    fn step(&mut self, budget: usize) {
        let labels = self.blocks.len();
        match self.random.below(24) {
            0..=2 => {
                let value_type = value_type(self.random);
                self.constant(value_type);
            }
            3 | 4 if !self.locals.is_empty() => {
                let index = self.random.below(self.locals.len());
                let value_type = self.locals[index];
                let op = 0x20 + self.random.below(3) as u8;
                if op != 0x20 {
                    self.take(&[value_type]);
                }
                self.index(op, index);
                if op != 0x21 {
                    self.stack.push(value_type);
                }
            }
            5 if !self.globals.is_empty() => {
                let index = self.random.below(self.globals.len());
                let (value_type, mutable) = self.globals[index];
                if mutable && self.random.chance(50) {
                    self.take(&[value_type]);
                    self.index(0x24, index);
                } else {
                    self.index(0x23, index);
                    self.stack.push(value_type);
                }
            }
            6..=9 => {
                let (op, wanted, result) = operator(self.random);
                self.take(&wanted);
                self.out.push(op);
                self.stack.push(result);
            }
            10 | 11 => {
                const ALIGN: [usize; 23] = [
                    2, 3, 0, 0, 0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 2, 3, 0, 0, 0, 1, 0, 1, 2,
                ];
                let op = [
                    0x28, 0x29, 0x2C, 0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36,
                    0x37, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E,
                ][self.random.below(19)];
                let value = if matches!(op, 0x29 | 0x30..=0x35 | 0x37 | 0x3C..=0x3E) {
                    I64
                } else {
                    I32
                };
                if op < 0x36 {
                    self.take(&[I32]);
                    self.stack.push(value);
                } else {
                    self.take(&[I32, value]);
                }
                let align = self.random.below(ALIGN[op as usize - 0x28] + 1);
                self.index(op, align);
                let offset = self.random.next() as u32 >> self.random.below(32);
                put_u32(&mut self.out, offset as usize);
            }
            12 => {
                let grow = self.random.chance(60);
                if grow {
                    self.take(&[I32]);
                }
                self.out
                    .extend_from_slice(&[if grow { 0x40 } else { 0x3F }, 0]);
                self.stack.push(I32);
            }
            13 if self.takes_unknown() => {
                // The first operand is unknown, so the second one gives the type.
                self.constant(I32);
                self.out.push(0x1B);
                self.stack.pop();
                self.stack
                    .truncate(self.stack.len().max(self.blocks.last().unwrap().height + 1) - 1);
                let block = self.blocks.last().unwrap();
                if self.stack.len() == block.height {
                    self.stack.push(UNKNOWN);
                }
            }
            13 => {
                let value_type = value_type(self.random);
                self.take(&[value_type, value_type, I32]);
                self.out.push(0x1B);
                self.stack.push(value_type);
            }
            14 => {
                let value_type = value_type(self.random);
                self.take(&[value_type]);
                self.out.push(0x1A);
            }
            15 | 16 => {
                let indirect = self.table && self.random.chance(40);
                let callee = self.random.below(if indirect {
                    self.types.len()
                } else {
                    self.functions.len()
                });
                let Type { params, result } = self.types[if indirect {
                    callee
                } else {
                    self.functions[callee]
                }]
                .clone();
                let mut wanted = params;
                if indirect {
                    wanted.push(I32);
                }
                self.take(&wanted);
                self.index(if indirect { 0x11 } else { 0x10 }, callee);
                if indirect {
                    self.out.push(0);
                }
                self.stack.extend(result);
            }
            17 | 18 if labels < 12 => {
                let op = 0x02 + self.random.below(3) as u8;
                self.open(op);
                self.run(budget.saturating_sub(2));
                self.close(op);
            }
            19 | 20 => {
                let depth = self.random.below(labels);
                let label = self.blocks[labels - 1 - depth].label;
                let conditional = self.random.chance(70);
                let wanted: Vec<u8> = label
                    .into_iter()
                    .chain(conditional.then_some(I32))
                    .collect();
                self.take(&wanted);
                self.index(if conditional { 0x0D } else { 0x0C }, depth);
                if conditional {
                    self.stack.extend(label)
                } else {
                    self.diverge()
                }
            }
            21 => {
                let label = self.blocks[self.random.below(labels)].label;
                // An operand of unknown type fits labels of different types.
                let unknown = self.takes_unknown();
                let alike: Vec<usize> = (0..labels)
                    .filter(|depth| {
                        let other = self.blocks[labels - 1 - depth].label;
                        other == label || (unknown && other.is_some() == label.is_some())
                    })
                    .collect();
                let wanted: Vec<u8> = label.into_iter().chain([I32]).collect();
                if unknown {
                    self.constant(I32);
                } else {
                    self.take(&wanted);
                }
                let targets = if self.random.chance(5) {
                    200
                } else {
                    self.random.below(6)
                };
                self.index(0x0E, targets);
                for _ in 0..=targets {
                    let depth = alike[self.random.below(alike.len())];
                    put_u32(&mut self.out, depth);
                }
                self.diverge();
            }
            22 if self.random.chance(40) => {
                let result = self.blocks[0].end;
                self.take(result.as_slice());
                self.out.push(0x0F);
                self.diverge();
            }
            22 if self.random.chance(30) => {
                self.out.push(0x00);
                self.diverge();
            }
            _ => self.out.push(0x01),
        }
    }
}

/// A comparison, a unary or binary operator or a conversion.
fn operator(random: &mut Random) -> (u8, Vec<u8>, u8) {
    let ops: Vec<u8> = [0x45..=0x5A, 0x67..=0x8A, 0xA7..=0xA7, 0xAC..=0xAD]
        .into_iter()
        .flatten()
        .collect();
    let op = ops[random.below(ops.len())];
    let (wanted, result) = signature(op);
    (op, wanted, result)
}

/// The operands and the result of an operator.
fn signature(op: u8) -> (Vec<u8>, u8) {
    match op {
        0x45 => (vec![I32], I32),
        0x46..=0x4F => (vec![I32; 2], I32),
        0x50 | 0xA7 => (vec![I64], I32),
        0x51..=0x5A => (vec![I64; 2], I32),
        0x67..=0x69 => (vec![I32], I32),
        0x6A..=0x78 => (vec![I32; 2], I32),
        0x79..=0x7B => (vec![I64], I64),
        0x7C..=0x8A => (vec![I64; 2], I64),
        _ => (vec![I32], I64),
    }
}

/// The sections of a small module that is deployed, by id.
fn smallest() -> BTreeMap<u8, Vec<u8>> {
    BTreeMap::from([
        (1, vec![1, 0x60, 2, I32, I32, 1, I64]),
        (3, vec![1, 0]),
        (5, vec![1, 0, 1]),
        (7, b"\x02\x06memory\x02\x00\x03run\x00\x00".to_vec()),
        (10, vec![1, 4, 0, 0x42, 0, 0x0B]),
    ])
}

fn assemble(sections: &BTreeMap<u8, Vec<u8>>) -> Vec<u8> {
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    for (id, payload) in sections {
        module.push(*id);
        module.extend(sized(payload));
    }
    module
}

/// The smallest module with a `br_table` in unreachable code whose labels have
/// different types:
///
/// ```text
/// block (result i32)
///   block (result i64) unreachable (br_table 0 1) end
///   i32.wrap_i64
/// end
/// i64.extend_i32_s
/// ```
pub fn mixed_branch_table() -> Vec<u8> {
    let code = [
        0x02, I32, 0x02, I64, 0x00, 0x0E, 1, 0, 1, 0x0B, 0xA7, 0x0B, 0xAC, 0x0B,
    ];
    let mut sections = smallest();
    sections.insert(10, [vec![1], sized(&[&[0], &code[..]].concat())].concat());
    assemble(&sections)
}

/// A `br_table` with this many targets beside the default.
fn wide_branch_table(targets: usize) -> Vec<u8> {
    let table = [vec![0x0E], number(targets), vec![0; targets + 1]].concat();
    let code = [
        &[0, 0x02, VOID, 0x20, 0],
        &table[..],
        &[0x0B, 0x42, 0, 0x0B],
    ]
    .concat();
    let mut sections = smallest();
    sections.insert(10, vector(&[sized(&code)]));
    assemble(&sections)
}

/// A function with 1 000 parameters under this many export names.
fn wide_exports(names: usize) -> Vec<u8> {
    let wide = [&[0x60][..], &sized(&[I32; 1000]), &[1, I64]].concat();
    let exports: Vec<_> = [
        [sized(b"memory"), vec![2, 0]].concat(),
        [sized(b"run"), vec![0, 0]].concat(),
    ]
    .into_iter()
    .chain((0..names).map(|name| [sized(name.to_string().as_bytes()), vec![0, 1]].concat()))
    .collect();
    let body = sized(&[0, 0x42, 0, 0x0B]);
    let mut sections = smallest();
    sections.insert(1, vector(&[vec![0x60, 2, I32, I32, 1, I64], wide]));
    sections.insert(3, vec![2, 0, 1]);
    sections.insert(7, vector(&exports));
    sections.insert(10, vector(&[body.clone(), body]));
    assemble(&sections)
}

/// Modules Go deploys and wasmi refuses, each one step above a limit of its
/// validator that no rule of the executor covers: 131 072 targets of one
/// `br_table`, and 999 998 for the sum over all imports and exports of
/// 2 + parameters + results of a function and 1 of anything else.
pub fn refused_by_wasmi() -> Vec<Vec<u8>> {
    vec![wide_branch_table(131_073), wide_exports(997)]
}

/// Modules at the edge of one rule each, which a random change seldom hits.
pub fn edges() -> Vec<Vec<u8>> {
    let mut modules = vec![assemble(&smallest())];
    let mut with = |changes: &[(u8, Vec<u8>)]| {
        let mut sections = smallest();
        sections.extend(changes.iter().cloned());
        modules.push(assemble(&sections));
    };

    // Table and memory limits, by their flags and their order, and a second one.
    for flags in 0..=8 {
        for (min, max) in [(1, 1), (2, 1), (1, 70)] {
            with(&[(4, vec![1, 0x70, flags, min, max])]);
            with(&[(5, vec![1, flags, min, max])]);
        }
        with(&[(4, vec![1, 0x70, flags, 1])]);
        with(&[(5, vec![1, flags, 1])]);
    }
    for pages in [63, 64, 65] {
        with(&[(5, vec![1, 0, pages])]);
        with(&[(5, vec![1, 1, 1, pages])]);
    }
    with(&[(4, vec![2, 0x70, 0, 1, 0x70, 0, 1])]);
    with(&[(4, vec![0])]);
    with(&[(4, vec![1, 0x6F, 0, 1])]);
    with(&[(5, vec![2, 0, 1, 0, 1])]);
    with(&[(5, vec![0])]);

    // Value types, results and forms of a function type.
    for value_type in [0x40, 0x6F, 0x70, 0x7B, 0x7C, 0x7D, I64, I32, 0x7A, 0x80] {
        with(&[(
            1,
            vec![2, 0x60, 2, I32, I32, 1, I64, 0x60, 1, value_type, 0],
        )]);
        with(&[(6, vec![1, value_type, 0, 0x42, 0, 0x0B])]);
        with(&[(10, vec![1, 6, 1, 1, value_type, 0x42, 0, 0x0B])]);
        with(&[(10, vec![1, 7, 0, 0x02, value_type, 0x0B, 0x42, 0, 0x0B])]);
        with(&[(
            10,
            vec![1, 9, 0, 0x02, value_type, 0x41, 0, 0x0B, 0x42, 0, 0x0B],
        )]);
    }
    with(&[(1, vec![2, 0x60, 2, I32, I32, 1, I64, 0x60, 0, 2, I32, I32])]);
    with(&[(1, vec![2, 0x60, 2, I32, I32, 1, I64, 0x61, 0, 0])]);

    // Segments by their flags, at their bounds and with other offsets.
    for flags in 0..=9 {
        with(&[
            (4, vec![1, 0x70, 0, 1]),
            (9, vec![1, flags, 0x41, 0, 0x0B, 1, 0]),
        ]);
        with(&[(11, vec![1, flags, 0x41, 0, 0x0B, 1, 0])]);
    }
    for (op, end) in [(0x42, 0x0B), (0x23, 0x0B), (0x41, 0x01)] {
        with(&[(4, vec![1, 0x70, 0, 1]), (9, vec![1, 0, op, 0, end, 1, 0])]);
        with(&[(11, vec![1, 0, op, 0, end, 1, 0])]);
        with(&[(6, vec![1, I32, 0, op, 0, end])]);
        with(&[(6, vec![1, I64, 2, op, 0, end])]);
    }
    for (offset, entries) in [(0, 1), (1, 0), (1, 1), (2, 0), (0x7F, 0)] {
        let items = [vec![entries], vec![0; entries.into()]].concat();
        with(&[
            (4, vec![1, 0x70, 0, 1]),
            (9, [vec![1, 0, 0x41, offset, 0x0B], items].concat()),
        ]);
    }
    with(&[(9, vec![1, 0, 0x41, 0, 0x0B, 0])]);
    for len in [1, 2] {
        let last = [
            vec![1, 0, 0x41, 0xFF, 0xFF, 0x03, 0x0B, len],
            vec![0; len.into()],
        ]
        .concat();
        with(&[(11, last)]);
    }

    // Integers at the limits of their width, and in longer forms than needed.
    let body = |code: &[u8]| {
        let body = [&[0], code, &[0x42, 0, 0x0B]].concat();
        (10, [vec![1], sized(&body)].concat())
    };
    for last in 0..=0x7F {
        for len in 2..=6 {
            for fill in [0x80, 0xFF] {
                let integer = [vec![fill; len - 1], vec![last]].concat();
                with(&[body(&[&[0x41], &integer[..], &[0x1A]].concat())]);
                with(&[body(&[&[0x20], &integer[..], &[0x1A]].concat())]);
            }
        }
        for len in 9..=11 {
            for fill in [0x80, 0xFF] {
                let integer = [vec![fill; len - 1], vec![last]].concat();
                with(&[body(&[&[0x42], &integer[..], &[0x1A]].concat())]);
            }
        }
    }

    // Every load and store at every alignment, every opcode, and the prefixes.
    for op in 0x28..=0x3E {
        for align in 0..=4 {
            with(&[body(&[0x00, op, align, 0])]);
        }
    }
    for op in 0..=0xFF {
        with(&[body(&[0x00, op])]);
        with(&[body(&[0x00, op, 0, 0])]);
    }
    for sub in 0..=20 {
        with(&[body(&[0x00, 0xFC, sub])]);
    }
    for label in 0..=2 {
        with(&[body(&[0x02, VOID, 0x41, 0, 0x0D, label, 0x0B])]);
        with(&[body(&[0x02, VOID, 0x41, 0, 0x0E, 1, 0, label, 0x0B])]);
        with(&[body(&[0x02, VOID, 0x41, 0, 0x0E, 1, label, 0, 0x0B])]);
    }

    modules.push(mixed_branch_table());
    let mut with = |changes: &[(u8, Vec<u8>)]| {
        let mut sections = smallest();
        sections.extend(changes.iter().cloned());
        modules.push(assemble(&sections));
    };

    // Exports: the reserved names, each kind, and none.
    let exports = |last: &[u8]| {
        (
            7,
            [&b"\x03\x06memory\x02\x00\x03run\x00\x00"[..], last].concat(),
        )
    };
    for name in ["_start", "_star", "__zenon_", "__zenon", "__zenon_x"] {
        with(&[exports(&[&sized(name.as_bytes())[..], &[0, 0]].concat())]);
    }
    for kind in 0..=4 {
        for index in 0..=1 {
            with(&[exports(&[1, b'x', kind, index])]);
            for mutable in 0..=2 {
                let (table, global) = (vec![1, 0x70, 0, 1], vec![1, I32, mutable, 0x41, 0, 0x0B]);
                with(&[(4, table), (6, global), exports(&[1, b'x', kind, index])]);
            }
        }
    }
    with(&[(7, b"\x02\x06memorx\x02\x00\x03run\x00\x00".to_vec())]);
    for later in [(8, vec![0]), (9, vec![1]), (11, vec![9])] {
        with(&[(7, vec![0]), later.clone()]);
        with(&[later]);
    }
    let no_run = (7, b"\x01\x06memory\x02\x00".to_vec());
    with(&[no_run.clone(), (3, vec![0]), (10, vec![0])]);
    with(&[no_run, (3, vec![0]), (10, vec![1])]);

    // Imports: each function, twice, with another type, module or kind.
    let host = |module: &str, name: &str, kind: u8, index: u8| {
        [
            sized(module.as_bytes()),
            sized(name.as_bytes()),
            vec![kind, index],
        ]
        .concat()
    };
    let types = vec![
        4, 0x60, 2, I32, I32, 1, I64, 0x60, 4, I32, I32, I32, I32, 1, I64, 0x60, 3, I32, I32, I32,
        0, 0x60, 0, 0,
    ];
    for name in ["storage_len", "storage_read", "abort", "storage"] {
        for index in 0..=4 {
            with(&[
                (1, types.clone()),
                (2, vector(&[host("env", name, 0, index)])),
            ]);
        }
        for kind in 1..=4 {
            with(&[(2, vector(&[host("env", name, kind, 0)]))]);
        }
        with(&[(2, vector(&[host("env2", name, 0, 0)]))]);
    }
    let run_is = |index: u8| {
        (
            7,
            [&b"\x02\x06memory\x02\x00\x03run\x00"[..], &[index]].concat(),
        )
    };
    for run in 0..=2 {
        with(&[
            (2, vector(&[host("env", "storage_len", 0, 0)])),
            run_is(run),
        ]);
    }
    with(&[
        (2, vector(&vec![host("env", "storage_len", 0, 0); 2])),
        run_is(2),
    ]);

    // Counts that do not match, and a section with a byte too many or too few.
    for id in [1, 3, 5, 7, 10] {
        let payload = &smallest()[&id];
        with(&[(id, payload[..payload.len() - 1].to_vec())]);
        with(&[(id, [payload.clone(), vec![0]].concat())]);
        let mut one_more = payload.clone();
        one_more[0] += 1;
        with(&[(id, one_more)]);
        with(&[(id, Vec::new())]);
    }

    // The size of the whole module: 256 KiB, and one byte more.
    for len in [262_144, 262_145] {
        let data = |bytes: usize| {
            (
                11,
                [vec![1, 0, 0x41, 0, 0x0B], sized(&vec![0; bytes])].concat(),
            )
        };
        let mut sections = smallest();
        sections.extend([(5, vec![1, 0, 8]), data(200_000)]);
        let rest = assemble(&sections).len() - 200_000;
        sections.extend([data(len - rest)]);
        modules.push(assemble(&sections));
    }

    // The size after instrumentation: 1 MiB, and a few bytes more.
    for nops in [521, 522] {
        let code = [
            vec![0x00],
            vec![0x0F; 116_420],
            vec![0x01; nops],
            vec![0x0B],
        ]
        .concat();
        let mut sections = smallest();
        sections.insert(10, vector(&[sized(&[vec![0], code].concat())]));
        modules.push(assemble(&sections));
    }

    // The parameters and locals of the whole module: 2^20, and one more.
    for last in [8190, 8191] {
        let bodies: Vec<_> = (0..128)
            .map(|index| if index == 127 { last } else { 8192 })
            .map(|locals| sized(&[&[1][..], &number(locals), &[I32, 0x0B]].concat()))
            .chain([sized(&[0, 0x42, 0, 0x0B])])
            .collect();
        let mut sections = smallest();
        sections.insert(1, vec![2, 0x60, 2, I32, I32, 1, I64, 0x60, 0, 0]);
        sections.insert(3, [number(129), vec![1; 128], vec![0]].concat());
        sections.insert(7, b"\x02\x06memory\x02\x00\x03run\x00\x80\x01".to_vec());
        sections.insert(10, vector(&bodies));
        modules.push(assemble(&sections));
    }
    modules.push(wide_branch_table(131_072));
    modules.push(wide_exports(996));

    let mut with = |changes: &[(u8, Vec<u8>)]| {
        let mut sections = smallest();
        sections.extend(changes.iter().cloned());
        modules.push(assemble(&sections));
    };
    let body = |code: &[u8]| {
        let body = [&[0], code, &[0x42, 0, 0x0B]].concat();
        (10, vector(&[sized(&body)]))
    };

    // Every index at the last thing there is, and one behind it.
    let table = || (4, vec![1, 0x70, 0, 1]);
    for index in 0..=3 {
        with(&[(3, vec![1, index])]);
        with(&[table(), (9, vec![1, 0, 0x41, 0, 0x0B, 1, index])]);
        with(&[body(&[0x41, 0, 0x41, 0, 0x10, index, 0x1A])]);
        with(&[
            table(),
            body(&[0x41, 0, 0x41, 0, 0x41, 0, 0x11, index, 0, 0x1A]),
        ]);
        for op in [0x23, 0x20] {
            let global = (6, vec![1, I32, 1, 0x41, 0, 0x0B]);
            with(&[global.clone(), body(&[op, index, 0x1A])]);
            with(&[global, body(&[0x41, 0, op + 1, index])]);
        }
    }

    // The integers of constant expressions, in longer forms than needed.
    for last in 0..=0x7F {
        for fill in [0x80, 0xFF] {
            let integer = |len: usize| [vec![fill; len - 1], vec![last]].concat();
            for len in [5, 6] {
                let offset = [&[0, 0x41], &integer(len)[..], &[0x0B]].concat();
                with(&[(6, [&[1, I32, 0], &offset[1..]].concat())]);
                with(&[(11, [&[1], &offset[..], &[0]].concat())]);
                with(&[table(), (9, [&[1], &offset[..], &[0]].concat())]);
            }
            for len in [9, 10, 11] {
                with(&[(6, [&[1, I64, 0, 0x42], &integer(len)[..], &[0x0B]].concat())]);
            }
        }
    }

    // Two functions, one of which has a `br_table` with labels of different types.
    let mixed = [
        0, 0x02, I32, 0x02, I64, 0x00, 0x0E, 1, 0, 1, 0x0B, 0xA7, 0x0B, 0xAC, 0x0B,
    ];
    let plain = [0, 0x42, 0, 0x0B];
    for bodies in [
        [sized(&mixed), sized(&plain)],
        [sized(&plain), sized(&mixed)],
    ] {
        with(&[(3, vec![2, 0, 0]), (10, vector(&bodies))]);
    }

    // What stands around the sections.
    let small = assemble(&smallest());
    for end in 1..small.len() {
        modules.push(small[..end].to_vec());
    }
    for tail in [
        &[0, 0][..],
        &[12, 0],
        &[10, 0],
        &[9, 0],
        &[11],
        &[11, 0x80],
        &[11, 0x80, 0],
        &[11, 5, 0],
    ] {
        modules.push([&small[..], tail].concat());
    }
    modules
}

/// A module both pipelines should deploy.
pub fn generated(number: u64) -> Vec<u8> {
    module(&mut Random(!number), false)
}

/// A small module whose unreachable code uses operands of unknown type. The two
/// engines have to agree on whether it is valid.
pub fn unknown(number: u64) -> Vec<u8> {
    module(&mut Random(!number), true)
}

fn module(random: &mut Random, unknown: bool) -> Vec<u8> {
    let run = Type {
        params: vec![I32; 2],
        result: Some(I64),
    };
    let hosts = [
        ("storage_len", run.clone()),
        (
            "storage_read",
            Type {
                params: vec![I32; 4],
                result: Some(I64),
            },
        ),
        (
            "abort",
            Type {
                params: vec![I32; 3],
                result: None,
            },
        ),
    ];
    // One module in eight is wide, so that counts and indices cross 127.
    let wide = !unknown && random.chance(12);
    let mut types: Vec<Type> = hosts.iter().map(|(_, host)| host.clone()).collect();
    for _ in 0..if wide {
        115 + random.below(15)
    } else {
        random.below(5)
    } {
        let params = (0..random.below(6)).map(|_| value_type(random)).collect();
        let result = random.chance(60).then(|| value_type(random));
        types.push(Type { params, result });
    }

    let mut order: Vec<usize> = (0..3).collect();
    order.rotate_left(random.below(3));
    let imported: Vec<usize> = order.into_iter().filter(|_| random.chance(50)).collect();
    let local = if wide {
        110 + random.below(25)
    } else {
        1 + random.below(if unknown { 1 } else { 5 })
    };
    let mut functions = imported.clone();
    functions.extend((0..local).map(|_| random.below(types.len())));
    let run_index = imported.len() + random.below(local);
    functions[run_index] = 0;

    let table = random.chance(60).then(|| 1 + random.below(300));
    let globals: Vec<(u8, bool)> = (0..if wide {
        120 + random.below(12)
    } else {
        random.below(5)
    })
        .map(|_| (value_type(random), random.chance(60)))
        .collect();
    let min_pages = random.below(4);
    let max_pages = random
        .chance(60)
        .then(|| min_pages + [random.below(3), random.below(65_000)][random.below(2)]);

    let mut module = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id: u8, payload: Vec<u8>| {
        module.push(id);
        module.extend(sized(&payload));
    };
    let entries: Vec<_> = types
        .iter()
        .map(|ty| [vec![0x60], sized(&ty.params), sized(ty.result.as_slice())].concat())
        .collect();
    section(1, vector(&entries));
    let entries: Vec<_> = imported
        .iter()
        .map(|host| {
            [
                sized(b"env"),
                sized(hosts[*host].0.as_bytes()),
                vec![0],
                number(*host),
            ]
            .concat()
        })
        .collect();
    if !entries.is_empty() || random.chance(20) {
        section(2, vector(&entries));
    }
    let entries: Vec<_> = functions[imported.len()..]
        .iter()
        .map(|ty| number(*ty))
        .collect();
    section(3, vector(&entries));
    if let Some(min) = table {
        let limits = if random.chance(50) {
            [vec![0], number(min)].concat()
        } else {
            [vec![1], number(min), number(min + random.below(9))].concat()
        };
        section(4, vector(&[[vec![0x70], limits].concat()]));
    }
    let limits = match max_pages {
        None => [vec![0], number(min_pages)].concat(),
        Some(max) => [vec![1], number(min_pages), number(max)].concat(),
    };
    section(5, vector(&[limits]));
    if !globals.is_empty() || random.chance(20) {
        let entries: Vec<_> = globals
            .iter()
            .map(|(value_type, mutable)| {
                let mut out = vec![
                    *value_type,
                    u8::from(*mutable),
                    if *value_type == I32 { 0x41 } else { 0x42 },
                ];
                let value = random.next() as i64 >> random.below(64);
                put_i64(
                    &mut out,
                    if *value_type == I32 {
                        value as i32 as i64
                    } else {
                        value
                    },
                );
                out.push(0x0B);
                out
            })
            .collect();
        section(6, vector(&entries));
    }
    let mut names = BTreeSet::from(["memory".to_owned(), "run".to_owned()]);
    let mut entries = vec![
        [sized(b"memory"), vec![2, 0]].concat(),
        [sized(b"run"), vec![0], number(run_index)].concat(),
    ];
    for _ in 0..if wide {
        120 + random.below(10)
    } else {
        random.below(3)
    } {
        let name = format!("f{}", random.below(1000));
        if names.insert(name.clone()) {
            entries.push(
                [
                    sized(name.as_bytes()),
                    vec![0],
                    number(random.below(functions.len())),
                ]
                .concat(),
            );
        }
    }
    section(7, vector(&entries));
    let offset = |value: usize| {
        let mut out = vec![0, 0x41];
        put_i64(&mut out, value as i64);
        out.push(0x0B);
        out
    };
    if let Some(min) = table {
        let entries: Vec<_> = (0..random.below(3))
            .map(|_| {
                let at = random.below(min);
                let items: Vec<_> = (0..random.below((min - at).min(4) + 1))
                    .map(|_| number(random.below(functions.len())))
                    .collect();
                [offset(at), vector(&items)].concat()
            })
            .collect();
        section(9, vector(&entries));
    }
    let mut bodies = Vec::new();
    for function in &functions[imported.len()..] {
        let ty = &types[*function];
        let mut locals = ty.params.clone();
        let mut groups = Vec::new();
        for _ in 0..random.below(4) {
            let count = if random.chance(3) {
                random.below(2000)
            } else {
                random.below(5)
            };
            let value_type = value_type(random);
            groups.push([number(count), vec![value_type]].concat());
            locals.extend(vec![value_type; count]);
        }
        let mut body = Body {
            out: vector(&groups),
            stack: Vec::new(),
            blocks: vec![Block {
                height: 0,
                end: ty.result,
                label: ty.result,
                unreachable: false,
            }],
            locals,
            globals: &globals,
            types: &types,
            functions: &functions,
            table: table.is_some(),
            unknown,
            program: None,
            random: &mut *random,
        };
        if unknown && body.random.chance(60) {
            body.out.push(0x00);
            body.diverge();
        }
        body.run(if wide { 4 } else { 40 });
        body.close(0x02);
        bodies.push(sized(&body.out));
    }
    section(10, vector(&bodies));
    if min_pages > 0 {
        let entries: Vec<_> = (0..random.below(3))
            .map(|_| {
                let bytes: Vec<u8> = (0..random.below(40)).map(|_| random.next() as u8).collect();
                [offset(random.below(min_pages * 65_536 - 40)), sized(&bytes)].concat()
            })
            .collect();
        section(11, vector(&entries));
    }
    module
}
