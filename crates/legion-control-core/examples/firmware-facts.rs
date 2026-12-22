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
//! * `firmware-facts emit --kernel --review <file.tsv> --manifests <file.tsv> --facts <facts.json>…
//!   --out <repository>` writes `known.rs` with the manifests of the sensors module too
//!   (`KERNEL`), and the same in C, `kernel/sensors/lcs_known.h`. Tab-separated, `-` for nothing:
//!   `manifest, id, interface (GZ|FAN|OTHER), device, object, uid, handler, raw,
//!   wdg (static|method:<raw>), buffers (comma), fan test data
//!   (absent|unusable:<object>:<raw>:<name>:<raw>), source (dump:<name>[,<name>]), note`;
//!   `ref, id, kind (field|region|mutex|name|method), scope, name, path, raw, geometry`;
//!   `channel, id, type (fan|temp), index, key, path, label`. A manifest comes only from tables:
//!   each facts file of its source (`<name>.json`) must be whole and give every value again, and
//!   on no facts given may two manifests give the same channel. The unit and scale are those of
//!   the getter row of the key and path.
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
use legion_control_core::fwtest::kernel::{self, KernelDetail, WdgReview};
use legion_control_core::fwtest::known::{
    AvoidReason, Channel, Class, ENGINE, Evidence, Key, Known, Manifest, RawRef, RefKind,
    SensorInterface, SensorKind, Unit, UnusableFanTest, Wdg,
};
use legion_control_core::fwtest::sources::{self, Sources};
use legion_control_core::fwtest::wmi_map::{LiveMap, Location};
use legion_control_core::fwtest::{self, Analysis};
use legion_control_core::read::Sysfs;

/// The source of the known table this tool was built with: `emit` keeps what is above the rows.
const KNOWN_SOURCE: &str = include_str!("../src/fwtest/known.rs");
/// The line the rows follow.
const ROWS_START: &str = "pub const KNOWN: &[Known] = &[\n";
/// The line the manifests follow.
const MANIFESTS_START: &str = "pub const KERNEL: &[Manifest] = &[\n";
/// The line after the rows and after the manifests.
const LIST_END: &str = "];\n";
/// What `emit --kernel` writes, below the repository's folder.
const KNOWN_FILE: &str = "crates/legion-control-core/src/fwtest/known.rs";
const HEADER_FILE: &str = "kernel/sensors/lcs_known.h";

const USAGE: &str = "usage: firmware-facts facts <tables folder | acpidump.txt> \
                     [--wmi-device GUID=OBJ@\\_SB.DEV]...\n       \
                     firmware-facts emit --review <review.tsv> [--facts <facts.json>]... \
                     [--allow-partial]\n       \
                     firmware-facts emit --kernel --review <review.tsv> --manifests \
                     <manifests.tsv> --facts <facts.json>... --out <repository>";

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
    let mut sources = Sources::default();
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
        } else if stem.starts_with("psdt") || stem.starts_with("osdt") {
            unread(&mut sources, stem);
        } else if let Some(n) = stem
            .strip_prefix("ssdt")
            .and_then(|n| n.parse::<u32>().ok())
        {
            ssdts.push((n, entry.path()));
        }
    }
    ssdts.sort();
    let dsdt = dsdt.ok_or_else(|| format!("{}: no dsdt.dat", dir.display()))?;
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
        } else if ["PSDT", "OSDT"].contains(&signature.as_str()) {
            unread(&mut sources, &signature);
        }
    }
    Ok(sources)
}

/// A table that the interpreter loads too, but that no reader here takes: names may live in it.
fn unread(sources: &mut Sources, name: &str) {
    eprintln!("firmware-facts: {name} is not read");
    sources.unreadable += 1;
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
        "kernel": analysis.kernel.as_ref().map(kernel_facts),
        "firmware_test": analysis.result,
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("JSON of plain values")
    )
}

