//! The maintainers' tool of the firmware test: the same analysis as the service's, with what only
//! maintainers see, and the generator of the known table.
//!
//! * `firmware-facts facts <tables> [--wmi-device GUID=OBJ@\_SB.DEV]…` prints, as JSON, the facts of
//!   every key of the catalogue: verdict, handler, hashes, property check, fields, and for an
//!   unparsed key the calls and names that stop it (`gaps`); the unparsed bytes of each table,
//!   between declarations and in every method body (`bodies`, which the service never reads
//!   whole); and the answer the service would give. `<tables>` is a folder with
//!   `DSDT` and `SSDTn` (and `dynamic/SSDTn`, as `/sys/firmware/acpi/tables`, which needs root),
//!   a folder with `dsdt.dat` and `ssdtN.dat` (or `.bin`), or the text `acpidump` prints. On the
//!   live folder the kernel's WMI devices give the map; elsewhere `_WDG`, or `--wmi-device` for a
//!   GUID whose `_WDG` is a method. Without any SSDT the facts say `"partial": true` (a name may
//!   live in a table that is not there, and a name searched upward may find another object).
//! * `firmware-facts emit --review <file.tsv> [--facts <facts.json>]… [--allow-partial]` prints
//!   `known.rs` with the rows of a review: tab-separated `key, path, implementation, class, unit,
//!   mul, div, evidence, note`, where class is `getter` or `avoid:<reason>` (`holds-mutex`,
//!   `notifies`, `writes-hardware`, `uninit-local`, `side-effect-read`, `broken-aml`,
//!   `unit-unproven`), unit is `rpm`, `celsius`, `mode` or `flag`, evidence `static` or `run`; the
//!   note never leaves the review. A getter row needs a sample in the facts given whose code
//!   passes the property check; partial facts are refused unless `--allow-partial`. Everything
//!   above `KNOWN` is kept as it is in the source this tool was built from.
//!
//! The facts stay with the maintainer: they name the handler's path and are made from firmware
//! that is not ours to publish. Only `known.rs` (keys, hashes, ids, classes) is committed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Value as Json, json};

use legion_control_core::aml::namespace::path_text;
use legion_control_core::aml::{Kind, Limits, Namespace, ObjKind, Table};
use legion_control_core::fwtest::catalogue;
use legion_control_core::fwtest::known::{AvoidReason, Class, ENGINE, Evidence, Key, Known, Unit};
use legion_control_core::fwtest::sources::{self, Sources};
use legion_control_core::fwtest::wmi_map::{LiveMap, Location};
use legion_control_core::fwtest::{self, Analysis};
use legion_control_core::read::Sysfs;

/// The source of the known table this tool was built with: `emit` keeps what is above the rows.
const KNOWN_SOURCE: &str = include_str!("../src/fwtest/known.rs");
/// The line the rows follow.
const ROWS_START: &str = "pub const KNOWN: &[Known] = &[\n";

const USAGE: &str = "usage: firmware-facts facts <tables folder | acpidump.txt> \
                     [--wmi-device GUID=OBJ@\\_SB.DEV]...\n       \
                     firmware-facts emit --review <review.tsv> [--facts <facts.json>]... \
                     [--allow-partial]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("facts") => facts(&args[1..]),
        Some("emit") => emit(&args[1..]),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("firmware-facts: {err}");
            ExitCode::from(2)
        }
    }
}

// facts

fn facts(args: &[String]) -> Result<String, String> {
    let mut input = None;
    let mut map = LiveMap::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--wmi-device" => {
                let value = rest.next().ok_or("--wmi-device needs GUID=OBJ@\\_SB.DEV")?;
                map.add(value)?;
            }
            other if input.is_none() => input = Some(PathBuf::from(other)),
            other => return Err(format!("unexpected {other:?}\n{USAGE}")),
        }
    }
    let input = input.ok_or(USAGE)?;
    let (sources, mut live) = read_input(&input)?;
    live.entries.extend(map.entries);
    let partial = !sources
        .names
        .iter()
        .any(|name| name.to_ascii_uppercase().contains("SSDT"));
    if partial {
        eprintln!("firmware-facts: no SSDT: the facts are partial");
    }
    let analysis = fwtest::analyse(&sources, &live, fwtest::known::KNOWN);
    Ok(report(&sources, &analysis, partial))
}

