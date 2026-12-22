use super::*;
use crate::aml::asm::{self, Aml, Fld};
use crate::aml::{Limits, Table};
use crate::fake::{FakeLaptop, Shape, SyntheticFirmware};
use crate::fwtest::known::{KERNEL, KNOWN, UnusableFanTest};
use crate::fwtest::sources::{self, Sources};
use crate::fwtest::{Analysis, analyse, analyse_for, run};
use crate::ids;
use crate::model::{FirmwareTest, KernelCode as C};
use crate::paths;

/// A machine type the project did not test.
const UNTESTED: &str = "83f5-linux-7.2";

fn with_firmware(model: &str, firmware: &SyntheticFirmware) -> FakeLaptop {
    let laptop = FakeLaptop::new(model);
    firmware.install(&laptop);
    laptop
}

fn analysed(laptop: &FakeLaptop, known: &[Known], manifests: &[Manifest]) -> Analysis {
    let sources = sources::read(laptop.sysfs());
    let live = LiveMap::read(laptop.sysfs());
    analyse_for(&sources, &live, known, Some(manifests), Limits::DEFAULT)
}

fn text(value: String) -> &'static str {
    String::leak(value)
}

/// The test of `laptop` with its readings of the module recognised.
pub(crate) fn recognised(laptop: &FakeLaptop) -> FirmwareTest {
    analysed(laptop, &rows(laptop), KERNEL).result
}

/// Getter rows for the calls of the module that `laptop` has.
fn rows(laptop: &FakeLaptop) -> Vec<Known> {
    let sources = sources::read(laptop.sysfs());
    let found = analyse(&sources, &LiveMap::read(laptop.sysfs()), &[]);
    let keys = found.keys.iter().filter(|k| GETTERS.contains(&k.key));
    keys.filter_map(|k| {
        Some(Known {
            key: k.key,
            path: text(k.result.path.clone()?),
            implementation: "g1-fan-a",
            class: Class::Getter {
                unit: catalogue::getter_unit(&k.key)?,
                mul: 1,
                div: 1,
                evidence: crate::fwtest::known::Evidence::Static,
            },
        })
    })
    .collect()
}

/// The manifest of a reviewed handler, with every reading it gives.
fn manifest_of(review: &Review) -> Manifest {
    let mut refs: Vec<RawRef> = Vec::new();
    let mut channels = Vec::new();
    for getter in &review.getters {
        assert_eq!(getter.refused, Vec::<String>::new());
        for found in &getter.refs {
            let new = RawRef {
                kind: found.kind,
                scope: text(path_text(&found.scope)),
                name: text(found.name.to_string()),
                path: text(path_text(&found.path)),
                raw: text(found.raw.clone()),
            };
            if !refs.contains(&new) {
                refs.push(new);
            }
        }
        let kind = match catalogue::getter_unit(&getter.key) {
            Some(Unit::Rpm) => SensorKind::Fan,
            _ => SensorKind::Temp,
        };
        let index = 1 + channels
            .iter()
            .filter(|c: &&Channel| c.kind == kind)
            .count() as u8;
        let label = LABELS.iter().find(|l| (l.0, l.1) == (kind, index));
        channels.push(Channel {
            kind,
            index,
            label: label.expect("a label").2,
            key: getter.key,
            mul: 1,
            div: 1,
        });
    }
    let wdg = match &review.wdg {
        WdgReview::Method { raw, buffers } => {
            let buffers = buffers.as_ref().expect("a method a manifest can have");
            let names: Vec<&'static str> = buffers.iter().map(|b| text(b.to_string())).collect();
            Wdg::Method {
                raw: text(raw.clone()),
                buffers: Vec::leak(names),
            }
        }
        _ => Wdg::Static,
    };
    Manifest {
        id: "g1-made-up",
        interface: review.interface,
        device: text(path_text(&review.device)),
        uid: text(review.uid.clone().expect("a _UID")),
        object: text(review.object.clone()),
        wdg,
        handler: text(path_text(&review.handler)),
        raw: text(review.raw.clone()),
        refs: Vec::leak(refs),
        channels: Vec::leak(channels),
        unusable_fan_test: None,
    }
}

