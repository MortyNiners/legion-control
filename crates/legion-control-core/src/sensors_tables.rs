//! The synthetic tables that hold the sensors module (`kernel/sensors`) and [`crate::aml::raw`]
//! together, and the tests of the latter. Every byte comes from our own assembler.
//!
//! The tests write three things, checked against the repository at every run:
//! * `kernel/sensors/tests/aml/<case>.aml`: the tables of one case, one after the other, each as
//!   long as its header says;
//! * `kernel/sensors/tests/expected.txt`: what must be found in each of them, for the manifests
//!   of the tests ([`manifests`]);
//! * `kernel/sensors/tests/known_test.h`: those manifests in C.
//!
//! With `LEGION_CONTROL_BLESS_SENSORS=1` they are written again; read the difference before
//! keeping it. The variable is not the D-Bus answers' `LEGION_CONTROL_BLESS`, so writing these
//! files never writes those.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use crate::aml::asm::{self, Aml, Fld};
use crate::aml::namespace::{NameString, Path, path_text};
use crate::aml::parse::op;
use crate::aml::raw::{self, Definition, Fault, Index, RawKind};
use crate::aml::{Limits, Namespace, ObjKind, Table};
use crate::fwtest::kernel;
use crate::fwtest::known::{
    self, Channel, Key, Manifest, RawRef, RefKind, SensorInterface, SensorKind, UnusableFanTest,
    Wdg,
};
use crate::fwtest::wmi_map::guid_bytes;
use crate::ids;
use crate::model::KernelCode;

const BLESS: &str = "LEGION_CONTROL_BLESS_SENSORS";
const DEVICE: &str = "\\_SB_.WMID";
const EC: &str = "\\_SB_.EC0_";

/// One `_WDG` record.
fn record(guid: &str, object: &str, instances: u8, flags: u8) -> Vec<u8> {
    let mut bytes = guid_bytes(guid).expect("a GUID").to_vec();
    bytes.extend(object.as_bytes());
    bytes.extend([instances, flags]);
    bytes
}

/// The records of the tests' firmware: an event, then the three interfaces.
fn records() -> Vec<Vec<u8>> {
    vec![
        record("4C435445-5645-4E54-8000-000000000001", "D0", 1, 0x08),
        record(ids::WMI_GAMEZONE, "G1", 1, 0x02),
        record(ids::WMI_FAN, "F1", 1, 0x02),
        record(ids::WMI_OTHER, "O1", 1, 0x02),
    ]
}

/// [`records`] with the one of `guid` changed.
fn changed(guid: &str, change: impl Fn(&mut Vec<u8>)) -> Vec<u8> {
    let mut all = records();
    let bytes = guid_bytes(guid).expect("a GUID");
    let found = all.iter_mut().find(|r| r[..16] == bytes);
    change(found.expect("a record of the GUID"));
    all.concat()
}

fn with_fan_test() -> Vec<u8> {
    let mut all = records();
    all.push(record(ids::WMI_FAN_TEST_DATA, "T0", 1, 0x00));
    all.concat()
}

/// `WQT0`, which returns `FTDT`.
fn fan_test_handler() -> Aml {
    asm::method("WQT0", 1, true, 0, &[asm::ret(asm::path("FTDT"))])
}

fn fan_test_package(last: u64) -> Aml {
    asm::name(
        "FTDT",
        asm::package(&[asm::int(1), asm::int(1800), asm::int(last)]),
    )
}

/// The tests' firmware, its parts ready to be changed.
struct Firmware {
    /// The first statements of the DSDT.
    first: Vec<Aml>,
    ec_region: Aml,
    ec_field: Aml,
    ram_region: Aml,
    ram_field: Aml,
    dynamic_region: Aml,
    dynamic_field: Aml,
    mutex: Aml,
    value: Aml,
    /// `_WDG`, and the buffers of a method one.
    wdg: Vec<Aml>,
    fan: Vec<Aml>,
    gamezone: Vec<Aml>,
    other: Vec<Aml>,
    /// The rest of the WMI device.
    device: Vec<Aml>,
    /// The last statements of the DSDT.
    last: Vec<Aml>,
    /// The method `READ`, which the first SSDT declares.
    read: Aml,
    /// The last statements of that SSDT.
    ssdt: Vec<Aml>,
    /// Whole tables after it.
    tables: Vec<Vec<u8>>,
    dsdt: bool,
}

/// `If (Arg1 == method) { body }`.
fn on_method(method: u8, body: &[Aml]) -> Aml {
    asm::if_(asm::equal(asm::arg(1), asm::byte(method)), body)
}

/// `If (ToInteger (Arg2) == value) { Return (field * 100) }`.
fn on_input(value: u32, field: &str) -> Aml {
    asm::if_(
        asm::equal(asm::to_integer(asm::arg(2)), asm::dword(value)),
        &[asm::ret(asm::op(
            op::MULTIPLY,
            &[asm::path(field), asm::byte(100), asm::null()],
        ))],
    )
}

fn other_handler(extra: &[Aml]) -> Aml {
    let mut body = vec![on_method(
        17,
        &[
            on_input(0x0403_0001, "^^EC0.SPD1"),
            on_input(0x0403_0002, "^^EC0.SPD2"),
        ],
    )];
    body.extend_from_slice(extra);
    body.push(asm::ret(asm::path("LOCN")));
    asm::method("WMO1", 3, false, 0, &body)
}

fn ec_field(skip: u32) -> Aml {
    asm::field(
        "ERAX",
        0x11,
        &[
            Fld::Offset(skip),
            Fld::Named("SPD1", 8),
            Fld::Named("SPD2", 8),
            Fld::Access(0x02, 0x07),
            Fld::Named("TMP1", 8),
            Fld::ExtendedAccess(0x01, 0x05, 0x04),
            Fld::Named("TMP2", 8),
        ],
    )
}

fn wdg_method(extra: &[Aml]) -> Aml {
    let mut body = vec![asm::if_(
        asm::equal(asm::path("\\_SB.EC0.TMP1"), asm::byte(3)),
        &[asm::ret(asm::path("MAP0"))],
    )];
    body.extend_from_slice(extra);
    body.push(asm::ret(asm::path("MAP1")));
    asm::method("_WDG", 0, false, 0, &body)
}

/// A `_WDG` method with these two buffers.
fn method_wdg(first: &[u8], second: &[u8]) -> Vec<Aml> {
    vec![
        asm::name("MAP0", asm::buffer(first)),
        asm::name("MAP1", asm::buffer(second)),
        wdg_method(&[]),
    ]
}

/// The objects of [`edge_records`] and what they are referred to as: each one at an edge of a rule
/// of the records.
fn edges() -> Vec<(Aml, RefKind, &'static str)> {
    let region = |name: &'static str, space: u8, offset: Aml, length: Aml| {
        (
            asm::region(name, space, offset, length),
            RefKind::Region,
            name,
        )
    };
    let four = || asm::byte(4);
    let reserved = asm::field(
        "IOOK",
        // Bit 7 is reserved.
        0xD1,
        &[
            Fld::Named("FLAG", 8),
            // The bits above the access type are not in the record either.
            Fld::Access(0xC2, 0x07),
            Fld::Named("ACCS", 8),
            Fld::ExtendedAccess(0xF3, 0x85, 0x04),
            Fld::Named("EXTA", 8),
            Fld::Reserved(300),
            Fld::Named("FARB", 70),
        ],
    );
    vec![
        // Each side of both ends of the window where an address is the same on every machine.
        region("LOW0", 0, asm::dword(0xFDFF_FFFF), four()),
        region("LOW1", 0, asm::dword(0xFE00_0000), four()),
        region("HIG0", 0, asm::dword(0xFEFF_FFFF), four()),
        region("HIG1", 0, asm::dword(0xFF00_0000), four()),
        region("HIG2", 0, asm::qword(0x1_FE00_0000), four()),
        region("ZERO", 0, asm::zero(), asm::one()),
        region("ONE0", 3, asm::one(), asm::zero()),
        // Only SystemMemory is given per machine.
        region("IOOK", 1, asm::word(0x1000), asm::word(0x100)),
        region("ONEO", 0, asm::ones(), four()),
        region("ONEL", 3, asm::zero(), asm::ones()),
        (reserved, RefKind::Field, "FLAG"),
        (Vec::new(), RefKind::Field, "ACCS"),
        (Vec::new(), RefKind::Field, "EXTA"),
        (Vec::new(), RefKind::Field, "FARB"),
        // The four high bits are reserved.
        (asm::mutex("MUTX", 0xF5), RefKind::Mutex, "MUTX"),
    ]
}

/// A device with nothing but [`edges`].
fn edge_records() -> Aml {
    let objects: Vec<Aml> = edges().into_iter().map(|(aml, ..)| aml).collect();
    asm::device("\\_SB.EDGE", &objects)
}

impl Firmware {
    fn new() -> Self {
        Self {
            first: Vec::new(),
            ec_region: asm::region("ERAX", 0, asm::dword(0xFE0B_0400), asm::byte(0xFF)),
            ec_field: ec_field(0x20),
            ram_region: asm::region("RAMR", 0, asm::dword(0x9A00_1000), asm::word(0x100)),
            ram_field: asm::field("RAMR", 0x00, &[Fld::Offset(4), Fld::Named("RSPD", 16)]),
            dynamic_region: asm::region(
                "DYNR",
                3,
                asm::op(op::ADD, &[asm::path("BASE"), asm::byte(4), asm::null()]),
                asm::byte(0x10),
            ),
            dynamic_field: asm::field("DYNR", 0x51, &[Fld::Named("DTMP", 8)]),
            mutex: asm::mutex("ECMX", 3),
            value: asm::name("VALU", asm::package(&[asm::one(), asm::byte(48)])),
            wdg: vec![asm::name("_WDG", asm::buffer(&records().concat()))],
            fan: vec![asm::method(
                "WMF1",
                3,
                false,
                0,
                &[
                    on_method(7, &[on_input(0, "^^EC0.SPD1"), on_input(1, "^^EC0.SPD2")]),
                    on_method(8, &[on_input(3, "^^EC0.TMP1"), on_input(4, "^^EC0.TMP2")]),
                ],
            )],
            gamezone: vec![asm::method(
                "WMG1",
                3,
                true,
                2,
                &[
                    on_method(
                        8,
                        &[
                            asm::store(asm::acquire("\\_SB.EC0.ECMX", 1000), asm::local(0)),
                            asm::store(
                                asm::call("READ", &[asm::path("\\_SB.EC0.RSPD")]),
                                asm::local(0),
                            ),
                            asm::release("\\_SB.EC0.ECMX"),
                            asm::ret(asm::local(0)),
                        ],
                    ),
                    on_method(
                        9,
                        &[asm::ret(asm::op(
                            op::DEREF_OF,
                            &[asm::op(
                                op::INDEX,
                                &[asm::path("\\_SB.EC0.VALU"), asm::one(), asm::null()],
                            )],
                        ))],
                    ),
                    on_method(18, &[asm::ret(asm::path("\\_SB.EC0.DTMP"))]),
                ],
            )],
            other: vec![other_handler(&[])],
            device: vec![asm::name("LOCN", asm::zero())],
            last: Vec::new(),
            read: asm::method(
                "\\_SB.READ",
                1,
                false,
                0,
                &[asm::ret(asm::op(
                    op::MULTIPLY,
                    &[asm::arg(0), asm::byte(100), asm::null()],
                ))],
            ),
            ssdt: Vec::new(),
            tables: Vec::new(),
            dsdt: true,
        }
    }

