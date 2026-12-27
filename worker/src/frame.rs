//! `u32 length ‖ u8 type ‖ payload`, big-endian. The length counts the type.
//! Follows `internal/simipc/frame.go` of zeno-executor.

use std::io::{self, Read, Write};

/// Why a channel is of no use any more.
#[derive(Debug)]
pub enum Broken {
    /// It ended between two frames.
    Closed,
    /// It ended inside a frame, or the system says so.
    Io(io::Error),
    /// The other side sent what this protocol does not have.
    Malformed(&'static str),
}

impl From<io::Error> for Broken {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Reads a frame of at most `max` bytes behind its length.
pub fn read(channel: &mut impl Read, max: usize) -> Result<(u8, Vec<u8>), Broken> {
    read_first(channel, max, |_| max)
}

/// Reads a frame whose kind says how long it may be, up to `max`.
pub fn read_first(
    channel: &mut impl Read,
    max: usize,
    max_of: impl Fn(u8) -> usize,
) -> Result<(u8, Vec<u8>), Broken> {
    let mut head = [0; 4];
    // Nothing at all is the end. A part of a length is not.
    let first = loop {
        match channel.read(&mut head) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            read => break read?,
        }
    };
    if first == 0 {
        return Err(Broken::Closed);
    }
    channel.read_exact(&mut head[first..])?;
    let len = u32::from_be_bytes(head) as usize;
    let wrong = Broken::Malformed("a frame has no length it may have");
    if len == 0 || len > max {
        return Err(wrong);
    }
    let mut kind = [0];
    channel.read_exact(&mut kind)?;
    if len > max_of(kind[0]) {
        return Err(wrong);
    }
    let mut payload = vec![0; len - 1];
    channel.read_exact(&mut payload)?;
    Ok((kind[0], payload))
}

/// Writes a frame with one call, so that it is never seen in part.
pub fn write(channel: &mut impl Write, kind: u8, payload: &[u8]) -> Result<(), Broken> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.extend((1 + payload.len() as u32).to_be_bytes());
    frame.push(kind);
    frame.extend(payload);
    Ok(channel.write_all(&frame)?)
}