fn review_of(analysis: &Analysis, interface: SensorInterface) -> &Review {
    let kernel = analysis.kernel.as_ref().expect("the kernel part");
    let mut found = kernel.reviews.iter().filter(|r| r.interface == interface);
    found.next().expect("a handler")
}

fn code(analysis: &Analysis) -> KernelCode {
    let facts = analysis.result.kernel.as_ref().expect("the kernel part");
    facts.codes[0].code
}

#[test]
fn the_manifests_keep_their_rules() {
    assert_eq!(check_manifests(KERNEL, KNOWN), Ok(()));
    // The list of calls allows no more than was reviewed.
    for key in GETTERS {
        let used = KERNEL.iter().flat_map(|m| m.channels).any(|c| c.key == key);
        assert!(used, "{key}: in no manifest");
    }
    let ids: Vec<&str> = KERNEL.iter().map(|m| m.id).collect();
    let want = [
        "g0-sensors-a",
        "g1-sensors-a",
        "g2-fan-d",
        "g2-fan-e1",
        "g2-fan-e2",
        "g2-fan-f",
        "g2-fan-g",
        "g2-fan-h",
        "g2-fan-k",
    ];
    assert_eq!(ids, want);
    // One exception to "no fans where the firmware has Fan Test Data".
    let mut unusable = KERNEL.iter().filter(|m| m.unusable_fan_test.is_some());
    assert_eq!(unusable.next().map(|m| m.id), Some("g2-fan-k"));
    assert!(unusable.next().is_none());

    let good = KERNEL[1];
    let other = KERNEL[2];
    let channel = good.channels[0];
    let wanted = good.refs[0];
    let refuses = |what: &str, manifest: Manifest| {
        let result = check_manifests(&[manifest], KNOWN);
        assert!(result.is_err(), "{what}");
    };
    assert_eq!(check_manifests(&[good], KNOWN), Ok(()));
    assert!(check_manifests(&[good, good], KNOWN).is_err(), "twice");
    for id in [
        "g3-fan-a",
        "g1-82rg",
        "g1-",
        "g1-Fan",
        "fan",
        "g1-abcdefghijabcdefghijk",
    ] {
        refuses(id, Manifest { id, ..good });
    }
    let device = "\\_SB.GZFD";
    refuses("a short NameSeg", Manifest { device, ..good });
    let handler = "\\_SB_.GZFD.WMB5";
    refuses("another handler", Manifest { handler, ..good });
    refuses(
        "another object",
        Manifest {
            object: "B5",
            ..good
        },
    );
    refuses(
        "no object",
        Manifest {
            object: "b2",
            ..good
        },
    );
    refuses("no _UID", Manifest { uid: "", ..good });
    refuses("text", Manifest { uid: "a b", ..good });
    refuses("no digest", Manifest { raw: "00", ..good });
    refuses("no refs", Manifest { refs: &[], ..good });
    refuses(
        "no channel",
        Manifest {
            channels: &[],
            ..good
        },
    );
    let wdg = Wdg::Method {
        raw: good.raw,
        buffers: &[],
    };
    refuses("no buffers", Manifest { wdg, ..good });
    let wdg = Wdg::Method {
        raw: good.raw,
        buffers: &["WDG0", "WDG0"],
    };
    refuses("a buffer twice", Manifest { wdg, ..good });
    let test = Some(UnusableFanTest {
        object: "B4",
        raw: good.raw,
        data: "FTTD",
        data_raw: good.raw,
    });
    let unusable_fan_test = test;
    refuses(
        "Fan Test Data of the fan methods",
        Manifest {
            unusable_fan_test,
            ..good
        },
    );
    let tested = Manifest {
        unusable_fan_test,
        ..other
    };
    assert_eq!(check_manifests(&[tested], KNOWN), Ok(()));
    let with_channels = |channels: Vec<Channel>| Manifest {
        channels: Vec::leak(channels),
        ..good
    };
    refuses("a channel twice", with_channels(vec![channel, channel]));
    let bad = [
        // Calls the module does not make, also when they have a getter row.
        Channel {
            key: Key::Fan(1, None),
            ..channel
        },
        Channel {
            key: Key::Gz(8),
            ..channel
        },
        Channel {
            key: Key::Other(OTHER_GET, 0x0403_0004),
            ..channel
        },
        Channel {
            index: 3,
            ..channel
        },
        Channel {
            label: "CPU",
            ..channel
        },
        Channel { mul: 2, ..channel },
        // A fan read as a temperature.
        Channel {
            kind: SensorKind::Temp,
            label: "EC CPU",
            ..channel
        },
    ];
    for channel in bad {
        refuses(&format!("{channel:?}"), with_channels(vec![channel]));
    }
    let with_ref = |wanted: RawRef| Manifest {
        refs: Vec::leak(vec![wanted]),
        ..good
    };
    for name in ["", "fans", "\\_SB.FANS"] {
        refuses(name, with_ref(RawRef { name, ..wanted }));
    }
    let path = "\\A___.B___.C___.D___.E___.F___.G___.H___.I___";
    refuses("nine NameSegs", with_ref(RawRef { path, ..wanted }));
    refuses("no digest", with_ref(RawRef { raw: "", ..wanted }));
}