    fn tables(&self) -> Vec<Vec<u8>> {
        let ec = [
            asm::name("BASE", asm::word(0x300)),
            self.ec_region.clone(),
            self.ec_field.clone(),
            self.ram_region.clone(),
            self.ram_field.clone(),
            self.dynamic_region.clone(),
            self.dynamic_field.clone(),
            self.mutex.clone(),
            self.value.clone(),
        ];
        let device = [
            &[
                asm::name("_HID", asm::dword(asm::eisa_id("PNP0C14"))),
                asm::name("_UID", asm::string("TEST")),
            ][..],
            &self.wdg,
            &self.fan,
            &self.gamezone,
            &self.other,
            &self.device,
        ]
        .concat();
        let sb = [asm::device("EC0", &ec), asm::device("WMID", &device)];
        let body = [
            &self.first[..],
            &[asm::external("\\_SB.READ", 8, 1), asm::scope("\\_SB", &sb)],
            &self.last,
        ]
        .concat();
        let mut tables = Vec::new();
        if self.dsdt {
            tables.push(asm::table("DSDT", 2, "SENSORS", &body));
        }
        let ssdt = [&[self.read.clone()][..], &self.ssdt].concat();
        tables.push(asm::table("SSDT", 2, "SENSORS", &ssdt));
        tables.extend(self.tables.iter().cloned());
        tables
    }
}

fn parsed(tables: &[Vec<u8>]) -> Vec<Table> {
    tables
        .iter()
        .map(|bytes| Table::parse(bytes.clone()).expect("a table"))
        .collect()
}

fn absolute(text: &str) -> Path {
    raw::parse_path(text).expect("an absolute path")
}

const FAN1: Key = Key::Other(17, 0x0403_0001);
const FAN2: Key = Key::Other(17, 0x0403_0002);

const fn channel(kind: SensorKind, index: u8, key: Key) -> Channel {
    let label = match (kind, index) {
        (SensorKind::Fan, 1) => "Fan 1",
        (SensorKind::Fan, _) => "Fan 2",
        (SensorKind::Temp, 1) => "EC CPU",
        (SensorKind::Temp, _) => "EC GPU",
    };
    Channel {
        kind,
        index,
        label,
        key,
        mul: 1,
        div: 1,
    }
}

/// The manifests of the tests, with the digests of the unchanged firmware.
fn manifests() -> Vec<Manifest> {
    let fixed = Firmware::new().tables();
    let method = Firmware {
        wdg: method_wdg(&records().concat(), &records().concat()),
        device: vec![
            asm::name("LOCN", asm::zero()),
            fan_test_handler(),
            fan_test_package(4600),
        ],
        ..Firmware::new()
    };
    let (fixed, method) = (parsed(&fixed), parsed(&method.tables()));
    let fixed = Index::read(&fixed).expect("an index");
    let method = Index::read(&method).expect("an index");
    let digest = |index: &Index, path: &str, kind: RefKind| -> &'static str {
        let found = index.digest(&absolute(path), kind);
        String::leak(found.unwrap_or_else(|| panic!("no digest of {path}")))
    };
    let refs = |handler: &'static str, wanted: &[(RefKind, &'static str, &'static str)]| {
        let wanted = wanted.iter().map(|(kind, name, path)| {
            let scope = match kind {
                RefKind::Region => EC,
                _ => handler,
            };
            RawRef {
                kind: *kind,
                scope,
                name,
                path,
                raw: digest(&fixed, path, *kind),
            }
        });
        &*Vec::leak(wanted.collect())
    };
    let ec_region = (RefKind::Region, "ERAX", "\\_SB_.EC0_.ERAX");
    let speeds = [
        (RefKind::Field, "^^EC0_.SPD1", "\\_SB_.EC0_.SPD1"),
        ec_region,
        (RefKind::Field, "^^EC0_.SPD2", "\\_SB_.EC0_.SPD2"),
    ];
    let other = Manifest {
        id: "g2-fans",
        interface: SensorInterface::Other,
        device: DEVICE,
        uid: "TEST",
        object: "O1",
        wdg: Wdg::Static,
        handler: "\\_SB_.WMID.WMO1",
        raw: digest(&fixed, "\\_SB_.WMID.WMO1", RefKind::Method),
        refs: refs(
            "\\_SB_.WMID.WMO1",
            &[&speeds[..], &[(RefKind::Name, "LOCN", "\\_SB_.WMID.LOCN")]].concat(),
        ),
        channels: const {
            &[
                channel(SensorKind::Fan, 1, FAN1),
                channel(SensorKind::Fan, 2, FAN2),
            ]
        },
        unusable_fan_test: None,
    };
    let unusable = UnusableFanTest {
        object: "T0",
        raw: digest(&method, "\\_SB_.WMID.WQT0", RefKind::Method),
        data: "FTDT",
        data_raw: digest(&method, "\\_SB_.WMID.FTDT", RefKind::Name),
    };
    let edged = Firmware {
        last: vec![edge_records()],
        ..Firmware::new()
    };
    let edged = parsed(&edged.tables());
    let edged = Index::read(&edged).expect("an index");
    let edge_refs = edges().into_iter().map(|(_, kind, name)| {
        let path: &'static str = String::leak(format!("\\_SB_.EDGE.{name}"));
        RawRef {
            kind,
            scope: "\\_SB_.EDGE",
            name,
            path,
            raw: digest(&edged, path, kind),
        }
    });
    let edge_refs = &*Vec::leak(edge_refs.collect());
    let returned = Wdg::Method {
        raw: digest(&method, "\\_SB_.WMID._WDG", RefKind::Method),
        buffers: &["MAP0", "MAP1"],
    };
    vec![
        Manifest {
            id: "g0-sensors",
            interface: SensorInterface::Gz,
            object: "G1",
            handler: "\\_SB_.WMID.WMG1",
            raw: digest(&fixed, "\\_SB_.WMID.WMG1", RefKind::Method),
            refs: refs(
                "\\_SB_.WMID.WMG1",
                &[
                    (RefKind::Mutex, "\\_SB_.EC0_.ECMX", "\\_SB_.EC0_.ECMX"),
                    (RefKind::Method, "READ", "\\_SB_.READ"),
                    (RefKind::Field, "\\_SB_.EC0_.RSPD", "\\_SB_.EC0_.RSPD"),
                    (RefKind::Region, "RAMR", "\\_SB_.EC0_.RAMR"),
                    (RefKind::Name, "\\_SB_.EC0_.VALU", "\\_SB_.EC0_.VALU"),
                    (RefKind::Field, "\\_SB_.EC0_.DTMP", "\\_SB_.EC0_.DTMP"),
                    (RefKind::Region, "DYNR", "\\_SB_.EC0_.DYNR"),
                ],
            ),
            channels: const {
                &[
                    channel(SensorKind::Fan, 1, Key::Gz(8)),
                    channel(SensorKind::Fan, 2, Key::Gz(9)),
                    channel(SensorKind::Temp, 1, Key::Gz(18)),
                ]
            },
            ..other
        },
        Manifest {
            id: "g1-sensors",
            interface: SensorInterface::Fan,
            object: "F1",
            handler: "\\_SB_.WMID.WMF1",
            raw: digest(&fixed, "\\_SB_.WMID.WMF1", RefKind::Method),
            refs: refs(
                "\\_SB_.WMID.WMF1",
                &[
                    &speeds[..],
                    &[
                        (RefKind::Field, "^^EC0_.TMP1", "\\_SB_.EC0_.TMP1"),
                        (RefKind::Field, "^^EC0_.TMP2", "\\_SB_.EC0_.TMP2"),
                    ],
                ]
                .concat(),
            ),
            channels: const {
                &[
                    channel(SensorKind::Fan, 1, Key::Fan(7, Some(0))),
                    channel(SensorKind::Fan, 2, Key::Fan(7, Some(1))),
                    channel(SensorKind::Temp, 1, Key::Fan(8, Some(3))),
                    channel(SensorKind::Temp, 2, Key::Fan(8, Some(4))),
                ]
            },
            ..other
        },
        other,
        // No shipped manifest gives the fans of "Other" with another reading: this one shows that
        // only the fans are left to the mainline driver.
        Manifest {
            id: "g2-mixed",
            channels: const {
                &[
                    channel(SensorKind::Fan, 1, FAN1),
                    channel(SensorKind::Temp, 1, FAN2),
                ]
            },
            ..other
        },
        Manifest {
            id: "g2-unusable",
            unusable_fan_test: Some(unusable),
            ..other
        },
        Manifest {
            id: "g2-method",
            wdg: returned,
            ..other
        },
        Manifest {
            id: "g2-method-unusable",
            wdg: returned,
            unusable_fan_test: Some(unusable),
            ..other
        },
        // Right only where every record of `edges` is.
        Manifest {
            id: "g2-edges",
            refs: edge_refs,
            ..other
        },
    ]
}

/// The ids of [`manifests`] with a static `_WDG`, and with a method.
const STATIC: &[&str] = &[
    "g0-sensors",
    "g1-sensors",
    "g2-fans",
    "g2-mixed",
    "g2-unusable",
];
const OTHERS: &[&str] = &["g2-fans", "g2-mixed", "g2-unusable"];
const METHOD: &[&str] = &["g2-method", "g2-method-unusable"];
const EDGES: &[&str] = &["g2-edges"];
const ALL: &[&str] = &[
    "g0-sensors",
    "g1-sensors",
    "g2-fans",
    "g2-mixed",
    "g2-unusable",
    "g2-method",
    "g2-method-unusable",
    "g2-edges",
];

/// Every opcode an expression may have, with its operands: a value is the call `GIVE (One)`, and
/// a place that takes no call has the name `GIVE` alone, so that an operand read as another kind
/// leaves the rest of the statement over.
fn expressions() -> Vec<Aml> {
    let value = || asm::call("GIVE", &[asm::one()]);
    let name = || asm::path("GIVE");
    let mut all: Vec<Aml> = Vec::new();
    // Two values and a target.
    for code in [
        op::ADD,
        op::CONCAT,
        op::SUBTRACT,
        op::MULTIPLY,
        op::SHIFT_LEFT,
        op::SHIFT_RIGHT,
        op::AND,
        op::NAND,
        op::OR,
        op::NOR,
        op::XOR,
        op::CONCAT_RES,
        op::MOD,
        op::INDEX,
        op::TO_STRING,
    ] {
        all.push(asm::op(code, &[value(), value(), asm::null()]));
        all.push(asm::op(code, &[value(), value(), name()]));
    }
    // A value and a target.
    for code in [
        op::NOT,
        op::FIND_SET_LEFT_BIT,
        op::FIND_SET_RIGHT_BIT,
        op::TO_BUFFER,
        op::TO_DECIMAL_STRING,
        op::TO_HEX_STRING,
        op::TO_INTEGER,
        op::FROM_BCD,
        op::TO_BCD,
    ] {
        all.push(asm::op(code, &[value(), asm::null()]));
        all.push(asm::op(code, &[value(), name()]));
    }
    for code in [op::LAND, op::LOR, op::LEQUAL, op::LGREATER, op::LLESS] {
        all.push(asm::op(code, &[value(), value()]));
    }
    for code in [op::LNOT, op::DEREF_OF, op::STALL, op::SLEEP] {
        all.push(asm::op(code, &[value()]));
    }
    for code in [
        op::REF_OF,
        op::INCREMENT,
        op::DECREMENT,
        op::SIZE_OF,
        op::OBJECT_TYPE,
        op::SIGNAL,
        op::RESET,
        op::RELEASE,
    ] {
        all.push(asm::op(code, &[name()]));
    }
    for code in [op::NOOP, op::REVISION, op::TIMER] {
        all.push(asm::op(code, &[]));
    }
    all.extend([
        asm::op(op::STORE, &[value(), name()]),
        asm::op(op::COPY_OBJECT, &[value(), name()]),
        asm::op(op::DIVIDE, &[value(), value(), asm::null(), name()]),
        asm::op(op::DIVIDE, &[value(), value(), name(), asm::null()]),
        asm::op(op::MID, &[value(), value(), value(), asm::null()]),
        asm::op(op::MID, &[value(), value(), value(), name()]),
        asm::op(op::COND_REF_OF, &[name(), asm::null()]),
        asm::op(op::COND_REF_OF, &[name(), name()]),
        asm::op(op::NOTIFY, &[name(), value()]),
        asm::op(op::WAIT, &[name(), value()]),
        // The timeout is two bytes, which here look like the start of a name.
        asm::op(op::ACQUIRE, &[name(), b"AB".to_vec()]),
        asm::op(
            op::MATCH,
            &[
                value(),
                b"A".to_vec(),
                value(),
                b"B".to_vec(),
                value(),
                value(),
            ],
        ),
    ]);
    all
}

