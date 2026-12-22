use std::fs;
use std::path::Path as FsPath;

use super::*;
use crate::aml::{Limits, Namespace};
use crate::fake::{FakeLaptop, Shape, SyntheticFirmware};
use crate::model::{Generation, MapSource};
use crate::paths;
use known::{AvoidReason, Class, Evidence, Unit};

fn with_firmware(model: &str, firmware: &SyntheticFirmware) -> FakeLaptop {
    let laptop = FakeLaptop::new(model);
    firmware.install(&laptop);
    laptop
}

/// The test of `laptop` against the known versions `known`.
fn test_with(laptop: &FakeLaptop, known: &[Known]) -> FirmwareTest {
    let sources = sources::read(laptop.sysfs());
    let live = LiveMap::read(laptop.sysfs());
    analyse(&sources, &live, known).result
}

fn key<'t>(test: &'t FirmwareTest, key: &str) -> &'t KeyResult {
    test.key(key).unwrap_or_else(|| panic!("no key {key}"))
}

fn verdict(test: &FirmwareTest, name: &str) -> Verdict {
    key(test, name).verdict
}

fn function(test: &FirmwareTest, function: FirmwareFunction) -> &FunctionResult {
    test.function(function)
        .unwrap_or_else(|| panic!("no function {function:?}"))
}

fn parse_key(text: &str) -> Key {
    catalogue::keys()
        .into_iter()
        .find(|key| key.to_string() == text)
        .unwrap_or_else(|| panic!("{text} is not in the catalogue"))
}

/// Getter rows for `keys` with the hashes `test` found.
/// Getter rows for `keys`, each in the unit of its function (a flag for the keys of the others).
fn getters(test: &FirmwareTest, keys: &[&str], implementation: &'static str) -> Vec<Known> {
    keys.iter()
        .map(|name| {
            let parsed = parse_key(name);
            Known {
                key: parsed,
                path: String::leak(key(test, name).path.clone().expect("a path")),
                implementation,
                class: Class::Getter {
                    unit: catalogue::getter_unit(&parsed).unwrap_or(Unit::Flag),
                    mul: 1,
                    div: 1,
                    evidence: Evidence::Static,
                },
            }
        })
        .collect()
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap()
}

/// An SSDT with a device of its own, which none of the firmware's code uses.
fn unrelated_ssdt() -> Vec<u8> {
    use crate::aml::asm;
    asm::table_with(
        &asm::Header::new("SSDT", 2, "LCCPU"),
        &[asm::scope(
            "\\_SB",
            &[asm::device(
                "CPX0",
                &[
                    asm::name("_HID", asm::string("LCTS0002")),
                    asm::method("_STA", 0, false, 0, &[asm::ret(asm::byte(0x0F))]),
                ],
            )],
        )],
    )
}

#[test]
fn the_g1_shape_is_read_through_the_fan_methods() {
    let laptop = with_firmware("82rg", &SyntheticFirmware::new(Shape::G1));
    let test = run(laptop.sysfs());
    assert_eq!(test.engine, ENGINE);
    assert_eq!(test.tables.count, 2);
    assert_eq!(test.tables.unreadable, 0);
    assert_eq!(test.tables.unparsed_bytes, UnparsedBytes::None);

    let fan = key(&test, "FAN.7.0");
    assert_eq!(fan.verdict, Verdict::Similar);
    assert_eq!(fan.mutex, Some(MutexFact::Balanced));
    assert_eq!(fan.reads, ["FAN1"]);
    assert!(fan.writes.is_empty() && !fan.uninit && !fan.dispatch_unfolded);
    assert_eq!(fan.path.as_ref().map(String::len), Some(32));
    assert_eq!(fan.shape.as_ref().map(String::len), Some(32));
    assert_eq!(key(&test, "FAN.7.1").reads, ["FAN2"]);
    assert_eq!(key(&test, "FAN.8.3").reads, ["TMP1"]);
    assert_eq!(key(&test, "FAN.8.3").mutex, Some(MutexFact::Unused));
    // A setter: checked without its input, and it writes the EC.
    let setter = key(&test, "FAN.2");
    assert_eq!(setter.verdict, Verdict::Different);
    assert_eq!(setter.writes, ["FSMD"]);
    let mux = key(&test, "GZ.42");
    assert_eq!(mux.verdict, Verdict::Different);
    assert_eq!(mux.io_ports, ["0xB2"]);
    // No arm for it, or no GUID; no code, so no mutex either.
    for missing in [
        "GZ.62",
        "GZ.8",
        "OTHER.17.04030001",
        "CPU.3",
        "OTHER.18",
        "GZ.54",
    ] {
        assert_eq!(verdict(&test, missing), Verdict::Missing, "{missing}");
        assert_eq!(key(&test, missing).mutex, None, "{missing}");
    }
    assert!(!json(&test).contains("\"mutex\":\"unknown\""));
    let fans = function(&test, FirmwareFunction::FanRpm);
    assert_eq!(fans.verdict, Verdict::Similar);
    assert_eq!(fans.generation, Some(Generation::G1));
    assert_eq!(
        function(&test, FirmwareFunction::AdapterReadout).verdict,
        Verdict::Different
    );
    // A setter is reported but not needed: full speed is its getter's.
    assert_eq!(
        function(&test, FirmwareFunction::FanMax).verdict,
        Verdict::Similar
    );
    let limits = function(&test, FirmwareFunction::CustomLimits);
    assert_eq!(limits.verdict, Verdict::Missing);
    assert_eq!(limits.generation, None);
    assert_eq!(
        function(&test, FirmwareFunction::IgpuOnly).verdict,
        Verdict::NotApplicable
    );
    assert!(!test.mirrored_fans);
    // The interfaces, from the kernel's WMI devices.
    let guids: Vec<&str> = test.interfaces.iter().map(|i| i.guid.as_str()).collect();
    assert_eq!(
        guids,
        [
            crate::ids::WMI_GAMEZONE,
            crate::ids::WMI_FAN,
            crate::ids::WMI_FAN_TABLE
        ]
    );
    for interface in &test.interfaces {
        assert_eq!(interface.source, MapSource::Live);
        assert_eq!(interface.device.as_deref(), Some("WMI1"));
        assert_eq!(interface.handler, HandlerFact::Found);
        assert!(!interface.duplicated);
    }

    // Known as getters: recognised, with the implementation.
    let known = getters(&test, &["FAN.7.0", "FAN.7.1"], "g1-fan-test");
    let test = test_with(&laptop, &known);
    assert_eq!(verdict(&test, "FAN.7.0"), Verdict::Recognised);
    assert_eq!(
        key(&test, "FAN.7.0").implementation.as_deref(),
        Some("g1-fan-test")
    );
    let fans = function(&test, FirmwareFunction::FanRpm);
    assert_eq!(fans.verdict, Verdict::Recognised);
    assert_eq!(fans.implementation.as_deref(), Some("g1-fan-test"));
    // Known to be avoided.
    let avoid: Vec<Known> = known
        .iter()
        .map(|row| Known {
            class: Class::Avoid(AvoidReason::UnitUnproven),
            ..*row
        })
        .collect();
    let test = test_with(&laptop, &avoid);
    assert_eq!(verdict(&test, "FAN.7.1"), Verdict::KnownAvoid);
    assert_eq!(
        function(&test, FirmwareFunction::FanRpm).verdict,
        Verdict::KnownAvoid
    );
}