/// The tables and the live map of `input`.
fn read_input(input: &Path) -> Result<(Sources, LiveMap), String> {
    if input.is_dir() {
        if input.join("DSDT").exists() {
            let sources = sources::read_from(input);
            let live = fs::canonicalize(input)
                .ok()
                .filter(|dir| dir == Path::new(legion_control_core::paths::ACPI_TABLES))
                .map(|_| LiveMap::read(&Sysfs::new("/")))
                .unwrap_or_default();
            return Ok((sources, live));
        }
        return Ok((dat_files(input)?, LiveMap::default()));
    }
    let text = fs::read_to_string(input).map_err(|err| format!("{}: {err}", input.display()))?;
    Ok((acpidump(&text)?, LiveMap::default()))
}

/// `dsdt.dat` and `ssdtN.dat` (any case, or `.bin`), the SSDTs by number.
fn dat_files(dir: &Path) -> Result<Sources, String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let mut dsdt = None;
    let mut ssdts: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(stem) = name
            .strip_suffix(".dat")
            .or_else(|| name.strip_suffix(".bin"))
        else {
            continue;
        };
        if stem == "dsdt" {
            dsdt = Some(entry.path());
        } else if let Some(n) = stem
            .strip_prefix("ssdt")
            .and_then(|n| n.parse::<u32>().ok())
        {
            ssdts.push((n, entry.path()));
        }
    }
    ssdts.sort();
    let dsdt = dsdt.ok_or_else(|| format!("{}: no dsdt.dat", dir.display()))?;
    let mut sources = Sources::default();
    let files = std::iter::once(("DSDT", dsdt)).chain(ssdts.into_iter().map(|(_, p)| ("SSDT", p)));
    for (signature, path) in files {
        let bytes = fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        add_table(&mut sources, &name, signature, bytes);
    }
    Ok(sources)
}

/// The DSDT and the SSDTs of `acpidump` text.
fn acpidump(text: &str) -> Result<Sources, String> {
    let mut tables = sources::acpidump_tables(text)?;
    let mut sources = Sources::default();
    let dsdt = tables.iter().position(|(sig, _)| sig == "DSDT");
    let dsdt = dsdt.ok_or("acpidump text: no DSDT")?;
    let (signature, bytes) = tables.remove(dsdt);
    add_table(&mut sources, &signature, "DSDT", bytes);
    for (index, (signature, bytes)) in tables.into_iter().enumerate() {
        if signature == "SSDT" {
            add_table(&mut sources, &format!("SSDT#{}", index + 1), "SSDT", bytes);
        }
    }
    Ok(sources)
}

fn add_table(sources: &mut Sources, name: &str, signature: &str, bytes: Vec<u8>) {
    match Table::parse(bytes) {
        Ok(table) if table.signature() == signature.as_bytes() && table.checksum_ok() => {
            sources.tables.push(table);
            sources.names.push(name.to_owned());
        }
        Ok(_) => {
            eprintln!("firmware-facts: {name}: wrong signature or checksum");
            sources.unreadable += 1;
        }
        Err(err) => {
            eprintln!("firmware-facts: {name}: {err}");
            sources.unreadable += 1;
        }
    }
}

