//! Every integer operation of Core 1.0 on every pair of 36 numbers, and the
//! memory, the table and the branches at the edges of what they take. wasmi
//! translates an operation in different ways: by whether an operand is a local, a
//! number it knows or something just computed, and by what uses the result. So
//! each comes in each of these.

use super::*;

/// The numbers operations are tried on. An i32 operation has their lower halves.
const NUMBERS: [i64; 36] = [
    0,
    1,
    2,
    10,
    31,
    32,
    33,
    63,
    64,
    65,
    0x7F,
    0x80,
    0xFF,
    0x100,
    0x7FFF,
    0x8000,
    0xFFFF,
    0x1_0000,
    0x7FFF_FFFF,
    0x8000_0000,
    0x8000_0001,
    0xFFFF_FFFF,
    0x1_0000_0000,
    i64::MAX,
    i64::MAX - 1,
    i64::MIN,
    i64::MIN + 1,
    -1,
    -2,
    -10,
    -32,
    -64,
    -0x8000_0000,
    0x5555_5555_5555_5555,
    -0x5555_5555_5555_5556,
    0x0123_4567_89AB_CDEF,
];
/// Where they are in memory, and where the results go.
const AT: i64 = 0x100;
const RESULTS: i64 = 0x1000;

fn constant(value_type: u8, value: i64) -> Vec<u8> {
    let value = if value_type == I32 {
        (value as i32).into()
    } else {
        value
    };
    let mut out = vec![if value_type == I32 { 0x41 } else { 0x42 }];
    put_i64(&mut out, value);
    out
}

/// The locals behind the two parameters of `run`: an i32 for anything, then a left
/// and a right operand of each type.
const LOCALS: [u8; 5] = [2, 3, I32, 2, I64];

/// A module whose `run` has this body, one page of memory with the numbers in it,
/// and these sections on top.
fn module(body: &[u8], more: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let numbers: Vec<u8> = NUMBERS.iter().flat_map(|n| n.to_le_bytes()).collect();
    let segment =
        |at: i64, bytes: &[u8]| [vec![0], constant(I32, at), vec![0x0B], sized(bytes)].concat();
    let last: Vec<u8> = (0..100).map(|byte| 0x9C ^ byte).collect();
    let mut sections = smallest();
    let body = [&LOCALS[..], body, &[0x0B]].concat();
    sections.insert(10, vector(&[sized(&body)]));
    sections.insert(
        11,
        vector(&[segment(AT, &numbers), segment(65_536 - 100, &last)]),
    );
    sections.extend(more.iter().cloned());
    assemble(&sections)
}

/// The end of a body that returns all of the memory.
const ALL_OF_MEMORY: [u8; 6] = [0x3F, 0, 0xAD, 0x42, 16, 0x86];

/// Where an operand comes from.
#[derive(Clone, Copy, PartialEq)]
enum From {
    Computed,
    Local,
    Known,
}

const FROM: [From; 3] = [From::Computed, From::Local, From::Known];

/// Pushes the numbers of these indices as operands.
fn operands(value_type: u8, which: &[(usize, From)]) -> Vec<u8> {
    let load = |index: usize| {
        let load = [if value_type == I32 { 0x28 } else { 0x29 }, 0, 0];
        [constant(I32, AT + 8 * index as i64), load.to_vec()].concat()
    };
    let local = |side: usize| if value_type == I32 { 3 + side } else { 5 + side } as u8;
    let mut out = Vec::new();
    for (side, (index, from)) in which.iter().enumerate() {
        if *from == From::Local {
            out.extend([load(*index), vec![0x21, local(side)]].concat());
        }
    }
    if !out.is_empty() {
        // Else the last one counts as just computed.
        out.extend([0x41, 0, 0x28, 0, 0, 0x21, 2]);
    }
    for (side, (index, from)) in which.iter().enumerate() {
        out.extend(match from {
            From::Computed => load(*index),
            From::Local => vec![0x20, local(side)],
            From::Known => constant(value_type, NUMBERS[*index]),
        });
    }
    out
}

/// In how many ways an i32 is used. The first three fit an i64 as well.
const USES: usize = 8;

/// Code that uses the value of `code` in one way. It leaves an i32 or, for the
/// first way, the value itself.
fn used(how: usize, value_type: u8, code: &[u8]) -> Vec<u8> {
    let eqz: &[u8] = if value_type == I32 { &[0x45] } else { &[0x50] };
    let choose = [0x04, I32, 0x41, 7, 0x05, 0x41, 9, 0x0B];
    // The branch leaves 7 as the value of the block.
    let branch = [0x0D, 0, 0x1A, 0x41, 9, 0x0B];
    match how {
        0 => code.to_vec(),
        1 => [code, eqz].concat(),
        2 => [code, eqz, &choose].concat(),
        3 => [code, &choose].concat(),
        4 => [&[0x02, I32, 0x41, 7], code, &branch].concat(),
        5 => [&[0x02, I32, 0x41, 7], code, eqz, &branch].concat(),
        6 => [&[0x41, 7, 0x41, 9], code, &[0x1B]].concat(),
        _ => [code, &[0x21, 2, 0x41, 7, 0x41, 9, 0x20, 2, 0x45, 0x1B]].concat(),
    }
}