#[test]
fn the_g2_shape_folds_the_other_dispatch() {
    let laptop = with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G2));
    let test = run(laptop.sysfs());
    for (name, field) in [
        ("OTHER.17.04030001", "FAN1"),
        ("OTHER.17.04030002", "FAN2"),
        ("OTHER.17.05040000", "TMP1"),
        ("OTHER.17.05050000", "TMP2"),
    ] {
        let result = key(&test, name);
        assert_eq!(result.verdict, Verdict::Similar, "{name}");
        assert_eq!(result.reads, [field], "{name}");
        assert!(!result.dispatch_unfolded, "{name}");
    }
    // The optional third fan and the ids without an arm.
    for missing in [
        "OTHER.17.04030004",
        "OTHER.17.04020000",
        "OTHER.17.01010000",
    ] {
        assert_eq!(verdict(&test, missing), Verdict::Missing, "{missing}");
    }
    for missing in ["FAN.7.0", "FAN.8.3"] {
        assert_eq!(verdict(&test, missing), Verdict::Missing, "{missing}");
    }
    let guids: Vec<&str> = test.interfaces.iter().map(|i| i.guid.as_str()).collect();
    assert!(guids.contains(&crate::ids::WMI_CD00));
    assert!(guids.contains(&crate::ids::WMI_FAN_TEST_DATA));

    let known = getters(
        &test,
        &["OTHER.17.04030001", "OTHER.17.04030002"],
        "g2-fan-test",
    );
    let test = test_with(&laptop, &known);
    assert_eq!(
        function(&test, FirmwareFunction::FanRpm).verdict,
        Verdict::Recognised
    );
    // The G2 temperatures are not known: similar.
    assert_eq!(
        function(&test, FirmwareFunction::EcTemp).verdict,
        Verdict::Similar
    );
}

#[test]
fn the_g0_shape_reads_the_fans_through_gamezone() {
    let laptop = with_firmware("linux-6.12", &SyntheticFirmware::new(Shape::G0));
    let test = run(laptop.sysfs());
    for (name, field) in [
        ("GZ.8", "FAN1"),
        ("GZ.9", "FAN2"),
        ("GZ.18", "TMP1"),
        ("GZ.19", "TMP2"),
    ] {
        assert_eq!(verdict(&test, name), Verdict::Similar, "{name}");
        assert_eq!(key(&test, name).reads, [field], "{name}");
    }
    assert_eq!(verdict(&test, "FAN.7.0"), Verdict::Missing);
    let known = getters(&test, &["GZ.8", "GZ.9"], "g0-fan-test");
    let test = test_with(&laptop, &known);
    assert_eq!(
        function(&test, FirmwareFunction::FanRpm).verdict,
        Verdict::Recognised
    );
    // One known key of two is not the path.
    let half = &known[..1];
    let test = test_with(&laptop, half);
    assert_eq!(verdict(&test, "GZ.8"), Verdict::Recognised);
    assert_eq!(
        function(&test, FirmwareFunction::FanRpm).verdict,
        Verdict::Similar
    );
}

#[test]
fn a_fan_that_reads_the_other_fans_field_is_a_mirror() {
    for shape in [Shape::G0, Shape::G1, Shape::G2] {
        let firmware = SyntheticFirmware {
            mirrored_fans: true,
            ..SyntheticFirmware::new(shape)
        };
        let test = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
        assert!(test.mirrored_fans, "{shape:?}");
        let test = run(with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(shape)).sysfs());
        assert!(!test.mirrored_fans, "{shape:?}");
    }
}

#[test]
fn a_method_wdg_needs_the_live_map() {
    let firmware = SyntheticFirmware {
        method_wdg: true,
        ..SyntheticFirmware::new(Shape::G1)
    };
    let with_map = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
    assert_eq!(verdict(&with_map, "FAN.7.0"), Verdict::Similar);
    // The kernel ran that `_WDG`: what it does not list is not there.
    for missing in ["OTHER.17.04030001", "CPU.3", "OTHER.18"] {
        assert_eq!(verdict(&with_map, missing), Verdict::Missing, "{missing}");
    }
    assert_eq!(
        function(&with_map, FirmwareFunction::CustomLimits).verdict,
        Verdict::Missing
    );
    assert!(
        with_map
            .interfaces
            .iter()
            .all(|i| i.source == MapSource::MethodLiveOnly)
    );
    // The same code as with a buffer `_WDG`.
    let plain = run(with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G1)).sysfs());
    assert_eq!(key(&with_map, "FAN.7.0").path, key(&plain, "FAN.7.0").path);

    let without = SyntheticFirmware {
        live_map: false,
        ..firmware
    };
    let test = run(with_firmware("83f5-linux-7.2", &without).sysfs());
    for result in &test.keys {
        assert_eq!(result.verdict, Verdict::Ambiguous, "{}", result.key);
    }
    assert!(test.interfaces.is_empty());
    assert_eq!(
        function(&test, FirmwareFunction::FanRpm).verdict,
        Verdict::Ambiguous
    );

    // A buffer `_WDG` without the live map: the static map.
    let statics = SyntheticFirmware {
        live_map: false,
        ..SyntheticFirmware::new(Shape::G1)
    };
    let test = run(with_firmware("83f5-linux-7.2", &statics).sysfs());
    assert_eq!(verdict(&test, "FAN.7.0"), Verdict::Similar);
    assert!(
        test.interfaces
            .iter()
            .all(|i| i.source == MapSource::Static)
    );
    assert_eq!(key(&test, "FAN.7.0").path, key(&plain, "FAN.7.0").path);
}