/// The module's text holds no more than names, digests and calls of its list.
#[test]
fn the_header_calls_only_by_the_constructors() {
    let text = c_header(KERNEL);
    assert!(!text.contains("LCS_REFUSED") && !text.contains("://"));
    for getter in GETTERS {
        assert!(text.contains(&c_call(&getter)), "{getter}");
    }
    assert!(c_call(&Key::Gz(45)).starts_with("LCS_GZ("));
    assert!(c_call(&Key::Fan(2, None)).starts_with("LCS_REFUSED("));
}

/// A tested machine type gets no kernel part, and nothing else of the answer differs with it.
#[test]
fn the_kernel_part_changes_nothing_else() {
    for shape in [Shape::G0, Shape::G1, Shape::G2] {
        let firmware = SyntheticFirmware::new(shape);
        let tested = run(with_firmware("82rg", &firmware).sysfs());
        assert_eq!(tested.kernel, None, "{shape:?}");
        let text = serde_json::to_string(&tested).unwrap();
        assert!(!text.contains("kernel"), "{text}");
        let untested = run(with_firmware(UNTESTED, &firmware).sysfs());
        let kernel = untested.kernel.clone().expect("the kernel part");
        assert_eq!(kernel.index, KernelIndex::Whole);
        let ids: Vec<&str> = kernel.codes.iter().map(|c| c.id.as_str()).collect();
        let want: Vec<&str> = KERNEL.iter().map(|m| m.id).collect();
        assert_eq!(ids, want);
        assert!(kernel.codes.iter().all(|c| c.code != C::Ok));
        assert!(kernel.handlers.is_empty(), "nothing made up is recognised");
        let without = FirmwareTest {
            kernel: None,
            ..untested
        };
        assert_eq!(without, tested, "{shape:?}");
    }
    assert_eq!(crate::fwtest::failed().kernel, None);
}

/// From the facts of a firmware to a manifest, and back to `OK` on the same firmware.
#[test]
fn a_manifest_of_a_reviewed_handler_gives_ok() {
    for (shape, interface) in [
        (Shape::G0, SensorInterface::Gz),
        (Shape::G1, SensorInterface::Fan),
    ] {
        let laptop = with_firmware(UNTESTED, &SyntheticFirmware::new(shape));
        let known = rows(&laptop);
        let first = analysed(&laptop, &known, &[]);
        let review = review_of(&first, interface);
        assert_eq!(review.machine_specific, None);
        let manifest = manifest_of(review);
        assert_eq!(check_manifests(&[manifest], &known), Ok(()));
        let kinds: BTreeSet<String> = manifest
            .refs
            .iter()
            .map(|r| format!("{:?}", r.kind))
            .collect();
        if shape == Shape::G1 {
            assert_eq!(
                kinds,
                ["Field", "Mutex", "Region"].map(str::to_owned).into()
            );
        }
        let found = analysed(&laptop, &known, &[manifest]);
        assert_eq!(code(&found), C::Ok, "{shape:?}");
        // Another machine with the same code: other addresses, ids and values.
        let other = SyntheticFirmware {
            gnvs: 0x7FF0_0000,
            oem_id: *b"OTHER ",
            name_value: 0xDEAD,
            padding: 5,
            ..SyntheticFirmware::new(shape)
        };
        let found = analysed(&with_firmware(UNTESTED, &other), &known, &[manifest]);
        assert_eq!(code(&found), C::Ok, "{shape:?}");

        let facts = found.result.kernel.expect("the kernel part");
        let [handler] = &facts.handlers[..] else {
            panic!("{:?}", facts.handlers);
        };
        assert_eq!(handler.interface, interface.interface().name);
        assert_eq!(handler.device, "\\_SB_.WMI1");
        assert_eq!(handler.raw.as_deref(), Some(manifest.raw));
        assert_eq!(handler.keys.len(), manifest.channels.len());
        assert_eq!(handler.wdg.kind, WdgKind::Static);
        assert_eq!(handler.fan_test_data, None);
        assert!(!handler.machine_specific && handler.bytes > 100);
    }
}

