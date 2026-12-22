//! Where each WMI GUID's handler is: the ACPI device that declares the GUID and its object id,
//! whose method `WM<object>` (or `WQ<object>` for a data block) is the handler.
//!
//! * **Live** (world-readable): each link in `/sys/bus/wmi/devices` is one WMI device of the
//!   kernel, named after its GUID: `<GUID>` and `<GUID>-N` for the others of the same GUID with
//!   the legacy names, `<GUID>-N` for every device without them. A device's GUID is its `guid`
//!   file (else the folder name's first 36 characters); a GUID of more than one device is
//!   duplicated: the kernel's GUID calls do not fail there, they use the first device with that
//!   GUID. Which handler that runs cannot be told, so every key of it is ambiguous. The ACPI
//!   path of the device is `firmware_node/path` of the first folder up the link's real path
//!   named `PNP0C14:*`, and the object id is `object_id` (an event has `notify_id` instead;
//!   `instance_count` is not read: every key calls instance 0). `firmware_node/uid` is read for
//!   the sensors module's check ([`super::kernel`]).
//!   The kernel has run every `_WDG`, methods included: when its WMI bus is there and lists
//!   devices, a GUID it does not list is not there, and one it lists without a device or an
//!   object id cannot be told.
//! * **Static**, for fake trees without a WMI bus and for the maintainer tool: the `_WDG` buffer
//!   of every device whose `_HID` or `_CID` is `PNP0C14`. Each record is 20 bytes: the GUID (its
//!   first three groups little-endian), the object id (two characters, or a notify id and a
//!   zero), the instance count and the flags (0x1 expensive, 0x2 a method, 0x4 a string input,
//!   0x8 an event). As the kernel reads it, the buffer is as long as the larger of its size and
//!   its bytes, and a part record at the end is left out. A `_WDG` that is a method (or is not
//!   one constant buffer, or whose device's ids are not constants) leaves the map unknown:
//!   without the live map every GUID is then ambiguous, since that `_WDG` may declare it too.
//!   The live map takes the flags from the static record of the same GUID and device, when
//!   there is one.
//!
//! The handler must be an exact child of the device in the merged namespace, in whichever table
//! (an SSDT may add it to the DSDT's device). Two devices may use the same object id: the device
//! is part of the lookup.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path as FsPath;

use crate::aml::namespace::{Path, Refusal};
use crate::aml::parse::{Kind, Operand, op};
use crate::aml::{NameString, Namespace, ObjKind, Resolved, Seg};
use crate::model::MapSource;
use crate::paths;
use crate::read::{Sysfs, read_trimmed};

/// The length of a `_WDG` record.
const RECORD: usize = 20;
/// The flag of a data block the kernel enables (`WC<object>`) around each read.
pub const WDG_EXPENSIVE: u8 = 0x1;
/// The flag of a method GUID in a `_WDG` record.
pub const WDG_METHOD: u8 = 0x2;
/// The flag of a method whose input the kernel passes as a string, not a buffer.
pub const WDG_STRING: u8 = 0x4;
/// The flag of an event GUID.
pub const WDG_EVENT: u8 = 0x8;
/// The prefix of the kernel's name of a WMI ACPI device.
const PNP0C14: &str = "PNP0C14:";

/// One GUID of the live map (or one given to the maintainer tool).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEntry {
    /// The two characters of `object_id`; `None` for an event GUID, or when it cannot be read.
    pub object: Option<String>,
    /// The ACPI path of the device; `None` when it was not found.
    pub device: Option<Path>,
    /// The `_UID` of that device, as the kernel gives it; `None` when it has none.
    pub uid: Option<String>,
    /// More than one WMI device has this GUID.
    pub duplicated: bool,
    /// The kernel lists it as an event (`notify_id`): it has no handler.
    pub event: bool,
}

/// The live map, by upper-case GUID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveMap {
    pub entries: BTreeMap<String, LiveEntry>,
    /// The kernel's WMI bus was read and lists devices: a GUID it does not list is not there.
    /// Never set by [`LiveMap::add`].
    pub bus: bool,
    /// Made by [`LiveMap::read`]: what it does not list is not live. A map of the maintainer tool,
    /// for tables of another machine, cannot say.
    pub machine: bool,
}