/// What the sensors module would find, with everything a manifest needs.
fn kernel_facts(detail: &KernelDetail) -> Json {
    let reviews: Vec<Json> = detail
        .reviews
        .iter()
        .map(|review| {
            let wdg = match &review.wdg {
                WdgReview::Static => json!({"kind": "static"}),
                WdgReview::Unknown => json!({"kind": "unknown"}),
                WdgReview::Method { raw, buffers } => match buffers {
                    Ok(buffers) => {
                        let names: Vec<&str> = buffers.iter().map(|seg| seg.as_str()).collect();
                        json!({"kind": "method", "raw": raw, "buffers": names})
                    }
                    Err(why) => json!({"kind": "method", "raw": raw, "refused": why}),
                },
            };
            let fan_test = review.fan_test.as_ref().map(|test| {
                json!({
                    "form": test.form,
                    "object": test.handler.as_ref().map(|(object, _)| object),
                    "raw": test.handler.as_ref().map(|(_, raw)| raw),
                    "data": test.data.as_ref().map(|(seg, _)| seg.as_str()),
                    "data_raw": test.data.as_ref().map(|(_, raw)| raw),
                    "machine_specific": test.machine_specific,
                })
            });
            let getters: Vec<Json> = review
                .getters
                .iter()
                .map(|getter| {
                    let refs: Vec<Json> = getter
                        .refs
                        .iter()
                        .map(|found| {
                            json!({
                                "kind": ref_kind(found.kind),
                                "scope": path_text(&found.scope),
                                "name": found.name.to_string(),
                                "path": path_text(&found.path),
                                "raw": found.raw,
                                "geometry": found.geometry,
                            })
                        })
                        .collect();
                    json!({
                        "key": getter.key.to_string(),
                        "path": getter.path,
                        "refs": refs,
                        "refused": getter.refused,
                    })
                })
                .collect();
            json!({
                "interface": review.interface.interface().name,
                "device": path_text(&review.device),
                "object": review.object,
                "uid": review.uid,
                "handler": path_text(&review.handler),
                "raw": review.raw,
                "bytes": review.bytes,
                "machine_specific": review.machine_specific,
                "wdg": wdg,
                "fan_test": fan_test,
                "getters": getters,
            })
        })
        .collect();
    json!({"nodes": detail.nodes, "reviews": reviews})
}

fn ref_kind(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Field => "field",
        RefKind::Region => "region",
        RefKind::Mutex => "mutex",
        RefKind::Name => "name",
        RefKind::Method => "method",
    }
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
    let (mut with_kernel, mut manifests, mut out_dir) = (false, None, None);
    // The name of each sample: its file's, without `.json`.
    let mut names: Vec<String> = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--allow-partial" {
            allow_partial = true;
            continue;
        }
        if arg == "--kernel" {
            with_kernel = true;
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
                let stem = Path::new(value).file_stem().unwrap_or_default();
                names.push(stem.to_string_lossy().into_owned());
            }
            "--manifests" => manifests = Some(PathBuf::from(value)),
            "--out" => out_dir = Some(PathBuf::from(value)),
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
    let mut kernel_files = None;
    if with_kernel {
        let (Some(file), Some(dir)) = (manifests, out_dir) else {
            return Err(USAGE.to_owned());
        };
        let text = fs::read_to_string(&file).map_err(|err| format!("{}: {err}", file.display()))?;
        let facts: Vec<(&str, &Json)> = names.iter().map(String::as_str).zip(&samples).collect();
        let manifests = read_manifests(&text, &rows, &facts)?;
        let start = out
            .find(MANIFESTS_START)
            .ok_or("known.rs has no `pub const KERNEL` line")?
            + MANIFESTS_START.len();
        let end = out[start..].find(LIST_END).ok_or("KERNEL has no end")?;
        let code: String = manifests.iter().map(manifest_code).collect();
        out.replace_range(start..start + end, &code);
        kernel_files = Some((dir, manifests));
    } else if manifests.is_some() || out_dir.is_some() {
        return Err(USAGE.to_owned());
    }
    for row in &rows {
        out.push_str(&format!(
            "    Known {{ key: {}, path: \"{}\", implementation: \"{}\", class: {} }},\n",
            key_code(&row.key),
            row.path,
            row.implementation,
            class_code(&row.class)
        ));
    }
    out.push_str(LIST_END);
    let Some((dir, manifests)) = kernel_files else {
        return Ok(out);
    };
    let write = |file: &str, text: &str| {
        let path = dir.join(file);
        fs::write(&path, text).map_err(|err| format!("{}: {err}", path.display()))
    };
    write(HEADER_FILE, &kernel::c_header(&manifests))?;
    write(KNOWN_FILE, &out)?;
    Ok(format!(
        "{} rows and {} manifests written\n",
        rows.len(),
        manifests.len()
    ))
}