/// The kernel's own WMI device is compared too, where there is one to look at.
#[test]
fn a_device_that_is_not_the_reviewed_one_is_not_live() {
    let laptop = with_firmware(UNTESTED, &SyntheticFirmware::new(Shape::G1));
    let known = rows(&laptop);
    let manifest = manifest_of(review_of(
        &analysed(&laptop, &known, &[]),
        SensorInterface::Fan,
    ));
    let sources = sources::read(laptop.sysfs());
    let live = LiveMap::read(laptop.sysfs());
    let with = |live: &LiveMap| {
        code(&analyse_for(
            &sources,
            live,
            &known,
            Some(&[manifest]),
            Limits::DEFAULT,
        ))
    };
    assert_eq!(with(&live), C::Ok);
    let changed = |change: &dyn Fn(&mut wmi_map::LiveEntry)| {
        let mut live = live.clone();
        change(live.entries.get_mut(ids::WMI_FAN).expect("the fan device"));
        with(&live)
    };
    assert_eq!(changed(&|e| e.object = Some("F2".into())), C::NotLive);
    assert_eq!(changed(&|e| e.object = None), C::NotLive);
    assert_eq!(changed(&|e| e.uid = Some("WMI2".into())), C::NotLive);
    assert_eq!(changed(&|e| e.uid = None), C::NotLive);
    assert_eq!(changed(&|e| e.duplicated = true), C::NotLive);
    assert_eq!(
        changed(&|e| e.device = raw::parse_path("\\_SB_.WMI2")),
        C::NotLive
    );
    let mut gone = live.clone();
    gone.entries.remove(ids::WMI_FAN);
    assert_eq!(with(&gone), C::NotLive);
    // No WMI bus at all on this machine; but the tables of another one have none to compare.
    let none = LiveMap {
        machine: true,
        ..LiveMap::default()
    };
    assert_eq!(with(&none), C::NotLive);
    assert_eq!(with(&LiveMap::default()), C::Ok);

    // What the tables say comes first.
    let other = Manifest {
        raw: "00000000000000000000000000000000",
        ..manifest
    };
    let found = analyse_for(&sources, &none, &known, Some(&[other]), Limits::DEFAULT);
    assert_eq!(code(&found), C::Digest);
}

#[test]
fn the_fans_of_other_need_absent_fan_test_data() {
    let laptop = with_firmware(UNTESTED, &SyntheticFirmware::new(Shape::G2));
    let known = rows(&laptop);
    let first = analysed(&laptop, &known, &[]);
    let review = review_of(&first, SensorInterface::Other);
    // The made-up block returns a field of the EC.
    let test = review.fan_test.as_ref().expect("the Fan Test Data");
    assert_eq!(test.form, FanTestData::Unclear);
    assert_eq!(test.handler.as_ref().map(|h| h.0.as_str()), Some("T0"));
    assert_eq!(test.data, None);
    let found = analysed(&laptop, &known, &[manifest_of(review)]);
    assert_eq!(code(&found), C::FansMainline);
    let facts = found.result.kernel.unwrap();
    assert_eq!(facts.handlers[0].fan_test_data, Some(FanTestData::Unclear));
    assert_eq!(
        facts.handlers[0].keys,
        ["OTHER.17.04030001", "OTHER.17.04030002"]
    );
}