impl LiveMap {
    /// Reads `/sys/bus/wmi/devices` (world-readable files only).
    pub fn read(sysfs: &Sysfs) -> Self {
        let dir = sysfs.path(paths::WMI_DEVICES);
        let mut map = Self {
            machine: true,
            ..Self::default()
        };
        let Ok(entries) = fs::read_dir(&dir) else {
            return map;
        };
        // The bus lists each device as a link to it; anything else is not one of its devices.
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        // The devices of each GUID, in name order.
        let mut devices: BTreeMap<String, Vec<LiveEntry>> = BTreeMap::new();
        for name in names {
            let Some(named) = device_name(&name) else {
                continue;
            };
            let device = dir.join(&name);
            let guid = read_trimmed(&device.join("guid"))
                .map(|text| text.to_ascii_uppercase())
                .filter(|text| guid_bytes(text).is_some())
                .unwrap_or(named);
            let object = read_trimmed(&device.join("object_id")).filter(|id| is_object_id(id));
            let event = object.is_none() && device.join("notify_id").exists();
            let (path, uid) = acpi_device(&device).unwrap_or_default();
            devices.entry(guid).or_default().push(LiveEntry {
                object,
                device: path,
                uid,
                duplicated: false,
                event,
            });
        }
        map.bus = !devices.is_empty();
        for (guid, found) in devices {
            let duplicated = found.len() > 1;
            let mut entry = found.into_iter().next().expect("one device at least");
            entry.duplicated = duplicated;
            map.entries.insert(guid, entry);
        }
        map
    }

    /// Adds `GUID=OBJ@\_SB.DEV` (the maintainer tool's `--wmi-device`).
    pub fn add(&mut self, text: &str) -> Result<(), String> {
        let (guid, rest) = text
            .split_once('=')
            .ok_or_else(|| format!("{text:?}: not GUID=OBJ@\\_SB.DEV"))?;
        let (object, device) = rest
            .split_once('@')
            .ok_or_else(|| format!("{text:?}: not GUID=OBJ@\\_SB.DEV"))?;
        let guid = guid.to_ascii_uppercase();
        if guid_bytes(&guid).is_none() {
            return Err(format!("{guid:?} is not a GUID"));
        }
        if !is_object_id(object) {
            return Err(format!("{object:?} is not an object id"));
        }
        let device = NameString::parse(device)
            .filter(|name| name.root)
            .and_then(|name| name.absolute(&[]))
            .ok_or_else(|| format!("{device:?} is not an absolute ACPI path"))?;
        self.entries.insert(
            guid,
            LiveEntry {
                object: Some(object.to_owned()),
                device: Some(device),
                uid: None,
                duplicated: false,
                event: false,
            },
        );
        Ok(())
    }
}

/// The GUID of a device folder's name (upper case): `<GUID>` or `<GUID>-N`.
fn device_name(name: &str) -> Option<String> {
    let guid = name.get(..36)?;
    guid_bytes(guid)?;
    let rest = &name[36..];
    match rest.strip_prefix('-') {
        None if rest.is_empty() => {}
        Some(n) if !n.is_empty() && n.len() <= 3 && n.bytes().all(|c| c.is_ascii_digit()) => {}
        _ => return None,
    }
    Some(guid.to_ascii_uppercase())
}

/// Two characters `[0-9A-Z]`.
pub fn is_object_id(text: &str) -> bool {
    text.len() == 2
        && text
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// The ACPI path of the PNP0C14 device above a WMI device: `firmware_node/path` of the first
/// folder named `PNP0C14:*` up the real path of `device`, and `firmware_node/uid` there.
fn acpi_device(device: &FsPath) -> Option<(Option<Path>, Option<String>)> {
    let real = fs::canonicalize(device).ok()?;
    let parent = real.ancestors().skip(1).find(|dir| {
        dir.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(PNP0C14))
    })?;
    let node = parent.join("firmware_node");
    let path = read_trimmed(&node.join("path")).and_then(|text| {
        NameString::parse(&text)
            .filter(|name| name.root && !name.segs.is_empty())
            .and_then(|name| name.absolute(&[]))
    });
    Some((path, read_trimmed(&node.join("uid"))))
}

