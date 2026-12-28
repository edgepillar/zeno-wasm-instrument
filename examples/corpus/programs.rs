//! Modules that run to their end and return their whole memory, for a comparison
//! of what the engines compute. A random module of `mod.rs` mostly traps at its
//! first load. In a program an address stays where the data is, a divisor is odd,
//! a call finds its function, and every loop and call takes from a count that
//! ends the program. Operands come from numbers at which an operation can go
//! wrong, and a value that nothing uses goes into one of two sums. Each of these
//! has an exception now and then, so some programs trap as well.

use super::*;

/// What the bodies of a program share. The globals and locals named here are used
/// by nothing else.
pub struct Program {
    /// Globals: what is left of the count, and the two sums of unused values.
    count: usize,
    sums: [usize; 2],
    /// An i32 and an i64 behind the other locals of a body.
    scratch: [usize; 2],
    /// How many functions are imported. The type of each has its own number.
    hosts: usize,
    /// The function in each entry of the table.
    entries: Vec<usize>,
}

/// Where the data of a program is. Most addresses are cut to `ADDRESS` and have
/// an offset of up to 63.
const DATA: usize = 0x500;
const ADDRESS: i64 = 0x3FF;
/// Where `run` writes the globals to.
const GLOBALS: i64 = 0x9000;

/// A number at which an operation can go wrong.
pub fn edge(random: &mut Random) -> i64 {
    const NEAR: [i64; 16] = [
        0,
        0,
        0x20,
        0x40,
        0x80,
        0x100,
        0x8000,
        0x1_0000,
        0x8000_0000,
        0x8000_0000,
        0x1_0000_0000,
        i64::MIN,
        i64::MIN,
        i64::MIN,
        0x5555_5555_5555_5555,
        0x0123_4567_89AB_CDEF,
    ];
    let value = NEAR[random.below(NEAR.len())].wrapping_add(random.below(3) as i64 - 1);
    if random.chance(20) {
        value.wrapping_neg()
    } else {
        value
    }
}

fn i32_const(value: i64) -> Vec<u8> {
    let mut out = vec![0x41];
    put_i64(&mut out, value);
    out
}

