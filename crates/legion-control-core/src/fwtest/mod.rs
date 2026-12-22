//! The firmware test: reads the firmware's DSDT and SSDTs and, for each call of the catalogue,
//! compares the code that call would run with versions Legion Control knows. No firmware function
//! is called, nothing is written, and nothing but facts derived from the code leaves
//! ([`crate::model::FirmwareTest`]).
//!
//! * [`sources`] reads the tables (the only file it opens: `DSDT`, `SSDTn`, `dynamic/SSDTn`);
//! * [`wmi_map`] finds each GUID's handler (the kernel's WMI devices, else `_WDG`);
//! * [`catalogue`] lists the functions, their keys and each key's input;
//! * [`crate::aml`] specialises the handler on the call, hashes what is left and checks it;
//! * [`verdict`] turns that into verdicts, with [`known`], the reviewed versions;
//! * [`kernel`] says what the sensors module would make of the same tables.
//!
//! The result is the same on every laptop with the same BIOS and the same tables loaded (which
//! SSDTs the firmware loads at run time may depend on the BIOS settings and the operating
//! system: the table counts and unparsed bytes say so, the keys only when the code they run is
//! in such a table): it holds hashes of normalised code, the NameSegs of the fields that code
//! uses, and values from fixed lists, and no byte of a table, value of a `Name` or memory
//! address. The part for the sensors module ([`FirmwareTest::kernel`]) adds digests of whole
//! methods, left out where they may hold an address of this machine, and the paths of these
//! methods.
//!
//! The whole run spends one fuel budget ([`Limits::fuel`]): the namespace, then every key in
//! turn. When it runs out, the whole test is unreadable (too complex), as a limit of the
//! namespace makes it. The sensors module's own reading of the tables is not part of it: it has
//! limits and a budget of its own ([`raw`]), and never changes the rest of the answer.

pub mod catalogue;
pub mod kernel;
pub mod known;
pub mod sources;
pub mod verdict;
pub mod wmi_map;

use std::path::PathBuf;

use crate::aml::canon::{self, Call, Form, Hashes, Input};
use crate::aml::namespace::{ObjId, Path, Refusal, path_text};
use crate::aml::props::{self, Check, Failure};
use crate::aml::raw;
use crate::aml::specialise::{self, Bounds, Callee, Gap, Term, Value};
use crate::aml::{Budget, Limits, Namespace, ObjKind, Resolved, Seg};
use crate::model::{
    FirmwareFunction, FirmwareTest, FunctionResult, HandlerFact, Incomplete, InterfaceFacts,
    KeyResult, MutexFact, NotifyKind, TableFacts, UnparsedBytes, Verdict,
};
use crate::read::Sysfs;
use crate::support;

use catalogue::{CATALOGUE, INTERFACES, Interface};
use kernel::KernelDetail;
use known::{KERNEL, KNOWN, Key, Known, Manifest};
use sources::Sources;
use wmi_map::{LiveMap, Location, Place, StaticMap, WDG_EXPENSIVE, WDG_STRING};

pub use known::ENGINE;

// The known table is made by the analysis it is used with.
const _: () = assert!(known::ENGINE == canon::ENGINE);

/// Runs the test on the machine (or fake tree) `sysfs`.
pub fn run(sysfs: &Sysfs) -> FirmwareTest {
    run_recorded(sysfs).0
}

/// The result of a test that stopped on a bug of its own (the service catches a panic): every key
/// and every firmware function unreadable, and nothing known of the tables.
pub fn failed() -> FirmwareTest {
    unreadable(TableFacts::default(), None).result
}

/// [`run`], and every path it opened. On a machine type the project tested, the sensors module
/// does not load, and nothing is worked out for it.
pub fn run_recorded(sysfs: &Sysfs) -> (FirmwareTest, Vec<PathBuf>) {
    let sources = sources::read(sysfs);
    let live = LiveMap::read(sysfs);
    let manifests = (!support::module_known(sysfs)).then_some(KERNEL);
    let analysis = analyse_for(&sources, &live, KNOWN, manifests, Limits::DEFAULT);
    (analysis.result, sources.opened)
}

