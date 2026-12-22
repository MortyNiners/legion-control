use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use super::*;
use crate::aml::asm;
use crate::fake::{FakeLaptop, Model, Shape, SyntheticFirmware, synthetic_firmware};
use crate::fwtest;
use crate::fwtest::kernel::tests::recognised;
use crate::ids;
use crate::model::{FirmwareFunction, ManifestCode};
use crate::paths;

const USER: &str = "jdoe";
/// A host name that is also a NameSeg (`NOVA`).
const HOST: &str = "nova";
const SERIAL: &str = "PF3XQ9K7";
const MAC: &str = "a4:5e:60:c1:22:9b";
const UUID: &str = "4c4c4544-0042-3510-8051-b4c04f4e5a32";
const MACHINE_ID: &str = "0123456789abcdef0123456789abcdef";

/// The report kept for [`the_report_of_a_g1_firmware_stays_as_it_was`].
const GOLDEN: &str = "src/firmware_report/g1.json";
/// The report kept for [`the_report_of_an_untested_model_stays_as_it_was`].
const GOLDEN_KERNEL: &str = "src/firmware_report/g2.json";
/// Set to `1`, it writes [`GOLDEN`] and [`GOLDEN_KERNEL`] again.
const BLESS: &str = "LEGION_CONTROL_BLESS_FIRMWARE_REPORT";

fn context(test: Option<FirmwareTest>) -> Context {
    Context {
        model: report::Context {
            app_version: "0.2.0".into(),
            service_version: Some("0.2.0".into()),
            personal_names: vec![USER.into(), HOST.into()],
            unavailable: Vec::new(),
        },
        firmware_test: test.map(Arc::new),
        sensors_module: None,
    }
}

/// The sensors module loaded, with as much to say as it can have.
fn longest_sensors() -> SensorsModule {
    SensorsModule {
        version: Some("100.100.100".into()),
        opted_in: false,
        loaded: false,
        stopped: false,
        codes: vec![("g1-sensors-a".into(), "FANS_MAINLINE".into()); MAX_CODES],
        channels: SENSOR_CHANNELS.map(str::to_owned).to_vec(),
    }
}

/// The report of `laptop`, with the firmware test of its tables.
fn tested(laptop: &FakeLaptop) -> FirmwareReport {
    let test = fwtest::run(laptop.sysfs());
    collect(laptop.sysfs(), &context(Some(test)))
}

/// Every file below `dir`, not following links.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            files(&entry.path(), out);
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
}

/// Renames a NameSeg in every table of `laptop` and in the ACPI paths of its WMI devices, as a
/// firmware that used that name would have it.
fn rename(laptop: &FakeLaptop, from: &[u8; 4], to: &[u8; 4]) {
    let replace = |bytes: &[u8]| -> Vec<u8> {
        let mut out = bytes.to_vec();
        let mut at = 0;
        while let Some(i) = out[at..].windows(4).position(|w| w == from) {
            out[at + i..at + i + 4].copy_from_slice(to);
            at += i + 4;
        }
        out
    };
    let mut tables = Vec::new();
    files(&laptop.sysfs().path(paths::ACPI_TABLES), &mut tables);
    for path in tables {
        let mut bytes = replace(&fs::read(&path).unwrap());
        asm::fix_header(&mut bytes);
        fs::write(&path, bytes).unwrap();
    }
    let mut nodes = Vec::new();
    files(&laptop.sysfs().path("/sys/devices/LNXSYSTM:00"), &mut nodes);
    for path in nodes.iter().filter(|p| p.ends_with("path")) {
        fs::write(path, replace(&fs::read(path).unwrap())).unwrap();
    }
}

/// An SSDT the firmware loaded at run time, whose `Name`s hold what is personal.
fn personal_ssdt() -> Vec<u8> {
    asm::table_with(
        &asm::Header::new("SSDT", 2, SERIAL),
        &[asm::scope(
            "\\_SB",
            &[asm::device(
                "PERS",
                &[
                    asm::name("_HID", asm::string("LCTS0003")),
                    asm::name("SERL", asm::string(SERIAL)),
                    asm::name("UUID", asm::string(UUID)),
                    asm::name("USER", asm::string(USER)),
                    asm::name("HOST", asm::string(HOST)),
                    asm::name("MACA", asm::string(MAC)),
                ],
            )],
        )],
    )
}