/// Every form a SuperName, a Target and a SimpleName may have besides a name.
fn places() -> Vec<Aml> {
    let index = || asm::op(op::INDEX, &[asm::path("LIST"), asm::zero(), asm::null()]);
    let mut all = vec![
        asm::op(op::COPY_OBJECT, &[asm::one(), asm::local(7)]),
        asm::op(op::COPY_OBJECT, &[asm::one(), asm::arg(6)]),
    ];
    for place in [
        asm::local(0),
        asm::local(7),
        asm::arg(0),
        asm::arg(6),
        asm::debug(),
        index(),
        asm::op(op::DEREF_OF, &[index()]),
        asm::op(op::REF_OF, &[asm::path("LIST")]),
    ] {
        all.push(asm::store(asm::one(), place.clone()));
        all.push(asm::op(op::NOT, &[asm::one(), place]));
    }
    all
}

/// `count` containers in each other, the eight kinds in turn, the innermost one empty.
fn mixed_containers(count: u32) -> Aml {
    (0..count).rev().fold(Vec::new(), |inner, level| {
        let body = &[inner][..];
        match level % 8 {
            0 => asm::scope("\\_SB", body),
            1 => asm::if_(asm::one(), body),
            2 => asm::device("DEV_", body),
            3 => asm::if_else(asm::one(), &[], body),
            4 => asm::while_(asm::zero(), body),
            5 => asm::processor("PRO_", 1, 0, 0, body),
            6 => asm::power_resource("POW_", 0, 0, body),
            _ => asm::thermal_zone("THE_", body),
        }
    })
}

/// A term whose deepest operand is `depth` below it.
fn deep(depth: usize) -> Aml {
    (0..depth).fold(asm::one(), |term, _| asm::op(op::LNOT, &[term]))
}

/// The places where an expression may stand, each with one whose deepest operand is at `depth`.
/// They need the method `GIVE`, the buffer `LIST`, and the region and the field `DEEP` and `BANK`.
fn at_depth(depth: usize) -> Vec<(&'static str, Aml)> {
    let inner = || deep(depth - 1);
    let one = asm::one;
    vec![
        (
            "call",
            (0..depth).fold(one(), |term, _| asm::call("GIVE", &[term])),
        ),
        (
            "super-name",
            asm::store(
                one(),
                (0..depth - 1).fold(asm::path("LIST"), |term, _| asm::op(op::DEREF_OF, &[term])),
            ),
        ),
        ("if", asm::if_(inner(), &[])),
        ("while", asm::while_(inner(), &[])),
        ("region-offset", asm::region("DEE1", 1, inner(), one())),
        ("region-length", asm::region("DEE2", 1, one(), inner())),
        (
            "bank-value",
            asm::bank_field("DEEP", "BANK", inner(), 0, &[Fld::Named("DEE3", 8)]),
        ),
        (
            "buffer-field",
            asm::create(op::CREATE_BYTE_FIELD, asm::path("LIST"), inner(), "DEE4"),
        ),
        (
            "data-region",
            asm::data_region("DEE5", inner(), asm::string(""), asm::string("")),
        ),
    ]
}

/// What [`at_depth`] needs, and it.
fn with_depths(terms: Vec<Aml>) -> Vec<Aml> {
    let mut all = vec![
        asm::method("GIVE", 1, false, 0, &[]),
        asm::name("LIST", asm::buffer(&[0; 4])),
        asm::region("DEEP", 1, asm::zero(), asm::byte(8)),
        asm::field("DEEP", 0, &[Fld::Named("BANK", 8)]),
    ];
    all.extend(terms);
    all
}

/// `\` and `count` times the segment `SEGM`.
fn long_path(count: usize) -> String {
    format!("\\{}", vec!["SEGM"; count].join("."))
}

struct Case {
    name: &'static str,
    tables: Vec<Vec<u8>>,
    /// The codes that matter in this case.
    want: Vec<(&'static [&'static str], KernelCode)>,
}