#[test]
fn tables_that_cannot_be_read_give_no_ok() {
    let laptop = with_firmware(UNTESTED, &SyntheticFirmware::new(Shape::G1));
    let known = rows(&laptop);
    let manifest = manifest_of(review_of(
        &analysed(&laptop, &known, &[]),
        SensorInterface::Fan,
    ));
    laptop.put_bytes(&format!("{}/PSDT", paths::ACPI_TABLES), b"PSDT");
    let found = analysed(&laptop, &known, &[manifest]);
    let facts = found.result.kernel.as_ref().unwrap();
    assert_eq!(facts.index, KernelIndex::Incomplete);
    assert_eq!(code(&found), C::Incomplete);
    // The limits of the full analysis are not the module's.
    let laptop = with_firmware(UNTESTED, &SyntheticFirmware::new(Shape::G1));
    let sources = sources::read(laptop.sysfs());
    let live = LiveMap::read(laptop.sysfs());
    let limits = Limits {
        fuel: 10,
        ..Limits::DEFAULT
    };
    let found = analyse_for(&sources, &live, &known, Some(&[manifest]), limits);
    assert_eq!(found.result.keys[0].verdict, Verdict::Unreadable);
    assert_eq!(code(&found), C::Ok);
    assert!(found.result.kernel.unwrap().handlers.is_empty());
}

// Facts of single methods.

fn load(body: &[Aml]) -> (Namespace, Vec<Table>) {
    let tables = vec![Table::parse(asm::table("DSDT", 2, "KERNEL", body)).unwrap()];
    let ns = Namespace::load(tables.clone(), Limits::DEFAULT).unwrap();
    (ns, tables)
}

fn object(ns: &Namespace, path: &str) -> ObjId {
    match ns.find(path) {
        Resolved::Object(id) => id,
        other => panic!("{path}: {other:?}"),
    }
}

#[test]
fn only_a_plain_wdg_method_is_accepted() {
    let device = raw::parse_path("\\_SB_.WMID").unwrap();
    let buffers = |body: &[Aml]| {
        let (ns, _) = load(&[
            asm::method("\\CALL", 0, false, 0, &[]),
            asm::name("\\_SB.UPUP", asm::buffer(&[])),
            asm::device(
                "\\_SB.WMID",
                &[
                    asm::name("MAP0", asm::buffer(&[])),
                    asm::name("MAP1", asm::buffer(&[])),
                    asm::name("SOME", asm::zero()),
                    asm::event("EVNT"),
                    asm::method("_WDG", 0, true, 0, body),
                ],
            ),
        ]);
        wdg_buffers(&ns, object(&ns, "\\_SB.WMID._WDG"), &device)
    };
    let give = |name: &str| asm::ret(asm::path(name));
    let names = |found: Result<Vec<Seg>, String>| -> Vec<String> {
        found.unwrap().iter().map(Seg::to_string).collect()
    };
    let choose = asm::if_(asm::equal(asm::path("SOME"), asm::one()), &[give("MAP1")]);
    assert_eq!(
        names(buffers(&[choose.clone(), give("MAP0")])),
        ["MAP0", "MAP1"]
    );
    // A Switch as iasl writes it.
    let (temp, switch) = asm::switch(
        "_T_0",
        asm::to_integer(asm::path("SOME")),
        &[(asm::Case::Value(asm::one()), vec![give("MAP0")])],
        Some(&[give("MAP0")]),
    );
    assert_eq!(names(buffers(&[temp, switch])), ["MAP0"]);

    let refused = [
        ("nothing", vec![]),
        ("a buffer", vec![asm::ret(asm::buffer(&[]))]),
        (
            "a local",
            vec![
                asm::store(asm::zero(), asm::local(0)),
                asm::ret(asm::local(0)),
            ],
        ),
        ("a path", vec![give("\\_SB.WMID.MAP0")]),
        ("an object further up", vec![give("UPUP")]),
        ("an event", vec![give("EVNT")]),
        ("a call", vec![asm::call("\\CALL", &[]), give("MAP0")]),
        (
            "a store",
            vec![asm::store(asm::one(), asm::path("SOME")), give("MAP0")],
        ),
        (
            "a loop",
            vec![asm::while_(asm::path("SOME"), &[]), give("MAP0")],
        ),
        (
            "an object",
            vec![asm::name("MINE", asm::one()), give("MAP0")],
        ),
        (
            "a wait",
            vec![asm::op(op::SLEEP, &[asm::one()]), give("MAP0")],
        ),
        (
            "a count",
            vec![asm::op(op::INCREMENT, &[asm::path("SOME")]), give("MAP0")],
        ),
        ("unknown bytes", vec![give("MAP0"), vec![0x30]]),
    ];
    for (what, body) in refused {
        assert!(buffers(&body).is_err(), "{what}");
    }
}