#[test]
fn a_fan_that_reads_the_same_field_another_way_is_no_mirror() {
    for shape in [Shape::G0, Shape::G1, Shape::G2] {
        let firmware = SyntheticFirmware {
            shifted_fans: true,
            ..SyntheticFirmware::new(shape)
        };
        let test = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
        let fans = match shape {
            Shape::G0 => ["GZ.8", "GZ.9"],
            Shape::G1 => ["FAN.7.0", "FAN.7.1"],
            Shape::G2 => ["OTHER.17.04030001", "OTHER.17.04030002"],
        };
        // The same fields, read in another way.
        assert_eq!(key(&test, fans[0]).reads, key(&test, fans[1]).reads);
        assert!(!test.mirrored_fans, "{shape:?}");
    }
}

/// Every key whose code passes the check, known as a getter (setters and calls never made
/// apart).
fn every_getter(test: &FirmwareTest) -> Vec<Known> {
    let names: Vec<&str> = test
        .keys
        .iter()
        .filter(|result| result.verdict == Verdict::Similar)
        .map(|result| result.key.as_str())
        .filter(|name| {
            let key = parse_key(name);
            !key.is_setter() && !catalogue::AVOID_ONLY.contains(&key)
        })
        .collect();
    getters(test, &names, "every-getter")
}

#[test]
fn a_known_getter_for_every_key_recognises_every_function_there() {
    for (shape, functions) in [
        (
            Shape::G1,
            &[
                FirmwareFunction::FanRpm,
                FirmwareFunction::EcTemp,
                FirmwareFunction::FanMax,
                FirmwareFunction::FanCurve,
            ][..],
        ),
        (
            Shape::G0,
            &[
                FirmwareFunction::FanRpm,
                FirmwareFunction::EcTemp,
                FirmwareFunction::ModeReadout,
                FirmwareFunction::OcTable,
            ][..],
        ),
        (
            Shape::G2,
            &[FirmwareFunction::FanRpm, FirmwareFunction::EcTemp][..],
        ),
    ] {
        let laptop = with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(shape));
        let known = every_getter(&run(laptop.sysfs()));
        assert_eq!(catalogue::check_known(&known), Ok(()));
        let test = test_with(&laptop, &known);
        for wanted in functions {
            let result = function(&test, *wanted);
            assert_eq!(result.verdict, Verdict::Recognised, "{shape:?} {wanted:?}");
            assert_eq!(result.implementation.as_deref(), Some("every-getter"));
        }
    }
}

#[test]
fn a_function_known_to_be_avoided_names_the_avoided_version() {
    let laptop = with_firmware("82rg", &SyntheticFirmware::new(Shape::G1));
    let test = run(laptop.sysfs());
    let mut known = getters(&test, &["FAN.7.0"], "g1-fan-get");
    known.extend(
        getters(&test, &["FAN.7.1"], "g1-fan-avoid")
            .into_iter()
            .map(|row| Known {
                class: Class::Avoid(AvoidReason::HoldsMutex),
                ..row
            }),
    );
    let test = test_with(&laptop, &known);
    let fans = function(&test, FirmwareFunction::FanRpm);
    assert_eq!(fans.verdict, Verdict::KnownAvoid);
    assert_eq!(fans.implementation.as_deref(), Some("g1-fan-avoid"));
}

#[test]
fn the_kernel_may_number_every_wmi_device() {
    for shape in [Shape::G0, Shape::G1, Shape::G2] {
        let plain = run(with_firmware("82rg", &SyntheticFirmware::new(shape)).sysfs());
        let firmware = SyntheticFirmware {
            numbered_names: true,
            ..SyntheticFirmware::new(shape)
        };
        let laptop = with_firmware("82rg", &firmware);
        let gamezone = format!("{}/{}-0", paths::WMI_DEVICES, crate::ids::WMI_GAMEZONE);
        assert!(laptop.sysfs().path(&gamezone).is_symlink());
        let numbered = run(laptop.sysfs());
        assert_eq!(numbered, plain, "{shape:?}");
    }
    // Two devices of one GUID, both numbered: ambiguous.
    let firmware = SyntheticFirmware {
        numbered_names: true,
        duplicate_guid: true,
        ..SyntheticFirmware::new(Shape::G1)
    };
    let test = run(with_firmware("82rg", &firmware).sysfs());
    assert_eq!(verdict(&test, "GZ.45"), Verdict::Ambiguous);
    assert_eq!(verdict(&test, "FAN.7.0"), Verdict::Similar);
}

#[test]
fn the_static_map_reads_wdg_as_the_kernel_does() {
    let plain = run(with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G1)).sysfs());
    let statics = |firmware: SyntheticFirmware| {
        let firmware = SyntheticFirmware {
            live_map: false,
            ..firmware
        };
        run(with_firmware("83f5-linux-7.2", &firmware).sysfs())
    };
    // A size below the bytes, and a part record at the end; a device named by `_CID`.
    for (what, firmware) in [
        (
            "odd _WDG",
            SyntheticFirmware {
                odd_wdg: true,
                ..SyntheticFirmware::new(Shape::G1)
            },
        ),
        (
            "_CID",
            SyntheticFirmware {
                cid_only: true,
                ..SyntheticFirmware::new(Shape::G1)
            },
        ),
    ] {
        let test = statics(firmware);
        assert_eq!(test.keys, plain.keys, "{what}");
        assert!(
            test.interfaces
                .iter()
                .all(|i| i.source == MapSource::Static),
            "{what}"
        );
    }
    // A `_HID` defined twice cannot be told: every GUID may be its.
    let test = statics(SyntheticFirmware {
        hid_twice: true,
        ..SyntheticFirmware::new(Shape::G1)
    });
    for result in &test.keys {
        assert_eq!(result.verdict, Verdict::Ambiguous, "{}", result.key);
    }
}