fn store(value_type: u8, at: usize, value: &[u8]) -> Vec<u8> {
    let store = [if value_type == I32 { 0x36 } else { 0x37 }, 0, 0];
    [
        constant(I32, RESULTS + 8 * at as i64),
        value.to_vec(),
        store.to_vec(),
    ]
    .concat()
}

/// Every operation, for every pair of numbers, kind of operands and use.
pub fn operators() -> Vec<Vec<u8>> {
    let mut modules = Vec::new();
    for op in (0x45..=0x5A).chain(0x67..=0x8A).chain([0xA7, 0xAC, 0xAD]) {
        let (wanted, result) = signature(op);
        let divides = matches!(op, 0x6D..=0x70 | 0x7F..=0x82);
        let traps = |left: usize, right: usize| {
            let cut = |index: usize| {
                if wanted[0] == I32 {
                    (NUMBERS[index] as i32).into()
                } else {
                    NUMBERS[index]
                }
            };
            let least = if wanted[0] == I32 {
                i32::MIN.into()
            } else {
                i64::MIN
            };
            let signed = matches!(op, 0x6D | 0x7F);
            divides && (cut(right) == 0 || (signed && cut(left) == least && cut(right) == -1))
        };
        let two = wanted.len() == 2;
        let places = FROM.len().pow(wanted.len() as u32);
        for place in 0..places {
            let operands = |left: usize, right: usize| {
                let which = [(left, FROM[place % 3]), (right, FROM[place / 3])];
                operands(wanted[0], &which[..wanted.len()])
            };
            let rights = if two { NUMBERS.len() } else { 1 };
            let pairs =
                || (0..NUMBERS.len()).flat_map(|left| (0..rights).map(move |right| (left, right)));
            for how in 0..if result == I32 { USES } else { 3 } {
                let left_over = if how == 0 { result } else { I32 };
                let mut body = Vec::new();
                for (at, (left, right)) in pairs().filter(|(l, r)| !traps(*l, *r)).enumerate() {
                    let value = [operands(left, right), vec![op]].concat();
                    body.extend(store(left_over, at, &used(how, result, &value)));
                }
                body.extend(ALL_OF_MEMORY);
                modules.push(module(&body, &[]));
            }
            // A trap ends the program, so each has one of its own.
            for (left, right) in pairs().filter(|(l, r)| traps(*l, *r)) {
                let value = [operands(left, right), vec![op]].concat();
                let body = [store(result, 0, &value), ALL_OF_MEMORY.to_vec()].concat();
                modules.push(module(&body, &[]));
            }
        }
    }
    modules
}

/// Every load and store around the end of the memory and of the address space.
pub fn accesses() -> Vec<Vec<u8>> {
    const ADDRESSES: [u32; 22] = [
        0,
        1,
        2,
        4,
        8,
        65_527,
        65_528,
        65_529,
        65_530,
        65_531,
        65_532,
        65_533,
        65_534,
        65_535,
        65_536,
        65_537,
        0x7FFF_FFFF,
        0x8000_0000,
        0xFFFF_FFF8,
        0xFFFF_FFFC,
        0xFFFF_FFFE,
        0xFFFF_FFFF,
    ];
    const OFFSETS: [u32; 7] = [0, 1, 4, 8, 65_528, 65_535, 0xFFFF_FFFF];
    let mut modules = Vec::new();
    for op in (0x28..=0x29).chain(0x2C..=0x37).chain(0x3A..=0x3E) {
        let wide = matches!(op, 0x29 | 0x30..=0x35 | 0x37 | 0x3C..=0x3E);
        let value_type = if wide { I64 } else { I32 };
        for address in ADDRESSES {
            for offset in OFFSETS {
                for known in [false, true] {
                    let mut at = constant(I32, (address as i32).into());
                    if !known {
                        at.extend([0x22, 2, 0x1A, 0x20, 2]);
                    }
                    let access = [vec![op, 0], number(offset as usize)].concat();
                    let body = if op < 0x36 {
                        store(value_type, 0, &[at, access].concat())
                    } else {
                        let value = constant(value_type, 0x8182_8384_8586_8788_u64 as i64);
                        [at, value, access].concat()
                    };
                    modules.push(module(&[&body[..], &ALL_OF_MEMORY].concat(), &[]));
                }
            }
        }
    }
    modules
}