/// Each way a method can hold an address of one machine.
#[test]
fn code_with_an_address_of_the_machine_is_refused() {
    let reason = |body: &[Aml]| {
        let (ns, _) = load(&[
            asm::region("GNVS", 0, asm::dword(0x9A00_1018), asm::word(0x400)),
            asm::region("ECRM", 0, asm::dword(0xFE0B_0400), asm::byte(0xFF)),
            asm::region("IORG", 1, asm::word(0xFF00), asm::byte(0xFF)),
            asm::name("NVSA", asm::dword(0x7FF0_0000)),
            asm::region("NVSR", 0, asm::path("NVSA"), asm::word(0x100)),
            asm::name("HOLD", asm::dword(0x4567_89AB)),
            asm::name("SMLL", asm::dword(0x0089_ABCD)),
            asm::method("METH", 1, false, 0, body),
        ]);
        Machine::read(&ns).reason(&ns, object(&ns, "\\METH"))
    };
    let value = |value: u32| reason(&[asm::ret(asm::dword(value))]);
    let refused = [
        ("the region", value(0x9A00_1018)),
        ("in the region", value(0x9A00_1200)),
        ("before it", value(0x9A00_1018 - 0x1_0000)),
        ("after it", value(0x9A00_1418 + 0x1_0000)),
        ("a region by its Name", value(0x7FF0_0080)),
        ("the integer of a Name", value(0x4567_89AB)),
        (
            "its own region",
            reason(&[asm::region("OWNR", 0, asm::dword(0x1234_0000), asm::one())]),
        ),
        (
            "its own region by a local",
            reason(&[asm::region("OWNR", 0, asm::local(0), asm::one())]),
        ),
        (
            "a table region",
            reason(&[asm::data_region("DATR", asm::one(), asm::one(), asm::one())]),
        ),
        (
            "a table",
            reason(&[asm::op(op::LOAD, &[asm::path("GNVS"), asm::local(0)])]),
        ),
        ("unknown bytes", reason(&[vec![0x30]])),
    ];
    for (what, found) in refused {
        assert!(found.is_some(), "{what}");
    }
    let fine = [
        ("a feature id", value(0x0403_0001)),
        ("far from the region", value(0x9A00_1018 - 0x1_0001)),
        ("an I/O port", value(0x1_FF00)),
        ("a small integer of a Name", value(0x0089_ABCD)),
        ("every bit", reason(&[asm::ret(asm::ones())])),
        (
            "a region of the window",
            reason(&[asm::region("OWNR", 0, asm::dword(0xFE0B_0000), asm::one())]),
        ),
        (
            "a region of the EC",
            reason(&[asm::region("OWNR", 3, asm::local(0), asm::one())]),
        ),
    ];
    for (what, found) in fine {
        assert_eq!(found, None, "{what}");
    }
}

/// A handler whose bytes may differ between two laptops is named without its digests.
#[test]
fn a_machine_specific_handler_has_no_digest() {
    let with_constant = |gnvs: u64| {
        let firmware = SyntheticFirmware {
            gnvs,
            ..SyntheticFirmware::new(Shape::G2)
        };
        let laptop = with_firmware(UNTESTED, &firmware);
        let known = rows(&laptop);
        analysed(&laptop, &known, &[])
            .result
            .kernel
            .unwrap()
            .handlers
    };
    // The handler compares with the feature id 0x05050000: an address where the region is there.
    let [plain] = &with_constant(0x9A00_1018)[..] else {
        panic!("one handler");
    };
    assert!(plain.raw.is_some() && !plain.machine_specific);
    let [specific] = &with_constant(0x0505_0010)[..] else {
        panic!("one handler");
    };
    assert!(specific.machine_specific);
    assert_eq!((&specific.raw, &specific.wdg.raw), (&None, &None));
    assert_eq!(specific.keys, plain.keys);
    assert_eq!(specific.handler, plain.handler);
}