#[test]
fn the_flags_of_a_guid_say_how_the_kernel_calls_it() {
    let plain = run(with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G1)).sysfs());
    // A string input: `ToInteger (Arg2)` is not folded, so both arms stay.
    for live_map in [true, false] {
        let firmware = SyntheticFirmware {
            main_flags: Some(0x6),
            live_map,
            ..SyntheticFirmware::new(Shape::G1)
        };
        let test = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
        let fan = key(&test, "FAN.7.0");
        assert!(fan.dispatch_unfolded, "{live_map}");
        assert_ne!(fan.path, key(&plain, "FAN.7.0").path, "{live_map}");
        assert_eq!(fan.reads, ["FAN1", "FAN2"], "{live_map}");
    }
    // `_WDG` says data block: the kernel never calls `WMxx`.
    let firmware = SyntheticFirmware {
        main_flags: Some(0x0),
        ..SyntheticFirmware::new(Shape::G1)
    };
    let test = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
    for name in ["FAN.7.0", "FAN.8.3", "FAN.1"] {
        assert_eq!(verdict(&test, name), Verdict::Missing, "{name}");
    }
    let fan = test
        .interfaces
        .iter()
        .find(|i| i.guid == crate::ids::WMI_FAN)
        .unwrap();
    assert_eq!(fan.handler, HandlerFact::Missing);
    // An expensive data block: the kernel runs `WCxx` first, which the key does not follow.
    let firmware = SyntheticFirmware {
        expensive_blocks: true,
        ..SyntheticFirmware::new(Shape::G1)
    };
    let test = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
    let block = key(&test, &format!("BLOCK.{}", crate::ids::WMI_FAN_TABLE));
    assert_eq!(block.verdict, Verdict::Unparsed);
    assert_eq!(block.reason, Some(Incomplete::Closure));
    assert_eq!(verdict(&test, "FAN.7.0"), Verdict::Similar);
}

#[test]
fn a_lone_ssdt_is_read_and_a_psdt_makes_the_test_unreadable() {
    let firmware = SyntheticFirmware {
        handlers_in_ssdt: true,
        ..SyntheticFirmware::new(Shape::G2)
    };
    let plain = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
    // Linux numbers a table only when there are more than one: the handlers in `SSDT`.
    let laptop = with_firmware("83f5-linux-7.2", &firmware);
    let tables = paths::ACPI_TABLES;
    let handlers = fs::read(laptop.sysfs().path(&format!("{tables}/SSDT2"))).unwrap();
    laptop.remove(&format!("{tables}/SSDT1"));
    laptop.remove(&format!("{tables}/SSDT2"));
    laptop.put_bytes(&format!("{tables}/SSDT"), &handlers);
    let (lone, opened) = run_recorded(laptop.sysfs());
    assert_eq!(opened.len(), 2, "{opened:?}");
    assert_eq!(lone.tables.count, 2);
    assert_eq!(lone.keys, plain.keys);
    // A PSDT holds names too, and is never read.
    laptop.put_bytes(&format!("{tables}/PSDT"), &handlers);
    let (test, opened) = run_recorded(laptop.sysfs());
    assert!(!opened.iter().any(|path| path.ends_with("PSDT")));
    assert_unreadable(&test, "a PSDT");
}

#[test]
fn too_many_tables_or_bytes_make_the_test_unreadable() {
    let firmware = SyntheticFirmware::new(Shape::G1);
    let ssdt = firmware.tables()[1].1.clone();
    let tables = paths::ACPI_TABLES;
    // 257 SSDTs and the DSDT.
    let laptop = with_firmware("83f5-linux-7.2", &firmware);
    for n in 2..=257 {
        laptop.put_bytes(&format!("{tables}/dynamic/SSDT{n}"), &ssdt);
    }
    let (test, opened) = run_recorded(laptop.sysfs());
    assert_eq!(opened.len(), sources::MAX_TABLES);
    assert_unreadable(&test, "257 SSDTs");
    // Four tables as large as allowed, and more.
    let laptop = with_firmware("83f5-linux-7.2", &firmware);
    let mut long = ssdt.clone();
    long.resize(sources::MAX_TABLE as usize, 0);
    crate::aml::asm::fix_header(&mut long);
    for n in 2..=5 {
        laptop.put_bytes(&format!("{tables}/SSDT{n}"), &long);
    }
    assert_unreadable(&run(laptop.sysfs()), "more than 32 MiB");
}

#[test]
fn a_run_shares_one_budget() {
    let laptop = with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G1));
    let sources = sources::read(laptop.sysfs());
    let live = LiveMap::read(laptop.sysfs());
    let limits = |objects: usize, fuel: u64| Limits {
        objects,
        fuel,
        ..Limits::DEFAULT
    };
    let test = analyse_with(&sources, &live, &[], limits(1, Limits::DEFAULT.fuel)).result;
    assert_unreadable_by_limit(&test, "one object");
    // Enough for the namespace, not for every key.
    let ns = Namespace::load(sources.tables.clone(), Limits::DEFAULT).unwrap();
    let test = analyse_with(&sources, &live, &[], limits(100_000, ns.steps() + 50)).result;
    assert_unreadable_by_limit(&test, "the fuel");
}

fn assert_unreadable_by_limit(test: &FirmwareTest, what: &str) {
    for result in &test.keys {
        assert_eq!(
            result.verdict,
            Verdict::Unreadable,
            "{what}: {}",
            result.key
        );
        assert_eq!(result.reason, Some(Incomplete::TooComplex), "{what}");
    }
    assert!(test.interfaces.is_empty(), "{what}");
}