// emit --kernel

/// A manifest of the review being read, with the cells only `emit` uses.
struct Draft {
    manifest: Manifest,
    /// The facts files it comes from.
    sources: Vec<String>,
    refs: Vec<(RawRef, String)>,
    channels: Vec<(Channel, String)>,
}

/// The manifests of the review `text`, checked against the getter rows and the facts.
fn read_manifests(
    text: &str,
    known: &[Known],
    facts: &[(&str, &Json)],
) -> Result<Vec<Manifest>, String> {
    let mut drafts: Vec<Draft> = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
        read_record(&cells, known, &mut drafts)
            .map_err(|err| format!("manifests, line {}: {err}", number + 1))?;
    }
    let mut manifests = Vec::new();
    for draft in drafts {
        let id = draft.manifest.id;
        for source in &draft.sources {
            let (_, found) = facts
                .iter()
                .find(|(name, _)| name == source)
                .ok_or_else(|| format!("{id}: no facts of {source} given"))?;
            reproduced(&draft, found).map_err(|err| format!("{id}: {source}: {err}"))?;
        }
        let refs: Vec<RawRef> = draft.refs.iter().map(|(found, _)| *found).collect();
        let channels: Vec<Channel> = draft.channels.iter().map(|(channel, _)| *channel).collect();
        manifests.push(Manifest {
            refs: Vec::leak(refs),
            channels: Vec::leak(channels),
            ..draft.manifest
        });
    }
    kernel::check_manifests(&manifests, known)?;
    for (name, found) in facts {
        let both: Vec<&Manifest> = manifests
            .iter()
            .filter(|m| matches_facts(m, found))
            .collect();
        let channels = both
            .iter()
            .flat_map(|m| m.channels)
            .map(|c| (c.kind as u8, c.index));
        let mut seen = Vec::new();
        for channel in channels {
            if seen.contains(&channel) {
                let ids: Vec<&str> = both.iter().map(|m| m.id).collect();
                return Err(format!(
                    "{name}: {} give the same channel",
                    ids.join(" and ")
                ));
            }
            seen.push(channel);
        }
    }
    Ok(manifests)
}

fn read_record(cells: &[&str], known: &[Known], drafts: &mut Vec<Draft>) -> Result<(), String> {
    let cell = |i: usize| cells.get(i).copied().unwrap_or("");
    if cell(0) == "manifest" {
        drafts.push(read_manifest(cell)?);
        return Ok(());
    }
    let draft = drafts
        .iter_mut()
        .find(|draft| draft.manifest.id == cell(1))
        .ok_or_else(|| format!("no manifest {:?} above", cell(1)))?;
    match cell(0) {
        "ref" => {
            let kinds = [
                RefKind::Field,
                RefKind::Region,
                RefKind::Mutex,
                RefKind::Name,
                RefKind::Method,
            ];
            let kind = kinds.into_iter().find(|kind| ref_kind(*kind) == cell(2));
            let found = RawRef {
                kind: kind.ok_or_else(|| format!("{:?} is not a kind", cell(2)))?,
                scope: leak(cell(3)),
                name: leak(cell(4)),
                path: leak(cell(5)),
                raw: leak(cell(6)),
            };
            draft.refs.push((found, cell(7).to_owned()));
        }
        "channel" => {
            let kind = match cell(2) {
                "fan" => SensorKind::Fan,
                "temp" => SensorKind::Temp,
                other => return Err(format!("{other:?} is not a channel type")),
            };
            let key = parse_key(cell(4)).ok_or_else(|| format!("{:?} is not a key", cell(4)))?;
            let row = known
                .iter()
                .find(|row| row.key == key && row.path == cell(5));
            let Some(Class::Getter { mul, div, .. }) = row.map(|row| row.class) else {
                return Err(format!("{key} {:?} is not a getter row", cell(5)));
            };
            let channel = Channel {
                kind,
                index: cell(3)
                    .parse()
                    .map_err(|_| format!("{:?} is not a channel number", cell(3)))?,
                label: leak(cell(6)),
                key,
                mul,
                div,
            };
            draft.channels.push((channel, cell(5).to_owned()));
        }
        other => return Err(format!("{other:?} is not a record")),
    }
    Ok(())
}