/// The 16 bytes of a GUID as `_WDG` stores them: the first three groups little-endian.
pub fn guid_bytes(text: &str) -> Option<[u8; 16]> {
    let groups: Vec<&str> = text.split('-').collect();
    let lengths = [8, 4, 4, 4, 12];
    if groups.len() != 5
        || groups
            .iter()
            .zip(lengths)
            .any(|(g, len)| g.len() != len || !g.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    let hex: String = groups.concat();
    let mut bytes = [0u8; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    bytes[0..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    Some(bytes)
}

/// The text of a GUID from its `_WDG` bytes, upper case.
pub fn guid_text(bytes: &[u8; 16]) -> String {
    let mut b = *bytes;
    b[0..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// The compressed EISA id (`PNP0C14`) as AML holds it.
pub fn eisa_id(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    if bytes.len() != 7 || !bytes[..3].iter().all(u8::is_ascii_uppercase) {
        return None;
    }
    let letters = bytes[..3]
        .iter()
        .fold(0u32, |id, c| (id << 5) | u32::from(c - 0x40));
    let product = u32::from_str_radix(std::str::from_utf8(&bytes[3..]).ok()?, 16).ok()?;
    Some(((letters << 16) | product).swap_bytes())
}

/// One record of a static `_WDG`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub guid: String,
    pub object: [u8; 2],
    pub instances: u8,
    pub flags: u8,
    /// The device that declares it.
    pub device: Path,
}

impl Record {
    /// The object id, for a method or a data block (an event has a notify id instead).
    pub fn object_id(&self) -> Option<String> {
        let text = std::str::from_utf8(&self.object).ok()?;
        (self.flags & WDG_EVENT == 0 && is_object_id(text)).then(|| text.to_owned())
    }
}

/// What the tables' `_WDG` buffers declare.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StaticMap {
    pub records: Vec<Record>,
    /// Devices whose `_WDG` is a method, conditional, or not one constant buffer, or whose ids
    /// are not constants.
    pub dynamic: Vec<Path>,
}

impl StaticMap {
    pub fn read(ns: &Namespace) -> Self {
        let mut map = Self::default();
        let wdg = Seg(*b"_WDG");
        for object in ns.objects() {
            if object.path.last() != Some(&wdg) || object.span.is_none() {
                continue;
            }
            let device = object.path[..object.path.len() - 1].to_vec();
            if map.dynamic.contains(&device) || map.records.iter().any(|r| r.device == device) {
                continue;
            }
            match wmi_device(ns, &device) {
                Some(true) => {}
                Some(false) => continue,
                // A device whose ids are not constants may be a WMI device.
                None => {
                    map.dynamic.push(device);
                    continue;
                }
            }
            match records(ns, &device) {
                Some(records) => map.records.extend(records),
                None => map.dynamic.push(device),
            }
        }
        map
    }
}

/// Whether the device at `path` is a WMI device, as the kernel binds one: its `_HID` or its
/// `_CID` is the constant `PNP0C14` (an EISA id or a string; `_CID` may be a package of them).
/// `None` when an id is there but not one constant defined once, unconditionally.
fn wmi_device(ns: &Namespace, device: &[Seg]) -> Option<bool> {
    let hid = pnp_id(ns, device, *b"_HID")?;
    let cid = pnp_id(ns, device, *b"_CID")?;
    Some(hid == Some(true) || cid == Some(true))
}

/// Whether the id `seg` of `device` is `PNP0C14`: `Some(None)` when there is no such id,
/// `None` when it cannot be told.
fn pnp_id(ns: &Namespace, device: &[Seg], seg: [u8; 4]) -> Option<Option<bool>> {
    let mut path = device.to_vec();
    path.push(Seg(seg));
    let found = ns.lookup(&path);
    if found == Resolved::Unresolved {
        return Some(None);
    }
    match ns.definite(found) {
        // Bytes elsewhere could not be read: the handlers say so; the id itself is read.
        Ok(_) | Err(Refusal::Incomplete) => {}
        Err(_) => return None,
    }
    let Resolved::Object(id) = found else {
        return None;
    };
    let ObjKind::Name(data) = &ns.object(id).kind else {
        return None;
    };
    let is_wmi = |kind: &Kind| match kind {
        Kind::Int { value, .. } => Some(Some(*value) == eisa_id("PNP0C14").map(u64::from)),
        Kind::String(text) => Some(text == b"PNP0C14"),
        _ => None,
    };
    match &data.kind {
        Kind::Op(op::PACKAGE, operands) if &seg == b"_CID" => {
            let mut any = false;
            for operand in operands {
                match operand {
                    Operand::Byte(_) => {}
                    Operand::Terms(elements) => {
                        for element in elements {
                            any |= is_wmi(&element.kind)?;
                        }
                    }
                    _ => return None,
                }
            }
            Some(Some(any))
        }
        kind => is_wmi(kind).map(Some),
    }
}

/// The records of the `_WDG` of `device`, or `None` when it is not one constant buffer defined
/// once, unconditionally. As the kernel reads it (through ACPICA): a buffer is as long as the
/// larger of its size and its bytes, zero-filled, and a part record at its end is left out.
fn records(ns: &Namespace, device: &[Seg]) -> Option<Vec<Record>> {
    let mut path = device.to_vec();
    path.push(Seg(*b"_WDG"));
    let found = ns.lookup(&path);
    match ns.definite(found) {
        // Bytes elsewhere could not be read: the handlers say so; the buffer itself is read.
        Ok(_) | Err(Refusal::Incomplete) => {}
        Err(_) => return None,
    }
    let Resolved::Object(id) = found else {
        return None;
    };
    let ObjKind::Name(data) = &ns.object(id).kind else {
        return None;
    };
    let Kind::Op(op::BUFFER, operands) = &data.kind else {
        return None;
    };
    let size = match operands.first() {
        Some(Operand::Node(node)) => node.int()?,
        _ => return None,
    };
    let initial: &[u8] = match operands.get(1) {
        Some(Operand::Bytes(bytes)) => bytes,
        None => &[],
        Some(_) => return None,
    };
    // A size beyond any table is not a buffer the firmware could hold.
    let len = usize::try_from(size).ok()?.max(initial.len());
    if len > MAX_WDG {
        return None;
    }
    let mut bytes = initial.to_vec();
    bytes.resize(len, 0);
    Some(
        bytes
            .as_chunks::<RECORD>()
            .0
            .iter()
            .map(|record| Record {
                guid: guid_text(record[..16].try_into().expect("16 bytes")),
                object: [record[16], record[17]],
                instances: record[18],
                flags: record[19],
                device: device.to_vec(),
            })
            .collect(),
    )
}

/// The largest `_WDG` decoded: far more records than any firmware declares.
const MAX_WDG: usize = 0x1_0000;

/// Where one GUID's handler is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    /// Not declared.
    Missing,
    /// Declared more than once, or the map cannot say.
    Ambiguous {
        duplicated: bool,
    },
    Found(Place),
}

/// The device and object id of a GUID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub device: Path,
    pub object: String,
    pub source: MapSource,
    /// The `_WDG` flags of the GUID on this device, when a static record says.
    pub flags: Option<u8>,
}

impl Place {
    /// A method GUID (else a data block or an event), as far as the flags say.
    pub fn method(&self) -> Option<bool> {
        self.flags.map(|flags| flags & WDG_METHOD != 0)
    }
}

/// Finds `guid` (upper case) in the live map, else in the static one.
pub fn locate(guid: &str, live: &LiveMap, statics: &StaticMap) -> (Location, Option<Place>) {
    let found: Vec<&Record> = statics.records.iter().filter(|r| r.guid == guid).collect();
    let static_first = found.first().and_then(|record| static_place(record));
    match live.entries.get(guid) {
        Some(entry) => {
            let place = match (&entry.device, &entry.object) {
                (Some(device), Some(object)) => {
                    let record = found.iter().find(|record| record.device == *device);
                    Some(Place {
                        device: device.clone(),
                        object: object.clone(),
                        // Without a static record of it, the flags are not known.
                        source: if record.is_some() {
                            MapSource::Live
                        } else {
                            MapSource::MethodLiveOnly
                        },
                        flags: record.map(|record| record.flags),
                    })
                }
                _ => None,
            };
            if entry.duplicated {
                return (
                    Location::Ambiguous { duplicated: true },
                    place.or(static_first),
                );
            }
            if entry.event {
                // An event has no handler: nothing calls this GUID.
                return (Location::Missing, None);
            }
            match place {
                Some(place) => return (Location::Found(place.clone()), Some(place)),
                // The kernel lists it, but where cannot be read.
                None if live.bus => {
                    return (Location::Ambiguous { duplicated: false }, static_first);
                }
                // A partial map of the maintainer's: the static map may say.
                None => {}
            }
        }
        // The kernel ran every `_WDG`: what it does not list is not there.
        None if live.bus => return (Location::Missing, None),
        None => {}
    }
    match found.len() {
        0 if statics.dynamic.is_empty() => (Location::Missing, None),
        0 => (Location::Ambiguous { duplicated: false }, None),
        1 if statics.dynamic.is_empty() => match static_first.clone() {
            Some(found) => (Location::Found(found), static_first),
            // An event GUID has no handler.
            None => (Location::Missing, None),
        },
        1 => (Location::Ambiguous { duplicated: false }, static_first),
        _ => (Location::Ambiguous { duplicated: true }, static_first),
    }
}

fn static_place(record: &Record) -> Option<Place> {
    Some(Place {
        device: record.device.clone(),
        object: record.object_id()?,
        source: MapSource::Static,
        flags: Some(record.flags),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_go_to_wdg_bytes_and_back() {
        let guid = "92549549-4BDE-4F06-AC04-CE8BF898DBAA";
        let bytes = guid_bytes(guid).unwrap();
        assert_eq!(
            bytes,
            [
                0x49, 0x95, 0x54, 0x92, 0xDE, 0x4B, 0x06, 0x4F, 0xAC, 0x04, 0xCE, 0x8B, 0xF8, 0x98,
                0xDB, 0xAA
            ]
        );
        assert_eq!(guid_text(&bytes), guid);
        assert_eq!(
            guid_text(&guid_bytes(&guid.to_ascii_lowercase()).unwrap()),
            guid
        );
        for bad in [
            "",
            "92549549-4BDE-4F06-AC04",
            "92549549-4BDE-4F06-AC04-CE8BF898DBAZ",
        ] {
            assert_eq!(guid_bytes(bad), None, "{bad}");
        }
    }

    #[test]
    fn eisa_ids_are_compressed_as_acpi_says() {
        assert_eq!(eisa_id("PNP0C14"), Some(0x140C_D041));
        assert_eq!(eisa_id("PNP0C09"), Some(0x090C_D041));
        assert_eq!(eisa_id("pnp0c14"), None);
        assert_eq!(eisa_id("PNP0C1"), None);
    }

    #[test]
    fn device_names_are_a_guid_and_maybe_a_number() {
        let guid = "887B54E3-DDDC-4B2C-8B88-68A26A8835D0";
        assert_eq!(device_name(guid), Some(guid.to_owned()));
        assert_eq!(device_name(&format!("{guid}-1")), Some(guid.to_owned()));
        assert_eq!(device_name(&format!("{guid}-12")), Some(guid.to_owned()));
        assert_eq!(
            device_name(&guid.to_ascii_lowercase()),
            Some(guid.to_owned())
        );
        for bad in [
            "",
            "foo",
            &format!("{guid}-"),
            &format!("{guid}-x"),
            &format!("{guid}x"),
        ] {
            assert_eq!(device_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_maintainer_map_takes_guid_object_and_device() {
        let mut map = LiveMap::default();
        map.add("dc2a8805-3a8c-41ba-a6f7-092e0089cd3b=B5@\\_SB.GZFD")
            .unwrap();
        let entry = &map.entries["DC2A8805-3A8C-41BA-A6F7-092E0089CD3B"];
        assert_eq!(entry.object.as_deref(), Some("B5"));
        let device: Vec<String> = entry
            .device
            .as_ref()
            .unwrap()
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(device, ["_SB_", "GZFD"]);
        for bad in [
            "DC2A8805-3A8C-41BA-A6F7-092E0089CD3B",
            "DC2A8805-3A8C-41BA-A6F7-092E0089CD3B=B5",
            "DC2A8805-3A8C-41BA-A6F7-092E0089CD3B=b5@\\_SB.GZFD",
            "DC2A8805-3A8C-41BA-A6F7-092E0089CD3B=B5@GZFD",
            "nope=B5@\\_SB.GZFD",
        ] {
            assert!(map.clone().add(bad).is_err(), "{bad}");
        }
    }
}
