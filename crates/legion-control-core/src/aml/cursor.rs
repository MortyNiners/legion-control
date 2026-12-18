//! A reader over the bytes of one table that never reads past its end, and pays a [`Budget`]
//! step for every byte.

use super::namespace::{NameString, Seg};
use super::{Budget, Error};

/// The prefixes of a name (ACPI 6.5 section 20.2.2).
pub const ROOT_CHAR: u8 = b'\\';
pub const PARENT_PREFIX: u8 = b'^';
pub const DUAL_NAME_PREFIX: u8 = 0x2E;
pub const MULTI_NAME_PREFIX: u8 = 0x2F;
pub const NULL_NAME: u8 = 0x00;

/// A byte that starts a NameSeg.
pub fn is_lead_name_char(byte: u8) -> bool {
    byte.is_ascii_uppercase() || byte == b'_'
}

/// A byte that may follow it.
pub fn is_name_char(byte: u8) -> bool {
    is_lead_name_char(byte) || byte.is_ascii_digit()
}

/// A byte that starts a NameString.
pub fn starts_name(byte: u8) -> bool {
    is_lead_name_char(byte)
        || matches!(
            byte,
            ROOT_CHAR | PARENT_PREFIX | DUAL_NAME_PREFIX | MULTI_NAME_PREFIX
        )
}

/// Reads `bytes[pos..end]`. Offsets are those of the whole table.
#[derive(Debug)]
pub struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    end: usize,
    budget: &'a Budget,
}

impl<'a> Cursor<'a> {
    /// `start` and `end` are clamped to the bytes.
    pub fn new(bytes: &'a [u8], start: usize, end: usize, budget: &'a Budget) -> Self {
        let end = end.min(bytes.len());
        Self {
            bytes,
            pos: start.min(end),
            end,
            budget,
        }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn end(&self) -> usize {
        self.end
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.end
    }

    pub fn remaining(&self) -> usize {
        self.end - self.pos
    }

    pub fn budget(&self) -> &'a Budget {
        self.budget
    }

    /// Moves to `pos`, which stays between the current position's bounds.
    pub fn seek(&mut self, pos: usize) {
        self.pos = pos.min(self.end);
    }

    /// Reads no further than `end` (inside the current end) until [`Cursor::widen`]; returns the
    /// end to give back to it.
    pub fn narrow(&mut self, end: usize) -> usize {
        let outer = self.end;
        self.end = end.min(outer).max(self.pos);
        outer
    }

    /// Gives back the end that [`Cursor::narrow`] returned.
    pub fn widen(&mut self, outer: usize) {
        self.end = outer.min(self.bytes.len()).max(self.end);
    }

    pub fn peek(&self) -> Option<u8> {
        self.peek_at(0)
    }

    pub fn peek_at(&self, ahead: usize) -> Option<u8> {
        let at = self.pos.checked_add(ahead)?;
        if at < self.end {
            Some(self.bytes[at])
        } else {
            None
        }
    }