fn read_manifest<'a>(cell: impl Fn(usize) -> &'a str) -> Result<Draft, String> {
    let interface = SensorInterface::ALL
        .into_iter()
        .find(|interface| interface.interface().name == cell(2))
        .ok_or_else(|| format!("{:?} is not an interface", cell(2)))?;
    let wdg = match (cell(8).split_once(':'), cell(9)) {
        (None, "-") if cell(8) == "static" => Wdg::Static,
        (Some(("method", raw)), buffers) => {
            let buffers: Vec<&'static str> = buffers.split(',').map(leak).collect();
            Wdg::Method {
                raw: leak(raw),
                buffers: Vec::leak(buffers),
            }
        }
        _ => return Err(format!("_WDG {:?} with {:?}", cell(8), cell(9))),
    };
    let test: Vec<&str> = cell(10).split(':').collect();
    let unusable_fan_test = match test[..] {
        ["absent"] => None,
        ["unusable", object, raw, data, data_raw] => Some(UnusableFanTest {
            object: leak(object),
            raw: leak(raw),
            data: leak(data),
            data_raw: leak(data_raw),
        }),
        _ => return Err(format!("Fan Test Data {:?}", cell(10))),
    };
    // Reports never make a manifest: their digests are claims, and nobody read the code.
    let sources = cell(11)
        .strip_prefix("dump:")
        .filter(|names| !names.is_empty())
        .ok_or_else(|| format!("the source {:?} is not a dump", cell(11)))?;
    Ok(Draft {
        manifest: Manifest {
            id: leak(cell(1)),
            interface,
            device: leak(cell(3)),
            uid: leak(cell(5)),
            object: leak(cell(4)),
            wdg,
            handler: leak(cell(6)),
            raw: leak(cell(7)),
            refs: &[],
            channels: &[],
            unusable_fan_test,
        },
        sources: sources.split(',').map(str::to_owned).collect(),
        refs: Vec::new(),
        channels: Vec::new(),
    })
}

/// The handler of the manifest's interface in `facts`, when it is the manifest's and its `_WDG`
/// is too.
fn review_of<'f>(manifest: &Manifest, facts: &'f Json) -> Result<&'f Json, String> {
    let name = manifest.interface.interface().name;
    let review = facts["kernel"]["reviews"]
        .as_array()
        .and_then(|reviews| reviews.iter().find(|r| r["interface"] == json!(name)))
        .ok_or_else(|| format!("no handler of {name}"))?;
    let want = [
        ("device", manifest.device),
        ("object", manifest.object),
        ("uid", manifest.uid),
        ("handler", manifest.handler),
        ("raw", manifest.raw),
    ];
    for (what, value) in want {
        if review[what] != json!(value) {
            return Err(format!("{what} is {}", review[what]));
        }
    }
    let wdg = match &manifest.wdg {
        Wdg::Static => json!({"kind": "static"}),
        Wdg::Method { raw, buffers } => json!({"kind": "method", "raw": raw, "buffers": buffers}),
    };
    if review["wdg"] != wdg {
        return Err(format!("_WDG is {}", review["wdg"]));
    }
    Ok(review)
}

fn matches_facts(manifest: &Manifest, facts: &Json) -> bool {
    review_of(manifest, facts).is_ok()
}