#[test]
fn a_handler_in_an_ssdt_is_the_same_handler() {
    let plain = run(with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G2)).sysfs());
    let firmware = SyntheticFirmware {
        handlers_in_ssdt: true,
        ..SyntheticFirmware::new(Shape::G2)
    };
    let split = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
    assert_eq!(split.tables.count, plain.tables.count + 1);
    assert_eq!(split.keys, plain.keys);
    assert_eq!(split.functions, plain.functions);
    assert_eq!(split.interfaces, plain.interfaces);
}

#[test]
fn two_devices_may_both_use_object_aa() {
    for shape in [Shape::G1, Shape::G2] {
        let plain = run(with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(shape)).sysfs());
        let firmware = SyntheticFirmware {
            shared_object_id: true,
            ..SyntheticFirmware::new(shape)
        };
        let shared = run(with_firmware("83f5-linux-7.2", &firmware).sysfs());
        // Each GUID reaches its own device's WMAA: the same code as before.
        assert_eq!(shared.keys, plain.keys, "{shape:?}");
        let gamezone = shared
            .interfaces
            .iter()
            .find(|i| i.guid == crate::ids::WMI_GAMEZONE)
            .unwrap();
        assert_eq!(gamezone.device.as_deref(), Some("WMI2"));
        assert_eq!(gamezone.object.as_deref(), Some("AA"));
        assert!(
            shared
                .interfaces
                .iter()
                .filter(|i| i.guid != crate::ids::WMI_GAMEZONE && i.object.as_deref() == Some("AA"))
                .all(|i| i.device.as_deref() == Some("WMI1"))
        );
        // Without the live map too.
        let statics = SyntheticFirmware {
            live_map: false,
            ..firmware
        };
        let test = run(with_firmware("83f5-linux-7.2", &statics).sysfs());
        assert_eq!(test.keys, plain.keys, "{shape:?}");
    }
}

#[test]
fn a_guid_listed_twice_is_ambiguous() {
    let firmware = SyntheticFirmware {
        duplicate_guid: true,
        ..SyntheticFirmware::new(Shape::G1)
    };
    let laptop = with_firmware("82rg", &firmware);
    assert!(
        laptop
            .sysfs()
            .path(&format!(
                "{}/{}-1",
                paths::WMI_DEVICES,
                crate::ids::WMI_GAMEZONE
            ))
            .exists()
    );
    let test = run(laptop.sysfs());
    for name in ["GZ.45", "GZ.47", "GZ.42"] {
        assert_eq!(verdict(&test, name), Verdict::Ambiguous, "{name}");
    }
    // The other GUIDs are not affected.
    assert_eq!(verdict(&test, "FAN.7.0"), Verdict::Similar);
    let gamezone = test
        .interfaces
        .iter()
        .find(|i| i.guid == crate::ids::WMI_GAMEZONE)
        .unwrap();
    assert!(gamezone.duplicated);
    assert_eq!(
        function(&test, FirmwareFunction::ModeReadout).verdict,
        Verdict::Ambiguous
    );
}

#[test]
fn the_test_opens_only_dsdt_and_ssdts() {
    let laptop = with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G1));
    let tables = paths::ACPI_TABLES;
    let dsdt = fs::read(laptop.sysfs().path(&format!("{tables}/DSDT"))).unwrap();
    let ssdt = fs::read(laptop.sysfs().path(&format!("{tables}/SSDT1"))).unwrap();
    // Tables the test must never open, some of them valid tables.
    let tripwires = [
        "MSDM",
        "SLIC",
        "$H2O",
        "data/BERT",
        "DSDT.bak",
        "SSDT01",
        "FACP",
        "dynamic/MSDM",
        "dynamic/DSDT",
    ];
    for name in tripwires {
        laptop.put_bytes(&format!("{tables}/{name}"), &dsdt);
    }
    // A valid dynamic SSDT is read.
    let mut dynamic = ssdt.clone();
    dynamic[10] = b'X';
    crate::aml::asm::fix_header(&mut dynamic);
    laptop.put_bytes(&format!("{tables}/dynamic/SSDT2"), &dynamic);

    let (test, opened) = run_recorded(laptop.sysfs());
    let names: Vec<String> = opened
        .iter()
        .map(|path| {
            path.strip_prefix(laptop.sysfs().path(tables))
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, ["DSDT", "SSDT1", "dynamic/SSDT2"]);
    assert_eq!(test.tables.count, 3);
    assert_eq!(test.tables.dynamic, 1);
    assert_eq!(verdict(&test, "FAN.7.0"), Verdict::Similar);

    // A link named like an SSDT is never opened, and the test cannot be complete without it.
    let link = laptop.sysfs().path(&format!("{tables}/SSDT9"));
    std::os::unix::fs::symlink("MSDM", &link).unwrap();
    let (test, opened) = run_recorded(laptop.sysfs());
    assert!(!opened.iter().any(|path| path == &link), "{opened:?}");
    for path in &opened {
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(
            name == "DSDT" || sources::table_number(&name, false).is_some(),
            "{path:?}"
        );
    }
    assert_eq!(test.tables.unreadable, 1);
    assert!(test.keys.iter().all(|k| k.verdict == Verdict::Unreadable));
}

/// Writes `bytes` as the table `name` of a G1 laptop and runs the test.
fn with_table(name: &str, bytes: &[u8]) -> FirmwareTest {
    let laptop = with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G1));
    laptop.put_bytes(&format!("{}/{name}", paths::ACPI_TABLES), bytes);
    run(laptop.sysfs())
}

fn assert_unreadable(test: &FirmwareTest, what: &str) {
    assert!(test.tables.unreadable > 0, "{what}");
    assert!(test.interfaces.is_empty(), "{what}");
    for result in &test.keys {
        assert_eq!(
            result.verdict,
            Verdict::Unreadable,
            "{what}: {}",
            result.key
        );
        assert_eq!(result.path, None, "{what}");
    }
    for result in &test.functions {
        let expected = if matches!(
            result.function,
            FirmwareFunction::IgpuOnly | FirmwareFunction::HybridAuto
        ) {
            Verdict::NotApplicable
        } else {
            Verdict::Unreadable
        };
        assert_eq!(result.verdict, expected, "{what}: {:?}", result.function);
    }
}