    pub fn byte(&mut self) -> Result<u8, Error> {
        self.budget.spend(1)?;
        let byte = self.peek().ok_or(Error::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    pub fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        self.budget.spend(count as u64)?;
        if count > self.remaining() {
            return Err(Error::Truncated);
        }
        let bytes = &self.bytes[self.pos..self.pos + count];
        self.pos += count;
        Ok(bytes)
    }

    pub fn word(&mut self) -> Result<u16, Error> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn dword(&mut self) -> Result<u32, Error> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn qword(&mut self) -> Result<u64, Error> {
        let b = self.take(8)?;
        let mut le = [0u8; 8];
        le.copy_from_slice(b);
        Ok(u64::from_le_bytes(le))
    }

    /// The value a PkgLength encodes (ACPI 6.5 section 20.2.4): one lead byte whose bits 7-6
    /// count the bytes that follow; alone, its bits 5-0 are the value, else its bits 3-0 are the
    /// lowest four bits (bits 5-4 must be 0) and each following byte the next eight.
    pub fn pkg_value(&mut self) -> Result<u32, Error> {
        let lead = self.byte()?;
        let follow = lead >> 6;
        if follow == 0 {
            return Ok(u32::from(lead & 0x3F));
        }
        if lead & 0x30 != 0 {
            return Err(Error::PkgLength);
        }
        let mut value = u32::from(lead & 0x0F);
        for i in 0..u32::from(follow) {
            value |= u32::from(self.byte()?) << (4 + 8 * i);
        }
        Ok(value)
    }

    /// A PkgLength that gives the length of what follows, counted from its own first byte: the
    /// offset where the package ends, which must not be past the current end.
    pub fn pkg_length(&mut self) -> Result<usize, Error> {
        let start = self.pos;
        let value = self.pkg_value()? as usize;
        let end = start.checked_add(value).ok_or(Error::PkgLength)?;
        if end < self.pos || end > self.end {
            return Err(Error::PkgLength);
        }
        Ok(end)
    }

    pub fn name_seg(&mut self) -> Result<Seg, Error> {
        let b = self.take(4)?;
        if !is_lead_name_char(b[0]) || !b[1..].iter().all(|c| is_name_char(*c)) {
            return Err(Error::Name);
        }
        Ok(Seg([b[0], b[1], b[2], b[3]]))
    }

    /// A NameString (ACPI 6.5 section 20.2.2): `\` or any number of `^`, then a NullName, one
    /// NameSeg, a DualNamePath or a MultiNamePath.
    pub fn name_string(&mut self) -> Result<NameString, Error> {
        let mut name = NameString::default();
        match self.peek() {
            Some(ROOT_CHAR) => {
                self.byte()?;
                name.root = true;
            }
            Some(PARENT_PREFIX) => {
                while self.peek() == Some(PARENT_PREFIX) {
                    self.byte()?;
                    name.parents = name.parents.checked_add(1).ok_or(Error::Name)?;
                }
            }
            _ => {}
        }
        let count = match self.peek().ok_or(Error::Truncated)? {
            NULL_NAME => {
                self.byte()?;
                0
            }
            DUAL_NAME_PREFIX => {
                self.byte()?;
                2
            }
            MULTI_NAME_PREFIX => {
                self.byte()?;
                match self.byte()? {
                    0 => return Err(Error::Name),
                    count => count,
                }
            }
            lead if is_lead_name_char(lead) => 1,
            _ => return Err(Error::Name),
        };
        for _ in 0..count {
            name.segs.push(self.name_seg()?);
        }
        Ok(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aml::{Limit, Limits, asm};

    fn with<T>(bytes: &[u8], read: impl FnOnce(&mut Cursor) -> T) -> T {
        let budget = Budget::new(Limits::DEFAULT);
        let mut cursor = Cursor::new(bytes, 0, bytes.len(), &budget);
        read(&mut cursor)
    }

    #[test]
    fn package_lengths_of_one_to_four_bytes_are_read() {
        for contents in [
            0usize, 1, 62, 63, 64, 4000, 4093, 4094, 70_000, 1_048_000, 2_000_000,
        ] {
            let mut bytes = asm::pkg_length(contents);
            let own = bytes.len();
            assert_eq!(own, asm::pkg_length_size(contents));
            bytes.resize(own + contents, 0);
            let end = with(&bytes, |c| c.pkg_length()).expect("a length");
            assert_eq!(end, own + contents, "{contents} bytes of contents");
        }
    }

    #[test]
    fn a_package_length_past_the_end_or_with_reserved_bits_is_refused() {
        // 0x10 bytes, but only 3 there.
        assert_eq!(
            with(&[0x10, 0, 0], |c| c.pkg_length()),
            Err(Error::PkgLength)
        );
        // Two bytes, bits 5-4 of the lead set.
        assert_eq!(
            with(&[0x50, 0x01], |c| c.pkg_value()),
            Err(Error::PkgLength)
        );
        // The lead says one more byte, which is missing.
        assert_eq!(with(&[0x41], |c| c.pkg_value()), Err(Error::Truncated));
    }

    #[test]
    fn every_form_of_a_name_is_read() {
        let cases: [(&[u8], &str); 8] = [
            (b"ABCD", "ABCD"),
            (b"\\ABCD", "\\ABCD"),
            (b"^^AB_1", "^^AB_1"),
            (b"\x2eAAAA_BB_", "AAAA._BB_"),
            (b"\\\x2f\x03_SB_PCI0LPC0", "\\_SB_.PCI0.LPC0"),
            (b"\\\x00", "\\"),
            (b"\x00", ""),
            (b"^\x00", "^"),
        ];
        for (bytes, text) in cases {
            let name = with(bytes, |c| {
                let name = c.name_string();
                assert!(c.at_end(), "{text}: every byte is read");
                name
            });
            assert_eq!(name.expect(text).to_string(), text);
        }
    }

    #[test]
    fn a_bad_name_is_refused() {
        for bytes in [
            &b"1BCD"[..],
            b"AB-D",
            b"\x2f\x00",
            b"\x2eABCD",
            b"AB",
            b"\\",
        ] {
            assert!(with(bytes, |c| c.name_string()).is_err(), "{bytes:?}");
        }
    }

    #[test]
    fn reads_stop_at_the_end_and_cost_fuel() {
        let bytes = [1, 2, 3, 4, 5, 6, 7, 8];
        with(&bytes, |c| {
            let outer = c.narrow(3);
            assert_eq!(c.take(2), Ok(&[1, 2][..]));
            assert_eq!(c.word(), Err(Error::Truncated));
            c.widen(outer);
            assert_eq!(c.word(), Ok(0x0403));
        });
        let budget = Budget::new(Limits {
            fuel: 5,
            ..Limits::DEFAULT
        });
        let mut cursor = Cursor::new(&bytes, 0, bytes.len(), &budget);
        assert_eq!(cursor.dword(), Ok(0x0403_0201));
        assert_eq!(cursor.byte(), Ok(5));
        assert_eq!(cursor.byte(), Err(Error::TooComplex(Limit::Fuel)));
        assert_eq!(cursor.byte(), Err(Error::TooComplex(Limit::Fuel)));
    }
}