/// The facts as JSON.
fn report(sources: &Sources, analysis: &Analysis, partial: bool) -> String {
    let tables: Vec<Json> = sources
        .names
        .iter()
        .zip(&sources.tables)
        .enumerate()
        .map(|(index, (name, table))| {
            json!({
                "name": name,
                "bytes": table.len(),
                "unparsed_bytes": analysis.unparsed.get(index).copied(),
            })
        })
        .collect();
    let interfaces: Vec<Json> = analysis
        .interfaces
        .iter()
        .map(|detail| {
            let (location, duplicated) = match detail.location {
                Location::Missing => ("missing", false),
                Location::Ambiguous { duplicated } => ("ambiguous", duplicated),
                Location::Found(_) => ("found", false),
            };
            json!({
                "interface": detail.interface.name,
                "guid": detail.interface.guid,
                "location": location,
                "duplicated": duplicated,
                "device": detail.place.as_ref().map(|p| path_text(&p.device)),
                "object": detail.place.as_ref().map(|p| p.object.clone()),
                "source": detail.place.as_ref().map(|p| p.source),
                "flags": detail.place.as_ref().and_then(|p| p.flags),
            })
        })
        .collect();
    let keys: Vec<Json> = analysis
        .keys
        .iter()
        .map(|detail| {
            let mut value = serde_json::to_value(&detail.result).expect("a key result");
            let object = value.as_object_mut().expect("an object");
            object.insert("handler".into(), json!(detail.handler));
            if !detail.gaps.is_empty() {
                object.insert("gaps".into(), json!(detail.gaps));
            }
            if let Some(hashes) = &detail.hashes {
                object.insert("callees".into(), json!(hashes.callees));
            }
            if let Some(check) = &detail.check {
                object.insert("passes".into(), json!(check.passes()));
                let failures: Vec<String> =
                    check.failures.iter().map(|f| format!("{f:?}")).collect();
                object.insert("failures".into(), json!(failures));
            }
            value
        })
        .collect();
    let value = json!({
        "engine": ENGINE,
        "partial": partial,
        "tables": tables,
        "bodies": bodies(sources),
        "unreadable": sources.unreadable,
        "interfaces": interfaces,
        "keys": keys,
        "firmware_test": analysis.result,
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("JSON of plain values")
    )
}

/// Every method body of every table decoded, as only maintainers need: the service reads the
/// bodies of the handlers and their closure alone. Per table, the methods, those with bytes that
/// could not be decoded, those bytes, and the first few such methods with the error.
fn bodies(sources: &Sources) -> Json {
    let Ok(ns) = Namespace::load(sources.tables.clone(), Limits::DEFAULT) else {
        return json!("too complex");
    };
    let mut per_table: Vec<(u64, u64, u64, Vec<Json>)> =
        vec![(0, 0, 0, Vec::new()); ns.tables().len()];
    for (id, object) in ns.objects().iter().enumerate() {
        let ObjKind::Method(method) = &object.kind else {
            continue;
        };
        let Some(row) = per_table.get_mut(usize::from(method.body.table)) else {
            continue;
        };
        row.0 += 1;
        match ns.body(id) {
            Ok(body) if body.is_complete() => {}
            Ok(body) => {
                row.1 += 1;
                let bytes: u64 = body.unparsed.iter().map(|span| u64::from(span.len())).sum();
                row.2 += bytes;
                let mut errors = Vec::new();
                for term in &body.terms {
                    term.walk(&mut |node| {
                        if let Kind::Err(err) = &node.kind {
                            errors.push(format!("{err} at {:#x}", node.at));
                        }
                    });
                }
                if row.3.len() < 8 {
                    row.3.push(json!({
                        "method": path_text(&object.path),
                        "bytes": bytes,
                        "errors": errors,
                    }));
                }
            }
            Err(err) => {
                row.1 += 1;
                row.2 += u64::from(method.body.len());
                if row.3.len() < 8 {
                    row.3.push(json!({
                        "method": path_text(&object.path),
                        "bytes": method.body.len(),
                        "errors": [err.to_string()],
                    }));
                }
            }
        }
    }
    let rows: Vec<Json> = sources
        .names
        .iter()
        .zip(per_table)
        .map(|(name, (methods, failing, bytes, examples))| {
            json!({
                "name": name,
                "methods": methods,
                "methods_unparsed": failing,
                "unparsed_bytes": bytes,
                "examples": examples,
            })
        })
        .collect();
    json!(rows)
}

// emit

fn emit(args: &[String]) -> Result<String, String> {
    let mut review = None;
    let mut samples: Vec<Json> = Vec::new();
    let mut allow_partial = false;
    let mut partial: Vec<String> = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--allow-partial" {
            allow_partial = true;
            continue;
        }
        let value = rest.next().ok_or_else(|| format!("{arg} needs a file"))?;
        match arg.as_str() {
            "--review" => review = Some(PathBuf::from(value)),
            "--facts" => {
                let text = fs::read_to_string(value).map_err(|err| format!("{value}: {err}"))?;
                let json: Json =
                    serde_json::from_str(&text).map_err(|err| format!("{value}: {err}"))?;
                if json["engine"] != json!(ENGINE) {
                    return Err(format!("{value}: facts of another engine"));
                }
                if json["partial"] != json!(false) {
                    partial.push(value.clone());
                }
                samples.push(json);
            }
            other => return Err(format!("unexpected {other:?}\n{USAGE}")),
        }
    }
    if !partial.is_empty() && !allow_partial {
        return Err(format!(
            "partial facts (no SSDT): {}; give --allow-partial to use them",
            partial.join(", ")
        ));
    }
    let review = review.ok_or(USAGE)?;
    let text = fs::read_to_string(&review).map_err(|err| format!("{}: {err}", review.display()))?;
    let mut rows = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') || line.starts_with("key\t") {
            continue;
        }
        let row = parse_row(line).map_err(|err| format!("line {}: {err}", number + 1))?;
        if matches!(row.class, Class::Getter { .. }) && !sampled(&samples, &row) {
            return Err(format!(
                "line {}: {} {}: no sample of this getter passes the property check",
                number + 1,
                row.key,
                row.path
            ));
        }
        rows.push(row);
    }
    let order = catalogue::keys();
    rows.sort_by_key(|row| (order.iter().position(|key| *key == row.key), row.path));
    catalogue::check_known(&rows)?;
    let start = KNOWN_SOURCE
        .find(ROWS_START)
        .ok_or("known.rs has no `pub const KNOWN` line")?;
    let mut out = KNOWN_SOURCE[..start + ROWS_START.len()].to_owned();
    for row in &rows {
        out.push_str(&format!(
            "    Known {{ key: {}, path: \"{}\", implementation: \"{}\", class: {} }},\n",
            key_code(&row.key),
            row.path,
            row.implementation,
            class_code(&row.class)
        ));
    }
    out.push_str("];\n");
    Ok(out)
}