/// Tables the test never opens, holding what is personal, and one it reads.
fn plant_tables(laptop: &FakeLaptop) {
    let tables = paths::ACPI_TABLES;
    let secret = format!("{USER} {HOST} {SERIAL} {UUID} {MAC}").into_bytes();
    for name in ["MSDM", "SLIC", "$H2O", "data/BERT", "dynamic/MSDM"] {
        let mut bytes = name.rsplit('/').next().unwrap().as_bytes().to_vec();
        bytes.extend(&secret);
        laptop.put_bytes(&format!("{tables}/{name}"), &bytes);
    }
    laptop.put_bytes(&format!("{tables}/dynamic/SSDT40"), &personal_ssdt());
}

/// A firmware-test answer as a service that is not ours could give it: what is personal in every
/// field it has, next to values that have their format.
fn forged() -> FirmwareTest {
    let personal = |seg: &str| KeyResult {
        key: format!("FAN.7.0 {USER}"),
        verdict: Verdict::Recognised,
        reason: Some(Incomplete::Unparsed),
        path: Some(UUID.into()),
        shape: Some(SERIAL.repeat(4).to_lowercase()),
        implementation: Some(USER.into()),
        mutex: Some(MutexFact::Balanced),
        notifies: vec![NotifyKind::Device],
        reads: vec![
            seg.into(),
            SERIAL.into(),
            MAC.into(),
            UUID.into(),
            "jdoe".into(),
        ],
        writes: vec![HOST.to_uppercase(), format!("{USER} {HOST}")],
        io_ports: vec![
            "0xJDOE".into(),
            format!("0x{SERIAL}"),
            MAC.into(),
            "0x12345".into(),
        ],
        sleeps_ms: u32::MAX,
        ..KeyResult::default()
    };
    FirmwareTest {
        engine: u32::MAX,
        tables: TableFacts {
            count: 1_000_000,
            dynamic: 2,
            unreadable: 0,
            unparsed_bytes: UnparsedBytes::None,
        },
        interfaces: vec![
            InterfaceFacts {
                guid: UUID.to_uppercase(),
                object: Some(USER.into()),
                device: Some(HOST.to_uppercase()),
                source: MapSource::Live,
                duplicated: false,
                handler: HandlerFact::Found,
            },
            InterfaceFacts {
                guid: format!("{} {USER}", ids::WMI_FAN),
                object: Some("NO".into()),
                device: Some(SERIAL.into()),
                ..InterfaceFacts::default()
            },
            InterfaceFacts {
                guid: ids::WMI_FAN.into(),
                object: Some("B2".into()),
                device: Some("WMI1".into()),
                source: MapSource::Static,
                duplicated: true,
                handler: HandlerFact::Found,
            },
        ],
        functions: vec![
            FunctionResult {
                function: FirmwareFunction::FanRpm,
                verdict: Verdict::Recognised,
                generation: Some(Generation::G1),
                implementation: Some(SERIAL.to_lowercase()),
            },
            FunctionResult {
                function: FirmwareFunction::EcTemp,
                verdict: Verdict::Similar,
                generation: Some(Generation::G2),
                implementation: Some("g1-fan-a".into()),
            },
        ],
        keys: vec![
            personal("NOVA"),
            personal("JDOE"),
            KeyResult {
                key: "FAN.7.0".into(),
                verdict: Verdict::Recognised,
                path: Some("00112233445566778899aabbccddeeff".into()),
                shape: Some("fedcba9876543210fedcba9876543210".into()),
                implementation: Some("g1-fan-a".into()),
                mutex: Some(MutexFact::Balanced),
                reads: vec!["FAN1".into(), "_T00".into()],
                io_ports: vec!["0xB2".into(), "0x3F8".into()],
                sleeps_ms: 50,
                ..KeyResult::default()
            },
        ],
        mirrored_fans: true,
        kernel: Some(KernelFacts {
            index: KernelIndex::Whole,
            codes: vec![
                ManifestCode {
                    id: SERIAL.to_lowercase(),
                    code: KernelCode::Ok,
                },
                ManifestCode {
                    id: "g2-fan-d".into(),
                    code: KernelCode::Digest,
                },
            ],
            handlers: vec![
                KernelHandler {
                    interface: USER.into(),
                    device: format!("\\_SB_.{}", HOST.to_uppercase()),
                    object: SERIAL.into(),
                    handler: format!("\\_SB_.{}.WMAE", USER.to_uppercase()),
                    raw: Some(UUID.into()),
                    bytes: u32::MAX,
                    keys: vec![USER.into(), "GZ.45".into(), "OTHER.17.04030001".into()],
                    machine_specific: false,
                    wdg: WdgFact {
                        kind: WdgKind::Method,
                        raw: Some(MAC.into()),
                    },
                    fan_test_data: Some(FanTestData::Package),
                },
                // A digest of bytes that may hold an address of the machine.
                KernelHandler {
                    interface: "OTHER".into(),
                    device: "\\_SB_.GZFD".into(),
                    object: "AE".into(),
                    handler: "\\_SB_.GZFD.WMAE".into(),
                    raw: Some(MACHINE_ID.into()),
                    bytes: 7772,
                    keys: vec!["OTHER.17.04030002".into()],
                    machine_specific: true,
                    wdg: WdgFact {
                        kind: WdgKind::Method,
                        raw: Some(MACHINE_ID.into()),
                    },
                    fan_test_data: None,
                },
            ],
        }),
    }
}