#[test]
fn tables_that_cannot_be_read_whole_make_the_test_unreadable() {
    let firmware = SyntheticFirmware::new(Shape::G1);
    let tables = firmware.tables();
    let ssdt = &tables[1].1;

    let mut checksum = ssdt.clone();
    checksum[9] = checksum[9].wrapping_add(1);
    assert_unreadable(&with_table("SSDT1", &checksum), "a bad checksum");

    let mut signature = ssdt.clone();
    signature[..4].copy_from_slice(b"DSDT");
    crate::aml::asm::fix_header(&mut signature);
    assert_unreadable(&with_table("SSDT1", &signature), "another signature");

    assert_unreadable(
        &with_table("SSDT1", &ssdt[..ssdt.len() - 1]),
        "fewer bytes than the header says",
    );
    assert_unreadable(&with_table("SSDT1", &ssdt[..20]), "shorter than a header");

    let mut long = ssdt.clone();
    long.resize(sources::MAX_TABLE as usize + 1, 0);
    crate::aml::asm::fix_header(&mut long);
    assert_unreadable(&with_table("SSDT2", &long), "too long");

    // A table that cannot be opened.
    let laptop = with_firmware("83f5-linux-7.2", &firmware);
    laptop.unreadable(&format!("{}/SSDT1", paths::ACPI_TABLES));
    assert_unreadable(&run(laptop.sysfs()), "a folder in its place");

    // No DSDT, or no tables at all (no model has them).
    let laptop = with_firmware("83f5-linux-7.2", &firmware);
    laptop.remove(&format!("{}/DSDT", paths::ACPI_TABLES));
    assert_unreadable(&run(laptop.sysfs()), "no DSDT");
    let bare = FakeLaptop::new("82rg");
    let test = run(bare.sysfs());
    assert_unreadable(&test, "no tables");
    assert_eq!(test.tables.count, 0);
}

#[test]
fn the_result_reads_back_and_tolerates_a_newer_service() {
    let laptop = with_firmware("83f5-linux-7.2", &SyntheticFirmware::new(Shape::G2));
    let test = run(laptop.sysfs());
    let text = json(&test);
    assert!(text.contains("\"fans_mirrored\":false"), "{text}");
    assert!(text.contains("\"loop\":false"), "{text}");
    assert!(text.contains("\"unparsed_bytes\":\"0\""), "{text}");
    let back: FirmwareTest = serde_json::from_str(&text).unwrap();
    assert_eq!(back, test);

    let newer = r#"{
        "engine": 2,
        "tables": {"count": 3, "unparsed_bytes": "<1M", "dynamic_loaded": 2},
        "interfaces": [{"guid": "X", "source": "firmware-cache", "handler": "relocated"}, 7],
        "functions": [
            {"function": "fan-rpm", "verdict": "recognised", "implementation": "g2-fan-a"},
            {"function": "rgb-light", "verdict": "half-known"}
        ],
        "keys": [{"key": "OTHER.17.04030001", "verdict": "probable", "reason": "cosmic-ray",
                  "mutex": "spinning", "notifies": ["device", "bus", 3], "loop": true,
                  "brand_new": {"a": 1}, "reads": ["FANS", {"x": 1}], "path": 7,
                  "sleeps_ms": 1e12, "uninit": "maybe"},
                 {"key": 5, "mutex": 7, "writes": "FAN1", "io_ports": [178]}],
        "sensors_module": {"loaded": true}
    }"#;
    let read: FirmwareTest = serde_json::from_str(newer).unwrap();
    assert_eq!(read.engine, 2);
    assert_eq!(read.tables.count, 3);
    assert_eq!(read.tables.unparsed_bytes, UnparsedBytes::Unknown);
    assert_eq!(read.interfaces.len(), 1);
    assert_eq!(read.interfaces[0].source, MapSource::Unknown);
    assert_eq!(read.interfaces[0].handler, HandlerFact::Unknown);
    assert_eq!(read.functions[1].function, FirmwareFunction::Unknown);
    assert_eq!(read.functions[1].verdict, Verdict::Unknown);
    assert_eq!(
        read.function(FirmwareFunction::FanRpm).unwrap().verdict,
        Verdict::Recognised
    );
    let key = &read.keys[0];
    assert_eq!(key.verdict, Verdict::Unknown);
    assert_eq!(key.reason, Some(Incomplete::Unknown));
    assert_eq!(key.mutex, Some(MutexFact::Unknown));
    assert_eq!(key.notifies, [NotifyKind::Device, NotifyKind::Other]);
    assert!(key.loops);
    assert_eq!(key.reads, ["FANS"]);
    assert_eq!(key.path, None);
    assert_eq!(key.sleeps_ms, u32::MAX);
    assert!(!key.uninit);
    let odd = &read.keys[1];
    assert_eq!(odd.key, "");
    assert_eq!(odd.mutex, None);
    assert!(odd.writes.is_empty() && odd.io_ports.is_empty());
    let numbers: FirmwareTest =
        serde_json::from_str(r#"{"engine": "two", "tables": {"count": -1}, "fans_mirrored": 1}"#)
            .unwrap();
    assert_eq!(numbers.engine, 0);
    assert_eq!(numbers.tables.count, 0);
    assert!(!numbers.mirrored_fans);
    // An older service's answer, or none at all.
    let empty: FirmwareTest = serde_json::from_str("{}").unwrap();
    assert_eq!(empty, FirmwareTest::default());
    assert_eq!(empty.tables.unparsed_bytes, UnparsedBytes::Unknown);
}