/// Every case. The names say what is different from the unchanged firmware.
fn cases() -> Vec<Case> {
    use KernelCode as C;
    let mut cases: Vec<Case> = Vec::new();
    let mut add = |name: &'static str,
                   want: &[(&'static [&'static str], KernelCode)],
                   change: &dyn Fn(&mut Firmware)| {
        let mut firmware = Firmware::new();
        change(&mut firmware);
        cases.push(Case {
            name,
            tables: firmware.tables(),
            want: want.to_vec(),
        });
    };
    let every = |code: KernelCode| [(ALL, code)];
    let same = [
        (STATIC, C::Ok),
        (METHOD, C::WdgDynamic),
        (EDGES, C::Resolve),
    ];
    let same_method = [
        (STATIC, C::WdgDynamic),
        (METHOD, C::Ok),
        (EDGES, C::WdgDynamic),
    ];
    let whole = records().concat();
    let byte = |value: u8| asm::byte(value);
    let method_of = |name: &str, argc: u8| asm::method(name, argc, false, 0, &[]);

    add("unchanged", &same, &|_| {});

    // The walk: what it reads.
    add("statements", &same, &|f| {
        f.last = vec![
            asm::name("COUN", asm::zero()),
            asm::store(asm::one(), asm::path("COUN")),
            asm::op(op::NOOP, &[]),
            asm::op(op::AND, &[asm::ones(), asm::qword(7), asm::path("COUN")]),
            asm::op(op::INCREMENT, &[asm::path("COUN")]),
            asm::store(asm::string("text"), asm::debug()),
            asm::word(0x1234),
            asm::string("alone"),
            asm::buffer(&[1, 2, 3]),
            asm::var_package(asm::one(), &[asm::zero()]),
            method_of("BARE", 0),
            asm::call("BARE", &[]),
            method_of("TWOA", 2),
            asm::call(
                "TWOA",
                &[asm::one(), asm::call("TWOA", &[byte(1), byte(2)])],
            ),
            asm::store(
                asm::call("\\_OSI", &[asm::string("Linux")]),
                asm::path("COUN"),
            ),
            asm::store(asm::path("\\_REV"), asm::path("COUN")),
            asm::op(
                op::MATCH,
                &[
                    asm::package(&[asm::one()]),
                    vec![1],
                    asm::one(),
                    vec![0],
                    asm::zero(),
                    asm::zero(),
                ],
            ),
        ];
    });
    add("declarations", &same, &|f| {
        f.last = vec![
            asm::name("BUFF", asm::buffer(&[0; 16])),
            asm::create(
                op::CREATE_DWORD_FIELD,
                asm::path("BUFF"),
                asm::zero(),
                "DWRD",
            ),
            asm::create(
                op::CREATE_BIT_FIELD,
                asm::path("BUFF"),
                asm::byte(33),
                "BITF",
            ),
            asm::create_field(asm::path("BUFF"), asm::byte(8), asm::byte(3), "SOME"),
            asm::alias("BUFF", "ALIA"),
            asm::event("EVNT"),
            asm::data_region(
                "DATR",
                asm::string("FACP"),
                asm::string(""),
                asm::string(""),
            ),
            asm::processor("PROC", 1, 0x1010, 6, &[asm::name("INPR", asm::one())]),
            asm::power_resource("POWR", 2, 0x0102, &[method_of("_ON", 0)]),
            asm::thermal_zone("\\_TZ.ZONE", &[method_of("_TMP", 0)]),
            asm::region("IORG", 1, byte(0x70), byte(8)),
            asm::field(
                "IORG",
                0x01,
                &[
                    Fld::Named("INDX", 8),
                    Fld::Named("DATA", 8),
                    Fld::Connect(asm::path("BUFF")),
                    Fld::Connect(asm::buffer(&[1, 2])),
                    Fld::Reserved(3),
                    Fld::Named("BANK", 4),
                ],
            ),
            asm::index_field(
                "INDX",
                "DATA",
                0x01,
                &[Fld::Offset(2), Fld::Named("IXD0", 8)],
            ),
            asm::bank_field("IORG", "BANK", asm::byte(2), 0x01, &[Fld::Named("BNK2", 8)]),
        ];
    });
    add("regions", &same, &|f| {
        f.last = vec![
            method_of("GIVE", 1),
            asm::name("ADDR", asm::dword(0x9B00_0000)),
            asm::region("RNAM", 0, asm::path("ADDR"), asm::path("ADDR")),
            asm::region("RCAL", 0, asm::call("GIVE", &[asm::one()]), byte(4)),
            asm::region(
                "REXP",
                0,
                asm::op(op::ADD, &[asm::path("ADDR"), asm::one(), asm::null()]),
                asm::op(op::SUBTRACT, &[byte(9), asm::one(), asm::null()]),
            ),
            asm::region("RONE", 0, asm::ones(), asm::ones()),
        ];
    });
    add("conditional-objects", &same, &|f| {
        f.last = vec![
            asm::if_else(
                asm::equal(asm::path("\\_SB.EC0.BASE"), asm::one()),
                &[asm::name("ONLY", asm::one()), asm::if_(asm::one(), &[])],
                &[asm::device("\\_SB.ELSD", &[asm::name("ONLY", asm::zero())])],
            ),
            asm::while_(asm::zero(), &[asm::name("LOOP", asm::one())]),
        ];
    });
    add("call-of-a-later-method", &same, &|f| {
        f.first = vec![asm::call(
            "LATE",
            &[byte(5), asm::call("LATE", &[byte(6), byte(7)])],
        )];
        f.last = vec![method_of("LATE", 2)];
    });
    add("call-of-a-later-table", &same, &|f| {
        f.last = vec![asm::call("\\_SB.LATE", &[asm::string("x")])];
        f.ssdt = vec![method_of("\\_SB.LATE", 1)];
    });
    add("call-of-an-external", &same, &|f| {
        f.last = vec![
            asm::external("\\_SB.GONE", 8, 2),
            asm::external("\\_SB.NOTM", 1, 0xFF),
            // Above the root: ignored.
            asm::external("^^ABOV", 8, 1),
            asm::store(
                asm::call("\\_SB.GONE", &[byte(1), asm::path("\\_SB.NOTM")]),
                asm::debug(),
            ),
        ];
    });
    add("every-expression", &same, &|f| {
        f.last = vec![method_of("GIVE", 1)];
        f.last.extend(expressions());
    });
    add("every-place", &same, &|f| {
        f.last = vec![asm::name("LIST", asm::package(&[asm::one()]))];
        f.last.extend(places());
        f.last.extend([
            asm::name("DAT1", asm::path("\\_SB.NONE")),
            asm::name("DAT2", asm::string("text")),
            asm::name("DAT3", asm::var_package(asm::one(), &[])),
            asm::name("DAT4", asm::ones()),
        ]);
    });
    add("external-with-seven-arguments", &same, &|f| {
        let seven = vec![asm::one(); 7];
        f.last = vec![
            asm::external("\\_SB.SEVN", 8, 7),
            // Only a call needs to know the count.
            asm::external("\\_SB.EIGH", 8, 8),
            asm::call("\\_SB.SEVN", &seven),
        ];
    });
    add("external-twice", &same, &|f| {
        f.last = vec![
            asm::external("\\_SB.TWIC", 8, 1),
            asm::external("\\_SB.TWIC", 8, 2),
            asm::external("\\_SB.TWID", 1, 0),
            asm::external("\\_SB.TWID", 8, 3),
            asm::path("\\_SB.TWID"),
            asm::call("\\_SB.TWIC", &[asm::one()]),
        ];
    });
    add("names-found-further-up", &same, &|f| {
        let body = [
            // A definition decides before an `External`, however near that is.
            asm::external("FARM", 8, 3),
            asm::call("FARM", &[byte(1)]),
            // What the interpreter makes decides before an `External` too.
            asm::external("\\_SB.DEEQ._OSI", 8, 4),
            asm::call("_OSI", &[asm::string("x")]),
            asm::call("^^_OSI", &[asm::string("x")]),
            asm::path("_REV"),
            asm::path("\\_GL"),
        ];
        f.last = vec![method_of("\\FARM", 1), asm::device("\\_SB.DEEQ", &body)];
    });
    add("same-count-three-times", &same, &|f| {
        f.last = vec![
            method_of("SAME", 2),
            asm::call("SAME", &[byte(1), byte(2)]),
            method_of("SAME", 2),
            asm::call("SAME", &[byte(3), byte(4)]),
        ];
        f.ssdt = vec![
            asm::method("SAME", 2, true, 1, &[]),
            asm::call("SAME", &[byte(5), byte(6)]),
        ];
    });
    add("path-of-64", &same, &|f| {
        let body = [
            // Too long below it, so the search goes on further up.
            asm::path("FARN"),
            // Too long: ignored.
            asm::external("DEEP", 8, 1),
        ];
        f.last = vec![
            asm::name("\\FARN", asm::one()),
            asm::scope(&long_path(63), &[asm::event("LAST")]),
            asm::scope(&long_path(64), &body),
        ];
    });
    add("edges", &[(STATIC, C::Ok), (EDGES, C::Ok)], &|f| {
        f.last = vec![edge_records()]
    });
    add("two-counts-never-called", &same, &|f| {
        f.last = vec![method_of("DIFF", 1), method_of("DIFF", 2)];
    });

    // The walk: what it refuses.
    add("region-with-a-later-method", &every(C::Incomplete), &|f| {
        f.first = vec![asm::region(
            "EARL",
            0,
            asm::call("LATE", &[byte(5)]),
            byte(4),
        )];
        f.last = vec![method_of("LATE", 1)];
    });
    add("unknown-name", &every(C::Incomplete), &|f| {
        f.last = vec![asm::store(asm::path("\\_SB.NONE"), asm::debug())];
    });
    add("two-counts", &every(C::Incomplete), &|f| {
        f.last = vec![
            method_of("DIFF", 1),
            method_of("DIFF", 2),
            asm::call("DIFF", &[byte(1)]),
        ];
    });
    add("two-counts-the-last", &every(C::Incomplete), &|f| {
        f.last = vec![method_of("DIFF", 1), method_of("DIFF", 1)];
        f.ssdt = vec![method_of("\\DIFF", 2), asm::call("\\DIFF", &[byte(1)])];
    });
    add("two-counts-in-the-middle", &every(C::Incomplete), &|f| {
        f.last = vec![
            method_of("DIFF", 1),
            asm::name("DIFF", asm::one()),
            method_of("DIFF", 1),
            asm::call("DIFF", &[byte(1)]),
        ];
    });
    add(
        "external-with-eight-arguments",
        &every(C::Incomplete),
        &|f| {
            let eight = vec![asm::one(); 8];
            f.last = vec![
                asm::external("\\_SB.EIGH", 8, 8),
                asm::call("\\_SB.EIGH", &eight),
            ];
        },
    );
    add("path-of-65", &every(C::Incomplete), &|f| {
        f.last = vec![asm::scope(&long_path(64), &[asm::event("LAST")])];
    });

    // The walk: where the interpreter puts an object. The reviewed handler is in the last table,
    // and another one is declared before it at the same path, which only the interpreter's rules
    // tell: it keeps the first.
    let impostor = || asm::method("WMO1", 3, false, 0, &[asm::ret(asm::word(0x708))]);
    let late_handler = |f: &mut Firmware| {
        f.other = Vec::new();
        f.ssdt = vec![asm::scope("\\_SB.WMID", &[other_handler(&[])])];
    };
    let searched = |name: &str| asm::scope(name, &[impostor()]);
    for (name, want, first) in [
        (
            "scope-found-further-up",
            C::Incomplete,
            vec![asm::device("\\_SB.AAAA", &[searched("WMID")])],
        ),
        (
            "scope-found-further-up-declared-later",
            C::Incomplete,
            vec![asm::device(
                "\\_SB.AAAA",
                &[searched("WMID"), asm::device("WMID", &[])],
            )],
        ),
        (
            "scope-found-further-up-if-not-here",
            C::WdgDynamic,
            vec![asm::device(
                "\\_SB.AAAA",
                &[
                    asm::if_(asm::zero(), &[asm::device("WMID", &[])]),
                    searched("WMID"),
                ],
            )],
        ),
        // Not declared where the body is skipped, so it is searched for where it is not.
        (
            "scope-found-further-up-after-a-skipped-one",
            C::WdgDynamic,
            vec![
                asm::scope("\\_SB.AAAA", &[asm::device("WMID", &[])]),
                asm::device("\\_SB.AAAA", &[searched("WMID")]),
            ],
        ),
        (
            "scope-found-further-up-after-a-taken-path",
            C::WdgDynamic,
            vec![
                asm::device("\\_SB.AAAA", &[]),
                asm::device("\\_SB.AAAA", &[asm::device("WMID", &[])]),
                asm::scope("\\_SB.AAAA", &[searched("WMID")]),
            ],
        ),
        (
            "scope-of-a-predefined-name",
            C::Incomplete,
            vec![asm::device(
                "\\_SB.AAAA",
                &[asm::scope("_SB", &[asm::name("SPD1", asm::one())])],
            )],
        ),
        (
            "declared-through-an-alias",
            C::Incomplete,
            vec![
                asm::alias("\\_SB.WMID", "\\ALI0"),
                asm::method("\\ALI0.WMO1", 3, false, 0, &[asm::ret(asm::word(0x708))]),
            ],
        ),
        (
            "scope-through-an-alias",
            C::Incomplete,
            vec![asm::alias("\\_SB", "\\ALI0"), searched("\\ALI0.WMID")],
        ),
        (
            "declared-in-a-scope-of-an-alias",
            C::Incomplete,
            vec![asm::alias("\\_SB.WMID", "\\ALI0"), searched("\\ALI0")],
        ),
    ] {
        add(name, &every(want), &|f| {
            late_handler(f);
            f.last = first.clone();
        });
    }
    // The same offset in another table is another declaration.
    add(
        "scope-found-further-up-after-a-path-taken-in-a-table",
        &every(C::WdgDynamic),
        &|f| {
            f.other = Vec::new();
            let twice = [
                asm::device("\\_SB.AAAA", &[]),
                asm::device("\\_SB.AAAA", &[asm::device("WMID", &[])]),
                asm::scope("\\_SB.AAAA", &[searched("WMID")]),
                asm::scope("\\_SB.WMID", &[other_handler(&[])]),
            ];
            f.tables = (twice.into_iter())
                .map(|aml| asm::table("SSDT", 2, "SENSORS", &[aml]))
                .collect();
        },
    );
    // The path of a predefined object is taken from the start.
    add(
        "declared-in-a-device-of-a-predefined-name",
        &[(OTHERS, C::Conditional), (&STATIC[..2], C::Ok)],
        &|f| {
            let handler = asm::scope("\\_SB.WMID", &[std::mem::take(&mut f.other).concat()]);
            f.last = vec![asm::device("\\_SB", &[handler])];
        },
    );
    // Here nothing else has the name, or it is surely found here.
    add("scopes-that-are-not-searched", &same, &|f| {
        let inner = [
            asm::scope("WMID", &[impostor()]),
            asm::scope("NONE", &[asm::name("FOUR", asm::one())]),
            asm::scope("^AAAA", &[asm::name("FIVE", asm::one())]),
            asm::scope("\\_SB", &[asm::name("SIXX", asm::one())]),
            asm::scope("^^_GPE", &[asm::name("SEVN", asm::one())]),
        ];
        f.last = vec![
            asm::device("\\_SB.AAAA", &[asm::device("WMID", &[])]),
            asm::scope("\\_SB.AAAA", &inner),
            asm::alias("\\_SB.AAAA", "\\ALI0"),
            asm::external("\\_SB.ALI0", 6, 0),
        ];
    });
    // The same where only an object of some manifests may be another one.
    add(
        "scope-of-the-controller-if-not-here",
        &[(STATIC, C::Resolve)],
        &|f| {
            let body = [
                asm::if_(asm::zero(), &[asm::device("EC0", &[])]),
                asm::scope("EC0", &[asm::name("ELSE", asm::one())]),
            ];
            f.last = vec![asm::device("\\_SB.AAAA", &body)];
        },
    );
    // The body of a Scope of something declared later is skipped, so what is in it is not there.
    add(
        "declared-in-a-scope-too-early",
        &[(&STATIC[1..], C::Resolve), (&STATIC[..1], C::Ok)],
        &|f| {
            f.first = vec![asm::scope("\\_SB.EC0", &[std::mem::take(&mut f.ec_field)])];
        },
    );
    // A name of two segments is not searched for upward.
    add("two-segments-further-up", &every(C::Incomplete), &|f| {
        let call = asm::call("AAAA.ONLY", &[asm::one()]);
        f.last = vec![
            asm::device("\\AAAA", &[method_of("ONLY", 1)]),
            asm::device("\\_SB.BBBB", &[call]),
        ];
    });
    add("parent-prefix-further-up", &every(C::Incomplete), &|f| {
        let call = asm::call("^ONLY", &[asm::one()]);
        f.last = vec![
            method_of("\\ONLY", 1),
            asm::device("\\_SB.BBBB", &[asm::device("CCCC", &[call])]),
        ];
    });

    for (name, statement) in [
        (
            "load-table",
            asm::op(op::LOAD_TABLE, &vec![asm::string("x"); 6]),
        ),
        (
            "unload",
            asm::op(op::UNLOAD, &[asm::path("\\_SB.EC0.VALU")]),
        ),
        ("break", asm::break_()),
        ("continue", asm::op(op::CONTINUE, &[])),
        ("break-point", asm::op(op::BREAK_POINT, &[])),
        (
            "fatal",
            asm::cat(&[asm::opcode(op::FATAL), vec![0; 5], asm::one()]),
        ),
        (
            "store-to-an-expression",
            asm::store(asm::one(), asm::op(op::SIZE_OF, &[asm::path("\\_SB")])),
        ),
        (
            "copy-to-a-reference",
            asm::op(
                op::COPY_OBJECT,
                &[
                    asm::one(),
                    asm::op(op::REF_OF, &[asm::path("\\_SB.EC0.VALU")]),
                ],
            ),
        ),
        (
            "copy-to-debug",
            asm::op(op::COPY_OBJECT, &[asm::one(), asm::debug()]),
        ),
        ("name-of-a-local", asm::name("LOCA", asm::local(0))),
        ("argument-alone", asm::arg(6)),
    ] {
        add(name, &every(C::Incomplete), &|f| {
            f.last = vec![statement.clone()]
        });
    }
    add(
        "external-with-nine-arguments",
        &every(C::Incomplete),
        &|f| {
            f.last = vec![asm::external("NINE", 8, 9), asm::path("NINE")];
        },
    );
    add("load", &every(C::Incomplete), &|f| {
        f.last = vec![asm::op(
            op::LOAD,
            &[asm::path("\\_SB.EC0.VALU"), asm::null()],
        )];
    });
    add("return", &every(C::Incomplete), &|f| {
        f.last = vec![asm::ret(asm::one())];
    });
    add("local-alone", &every(C::Incomplete), &|f| {
        f.last = vec![asm::local(0)]
    });
    add("else-alone", &every(C::Incomplete), &|f| {
        f.last = vec![
            asm::while_(asm::zero(), &[]),
            asm::pkg(op::ELSE, Vec::new()),
        ];
    });
    add(
        "declaration-in-an-expression",
        &every(C::Incomplete),
        &|f| {
            f.last = vec![asm::store(asm::name("INEX", asm::one()), asm::debug())];
        },
    );
    add("store-to-nothing", &every(C::Incomplete), &|f| {
        f.last = vec![asm::store(asm::one(), asm::null())];
    });
    add("name-of-an-expression", &every(C::Incomplete), &|f| {
        f.last = vec![asm::name("EXPR", asm::equal(asm::one(), asm::one()))];
    });
    add("unknown-opcode", &every(C::Incomplete), &|f| {
        f.last = vec![vec![0x30]]
    });
    add("declared-above-the-root", &every(C::Incomplete), &|f| {
        f.last = vec![asm::name("^ABOV", asm::one())];
    });
    add("package-past-the-end", &every(C::Incomplete), &|f| {
        f.last = vec![vec![op::SCOPE as u8, 0x3F, b'\\', 0]];
    });
    add("psdt", &every(C::Incomplete), &|f| {
        f.tables = vec![asm::table("PSDT", 2, "SENSORS", &[])];
    });
    add("osdt", &every(C::Incomplete), &|f| {
        f.tables = vec![asm::table("OSDT", 2, "SENSORS", &[])];
    });
    add("no-dsdt", &every(C::Incomplete), &|f| f.dsdt = false);

    // The walk: its limits.
    let nested = |count: usize| (0..count).fold(Vec::new(), |body, _| asm::scope("\\_SB", &[body]));
    add("containers-32", &same, &|f| f.last = vec![nested(32)]);
    add("containers-33", &every(C::Limit), &|f| {
        f.last = vec![nested(33)]
    });
    add("containers-32-of-every-kind", &same, &|f| {
        f.last = vec![mixed_containers(32)]
    });
    add("containers-33-of-every-kind", &every(C::Limit), &|f| {
        f.last = vec![mixed_containers(33)]
    });
    add("expression-16", &same, &|f| f.last = vec![deep(16)]);
    add("expression-17", &every(C::Limit), &|f| {
        f.last = vec![deep(17)]
    });
    add("expression-16-everywhere", &same, &|f| {
        f.last = with_depths(at_depth(16).into_iter().map(|(_, term)| term).collect());
    });
    for (place, term) in at_depth(17) {
        let name: &'static str = String::leak(format!("expression-17-in-{place}"));
        add(name, &every(C::Limit), &|f| {
            f.last = with_depths(vec![term.clone()]);
        });
    }
    let empty = || asm::table("SSDT", 2, "EMPTY", &[]);
    add("tables-64", &same, &|f| f.tables = vec![empty(); 62]);
    add("tables-65", &every(C::Limit), &|f| {
        f.tables = vec![empty(); 63]
    });

    // `_WDG`, static.
    let wdg = |bytes: &[u8]| vec![asm::name("_WDG", asm::buffer(bytes))];
    let other_record = |change: fn(&mut Vec<u8>)| changed(ids::WMI_OTHER, change);
    let wrong = [
        (OTHERS, C::WdgMap),
        (&STATIC[..2], C::Ok),
        (METHOD, C::WdgDynamic),
    ];
    add("wdg-other-object", &wrong, &|f| {
        f.wdg = wdg(&other_record(|r| r[17] = b'5'));
    });
    add("wdg-flags-06", &wrong, &|f| {
        f.wdg = wdg(&other_record(|r| r[19] = 0x06))
    });
    add("wdg-flags-0a", &wrong, &|f| {
        f.wdg = wdg(&other_record(|r| r[19] = 0x0A))
    });
    add("wdg-flags-03", &wrong, &|f| {
        f.wdg = wdg(&other_record(|r| r[19] = 0x03))
    });
    add("wdg-no-instance", &wrong, &|f| {
        f.wdg = wdg(&other_record(|r| r[18] = 0))
    });
    add(
        "wdg-guid-twice",
        &[(OTHERS, C::DupGuid), (&STATIC[..2], C::Ok)],
        &|f| f.wdg = wdg(&[whole.clone(), records().remove(3)].concat()),
    );
    add(
        "wdg-no-guid",
        &[(OTHERS, C::NoGuid), (&STATIC[..2], C::Ok)],
        &|f| f.wdg = wdg(&records()[..3].concat()),
    );
    let second_device = |bytes: &[u8]| {
        asm::device(
            "\\_SB.WMI2",
            &[
                asm::name("_HID", asm::dword(asm::eisa_id("PNP0C14"))),
                asm::name("_WDG", asm::buffer(bytes)),
            ],
        )
    };
    add("wdg-on-another-device", &wrong, &|f| {
        f.wdg = wdg(&records()[..3].concat());
        f.last = vec![second_device(&records()[3])];
    });
    add("wdg-second-device-of-its-own", &same, &|f| {
        f.last = vec![second_device(&record(ids::WMI_CPU, "C1", 1, 2))];
    });
    add("wdg-method-elsewhere", &every(C::WdgDynamic), &|f| {
        let body = [asm::ret(asm::buffer(&[]))];
        let method = asm::method("_WDG", 0, false, 0, &body);
        f.last = vec![asm::device("\\_SB.WMI2", &[method])];
    });
    add("wdg-part-of-a-record", &every(C::WdgDynamic), &|f| {
        f.wdg = wdg(&[&whole[..], &[0; 10]].concat());
    });
    add("wdg-size-larger", &same, &|f| {
        let size = asm::word(whole.len() as u16 + 40);
        f.wdg = vec![asm::name("_WDG", asm::buffer_sized(size, &whole))];
    });
    add("wdg-size-smaller", &same, &|f| {
        f.wdg = vec![asm::name("_WDG", asm::buffer_sized(byte(20), &whole))];
    });
    add("wdg-size-not-constant", &every(C::WdgDynamic), &|f| {
        let size = asm::path("\\_SB.EC0.BASE");
        f.wdg = vec![asm::name("_WDG", asm::buffer_sized(size, &whole))];
    });
    add("wdg-size-huge", &every(C::WdgDynamic), &|f| {
        f.wdg = vec![asm::name(
            "_WDG",
            asm::buffer_sized(asm::dword(0x1_0004), &whole),
        )];
    });
    add("wdg-size-ones", &every(C::WdgDynamic), &|f| {
        f.wdg = vec![asm::name("_WDG", asm::buffer_sized(asm::ones(), &whole))];
    });
    add("wdg-twice", &every(C::WdgDynamic), &|f| {
        f.ssdt = vec![asm::name("\\_SB.WMID._WDG", asm::buffer(&whole))];
    });
    add("wdg-conditional", &every(C::WdgDynamic), &|f| {
        f.wdg = vec![asm::if_(
            asm::one(),
            &[asm::name("_WDG", asm::buffer(&whole))],
        )];
    });
    add("wdg-a-package", &every(C::WdgDynamic), &|f| {
        f.wdg = vec![asm::name("_WDG", asm::package(&[asm::one()]))];
    });
    add("wdg-named-in-a-method", &every(C::WdgDynamic), &|f| {
        let store = asm::store(asm::zero(), asm::path("_WDG"));
        f.device.push(asm::method("CHNG", 0, false, 0, &[store]));
    });
    add("wdg-in-a-string", &every(C::WdgDynamic), &|f| {
        f.last = vec![asm::name("TEXT", asm::string("a_WDG"))];
    });

    // `_WDG`, a method.
    let spare = changed("4C435445-5645-4E54-8000-000000000001", |r| r[18] = 4);
    add("method", &same_method, &|f| {
        f.wdg = method_wdg(&whole, &whole)
    });
    add("method-other-instance-count", &same_method, &|f| {
        f.wdg = method_wdg(&whole, &spare);
    });
    let one_wrong = [(METHOD, C::WdgMap)];
    add("method-other-object-in-one", &one_wrong, &|f| {
        f.wdg = method_wdg(&whole, &other_record(|r| r[17] = b'5'));
    });
    add("method-flags-06-in-one", &one_wrong, &|f| {
        f.wdg = method_wdg(&other_record(|r| r[19] = 0x06), &whole);
    });
    add("method-no-instance-in-one", &one_wrong, &|f| {
        f.wdg = method_wdg(&whole, &other_record(|r| r[18] = 0));
    });
    add("method-no-guid-in-one", &[(METHOD, C::NoGuid)], &|f| {
        f.wdg = method_wdg(&records()[..3].concat(), &other_record(|r| r[18] = 0));
    });
    add("method-guid-twice-in-one", &[(METHOD, C::DupGuid)], &|f| {
        let twice = [whole.clone(), records().remove(3)].concat();
        f.wdg = method_wdg(&other_record(|r| r[18] = 0), &twice);
    });
    add(
        "method-and-a-static-duplicate",
        &[(METHOD, C::DupGuid)],
        &|f| {
            f.wdg = method_wdg(&whole, &whole);
            f.last = vec![second_device(&records()[3])];
        },
    );
    let unknown = every(C::WdgDynamic);
    add("method-buffer-missing", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        f.wdg.remove(1);
    });
    add("method-buffer-further-up", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        let moved = f.wdg.remove(1);
        f.last = vec![asm::scope("\\_SB", &[moved])];
    });
    add("method-buffer-twice", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        f.ssdt = vec![asm::name("\\_SB.WMID.MAP1", asm::buffer(&whole))];
    });
    add("method-buffer-conditional", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        f.wdg[1] = asm::if_(asm::one(), &[f.wdg[1].clone()]);
    });
    add("method-buffer-named-elsewhere", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        let store = asm::store(asm::zero(), asm::path("MAP0"));
        f.device.push(asm::method("CHNG", 0, false, 0, &[store]));
    });
    add("method-of-other-code", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        f.wdg[2] = wdg_method(&[asm::op(op::NOOP, &[])]);
    });
    add("method-and-another", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        let method = asm::method("_WDG", 0, false, 0, &[]);
        f.last = vec![asm::device("\\_SB.WMI2", &[method])];
    });
    add("method-after-another", &unknown, &|f| {
        f.wdg = method_wdg(&whole, &whole);
        let method = asm::method("_WDG", 0, false, 0, &[]);
        f.first = vec![asm::device("\\_SB.WMI2", &[method])];
    });

    // The handler.
    let handler = |code: KernelCode| [(OTHERS, code), (&STATIC[..2], KernelCode::Ok)];
    add("handler-missing", &handler(C::NoHandler), &|f| {
        f.other = Vec::new()
    });
    add("handler-twice", &handler(C::Conditional), &|f| {
        f.ssdt = vec![asm::scope("\\_SB.WMID", &[other_handler(&[])])];
    });
    add("handler-conditional", &handler(C::Conditional), &|f| {
        f.other = vec![asm::if_(asm::one(), &[other_handler(&[])])];
    });
    add("handler-not-a-method", &handler(C::NoHandler), &|f| {
        f.other = vec![asm::name("WMO1", asm::one())];
    });
    add("handler-of-other-code", &handler(C::Digest), &|f| {
        f.other = vec![other_handler(&[asm::op(op::NOOP, &[])])];
    });
    // It still holds the mutex when it returns a speed.
    add("handler-that-holds-a-mutex", &handler(C::Digest), &|f| {
        let mutex = "\\_SB.EC0.ECMX";
        let body = [
            asm::store(asm::acquire(mutex, 1000), asm::local(0)),
            on_input(0x0403_0001, "^^EC0.SPD1"),
            on_input(0x0403_0002, "^^EC0.SPD2"),
            asm::release(mutex),
        ];
        let returns = asm::ret(asm::path("LOCN"));
        f.other = vec![asm::method(
            "WMO1",
            3,
            false,
            0,
            &[on_method(17, &body), returns],
        )];
    });
    add("handler-in-an-ssdt", &same, &|f| {
        f.other = Vec::new();
        f.ssdt = vec![asm::scope("\\_SB.WMID", &[other_handler(&[])])];
    });

    // The objects it uses.
    let speeds = [(&STATIC[1..], C::Resolve), (&STATIC[..1], C::Ok)];
    add("field-moved", &speeds, &|f| f.ec_field = ec_field(0x21));
    add("field-missing", &speeds, &|f| f.ec_field = Vec::new());
    add("field-conditional", &speeds, &|f| {
        f.ec_field = asm::if_(asm::one(), &[ec_field(0x20)]);
    });
    add("field-twice", &speeds, &|f| {
        f.ssdt = vec![asm::name("\\_SB.EC0.SPD2", asm::one())];
    });
    add("field-a-name", &speeds, &|f| {
        let names = ["SPD1", "SPD2", "TMP1", "TMP2"].map(|n| asm::name(n, asm::one()));
        f.ec_field = names.concat();
    });
    add("field-of-another-region", &speeds, &|f| {
        let mut field = ec_field(0x20);
        let at = field.windows(4).position(|w| w == b"ERAX").unwrap();
        field[at..at + 4].copy_from_slice(b"RAMR");
        f.ec_field = field;
    });
    // The interpreter binds a field to the nearest region there is when it comes to the `Field`:
    // to the outer one here, although every digest is the reviewed one.
    let outer = || {
        vec![asm::region(
            "\\ERAX",
            0,
            asm::dword(0x1234_5000),
            byte(0xFF),
        )]
    };
    add("region-after-its-field", &speeds, &|f| {
        f.first = outer();
        f.ec_field = [ec_field(0x20), std::mem::take(&mut f.ec_region)].concat();
    });
    add("region-in-a-later-table", &speeds, &|f| {
        f.first = outer();
        f.ssdt = vec![asm::scope("\\_SB.EC0", &[std::mem::take(&mut f.ec_region)])];
    });
    add("region-in-an-earlier-table", &same, &|f| {
        f.first = outer();
        let field = std::mem::take(&mut f.ec_field);
        f.ssdt = vec![asm::scope("\\_SB.EC0", &[field])];
    });
    add("region-at-another-address", &speeds, &|f| {
        f.ec_region = asm::region("ERAX", 0, asm::dword(0xFE0B_0500), byte(0xFF));
    });
    add("region-longer", &speeds, &|f| {
        f.ec_region = asm::region("ERAX", 0, asm::dword(0xFE0B_0400), asm::word(0x100));
    });
    add("region-of-another-encoding", &same, &|f| {
        f.ec_region = asm::region("ERAX", 0, asm::qword(0xFE0B_0400), asm::word(0xFF));
    });
    add("region-of-another-space", &speeds, &|f| {
        f.ec_region = asm::region("ERAX", 3, asm::dword(0xFE0B_0400), byte(0xFF));
    });
    let gamezone = [(&STATIC[..1], C::Resolve), (&STATIC[1..], C::Ok)];
    add("machine-address-elsewhere", &same, &|f| {
        f.ram_region = asm::region("RAMR", 0, asm::dword(0x7FF0_0000), asm::word(0x100));
    });
    add("machine-address-in-the-window", &gamezone, &|f| {
        f.ram_region = asm::region("RAMR", 0, asm::dword(0xFE00_0000), asm::word(0x100));
    });
    add("dynamic-offset-elsewhere", &same, &|f| {
        f.dynamic_region = asm::region("DYNR", 3, asm::path("BASE"), byte(0x10));
    });
    add("dynamic-length-elsewhere", &gamezone, &|f| {
        f.dynamic_region = asm::region("DYNR", 3, asm::path("BASE"), byte(0x11));
    });
    add("mutex-of-another-level", &gamezone, &|f| {
        f.mutex = asm::mutex("ECMX", 4)
    });
    add("name-of-another-value", &gamezone, &|f| {
        f.value = asm::name("VALU", asm::package(&[asm::one(), asm::byte(49)]));
    });
    add("callee-of-other-code", &gamezone, &|f| {
        f.read = asm::method("\\_SB.READ", 1, false, 0, &[asm::ret(asm::arg(0))]);
    });
    add(
        "name-found-nearer",
        &[(OTHERS, C::Resolve), (&STATIC[..2], C::Ok)],
        &|f| f.ssdt = vec![asm::name("\\_SB.WMID.WMO1.LOCN", asm::zero())],
    );
    add("callee-found-nearer", &gamezone, &|f| {
        f.device.push(method_of("READ", 1))
    });

    // The fans of "Other" and the mainline driver.
    let only = |unusable: KernelCode| {
        [
            (&["g2-fans"][..], C::FansMainline),
            (&["g2-mixed"][..], C::Ok),
            (&["g2-unusable"][..], unusable),
            (&STATIC[..2], C::Ok),
        ]
    };
    add("fan-test-unusable", &only(C::Ok), &|f| {
        f.wdg = wdg(&with_fan_test());
        f.device
            .extend([fan_test_handler(), fan_test_package(4600)]);
    });
    add("fan-test-of-other-data", &only(C::FansMainline), &|f| {
        f.wdg = wdg(&with_fan_test());
        f.device
            .extend([fan_test_handler(), fan_test_package(4700)]);
    });
    add("fan-test-a-buffer", &only(C::FansMainline), &|f| {
        f.wdg = wdg(&with_fan_test());
        let data = asm::name("FTDT", asm::buffer(&[0; 28]));
        f.device.extend([fan_test_handler(), data]);
    });
    add("fan-test-of-other-code", &only(C::FansMainline), &|f| {
        f.wdg = wdg(&with_fan_test());
        let body = [asm::op(op::NOOP, &[]), asm::ret(asm::path("FTDT"))];
        let handler = asm::method("WQT0", 1, true, 0, &body);
        f.device.extend([handler, fan_test_package(4600)]);
    });
    add("fan-test-of-another-object", &only(C::FansMainline), &|f| {
        let mut all = records();
        all.push(record(ids::WMI_FAN_TEST_DATA, "T1", 1, 0x00));
        f.wdg = wdg(&all.concat());
        f.device
            .extend([fan_test_handler(), fan_test_package(4600)]);
    });
    add("fan-test-on-another-device", &only(C::FansMainline), &|f| {
        f.device
            .extend([fan_test_handler(), fan_test_package(4600)]);
        f.last = vec![second_device(&record(ids::WMI_FAN_TEST_DATA, "T0", 1, 0))];
    });
    add(
        "fan-test-in-one-buffer",
        &[
            (&["g2-method"], C::FansMainline),
            (&["g2-method-unusable"], C::Ok),
        ],
        &|f| {
            f.wdg = method_wdg(&whole, &with_fan_test());
            f.device
                .extend([fan_test_handler(), fan_test_package(4600)]);
        },
    );
    cases
}

