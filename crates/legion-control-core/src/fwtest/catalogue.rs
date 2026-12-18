//! The function catalogue: which firmware calls make up each function Legion Control knows, the
//! WMI interface each call goes to, and the input of each call.
//!
//! A function has one or more paths, one per family of firmware (G0 GameZone only, G1 the fan
//! methods, G2 "Other"); a path is the set of keys that must all be there. A key is one call: the
//! interface, the method id, and the input bytes the caller sends (the input of the getters is
//! exactly what `legion_control_wmi` or the mainline drivers send). A setter is checked without
//! an input (`Symbolic`): every arm it may reach. Stage 1 never calls a setter and the known
//! table has no setter rows, so a setter is reported with its path but never needed by it.
//! Nothing here says that a call is safe; that is computed for each machine from its code
//! ([`super::verdict`]).
//!
//! The calls that are never made ([`AVOID_ONLY`]) are analysed and reported too, so that the
//! known table can list their code as `Avoid`; no path needs them.

use std::fmt;

use crate::ids;
use crate::model::{FirmwareFunction, Generation};

use super::known::{Class, Key, Known, Unit};

/// A WMI interface: a GUID and whether it is a method or a data block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    pub name: &'static str,
    pub guid: &'static str,
    /// A data block, read through `WQ<object>`; else methods, through `WM<object>`.
    pub block: bool,
}

pub const GZ: Interface = Interface {
    name: "GZ",
    guid: ids::WMI_GAMEZONE,
    block: false,
};
pub const FAN: Interface = Interface {
    name: "FAN",
    guid: ids::WMI_FAN,
    block: false,
};
pub const OTHER: Interface = Interface {
    name: "OTHER",
    guid: ids::WMI_OTHER,
    block: false,
};
pub const CPU: Interface = Interface {
    name: "CPU",
    guid: ids::WMI_CPU,
    block: false,
};
pub const GPU: Interface = Interface {
    name: "GPU",
    guid: ids::WMI_GPU,
    block: false,
};
pub const FAN_TABLE: Interface = Interface {
    name: "FT",
    guid: ids::WMI_FAN_TABLE,
    block: true,
};
pub const CD00: Interface = Interface {
    name: "CD00",
    guid: ids::WMI_CD00,
    block: true,
};
pub const CD01: Interface = Interface {
    name: "CD01",
    guid: ids::WMI_CD01,
    block: true,
};
pub const FAN_TEST_DATA: Interface = Interface {
    name: "FAN-TEST-DATA",
    guid: ids::WMI_FAN_TEST_DATA,
    block: true,
};

/// Every interface the report lists.
pub const INTERFACES: [Interface; 9] = [
    GZ,
    FAN,
    OTHER,
    CPU,
    GPU,
    FAN_TABLE,
    CD00,
    CD01,
    FAN_TEST_DATA,
];

/// The method id of "Other" that reads a feature value.
pub const OTHER_GET: u8 = 17;
/// The method id of "Other" that writes a feature value; its key (`OTHER.18`) is checked without
/// an input, for every feature id at once.
pub const OTHER_SET: u8 = 18;

/// The setters of the catalogue, checked without an input. Every other key is a getter.
const SETTERS: &[Key] = &[
    Key::Gz(22),
    Key::Gz(25),
    Key::Gz(42),
    Key::Gz(51),
    Key::Fan(2, None),
    Key::Fan(6, None),
    Key::Cpu(4),
    Key::Cpu(6),
    Key::Cpu(9),
    Key::Cpu(11),
    Key::Cpu(17),
    Key::Gpu(4),
    Key::Gpu(6),
    Key::Gpu(9),
    Key::Other(OTHER_SET, 0),
];

/// Calls that are never made, analysed so that the known table can list their code as `Avoid`
/// (and only so): the feature ids of "Other" that write the EC or whose code is unsafe on some
/// firmware, GameZone 54 and 64, and every write of "Other".
pub const AVOID_ONLY: &[Key] = &[
    Key::Other(OTHER_GET, 0x0208_0000),
    Key::Other(OTHER_GET, 0x0001_0000),
    Key::Other(OTHER_GET, 0x000F_0000),
    Key::Gz(54),
    Key::Gz(64),
    Key::Other(OTHER_SET, 0),
];