/// Everything the analysis found, for the maintainer tool; [`Analysis::result`] is what the
/// service answers.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub result: FirmwareTest,
    pub keys: Vec<KeyDetail>,
    /// Where each interface of the catalogue was found.
    pub interfaces: Vec<InterfaceDetail>,
    /// The bytes between declarations that could not be decoded, per table (in load order).
    pub unparsed: Vec<u64>,
    /// What the sensors module would find.
    pub kernel: Option<KernelDetail>,
}

/// One key, with what only maintainers see.
#[derive(Clone, Debug)]
pub struct KeyDetail {
    pub key: Key,
    /// The handler's absolute path.
    pub handler: Option<String>,
    pub hashes: Option<Hashes>,
    pub check: Option<Check>,
    /// The canonical code ([`canon::canonical`]), without the call: two keys that run the same
    /// code have the same.
    pub code: Option<Vec<u8>>,
    /// What keeps the residual from being the whole code: each method call the closure may not
    /// include and each name not resolved, as the firmware writes it.
    pub gaps: Vec<String>,
    /// The objects the code uses, for a recognised reading of the sensors module.
    pub getter: Option<kernel::Getter>,
    pub result: KeyResult,
}

/// One interface, with the whole device path.
#[derive(Clone, Debug)]
pub struct InterfaceDetail {
    pub interface: Interface,
    pub location: Location,
    pub place: Option<Place>,
}

/// Analyses the tables of `sources`, with the live WMI map (empty when there is none) and the
/// known versions.
pub fn analyse(sources: &Sources, live: &LiveMap, known: &[Known]) -> Analysis {
    analyse_with(sources, live, known, Limits::DEFAULT)
}

/// [`analyse`] within `limits`.
pub fn analyse_with(
    sources: &Sources,
    live: &LiveMap,
    known: &[Known],
    limits: Limits,
) -> Analysis {
    analyse_for(sources, live, known, Some(KERNEL), limits)
}

/// [`analyse_with`] for a sensors module that knows `manifests`; `None` where it does not load.
pub fn analyse_for(
    sources: &Sources,
    live: &LiveMap,
    known: &[Known],
    manifests: Option<&[Manifest]>,
    limits: Limits,
) -> Analysis {
    let index = manifests.map(|_| {
        // A table that could not be read is one the module would miss names of.
        if sources.complete() {
            raw::Index::read(&sources.tables)
        } else {
            Err(raw::Fault::Incomplete)
        }
    });
    let mut kernel = match (&index, manifests) {
        (Some(index), Some(manifests)) => Some(kernel::codes(
            index.as_ref().map_err(|f| *f),
            live,
            manifests,
        )),
        _ => None,
    };
    let index = index.as_ref().and_then(|index| index.as_ref().ok());
    let mut analysis = analyse_tables(sources, live, known, limits, index, kernel.as_mut());
    analysis.result.kernel = kernel.as_ref().map(|kernel| kernel.facts.clone());
    analysis.kernel = kernel;
    analysis
}

