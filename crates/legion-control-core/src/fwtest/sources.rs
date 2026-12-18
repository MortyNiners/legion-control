//! The only code of the firmware test that opens a file: the DSDT and the SSDTs, and nothing else
//! of `/sys/firmware/acpi/tables` (not `MSDM`, `SLIC`, `$H2O`, `data/` …).
//!
//! * A name is accepted only if it is `DSDT` or `SSDTn` (n from 1 to 999, no leading zero) at the
//!   top, or `SSDTn` in `dynamic/`; any other name is never opened. Linux numbers a table only
//!   when there is more than one with its signature, so a lone `SSDT` is accepted too, as
//!   number 1. A `PSDT` or `OSDT`, which the firmware's interpreter loads as well, is never
//!   opened but counts as unreadable: names may live in it.
//! * A file is opened only if it is a regular file (not a link), with `O_RDONLY | O_NOFOLLOW |
//!   O_CLOEXEC`, and must still be a regular file once open.
//! * At most [`MAX_TABLE`] bytes a table, [`MAX_TABLES`] tables and [`MAX_TOTAL`] bytes in all.
//! * A table's signature must be its name's, its header's length the bytes read, and its bytes
//!   must add up to 0. A table that fails, or cannot be read, is unreadable; one unreadable table
//!   (or no DSDT) makes the whole test unreadable, since a name may live in it.
//!
//! Every path opened is recorded, so that tests can check that nothing else was.

use std::fs;
use std::io::{self, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::aml::Table;
use crate::paths;
use crate::read::Sysfs;

/// The most bytes of one table.
pub const MAX_TABLE: u64 = 8 << 20;
/// The most tables.
pub const MAX_TABLES: usize = 256;
/// The most bytes of every table together.
pub const MAX_TOTAL: u64 = 32 << 20;

/// The tables read, in load order: the DSDT, the SSDTs of the top folder by number, then the
/// dynamic ones by number.
#[derive(Debug, Default)]
pub struct Sources {
    pub tables: Vec<Table>,
    /// The name of each table (`DSDT`, `SSDT3`, `dynamic/SSDT1`).
    pub names: Vec<String>,
    /// How many of them are dynamic.
    pub dynamic: usize,
    /// Tables that could not be read whole, a missing DSDT included.
    pub unreadable: usize,
    /// Every path opened, in order.
    pub opened: Vec<PathBuf>,
}

impl Sources {
    /// Every table was read whole.
    pub fn complete(&self) -> bool {
        self.unreadable == 0
    }
}

/// Reads the tables of the machine (or fake tree) `sysfs`.
pub fn read(sysfs: &Sysfs) -> Sources {
    read_dirs(
        &sysfs.path(paths::ACPI_TABLES),
        &sysfs.path(paths::ACPI_TABLES_DYNAMIC),
    )
}

/// Reads the tables of a folder laid out as `/sys/firmware/acpi/tables`.
pub fn read_from(dir: &Path) -> Sources {
    read_dirs(dir, &dir.join("dynamic"))
}

fn read_dirs(dir: &Path, dynamic_dir: &Path) -> Sources {
    let mut sources = Sources::default();
    sources.unreadable += refused(dir) + refused(dynamic_dir);
    let mut wanted: Vec<(PathBuf, String)> = Vec::new();
    let mut top = numbered(dir, true);
    let dsdt = top.iter().position(|(number, _)| *number == 0);
    match dsdt {
        Some(index) => {
            let (_, name) = top.remove(index);
            wanted.push((dir.join(&name), name));
        }
        None => sources.unreadable += 1,
    }
    wanted.extend(top.into_iter().map(|(_, name)| (dir.join(&name), name)));
    let dynamic = numbered(dynamic_dir, false);
    let first_dynamic = wanted.len();
    wanted.extend(
        dynamic
            .into_iter()
            .map(|(_, name)| (dynamic_dir.join(&name), format!("dynamic/{name}"))),
    );
    if wanted.len() > MAX_TABLES {
        sources.unreadable += wanted.len() - MAX_TABLES;
        wanted.truncate(MAX_TABLES);
    }
    let mut total = 0u64;
    for (index, (path, name)) in wanted.into_iter().enumerate() {
        let signature = name.rsplit('/').next().unwrap_or(&name)[..4].to_owned();
        match open_table(&path, &mut sources.opened, MAX_TOTAL - total.min(MAX_TOTAL)) {
            Ok(bytes) => match checked(bytes, &signature) {
                Some(table) => {
                    total += table.len() as u64;
                    if index >= first_dynamic {
                        sources.dynamic += 1;
                    }
                    sources.tables.push(table);
                    sources.names.push(name);
                }
                None => sources.unreadable += 1,
            },
            Err(_) => sources.unreadable += 1,
        }
    }
    sources
}

/// The accepted names in `dir`, sorted by number: `DSDT` as 0 (only at the top), `SSDTn` as n.
fn numbered(dir: &Path, top: bool) -> Vec<(u32, String)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<(u32, String)> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| Some((table_number(&name, top)?, name)))
        .collect();
    names.sort();
    names
}

/// The tables in `dir` that hold names but are never read: `PSDT` and `OSDT`, numbered or not.
fn refused(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            ["PSDT", "OSDT"].iter().any(|signature| {
                name.strip_prefix(signature)
                    .is_some_and(|n| n.len() <= 3 && n.bytes().all(|c| c.is_ascii_digit()))
            })
        })
        .count()
}