/// The definitions as `expected.txt` digests them: `'O'`, then each one, sorted by table, start
/// and path: path ‖ kind ‖ le16 table ‖ le32 start ‖ le32 end ‖ arguments ‖ conditional.
fn objects_digest(definitions: &[(Path, Definition)]) -> String {
    let mut record = vec![b'O'];
    for (path, d) in definitions {
        record.extend(raw::path_record(path));
        record.push(d.kind as u8);
        record.extend(d.span.table.to_le_bytes());
        record.extend(d.span.start.to_le_bytes());
        record.extend(d.span.end.to_le_bytes());
        record.extend([d.argc, u8::from(d.conditional)]);
    }
    raw::digest(&record)
}

const EXPECTED_HEADER: &str = "\
# What the sensors module must find in each file of aml/, for the manifests of known_test.h.
# Made by the tests of crates/legion-control-core (src/sensors_tables.rs); do not edit.
#
# case <name>
# index whole <nodes> <definitions> <digest of the definitions> | index incomplete | index limit
# <manifest> <code> [<channel>...]
#
# The live WMI device is taken as the right one. The definitions are digested sorted by table,
# start and path: 'O', then for each one path, kind (enum RawKind of aml/raw.rs), le16 table,
# le32 start, le32 end, arguments, conditional.
";