/// `memory.grow` twice, under many declared limits.
pub fn growth() -> Vec<Vec<u8>> {
    const LIMITS: [(usize, Option<usize>); 17] = [
        (0, None),
        (0, Some(0)),
        (0, Some(1)),
        (0, Some(64)),
        (1, None),
        (1, Some(1)),
        (1, Some(2)),
        (1, Some(64)),
        (1, Some(65)),
        (1, Some(65_536)),
        (2, Some(3)),
        (16, Some(48)),
        (32, Some(64)),
        (63, Some(64)),
        (64, Some(64)),
        (64, None),
        (64, Some(65_536)),
    ];
    const BY: [i64; 12] = [
        0,
        1,
        2,
        31,
        32,
        63,
        64,
        65,
        65_535,
        65_536,
        0x7FFF_FFFF,
        0xFFFF_FFFF,
    ];
    let mut modules = Vec::new();
    for (least, most) in LIMITS {
        let limits = match most {
            None => [vec![0], number(least)].concat(),
            Some(most) => [vec![1], number(least), number(most)].concat(),
        };
        for first in BY {
            for second in BY {
                // What both gave and the size after them, in the lower bits of a
                // negative number, which `run` returns as it is.
                let mut body = constant(I64, i64::MIN);
                for by in [Some(first), Some(second), None] {
                    match by {
                        Some(by) => body.extend([constant(I32, by), vec![0x40, 0]].concat()),
                        None => body.extend([0x3F, 0]),
                    }
                    // sum = sum * 2^20 + the lower 20 bits
                    body.extend([0x21, 2, 0x42, 20, 0x89]);
                    body.extend([0x20, 2, 0xAD, 0x42]);
                    put_i64(&mut body, 0xF_FFFF);
                    body.extend([0x83, 0x85]);
                }
                body.push(0x42);
                put_i64(&mut body, i64::MIN);
                body.push(0x84);
                let sections = [(5, vector(std::slice::from_ref(&limits))), (11, vec![0])];
                modules.push(module(&body, &sections));
                // The new pages have to be zero.
                let grow = [constant(I32, first), vec![0x40, 0, 0x1A]].concat();
                let body = [&grow[..], &ALL_OF_MEMORY].concat();
                modules.push(module(&body, &sections));
            }
        }
    }
    modules
}

/// Branch tables and indirect calls with every index around their ends.
pub fn choices() -> Vec<Vec<u8>> {
    let mut modules = Vec::new();
    for from in FROM {
        for index in 0..NUMBERS.len() {
            for shift in [0, 0xFF, 7, 3] {
                let mut at = operands(I32, &[(index, from)]);
                if shift > 0 {
                    at.extend(constant(I32, shift));
                    at.push(0x71);
                }
                for targets in [0, 1, 5] {
                    // Block k leaves through its end and writes k.
                    let depth = targets + 1;
                    let mut body = [vec![0x02, VOID], [0x02, VOID].repeat(depth)].concat();
                    body.extend(&at);
                    body.push(0x0E);
                    put_u32(&mut body, targets);
                    body.extend((0..=targets).map(|target| target as u8));
                    body.push(0x0B);
                    for block in 0..depth {
                        body.extend(store(I32, 0, &constant(I32, 1 + block as i64)));
                        body.extend([0x0C, (depth - 1 - block) as u8, 0x0B]);
                    }
                    body.extend(ALL_OF_MEMORY);
                    modules.push(module(&body, &[]));
                }
                // Entries 0 to 2 give their number plus 40, 3 has another type, and
                // 4 and 5 are empty.
                let body = [
                    store(I32, 0, &[at, vec![0x11, 1, 0]].concat()),
                    ALL_OF_MEMORY.to_vec(),
                ]
                .concat();
                let run = sized(&[&LOCALS[..], &body, &[0x0B]].concat());
                let small = |code: &[u8]| sized(&[&[0], code, &[0x0B]].concat());
                let sections = [
                    (
                        1,
                        vec![
                            3, 0x60, 2, I32, I32, 1, I64, 0x60, 0, 1, I32, 0x60, 0, 1, I64,
                        ],
                    ),
                    (3, vec![5, 0, 1, 1, 1, 2]),
                    (4, vec![1, 0x70, 0, 6]),
                    (9, vec![1, 0, 0x41, 0, 0x0B, 4, 1, 2, 3, 4]),
                    (
                        10,
                        vector(&[
                            run,
                            small(&[0x41, 40]),
                            small(&[0x41, 41]),
                            small(&[0x41, 42]),
                            small(&[0x42, 43]),
                        ]),
                    ),
                ];
                modules.push(module(&[], &sections));
            }
        }
    }
    modules
}
