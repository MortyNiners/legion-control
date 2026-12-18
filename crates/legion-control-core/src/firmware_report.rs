//! "Test my laptop", the report: what the firmware test found ([`crate::fwtest`]), with the model
//! report ([`crate::report`]) as it is, for a report on GitHub. The user reads it, copies or saves
//! it and posts it themselves; nothing is sent.
//!
//! The app makes it and needs no root for it. The model part is [`report::collect`], unchanged,
//! under `model`. The firmware part is the answer of the service's `GetFirmwareTest`, which the
//! app already holds; making the report opens no table and calls nothing.
//!
//! Privacy:
//! * The model part keeps every rule of [`crate::report`], its format included.
//! * The firmware part is checked again here, value by value, although it comes from our own
//!   service. A value without the format its field allows is [`OMITTED`], so a service that is
//!   not ours cannot put free text in the report. The formats: the GUIDs and keys of the
//!   catalogue; object ids of two capitals or digits; NameSegs; hashes of 32 lowercase hex
//!   digits; the implementation ids of the known table; ports such as `0xB2`; small numbers; and
//!   values from fixed lists.
//! * A NameSeg or an object id that is the user's or the computer's name is omitted too.
//! * Never in it from our service: serial numbers, UUIDs, asset tags, the host name, the user
//!   name, MAC addresses, the machine id, a byte of a table, OEM table ids, memory addresses,
//!   values of `Name`s. Our service gives only names and hashes of firmware code.
//! * The only hashes are of firmware code, normalised so two laptops with the same BIOS give the
//!   same values; never of a value that differs between them.
//! * A service that is not ours can only give values of these formats. That still lets it give a
//!   serial number cut into NameSegs or object ids, or a machine id as a hash: the checks stop
//!   free text, not that. The user reads the report before posting it.

use std::{io, sync::Arc};

use serde::Serialize;
use serde_json::ser::Formatter;

use crate::{
    fwtest::{catalogue, known},
    model::{
        FirmwareTest, FunctionResult, Generation, HandlerFact, Incomplete, InterfaceFacts,
        KeyResult, MapSource, MutexFact, NotifyKind, TableFacts, UnparsedBytes, Verdict,
    },
    read::Sysfs,
    report::{self, Number, OMITTED, Report, allowed, personal},
};

/// The first key of every firmware-test report.
pub const FORMAT: &str = "legion-control-firmware-test/1";

/// The most entries of a list the report gives; a list of the service is never longer.
const MAX_ITEMS: usize = 256;
/// The highest version of the analysis the report gives.
const MAX_ENGINE: u32 = 0xFFFF;
/// The highest count of tables the report gives.
const MAX_TABLES: u32 = 4096;
/// The longest sleep the report gives, in milliseconds (an hour). A longer sleep is given as this
/// value, so `3600000` means an hour or more.
const MAX_SLEEP_MS: u32 = 3_600_000;

/// The longest text of an issue on GitHub, in characters.
pub const ISSUE_LIMIT: usize = 65_536;

/// JSON indented down to the entries of the outer lists, each entry on one line.
#[derive(Default)]
struct Lines {
    depth: usize,
    has_value: bool,
}

impl Lines {
    /// The report, its parts and the model part's lists are spread over lines; what is in them is
    /// not.
    const OBJECTS: usize = 2;
    const LISTS: usize = 3;

    fn open(&mut self) {
        self.depth += 1;
        self.has_value = false;
    }

    fn close<W: ?Sized + io::Write>(&mut self, out: &mut W, spread: usize) -> io::Result<()> {
        let line = self.has_value && self.depth <= spread;
        self.depth -= 1;
        self.has_value = true;
        if line { self.line(out) } else { Ok(()) }
    }

    fn next<W: ?Sized + io::Write>(
        &self,
        out: &mut W,
        first: bool,
        spread: usize,
    ) -> io::Result<()> {
        if !first {
            out.write_all(b",")?;
        }
        if self.depth <= spread {
            self.line(out)
        } else if first {
            Ok(())
        } else {
            out.write_all(b" ")
        }
    }

    fn line<W: ?Sized + io::Write>(&self, out: &mut W) -> io::Result<()> {
        out.write_all(b"\n")?;
        (0..self.depth).try_for_each(|_| out.write_all(b"  "))
    }
}

impl Formatter for Lines {
    fn begin_array<W: ?Sized + io::Write>(&mut self, out: &mut W) -> io::Result<()> {
        self.open();
        out.write_all(b"[")
    }