/// A set of keys that must all be there for a function on one family of firmware.
#[derive(Clone, Copy, Debug)]
pub struct Path {
    pub generation: Generation,
    pub keys: &'static [Key],
    /// Keys that are tested and reported, but not needed: a third fan, and the setters.
    pub optional: &'static [Key],
}

const fn path(generation: Generation, keys: &'static [Key]) -> Path {
    Path {
        generation,
        keys,
        optional: &[],
    }
}

/// A path whose setters (`optional`) are reported but not needed.
const fn with_setters(
    generation: Generation,
    keys: &'static [Key],
    setters: &'static [Key],
) -> Path {
    Path {
        generation,
        keys,
        optional: setters,
    }
}

/// One function and its paths.
#[derive(Clone, Copy, Debug)]
pub struct Function {
    pub function: FirmwareFunction,
    /// None: not a firmware function here.
    pub paths: &'static [Path],
}

/// The catalogue. The order of the functions and of their keys is the order of the report.
pub const CATALOGUE: &[Function] = &[
    Function {
        function: FirmwareFunction::FanRpm,
        paths: &[
            path(
                Generation::G1,
                &[Key::Fan(7, Some(0)), Key::Fan(7, Some(1))],
            ),
            Path {
                generation: Generation::G2,
                keys: &[
                    Key::Other(OTHER_GET, 0x0403_0001),
                    Key::Other(OTHER_GET, 0x0403_0002),
                ],
                optional: &[Key::Other(OTHER_GET, 0x0403_0004)],
            },
            path(Generation::G0, &[Key::Gz(8), Key::Gz(9)]),
        ],
    },
    Function {
        function: FirmwareFunction::EcTemp,
        paths: &[
            path(
                Generation::G1,
                &[Key::Fan(8, Some(3)), Key::Fan(8, Some(4))],
            ),
            path(
                Generation::G2,
                &[
                    Key::Other(OTHER_GET, 0x0504_0000),
                    Key::Other(OTHER_GET, 0x0505_0000),
                ],
            ),
            path(Generation::G0, &[Key::Gz(18), Key::Gz(19)]),
        ],
    },
    Function {
        function: FirmwareFunction::ModeReadout,
        paths: &[path(Generation::G0, &[Key::Gz(45), Key::Gz(55)])],
    },
    Function {
        function: FirmwareFunction::AdapterReadout,
        paths: &[path(Generation::G0, &[Key::Gz(47), Key::Gz(62)])],
    },
    Function {
        function: FirmwareFunction::FanCurve,
        paths: &[with_setters(
            Generation::G1,
            &[Key::Fan(5, None), Key::Block(ids::WMI_FAN_TABLE)],
            &[Key::Fan(6, None)],
        )],
    },
    Function {
        function: FirmwareFunction::FanMax,
        paths: &[
            with_setters(Generation::G1, &[Key::Fan(1, None)], &[Key::Fan(2, None)]),
            path(Generation::G2, &[Key::Other(OTHER_GET, 0x0402_0000)]),
        ],
    },
    Function {
        function: FirmwareFunction::Overdrive,
        paths: &[with_setters(
            Generation::G0,
            &[Key::Gz(49), Key::Gz(50)],
            &[Key::Gz(51)],
        )],
    },
    Function {
        function: FirmwareFunction::SuperKeyLock,
        paths: &[with_setters(Generation::G0, &[Key::Gz(23)], &[Key::Gz(22)])],
    },
    Function {
        function: FirmwareFunction::TouchpadLock,
        paths: &[with_setters(Generation::G0, &[Key::Gz(26)], &[Key::Gz(25)])],
    },
    Function {
        function: FirmwareFunction::CustomLimits,
        paths: &[
            with_setters(
                Generation::G1,
                &[Key::Cpu(3), Key::Cpu(5), Key::Cpu(8), Key::Cpu(10)],
                &[
                    Key::Cpu(4),
                    Key::Cpu(6),
                    Key::Cpu(9),
                    Key::Cpu(11),
                    Key::Cpu(17),
                ],
            ),
            // The CPU limits of "Other" in mode 0: short-term, long-term, peak, temperature.
            path(
                Generation::G2,
                &[
                    Key::Other(OTHER_GET, 0x0101_0000),
                    Key::Other(OTHER_GET, 0x0102_0000),
                    Key::Other(OTHER_GET, 0x0103_0000),
                    Key::Other(OTHER_GET, 0x0104_0000),
                ],
            ),
        ],
    },
    Function {
        function: FirmwareFunction::GpuLimits,
        paths: &[
            with_setters(
                Generation::G1,
                &[Key::Gpu(3), Key::Gpu(5), Key::Gpu(8)],
                &[Key::Gpu(4), Key::Gpu(6), Key::Gpu(9)],
            ),
            path(
                Generation::G2,
                &[
                    Key::Other(OTHER_GET, 0x0201_0000),
                    Key::Other(OTHER_GET, 0x0202_0000),
                    Key::Other(OTHER_GET, 0x0203_0000),
                ],
            ),
        ],
    },
    Function {
        function: FirmwareFunction::Mux,
        paths: &[with_setters(
            Generation::G0,
            &[Key::Gz(40), Key::Gz(41)],
            &[Key::Gz(42)],
        )],
    },
    Function {
        function: FirmwareFunction::OcTable,
        paths: &[path(Generation::G0, &[Key::Gz(4)])],
    },
    Function {
        function: FirmwareFunction::IgpuOnly,
        paths: &[],
    },
    Function {
        function: FirmwareFunction::HybridAuto,
        paths: &[],
    },
];