fn assert_nothing_planted(text: &str, what: &str) {
    let text = text.to_lowercase();
    for word in [
        USER,
        HOST,
        SERIAL,
        MAC,
        UUID,
        &UUID.replace('-', ""),
        MACHINE_ID,
    ] {
        assert!(
            !text.contains(&word.to_lowercase()),
            "{what}: {word} in\n{text}"
        );
    }
}

/// A serial number, a UUID, a MAC address, the user's and the computer's names: planted in the
/// files of every fake laptop as the model report's test plants them, in tables the test never
/// opens (an MSDM with the user name), as values of `Name`s in a table it reads, in the OEM ids
/// of its tables, and as NameSegs of the code it reads (the host name as a field the fans read,
/// the user name as the WMI device). None of them comes out, and neither does any of them from an
/// answer forged by a service that is not ours.
#[test]
fn nothing_personal_comes_out() {
    let mut seen_as_fields = 0;
    for (index, name) in Model::names().into_iter().enumerate() {
        let shape = [Shape::G0, Shape::G1, Shape::G2][index % 3];
        let laptop = FakeLaptop::new(&name);
        let firmware = SyntheticFirmware {
            oem_id: *b"jdoe  ",
            oem_table_id: SERIAL,
            ..SyntheticFirmware::new(shape)
        };
        firmware.install(&laptop);
        rename(&laptop, b"FAN1", b"NOVA");
        rename(&laptop, b"WMI1", b"JDOE");
        plant_tables(&laptop);
        for (path, text) in [
            ("/sys/class/dmi/id/product_serial", SERIAL),
            ("/sys/class/dmi/id/board_serial", SERIAL),
            ("/sys/class/dmi/id/product_uuid", UUID),
            ("/sys/class/dmi/id/chassis_asset_tag", USER),
            ("/etc/hostname", HOST),
            ("/etc/machine-id", MACHINE_ID),
            ("/sys/bus/usb/devices/3-1/idVendor", "048d"),
            ("/sys/bus/usb/devices/3-1/idProduct", "c993"),
            ("/sys/bus/usb/devices/3-1/serial", SERIAL),
        ] {
            laptop.put(path, text);
        }
        // And after the content of every file but the firmware's: its tables and WMI devices,
        // which hold them where a firmware would.
        let mut all = Vec::new();
        files(laptop.root(), &mut all);
        all.retain(|p| {
            let p = p.to_string_lossy();
            !p.contains("firmware/acpi/tables") && !p.contains("PNP0C14") && !p.contains("LNXSYSTM")
        });
        for path in all {
            let mut text = fs::read_to_string(&path).unwrap_or_default();
            text = format!("{} {USER} {HOST} {SERIAL} {MAC} {UUID}\n", text.trim_end());
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode | 0o600)).unwrap();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }

        let test = fwtest::run(laptop.sysfs());
        // The service's answer has the planted NameSegs: the test above is not empty.
        assert_eq!(test.tables.unreadable, 0, "{name}");
        assert!(
            test.interfaces
                .iter()
                .any(|i| i.device.as_deref() == Some("JDOE")),
            "{name}"
        );
        if test
            .keys
            .iter()
            .any(|k| k.reads.iter().any(|r| r == "NOVA"))
        {
            seen_as_fields += 1;
        }
        let r = collect(laptop.sysfs(), &context(Some(test)));
        let text = r.text();
        assert_nothing_planted(&text, &name);
        // Nor with its readings recognised, which adds the paths of their handlers.
        let test = recognised(&laptop);
        let device = &test.kernel.as_ref().unwrap().handlers[0].device;
        assert_eq!(device, "\\_SB_.JDOE");
        let recognised = collect(laptop.sysfs(), &context(Some(test)));
        assert_nothing_planted(&recognised.text(), &name);
        let kernel = recognised.test.unwrap().kernel.unwrap();
        assert_eq!(kernel.handlers[0].device, OMITTED);
        assert_eq!(kernel.handlers[0].handler, OMITTED);
        let part = r.test.as_ref().unwrap();
        assert!(
            part.interfaces
                .iter()
                .all(|i| i.device.as_deref().is_none_or(|d| d == OMITTED)),
            "{name}"
        );
        assert!(part.keys.iter().any(|k| k.path.is_some()), "{name}");
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["format"], FORMAT);
        assert_eq!(parsed["model"]["format"], report::FORMAT);
    }
    assert!(seen_as_fields >= 3, "{seen_as_fields}");

    // An answer of a service that is not ours.
    let laptop = FakeLaptop::new("82rg");
    let r = collect(laptop.sysfs(), &context(Some(forged())));
    let text = r.text();
    assert_nothing_planted(&text, "forged");
    let part = r.test.unwrap();
    let omitted = || Some(OMITTED.to_owned());
    assert_eq!(part.engine, Number::Omitted(OMITTED));
    assert_eq!(part.tables.count, Number::Omitted(OMITTED));
    assert_eq!(part.tables.dynamic, Number::Value(2));
    let guids: Vec<&str> = part.interfaces.iter().map(|i| i.guid.as_str()).collect();
    assert_eq!(guids, [OMITTED, OMITTED, ids::WMI_FAN]);
    assert_eq!(part.interfaces[0].object, omitted());
    assert_eq!(part.interfaces[0].device, omitted());
    assert_eq!(part.interfaces[1].object.as_deref(), Some("NO"));
    assert_eq!(part.interfaces[1].device, omitted());
    assert_eq!(part.interfaces[2].device.as_deref(), Some("WMI1"));
    assert_eq!(part.functions[0].implementation, omitted());
    assert_eq!(
        part.functions[1].implementation.as_deref(),
        Some("g1-fan-a")
    );
    for k in &part.keys[..2] {
        assert_eq!(k.key, OMITTED);
        assert_eq!(
            (&k.path, &k.shape, &k.implementation),
            (&omitted(), &omitted(), &omitted())
        );
        assert!(k.reads.iter().all(|r| r == OMITTED), "{:?}", k.reads);
        assert!(k.writes.iter().all(|w| w == OMITTED), "{:?}", k.writes);
        assert!(k.io_ports.iter().all(|p| p == OMITTED), "{:?}", k.io_ports);
        // An hour or more.
        assert_eq!(k.sleeps_ms, Number::Value(3_600_000));
    }
    let good = &part.keys[2];
    assert_eq!(good.key, "FAN.7.0");
    assert_eq!(
        good.path.as_deref(),
        Some("00112233445566778899aabbccddeeff")
    );
    assert_eq!(good.reads, ["FAN1", "_T00"]);
    assert_eq!(good.io_ports, ["0xB2", "0x3F8"]);
    assert_eq!(good.sleeps_ms, Number::Value(50));
    assert!(part.fans_mirrored);
    let kernel = part.kernel.unwrap();
    let ids: Vec<&str> = kernel.codes.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, [OMITTED, "g2-fan-d"]);
    let bad = &kernel.handlers[0];
    assert_eq!(
        [&bad.interface, &bad.device, &bad.object, &bad.handler],
        [OMITTED; 4]
    );
    assert_eq!((&bad.raw, &bad.wdg.raw), (&omitted(), &omitted()));
    assert_eq!(bad.bytes, Number::Omitted(OMITTED));
    assert_eq!(bad.keys, [OMITTED, OMITTED, "OTHER.17.04030001"]);
    let good = &kernel.handlers[1];
    assert_eq!(good.handler, "\\_SB_.GZFD.WMAE");
    assert_eq!(good.bytes, Number::Value(7772));
    assert_eq!((&good.raw, &good.wdg.raw), (&None, &None));
}