/// Each object the code uses is listed once for each name it has there, with its region; one that
/// only a skipped arm uses is not.
#[test]
fn the_refs_are_the_objects_of_the_code_that_runs() {
    let refs = |arm: &[Aml], extra: &[Aml]| {
        let dsdt = [
            &[
                asm::region("REGN", 3, asm::zero(), asm::byte(0xFF)),
                asm::field(
                    "REGN",
                    0x01,
                    &[
                        Fld::Named("FLDA", 8),
                        Fld::Named("FLDB", 8),
                        Fld::Named("IDXR", 8),
                    ],
                ),
                asm::index_field("FLDA", "FLDB", 0x01, &[Fld::Named("IXFD", 8)]),
                asm::name("SKIP", asm::one()),
                asm::mutex("MUTX", 0),
                asm::device("DEVI", &[]),
                asm::method("HELP", 0, false, 0, &[asm::ret(asm::path("FLDB"))]),
                asm::method(
                    "WMAA",
                    3,
                    false,
                    0,
                    &[
                        asm::if_(asm::equal(asm::arg(1), asm::byte(8)), arm),
                        asm::ret(asm::path("SKIP")),
                    ],
                ),
            ][..],
            extra,
        ]
        .concat();
        let (ns, tables) = load(&dsdt);
        let index = Index::read(&tables).unwrap();
        let handler = object(&ns, "\\WMAA");
        let args = [8u8, 0, 0, 0].to_vec();
        let args = [
            crate::aml::specialise::Value::Int(0),
            crate::aml::specialise::Value::Int(8),
            crate::aml::specialise::Value::Buf(args),
        ];
        let residual = crate::aml::specialise::specialise(&ns, handler, &args);
        let found = getter(&ns, Some(&index), Key::Gz(8), "", &residual);
        let names: Vec<String> = found
            .refs
            .iter()
            .map(|r| format!("{:?} {} {}", r.kind, path_text(&r.scope), r.name))
            .collect();
        (names, found.refused)
    };
    let (names, refused) = refs(
        &[
            asm::store(asm::path("FLDA"), asm::local(0)),
            asm::store(asm::path("\\FLDA"), asm::local(1)),
            asm::ret(asm::call("HELP", &[])),
        ],
        &[],
    );
    assert_eq!(refused, Vec::<String>::new());
    let want = [
        "Field \\WMAA FLDA",
        "Region \\ REGN",
        "Field \\WMAA \\FLDA",
        "Method \\WMAA HELP",
        "Field \\HELP FLDB",
    ];
    for wanted in want {
        assert!(names.iter().any(|n| n == wanted), "{wanted}: {names:?}");
    }
    assert_eq!(names.len(), want.len(), "{names:?}");

    for (what, arm) in [
        ("an index field", asm::ret(asm::path("IXFD"))),
        (
            "a device",
            asm::ret(asm::op(op::OBJECT_TYPE, &[asm::path("DEVI")])),
        ),
        ("a predefined name", asm::ret(asm::path("\\_REV"))),
        (
            "a region of its own",
            asm::cat(&[
                asm::region("OWNR", 3, asm::zero(), asm::one()),
                asm::field("OWNR", 0x01, &[Fld::Named("OWNF", 8)]),
                asm::ret(asm::path("OWNF")),
            ]),
        ),
    ] {
        let (_, refused) = refs(&[arm], &[]);
        assert!(!refused.is_empty(), "{what}");
    }
    // Where the module does not read the tables, nothing can be listed.
    let (ns, _) = load(&[asm::method("WMAA", 3, false, 0, &[asm::ret(asm::one())])]);
    let residual = crate::aml::specialise::specialise(&ns, object(&ns, "\\WMAA"), &[]);
    let found = getter(&ns, None, Key::Gz(8), "", &residual);
    assert!(!found.refused.is_empty());
}