/// A sample of the facts given has this key and path, and its code passes the property check.
fn sampled(samples: &[Json], row: &Known) -> bool {
    let key = row.key.to_string();
    samples.iter().any(|facts| {
        facts["keys"].as_array().is_some_and(|keys| {
            keys.iter().any(|k| {
                k["key"] == json!(key) && k["path"] == json!(row.path) && k["passes"] == json!(true)
            })
        })
    })
}

fn parse_row(line: &str) -> Result<Known, String> {
    let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
    let cell = |i: usize| cells.get(i).copied().unwrap_or("");
    let key = parse_key(cell(0)).ok_or_else(|| format!("{:?} is not a key", cell(0)))?;
    let path = leak(cell(1));
    let implementation = leak(cell(2));
    let class = match cell(3) {
        "getter" => {
            let unit = match cell(4) {
                "rpm" => Unit::Rpm,
                "celsius" => Unit::Celsius,
                "mode" => Unit::Mode,
                "flag" => Unit::Flag,
                other => return Err(format!("{other:?} is not a unit")),
            };
            let number = |i: usize| {
                cell(i)
                    .parse::<u16>()
                    .map_err(|_| format!("{:?} is not a scale", cell(i)))
            };
            let evidence = match cell(7) {
                "static" => Evidence::Static,
                "run" => Evidence::Run,
                other => return Err(format!("{other:?} is not an evidence")),
            };
            Class::Getter {
                unit,
                mul: number(5)?,
                div: number(6)?,
                evidence,
            }
        }
        avoid => {
            let reason = match avoid.strip_prefix("avoid:") {
                Some("holds-mutex") => AvoidReason::HoldsMutex,
                Some("notifies") => AvoidReason::Notifies,
                Some("writes-hardware") => AvoidReason::WritesHardware,
                Some("uninit-local") => AvoidReason::UninitLocal,
                Some("side-effect-read") => AvoidReason::SideEffectRead,
                Some("broken-aml") => AvoidReason::BrokenAml,
                Some("unit-unproven") => AvoidReason::UnitUnproven,
                _ => return Err(format!("{avoid:?} is not a class")),
            };
            Class::Avoid(reason)
        }
    };
    Ok(Known {
        key,
        path,
        implementation,
        class,
    })
}

/// The tool runs once: the strings of its rows may live as long as it does.
fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

/// The key of the catalogue written `text` (as the report writes it).
fn parse_key(text: &str) -> Option<Key> {
    catalogue::keys()
        .into_iter()
        .find(|key| key.to_string().eq_ignore_ascii_case(text))
}

fn key_code(key: &Key) -> String {
    match key {
        Key::Gz(m) => format!("Key::Gz({m})"),
        Key::Fan(m, None) => format!("Key::Fan({m}, None)"),
        Key::Fan(m, Some(sub)) => format!("Key::Fan({m}, Some({sub}))"),
        Key::Other(m, id) => format!("Key::Other({m}, 0x{id:08X})"),
        Key::Cpu(m) => format!("Key::Cpu({m})"),
        Key::Gpu(m) => format!("Key::Gpu({m})"),
        Key::Block(guid) => format!("Key::Block(\"{guid}\")"),
    }
}

fn class_code(class: &Class) -> String {
    match class {
        Class::Getter {
            unit,
            mul,
            div,
            evidence,
        } => {
            let scale = format!("mul: {mul}, div: {div}");
            let evidence = format!("evidence: Evidence::{evidence:?}");
            format!("Class::Getter {{ unit: Unit::{unit:?}, {scale}, {evidence} }}")
        }
        Class::Avoid(reason) => format!("Class::Avoid(AvoidReason::{reason:?})"),
        Class::Setter => "Class::Setter".to_owned(),
    }
}