impl Key {
    /// The interface the call goes to.
    pub fn interface(&self) -> Option<Interface> {
        match self {
            Self::Gz(_) => Some(GZ),
            Self::Fan(..) => Some(FAN),
            Self::Other(..) => Some(OTHER),
            Self::Cpu(_) => Some(CPU),
            Self::Gpu(_) => Some(GPU),
            Self::Block(guid) => INTERFACES
                .iter()
                .find(|interface| interface.block && interface.guid == *guid)
                .copied(),
        }
    }

    /// The method id (0 for a data block, whose handler takes only the instance).
    pub fn method(&self) -> u8 {
        match *self {
            Self::Gz(m) | Self::Fan(m, _) | Self::Other(m, _) | Self::Cpu(m) | Self::Gpu(m) => m,
            Self::Block(_) => 0,
        }
    }

    pub fn is_setter(&self) -> bool {
        SETTERS.contains(self)
    }

    /// The input the caller sends, or `None` for a setter, checked without one:
    /// * `FAN.7`, `FAN.8`: the one byte `{sub}`;
    /// * the other fan getters: four zero bytes;
    /// * GameZone, CPU and GPU getters: `le32(0)`, as `legion_control_wmi` sends;
    /// * `OTHER.17.<id>`: `le32(id) ‖ le32(0)`, as the mainline driver sends;
    /// * a data block: nothing (its handler gets only the instance).
    pub fn input(&self) -> Option<Vec<u8>> {
        if self.is_setter() {
            return None;
        }
        Some(match *self {
            Self::Fan(_, Some(sub)) => vec![sub],
            Self::Fan(_, None) => vec![0; 4],
            Self::Gz(_) | Self::Cpu(_) | Self::Gpu(_) => 0u32.to_le_bytes().to_vec(),
            Self::Other(_, id) => {
                let mut bytes = id.to_le_bytes().to_vec();
                bytes.extend(0u32.to_le_bytes());
                bytes
            }
            Self::Block(_) => Vec::new(),
        })
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gz(m) => write!(f, "GZ.{m}"),
            Self::Fan(m, None) => write!(f, "FAN.{m}"),
            Self::Fan(m, Some(sub)) => write!(f, "FAN.{m}.{sub}"),
            // A setter of "Other" is checked for every feature id at once.
            Self::Other(m, _) if self.is_setter() => write!(f, "OTHER.{m}"),
            Self::Other(m, id) => write!(f, "OTHER.{m}.{id:08X}"),
            Self::Cpu(m) => write!(f, "CPU.{m}"),
            Self::Gpu(m) => write!(f, "GPU.{m}"),
            Self::Block(guid) => write!(f, "BLOCK.{guid}"),
        }
    }
}