#[test]
fn the_fan_test_data_is_told_by_its_code() {
    let form = |handler: &[Aml], data: Aml, declared: bool| {
        let mut records = wmi_map::guid_bytes(ids::WMI_OTHER).unwrap().to_vec();
        records.extend(b"AE\x01\x02");
        if declared {
            records.extend(wmi_map::guid_bytes(ids::WMI_FAN_TEST_DATA).unwrap());
            records.extend(b"B4\x01\x00");
        }
        let (_, tables) = load(&[asm::device(
            "\\_SB.WMID",
            &[
                asm::name("_HID", asm::dword(asm::eisa_id("PNP0C14"))),
                asm::name("_UID", asm::byte(7)),
                asm::name("_WDG", asm::buffer(&records)),
                asm::method("WMAE", 3, false, 0, &[]),
                asm::method("WQB4", 1, false, 0, handler),
                data,
            ],
        )]);
        let sources = Sources {
            tables,
            names: vec!["DSDT".to_owned()],
            ..Sources::default()
        };
        let live = LiveMap::default();
        let found = analyse_for(&sources, &live, &[], Some(&[]), Limits::DEFAULT);
        let review = review_of(&found, SensorInterface::Other).clone();
        assert_eq!(review.uid.as_deref(), Some("7"));
        review.fan_test.unwrap()
    };
    let give = [asm::ret(asm::path("DATA"))];
    let package = || asm::name("DATA", asm::package(&[asm::one()]));
    let buffer = || asm::name("DATA", asm::buffer(&[1]));
    let found = form(&give, package(), true);
    assert_eq!(found.form, FanTestData::Package);
    assert_eq!(found.data.map(|d| d.0.to_string()).as_deref(), Some("DATA"));
    assert_eq!(form(&give, buffer(), true).form, FanTestData::Buffer);
    assert_eq!(form(&give, package(), false).form, FanTestData::Absent);
    let plain = [asm::ret(asm::buffer(&[1]))];
    assert_eq!(form(&plain, package(), true).form, FanTestData::Buffer);
    let both = [asm::if_(asm::arg(0), &plain), give[0].clone()];
    let found = form(&both, package(), true);
    assert_eq!((found.form, found.data), (FanTestData::Unclear, None));
    let local = [asm::ret(asm::local(0))];
    assert_eq!(form(&local, package(), true).form, FanTestData::Unclear);
    assert_eq!(form(&[], package(), true).form, FanTestData::Unclear);
}

/// An answer of an older service has no kernel part, and one of a newer service still reads.
#[test]
fn the_kernel_part_reads_back_leniently() {
    let old: FirmwareTest = serde_json::from_str(r#"{"engine": 1}"#).unwrap();
    assert_eq!(old.kernel, None);
    let odd: FirmwareTest = serde_json::from_str(r#"{"kernel": 7}"#).unwrap();
    assert_eq!(odd.kernel, None);
    let newer: FirmwareTest = serde_json::from_str(
        r#"{"kernel": {
            "index": "half", "brand_new": 1,
            "codes": [{"id": "g2-fan-d", "code": "MOON_PHASE"}, 3, {"id": "g2-fan-k", "code": "OK"}],
            "handlers": [{"interface": "OTHER", "bytes": -4, "keys": ["GZ.8", 9], "raw": 5,
                          "wdg": {"kind": "wheel"}, "fan_test_data": "soup"}, "x"]
        }}"#,
    )
    .unwrap();
    let kernel = newer.kernel.unwrap();
    assert_eq!(kernel.index, KernelIndex::Unknown);
    let codes: Vec<KernelCode> = kernel.codes.iter().map(|c| c.code).collect();
    assert_eq!(codes, [C::Unknown, C::Ok]);
    let [handler] = &kernel.handlers[..] else {
        panic!("{:?}", kernel.handlers);
    };
    assert_eq!((handler.bytes, &handler.raw), (0, &None));
    assert_eq!(handler.keys, ["GZ.8"]);
    assert_eq!(handler.wdg.kind, WdgKind::Unknown);
    assert_eq!(handler.fan_test_data, Some(FanTestData::Unclear));

    // Every code is written as the module's status writes it.
    for code in KernelCode::ALL {
        let wire = serde_json::to_value(code).unwrap();
        assert_eq!(wire.as_str(), Some(code.as_str()));
        assert_eq!(serde_json::from_value::<KernelCode>(wire).unwrap(), code);
    }
    assert!(KernelCode::ALL.is_sorted());
    assert_eq!(serde_json::to_value(C::Unknown).unwrap(), "UNKNOWN");
}