impl Body<'_> {
    fn shared(&self) -> &Program {
        self.program.expect("only a program has these steps")
    }

    /// Writes a constant and leaves the operand types alone.
    fn plain(&mut self, value_type: u8, value: i64) {
        self.out.push(if value_type == I32 { 0x41 } else { 0x42 });
        let value = if value_type == I32 {
            (value as i32).into()
        } else {
            value
        };
        put_i64(&mut self.out, value);
    }

    /// Pushes a constant, as it is or by way of a local: engines have other code
    /// for an operand they know.
    fn number(&mut self, value_type: u8, value: i64) {
        self.plain(value_type, value);
        if self.random.chance(60) {
            let scratch = self.shared().scratch[usize::from(value_type == I64)];
            self.index(0x22, scratch);
            self.out.push(0x1A);
            self.index(0x20, scratch);
        }
        self.stack.push(value_type);
    }

    /// Pushes a value of this type from anywhere.
    pub(super) fn operand(&mut self, value_type: u8) {
        let locals: Vec<usize> = (0..self.locals.len())
            .filter(|index| self.locals[*index] == value_type)
            .collect();
        let globals: Vec<usize> = (0..self.globals.len())
            .filter(|index| self.globals[*index].0 == value_type)
            .collect();
        match self.random.below(10) {
            0..=3 if !locals.is_empty() => {
                let index = locals[self.random.below(locals.len())];
                self.index(0x20, index);
                self.stack.push(value_type);
            }
            4 if !globals.is_empty() => {
                let index = globals[self.random.below(globals.len())];
                self.index(0x23, index);
                self.stack.push(value_type);
            }
            5 | 6 => {
                let at = self.random.below(ADDRESS as usize + 1) as i64;
                self.plain(I32, at);
                self.out
                    .extend([if value_type == I32 { 0x28 } else { 0x29 }, 0, 0]);
                self.stack.push(value_type);
            }
            7 => {
                let value = self.random.next() as i64 >> self.random.below(64);
                self.number(value_type, value);
            }
            _ => {
                let value = edge(self.random);
                self.number(value_type, value);
            }
        }
    }

    /// Takes the value on top into the sum of its type.
    pub(super) fn keep(&mut self, value_type: u8) {
        let wide = usize::from(value_type == I64);
        let sum = self.shared().sums[wide];
        self.index(0x23, sum);
        self.out
            .extend([[0x41, 5, 0x77, 0x73], [0x42, 5, 0x89, 0x85]][wide]);
        self.index(0x24, sum);
    }

    /// Takes one from the count, and leaves the function when nothing is left.
    fn count_down(&mut self) {
        let count = self.shared().count;
        self.index(0x23, count);
        self.out.extend([0x45, 0x04, VOID]);
        if let Some(value_type) = self.blocks[0].end {
            self.plain(value_type, 0);
        }
        self.out.extend([0x0F, 0x0B]);
        self.index(0x23, count);
        self.out.extend([0x41, 1, 0x6B]);
        self.index(0x24, count);
    }

    /// Two operands of an operation. Some corners need both to fit.
    fn pair(&mut self, value_type: u8) {
        let least = if value_type == I32 {
            i32::MIN.into()
        } else {
            i64::MIN
        };
        let any = edge(self.random);
        let width = if value_type == I32 { 32 } else { 64 };
        let (left, right) = [
            (least, -1),
            (-1, least),
            (least, least),
            (!least, least),
            (least, !least),
            (!least, !least),
            (any, any),
            (any, 0),
            (any, 1),
            (any, -1),
            (any, width - 1),
            (any, width),
            (any, width + 1),
            (0, any),
        ][self.random.below(14)];
        self.number(value_type, left);
        self.number(value_type, right);
    }

    fn operation(&mut self) {
        let (op, wanted, result) = operator(self.random);
        match wanted[..] {
            [value_type, _] if self.random.chance(40) => self.pair(value_type),
            [value_type] if self.random.chance(40) => {
                let value = edge(self.random);
                self.number(value_type, value);
            }
            _ => {
                self.take(&wanted);
                self.stack.extend(&wanted);
            }
        }
        if matches!(op, 0x6D..=0x70 | 0x7F..=0x82) && self.random.chance(99) {
            // An odd divisor is not 0. It can still be -1.
            self.plain(wanted[0], 1);
            self.out.push(if op < 0x7F { 0x72 } else { 0x84 });
        }
        self.stack.truncate(self.stack.len() - wanted.len());
        self.out.push(op);
        self.stack.push(result);
    }

    /// Puts the address on top where the data is.
    fn address(&mut self) {
        if self.random.chance(1) {
            // Where the memory may end, so that the last bytes may just fit.
            self.out.push(0x1A);
            let pages = 1 + self.random.below(4) as i64;
            let at = pages * 65_536 - self.random.below(12) as i64;
            self.plain(I32, at);
        } else {
            self.plain(I32, ADDRESS);
            self.out.push(0x71);
        }
    }

    fn load_or_store(&mut self) {
        const OPS: [(u8, u8, usize); 19] = [
            (0x28, I32, 2),
            (0x29, I64, 3),
            (0x2C, I32, 0),
            (0x2D, I32, 0),
            (0x2E, I32, 1),
            (0x2F, I32, 1),
            (0x30, I64, 0),
            (0x31, I64, 0),
            (0x32, I64, 1),
            (0x33, I64, 1),
            (0x34, I64, 2),
            (0x35, I64, 2),
            (0x36, I32, 2),
            (0x37, I64, 3),
            (0x3A, I32, 0),
            (0x3B, I32, 1),
            (0x3C, I64, 0),
            (0x3D, I64, 1),
            (0x3E, I64, 2),
        ];
        let (op, value_type, width) = OPS[self.random.below(OPS.len())];
        if op < 0x36 {
            self.take(&[I32]);
            self.address();
            self.stack.push(value_type);
        } else {
            self.take(&[I32, value_type]);
            let scratch = self.shared().scratch[usize::from(value_type == I64)];
            self.index(0x21, scratch);
            self.address();
            self.index(0x20, scratch);
        }
        let align = self.random.below(width + 1);
        self.index(op, align);
        let offset = self.random.below(64);
        put_u32(&mut self.out, offset);
    }

    fn call(&mut self) {
        let callee = self.random.below(self.functions.len());
        let hosts = self.shared().hosts;
        if callee < hosts {
            let masks: &[i64] = match self.functions[callee] {
                0 => &[ADDRESS, 3],
                1 => &[ADDRESS, 3, ADDRESS, 0xFF],
                _ if self.random.chance(95) => return,
                _ => &[-1, ADDRESS, 0xFF],
            };
            for mask in masks {
                self.operand(I32);
                self.stack.pop();
                self.plain(I32, *mask);
                self.out.push(0x71);
            }
            self.index(0x10, callee);
            self.stack.extend(self.types[self.functions[callee]].result);
            return;
        }
        let entries = &self.shared().entries;
        let known = entries.len();
        let entry = self.random.below(known.max(1));
        let indirect = known > 0 && self.random.chance(40);
        let callee = if indirect {
            self.shared().entries[entry]
        } else {
            callee
        };
        let number = self.functions[callee];
        let Type { params, result } = self.types[number].clone();
        self.take(&params);
        if indirect {
            let entry = if self.random.chance(1) {
                self.random.below(2 * known + 1)
            } else {
                entry
            };
            self.number(I32, entry as i64);
            self.stack.pop();
            self.index(0x11, number);
            self.out.push(0);
        } else {
            self.index(0x10, callee);
        }
        self.stack.extend(result);
    }

    pub(super) fn program_step(&mut self, budget: usize) {
        if self.blocks.last().unwrap().unreachable {
            return;
        }
        let labels = self.blocks.len();
        match self.random.below(100) {
            0..=7 => {
                let value_type = value_type(self.random);
                self.operand(value_type);
            }
            8..=17 if !self.locals.is_empty() => {
                let index = self.random.below(self.locals.len());
                let value_type = self.locals[index];
                self.take(&[value_type]);
                let tee = self.random.chance(50);
                self.index(if tee { 0x22 } else { 0x21 }, index);
                if tee {
                    self.stack.push(value_type);
                }
            }
            18..=22 if !self.globals.is_empty() => {
                let index = self.random.below(self.globals.len());
                if let (value_type, true) = self.globals[index] {
                    self.take(&[value_type]);
                    self.index(0x24, index);
                }
            }
            23..=55 => self.operation(),
            56..=69 => self.load_or_store(),
            70 => {
                self.out.extend([0x3F, 0]);
                self.stack.push(I32);
            }
            71 => {
                if self.random.chance(90) {
                    let pages = self.random.below(3) as i64;
                    self.number(I32, pages);
                    self.stack.pop();
                } else {
                    self.take(&[I32]);
                }
                self.out.extend([0x40, 0]);
                self.stack.push(I32);
            }
            72..=75 => {
                let value_type = value_type(self.random);
                self.take(&[value_type, value_type, I32]);
                self.out.push(0x1B);
                self.stack.push(value_type);
            }
            76..=81 => self.call(),
            82..=90 if labels < 8 => {
                let op = 0x02 + self.random.below(3) as u8;
                self.open(op);
                if op == 0x03 {
                    self.count_down();
                }
                self.run(budget / 2);
                self.close(op);
            }
            91..=96 => {
                let depth = self.random.below(labels);
                let label = self.blocks[labels - 1 - depth].label;
                let wanted: Vec<u8> = label.into_iter().chain([I32]).collect();
                self.take(&wanted);
                self.index(0x0D, depth);
                self.stack.extend(label);
            }
            97 => self.branch_table(),
            98 if labels > 1 => {
                let depth = self.random.below(labels);
                let label = self.blocks[labels - 1 - depth].label;
                self.take(label.as_slice());
                self.index(0x0C, depth);
                self.diverge();
            }
            99 if self.random.chance(3) => {
                self.out.push(0x00);
                self.diverge();
            }
            _ => self.out.push(0x01),
        }
    }

    /// A `br_table` over the labels that take the same type as one of them.
    fn branch_table(&mut self) {
        let labels = self.blocks.len();
        let label = self.blocks[self.random.below(labels)].label;
        let alike: Vec<usize> = (0..labels)
            .filter(|depth| self.blocks[labels - 1 - depth].label == label)
            .collect();
        self.take(label.as_slice());
        // Mostly an index inside the table.
        self.operand(I32);
        self.stack.pop();
        if self.random.chance(80) {
            self.plain(I32, 7);
            self.out.push(0x71);
        }
        let targets = self.random.below(9);
        self.index(0x0E, targets);
        for _ in 0..=targets {
            put_u32(&mut self.out, alike[self.random.below(alike.len())]);
        }
        self.diverge();
    }

    /// The body of `run`: calls some functions, writes every global to the memory
    /// and returns all of it.
    fn start(&mut self) {
        let hosts = self.shared().hosts;
        for _ in 0..2 + self.random.below(4) {
            let callee = hosts + self.random.below(self.functions.len() - hosts);
            let Type { params, result } = self.types[self.functions[callee]].clone();
            self.take(&params);
            self.index(0x10, callee);
            if let Some(value_type) = result {
                self.keep(value_type);
            }
        }
        let count = self.shared().count;
        for index in 0..count + 3 {
            let wide = match self.globals.get(index) {
                Some((value_type, _)) => *value_type == I64,
                None => index == count + 2,
            };
            self.plain(I32, GLOBALS + 8 * index as i64);
            self.index(0x23, index);
            self.out.extend([0x36 + u8::from(wide), 0, 0]);
        }
        if self.random.chance(3) {
            let value = edge(self.random);
            self.plain(I64, value);
        } else {
            // The lower half is the length, all pages. The address above it is 0.
            self.out.extend([0x3F, 0, 0xAD, 0x42, 16, 0x86]);
        }
        self.out.push(0x0B);
    }
}