/// The number of an accepted table name: `DSDT` (only at the top) is 0, `SSDTn` is n, for n from
/// 1 to 999 written without a leading zero, and a lone `SSDT` is 1.
pub fn table_number(name: &str, top: bool) -> Option<u32> {
    if top && name == "DSDT" {
        return Some(0);
    }
    if name == "SSDT" {
        return Some(1);
    }
    let digits = name.strip_prefix("SSDT")?;
    let plain = (1..=3).contains(&digits.len())
        && digits.bytes().all(|c| c.is_ascii_digit())
        && !digits.starts_with('0');
    if plain { digits.parse().ok() } else { None }
}

/// Opens one table, never following a link, and reads at most [`MAX_TABLE`] bytes and at most
/// `budget`.
fn open_table(path: &Path, opened: &mut Vec<PathBuf>, budget: u64) -> io::Result<Vec<u8>> {
    // A link is never opened: O_NOFOLLOW below refuses one that appears in between.
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    opened.push(path.to_owned());
    // The standard library adds O_CLOEXEC.
    let file = fs::File::options()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let metadata = file.metadata()?;
    let limit = MAX_TABLE.min(budget);
    if !metadata.file_type().is_file() || metadata.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    // One byte more than allowed tells a file that grew.
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

/// The table, if its signature, length and checksum are right.
fn checked(bytes: Vec<u8>, signature: &str) -> Option<Table> {
    let table = Table::parse(bytes).ok()?;
    (table.signature() == signature.as_bytes() && table.checksum_ok()).then_some(table)
}

/// The tables of the text `acpidump` prints, for the maintainer tool: a line `SIG @ 0x…`, then
/// lines `offset: bytes  text` with up to 16 bytes in the 48 characters after the colon. Every
/// table, with its signature, in the order printed.
pub fn acpidump_tables(text: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut tables: Vec<(String, Vec<u8>)> = Vec::new();
    let mut current: Option<(String, Vec<u8>)> = None;
    for line in text.lines() {
        if let Some((signature, _)) = line.split_once(" @ 0x")
            && signature.len() == 4
            && !line.starts_with(' ')
        {
            tables.extend(current.take());
            current = Some((signature.to_owned(), Vec::new()));
            continue;
        }
        let Some((_, bytes)) = current.as_mut() else {
            continue;
        };
        let Some((offset, data)) = line.trim_start().split_once(": ") else {
            continue;
        };
        let Ok(offset) = usize::from_str_radix(offset, 16) else {
            continue;
        };
        if offset != bytes.len() {
            return Err(format!("acpidump text: offset {offset:#x} out of order"));
        }
        let hex = data.get(..48.min(data.len())).unwrap_or(data);
        for token in hex.split_whitespace() {
            let byte = u8::from_str_radix(token, 16)
                .ok()
                .filter(|_| token.len() == 2)
                .ok_or_else(|| format!("acpidump text: {token:?} at {offset:#x}"))?;
            bytes.push(byte);
        }
    }
    tables.extend(current);
    Ok(tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dsdt_and_numbered_ssdts_are_table_names() {
        assert_eq!(table_number("DSDT", true), Some(0));
        assert_eq!(table_number("DSDT", false), None);
        assert_eq!(table_number("SSDT1", true), Some(1));
        assert_eq!(table_number("SSDT999", false), Some(999));
        assert_eq!(table_number("SSDT", true), Some(1));
        assert_eq!(table_number("SSDT", false), Some(1));
        for name in [
            "SSDT0",
            "SSDT01",
            "SSDT1000",
            "SSDTa",
            "SSDT1.bak",
            "DSDT.bak",
            "MSDM",
            "SLIC",
            "$H2O",
            "data",
            "dynamic",
            "FACP",
            "BERT",
            "ssdt1",
            "SSDT-1",
        ] {
            assert_eq!(table_number(name, true), None, "{name}");
        }
    }

    /// `bytes` as `acpidump` prints a table.
    fn dump(signature: &str, bytes: &[u8]) -> String {
        let mut text = format!("{signature} @ 0x0000000079F2B000\n");
        for (row, chunk) in bytes.chunks(16).enumerate() {
            let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02X}")).collect();
            let ascii: String = chunk
                .iter()
                .map(|b| {
                    if b.is_ascii_graphic() {
                        *b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            text.push_str(&format!(
                "    {:04X}: {:<48} {ascii}\n",
                row * 16,
                hex.join(" ")
            ));
        }
        text + "\n"
    }

    #[test]
    fn acpidump_text_gives_back_every_table() {
        let dsdt: Vec<u8> = (0..=255u8).cycle().take(300).collect();
        let ssdt: Vec<u8> = (0..37u8).collect();
        let text = format!(
            "{}{}{}",
            dump("DSDT", &dsdt),
            dump("FACP", &[1, 2, 3]),
            dump("SSDT", &ssdt)
        );
        let tables = acpidump_tables(&text).unwrap();
        let signatures: Vec<&str> = tables.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(signatures, ["DSDT", "FACP", "SSDT"]);
        assert_eq!(tables[0].1, dsdt);
        assert_eq!(tables[2].1, ssdt);
        // A line out of order, or a byte that is not two hex digits, is refused.
        let skipped = text.replacen("    0010:", "    0020:", 1);
        assert!(acpidump_tables(&skipped).is_err());
        let bad = text.replacen("    0000: 00 01", "    0000: 0G 01", 1);
        assert!(acpidump_tables(&bad).is_err());
        assert_eq!(
            acpidump_tables("sh: acpidump: command not found\n"),
            Ok(Vec::new())
        );
    }
}