fn expected(cases: &[Case], manifests: &[Manifest]) -> String {
    let mut text = EXPECTED_HEADER.to_owned();
    for case in cases {
        let tables = parsed(&case.tables);
        let index = Index::read(&tables);
        text.push_str(&format!("\ncase {}\n", case.name));
        text.push_str(&match &index {
            Ok(index) => {
                let all = index.definitions();
                let digest = objects_digest(&all);
                format!("index whole {} {} {digest}\n", index.nodes(), all.len())
            }
            Err(Fault::Incomplete) => "index incomplete\n".to_owned(),
            Err(Fault::Limit) => "index limit\n".to_owned(),
        });
        for manifest in manifests {
            let found = raw::check(index.as_ref().map_err(|f| *f), manifest);
            let mut line = format!("{} {}", manifest.id, found.code.as_str());
            for channel in &found.channels {
                line.push(' ');
                line.push_str(&kernel::channel_name(&manifest.channels[*channel]));
            }
            text.push_str(&line);
            text.push('\n');
        }
    }
    text
}

fn header(manifests: &[Manifest]) -> String {
    format!(
        "/* SPDX-License-Identifier: GPL-2.0-only */\n\
         /*\n \
          * The manifests of the tests, for the made-up firmware of aml/. Made by the tests of\n \
          * crates/legion-control-core (src/sensors_tables.rs); do not edit. Include it after\n \
          * lcs_known.h.\n \
          */\n\
         #ifndef LCS_KNOWN_TEST_H\n\
         #define LCS_KNOWN_TEST_H\n\n\
         {}\n\
         #endif /* LCS_KNOWN_TEST_H */\n",
        kernel::c_tables("lct", manifests)
    )
}

fn folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../kernel/sensors")
}

/// The files of the module's tests are those the cases give, and so is every code.
#[test]
fn the_sensors_tables_and_their_answers_stay_as_they_were() {
    let (cases, manifests) = (cases(), manifests());
    let names: BTreeSet<String> = cases.iter().map(|c| format!("{}.aml", c.name)).collect();
    assert_eq!(names.len(), cases.len(), "a name twice");
    let mut files: Vec<(String, Vec<u8>)> = cases
        .iter()
        .map(|case| (format!("aml/{}.aml", case.name), case.tables.concat()))
        .collect();
    files.push((
        "expected.txt".to_owned(),
        expected(&cases, &manifests).into_bytes(),
    ));
    files.push(("known_test.h".to_owned(), header(&manifests).into_bytes()));
    let folder = folder().join("tests");
    let there = || -> BTreeSet<String> {
        let entries = fs::read_dir(folder.join("aml")).into_iter().flatten();
        let names = entries.flatten().map(|entry| entry.file_name());
        names.map(|n| n.to_string_lossy().into_owned()).collect()
    };
    if std::env::var_os(BLESS).is_some_and(|v| v == "1") {
        fs::create_dir_all(folder.join("aml")).unwrap();
        for name in there().difference(&names) {
            fs::remove_file(folder.join("aml").join(name)).unwrap();
        }
        for (name, bytes) in &files {
            fs::write(folder.join(name), bytes).unwrap();
        }
    }
    assert_eq!(there(), names, "{BLESS}=1 writes the files");
    for (name, bytes) in &files {
        let kept = fs::read(folder.join(name)).unwrap_or_default();
        assert!(kept == *bytes, "{name} changed; compare with {BLESS}=1");
    }
}

