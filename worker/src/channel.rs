//! The parent's end of the channel, and the questions this process asks it while a
//! contract runs.

use std::{
    cell::RefCell,
    io::{self, Read, Write},
};

use zeno_wasm_runtime::{Halt, Malformed, Reader};

use crate::frame::{self, Broken};

const GONE: Halt = Halt("the channel is broken");

pub struct Channel<R, W> {
    from: RefCell<R>,
    to: RefCell<W>,
    /// The longest frame the parent may send.
    max: usize,
    /// What went wrong with a question. The halt that follows ends the input, so
    /// there is only one.
    broken: RefCell<Option<Broken>>,
}

impl<R: Read, W: Write> Channel<R, W> {
    pub fn new(from: R, to: W, max: usize) -> Self {
        Self {
            from: RefCell::new(from),
            to: RefCell::new(to),
            max,
            broken: RefCell::new(None),
        }
    }

    pub fn receive(&self) -> Result<(u8, Vec<u8>), Broken> {
        frame::read(&mut *self.from.borrow_mut(), self.max)
    }

    pub fn send(&self, kind: u8, payload: &[u8]) -> Result<(), Broken> {
        frame::write(&mut *self.to.borrow_mut(), kind, payload)
    }

    /// Sends a question and reads its answer. `None` is an answer the parent does
    /// not have, which it says with an empty frame of the kind `unavailable`.
    pub fn ask<T>(
        &self,
        (kind, question): (u8, &[u8]),
        (answer, unavailable): (u8, u8),
        decode: impl FnOnce(&mut Reader<'_>) -> Result<T, Malformed>,
    ) -> Result<Option<T>, Halt> {
        let reply = self.send(kind, question).and_then(|()| self.receive());
        reply
            .and_then(|(kind, payload)| match (kind, &payload[..]) {
                (kind, []) if kind == unavailable => Ok(None),
                (kind, payload) if kind == answer => whole(payload, decode).map(Some),
                _ => Err(Broken::Malformed("the reply answers another question")),
            })
            .map_err(|broken| {
                // The parent may leave between two requests, not inside one.
                *self.broken.borrow_mut() = Some(match broken {
                    Broken::Closed => Broken::Io(io::ErrorKind::UnexpectedEof.into()),
                    broken => broken,
                });
                GONE
            })
    }

    /// The fault behind a halt that a question ended in.
    pub fn take_broken(&self) -> Option<Broken> {
        self.broken.take()
    }
}

/// Decodes a payload to its last byte.
pub fn whole<T>(
    payload: &[u8],
    decode: impl FnOnce(&mut Reader<'_>) -> Result<T, Malformed>,
) -> Result<T, Broken> {
    let mut reader = Reader(payload);
    decode(&mut reader)
        .and_then(|value| reader.end().map(|()| value))
        .map_err(|Malformed| Broken::Malformed("a payload is malformed"))
}

pub fn ensure(holds: bool) -> Result<(), Malformed> {
    if holds { Ok(()) } else { Err(Malformed) }
}