/// `facts` gives every value of `draft` again.
fn reproduced(draft: &Draft, facts: &Json) -> Result<(), String> {
    if facts["partial"] != json!(false) || facts["unreadable"] != json!(0) {
        return Err("partial facts".to_owned());
    }
    if facts["firmware_test"]["kernel"]["index"] != json!("whole") {
        return Err("the module does not read these tables".to_owned());
    }
    let review = review_of(&draft.manifest, facts)?;
    if !review["machine_specific"].is_null() {
        return Err(format!("machine-specific: {}", review["machine_specific"]));
    }
    let test = &review["fan_test"];
    match &draft.manifest.unusable_fan_test {
        None => {
            if draft.manifest.interface.mainline_fans() && test["form"] != json!("absent") {
                return Err(format!("the Fan Test Data is {}", test["form"]));
            }
        }
        Some(want) => {
            let want = json!({
                "form": "package",
                "object": want.object,
                "raw": want.raw,
                "data": want.data,
                "data_raw": want.data_raw,
                "machine_specific": null,
            });
            if *test != want {
                return Err(format!("the Fan Test Data is {test}"));
            }
        }
    }
    let mut refs: Vec<&Json> = Vec::new();
    for (channel, path) in &draft.channels {
        let key = json!(channel.key.to_string());
        let getter = review["getters"]
            .as_array()
            .and_then(|getters| getters.iter().find(|g| g["key"] == key))
            .ok_or_else(|| format!("{key} is not recognised"))?;
        if getter["path"] != json!(path) {
            return Err(format!("the path of {key} is {}", getter["path"]));
        }
        if getter["refused"] != json!([]) {
            return Err(format!("{key}: {}", getter["refused"]));
        }
        for found in getter["refs"].as_array().into_iter().flatten() {
            if !refs.contains(&found) {
                refs.push(found);
            }
        }
    }
    let listed: Vec<Json> = draft
        .refs
        .iter()
        .map(|(found, geometry)| {
            json!({
                "kind": ref_kind(found.kind),
                "scope": found.scope,
                "name": found.name,
                "path": found.path,
                "raw": found.raw,
                "geometry": geometry,
            })
        })
        .collect();
    if let Some(missing) = refs.iter().find(|found| !listed.contains(found)) {
        return Err(format!("not listed: {missing}"));
    }
    match listed.iter().find(|found| !refs.contains(found)) {
        Some(extra) => Err(format!("not used: {extra}")),
        None => Ok(()),
    }
}