/// Every key of the catalogue once, in the order of the report: those of the paths, then the
/// calls that are never made.
pub fn keys() -> Vec<Key> {
    let mut keys: Vec<Key> = Vec::new();
    for function in CATALOGUE {
        for path in function.paths {
            for key in path.keys.iter().chain(path.optional) {
                if !keys.contains(key) {
                    keys.push(*key);
                }
            }
        }
    }
    for key in AVOID_ONLY {
        if !keys.contains(key) {
            keys.push(*key);
        }
    }
    keys
}

/// Whether `rows` keep the rules of the known table (the test `known_table_keeps_its_rules`, and
/// `firmware-facts emit` before it writes them): every path is 32 lowercase hex digits; a key and
/// path once; an implementation id `[a-z][a-z0-9-]{0,23}` with no machine type in it; every key
/// in the catalogue; a getter only for a key that is not a setter and is called (not in
/// [`AVOID_ONLY`]), with a non-zero scale and the unit of its function ([`getter_unit`]); no
/// `Setter` row in stage 1.
pub fn check_known(rows: &[Known]) -> Result<(), String> {
    let catalogue = keys();
    for (index, row) in rows.iter().enumerate() {
        let at = || format!("row {index} ({} {})", row.key, row.path);
        let hex = row.path.len() == 32
            && row
                .path
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        if !hex {
            return Err(format!("{}: the path is not 32 lowercase hex digits", at()));
        }
        if rows[..index]
            .iter()
            .any(|other| other.key == row.key && other.path == row.path)
        {
            return Err(format!("{}: listed twice", at()));
        }
        if !is_implementation(row.implementation) {
            return Err(format!(
                "{}: the implementation {:?} is not an id like g1-fan-a",
                at(),
                row.implementation
            ));
        }
        if !catalogue.contains(&row.key) {
            return Err(format!("{}: the key is not in the catalogue", at()));
        }
        match row.class {
            Class::Getter { unit, mul, div, .. } => {
                if row.key.is_setter() {
                    return Err(format!("{}: a setter cannot be a getter", at()));
                }
                if AVOID_ONLY.contains(&row.key) {
                    return Err(format!("{}: a call never made takes only avoid rows", at()));
                }
                if mul == 0 || div == 0 {
                    return Err(format!("{}: a scale of 0", at()));
                }
                let fits = match getter_unit(&row.key) {
                    Some(want) => unit == want,
                    None => !matches!(unit, Unit::Rpm | Unit::Celsius),
                };
                if !fits {
                    return Err(format!("{}: the unit {unit:?} is not its function's", at()));
                }
            }
            Class::Avoid(_) => {}
            Class::Setter => return Err(format!("{}: no setter rows in stage 1", at())),
        }
    }
    Ok(())
}

/// The unit a getter of `key` must have: RPM for a key of fan-rpm, °C for a key of ec-temp. `None`
/// for the other keys, whose getters may be neither.
pub fn getter_unit(key: &Key) -> Option<Unit> {
    CATALOGUE.iter().find_map(|function| {
        let unit = match function.function {
            FirmwareFunction::FanRpm => Unit::Rpm,
            FirmwareFunction::EcTemp => Unit::Celsius,
            _ => return None,
        };
        let mut keys = function
            .paths
            .iter()
            .flat_map(|path| path.keys.iter().chain(path.optional));
        keys.any(|k| k == key).then_some(unit)
    })
}