#[test]
fn every_case_gives_its_codes() {
    let manifests = manifests();
    let ids: Vec<&str> = manifests.iter().map(|m| m.id).collect();
    assert_eq!(ids, ALL);
    let mut seen = BTreeSet::new();
    for case in cases() {
        let tables = parsed(&case.tables);
        let index = Index::read(&tables);
        for (of, code) in &case.want {
            for id in *of {
                let manifest = manifests.iter().find(|m| m.id == *id).expect("a manifest");
                let found = raw::check(index.as_ref().map_err(|f| *f), manifest);
                assert_eq!(found.code, *code, "{}: {id}", case.name);
                assert_eq!(found.channels.is_empty(), *code != KernelCode::Ok);
                seen.insert(found.code);
            }
        }
    }
    // Every code the tables can give is in the cases.
    let all: BTreeSet<KernelCode> = KernelCode::ALL.into_iter().collect();
    let missing: Vec<&KernelCode> = all.difference(&seen).collect();
    assert_eq!(missing, [&KernelCode::NotLive]);
}

#[test]
fn only_the_fans_are_left_to_the_mainline_driver() {
    let manifests = manifests();
    let case = cases();
    let case = case.iter().find(|c| c.name == "fan-test-a-buffer").unwrap();
    let tables = parsed(&case.tables);
    let index = Index::read(&tables).unwrap();
    let mixed = manifests.iter().find(|m| m.id == "g2-mixed").unwrap();
    assert_eq!(raw::check(Ok(&index), mixed).channels, [1]);
    // The fans of another interface stay.
    assert_eq!(raw::check(Ok(&index), &manifests[1]).channels, [0, 1, 2, 3]);
}

/// Wherever both read the tables, the module's reader and the full one declare the same objects;
/// and the module's reads nothing the full one does not. The full one does not say which bodies
/// the interpreter skips: there the module's has more that is conditional.
#[test]
fn the_index_has_the_objects_of_the_full_reader() {
    let mut whole = 0;
    let mut skipped = BTreeSet::new();
    for case in cases() {
        let tables = parsed(&case.tables);
        let Ok(index) = Index::read(&tables) else {
            continue;
        };
        whole += 1;
        let ns = Namespace::load(tables.clone(), Limits::DEFAULT).unwrap();
        assert_eq!(ns.unparsed_bytes(), 0, "{}", case.name);
        let kind = |kind: &ObjKind| {
            Some(match kind {
                ObjKind::Scope | ObjKind::External { .. } | ObjKind::Predefined { .. } => {
                    return None;
                }
                ObjKind::Alias(_) => vec![RawKind::Alias],
                ObjKind::Name(_) => vec![RawKind::Name],
                ObjKind::Mutex { .. } => vec![RawKind::Mutex],
                ObjKind::Event => vec![RawKind::Event],
                ObjKind::Region(_) => vec![RawKind::Region],
                ObjKind::DataTableRegion => vec![RawKind::DataRegion],
                ObjKind::BufferField(_) => vec![RawKind::BufferField],
                ObjKind::Field(_) => {
                    vec![RawKind::Field, RawKind::IndexField, RawKind::BankField]
                }
                ObjKind::Device => vec![RawKind::Device],
                ObjKind::Processor => vec![RawKind::Processor],
                ObjKind::PowerResource => vec![RawKind::PowerResource],
                ObjKind::ThermalZone => vec![RawKind::ThermalZone],
                ObjKind::Method(_) => vec![RawKind::Method],
            })
        };
        let mut full: Vec<_> = ns
            .objects()
            .iter()
            .filter_map(|o| {
                let argc = match &o.kind {
                    ObjKind::Method(method) => method.argc,
                    _ => 0,
                };
                Some((o.span?, o.path.clone(), kind(&o.kind)?, argc, o.conditional))
            })
            .collect();
        full.sort_by_key(|o| (o.0.table, o.0.start, o.1.clone()));
        let ours = index.definitions();
        assert_eq!(ours.len(), full.len(), "{}", case.name);
        for ((path, d), (span, full_path, kinds, argc, conditional)) in ours.iter().zip(&full) {
            let at = format!("{}: {}", case.name, path_text(path));
            assert_eq!((path, d.span), (full_path, *span), "{at}");
            assert!(kinds.contains(&d.kind), "{at}");
            assert_eq!(d.argc, *argc, "{at}");
            assert!(d.conditional || !conditional, "{at}");
            if d.conditional != *conditional {
                skipped.insert(case.name);
            }
        }
    }
    let wanted = [
        "declared-in-a-device-of-a-predefined-name",
        "declared-in-a-scope-too-early",
        "path-of-64",
        "scope-found-further-up-after-a-path-taken-in-a-table",
        "scope-found-further-up-after-a-skipped-one",
        "scope-found-further-up-after-a-taken-path",
        "scope-found-further-up-if-not-here",
        "scope-of-the-controller-if-not-here",
        "scopes-that-are-not-searched",
    ];
    assert!(skipped.iter().eq(&wanted), "{skipped:?}");
    assert!(whole > 60, "{whole}");
}

/// The records of the digests, written out by hand.
#[test]
fn the_records_are_what_they_say() {
    let tables = parsed(&Firmware::new().tables());
    let index = Index::read(&tables).unwrap();
    let digest = |path: &str, kind: RefKind| index.digest(&absolute(path), kind);
    let path = b"\x03_SB_EC0_ERAX";
    let field = |bit: u32, access: u8, attrib: u8| {
        let mut record = [&b"F"[..], path].concat();
        record.extend(bit.to_le_bytes());
        record.extend(8u32.to_le_bytes());
        record.extend([access, attrib, 1, 0]);
        Some(raw::digest(&record))
    };
    let units = [
        ("\\_SB_.EC0_.SPD1", field(0x100, 1, 0)),
        ("\\_SB_.EC0_.SPD2", field(0x108, 1, 0)),
        ("\\_SB_.EC0_.TMP1", field(0x110, 2, 7)),
        ("\\_SB_.EC0_.TMP2", field(0x118, 1, 5)),
    ];
    for (unit, want) in units {
        assert_eq!(digest(unit, RefKind::Field), want, "{unit}");
    }
    let mut dynamic = b"F\x03_SB_EC0_DYNR".to_vec();
    dynamic.extend([0, 0, 0, 0, 8, 0, 0, 0, 1, 0, 1, 2]);
    let dtmp = digest("\\_SB_.EC0_.DTMP", RefKind::Field);
    assert_eq!(dtmp, Some(raw::digest(&dynamic)));

    let exact = [
        &b"R\0E"[..],
        &0xFE0B_0400u64.to_le_bytes(),
        b"E",
        &0xFFu64.to_le_bytes(),
    ];
    let machine = [&b"R\0ME"[..], &0x100u64.to_le_bytes()];
    let dynamic = [&b"R\x03DE"[..], &0x10u64.to_le_bytes()];
    for (region, want) in [
        ("\\_SB_.EC0_.ERAX", exact.concat()),
        ("\\_SB_.EC0_.RAMR", machine.concat()),
        ("\\_SB_.EC0_.DYNR", dynamic.concat()),
    ] {
        let found = digest(region, RefKind::Region);
        assert_eq!(found, Some(raw::digest(&want)), "{region}");
    }
    let mutex = digest("\\_SB_.EC0_.ECMX", RefKind::Mutex);
    assert_eq!(mutex, Some(raw::digest(b"X\x03")));
    let value = asm::name("VALU", asm::package(&[asm::one(), asm::byte(48)]));
    let sized = |tag: u8, bytes: &[u8]| {
        let length = (bytes.len() as u32).to_le_bytes();
        raw::digest(&[&[tag][..], &length, bytes].concat())
    };
    let name = digest("\\_SB_.EC0_.VALU", RefKind::Name);
    assert_eq!(name, Some(sized(b'N', &value)));
    let read = Firmware::new().read;
    let method = digest("\\_SB_.READ", RefKind::Method);
    assert_eq!(method, Some(sized(b'M', &read)));
    assert_eq!(method, Some(raw::method_digest(&read)));
    // Another kind than the one asked for has no digest.
    assert_eq!(digest("\\_SB_.READ", RefKind::Name), None);
    assert_eq!(digest("\\_SB_.NONE", RefKind::Name), None);
    // The whole SHA-256, cut to 16 bytes, with its own prefix.
    let want = crate::aml::sha256::sha256(b"lc-raw\0X\x03");
    assert_eq!(mutex, Some(crate::aml::sha256::hex(&want[..16])));

    let geometry = |path: &str, kind: RefKind| index.geometry(&absolute(path), kind).unwrap();
    let shown = [
        ("\\_SB_.EC0_.TMP1", RefKind::Field, "272,8,2,7,1,0,ERAX"),
        ("\\_SB_.EC0_.ERAX", RefKind::Region, "0,0xfe0b0400,0xff"),
        ("\\_SB_.EC0_.RAMR", RefKind::Region, "0,M,0x100"),
        ("\\_SB_.EC0_.DYNR", RefKind::Region, "3,D,0x10"),
        ("\\_SB_.EC0_.ECMX", RefKind::Mutex, "3"),
    ];
    for (path, kind, want) in shown {
        assert_eq!(geometry(path, kind), want);
    }

    // The edges of the rules.
    let edged = Firmware {
        last: vec![edge_records()],
        ..Firmware::new()
    };
    let tables = parsed(&edged.tables());
    let index = Index::read(&tables).unwrap();
    let want = [
        "0,M,0x4",
        "0,0xfe000000,0x4",
        "0,0xfeffffff,0x4",
        "0,M,0x4",
        "0,M,0x4",
        "0,M,0x1",
        "3,0x1,0x0",
        "1,0x1000,0x100",
        "0,D,0x4",
        "3,0x0,D",
        "0,8,1,0,1,2,IOOK",
        "8,8,2,7,1,2,IOOK",
        "16,8,3,133,1,2,IOOK",
        "324,70,3,133,1,2,IOOK",
        "5",
    ];
    let edges = edges();
    assert_eq!(edges.len(), want.len());
    for ((_, kind, name), want) in edges.iter().zip(want) {
        let path = absolute(&format!("\\_SB_.EDGE.{name}"));
        assert_eq!(
            index.geometry(&path, *kind).as_deref(),
            Some(want),
            "{name}"
        );
    }
}

/// The limit on nodes, at its edge. The file would be 400 kB, so it is not among the cases: the
/// module's tests make it themselves.
#[test]
fn the_tree_stops_at_its_limit() {
    let with = |count: usize| {
        let units: Vec<u8> = (0..count)
            .flat_map(|i| {
                let digit = |n: usize| b'A' + (i / 26usize.pow(n as u32) % 26) as u8;
                [digit(3), digit(2), digit(1), digit(0), 1]
            })
            .collect();
        let field = asm::pkg(op::FIELD, asm::cat(&[asm::path("REGN"), vec![0], units]));
        let region = asm::region("REGN", 1, asm::zero(), asm::one());
        parsed(&[asm::table("DSDT", 2, "NODES", &[region, field])])
    };
    // The root, the region, and the units.
    let tables = with(raw::MAX_NODES - 2);
    assert_eq!(Index::read(&tables).unwrap().nodes(), raw::MAX_NODES);
    let tables = with(raw::MAX_NODES - 1);
    assert_eq!(Index::read(&tables).unwrap_err(), Fault::Limit);
}

/// The time grows with the length of the tables, however many definitions and uses one path has.
/// The files do not have this either: the module's tests make it themselves.
#[test]
fn many_definitions_of_one_path_cost_no_more() {
    const DEFINITIONS: usize = 90_000;
    const USES: usize = 400_000;
    let body = [
        asm::name("AAAA", asm::zero()).repeat(DEFINITIONS),
        asm::path("AAAA").repeat(USES),
    ];
    let tables = parsed(&[asm::table("DSDT", 2, "MANY", &body)]);
    let start = std::time::Instant::now();
    let index = Index::read(&tables).expect("an index");
    let took = start.elapsed();
    assert_eq!(index.nodes(), DEFINITIONS + 1);
    assert_eq!(index.at(&absolute("\\AAAA")), raw::At::More);
    // Less than a second in a debug build. Going through the definitions at each use is 36
    // billion steps, so a slow machine is not mistaken for that.
    assert!(took.as_secs() < 30, "{took:?}");
}