/// No run of 8 bytes of any table the fake laptop has, read by the test or not, is in the report:
/// neither as it is nor as hex digits, the form a hash has.
#[test]
fn the_report_has_no_raw_bytes() {
    for shape in [Shape::G0, Shape::G1, Shape::G2] {
        let laptop = FakeLaptop::new("83f5-linux-7.2");
        let firmware = SyntheticFirmware {
            oem_table_id: "SECRETID",
            ..SyntheticFirmware::new(shape)
        };
        firmware.install(&laptop);
        plant_tables(&laptop);
        // With the part for the sensors module, its raw digests and paths included.
        let test = recognised(&laptop);
        assert!(!test.kernel.as_ref().unwrap().handlers.is_empty());
        let text = collect(laptop.sysfs(), &context(Some(test))).text();
        let mut tables = Vec::new();
        files(&laptop.sysfs().path(paths::ACPI_TABLES), &mut tables);
        assert!(tables.len() >= 8, "{tables:?}");
        let contents: Vec<Vec<u8>> = tables.iter().map(|p| fs::read(p).unwrap()).collect();
        let windows: HashSet<&[u8]> = contents.iter().flat_map(|t| t.windows(8)).collect();
        for window in text.as_bytes().windows(8) {
            assert!(
                !windows.contains(window),
                "{shape:?}: {:?} in\n{text}",
                String::from_utf8_lossy(window)
            );
        }
        let hex: HashSet<String> = windows
            .iter()
            .flat_map(|w| {
                let lower: String = w.iter().map(|b| format!("{b:02x}")).collect();
                [lower.to_uppercase(), lower]
            })
            .collect();
        for window in text.as_bytes().windows(16) {
            let window = String::from_utf8_lossy(window);
            assert!(
                !hex.contains(window.as_ref()),
                "{shape:?}: {window} in\n{text}"
            );
        }
        assert!(!text.contains("SECRETID") && !text.contains("LCTS0001"));
    }
}

