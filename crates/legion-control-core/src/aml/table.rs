//! The header every ACPI table starts with (ACPI 6.5 section 5.2.6), its checksum, and the width
//! of AML integers.

/// The length of the header; the AML of a DSDT or SSDT follows it.
pub const HEADER_LEN: usize = 36;

/// How many bits an AML integer has: 32 when the DSDT's revision is below 2, else 64 (ACPI 6.5
/// section 5.2.11.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntWidth {
    Bits32,
    Bits64,
}

impl IntWidth {
    pub fn of_revision(revision: u8) -> Self {
        if revision < 2 {
            Self::Bits32
        } else {
            Self::Bits64
        }
    }

    /// Every bit of an integer set (what `Ones` is).
    pub fn mask(self) -> u64 {
        match self {
            Self::Bits32 => u64::from(u32::MAX),
            Self::Bits64 => u64::MAX,
        }
    }

    pub fn bytes(self) -> usize {
        match self {
            Self::Bits32 => 4,
            Self::Bits64 => 8,
        }
    }
}

/// Why bytes are not a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TableError {
    #[error("{0} bytes are shorter than a table header")]
    Short(usize),
    #[error("the header says {header} bytes, but there are {read}")]
    Length { header: u32, read: usize },
}

/// A whole table, header included, whose header length is the number of bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    bytes: Vec<u8>,
}

impl Table {
    pub fn parse(bytes: Vec<u8>) -> Result<Self, TableError> {
        if bytes.len() < HEADER_LEN {
            return Err(TableError::Short(bytes.len()));
        }
        let header = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if usize::try_from(header).ok() != Some(bytes.len()) {
            return Err(TableError::Length {
                header,
                read: bytes.len(),
            });
        }
        Ok(Self { bytes })
    }

    /// Every byte, header included. Offsets elsewhere in this module count from its start.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn signature(&self) -> [u8; 4] {
        [self.bytes[0], self.bytes[1], self.bytes[2], self.bytes[3]]
    }

    pub fn revision(&self) -> u8 {
        self.bytes[8]
    }

    /// All bytes add up to 0 (modulo 256), as the header's checksum byte makes them.
    pub fn checksum_ok(&self) -> bool {
        checksum(&self.bytes) == 0
    }

    pub fn oem_id(&self) -> &[u8] {
        &self.bytes[10..16]
    }

    pub fn oem_table_id(&self) -> &[u8] {
        &self.bytes[16..24]
    }

    pub fn oem_revision(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[24],
            self.bytes[25],
            self.bytes[26],
            self.bytes[27],
        ])
    }

    pub fn creator_id(&self) -> &[u8] {
        &self.bytes[28..32]
    }

    pub fn creator_revision(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[32],
            self.bytes[33],
            self.bytes[34],
            self.bytes[35],
        ])
    }

    /// The width of integers if this table is the DSDT.
    pub fn int_width(&self) -> IntWidth {
        IntWidth::of_revision(self.revision())
    }
}

/// The sum of the bytes, modulo 256.
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aml::asm;

    #[test]
    fn the_header_is_read_as_written() {
        let header = asm::Header {
            signature: *b"SSDT",
            revision: 1,
            oem_id: *b"OEMID_",
            oem_table_id: *b"TABLE_ID",
            oem_revision: 0x1234_5678,
            creator_id: *b"ASMB",
            creator_revision: 7,
        };
        let table = Table::parse(asm::table_with(&header, &[asm::name("ABCD", asm::one())]))
            .expect("a table");
        assert_eq!(table.signature(), *b"SSDT");
        assert_eq!(table.revision(), 1);
        assert_eq!(table.oem_id(), b"OEMID_");
        assert_eq!(table.oem_table_id(), b"TABLE_ID");
        assert_eq!(table.oem_revision(), 0x1234_5678);
        assert_eq!(table.creator_id(), b"ASMB");
        assert_eq!(table.creator_revision(), 7);
        assert!(table.checksum_ok());
        assert_eq!(table.int_width(), IntWidth::Bits32);
        assert_eq!(table.int_width().mask(), 0xFFFF_FFFF);
    }

    #[test]
    fn the_checksum_is_checked_and_the_length_must_match() {
        let mut bytes = asm::table("DSDT", 2, "TEST", &[asm::name("ABCD", asm::one())]);
        assert!(Table::parse(bytes.clone()).unwrap().checksum_ok());
        assert_eq!(
            Table::parse(bytes.clone()).unwrap().int_width(),
            IntWidth::Bits64
        );
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert!(!Table::parse(bytes.clone()).unwrap().checksum_ok());
        bytes.push(0);
        assert!(matches!(
            Table::parse(bytes.clone()),
            Err(TableError::Length { .. })
        ));
        assert_eq!(
            Table::parse(bytes[..20].to_vec()),
            Err(TableError::Short(20))
        );
    }
}