/// A name far down costs a search in every scope above it, which the budget of the service counts.
#[test]
fn names_far_down_spend_the_budget() {
    let body = [
        asm::event("\\AAAA"),
        asm::scope(&long_path(64), &[asm::path("AAAA").repeat(400_000)]),
    ];
    let tables = parsed(&[asm::table("DSDT", 2, "FAR", &body)]);
    assert_eq!(Index::read(&tables).unwrap_err(), Fault::Limit);
}

/// A `_WDG` of a few bytes may say it is long: only the records its bytes start are kept.
#[test]
fn a_long_empty_wdg_is_cheap() {
    let wdg = asm::name("_WDG", asm::buffer_sized(asm::word(65_520), &[]));
    let devices: Vec<Aml> = (0..20_000usize)
        .map(|i| {
            let digit = |n: u32| char::from(b'A' + (i / 26usize.pow(n) % 26) as u8);
            let name: String = [digit(3), digit(2), digit(1), digit(0)].iter().collect();
            asm::device(&name, std::slice::from_ref(&wdg))
        })
        .collect();
    let tables = parsed(&[asm::table("DSDT", 2, "WDGS", &devices)]);
    let index = Index::read(&tables).unwrap();
    let start = std::time::Instant::now();
    // 65 million records if they were all kept.
    let found = raw::check(Ok(&index), &manifests()[0]);
    assert_eq!(found.code, KernelCode::NoGuid);
    assert!(start.elapsed().as_secs() < 30);
}

#[test]
fn a_path_has_at_most_64_segments() {
    let long = |count: usize| {
        let mut name = vec![b'\\', 0x2F, count as u8];
        name.extend(b"SEGM".repeat(count));
        let declared = asm::cat(&[asm::opcode(op::EVENT), name]);
        Index::read(&parsed(&[asm::table("DSDT", 2, "PATHS", &[declared])])).map(|i| i.nodes())
    };
    assert_eq!(long(64), Ok(65));
    assert_eq!(long(65), Err(Fault::Incomplete));
}

/// Hostile bytes end in an index or a fault, never in a panic, and an index that differs from the
/// reviewed one in a byte of what a manifest names is never `OK`.
#[test]
fn every_truncation_and_every_changed_byte_is_survived() {
    let manifests = manifests();
    let tables = Firmware::new().tables();
    let reviewed = parsed(&tables);
    let reviewed = Index::read(&reviewed).unwrap();
    let handler = reviewed.at(&absolute("\\_SB_.WMID.WMF1"));
    let raw::At::One(handler) = handler else {
        panic!("no handler");
    };
    let fan = &manifests[1];
    for (number, table) in tables.iter().enumerate() {
        let run = |bytes: Vec<u8>, inside: bool| {
            let mut changed = tables.clone();
            changed[number] = bytes;
            asm::fix_header(&mut changed[number]);
            let changed = parsed(&changed);
            let index = Index::read(&changed);
            let found = raw::check(index.as_ref().map_err(|f| *f), fan);
            assert!(!inside || found.code != KernelCode::Ok);
            for manifest in &manifests {
                raw::check(index.as_ref().map_err(|f| *f), manifest);
            }
        };
        for length in 36..table.len() {
            run(table[..length].to_vec(), number == 0);
        }
        let span = handler.span;
        for at in 36..table.len() {
            let inside = usize::from(span.table) == number
                && (span.start as usize..span.end as usize).contains(&at);
            for change in [0x01, 0x80, 0xFF] {
                let mut bytes = table.clone();
                bytes[at] ^= change;
                run(bytes, inside);
            }
        }
    }
}

/// The module's header is the known table: written again it is the same, and read line by line it
/// says the same in every field.
#[test]
fn the_sensors_module_and_the_service_know_the_same_getters() {
    use crate::fwtest::known::KERNEL;
    let text = fs::read_to_string(folder().join("lcs_known.h")).expect("lcs_known.h");
    assert!(text == kernel::c_header(KERNEL), "emit --kernel writes it");
    assert_eq!(read_header(&text, "lcs"), known_as_read(KERNEL));
    let test = fs::read_to_string(folder().join("tests/known_test.h")).expect("known_test.h");
    let manifests = manifests();
    assert_eq!(read_header(&test, "lct"), known_as_read(&manifests));
}

/// Every value of a manifest as text, one entry each.
fn known_as_read(manifests: &[Manifest]) -> Vec<Vec<String>> {
    let digest = |raw: &str| raw.to_owned();
    manifests
        .iter()
        .map(|m| {
            let mut all = vec![
                m.id.to_owned(),
                format!("LCS_IFACE_{}", m.interface.interface().name),
                m.device.to_owned(),
                m.uid.to_owned(),
                m.object.to_owned(),
            ];
            if let Wdg::Method { raw, buffers } = &m.wdg {
                all.extend(["LCS_WDG_METHOD".to_owned(), digest(raw)]);
                all.extend(buffers.iter().map(|b| (*b).to_owned()));
                all.push(buffers.len().to_string());
            } else {
                all.push("LCS_WDG_STATIC".to_owned());
            }
            all.extend([m.handler.to_owned(), digest(m.raw)]);
            for r in m.refs {
                let kind = format!("LCS_REF_{:?}", r.kind).to_uppercase();
                all.extend([r.scope, r.name, r.path].map(str::to_owned));
                all.extend([kind, digest(r.raw)]);
            }
            all.push(m.refs.len().to_string());
            for c in m.channels {
                let kind = match c.kind {
                    SensorKind::Fan => "LCS_FAN",
                    SensorKind::Temp => "LCS_TEMP",
                };
                let call = match c.key {
                    Key::Fan(7, Some(sub)) => format!("LCS_FAN7({sub})"),
                    Key::Fan(_, Some(sub)) => format!("LCS_FAN8({sub})"),
                    Key::Gz(m) => format!("LCS_GZ({m})"),
                    Key::Other(_, id) => format!("LCS_OTHER(0x{id:08X})"),
                    other => panic!("{other}"),
                };
                all.extend([kind.to_owned(), c.index.to_string(), c.label.to_owned()]);
                all.extend([call, c.mul.to_string(), c.div.to_string()]);
            }
            all.push(m.channels.len().to_string());
            if let Some(t) = &m.unusable_fan_test {
                all.extend([t.object, t.raw, t.data, t.data_raw].map(str::to_owned));
            }
            all
        })
        .collect()
}

/// The values of a generated header in the order of [`known_as_read`], read without the code that
/// wrote it.
fn read_header(text: &str, prefix: &str) -> Vec<Vec<String>> {
    // The initialiser that follows `name … = {`, without its braces.
    let block = |start: &str| -> Option<String> {
        let at = text.find(start)?;
        let open = at + text[at..].find("= {")? + 3;
        let close = open + text[open..].find("\n};")?;
        Some(text[open..close].to_owned())
    };
    // The values: strings as they are in C, sixteen bytes as one digest, anything else as written.
    let values = |block: &str| -> Vec<String> {
        let mut found = Vec::new();
        let mut bytes = String::new();
        let mut rest = block;
        while let Some(c) = rest.chars().next() {
            if c == '"' {
                let end = rest[1..].find('"').expect("a closing quote") + 1;
                found.push(rest[1..end].replace("\\\\", "\\"));
                rest = &rest[end + 1..];
                continue;
            }
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || "_.()&".contains(c)))
                .unwrap_or(rest.len());
            let word = &rest[..end.max(1)];
            if word.len() == 4 && word.starts_with("0x") {
                bytes.push_str(&word[2..]);
                if bytes.len() == 32 {
                    found.push(std::mem::take(&mut bytes));
                }
            } else if end > 0 && !word.starts_with('.') {
                found.push(word.to_owned());
            }
            rest = &rest[end.max(1)..];
        }
        assert!(bytes.is_empty(), "a digest of another length");
        found
    };
    let all = block(&format!("lcs_manifest {prefix}_manifests[]")).expect("the manifests");
    let mut read = Vec::new();
    for manifest in all.split("\n\t},").filter(|m| !m.trim().is_empty()) {
        let mut out = Vec::new();
        for value in values(manifest) {
            let part = value.trim_start_matches('&');
            if part.starts_with(&format!("{prefix}_")) {
                // An array of this manifest, not of another one.
                let id: &String = &out[0];
                let own = format!("{prefix}_{}_", id.replace('-', "_"));
                let rest = part.strip_prefix(&own).expect("an array of its own");
                assert!(["buffers", "refs", "ch", "ftd"].contains(&rest), "{part}");
                let array = block(&format!(" {part}[")).or_else(|| block(&format!(" {part} =")));
                out.extend(values(&array.expect("the array")));
            } else {
                out.push(value);
            }
        }
        read.push(out);
    }
    read
}

/// A conditional object here: the `Scope` may open the one of that name further up instead.
#[test]
fn nothing_far_below_a_doubtful_object_is_sure() {
    let body = |scope: Aml| {
        let deep = asm::device("DEEP", &[asm::name("XXXX", asm::one())]);
        let maybe = asm::if_(asm::zero(), &[asm::device("PARE", &[])]);
        let aaaa = asm::device("AAAA", &[maybe, scope]);
        parsed(&[asm::table(
            "DSDT",
            2,
            "SENSORS",
            &[asm::device("PARE", &[deep]), aaaa],
        )])
    };
    for (scope, sure) in [("PARE", false), ("^AAAA.PARE", true)] {
        let tables = body(asm::scope(scope, &[]));
        let index = Index::read(&tables).unwrap();
        let found = index.digest(&absolute("\\PARE.DEEP.XXXX"), RefKind::Name);
        assert_eq!(found.is_some(), sure, "{scope}");
    }
}

/// So it is enough that no object of a manifest, and no `_WDG`, is doubtful.
#[test]
fn every_scope_of_a_manifest_belongs_to_an_object_that_is_checked() {
    let test = manifests();
    for manifest in test.iter().chain(known::KERNEL) {
        let path = |text: &str| absolute(text);
        let above = |text: &str| path(text).split_last().unwrap().1.to_vec();
        assert_eq!(above(manifest.handler), path(manifest.device));
        for wanted in manifest.refs {
            let of_code = wanted.scope == manifest.handler
                || (manifest.refs.iter())
                    .any(|r| r.kind == RefKind::Method && r.path == wanted.scope);
            let holds_one = (manifest.refs.iter()).any(|r| above(r.path) == path(wanted.scope));
            assert!(of_code || holds_one, "{}: {}", manifest.id, wanted.scope);
        }
    }
}

#[test]
fn a_name_is_searched_as_the_interpreter_does() {
    let tables = parsed(&Firmware::new().tables());
    let index = Index::read(&tables).unwrap();
    let resolve = |scope: &str, name: &str| {
        let name = NameString::parse(name).unwrap();
        index
            .resolve(&absolute(scope), &name)
            .map(|p| path_text(&p))
    };
    let handler = "\\_SB_.WMID.WMO1";
    assert_eq!(resolve(handler, "READ").as_deref(), Some("\\_SB_.READ"));
    assert_eq!(
        resolve(handler, "LOCN").as_deref(),
        Some("\\_SB_.WMID.LOCN")
    );
    assert_eq!(
        resolve(handler, "^^EC0.SPD1").as_deref(),
        Some("\\_SB_.EC0_.SPD1")
    );
    // Not a single segment: no search.
    assert_eq!(resolve(handler, "EC0.SPD1"), None);
    assert_eq!(resolve(handler, "^^^^READ"), None);
    assert_eq!(resolve("\\_SB_.NONE", "READ"), None);
}