/// Everything but the codes of the sensors module; adds its handlers to `kernel`.
fn analyse_tables(
    sources: &Sources,
    live: &LiveMap,
    known: &[Known],
    limits: Limits,
    index: Option<&raw::Index>,
    kernel: Option<&mut KernelDetail>,
) -> Analysis {
    let mut tables = TableFacts {
        count: count(sources.tables.len()),
        dynamic: count(sources.dynamic),
        unreadable: count(sources.unreadable),
        unparsed_bytes: UnparsedBytes::Unknown,
    };
    if !sources.complete() {
        return unreadable(tables, None);
    }
    let ns = match Namespace::load(sources.tables.clone(), limits) {
        Ok(ns) => ns,
        Err(_) => return unreadable(tables, Some(Incomplete::TooComplex)),
    };
    let budget = Budget::new(limits);
    if budget.spend(ns.steps()).is_err() {
        return unreadable(tables, Some(Incomplete::TooComplex));
    }
    tables.unparsed_bytes = UnparsedBytes::of(ns.unparsed_bytes());
    let mut unparsed = vec![0u64; ns.tables().len()];
    for span in ns.unparsed() {
        if let Some(bytes) = unparsed.get_mut(usize::from(span.table)) {
            *bytes += u64::from(span.len());
        }
    }
    let statics = StaticMap::read(&ns);
    let interfaces: Vec<InterfaceDetail> = INTERFACES
        .iter()
        .map(|interface| {
            let (location, place) = wmi_map::locate(interface.guid, live, &statics);
            InterfaceDetail {
                interface: *interface,
                location,
                place,
            }
        })
        .collect();
    let mut keys: Vec<KeyDetail> = Vec::new();
    for key in catalogue::keys() {
        keys.push(analyse_key(&ns, &interfaces, key, known, &budget, index));
        if budget.used() > limits.fuel {
            return unreadable(tables, Some(Incomplete::TooComplex));
        }
    }
    if let Some(kernel) = kernel {
        kernel::add_handlers(kernel, &ns, index, &interfaces, &keys);
    }
    let interface_facts = interfaces
        .iter()
        .filter_map(|detail| interface_facts(&ns, detail))
        .collect();
    let (functions, fan_path) = functions(&keys, known);
    let mirrored_fans = fan_path.is_some_and(|(path, verdict)| mirrored(&keys, path, verdict));
    Analysis {
        result: FirmwareTest {
            engine: ENGINE,
            tables,
            interfaces: interface_facts,
            functions,
            keys: keys.iter().map(|detail| detail.result.clone()).collect(),
            mirrored_fans,
            kernel: None,
        },
        keys,
        interfaces,
        unparsed,
        kernel: None,
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Every key unreadable.
fn unreadable(tables: TableFacts, reason: Option<Incomplete>) -> Analysis {
    let keys: Vec<KeyDetail> = catalogue::keys()
        .into_iter()
        .map(|key| KeyDetail {
            key,
            handler: None,
            hashes: None,
            check: None,
            code: None,
            gaps: Vec::new(),
            getter: None,
            result: KeyResult {
                key: key.to_string(),
                verdict: Verdict::Unreadable,
                reason,
                ..KeyResult::default()
            },
        })
        .collect();
    let functions = CATALOGUE
        .iter()
        .map(|function| FunctionResult {
            function: function.function,
            verdict: if function.paths.is_empty() {
                Verdict::NotApplicable
            } else {
                Verdict::Unreadable
            },
            generation: None,
            implementation: None,
        })
        .collect();
    Analysis {
        result: FirmwareTest {
            engine: ENGINE,
            tables,
            interfaces: Vec::new(),
            functions,
            keys: keys.iter().map(|detail| detail.result.clone()).collect(),
            mirrored_fans: false,
            kernel: None,
        },
        keys,
        interfaces: Vec::new(),
        unparsed: Vec::new(),
        kernel: None,
    }
}

/// Where a GUID's handler is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handler {
    Missing,
    Ambiguous,
    Unparsed(Incomplete),
    Found(ObjId),
}

/// The handler of `place`: `WM<object>` (`WQ<object>` for a data block), an exact child of the
/// device.
fn handler(ns: &Namespace, interface: &Interface, place: &Place) -> Handler {
    if place
        .method()
        .is_some_and(|method| method == interface.block)
    {
        // `_WDG` declares it as the other kind: the kernel never calls this handler.
        return Handler::Missing;
    }
    let prefix = if interface.block { "WQ" } else { "WM" };
    let Some(seg) = Seg::new(&format!("{prefix}{}", place.object)) else {
        return Handler::Missing;
    };
    let mut path: Path = place.device.clone();
    path.push(seg);
    let found = ns.lookup(&path);
    match found {
        Resolved::Unresolved | Resolved::Forward | Resolved::Local(_) => Handler::Missing,
        Resolved::Duplicate => Handler::Ambiguous,
        Resolved::External(_) => Handler::Unparsed(Incomplete::Closure),
        Resolved::Object(id) => {
            if !matches!(ns.object(id).kind, ObjKind::Method(_)) {
                return Handler::Missing;
            }
            match ns.definite(found) {
                Ok(id) => Handler::Found(id),
                Err(Refusal::Duplicate) => Handler::Ambiguous,
                Err(Refusal::Incomplete) => Handler::Unparsed(Incomplete::Unparsed),
                Err(_) => Handler::Unparsed(Incomplete::Unresolved),
            }
        }
    }
}

fn analyse_key(
    ns: &Namespace,
    interfaces: &[InterfaceDetail],
    key: Key,
    known: &[Known],
    budget: &Budget,
    index: Option<&raw::Index>,
) -> KeyDetail {
    let mut detail = KeyDetail {
        key,
        handler: None,
        hashes: None,
        check: None,
        code: None,
        gaps: Vec::new(),
        getter: None,
        result: KeyResult {
            key: key.to_string(),
            ..KeyResult::default()
        },
    };
    let set = |detail: &mut KeyDetail, verdict: Verdict, reason: Option<Incomplete>| {
        detail.result.verdict = verdict;
        detail.result.reason = reason;
    };
    let interface = key.interface();
    let found = interface.and_then(|interface| {
        interfaces
            .iter()
            .find(|detail| detail.interface == interface)
    });
    let (Some(interface), Some(found)) = (interface, found) else {
        set(&mut detail, Verdict::Missing, None);
        return detail;
    };
    let place = match &found.location {
        Location::Missing => {
            set(&mut detail, Verdict::Missing, None);
            return detail;
        }
        Location::Ambiguous { .. } => {
            set(&mut detail, Verdict::Ambiguous, None);
            return detail;
        }
        Location::Found(place) => place,
    };
    let id = match handler(ns, &interface, place) {
        Handler::Missing => {
            set(&mut detail, Verdict::Missing, None);
            return detail;
        }
        Handler::Ambiguous => {
            set(&mut detail, Verdict::Ambiguous, None);
            return detail;
        }
        Handler::Unparsed(reason) => {
            set(&mut detail, Verdict::Unparsed, Some(reason));
            return detail;
        }
        Handler::Found(id) => id,
    };
    detail.handler = Some(path_text(&ns.object(id).path));
    let flags = place.flags.unwrap_or(0);
    if interface.block && flags & WDG_EXPENSIVE != 0 && enabler(ns, place) {
        // The kernel runs `WC<object>` around each read: code this key does not follow.
        set(&mut detail, Verdict::Unparsed, Some(Incomplete::Closure));
        return detail;
    }
    let input = key.input();
    let args = if interface.block {
        vec![Value::Int(0)]
    } else {
        // The kernel passes the input as a string when the GUID's flags say so.
        let given = if flags & WDG_STRING != 0 {
            Value::Str
        } else {
            Value::Buf
        };
        vec![
            Value::Int(0),
            Value::Int(key.method().into()),
            input.clone().map_or(Value::Unknown, given),
        ]
    };
    let residual = specialise::specialise_with(ns, id, &args, Bounds::DEFAULT, budget);
    if residual.is_missing() {
        set(&mut detail, Verdict::Missing, None);
        return detail;
    }
    if let Some(gap) = residual.gap {
        let reason = match gap {
            Gap::Unparsed => Incomplete::Unparsed,
            Gap::Unresolved => Incomplete::Unresolved,
            Gap::Closure => Incomplete::Closure,
            Gap::TooComplex => Incomplete::TooComplex,
        };
        set(&mut detail, Verdict::Unparsed, Some(reason));
        detail.gaps = gaps(&residual);
        return detail;
    }
    let guid = wmi_map::guid_bytes(interface.guid).expect("a catalogue GUID");
    let call = Call {
        guid,
        method: key.method(),
        input: input.as_deref().map_or(Input::Symbolic, Input::Bytes),
    };
    let hashes = canon::hashes(ns, &residual, &call);
    let check = props::check(ns, &residual);
    let (verdict, known_but_unsafe, row) = verdict::of_key(
        verdict::Found {
            key,
            path: &hashes.path,
            passes: check.passes(),
        },
        known,
    );
    let facts = &check.facts;
    detail.result = KeyResult {
        key: key.to_string(),
        verdict,
        reason: None,
        path: Some(hashes.path.clone()),
        shape: Some(hashes.shape.clone()),
        implementation: row.map(|row| row.implementation.to_owned()),
        mutex: Some(mutex(check.mutex)),
        notifies: facts.notifies.iter().map(|kind| notify(kind)).collect(),
        reads: facts
            .reads
            .iter()
            .map(|seg| seg.as_str().to_owned())
            .collect(),
        writes: facts
            .writes
            .iter()
            .map(|seg| seg.as_str().to_owned())
            .collect(),
        io_ports: facts
            .io_ports
            .iter()
            .filter(|port| **port <= 0xFFFF)
            .map(|port| format!("0x{port:02X}"))
            .collect(),
        sleeps_ms: u32::try_from(facts.sleep_us.div_ceil(1000)).unwrap_or(u32::MAX),
        uninit: check.failures.contains(&Failure::Uninitialised),
        loops: facts.loops,
        dispatch_unfolded: facts.dispatch_unfolded,
        writes_arg: facts.writes_arg,
        known_but_unsafe,
    };
    if kernel::is_getter(&key, verdict) {
        detail.getter = Some(kernel::getter(ns, index, key, &hashes.path, &residual));
    }
    detail.hashes = Some(hashes);
    detail.check = Some(check);
    detail.code = Some(canon::canonical(ns, &residual, Form::Path));
    detail
}

/// The calls the closure may not include and the names not resolved, in order, each once.
fn gaps(residual: &specialise::Residual) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for routine in &residual.routines {
        for term in &routine.terms {
            term.walk(&mut |term| {
                let gap = match term {
                    Term::Call(Callee::Refused(name), _) => format!("call {name}"),
                    Term::Unresolved(name) => format!("name {name}"),
                    Term::Err => "bytes".to_owned(),
                    _ => return,
                };
                if !found.contains(&gap) {
                    found.push(gap);
                }
            });
        }
    }
    found
}