/// `[a-z][a-z0-9-]{0,23}`, and nothing that looks like a machine type (`[0-9]{2}[0-9A-Z]{2}`, in
/// any case).
pub fn is_implementation(id: &str) -> bool {
    let bytes = id.as_bytes();
    let shape = !bytes.is_empty()
        && bytes.len() <= 24
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
    let machine_type = bytes.windows(4).any(|w| {
        w[0].is_ascii_digit()
            && w[1].is_ascii_digit()
            && w[2..].iter().all(|c| c.is_ascii_alphanumeric())
    });
    shape && !machine_type
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_an_interface_and_an_input_of_its_shape() {
        for key in keys() {
            let interface = key.interface().unwrap_or_else(|| panic!("{key}"));
            assert!(INTERFACES.contains(&interface), "{key}");
            let input = key.input();
            match key {
                Key::Fan(7 | 8, Some(sub)) => assert_eq!(input, Some(vec![sub]), "{key}"),
                Key::Other(OTHER_GET, id) => {
                    let mut bytes = id.to_le_bytes().to_vec();
                    bytes.extend([0; 4]);
                    assert_eq!(input, Some(bytes), "{key}");
                }
                Key::Block(_) => assert_eq!(input, Some(Vec::new()), "{key}"),
                _ if key.is_setter() => assert_eq!(input, None, "{key}"),
                _ => assert_eq!(input.map(|i| i.len()), Some(4), "{key}"),
            }
        }
        // The getters of the 82RG module's allowlist are getters here too.
        for m in [4, 23, 26, 40, 41, 45, 47, 49, 50, 55] {
            assert!(!Key::Gz(m).is_setter(), "GZ.{m}");
        }
    }

    #[test]
    fn keys_are_written_as_the_report_writes_them() {
        let text: Vec<String> = [
            Key::Gz(45),
            Key::Fan(7, Some(1)),
            Key::Fan(6, None),
            Key::Other(17, 0x0403_0001),
            Key::Other(OTHER_SET, 0),
            Key::Cpu(3),
            Key::Gpu(9),
            Key::Block(ids::WMI_FAN_TABLE),
        ]
        .iter()
        .map(Key::to_string)
        .collect();
        assert_eq!(
            text,
            [
                "GZ.45",
                "FAN.7.1",
                "FAN.6",
                "OTHER.17.04030001",
                "OTHER.18",
                "CPU.3",
                "GPU.9",
                "BLOCK.87FB2A6D-D802-48E7-9208-4576C5F5C8D8",
            ]
        );
    }

    #[test]
    fn the_catalogue_lists_every_function_once() {
        let mut seen = Vec::new();
        for function in CATALOGUE {
            assert!(
                !seen.contains(&function.function),
                "{:?}",
                function.function
            );
            seen.push(function.function);
            for path in function.paths {
                assert!(!path.keys.is_empty());
                let all: Vec<&Key> = path.keys.iter().chain(path.optional).collect();
                for (i, key) in all.iter().enumerate() {
                    assert!(!all[..i].contains(key), "{key} twice in a path");
                }
            }
        }
        assert_eq!(seen.len(), 15);
        assert!(!seen.contains(&FirmwareFunction::Unknown));
    }

    #[test]
    fn a_path_never_needs_a_setter_or_a_call_never_made() {
        for function in CATALOGUE {
            for path in function.paths {
                assert!(path.keys.iter().any(|key| !key.is_setter()));
                for key in path.keys {
                    assert!(!key.is_setter(), "{key} needed by {:?}", function.function);
                    assert!(!AVOID_ONLY.contains(key), "{key}");
                }
            }
        }
        let all = keys();
        for key in AVOID_ONLY {
            assert!(all.contains(key), "{key}");
        }
        for (i, key) in all.iter().enumerate() {
            assert!(!all[..i].contains(key), "{key} twice");
            assert!(
                !all[..i]
                    .iter()
                    .any(|other| other.to_string() == key.to_string())
            );
        }
    }

    #[test]
    fn implementation_ids_carry_no_machine_type() {
        for good in ["g1-fan-a", "g2-temp", "x", "g0-gz-fan-b2"] {
            assert!(is_implementation(good), "{good}");
        }
        for bad in [
            "",
            "G1-fan",
            "1fan",
            "g1_fan",
            "g1-82rg",
            "fan-83kyb",
            "g1-fan-aaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(!is_implementation(bad), "{bad}");
        }
    }
}