/// A program, by its number.
pub fn program(of: u64) -> Vec<u8> {
    let random = &mut Random(!of ^ 0x5052_4F47);
    let host = |params: usize, result| Type {
        params: vec![I32; params],
        result,
    };
    let names = ["storage_len", "storage_read", "abort"];
    let mut types = vec![host(2, Some(I64)), host(4, Some(I64)), host(3, None)];
    for _ in 0..1 + random.below(5) {
        let params = (0..random.below(5)).map(|_| value_type(random)).collect();
        let result = random.chance(70).then(|| value_type(random));
        types.push(Type { params, result });
    }
    let imported: Vec<usize> = (0..3).filter(|_| random.chance(50)).collect();
    let hosts = imported.len();
    let mut functions = imported.clone();
    functions.extend((0..1 + random.below(6)).map(|_| random.below(types.len())));
    // `run` comes last, and nothing calls it.
    let run = functions.len();

    let globals: Vec<(u8, bool)> = (0..random.below(6))
        .map(|_| (value_type(random), random.chance(80)))
        .collect();
    let entries: Vec<usize> = (0..random.below(9))
        .map(|_| hosts + random.below(run - hosts))
        .collect();

    let mut bodies = Vec::new();
    for index in hosts..=run {
        let ty = &types[functions.get(index).copied().unwrap_or(0)];
        let mut locals = ty.params.clone();
        let mut groups = Vec::new();
        for _ in 0..1 + random.below(3) {
            // Large frames reach the bound on operands before the one on depth.
            let most = if random.chance(3) { 4000 } else { 4 };
            let most = most.min(8000 - locals.len());
            let (count, value_type) = (random.below(most), value_type(random));
            groups.push([number(count), vec![value_type]].concat());
            locals.extend(vec![value_type; count]);
        }
        groups.extend([vec![1, I32], vec![1, I64]]);
        let program = Program {
            count: globals.len(),
            sums: [globals.len() + 1, globals.len() + 2],
            scratch: [locals.len(), locals.len() + 1],
            hosts,
            entries: entries.clone(),
        };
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
            table: !entries.is_empty(),
            unknown: false,
            program: Some(&program),
            random: &mut *random,
        };
        if index == run {
            body.start();
        } else {
            body.count_down();
            for _ in 0..10 + body.random.below(40) {
                body.program_step(30);
            }
            body.close(0x02);
        }
        bodies.push(sized(&body.out));
    }

    let mut sections = BTreeMap::new();
    let listed: Vec<_> = (types.iter())
        .map(|ty| [vec![0x60], sized(&ty.params), sized(ty.result.as_slice())].concat())
        .collect();
    sections.insert(1, vector(&listed));
    if hosts > 0 {
        let imports: Vec<_> = (imported.iter())
            .map(|host| {
                let name = sized(names[*host].as_bytes());
                [sized(b"env"), name, vec![0], number(*host)].concat()
            })
            .collect();
        sections.insert(2, vector(&imports));
    }
    let declared: Vec<_> = (functions[hosts..].iter().chain([&0]))
        .map(|ty| number(*ty))
        .collect();
    sections.insert(3, vector(&declared));
    if !entries.is_empty() {
        // The entries behind these stay empty.
        let size = entries.len() + random.below(3);
        sections.insert(4, vector(&[[vec![0x70, 0], number(size)].concat()]));
        let entries: Vec<_> = entries.iter().map(|function| number(*function)).collect();
        let segment = [i32_const(0), vec![0x0B], vector(&entries)].concat();
        sections.insert(9, [vec![1, 0], segment].concat());
    }
    let pages = 1 + random.below(2);
    let limits = if random.chance(40) {
        [vec![0], number(pages)].concat()
    } else {
        let most = pages + [random.below(3), random.below(80)][random.below(2)];
        [vec![1], number(pages), number(most)].concat()
    };
    sections.insert(5, vector(&[limits]));
    let global = |value_type: u8, mutable: bool, value: i64| {
        let op = if value_type == I32 { 0x41 } else { 0x42 };
        let mut out = vec![value_type, u8::from(mutable), op];
        let value = if value_type == I32 {
            (value as i32).into()
        } else {
            value
        };
        put_i64(&mut out, value);
        out.push(0x0B);
        out
    };
    let mut values: Vec<_> = (globals.iter())
        .map(|(value_type, mutable)| global(*value_type, *mutable, edge(random)))
        .collect();
    // A large count lets calls nest deeper than a call may.
    let most = if random.chance(10) { 3000 } else { 400 };
    let count = random.below(most);
    values.push(global(I32, true, 20 + count as i64));
    values.extend([global(I32, true, 0), global(I64, true, 0)]);
    sections.insert(6, vector(&values));
    let exports = [
        [sized(b"memory"), vec![2, 0]].concat(),
        [sized(b"run"), vec![0], number(run)].concat(),
    ];
    sections.insert(7, vector(&exports));
    sections.insert(10, vector(&bodies));
    // Numbers of all kinds, and a second segment over a part of them.
    let mut data = Vec::new();
    while data.len() < DATA {
        match random.below(3) {
            0 => data.extend(edge(random).to_le_bytes()),
            1 => data.extend((edge(random) as i32).to_le_bytes()),
            _ => data.extend(random.next().to_le_bytes()),
        }
    }
    let again: Vec<u8> = (0..random.below(40)).map(|_| random.next() as u8).collect();
    let segments: Vec<_> = [(0, data), (random.below(DATA) as i64, again)]
        .into_iter()
        .map(|(at, bytes)| [vec![0], i32_const(at), vec![0x0B], sized(&bytes)].concat())
        .collect();
    sections.insert(11, vector(&segments));
    assemble(&sections)
}