/// The report of the synthetic G1 firmware on the 82RG's tree: the file `g1.json` next to this
/// one. Any change of what the report holds shows as a change of that file; run the test with
/// `LEGION_CONTROL_BLESS_FIRMWARE_REPORT=1` to write it again, and read the difference before
/// keeping it. The variable is not the D-Bus answers' `LEGION_CONTROL_BLESS`, so writing this file
/// never writes those.
#[test]
fn the_report_of_a_g1_firmware_stays_as_it_was() {
    let laptop = FakeLaptop::new("82rg");
    synthetic_firmware(&laptop, Shape::G1);
    let test = fwtest::run(laptop.sysfs());
    let r = collect(laptop.sysfs(), &context(Some(test.clone())));
    let text = r.text();
    // A genuine answer comes out whole: every value has its format.
    let mut parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    let object = parsed.as_object_mut().unwrap();
    assert_eq!(object.remove("format").unwrap(), FORMAT);
    assert!(object.remove("model").is_some());
    assert_eq!(parsed, serde_json::to_value(&test).unwrap());
    assert_eq!(r.file_name(), "legion-control-firmware-82RG-JUCN68WW.json");
    assert_eq!(r.issue_title(), "82RG JUCN68WW firmware test");
    let part = r.test.as_ref().unwrap();
    assert_eq!(part.engine, Number::Value(i64::from(fwtest::ENGINE)));
    let fans = part
        .functions
        .iter()
        .find(|f| f.function == FirmwareFunction::FanRpm)
        .unwrap();
    assert_eq!(fans.generation, Some(Generation::G1));
    let fan = part.keys.iter().find(|k| k.key == "FAN.7.0").unwrap();
    assert_eq!(fan.reads, ["FAN1"]);
    assert!(fan.path.as_deref().is_some_and(is_hash));

    assert_golden(GOLDEN, &text);
}

/// `text` is the file `golden`, which is written first when [`BLESS`] says so.
fn assert_golden(golden: &str, text: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(golden);
    if std::env::var_os(BLESS).is_some_and(|v| v == "1") {
        fs::write(&path, text).unwrap();
        return;
    }
    let kept = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err} ({BLESS}=1 writes it)", path.display()));
    if kept != text {
        let line = kept
            .lines()
            .zip(text.lines())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| kept.lines().count().min(text.lines().count()));
        panic!(
            "{golden} changed from line {}; compare with {BLESS}=1 and git diff",
            line + 1
        );
    }
}

