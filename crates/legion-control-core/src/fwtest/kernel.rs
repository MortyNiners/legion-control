//! What the sensors module (`legion_control_sensors`) would make of this firmware, and what a
//! manifest of it needs.
//!
//! The module reads fan speeds and temperatures only where the firmware's bytes are those of a
//! reviewed [`Manifest`]. This file says beforehand what it would answer, so that the app offers
//! it only where it will show something ([`KernelFacts`]):
//! * the codes come from the tables, by the module's own rules ([`raw::check`]), and then from
//!   the kernel's WMI devices ([`live`]);
//! * the handlers of the recognised readings are named with their raw digest, which tells which
//!   BIOS versions to review next. A digest in a report turns nothing on: a manifest is only made
//!   from tables ([`Review`]), and [`check_manifests`] refuses whatever breaks its rules.
//!
//! A raw digest covers bytes as they are, so it is left out where the code may hold an address
//! that the firmware gives per machine ([`Machine`]).

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::aml::namespace::{BufferField, FieldKind, ObjId, Path, path_text};
use crate::aml::parse::{IntEnc, Kind, Node, Operand, op};
use crate::aml::raw::{self, FIXED_WINDOW, Fault, Index};
use crate::aml::specialise::{Callee, Residual, Term};
use crate::aml::{NameString, Namespace, ObjKind, Resolved, Seg};
use crate::model::{
    FanTestData, KernelCode, KernelFacts, KernelHandler, KernelIndex, ManifestCode, Verdict,
    WdgFact, WdgKind,
};

use super::catalogue::{self, FAN, FAN_TEST_DATA, GZ, Interface, OTHER, OTHER_GET};
use super::known::{
    Channel, Class, Key, Known, Manifest, RawRef, RefKind, SensorInterface, SensorKind, Unit, Wdg,
};
use super::wmi_map::{self, LiveMap, Location, Place};
use super::{Handler, InterfaceDetail, KeyDetail, handler};

/// Every call the sensors module may make; a manifest with any other is refused. The module has
/// the same list, as constructors that do not build with another number.
pub const GETTERS: [Key; 9] = [
    Key::Fan(7, Some(0)),
    Key::Fan(7, Some(1)),
    Key::Fan(8, Some(3)),
    Key::Fan(8, Some(4)),
    Key::Gz(8),
    Key::Gz(9),
    Key::Gz(18),
    Key::Other(OTHER_GET, 0x0403_0001),
    Key::Other(OTHER_GET, 0x0403_0002),
];

/// The labels a channel may have, with its kind and number.
const LABELS: [(SensorKind, u8, &str); 4] = [
    (SensorKind::Fan, 1, "Fan 1"),
    (SensorKind::Fan, 2, "Fan 2"),
    (SensorKind::Temp, 1, "EC CPU"),
    (SensorKind::Temp, 2, "EC GPU"),
];

/// The most NameSegs of a path in a manifest or in the report.
pub const MAX_SEGS: usize = 8;

impl SensorInterface {
    pub const ALL: [Self; 3] = [Self::Gz, Self::Fan, Self::Other];

    pub fn interface(self) -> Interface {
        match self {
            Self::Gz => GZ,
            Self::Fan => FAN,
            Self::Other => OTHER,
        }
    }

    /// The mainline driver can show the fans of this interface.
    pub fn mainline_fans(self) -> bool {
        self == Self::Other
    }
}

/// What the analysis found for the sensors module, with what only maintainers see.
#[derive(Clone, Debug)]
pub struct KernelDetail {
    pub facts: KernelFacts,
    /// The nodes of the module's tree ([`raw::MAX_NODES`]).
    pub nodes: usize,
    /// The handler of each interface that has one, recognised or not.
    pub reviews: Vec<Review>,
}