/// The device has a method `WC<object>`, which the kernel runs to enable an expensive data block
/// (it goes on without one).
fn enabler(ns: &Namespace, place: &Place) -> bool {
    let Some(seg) = Seg::new(&format!("WC{}", place.object)) else {
        return false;
    };
    let mut path = place.device.clone();
    path.push(seg);
    !matches!(ns.lookup(&path), Resolved::Unresolved)
}

fn mutex(fact: props::MutexFact) -> MutexFact {
    match fact {
        props::MutexFact::Unused => MutexFact::Unused,
        props::MutexFact::Balanced => MutexFact::Balanced,
        props::MutexFact::MayHold => MutexFact::MayHold,
        props::MutexFact::ReleaseUnheld => MutexFact::ReleaseUnheld,
        props::MutexFact::MayBlockForever => MutexFact::MayBlockForever,
        props::MutexFact::Unknown => MutexFact::Unknown,
    }
}

fn notify(kind: &str) -> NotifyKind {
    match kind {
        "device" => NotifyKind::Device,
        "thermal-zone" => NotifyKind::ThermalZone,
        "processor" => NotifyKind::Processor,
        _ => NotifyKind::Other,
    }
}

/// What the report shows of a GUID the firmware declares.
fn interface_facts(ns: &Namespace, detail: &InterfaceDetail) -> Option<InterfaceFacts> {
    let place = detail.place.as_ref()?;
    let handler = match handler(ns, &detail.interface, place) {
        Handler::Found(_) => HandlerFact::Found,
        Handler::Missing => HandlerFact::Missing,
        Handler::Ambiguous | Handler::Unparsed(_) => HandlerFact::Unparsed,
    };
    Some(InterfaceFacts {
        guid: detail.interface.guid.to_owned(),
        object: Some(place.object.clone()),
        device: place.device.last().map(|seg| seg.as_str().to_owned()),
        source: place.source,
        duplicated: matches!(detail.location, Location::Ambiguous { duplicated: true }),
        handler,
    })
}