/// The report of a machine type nobody tested, with the synthetic G2 firmware and its fans
/// recognised: the part for the sensors module is there, and comes out whole (`g2.json`).
#[test]
fn the_report_of_an_untested_model_stays_as_it_was() {
    let laptop = FakeLaptop::new("83f5-linux-7.2");
    synthetic_firmware(&laptop, Shape::G2);
    let test = recognised(&laptop);
    let r = collect(laptop.sysfs(), &context(Some(test.clone())));
    let text = r.text();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    let kernel = serde_json::to_value(&test.kernel).unwrap();
    assert_eq!(parsed["kernel"], kernel);
    assert_eq!(kernel["index"], "whole");
    assert_eq!(kernel["codes"].as_array().unwrap().len(), 9);
    let handler = &kernel["handlers"][0];
    assert_eq!(handler["handler"], "\\_SB_.WMI1.WMO1");
    assert!(handler["raw"].as_str().is_some_and(is_hash));
    // One line for each entry of its lists.
    assert_eq!(text.matches("\n      {\"id\": \"g").count(), 9);
    assert_eq!(text.matches("\n      {\"interface\": ").count(), 1);
    assert_golden(GOLDEN_KERNEL, &text);
}

/// A part for the sensors module as long as its limits allow.
fn longest_kernel() -> KernelFacts {
    let digest = || Some("a".repeat(32));
    let path = |last: &str| format!("\\{}{last}", "ABCD.".repeat(7));
    KernelFacts {
        index: KernelIndex::Incomplete,
        codes: vec![
            ManifestCode {
                // The longest id of the known table.
                id: "g1-sensors-a".into(),
                code: KernelCode::FansMainline,
            };
            MAX_CODES
        ],
        handlers: vec![
            KernelHandler {
                interface: "OTHER".into(),
                device: path("DEVC"),
                object: "AE".into(),
                handler: path("WMAE"),
                raw: digest(),
                bytes: MAX_HANDLER,
                keys: vec!["OTHER.17.04030001".into(); kernel::GETTERS.len()],
                machine_specific: false,
                wdg: WdgFact {
                    kind: WdgKind::Method,
                    raw: digest(),
                },
                fan_test_data: Some(FanTestData::Package),
            };
            MAX_HANDLERS
        ],
    }
}

/// How many characters the part for the sensors module adds to a report.
fn kernel_length(part: KernelFacts) -> usize {
    let laptop = FakeLaptop::new("83f5-linux-7.2");
    let with = |kernel: Option<KernelFacts>| {
        let test = FirmwareTest {
            kernel,
            ..FirmwareTest::default()
        };
        collect(laptop.sysfs(), &context(Some(test))).text().len()
    };
    with(Some(part)) - with(None)
}

#[test]
fn the_part_for_the_sensors_module_is_small() {
    let longest = known::KERNEL.iter().map(|m| m.id.len()).max();
    assert_eq!(longest, Some("g1-sensors-a".len()));
    let full = longest_kernel();
    let part = kernel_part(&full, &[]);
    assert_eq!(part.index, KernelIndex::Incomplete);
    let text = serde_json::to_string(&part).unwrap();
    assert!(!text.contains(OMITTED), "{text}");
    let length = kernel_length(full.clone());
    assert!((2_000..=4_608).contains(&length), "{length}");

    // A longer one is cut, and says so.
    let mut longer = full.clone();
    longer.codes.push(full.codes[0].clone());
    let part = kernel_part(&longer, &[]);
    assert_eq!((part.index, part.codes.len()), (KernelIndex::Limit, 32));
    let mut longer = full.clone();
    longer.handlers.push(full.handlers[0].clone());
    longer.handlers[0].keys.push("GZ.8".into());
    let part = kernel_part(&longer, &[]);
    assert_eq!((part.index, part.handlers.len()), (KernelIndex::Limit, 2));
    assert_eq!(part.handlers[0].keys.len(), 9);
    assert!(kernel_length(longer) <= length + "limit".len());
}