#[test]
fn known_table_keeps_its_rules() {
    assert_eq!(catalogue::check_known(KNOWN), Ok(()));
    let source = include_str!("known.rs");
    assert!(
        source.starts_with(
            "// Generated by `cargo run -p legion-control-core --example firmware-facts -- emit`. \
             Do not edit.\n"
        ),
        "the generated header"
    );
    assert!(
        !source.contains("://") && !source.contains("www."),
        "no URLs"
    );
    // The rows hold nothing but keys, hashes, ids and classes: no comment, and no string but a
    // path, an implementation id or a catalogue GUID.
    let rows = source
        .split_once("pub const KNOWN: &[Known] = &[\n")
        .expect("the KNOWN line")
        .1;
    assert!(rows.ends_with("];\n"));
    assert!(!rows.contains("//") && !rows.contains("/*"), "no comment");
    for (i, literal) in rows.split('"').enumerate().filter(|(i, _)| i % 2 == 1) {
        let allowed = catalogue::is_implementation(literal)
            || (literal.len() == 32 && literal.bytes().all(|c| c.is_ascii_hexdigit()))
            || INTERFACES.iter().any(|interface| interface.guid == literal);
        assert!(allowed, "string {i} of KNOWN: {literal:?}");
    }
    for line in rows.lines().filter(|line| !line.trim().is_empty()) {
        let line = line.trim();
        assert!(
            line == "];" || (line.starts_with("Known { key: Key::") && line.ends_with("},")),
            "{line}"
        );
    }

    // The rules catch each kind of bad row.
    let good = Known {
        key: Key::Fan(7, Some(0)),
        path: "0123456789abcdef0123456789abcdef",
        implementation: "g1-fan-a",
        class: Class::Getter {
            unit: Unit::Rpm,
            mul: 1,
            div: 1,
            evidence: Evidence::Run,
        },
    };
    assert_eq!(catalogue::check_known(&[good]), Ok(()));
    let celsius = Class::Getter {
        unit: Unit::Celsius,
        mul: 1,
        div: 1,
        evidence: Evidence::Static,
    };
    let flag = Class::Getter {
        unit: Unit::Flag,
        mul: 1,
        div: 1,
        evidence: Evidence::Static,
    };
    for (key, class) in [
        (Key::Gz(8), good.class),
        (Key::Other(catalogue::OTHER_GET, 0x0403_0004), good.class),
        (Key::Fan(8, Some(4)), celsius),
        (Key::Gz(19), celsius),
        (Key::Gz(23), flag),
    ] {
        let row = Known { key, class, ..good };
        assert_eq!(catalogue::check_known(&[row]), Ok(()), "{row:?}");
    }
    let bad = [
        Known {
            path: "0123456789ABCDEF0123456789ABCDEF",
            ..good
        },
        Known {
            path: "0123456789abcdef",
            ..good
        },
        Known {
            implementation: "g1-82rg",
            ..good
        },
        Known {
            implementation: "see https://x",
            ..good
        },
        Known {
            key: Key::Gz(99),
            ..good
        },
        Known {
            key: Key::Gz(42),
            ..good
        },
        Known {
            class: Class::Setter,
            ..good
        },
        Known {
            class: Class::Getter {
                unit: Unit::Rpm,
                mul: 0,
                div: 1,
                evidence: Evidence::Run,
            },
            ..good
        },
        // A unit that is not the function's: a fan in °C, a temperature in RPM, and a key of
        // neither function in RPM.
        Known {
            class: Class::Getter {
                unit: Unit::Celsius,
                mul: 1,
                div: 1,
                evidence: Evidence::Run,
            },
            ..good
        },
        Known {
            key: Key::Other(catalogue::OTHER_GET, 0x0504_0000),
            ..good
        },
        Known {
            key: Key::Gz(18),
            ..good
        },
        Known {
            key: Key::Gz(23),
            ..good
        },
    ];
    for row in bad {
        assert!(catalogue::check_known(&[row]).is_err(), "{row:?}");
    }
    assert!(catalogue::check_known(&[good, good]).is_err(), "twice");
    let avoided = Known {
        key: Key::Gz(42),
        class: Class::Avoid(AvoidReason::WritesHardware),
        ..good
    };
    assert_eq!(catalogue::check_known(&[good, avoided]), Ok(()));
    // A call never made takes only avoid rows.
    let never = Known {
        key: Key::Other(catalogue::OTHER_GET, 0x0208_0000),
        class: Class::Avoid(AvoidReason::WritesHardware),
        ..good
    };
    assert_eq!(catalogue::check_known(&[never]), Ok(()));
    let getter = Known {
        class: good.class,
        ..never
    };
    assert!(catalogue::check_known(&[getter]).is_err());
    let set = Known {
        key: Key::Other(catalogue::OTHER_SET, 0),
        ..never
    };
    assert_eq!(catalogue::check_known(&[set]), Ok(()));
}

#[test]
fn per_machine_values_do_not_change_the_result() {
    for shape in [Shape::G0, Shape::G1, Shape::G2] {
        let base = SyntheticFirmware::new(shape);
        let reference = run(with_firmware("83f5-linux-7.2", &base).sysfs());
        let other = SyntheticFirmware {
            gnvs: 0x7FF0_0000,
            oem_id: *b"OTHER ",
            oem_table_id: "BUILD42",
            oem_revision: 0x0123_4567,
            name_value: 0xDEAD,
            first_ssdt: 7,
            padding: 5,
            ..base.clone()
        };
        let varied = run(with_firmware("83ky-linux-6.17", &other).sysfs());
        assert_eq!(json(&varied), json(&reference), "{shape:?}");
        // An unrelated SSDT the firmware loaded at run time counts only as a table.
        let laptop = with_firmware("82rg", &other);
        laptop.put_bytes(
            &format!("{}/dynamic/SSDT40", paths::ACPI_TABLES),
            &unrelated_ssdt(),
        );
        let loaded = run(laptop.sysfs());
        assert_eq!(loaded.tables.dynamic, 1);
        assert_eq!(json(&loaded.keys), json(&reference.keys), "{shape:?}");
        assert_eq!(
            json(&loaded.functions),
            json(&reference.functions),
            "{shape:?}"
        );
        assert_eq!(loaded.interfaces, reference.interfaces);
        // Recognised on both, from the hashes of one.
        let fans = match shape {
            Shape::G0 => ["GZ.8", "GZ.9"],
            Shape::G1 => ["FAN.7.0", "FAN.7.1"],
            Shape::G2 => ["OTHER.17.04030001", "OTHER.17.04030002"],
        };
        let known = getters(&reference, &fans, "fan-test");
        let first = test_with(&with_firmware("83f5-linux-7.2", &base), &known);
        let second = test_with(&with_firmware("lll-0.1.11-7.0", &other), &known);
        assert_eq!(
            function(&first, FirmwareFunction::FanRpm).verdict,
            Verdict::Recognised
        );
        assert_eq!(json(&first), json(&second), "{shape:?}");
    }
}