/// One handler, with everything a manifest of it says. `firmware-facts facts` prints it, and
/// `emit --kernel` accepts only manifests that it reproduces.
#[derive(Clone, Debug)]
pub struct Review {
    pub interface: SensorInterface,
    pub device: Path,
    pub object: String,
    pub uid: Option<String>,
    pub handler: Path,
    pub raw: String,
    pub bytes: u32,
    pub wdg: WdgReview,
    /// Only for "Other".
    pub fan_test: Option<FanTestReview>,
    /// The recognised readings of [`GETTERS`].
    pub getters: Vec<Getter>,
    /// Why the bytes may hold an address of this machine.
    pub machine_specific: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WdgReview {
    Static,
    Method {
        raw: String,
        /// The buffers it returns, or why it is not a method a manifest can have.
        buffers: Result<Vec<Seg>, String>,
    },
    /// Neither a `Name` nor a method defined once.
    Unknown,
}

#[derive(Clone, Debug)]
pub struct FanTestReview {
    pub form: FanTestData,
    /// `WQ<object>` and its digest.
    pub handler: Option<(String, String)>,
    /// The only `Name` it returns, and its digest.
    pub data: Option<(Seg, String)>,
    /// Why these bytes may hold an address of this machine.
    pub machine_specific: Option<String>,
}

/// One reading and the objects its code uses.
#[derive(Clone, Debug)]
pub struct Getter {
    pub key: Key,
    /// The path hash of its getter row.
    pub path: String,
    pub refs: Vec<FoundRef>,
    /// What a manifest cannot describe.
    pub refused: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundRef {
    pub kind: RefKind,
    pub scope: Path,
    pub name: NameString,
    pub path: Path,
    pub raw: String,
    pub geometry: String,
}

/// The codes alone, when the code could not be analysed.
pub(super) fn codes(
    index: Result<&Index, Fault>,
    live: &LiveMap,
    manifests: &[Manifest],
) -> KernelDetail {
    let codes = manifests.iter().map(|manifest| {
        let code = match raw::check(index, manifest).code {
            KernelCode::Ok if live.machine && !is_live(live, manifest) => KernelCode::NotLive,
            code => code,
        };
        ManifestCode {
            id: manifest.id.to_owned(),
            code,
        }
    });
    KernelDetail {
        facts: KernelFacts {
            index: match index {
                Ok(_) => KernelIndex::Whole,
                Err(Fault::Incomplete) => KernelIndex::Incomplete,
                Err(Fault::Limit) => KernelIndex::Limit,
            },
            codes: codes.collect(),
            handlers: Vec::new(),
        },
        nodes: index.map_or(0, Index::nodes),
        reviews: Vec::new(),
    }
}

/// The kernel has one WMI device with the manifest's GUID, and it is the reviewed one: its ACPI
/// device, that device's `_UID` and its object id. The module itself asks the kernel only for the
/// `_UID`; the object id is compared here, from outside the tables.
pub fn is_live(live: &LiveMap, manifest: &Manifest) -> bool {
    live.entries
        .get(manifest.interface.interface().guid)
        .is_some_and(|entry| {
            !entry.duplicated
                && !entry.event
                && entry.device == raw::parse_path(manifest.device)
                && entry.object.as_deref() == Some(manifest.object)
                && entry.uid.as_deref() == Some(manifest.uid)
        })
}

/// Adds the handlers to the codes of `detail`.
pub(super) fn add_handlers(
    detail: &mut KernelDetail,
    ns: &Namespace,
    index: Option<&Index>,
    interfaces: &[InterfaceDetail],
    keys: &[KeyDetail],
) {
    let machine = Machine::read(ns);
    for interface in SensorInterface::ALL {
        let getters: Vec<Getter> = keys
            .iter()
            .filter(|key| key.key.interface() == Some(interface.interface()))
            .filter_map(|key| key.getter.clone())
            .collect();
        let Some(review) = review(ns, index, interfaces, interface, getters, &machine) else {
            continue;
        };
        if !review.getters.is_empty() {
            detail.facts.handlers.push(fact(&review));
        }
        detail.reviews.push(review);
    }
}

/// What the report says of a handler.
fn fact(review: &Review) -> KernelHandler {
    let same_everywhere = review.machine_specific.is_none();
    KernelHandler {
        interface: review.interface.interface().name.to_owned(),
        device: path_text(&review.device),
        object: review.object.clone(),
        handler: path_text(&review.handler),
        raw: same_everywhere.then(|| review.raw.clone()),
        bytes: review.bytes,
        keys: review.getters.iter().map(|g| g.key.to_string()).collect(),
        machine_specific: !same_everywhere,
        wdg: match &review.wdg {
            WdgReview::Static => WdgFact {
                kind: WdgKind::Static,
                raw: None,
            },
            WdgReview::Method { raw, .. } => WdgFact {
                kind: WdgKind::Method,
                raw: same_everywhere.then(|| raw.clone()),
            },
            WdgReview::Unknown => WdgFact::default(),
        },
        fan_test_data: review.fan_test.as_ref().map(|test| test.form),
    }
}

fn place(interfaces: &[InterfaceDetail], interface: Interface) -> Option<&Place> {
    let detail = interfaces.iter().find(|d| d.interface == interface)?;
    match &detail.location {
        Location::Found(place) => Some(place),
        _ => None,
    }
}

/// The bytes of an object's definition.
fn bytes(ns: &Namespace, id: ObjId) -> &[u8] {
    ns.object(id).span.map_or(&[], |span| {
        &ns.tables()[usize::from(span.table)].bytes()[span.start as usize..span.end as usize]
    })
}

/// The object at exactly `path`, when nothing makes it uncertain.
fn definite(ns: &Namespace, device: &[Seg], seg: Seg) -> Option<ObjId> {
    ns.definite(ns.lookup(&[device, &[seg]].concat())).ok()
}

fn review(
    ns: &Namespace,
    index: Option<&Index>,
    interfaces: &[InterfaceDetail],
    interface: SensorInterface,
    getters: Vec<Getter>,
    machine: &Machine,
) -> Option<Review> {
    let place = place(interfaces, interface.interface())?;
    let Handler::Found(id) = handler(ns, &interface.interface(), place) else {
        return None;
    };
    let mut used = vec![id];
    let wdg = match definite(ns, &place.device, Seg(*b"_WDG")) {
        Some(wdg) if matches!(ns.object(wdg).kind, ObjKind::Method(_)) => {
            used.push(wdg);
            WdgReview::Method {
                raw: raw::method_digest(bytes(ns, wdg)),
                buffers: wdg_buffers(ns, wdg, &place.device),
            }
        }
        Some(wdg) if matches!(ns.object(wdg).kind, ObjKind::Name(_)) => WdgReview::Static,
        _ => WdgReview::Unknown,
    };
    let fan_test = (interface == SensorInterface::Other)
        .then(|| fan_test(ns, index, interfaces, &place.device, &wdg, machine));
    for found in getters.iter().flat_map(|getter| &getter.refs) {
        if matches!(found.kind, RefKind::Method | RefKind::Name)
            && let Resolved::Object(id) = ns.lookup(&found.path)
        {
            used.push(id);
        }
    }
    Some(Review {
        interface,
        uid: definite(ns, &place.device, Seg(*b"_UID")).and_then(|id| uid(ns, id)),
        device: place.device.clone(),
        object: place.object.clone(),
        handler: ns.object(id).path.clone(),
        raw: raw::method_digest(bytes(ns, id)),
        bytes: bytes(ns, id).len() as u32,
        wdg,
        fan_test,
        getters,
        machine_specific: used.iter().find_map(|id| machine.reason(ns, *id)),
    })
}

/// A constant `_UID` as the kernel writes it.
fn uid(ns: &Namespace, id: ObjId) -> Option<String> {
    let ObjKind::Name(data) = &ns.object(id).kind else {
        return None;
    };
    match &data.kind {
        Kind::String(text) => String::from_utf8(text.clone()).ok(),
        Kind::Int { value, .. } => Some(value.to_string()),
        _ => None,
    }
}

/// The buffers that a `_WDG` method returns, each once, by name. Refused unless every `Return`
/// gives a `Name` of the same device by that name alone, and the method does nothing that could
/// change one: no call, and no store, loop or named object but those iasl writes for a `Switch`
/// (`_T_n` and `While (One)`).
fn wdg_buffers(ns: &Namespace, method: ObjId, device: &[Seg]) -> Result<Vec<Seg>, String> {
    let body = ns.body(method).map_err(|err| err.to_string())?;
    if !body.is_complete() {
        return Err("bytes that cannot be decoded".to_owned());
    }
    if !matches!(&ns.object(method).kind, ObjKind::Method(m) if m.argc == 0) {
        return Err("it takes arguments".to_owned());
    }
    let switch = |seg: Option<&Seg>| seg.is_some_and(|seg| seg.0.starts_with(b"_T_"));
    if !body.locals.iter().all(|local| {
        switch(local.path.last()) && matches!(&local.kind, ObjKind::Name(d) if d.int().is_some())
    }) {
        return Err("it declares objects".to_owned());
    }
    let mut buffers: Vec<Seg> = Vec::new();
    let mut refused: Option<String> = None;
    for term in &body.terms {
        term.walk(&mut |node| {
            let mut refuse = |why: &str| {
                refused.get_or_insert_with(|| format!("{why} at {:#x}", node.at));
            };
            match &node.kind {
                Kind::Call(..) => refuse("a call"),
                Kind::Op(op::RETURN, operands) => match returned(operands) {
                    Some(Kind::Name(name)) if name.name.segs.len() == 1 => {
                        let seg = name.name.segs[0];
                        let plain = name.name == NameString::seg(seg);
                        let id = definite(ns, device, seg).filter(|_| plain);
                        match id.map(|id| &ns.object(id).kind) {
                            Some(ObjKind::Name(_)) => {
                                if !buffers.contains(&seg) {
                                    buffers.push(seg);
                                }
                            }
                            _ => refuse("a Return of another object"),
                        }
                    }
                    _ => refuse("a Return that is not a name"),
                },
                Kind::Op(op::STORE, operands) => match operands.get(1) {
                    Some(Operand::Node(Node {
                        kind: Kind::Name(name),
                        ..
                    })) if matches!(name.to, Resolved::Local(_)) => {}
                    _ => refuse("a store"),
                },
                Kind::Op(op::WHILE, operands) => {
                    if !matches!(operands.first(), Some(Operand::Node(n)) if n.int() == Some(1)) {
                        refuse("a loop");
                    }
                }
                Kind::Op(code, _) if !WDG_OPCODES.contains(code) => refuse("another opcode"),
                _ => {}
            }
        });
    }
    match refused {
        Some(why) => Err(why),
        None if buffers.is_empty() => Err("it returns nothing".to_owned()),
        None => {
            buffers.sort();
            Ok(buffers)
        }
    }
}

/// What a `_WDG` method of a manifest may hold besides its returns and an iasl `Switch`: tests of
/// values, which write nothing.
const WDG_OPCODES: &[u16] = &[
    op::NAME,
    op::IF,
    op::BREAK,
    op::NOOP,
    op::LAND,
    op::LOR,
    op::LNOT,
    op::LEQUAL,
    op::LGREATER,
    op::LLESS,
    op::TO_INTEGER,
];

fn returned(operands: &[Operand]) -> Option<&Kind> {
    match operands.first() {
        Some(Operand::Node(node)) => Some(&node.kind),
        _ => None,
    }
}

/// What the Fan Test Data of the device returns, by the code of `WQ<object>`.
fn fan_test(
    ns: &Namespace,
    index: Option<&Index>,
    interfaces: &[InterfaceDetail],
    device: &[Seg],
    wdg: &WdgReview,
    machine: &Machine,
) -> FanTestReview {
    let mut review = FanTestReview {
        form: FanTestData::Unclear,
        handler: None,
        data: None,
        machine_specific: None,
    };
    let location = interfaces
        .iter()
        .find(|detail| detail.interface == FAN_TEST_DATA)
        .map(|detail| &detail.location);
    let place = match location {
        Some(Location::Missing) => {
            review.form = FanTestData::Absent;
            return review;
        }
        Some(Location::Found(place)) => place,
        _ => {
            // Without the kernel's map, the buffers of a `_WDG` method still say what is not there.
            if let WdgReview::Method {
                raw,
                buffers: Ok(buffers),
            } = wdg
                && index.and_then(|index| {
                    raw::lists_guid(index, device, Some((raw, buffers)), FAN_TEST_DATA.guid)
                }) == Some(false)
            {
                review.form = FanTestData::Absent;
            }
            return review;
        }
    };
    let Handler::Found(id) = handler(ns, &FAN_TEST_DATA, place) else {
        return review;
    };
    let Some(body) = ns.body(id).ok().filter(|body| body.is_complete()) else {
        return review;
    };
    // The form of each Return, and the `Name` it gives.
    let mut returns: BTreeSet<(Option<bool>, Option<ObjId>)> = BTreeSet::new();
    for term in &body.terms {
        term.walk(&mut |node| {
            let Kind::Op(op::RETURN, operands) = &node.kind else {
                return;
            };
            returns.insert(match returned(operands) {
                Some(Kind::Name(name)) => match ns.definite(name.to) {
                    Ok(id) => match &ns.object(id).kind {
                        ObjKind::Name(data) => (is_package(&data.kind), Some(id)),
                        _ => (None, None),
                    },
                    Err(_) => (None, None),
                },
                Some(kind) => (is_package(kind), None),
                None => (None, None),
            });
        });
    }
    let forms: BTreeSet<Option<bool>> = returns.iter().map(|(form, _)| *form).collect();
    review.form = match forms.into_iter().collect::<Vec<_>>()[..] {
        [Some(true)] => FanTestData::Package,
        [Some(false)] => FanTestData::Buffer,
        _ => FanTestData::Unclear,
    };
    if place.device != *device {
        return review;
    }
    review.machine_specific = machine.reason(ns, id);
    review.handler = Some((place.object.clone(), raw::method_digest(bytes(ns, id))));
    if let [(_, Some(data))] = returns.into_iter().collect::<Vec<_>>()[..]
        && let Some((seg, above)) = ns.object(data).path.split_last()
        && above == device
        && let Some(raw) = index.and_then(|i| i.digest(&ns.object(data).path, RefKind::Name))
    {
        let reason = machine.reason(ns, data);
        review.machine_specific = review.machine_specific.take().or(reason);
        review.data = Some((*seg, raw));
    }
    review
}

/// A package (else a buffer); `None` for anything else.
fn is_package(kind: &Kind) -> Option<bool> {
    match kind {
        Kind::Op(op::PACKAGE | op::VAR_PACKAGE, _) => Some(true),
        Kind::Op(op::BUFFER, _) => Some(false),
        _ => None,
    }
}

/// The objects the code of a reading uses, as a manifest lists them: every object on the code
/// this call can run, in the handler and in the methods it calls, and the region of each field. A
/// name that only a skipped arm uses is not one of them.
pub(super) fn getter(
    ns: &Namespace,
    index: Option<&Index>,
    key: Key,
    path: &str,
    residual: &Residual,
) -> Getter {
    let mut found = Getter {
        key,
        path: path.to_owned(),
        refs: Vec::new(),
        refused: Vec::new(),
    };
    let Some(index) = index else {
        found
            .refused
            .push("the module does not read these tables".to_owned());
        return found;
    };
    for routine in &residual.routines {
        let mut used: BTreeSet<ObjId> = BTreeSet::new();
        for term in &routine.terms {
            term.walk(&mut |term| match term {
                Term::Global(id) => {
                    used.insert(*id);
                }
                Term::Call(Callee::Spec(callee), _) => {
                    used.extend(residual.routines.get(*callee).map(|routine| routine.id));
                }
                Term::Own(local) => {
                    let kind = routine.locals.get(*local).map(|local| &local.kind);
                    // A field over the input, or iasl's `_T_n`: its bytes are in the method.
                    if !matches!(
                        kind,
                        Some(ObjKind::BufferField(BufferField { .. }) | ObjKind::Name(_))
                    ) {
                        found
                            .refused
                            .push("an object of the method itself".to_owned());
                    }
                }
                _ => {}
            });
        }
        let scope = ns.object(routine.id).path.clone();
        let mut named: Vec<(NameString, ObjId)> = Vec::new();
        if let Ok(body) = ns.body(routine.id) {
            for term in &body.terms {
                term.walk(&mut |node| {
                    if let Kind::Name(name) | Kind::Call(name, _) = &node.kind
                        && let Resolved::Object(id) = name.to
                        && used.contains(&id)
                        && !named.iter().any(|(n, _)| *n == name.name)
                    {
                        named.push((name.name.clone(), id));
                    }
                });
            }
        }
        for id in &used {
            if !named.iter().any(|(_, named)| named == id) {
                let path = path_text(&ns.object(*id).path);
                found.refused.push(format!("no name of {path}"));
            }
        }
        for (name, id) in named {
            add_ref(ns, index, &mut found, &scope, name, id);
        }
    }
    found
}

fn add_ref(
    ns: &Namespace,
    index: &Index,
    found: &mut Getter,
    scope: &[Seg],
    name: NameString,
    id: ObjId,
) {
    let object = ns.object(id);
    let kind = match &object.kind {
        ObjKind::Field(field) => match &field.kind {
            FieldKind::Region(_) => Some(RefKind::Field),
            _ => None,
        },
        ObjKind::Region(_) => Some(RefKind::Region),
        ObjKind::Mutex { .. } => Some(RefKind::Mutex),
        ObjKind::Name(_) => Some(RefKind::Name),
        ObjKind::Method(_) => Some(RefKind::Method),
        _ => None,
    };
    let path = object.path.clone();
    let text = path_text(&path);
    let Some(kind) = kind.filter(|_| object.span.is_some()) else {
        found
            .refused
            .push(format!("{text} is of no kind a manifest lists"));
        return;
    };
    // Both readers find the same object, and the module can digest it.
    let (Some(raw), Some(geometry)) = (index.digest(&path, kind), index.geometry(&path, kind))
    else {
        found
            .refused
            .push(format!("the module does not read {text}"));
        return;
    };
    if index.resolve(scope, &name).as_ref() != Some(&path) {
        found
            .refused
            .push(format!("{name} means another object to the module"));
        return;
    }
    let new = FoundRef {
        kind,
        scope: scope.to_vec(),
        name,
        path,
        raw,
        geometry,
    };
    if found.refs.contains(&new) {
        return;
    }
    let region = (kind == RefKind::Field)
        .then(|| index.region_name(&new.path))
        .flatten();
    let above = new.path[..new.path.len() - 1].to_vec();
    found.refs.push(new);
    if let Some(region) = region {
        match index.resolve(&above, &region).map(|path| ns.lookup(&path)) {
            Some(Resolved::Object(id)) => add_ref(ns, index, found, &above, region, id),
            _ => found.refused.push(format!("{region} is not found")),
        }
    }
}

/// The addresses that firmware gives per machine, as far as its tables tell.
struct Machine {
    /// The SystemMemory regions outside [`FIXED_WINDOW`]: their offset and length.
    regions: Vec<(u64, u64)>,
    /// The large integers that a `Name` holds.
    names: BTreeSet<u64>,
}

impl Machine {
    /// How near to a region a constant may be its address, or one in it.
    const NEAR: u64 = 0x1_0000;
    /// The smallest constant looked at.
    const SMALLEST: u64 = 0x1_0000;
    /// The smallest integer of a `Name` that may be an address.
    const SMALLEST_NAME: u64 = 0x1000_0000;

