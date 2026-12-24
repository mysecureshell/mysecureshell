// SPDX-License-Identifier: GPL-2.0-only

use std::io::{self, Read, Write};

pub const MAX_PACKET: usize = 256 * 1024;
pub const MAX_DATA: usize = 128 * 1024;
pub const MAX_PATH: usize = 4096;

pub struct Packet<'a>(&'a [u8]);

impl<'a> Packet<'a> {
    pub fn new(contents: &'a [u8]) -> Self {
        Self(contents)
    }

    fn take(&mut self, length: usize) -> io::Result<&'a [u8]> {
        let (value, rest) = self.0.split_at_checked(length).ok_or_else(malformed)?;
        self.0 = rest;
        Ok(value)
    }

    pub fn byte(&mut self) -> io::Result<u8> {
        let [value] = self.fixed()?;
        Ok(value)
    }

    fn fixed<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| malformed())
    }

    pub fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.fixed()?))
    }

    pub fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.fixed()?))
    }

    pub fn string(&mut self, max: usize) -> io::Result<&'a [u8]> {
        let length = usize::try_from(self.u32()?).map_err(|_| malformed())?;
        if length > max {
            return Err(malformed());
        }
        self.take(length)
    }

    pub fn end(&self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(malformed())
        }
    }
}

#[derive(Default)]
pub struct Reply(Vec<u8>);

impl Reply {
    pub fn new(kind: u8, id: u32) -> Self {
        let mut reply = Self::default();
        reply.byte(kind);
        reply.u32(id);
        reply
    }

    pub fn byte(&mut self, value: u8) {
        self.0.push(value);
    }

    pub fn u32(&mut self, value: u32) {
        self.raw(&value.to_be_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.raw(&value.to_be_bytes());
    }

    pub fn string(&mut self, value: &[u8]) -> io::Result<()> {
        let length = u32::try_from(value.len()).map_err(|_| malformed())?;
        self.u32(length);
        self.raw(value);
        Ok(())
    }

    pub fn raw(&mut self, value: &[u8]) {
        self.0.extend_from_slice(value);
    }

    pub fn payload(&self) -> &[u8] {
        &self.0
    }

    pub fn write(&self, out: &mut impl Write) -> io::Result<()> {
        if self.0.len() > MAX_PACKET {
            return Err(malformed());
        }
        let length = u32::try_from(self.0.len()).map_err(|_| malformed())?;
        out.write_all(&length.to_be_bytes())?;
        out.write_all(&self.0)?;
        out.flush()
    }
}

pub fn read_frame(input: &mut impl Read, contents: &mut Vec<u8>) -> io::Result<bool> {
    let mut first = [0; 1];
    if input.read(&mut first)? == 0 {
        return Ok(false);
    }
    let [first] = first;
    let mut rest = [0; 3];
    input.read_exact(&mut rest)?;
    let [second, third, fourth] = rest;
    let size = usize::try_from(u32::from_be_bytes([first, second, third, fourth]))
        .map_err(|_| malformed())?;
    if !(1..=MAX_PACKET).contains(&size) {
        return Err(malformed());
    }
    contents.resize(size, 0);
    input.read_exact(contents)?;
    Ok(true)
}

pub fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid SFTP packet")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip() {
        let mut bytes = Vec::new();
        let reply = Reply::new(101, 42);
        reply.write(&mut bytes).unwrap();
        let mut decoded = Vec::new();
        assert!(read_frame(&mut bytes.as_slice(), &mut decoded).unwrap());
        let mut packet = Packet::new(&decoded);
        assert_eq!(packet.byte().unwrap(), 101);
        assert_eq!(packet.u32().unwrap(), 42);
        packet.end().unwrap();
    }

    #[test]
    fn oversized_frame_is_rejected_before_allocation() {
        let bytes = u32::MAX.to_be_bytes();
        let mut payload = Vec::new();
        assert!(read_frame(&mut bytes.as_slice(), &mut payload).is_err());
        assert!(payload.is_empty());
    }
}