fn manifest_code(manifest: &Manifest) -> String {
    let wdg = match &manifest.wdg {
        Wdg::Static => "Wdg::Static".to_owned(),
        Wdg::Method { raw, buffers } => {
            format!("Wdg::Method {{ raw: {raw:?}, buffers: &{buffers:?} }}")
        }
    };
    let mut code = format!(
        "    Manifest {{\n        id: {:?},\n        interface: SensorInterface::{:?},\n\
         \x20       device: {:?},\n        uid: {:?},\n        object: {:?},\n\
         \x20       wdg: {wdg},\n        handler: {:?},\n        raw: {:?},\n        refs: &[\n",
        manifest.id,
        manifest.interface,
        manifest.device,
        manifest.uid,
        manifest.object,
        manifest.handler,
        manifest.raw,
    );
    for found in manifest.refs {
        code.push_str(&format!(
            "            RawRef {{ kind: RefKind::{:?}, scope: {:?}, name: {:?}, path: {:?}, \
             raw: {:?} }},\n",
            found.kind, found.scope, found.name, found.path, found.raw
        ));
    }
    code.push_str("        ],\n        channels: &[\n");
    for channel in manifest.channels {
        code.push_str(&format!(
            "            Channel {{ kind: SensorKind::{:?}, index: {}, label: {:?}, key: {}, \
             mul: {}, div: {} }},\n",
            channel.kind,
            channel.index,
            channel.label,
            key_code(&channel.key),
            channel.mul,
            channel.div
        ));
    }
    let test = manifest.unusable_fan_test.as_ref().map_or_else(
        || "None".to_owned(),
        |test| {
            format!(
                "Some(UnusableFanTest {{ object: {:?}, raw: {:?}, data: {:?}, data_raw: {:?} }})",
                test.object, test.raw, test.data, test.data_raw
            )
        },
    );
    code.push_str(&format!(
        "        ],\n        unusable_fan_test: {test},\n    }},\n"
    ));
    code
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

#[cfg(test)]
mod tests {
    use super::*;
    use legion_control_core::fwtest::known::{KERNEL, KNOWN};

    /// The path hash of a getter row of the key.
    fn path(key: Key) -> &'static str {
        let mut rows = KNOWN.iter().filter(|row| row.key == key);
        let row = rows.find(|row| matches!(row.class, Class::Getter { .. }));
        row.expect("a getter row").path
    }

    /// The review's lines of a manifest, from the dump `A`.
    fn lines(m: &Manifest) -> Vec<Vec<String>> {
        let (wdg, buffers) = match &m.wdg {
            Wdg::Static => ("static".to_owned(), "-".to_owned()),
            Wdg::Method { raw, buffers } => (format!("method:{raw}"), buffers.join(",")),
        };
        let test = m
            .unusable_fan_test
            .as_ref()
            .map_or("absent".to_owned(), |t| {
                ["unusable", t.object, t.raw, t.data, t.data_raw].join(":")
            });
        let interface = m.interface.interface().name;
        let mut lines = vec![
            [
                "manifest", m.id, interface, m.device, m.object, m.uid, m.handler, m.raw, &wdg,
                &buffers, &test, "dump:A", "a note",
            ]
            .map(str::to_owned)
            .to_vec(),
        ];
        for r in m.refs {
            let kind = ref_kind(r.kind);
            let cells = [
                "ref", m.id, kind, r.scope, r.name, r.path, r.raw, "geometry",
            ];
            lines.push(cells.map(str::to_owned).to_vec());
        }
        for c in m.channels {
            let kind = match c.kind {
                SensorKind::Fan => "fan",
                SensorKind::Temp => "temp",
            };
            let (index, key) = (c.index.to_string(), c.key.to_string());
            let cells = ["channel", m.id, kind, &index, &key, path(c.key), c.label];
            lines.push(cells.map(str::to_owned).to_vec());
        }
        lines
    }

    fn text(lines: &[Vec<String>]) -> String {
        let lines: Vec<String> = lines.iter().map(|cells| cells.join("\t")).collect();
        format!("# a comment\n\n{}\n", lines.join("\n"))
    }

    /// The facts of a dump with the handlers of `manifests`.
    fn facts(manifests: &[Manifest]) -> Json {
        let reviews: Vec<Json> = manifests
            .iter()
            .map(|m| {
                let wdg = match &m.wdg {
                    Wdg::Static => json!({"kind": "static"}),
                    Wdg::Method { raw, buffers } => {
                        json!({"kind": "method", "raw": raw, "buffers": buffers})
                    }
                };
                let test = match &m.unusable_fan_test {
                    _ if !m.interface.mainline_fans() => Json::Null,
                    None => json!({"form": "absent"}),
                    Some(t) => json!({
                        "form": "package", "object": t.object, "raw": t.raw, "data": t.data,
                        "data_raw": t.data_raw, "machine_specific": null,
                    }),
                };
                let refs: Vec<Json> = m
                    .refs
                    .iter()
                    .map(|r| {
                        json!({
                            "kind": ref_kind(r.kind), "scope": r.scope, "name": r.name,
                            "path": r.path, "raw": r.raw, "geometry": "geometry",
                        })
                    })
                    .collect();
                let getters: Vec<Json> = m
                    .channels
                    .iter()
                    .map(|c| {
                        json!({
                            "key": c.key.to_string(), "path": path(c.key), "refs": refs,
                            "refused": [],
                        })
                    })
                    .collect();
                json!({
                    "interface": m.interface.interface().name, "device": m.device,
                    "object": m.object, "uid": m.uid, "handler": m.handler, "raw": m.raw,
                    "machine_specific": null, "wdg": wdg, "fan_test": test, "getters": getters,
                })
            })
            .collect();
        json!({
            "partial": false, "unreadable": 0, "kernel": {"reviews": reviews},
            "firmware_test": {"kernel": {"index": "whole"}},
        })
    }

    fn manifest(id: &str) -> Manifest {
        *KERNEL.iter().find(|m| m.id == id).expect("a manifest")
    }

    #[test]
    fn every_manifest_is_read_back() {
        for m in KERNEL {
            let facts = facts(&[*m]);
            let read = read_manifests(&text(&lines(m)), KNOWN, &[("A", &facts)]);
            assert_eq!(read, Ok(vec![*m]));
        }
    }

    /// A row that its dump does not give again, or that comes from anything else, is refused.
    #[test]
    fn a_row_needs_a_dump_that_gives_every_value() {
        let good = manifest("g2-fan-k");
        let found = facts(&[good]);
        let refused = |lines: &[Vec<String>], facts: &Json| {
            read_manifests(&text(lines), KNOWN, &[("A", facts)]).unwrap_err()
        };
        for source in ["report:1,2", "dump:", "", "-", "A", "two reports"] {
            let mut lines = lines(&good);
            lines[0][11] = source.to_owned();
            let err = refused(&lines, &found);
            assert!(err.contains("is not a dump"), "{source}: {err}");
        }
        let mut other = lines(&good);
        other[0][11] = "dump:A,B".to_owned();
        assert!(refused(&other, &found).contains("no facts of B"));

        // Every cell the bytes give, but the id.
        for line in 0..lines(&good).len() {
            let cells = match line {
                0 => 2..11,
                n if n <= good.refs.len() => 2..8,
                _ => 2..7,
            };
            for cell in cells {
                let mut lines = lines(&good);
                let digit = if lines[line][cell].ends_with('1') {
                    "2"
                } else {
                    "1"
                };
                lines[line][cell].pop();
                lines[line][cell].push_str(digit);
                let read = read_manifests(&text(&lines), KNOWN, &[("A", &found)]);
                assert!(read.is_err(), "line {line}, cell {cell}: {:?}", lines[line]);
            }
        }
        // A ref left out, or one the code does not use.
        let mut fewer = lines(&good);
        fewer.remove(1);
        assert!(refused(&fewer, &found).contains("not listed"));
        let mut more = lines(&good);
        let mut extra = more[1].clone();
        extra[4] = "^^PCI0.LPC0.EC0_.MORE".to_owned();
        more.insert(1, extra);
        assert!(refused(&more, &found).contains("not used"));

        let changed = |change: &dyn Fn(&mut Json)| {
            let mut facts = found.clone();
            change(&mut facts);
            refused(&lines(&good), &facts)
        };
        assert!(changed(&|f| f["partial"] = json!(true)).contains("partial"));
        assert!(changed(&|f| f["unreadable"] = json!(1)).contains("partial"));
        let index = changed(&|f| f["firmware_test"]["kernel"]["index"] = json!("incomplete"));
        assert!(index.contains("does not read"));
        let address = changed(&|f| {
            f["kernel"]["reviews"][0]["machine_specific"] = json!("the constant 0x9a001018");
        });
        assert!(address.contains("machine-specific"));
        let of_test = changed(&|f| {
            f["kernel"]["reviews"][0]["fan_test"]["machine_specific"] = json!("the constant");
        });
        assert!(of_test.contains("Fan Test Data"));
        let getter = changed(&|f| {
            f["kernel"]["reviews"][0]["getters"][0]["refused"] = json!(["a device"]);
        });
        assert!(getter.contains("a device"));
        let wdg = changed(&|f| {
            f["kernel"]["reviews"][0]["wdg"] =
                json!({"kind": "method", "raw": "", "refused": "a store"});
        });
        assert!(wdg.contains("_WDG"));
    }

    /// Fan Test Data that the mainline driver can use leaves the fans to it.
    #[test]
    fn fans_the_mainline_driver_can_show_are_refused() {
        let good = manifest("g2-fan-d");
        for form in ["buffer", "unclear", "package"] {
            let mut facts = facts(&[good]);
            facts["kernel"]["reviews"][0]["fan_test"]["form"] = json!(form);
            let read = read_manifests(&text(&lines(&good)), KNOWN, &[("A", &facts)]);
            assert!(read.unwrap_err().contains("Fan Test Data"), "{form}");
        }
    }

    #[test]
    fn two_manifests_never_give_the_same_channel() {
        let (fan, gamezone) = (manifest("g1-sensors-a"), manifest("g0-sensors-a"));
        let rows = text(&[lines(&fan), lines(&gamezone)].concat());
        let apart = [facts(&[fan]), facts(&[gamezone])];
        let mut other = lines(&gamezone);
        other[0][11] = "dump:B".to_owned();
        let of_two = text(&[lines(&fan), other].concat());
        let read = read_manifests(&of_two, KNOWN, &[("A", &apart[0]), ("B", &apart[1])]);
        assert_eq!(read.map(|m| m.len()), Ok(2));
        let both = facts(&[fan, gamezone]);
        let err = read_manifests(&rows, KNOWN, &[("A", &both)]).unwrap_err();
        assert!(err.contains("give the same channel"), "{err}");
    }

    /// The manifests above the rows are kept, so writing one list never changes the other.
    #[test]
    fn known_rs_has_both_lists() {
        let manifests = KNOWN_SOURCE.find(MANIFESTS_START).expect("KERNEL");
        let rows = KNOWN_SOURCE.find(ROWS_START).expect("KNOWN");
        assert!(manifests < rows);
        let code: String = KERNEL.iter().map(manifest_code).collect();
        let start = manifests + MANIFESTS_START.len();
        assert!(KNOWN_SOURCE[start..].starts_with(&format!("{code}{LIST_END}")));
    }
}