    fn read(ns: &Namespace) -> Self {
        let mut machine = Self {
            regions: Vec::new(),
            names: BTreeSet::new(),
        };
        for object in ns.objects() {
            match &object.kind {
                ObjKind::Region(region) if region.space == 0 => {
                    // The offset may be in a `Name` the BIOS fills in.
                    let offset = region.offset.int().or_else(|| match &region.offset.kind {
                        Kind::Name(name) => match name.to {
                            Resolved::Object(id) => ns.object(id).kind.constant(),
                            _ => None,
                        },
                        _ => None,
                    });
                    if let Some(offset) = offset.filter(|o| !FIXED_WINDOW.contains(o)) {
                        let length = region.length.int().unwrap_or(0);
                        machine.regions.push((offset, length));
                    }
                }
                ObjKind::Name(data) => {
                    machine
                        .names
                        .extend(written(data).filter(|value| *value >= Self::SMALLEST_NAME));
                }
                _ => {}
            }
        }
        machine
    }

    /// Why the method or `Name` `id` may hold an address of this machine: it makes a region of
    /// SystemMemory anywhere but in [`FIXED_WINDOW`], loads a table, or has a constant that is
    /// near such a region or equal to a large integer of a `Name`.
    fn reason(&self, ns: &Namespace, id: ObjId) -> Option<String> {
        let object = ns.object(id);
        let mut reason = None;
        let mut look = |node: &Node| {
            let why = match &node.kind {
                Kind::Op(op::OP_REGION, operands) => match &operands[..] {
                    [_, Operand::Byte(0), Operand::Node(offset), ..]
                        if !offset.int().is_some_and(|o| FIXED_WINDOW.contains(&o)) =>
                    {
                        Some("a memory region".to_owned())
                    }
                    _ => None,
                },
                Kind::Op(op::LOAD | op::LOAD_TABLE | op::DATA_REGION, _) => {
                    Some("a table it loads".to_owned())
                }
                _ => written(node)
                    .filter(|value| self.is_address(*value))
                    .map(|value| format!("the constant {value:#x}")),
            };
            if let Some(why) = why {
                reason.get_or_insert_with(|| format!("{why} in {}", path_text(&object.path)));
            }
        };
        match &object.kind {
            ObjKind::Name(data) => data.walk(&mut look),
            ObjKind::Method(_) => match ns.body(id) {
                Ok(body) if body.is_complete() => {
                    body.terms.iter().for_each(|term| term.walk(&mut look));
                }
                _ => return Some(format!("{} cannot be read", path_text(&object.path))),
            },
            _ => {}
        }
        reason
    }