#[test]
fn every_value_for_the_sensors_module_is_checked() {
    let names = ["abcd".to_owned(), "gz".to_owned()];
    let handler = |change: &dyn Fn(&mut KernelHandler)| {
        let mut facts = longest_kernel();
        facts.handlers.truncate(1);
        facts.handlers[0].device = "\\_SB_.GZFD".into();
        facts.handlers[0].handler = "\\_SB_.GZFD.WMAE".into();
        change(&mut facts.handlers[0]);
        kernel_part(&facts, &names).handlers.remove(0)
    };
    let plain = handler(&|_| {});
    assert!(!serde_json::to_string(&plain).unwrap().contains(OMITTED));
    for bad in [
        "_SB_.GZFD",
        "\\_SB.GZFD",
        "\\_SB_.GZFD ",
        "\\_SB_..GZFD",
        "\\",
        "",
        "\\_SB_.gzfd",
        "^GZFD",
        // Nine NameSegs, and a personal one.
        "\\AAAA.AAAA.AAAA.AAAA.AAAA.AAAA.AAAA.AAAA.AAAA",
        "\\_SB_.ABCD.WMAE",
    ] {
        assert_eq!(handler(&|h| h.device = bad.into()).device, OMITTED, "{bad}");
        let found = handler(&|h| h.handler = bad.into());
        assert_eq!(found.handler, OMITTED, "{bad}");
    }
    assert_eq!(handler(&|h| h.interface = "CPU".into()).interface, OMITTED);
    for bad in ["ae", "GZ", "AEF"] {
        assert_eq!(handler(&|h| h.object = bad.into()).object, OMITTED);
    }
    let omitted = Some(OMITTED.to_owned());
    assert_eq!(handler(&|h| h.raw = Some("AB".repeat(16))).raw, omitted);
    assert_eq!(handler(&|h| h.wdg.raw = Some("x".into())).wdg.raw, omitted);
    // A buffer has no digest.
    let fixed = handler(&|h| h.wdg.kind = WdgKind::Static);
    assert_eq!(fixed.wdg.raw, None);
    let large = handler(&|h| h.bytes = 65_536);
    assert_eq!(large.bytes, Number::Omitted(OMITTED));
    for bad in ["GZ.19", "OTHER.17.05040000", "FAN.2", "gz.8"] {
        assert_eq!(handler(&|h| h.keys = vec![bad.into()]).keys, [OMITTED]);
    }
    let facts = KernelFacts {
        codes: vec![ManifestCode {
            id: "g2-fan-zz".into(),
            code: KernelCode::Ok,
        }],
        ..KernelFacts::default()
    };
    assert_eq!(kernel_part(&facts, &[]).codes[0].id, OMITTED);
}

/// What the app saw of the sensors module: only where it is turned on or loaded, next to the
/// firmware part, and every value of a fixed format.
#[test]
fn the_sensors_module_is_in_the_report_where_it_is_on() {
    let laptop = FakeLaptop::new("83f5-linux-7.2");
    let text = |module: Option<SensorsModule>| {
        let ctx = Context {
            sensors_module: module,
            ..context(Some(fwtest::run(laptop.sysfs())))
        };
        collect(laptop.sysfs(), &ctx).text()
    };
    assert!(!text(None).contains("sensors_module"));
    let module = SensorsModule {
        version: Some("0.1.0".into()),
        opted_in: true,
        loaded: true,
        stopped: false,
        codes: vec![
            ("g0-sensors-a".into(), "NO_GUID".into()),
            ("g1-sensors-a".into(), "OK".into()),
        ],
        channels: vec!["fan1".into(), "temp1".into()],
    };
    let read: serde_json::Value = serde_json::from_str(&text(Some(module))).unwrap();
    assert_eq!(
        read["sensors_module"],
        serde_json::json!({
            "version": "0.1.0", "opted_in": true, "loaded": true, "stopped": false,
            "manifests": [
                {"id": "g0-sensors-a", "code": "NO_GUID"},
                {"id": "g1-sensors-a", "code": "OK"},
            ],
            "channels": ["fan1", "temp1"],
        })
    );
    // Anything else is left out, or an unknown code.
    let part = sensors_part(&SensorsModule {
        version: Some("jdoe".into()),
        codes: vec![("jdoe".into(), "jdoe".into())],
        channels: vec!["jdoe".into()],
        ..SensorsModule::default()
    });
    assert!(!serde_json::to_string(&part).unwrap().contains("jdoe"));
    assert_eq!(part.version.as_deref(), Some(OMITTED));
    assert_eq!(part.manifests[0].id, OMITTED);
    assert_eq!(part.manifests[0].code, KernelCode::Unknown);
    assert_eq!(part.channels, [OMITTED]);
    for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1..2", "1.2.3000"] {
        assert!(!is_version(bad), "{bad}");
    }
    let longest = sensors_part(&longest_sensors());
    assert!(!serde_json::to_string(&longest).unwrap().contains(OMITTED));
}