    fn end_array<W: ?Sized + io::Write>(&mut self, out: &mut W) -> io::Result<()> {
        self.close(out, Self::LISTS)?;
        out.write_all(b"]")
    }

    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        out: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.next(out, first, Self::LISTS)
    }

    fn end_array_value<W: ?Sized + io::Write>(&mut self, _: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn begin_object<W: ?Sized + io::Write>(&mut self, out: &mut W) -> io::Result<()> {
        self.open();
        out.write_all(b"{")
    }

    fn end_object<W: ?Sized + io::Write>(&mut self, out: &mut W) -> io::Result<()> {
        self.close(out, Self::OBJECTS)?;
        out.write_all(b"}")
    }

    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        out: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.next(out, first, Self::OBJECTS)
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, out: &mut W) -> io::Result<()> {
        out.write_all(b": ")
    }

    fn end_object_value<W: ?Sized + io::Write>(&mut self, _: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }
}

/// What the report needs besides the files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context {
    /// For the model part.
    pub model: report::Context,
    /// The answer of the service's firmware test, once the user ran it.
    pub firmware_test: Option<Arc<FirmwareTest>>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct FirmwareReport {
    pub format: &'static str,
    /// The `legion-control-model-report/1` report, unchanged.
    pub model: Report,
    /// The firmware part, at the top level next to `model`; left out before the test ran.
    #[serde(flatten)]
    pub test: Option<TestPart>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct TestPart {
    /// The version of the analysis: hashes of another engine are other hashes.
    pub engine: Number,
    pub tables: Tables,
    pub interfaces: Vec<Interface>,
    pub functions: Vec<Function>,
    pub keys: Vec<Key>,
    pub fans_mirrored: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Tables {
    pub count: Number,
    pub dynamic: Number,
    pub unreadable: Number,
    pub unparsed_bytes: UnparsedBytes,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Interface {
    pub guid: String,
    pub object: Option<String>,
    /// The NameSeg of the ACPI device that declares it.
    pub device: Option<String>,
    pub source: MapSource,
    pub duplicated: bool,
    pub handler: HandlerFact,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Function {
    pub function: crate::model::FirmwareFunction,
    pub verdict: Verdict,
    pub generation: Option<Generation>,
    pub implementation: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Key {
    pub key: String,
    pub verdict: Verdict,
    pub reason: Option<Incomplete>,
    pub path: Option<String>,
    pub shape: Option<String>,
    pub implementation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mutex: Option<MutexFact>,
    pub notifies: Vec<NotifyKind>,
    /// NameSegs of the fields read and written.
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    pub io_ports: Vec<String>,
    pub sleeps_ms: Number,
    pub uninit: bool,
    #[serde(rename = "loop")]
    pub loops: bool,
    pub dispatch_unfolded: bool,
    pub writes_arg: bool,
    pub known_but_unsafe: bool,
}

/// Makes the report. Blocks on the filesystem (the model part): call it from a worker thread.
pub fn collect(sysfs: &Sysfs, ctx: &Context) -> FirmwareReport {
    with_model(report::collect(sysfs, &ctx.model), ctx)
}

/// The report of a model part made elsewhere (the app's demo, which reads no files), with the
/// firmware part of `ctx`. Only the firmware part is checked, as [`collect`] checks it. The model
/// part is taken as given: it must come from [`report::collect`] or be a fixed demo value, never
/// from values read anywhere else.
pub fn with_model(model: Report, ctx: &Context) -> FirmwareReport {
    FirmwareReport {
        format: FORMAT,
        model,
        test: ctx
            .firmware_test
            .as_deref()
            .map(|test| test_part(test, &ctx.model.personal_names)),
    }
}

impl FirmwareReport {
    /// The text the user sees, copies and saves: JSON with one line per entry of its lists, ending
    /// with a newline. Fully indented, the report of a newer laptop would not fit in an issue on
    /// GitHub ([`ISSUE_LIMIT`]).
    pub fn text(&self) -> String {
        let mut text = Vec::new();
        let mut json = serde_json::Serializer::with_formatter(&mut text, Lines::default());
        if self.serialize(&mut json).is_err() {
            return String::from("\n");
        }
        text.push(b'\n');
        String::from_utf8(text).unwrap_or_default()
    }

    /// `legion-control-firmware-82RG-JUCN68WW.json`.
    pub fn file_name(&self) -> String {
        let mut parts = vec!["legion-control-firmware"];
        parts.extend(self.model.type_and_bios());
        format!("{}.json", parts.join("-"))
    }

    /// The title of the issue: `82RG JUCN68WW firmware test`.
    pub fn issue_title(&self) -> String {
        let mut parts = self.model.type_and_bios();
        parts.push("firmware test");
        parts.join(" ")
    }
}

/// The firmware part: every value of the service's answer checked again.
fn test_part(test: &FirmwareTest, names: &[String]) -> TestPart {
    let keys: Vec<String> = catalogue::keys().iter().map(|k| k.to_string()).collect();
    TestPart {
        engine: small(test.engine, MAX_ENGINE),
        tables: tables(&test.tables),
        interfaces: test
            .interfaces
            .iter()
            .take(MAX_ITEMS)
            .map(|i| interface(i, names))
            .collect(),
        functions: test
            .functions
            .iter()
            .take(MAX_ITEMS)
            .map(function)
            .collect(),
        keys: test
            .keys
            .iter()
            .take(MAX_ITEMS)
            .map(|k| key(k, &keys, names))
            .collect(),
        fans_mirrored: test.mirrored_fans,
    }
}

fn tables(t: &TableFacts) -> Tables {
    Tables {
        count: small(t.count, MAX_TABLES),
        dynamic: small(t.dynamic, MAX_TABLES),
        unreadable: small(t.unreadable, MAX_TABLES),
        unparsed_bytes: t.unparsed_bytes,
    }
}

fn interface(i: &InterfaceFacts, names: &[String]) -> Interface {
    Interface {
        guid: allowed(&i.guid, is_catalogue_guid),
        object: i.object.as_deref().map(|o| own(o, is_object_id, names)),
        device: i.device.as_deref().map(|d| own(d, is_name_seg, names)),
        source: i.source,
        duplicated: i.duplicated,
        handler: i.handler,
    }
}

fn function(f: &FunctionResult) -> Function {
    Function {
        function: f.function,
        verdict: f.verdict,
        generation: f.generation,
        implementation: f.implementation.as_deref().map(implementation),
    }
}

fn key(k: &KeyResult, keys: &[String], names: &[String]) -> Key {
    let segs = |list: &[String]| -> Vec<String> {
        list.iter()
            .take(MAX_ITEMS)
            .map(|seg| own(seg, is_name_seg, names))
            .collect()
    };
    Key {
        key: allowed(&k.key, |s| keys.iter().any(|known| known == s)),
        verdict: k.verdict,
        reason: k.reason,
        path: k.path.as_deref().map(|h| allowed(h, is_hash)),
        shape: k.shape.as_deref().map(|h| allowed(h, is_hash)),
        implementation: k.implementation.as_deref().map(implementation),
        mutex: k.mutex,
        notifies: k.notifies.iter().take(MAX_ITEMS).copied().collect(),
        reads: segs(&k.reads),
        writes: segs(&k.writes),
        io_ports: k
            .io_ports
            .iter()
            .take(MAX_ITEMS)
            .map(|p| allowed(p, is_port))
            .collect(),
        sleeps_ms: Number::Value(i64::from(k.sleeps_ms.min(MAX_SLEEP_MS))),
        uninit: k.uninit,
        loops: k.loops,
        dispatch_unfolded: k.dispatch_unfolded,
        writes_arg: k.writes_arg,
        known_but_unsafe: k.known_but_unsafe,
    }
}

/// `value` when it has the format and is not one of the personal names, else [`OMITTED`].
fn own(value: &str, format: impl Fn(&str) -> bool, names: &[String]) -> String {
    personal(allowed(value, format), names)
}

/// An id of the known table (`g1-fan-a`), else [`OMITTED`].
fn implementation(id: &str) -> String {
    allowed(id, |s| {
        catalogue::is_implementation(s) && known::KNOWN.iter().any(|row| row.implementation == s)
    })
}

/// `n` when it is at most `max`, else [`OMITTED`].
fn small(n: u32, max: u32) -> Number {
    if n <= max {
        Number::Value(i64::from(n))
    } else {
        Number::Omitted(OMITTED)
    }
}

fn is_catalogue_guid(s: &str) -> bool {
    catalogue::INTERFACES.iter().any(|i| i.guid == s)
}

/// `AA`, `B2`: two capitals or digits.
fn is_object_id(s: &str) -> bool {
    s.len() == 2
        && s.bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// An ACPI NameSeg: a capital or `_`, then three capitals, digits or `_`.
fn is_name_seg(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 4
        && (b[0].is_ascii_uppercase() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

/// 32 lowercase hex digits.
fn is_hash(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// A SystemIO port: `0xB2`, `0x3F8`.
fn is_port(s: &str) -> bool {
    s.strip_prefix("0x").is_some_and(|hex| {
        (2..=4).contains(&hex.len())
            && hex
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
    })
}

#[cfg(test)]
mod tests;