#[test]
fn the_result_holds_no_byte_of_the_tables() {
    let firmware = SyntheticFirmware {
        oem_table_id: "SECRET1",
        ..SyntheticFirmware::new(Shape::G2)
    };
    let text = json(&run(with_firmware("83f5-linux-7.2", &firmware).sysfs()));
    for planted in [
        "SECRET1", "LCTEST", "LCAS", "LCTS0001", "PCI0", "LPC0", "EC0", "ECMX",
    ] {
        assert!(!text.contains(planted), "{planted} in {text}");
    }
    for (_, table) in firmware.tables() {
        for window in table.windows(8) {
            let printable = String::from_utf8_lossy(window);
            if window.iter().all(|c| c.is_ascii_graphic()) {
                assert!(!text.contains(&*printable), "{printable} in {text}");
            }
        }
    }
}

/// Every file of a folder, recursively.
fn files(dir: &FsPath) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    out
}

/// The code of the service's GetFirmwareTest file, without its test module. That module must be
/// the last thing in the file, so no code can hide after it.
fn service_code(text: &str) -> &str {
    let marker = "\n#[cfg(test)]\nmod tests {\n";
    assert_eq!(text.matches(marker).count(), 1, "one test module");
    assert_eq!(text.matches("#[cfg(test)]").count(), 1, "one test module");
    let (code, tests) = text.split_once(marker).unwrap();
    // Inside the module everything is indented; only its closing brace is not.
    let top: Vec<&str> = tests
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(' '))
        .collect();
    assert_eq!(top, ["}"], "code after the test module");
    assert!(tests.trim_end().ends_with('}'));
    code
}

#[test]
fn the_analyser_has_no_write_api() {
    let core = FsPath::new(env!("CARGO_MANIFEST_DIR"));
    let mut scanned = files(&core.join("src/aml"));
    scanned.extend(files(&core.join("src/fwtest")));
    // The service's side of it, GetFirmwareTest.
    let service = core.join("../legion-controld/src/firmware_test.rs");
    assert!(service.is_file(), "{service:?}");
    scanned.push(service);
    // Built here, so that this file does not match itself.
    let banned: Vec<String> = [
        ["fs::", "write"],
        ["File::", "create"],
        [".write(", "true)"],
        [".app", "end("],
        [".cre", "ate("],
        [".truncate(", "true)"],
        ["remove_", "file"],
        ["remove_", "dir"],
        ["create_", "dir"],
        ["un", "link"],
        ["hard_", "link"],
        ["fs::", "copy"],
        ["ren", "ame("],
        ["set_", "permissions"],
        ["set_", "len("],
        ["write_", "at("],
        ["write_", "all("],
        ["std::", "process"],
        ["Command", "::new"],
        ["rustix::fs::", "open"],
        ["rustix::", "io::"],
        ["OFlags::", "WRONLY"],
        ["OFlags::", "RDWR"],
        ["OFlags::", "CREATE"],
        ["OFlags::", "TRUNC"],
        ["OFlags::", "APPEND"],
        ["io", "ctl"],
        ["lib", "c::"],
    ]
    .iter()
    .map(|parts| parts.concat())
    .collect();
    let options = ["Open", "Options"].concat();
    let opening = [["File::", "options"].concat(), ["File::", "open"].concat()];
    let flags = ["custom_", "flags("].concat();
    // The one flag the tables are opened with, besides the standard library's.
    let only_flag = [
        "custom_",
        "flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)",
    ]
    .concat();
    // Only the tables' reader reads files whole (the WMI map reads single lines).
    let reading = [
        ["fs::", "read("].concat(),
        ["read_to_", "end"].concat(),
        ["read_to_", "string"].concat(),
        ["ACPI_", "TABLES"].concat(),
    ];
    assert!(scanned.len() >= 15, "{scanned:?}");
    for path in scanned {
        let text = fs::read_to_string(&path).unwrap();
        for needle in &banned {
            assert!(!text.contains(needle.as_str()), "{needle} in {path:?}");
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name == "sources.rs" {
            assert_eq!(text.matches(&flags).count(), 1, "{path:?}");
            assert_eq!(text.matches(&only_flag).count(), 1, "{path:?}");
        } else {
            assert!(!text.contains(&flags), "{flags} in {path:?}");
            assert!(!text.contains(&options), "{options} in {path:?}");
            for needle in &opening {
                assert!(!text.contains(needle.as_str()), "{needle} in {path:?}");
            }
            // The service's file reads tables only in its tests, which come last in it.
            let code = if path.ends_with("legion-controld/src/firmware_test.rs") {
                service_code(&text)
            } else if name == "tests.rs" {
                ""
            } else {
                &text
            };
            for needle in &reading {
                assert!(!code.contains(needle.as_str()), "{needle} in {path:?}");
            }
        }
    }
}

#[test]
fn the_gaps_name_the_calls_refused_and_the_names_not_found() {
    use crate::aml::{Table, asm};
    let dsdt = asm::table(
        "DSDT",
        2,
        "GAPS",
        &[
            asm::external("\\_SB.XTRN", 8, 1),
            asm::method(
                "\\_SB.WMAB",
                3,
                false,
                0,
                &[
                    asm::store(asm::call("\\_SB.XTRN", &[asm::one()]), asm::local(0)),
                    asm::store(asm::call("\\_SB.XTRN", &[asm::zero()]), asm::local(1)),
                    asm::ret(asm::path("\\_SB.NONE")),
                ],
            ),
        ],
    );
    let ns = Namespace::load(vec![Table::parse(dsdt).unwrap()], Limits::DEFAULT).unwrap();
    let Resolved::Object(handler) = ns.find("\\_SB.WMAB") else {
        panic!("no handler");
    };
    let args = [Value::Int(0), Value::Int(1), Value::Unknown];
    let residual = specialise::specialise(&ns, handler, &args);
    assert_eq!(residual.gap, Some(Gap::Closure));
    // Each once, in order.
    assert_eq!(gaps(&residual), ["call \\_SB_.XTRN", "name \\_SB_.NONE"]);
}