/// The model part is the model report as [`report::collect`] makes it; before the test ran, the
/// report holds nothing else.
#[test]
fn the_model_part_is_the_model_report() {
    let laptop = FakeLaptop::new("82rg");
    synthetic_firmware(&laptop, Shape::G1);
    let ctx = context(None);
    let r = collect(laptop.sysfs(), &ctx);
    assert_eq!(r.model, report::collect(laptop.sysfs(), &ctx.model));
    let parsed: serde_json::Value = serde_json::from_str(&r.text()).unwrap();
    let keys: Vec<&String> = parsed.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["format", "model"]);
    let model: serde_json::Value = serde_json::from_str(&r.model.text()).unwrap();
    assert_eq!(parsed["model"], model);
    assert_eq!(r.file_name(), "legion-control-firmware-82RG-JUCN68WW.json");

    // With the test, the model part is the same.
    let with_test = tested(&laptop);
    assert_eq!(with_test.model, r.model);
    let parsed: serde_json::Value = serde_json::from_str(&with_test.text()).unwrap();
    let keys: Vec<&String> = parsed.as_object().unwrap().keys().collect();
    let want = [
        "format",
        "model",
        "engine",
        "tables",
        "interfaces",
        "functions",
        "keys",
        "fans_mirrored",
    ];
    assert_eq!(keys.len(), want.len());
    assert!(want.iter().all(|k| parsed.get(k).is_some()), "{keys:?}");

    // Neither machine type nor BIOS.
    let laptop = FakeLaptop::new("82rg");
    laptop.put(paths::DMI_PRODUCT_NAME, "jdoe");
    laptop.remove(paths::DMI_BIOS_VERSION);
    let r = collect(laptop.sysfs(), &ctx);
    assert_eq!(r.file_name(), "legion-control-firmware.json");
    assert_eq!(r.issue_title(), "firmware test");
}

#[test]
fn formats() {
    assert!(is_name_seg("FAN1") && is_name_seg("_T00") && is_name_seg("GZFD"));
    assert!(
        !is_name_seg("fan1")
            && !is_name_seg("1FAN")
            && !is_name_seg("FAN")
            && !is_name_seg("FAN12")
    );
    assert!(!is_name_seg("FA-1") && !is_name_seg("FÄN1"));
    assert!(
        is_object_id("AA") && is_object_id("B2") && !is_object_id("aa") && !is_object_id("ABC")
    );
    assert!(is_port("0xB2") && is_port("0x3F8") && is_port("0xFFFF"));
    assert!(!is_port("0xb2") && !is_port("0x1") && !is_port("0x12345") && !is_port("B2"));
    assert!(is_hash("0123456789abcdef0123456789abcdef"));
    assert!(!is_hash("0123456789ABCDEF0123456789ABCDEF") && !is_hash("0123"));
    assert!(
        is_catalogue_guid(ids::WMI_OTHER) && !is_catalogue_guid(&ids::WMI_OTHER.to_lowercase())
    );
    assert_eq!(implementation("g1-fan-a"), "g1-fan-a");
    assert_eq!(implementation("g1-fan-zz"), OMITTED);
    assert_eq!(small(7, 7), Number::Value(7));
    assert_eq!(small(8, 7), Number::Omitted(OMITTED));
}

/// The text is the same JSON as the report, one line per key, and it fits in an issue on GitHub
/// with room to spare even where every key reads and writes many fields, as on newer laptops.
#[test]
fn the_text_fits_in_an_issue() {
    let laptop = FakeLaptop::new("82rg");
    synthetic_firmware(&laptop, Shape::G1);
    let report = tested(&laptop);
    let text = report.text();
    let read: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(read, serde_json::to_value(&report).unwrap());
    assert!(text.ends_with("}\n"));
    let keys = read["keys"].as_array().unwrap().len();
    let lines = text.lines().filter(|l| l.starts_with("    {\"key\": "));
    assert_eq!(lines.count(), keys);

    // Twelve fields in each list: more than the average of any firmware known.
    let mut test = fwtest::run(laptop.sysfs());
    for key in &mut test.keys {
        let fields: Vec<String> = (0..12).map(|n| format!("FL{n:02}")).collect();
        key.path = Some("a".repeat(32));
        key.shape = Some("b".repeat(32));
        key.reads.clone_from(&fields);
        key.writes = fields;
        key.io_ports = vec!["0x68".into(), "0x6C".into(), "0x72".into(), "0x73".into()];
    }
    test.kernel = Some(longest_kernel());
    let ctx = Context {
        sensors_module: Some(longest_sensors()),
        ..context(Some(test))
    };
    let long = collect(laptop.sysfs(), &ctx).text();
    assert!(long.contains("FL11") && long.contains("\"kernel\": {"));
    assert!(long.contains("\"sensors_module\": {"));
    assert!(long.len() < ISSUE_LIMIT * 9 / 10, "{}", long.len());
}