/// The verdict of each function, and the fan speeds' best path with its verdict.
fn functions(
    keys: &[KeyDetail],
    known: &[Known],
) -> (
    Vec<FunctionResult>,
    Option<(&'static catalogue::Path, Verdict)>,
) {
    let detail_of = |key: &Key| keys.iter().find(|detail| detail.key == *key);
    let verdict_of = |key: &Key| detail_of(key).map_or(Verdict::Unknown, |d| d.result.verdict);
    let mut fan_path = None;
    let results = CATALOGUE
        .iter()
        .map(|function| {
            let paths: Vec<Verdict> = function
                .paths
                .iter()
                .map(|path| {
                    let verdicts: Vec<Verdict> = path.keys.iter().map(verdict_of).collect();
                    verdict::of_path(&verdicts)
                })
                .collect();
            let (verdict, best) = verdict::of_function(&paths);
            let best = best.map(|index| &function.paths[index]);
            if function.function == FirmwareFunction::FanRpm {
                fan_path = best.map(|path| (path, verdict));
            }
            // The row that gives the verdict: a getter row of the path's keys when recognised
            // (every key has one), the first avoid row when known to be avoided.
            let row_of = |path: &catalogue::Path, avoid: bool| {
                path.keys.iter().find_map(|key| {
                    let hash = detail_of(key)?.result.path.as_deref()?;
                    known
                        .iter()
                        .find(|row| {
                            row.key == *key
                                && row.path == hash
                                && matches!(row.class, known::Class::Avoid(_)) == avoid
                        })
                        .map(|row| row.implementation.to_owned())
                })
            };
            let implementation = match verdict {
                Verdict::Recognised => best.and_then(|path| row_of(path, false)),
                Verdict::KnownAvoid => best.and_then(|path| row_of(path, true)),
                _ => None,
            };
            let generation = match verdict {
                Verdict::Recognised
                | Verdict::KnownAvoid
                | Verdict::Similar
                | Verdict::Different
                | Verdict::Unparsed
                | Verdict::Ambiguous => best.map(|path| path.generation),
                _ => None,
            };
            FunctionResult {
                function: function.function,
                verdict,
                generation,
                implementation,
            }
        })
        .collect();
    (results, fan_path)
}

/// The second fan's code is the first one's: both keys of the best fan path pass the check and
/// run the same canonical code (what the call sends left out). Code that reads one field in
/// another way for each fan (another byte, another half, a helper with another argument) is not
/// the same code.
fn mirrored(keys: &[KeyDetail], path: &catalogue::Path, verdict: Verdict) -> bool {
    if !matches!(verdict, Verdict::Recognised | Verdict::Similar) {
        return false;
    }
    let code = |key: &Key| {
        let detail = keys.iter().find(|detail| detail.key == *key)?;
        let passes = detail.check.as_ref()?.passes();
        passes.then_some(detail.code.as_ref()?)
    };
    match path.keys {
        [first, second, ..] => match (code(first), code(second)) {
            (Some(first), Some(second)) => first == second,
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests;