    fn is_address(&self, value: u64) -> bool {
        let near = |(offset, length): &(u64, u64)| {
            value >= offset.saturating_sub(Self::NEAR)
                && value <= offset.saturating_add(*length).saturating_add(Self::NEAR)
        };
        value >= Self::SMALLEST && (self.names.contains(&value) || self.regions.iter().any(near))
    }
}

/// The value of an integer written out in the code: `Ones` is an opcode, the same everywhere.
fn written(node: &Node) -> Option<u64> {
    match &node.kind {
        Kind::Int {
            enc: IntEnc::Ones, ..
        } => None,
        Kind::Int { value, .. } => Some(*value),
        _ => None,
    }
}

/// Whether `manifests` keep their rules, with the getter rows of `known` (the test
/// `the_manifests_keep_their_rules`, and `firmware-facts emit --kernel` before it writes them).
pub fn check_manifests(manifests: &[Manifest], known: &[Known]) -> Result<(), String> {
    for (index, manifest) in manifests.iter().enumerate() {
        let at = |why: String| format!("{}: {why}", manifest.id);
        if !is_manifest_id(manifest.id) {
            return Err(format!("{:?} is not an id like g2-fan-a", manifest.id));
        }
        if manifests[..index].iter().any(|m| m.id == manifest.id) {
            return Err(at("listed twice".to_owned()));
        }
        check_manifest(manifest, known).map_err(at)?;
    }
    Ok(())
}

/// `g[0-2]-[a-z0-9-]{1,20}`, with no machine type in it.
pub fn is_manifest_id(id: &str) -> bool {
    let generation = id.as_bytes().get(..3);
    matches!(generation, Some([b'g', b'0'..=b'2', b'-']))
        && (4..=23).contains(&id.len())
        && catalogue::is_implementation(id)
}

/// `\SEG(.SEG)*` with at most [`MAX_SEGS`] segments of four characters each.
pub fn is_path(text: &str) -> bool {
    raw::parse_path(text).is_some_and(|path| path.len() <= MAX_SEGS && path_text(&path) == text)
}

/// 32 lowercase hex digits.
pub fn is_digest(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn is_seg(text: &str) -> bool {
    text.len() == 4 && Seg::new(text).is_some()
}

fn check_manifest(manifest: &Manifest, known: &[Known]) -> Result<(), String> {
    let digest = |text: &str, of: &str| {
        is_digest(text)
            .then_some(())
            .ok_or_else(|| format!("the digest of {of} is not 32 lowercase hex digits"))
    };
    let path = |text: &str| {
        is_path(text)
            .then_some(())
            .ok_or_else(|| format!("{text:?} is not a path of whole NameSegs"))
    };
    path(manifest.device)?;
    path(manifest.handler)?;
    digest(manifest.raw, "the handler")?;
    if !wmi_map::is_object_id(manifest.object) {
        return Err(format!("{:?} is not an object id", manifest.object));
    }
    if manifest.handler != format!("{}.WM{}", manifest.device, manifest.object) {
        return Err("the handler is not the one of the device and the object id".to_owned());
    }
    let uid = manifest.uid.as_bytes();
    if !(1..=8).contains(&uid.len()) || !uid.iter().all(u8::is_ascii_alphanumeric) {
        return Err(format!("{:?} is not a _UID", manifest.uid));
    }
    if let Wdg::Method { raw, buffers } = &manifest.wdg {
        digest(raw, "_WDG")?;
        if !(1..=16).contains(&buffers.len()) {
            return Err(format!("{} buffers of _WDG", buffers.len()));
        }
        for (i, buffer) in buffers.iter().enumerate() {
            if !is_seg(buffer) || *buffer == "_WDG" || buffers[..i].contains(buffer) {
                return Err(format!("the buffer {buffer:?}"));
            }
        }
    }
    if !(1..=64).contains(&manifest.refs.len()) {
        return Err(format!("{} refs", manifest.refs.len()));
    }
    for (i, wanted) in manifest.refs.iter().enumerate() {
        path(wanted.scope)?;
        path(wanted.path)?;
        digest(wanted.raw, wanted.path)?;
        let name = NameString::parse(wanted.name);
        if !name.is_some_and(|n| !n.segs.is_empty() && n.to_string() == wanted.name) {
            return Err(format!("{:?} is not a name", wanted.name));
        }
        let same = |other: &RawRef| (other.scope, other.name) == (wanted.scope, wanted.name);
        if manifest.refs[..i].iter().any(same) {
            return Err(format!("{} twice in {}", wanted.name, wanted.scope));
        }
    }
    if let Some(test) = &manifest.unusable_fan_test {
        if !manifest.interface.mainline_fans() {
            return Err("Fan Test Data without the fans of Other".to_owned());
        }
        digest(test.raw, "the Fan Test Data")?;
        digest(test.data_raw, test.data)?;
        if !wmi_map::is_object_id(test.object) || !is_seg(test.data) {
            return Err("the Fan Test Data is not an object id and a NameSeg".to_owned());
        }
    }
    if manifest.channels.is_empty() {
        return Err("no channel".to_owned());
    }
    for (i, channel) in manifest.channels.iter().enumerate() {
        check_channel(manifest, channel, known)?;
        let earlier = &manifest.channels[..i];
        let same = |c: &Channel| (c.kind, c.index) == (channel.kind, channel.index);
        if earlier.iter().any(|c| same(c) || c.key == channel.key) {
            return Err(format!("{} twice", channel_name(channel)));
        }
    }
    Ok(())
}

fn check_channel(manifest: &Manifest, channel: &Channel, known: &[Known]) -> Result<(), String> {
    let name = channel_name(channel);
    if !LABELS.contains(&(channel.kind, channel.index, channel.label)) {
        return Err(format!("{name} is not {:?}", channel.label));
    }
    if !GETTERS.contains(&channel.key) {
        return Err(format!("{} is not a call of the module", channel.key));
    }
    if channel.key.interface() != Some(manifest.interface.interface()) {
        return Err(format!("{} is of another interface", channel.key));
    }
    let want = match channel.kind {
        SensorKind::Fan => Unit::Rpm,
        SensorKind::Temp => Unit::Celsius,
    };
    let getter = |row: &Known| {
        row.key == channel.key
            && matches!(row.class, Class::Getter { unit, mul, div, .. }
                if unit == want && (mul, div) == (channel.mul, channel.div))
    };
    if !known.iter().any(getter) {
        return Err(format!("{name}: no getter row with this unit and scale"));
    }
    Ok(())
}

/// `fan1`, `temp2`.
pub fn channel_name(channel: &Channel) -> String {
    let kind = match channel.kind {
        SensorKind::Fan => "fan",
        SensorKind::Temp => "temp",
    };
    format!("{kind}{}", channel.index)
}

/// A recognised reading the module may make.
pub(super) fn is_getter(key: &Key, verdict: Verdict) -> bool {
    verdict == Verdict::Recognised && GETTERS.contains(key)
}

/// The types of the generated header.
const C_TYPES: &str = "\
enum lcs_iface {
	LCS_IFACE_GZ,
	LCS_IFACE_FAN,
	LCS_IFACE_OTHER,
};

enum lcs_wdg_kind {
	LCS_WDG_STATIC,
	LCS_WDG_METHOD,
};

enum lcs_ref_kind {
	LCS_REF_FIELD,
	LCS_REF_REGION,
	LCS_REF_MUTEX,
	LCS_REF_NAME,
	LCS_REF_METHOD,
};

enum lcs_channel_type {
	LCS_FAN,
	LCS_TEMP,
};

/* An object the code uses: name, written in scope, must mean path. */
struct lcs_ref {
	const char *scope, *name, *path;
	u8 kind;
	u8 raw[16];
};

struct lcs_channel {
	u8 type, index;
	const char *label;
	u8 call;
	u16 mul, div;
};

/* Fan Test Data that the mainline driver cannot use: WQ<objid> returns data. */
struct lcs_ftd {
	char objid[3];
	u8 handler_raw[16];
	char data[5];
	u8 data_raw[16];
};

struct lcs_manifest {
	const char *id;
	u8 iface;
	const char *wdg_device, *uid;
	char objid[3];
	u8 wdg_kind;
	u8 wdg_raw[16];
	const char (*wdg_buffers)[5];
	u8 nbuffers;
	const char *handler;
	u8 handler_raw[16];
	const struct lcs_ref *refs;
	u8 nrefs;
	const struct lcs_channel *ch;
	u8 nch;
	const struct lcs_ftd *ftd_unusable;	/* NULL: none */
};
";

/// `kernel/sensors/lcs_known.h`: the types and `manifests`, for the module.
pub fn c_header(manifests: &[Manifest]) -> String {
    format!(
        "/* SPDX-License-Identifier: GPL-2.0-only */\n\
         /*\n \
          * Generated by `firmware-facts emit --kernel` with fwtest/known.rs. Do not edit.\n \
          *\n \
          * The firmware the sensors module reads, byte for byte: names of ACPI objects and\n \
          * digests of their bytes (see aml/raw.rs for the records). Never a machine type.\n \
          *\n \
          * LCS_FAN7(), LCS_FAN8(), LCS_GZ() and LCS_OTHER() give the number of a call; they are\n \
          * written by hand, before this file is included, and do not build with a call that is\n \
          * not in the module's list.\n \
          */\n\
         #ifndef LCS_KNOWN_H\n\
         #define LCS_KNOWN_H\n\n\
         #include <linux/types.h>\n\n\
         {C_TYPES}\n\
         {}\n\
         #endif /* LCS_KNOWN_H */\n",
        c_tables("lcs", manifests)
    )
}

/// `manifests` as the array `<prefix>_manifests`.
pub fn c_tables(prefix: &str, manifests: &[Manifest]) -> String {
    let mut out = String::new();
    for manifest in manifests {
        c_parts(&mut out, &c_name(prefix, manifest), manifest);
    }
    let _ = writeln!(
        out,
        "static const struct lcs_manifest {prefix}_manifests[] = {{"
    );
    for manifest in manifests {
        c_manifest(&mut out, &c_name(prefix, manifest), manifest);
    }
    out.push_str("};\n");
    out
}

fn c_name(prefix: &str, manifest: &Manifest) -> String {
    format!("{prefix}_{}", manifest.id.replace('-', "_"))
}

fn c_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\"))
}

/// The 16 bytes of a digest, on two lines indented by `tabs`.
fn c_raw(raw: &str, tabs: usize) -> String {
    let bytes: Vec<String> = (0..raw.len() / 2)
        .map(|i| format!("0x{}", &raw[2 * i..2 * i + 2]))
        .collect();
    let lines: Vec<String> = bytes.chunks(8).map(|line| line.join(", ")).collect();
    let indent = "\t".repeat(tabs);
    format!(
        "{{\n{indent}\t{},\n{indent}}}",
        lines.join(&format!(",\n{indent}\t"))
    )
}

/// The call of a channel, by its constructor.
pub fn c_call(key: &Key) -> String {
    match key {
        Key::Fan(7, Some(sub)) => format!("LCS_FAN7({sub})"),
        Key::Fan(8, Some(sub)) => format!("LCS_FAN8({sub})"),
        Key::Gz(method) => format!("LCS_GZ({method})"),
        Key::Other(_, id) => format!("LCS_OTHER(0x{id:08X})"),
        // Not in GETTERS: no constructor of this name exists, so it does not build.
        other => format!("LCS_REFUSED({other})"),
    }
}

/// The arrays a manifest points to.
fn c_parts(out: &mut String, name: &str, manifest: &Manifest) {
    if let Wdg::Method { buffers, .. } = &manifest.wdg {
        let list: Vec<String> = buffers.iter().map(|b| c_string(b)).collect();
        let _ = writeln!(
            out,
            "static const char {name}_buffers[][5] = {{\n\t{},\n}};\n",
            list.join(", ")
        );
    }
    let _ = writeln!(out, "static const struct lcs_ref {name}_refs[] = {{");
    for found in manifest.refs {
        let kind = match found.kind {
            RefKind::Field => "FIELD",
            RefKind::Region => "REGION",
            RefKind::Mutex => "MUTEX",
            RefKind::Name => "NAME",
            RefKind::Method => "METHOD",
        };
        let _ = writeln!(
            out,
            "\t{{\n\t\t.scope = {},\n\t\t.name = {},\n\t\t.path = {},\n\t\t.kind = LCS_REF_{kind},\n\
             \t\t.raw = {},\n\t}},",
            c_string(found.scope),
            c_string(found.name),
            c_string(found.path),
            c_raw(found.raw, 2),
        );
    }
    out.push_str("};\n\n");
    let _ = writeln!(out, "static const struct lcs_channel {name}_ch[] = {{");
    for channel in manifest.channels {
        let kind = match channel.kind {
            SensorKind::Fan => "LCS_FAN",
            SensorKind::Temp => "LCS_TEMP",
        };
        let _ = writeln!(
            out,
            "\t{{ {kind}, {}, {}, {}, {}, {} }},",
            channel.index,
            c_string(channel.label),
            c_call(&channel.key),
            channel.mul,
            channel.div
        );
    }
    out.push_str("};\n\n");
    if let Some(test) = &manifest.unusable_fan_test {
        let _ = writeln!(
            out,
            "static const struct lcs_ftd {name}_ftd = {{\n\t.objid = {},\n\t.handler_raw = {},\n\
             \t.data = {},\n\t.data_raw = {},\n}};\n",
            c_string(test.object),
            c_raw(test.raw, 1),
            c_string(test.data),
            c_raw(test.data_raw, 1),
        );
    }
}

fn c_manifest(out: &mut String, name: &str, manifest: &Manifest) {
    let iface = match manifest.interface {
        SensorInterface::Gz => "GZ",
        SensorInterface::Fan => "FAN",
        SensorInterface::Other => "OTHER",
    };
    let wdg = match &manifest.wdg {
        Wdg::Static => "\t\t.wdg_kind = LCS_WDG_STATIC,\n".to_owned(),
        Wdg::Method { raw, buffers } => format!(
            "\t\t.wdg_kind = LCS_WDG_METHOD,\n\t\t.wdg_raw = {},\n\
             \t\t.wdg_buffers = {name}_buffers,\n\t\t.nbuffers = {},\n",
            c_raw(raw, 2),
            buffers.len()
        ),
    };
    let test = if manifest.unusable_fan_test.is_some() {
        format!("\t\t.ftd_unusable = &{name}_ftd,\n")
    } else {
        String::new()
    };
    let _ = writeln!(
        out,
        "\t{{\n\t\t.id = {},\n\t\t.iface = LCS_IFACE_{iface},\n\t\t.wdg_device = {},\n\
         \t\t.uid = {},\n\t\t.objid = {},\n{wdg}\t\t.handler = {},\n\t\t.handler_raw = {},\n\
         \t\t.refs = {name}_refs,\n\t\t.nrefs = {},\n\t\t.ch = {name}_ch,\n\t\t.nch = {},\n\
         {test}\t}},",
        c_string(manifest.id),
        c_string(manifest.device),
        c_string(manifest.uid),
        c_string(manifest.object),
        c_string(manifest.handler),
        c_raw(manifest.raw, 2),
        manifest.refs.len(),
        manifest.channels.len(),
    );
}

#[cfg(test)]
pub(crate) mod tests;
