//! The property check: the second gate, independent of any reviewed hash. It reads a
//! [`Residual`] (the handler and its closure) and says whether the code is safe to call:
//!
//! 1. **Read-only.** No store, `CopyObject`, `Increment`/`Decrement` or opcode target into a
//!    field unit, a region, a namespace `Name` or a buffer field over one: targets are locals,
//!    arguments and the method's own objects. An argument, a local or an object of the method
//!    that may hold a reference, or a buffer or package of the namespace (which a method is
//!    given as the object itself, not a copy), is no target either, nor are its elements and the
//!    fields over it: a store into an argument that holds a reference writes the object it
//!    refers to. No `Notify`, `Load`, `LoadTable`, `Unload`, `Fatal`, `Signal`, `Reset`, `Wait`,
//!    and no `Release` of an event. Fields are read only from EmbeddedControl and SystemMemory
//!    regions; any access to an index or bank field (which writes the index first) or to
//!    another address space fails. These rules hold for every term of the residual, whatever
//!    path reaches it.
//! 2. **Mutexes balanced on every path.** The held count of each mutex is followed along every
//!    path (as a set of states, at most [`MAX_STATES`]). `Acquire` with the timeout 0xFFFF may
//!    block forever; any other timeout forks into acquired and timed out, and the forms
//!    `If (Acquire (…) == Zero)`, `If (LNot (Acquire (…)))` and `Local = Acquire (…)` then a test
//!    of that local follow the right fork. A `Release` of a mutex not held, a return with a
//!    mutex held, a loop body that is not balanced, or a call back into a method being run fail.
//!    A loop body is followed until the states at its head no longer change. A callee is
//!    analysed for each held state it is called in, and composed.
//! 3. **No uninitialised local.** No `Local0`-`Local7` is read on a path before it is assigned
//!    (and no argument the method does not have).
//! 4. **Termination.** A loop needs a constant bound of at most [`MAX_ITERATIONS`]: a counter
//!    set to a constant just before it, tested against a constant it reaches, and stepped once
//!    per iteration; or the `While (One) { … Break }` of a `Switch`, which runs once. Sleeps and
//!    stalls add up, the bound times the body's, to at most [`MAX_SLEEP_US`] on every path.
//! 5. **Completeness.** Nothing undecoded, unresolved or refused in the residual, and the
//!    analysis within its bounds.
//!
//! It also records what the report shows of the code: the kinds of objects notified, the fields
//! read and written (by NameSeg), SystemIO ports, the longest sleep, and the specialisation's
//! facts.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::Namespace;
use super::namespace::{FieldKind, FieldUnit, Local, ObjId, ObjKind, Seg};
use super::parse::{Kind, op};
use super::specialise::{
    Callee, MAX_NESTING, Obj, Opnd, Residual, Term, is_target, resolve_ref, terms_exit_loop,
};

/// The most time the code may sleep or stall on one path, in microseconds.
pub const MAX_SLEEP_US: u64 = 50_000;

/// The most distinct states (held mutexes and pending acquire results) followed at once.
pub const MAX_STATES: usize = 64;

/// The most iterations a loop may have. A loop with no sleep still reads the EC or memory on
/// each one, and a bound in the millions is a stall.
pub const MAX_ITERATIONS: u64 = 10_000;

/// The timeout that makes `Acquire` wait forever.
const FOREVER: u16 = 0xFFFF;

/// Steps of the analysis before it gives up.
const MAX_STEPS: u64 = 1_000_000;

/// How deep calls may nest in the analysis (the specialiser allows 16).
const MAX_CALLS: u32 = 32;

const SYSTEM_MEMORY: u8 = 0;
const SYSTEM_IO: u8 = 1;
const EMBEDDED_CONTROL: u8 = 3;

/// Why the check fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Failure {
    /// Something undecoded, unresolved, refused or too complex.
    Incomplete,
    /// A store into a field, a region or a namespace object.
    Writes,
    /// An opcode with an effect (`Notify`, `Load`, `Signal` …).
    SideEffect(u16),
    /// A field of a region in another address space than EmbeddedControl and SystemMemory.
    Space(u8),
    /// An index or bank field.
    IndexedField,
    /// Sleeps over [`MAX_SLEEP_US`] on a path, or of a time not known.
    Sleep,
    MayBlockForever,
    ReleaseUnheld,
    MayHold,
    /// The mutexes cannot be followed: too many states, an unbalanced loop, an unknown mutex,
    /// recursion.
    MutexUnknown,
    Uninitialised,
    /// A loop without a constant bound.
    Unbounded,
    /// A method calls itself, directly or not.
    Recursion,
}

/// What the check found of mutexes, for the report: the first of may block forever, unknown,
/// release unheld and may hold that was found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MutexFact {
    /// No mutex is acquired or released.
    #[default]
    Unused,
    Balanced,
    MayHold,
    ReleaseUnheld,
    MayBlockForever,
    Unknown,
}

/// What the report shows of the code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// The kinds of the objects notified (`device`, `thermal-zone` …), never their names.
    pub notifies: BTreeSet<&'static str>,
    pub reads: BTreeSet<Seg>,
    pub writes: BTreeSet<Seg>,
    pub io_ports: BTreeSet<u64>,
    /// The longest a path sleeps and stalls, in microseconds.
    pub sleep_us: u64,
    pub dispatch_unfolded: bool,
    pub writes_arg: bool,
    pub loops: bool,
}

/// The result of the check.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Check {
    pub failures: BTreeSet<Failure>,
    pub mutex: MutexFact,
    pub facts: Facts,
}

impl Check {
    pub fn passes(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Checks the code of one call.
pub fn check(ns: &Namespace, residual: &Residual) -> Check {
    let mut checker = Checker {
        ns,
        residual,
        failures: BTreeSet::new(),
        facts: Facts {
            dispatch_unfolded: residual.facts.dispatch_unfolded,
            writes_arg: residual.facts.writes_arg,
            loops: residual.facts.loops,
            ..Facts::default()
        },
        uses_mutex: false,
        memo: HashMap::new(),
        holders: Vec::new(),
        calls: 0,
        nesting: 0,
        steps: 0,
    };
    if !residual.is_complete() {
        checker.fail(Failure::Incomplete);
    }
    match holders(ns, residual) {
        Some(holders) => checker.holders = holders,
        None => checker.fail(Failure::Incomplete),
    }
    // What does not depend on the path: every term of every method.
    for (index, routine) in residual.routines.iter().enumerate() {
        for term in &routine.terms {
            checker.scan(index, term);
        }
    }
    if let Some(handler) = residual.routines.first() {
        let entry = States::one(Key::default(), Facet::default());
        let exits = checker.block(0, &handler.terms, entry);
        let mut ends = exits.fall;
        ends.union(exits.ret);
        for (key, facet) in &ends.0 {
            if key.held.values().any(|count| *count > 0) {
                checker.fail(Failure::MayHold);
            }
            checker.facts.sleep_us = checker.facts.sleep_us.max(facet.sleep);
        }
        if checker.facts.sleep_us > MAX_SLEEP_US {
            checker.fail(Failure::Sleep);
        }
    } else {
        checker.fail(Failure::Incomplete);
    }
    let failures = checker.failures;
    // Once the mutexes could not be followed, what was found after that point is unsure too.
    let mutex = [
        (Failure::MayBlockForever, MutexFact::MayBlockForever),
        (Failure::MutexUnknown, MutexFact::Unknown),
        (Failure::ReleaseUnheld, MutexFact::ReleaseUnheld),
        (Failure::MayHold, MutexFact::MayHold),
    ]
    .into_iter()
    .find(|(failure, _)| failures.contains(failure))
    .map_or(
        if checker.uses_mutex {
            MutexFact::Balanced
        } else {
            MutexFact::Unused
        },
        |(_, fact)| fact,
    );
    Check {
        failures,
        mutex,
        facts: checker.facts,
    }
}

/// A variable of a method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Holder {
    Local(u8),
    Arg(u8),
    Own(usize),
}

impl Holder {
    fn of(term: &Term) -> Option<Self> {
        match term {
            Term::Local(index) => Some(Self::Local(*index)),
            Term::Arg(index) => Some(Self::Arg(*index)),
            Term::Own(index) => Some(Self::Own(*index)),
            _ => None,
        }
    }
}

/// For each method of the residual, its variables that may hold a reference or an object of
/// the namespace; `None` when that could not be worked out.
///
/// A reference comes from `RefOf`, `CondRefOf`, `Index` and `DerefOf` (the element of a
/// package may be one), and from a variable or a method that holds or returns one. A buffer or
/// package of the namespace reaches a method as the object itself when it is passed as an
/// argument; stored into a local it is copied. Followed through every store, declaration, call
/// and return of the residual, without regard to order (a variable is marked for the whole
/// method), until nothing changes.
fn holders(ns: &Namespace, residual: &Residual) -> Option<Vec<BTreeSet<Holder>>> {
    let count = residual.routines.len();
    let mut held: Vec<BTreeSet<Holder>> = vec![BTreeSet::new(); count];
    let mut returns = vec![Returns::default(); count];
    // A callee comes after its caller in the residual, so what an argument holds is followed
    // in one pass; what a method returns, and copies between variables, take one pass each.
    for _ in 0..MAX_PASSES {
        let mut changed = false;
        for (index, routine) in residual.routines.iter().enumerate() {
            let mut found: Vec<(usize, Holder)> = Vec::new();
            let mut returned = Returns::default();
            let flow = Flow {
                ns,
                held: &held,
                returns: &returns,
                routine: index,
                locals: &routine.locals,
            };
            for term in &routine.terms {
                term.walk(&mut |term| flow.visit(term, &mut found, &mut returned));
            }
            for (routine, holder) in found {
                changed |= held[routine].insert(holder);
            }
            let before = returns[index];
            returns[index].reference |= returned.reference;
            returns[index].shared |= returned.shared;
            changed |= returns[index] != before;
        }
        if !changed {
            return Some(held);
        }
    }
    None
}

/// The most passes of [`holders`] before the check gives up.
const MAX_PASSES: usize = 256;

/// What a method may return.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Returns {
    /// A reference, or a package that holds one.
    reference: bool,
    /// That, or an object of the namespace itself.
    shared: bool,
}

/// One method, for [`holders`].
struct Flow<'a> {
    ns: &'a Namespace,
    held: &'a [BTreeSet<Holder>],
    returns: &'a [Returns],
    routine: usize,
    locals: &'a [Local],
}

impl Flow<'_> {
    fn marked(&self, holder: Holder) -> bool {
        self.held[self.routine].contains(&holder)
    }

    fn visit(&self, term: &Term, found: &mut Vec<(usize, Holder)>, returned: &mut Returns) {
        fn operand(operands: &[Opnd], index: usize) -> Option<&Term> {
            match operands.get(index) {
                Some(Opnd::Term(term)) => Some(term),
                _ => None,
            }
        }
        match term {
            Term::Op(code @ (op::STORE | op::COPY_OBJECT), operands) => {
                let (Some(source), Some(target)) = (operand(operands, 0), operand(operands, 1))
                else {
                    return;
                };
                if let Some(holder) = Holder::of(target) {
                    // A Store into a `Name` that is not a package converts the value to the
                    // Name's type: it never holds a reference.
                    let converts = *code == op::STORE
                        && matches!(holder, Holder::Own(index) if !self.may_hold_references(index));
                    if !converts && self.reference(source) {
                        found.push((self.routine, holder));
                    }
                } else if let Term::Op(op::INDEX, inner) = target
                    && let Some(holder) = operand(inner, 0).and_then(Holder::of)
                    && self.shared(source)
                {
                    found.push((self.routine, holder));
                }
            }
            // A reference stored into the target.
            Term::Op(op::INDEX, operands) => {
                found.extend(
                    operand(operands, 2)
                        .and_then(Holder::of)
                        .map(|holder| (self.routine, holder)),
                );
            }
            Term::Op(op::COND_REF_OF, operands) => {
                found.extend(
                    operand(operands, 1)
                        .and_then(Holder::of)
                        .map(|holder| (self.routine, holder)),
                );
            }
            Term::Op(op::NAME, operands) => {
                if let [Opnd::Declared(index), Opnd::Term(data)] = operands.as_slice()
                    && self.reference(data)
                {
                    found.push((self.routine, Holder::Own(*index)));
                }
            }
            Term::Op(op::RETURN, operands) => {
                if let Some(value) = operand(operands, 0) {
                    returned.reference |= self.reference(value);
                    returned.shared |= self.shared(value);
                }
            }
            Term::Call(Callee::Spec(callee), args) => {
                for (position, arg) in args.iter().enumerate() {
                    if self.shared(arg) {
                        found.push((*callee, Holder::Arg(position as u8)));
                    }
                }
            }
            _ => {}
        }
    }

    /// The value of `term` may be a reference, or a package that holds one.
    fn reference(&self, term: &Term) -> bool {
        match term {
            Term::Int(_) | Term::String(_) | Term::Null | Term::Debug => false,
            Term::Local(_) | Term::Arg(_) | Term::Own(_) => {
                Holder::of(term).is_some_and(|holder| self.marked(holder))
            }
            Term::Global(id) => match &self.ns.object(*id).kind {
                ObjKind::Name(data) => matches!(
                    data.kind,
                    Kind::Op(op::PACKAGE | op::VAR_PACKAGE, _) | Kind::Name(_)
                ),
                ObjKind::Field(_) | ObjKind::BufferField(_) => false,
                _ => true,
            },
            Term::Call(Callee::Spec(callee), _) => self
                .returns
                .get(*callee)
                .is_none_or(|returns| returns.reference),
            Term::Op(op::PACKAGE | op::VAR_PACKAGE, operands) => {
                operands.iter().any(|operand| match operand {
                    Opnd::Terms(elements) => !elements.iter().all(constant),
                    _ => false,
                })
            }
            Term::Op(op::STORE | op::COPY_OBJECT, operands) => {
                matches!(operands.first(), Some(Opnd::Term(source)) if self.reference(source))
            }
            Term::Op(op::DEREF_OF, operands) => match operands.first() {
                Some(Opnd::Term(Term::Op(op::INDEX, inner))) => {
                    !matches!(inner.first(), Some(Opnd::Term(source)) if self.plain_elements(source))
                }
                _ => true,
            },
            Term::Op(op::TO_BUFFER | op::TO_INTEGER | op::TO_STRING, operands)
            | Term::Op(op::TO_HEX_STRING | op::TO_DECIMAL_STRING, operands) => {
                matches!(operands.first(), Some(Opnd::Term(source)) if self.reference(source))
            }
            Term::Op(code, _) => matches!(*code, op::REF_OF | op::COND_REF_OF | op::INDEX),
            Term::Call(..) | Term::Unresolved(_) | Term::Err => true,
        }
    }

    /// The elements of `source` are integers, or objects of the method or its caller that hold
    /// no reference: those of a variable not marked, of a namespace buffer, string or field,
    /// or of a constant. The elements of a namespace package are its own objects, and may be
    /// references.
    fn plain_elements(&self, source: &Term) -> bool {
        match source {
            Term::Local(_) | Term::Arg(_) | Term::Own(_) => {
                Holder::of(source).is_some_and(|holder| !self.marked(holder))
            }
            Term::Global(id) => match &self.ns.object(*id).kind {
                ObjKind::Name(data) => !matches!(
                    data.kind,
                    Kind::Op(op::PACKAGE | op::VAR_PACKAGE, _) | Kind::Name(_)
                ),
                ObjKind::Field(_) | ObjKind::BufferField(_) => true,
                _ => false,
            },
            term => constant(term),
        }
    }

    /// The method's object `index` may hold a reference: a package `Name`, or no `Name`.
    fn may_hold_references(&self, index: usize) -> bool {
        match self.locals.get(index).map(|local| &local.kind) {
            Some(ObjKind::Name(data)) => {
                matches!(data.kind, Kind::Op(op::PACKAGE | op::VAR_PACKAGE, _))
            }
            Some(ObjKind::BufferField(_) | ObjKind::Field(_)) => false,
            _ => true,
        }
    }

    /// The value of `term` may be a reference or an object of the namespace itself, not a copy
    /// (as an argument passes it, or a method returns it).
    fn shared(&self, term: &Term) -> bool {
        if self.reference(term) {
            return true;
        }
        match term {
            Term::Global(id) => !matches!(self.ns.object(*id).kind, ObjKind::Field(_)),
            Term::Call(Callee::Spec(callee), _) => self
                .returns
                .get(*callee)
                .is_none_or(|returns| returns.shared),
            Term::Op(op::DEREF_OF, operands) => match operands.first() {
                Some(Opnd::Term(Term::Op(op::INDEX, inner))) => {
                    !matches!(inner.first(), Some(Opnd::Term(source)) if self.plain_elements(source))
                }
                _ => true,
            },
            // A conversion to the type an object already has gives that object.
            Term::Op(
                op::TO_BUFFER
                | op::TO_INTEGER
                | op::TO_STRING
                | op::TO_HEX_STRING
                | op::TO_DECIMAL_STRING
                | op::STORE
                | op::COPY_OBJECT,
                operands,
            ) => matches!(operands.first(), Some(Opnd::Term(source)) if self.shared(source)),
            _ => false,
        }
    }
}

/// Data that holds no reference: an integer, a string, a buffer of constant size, or a package
/// of these.
fn constant(term: &Term) -> bool {
    match term {
        Term::Int(_) | Term::String(_) => true,
        Term::Op(op::BUFFER, operands) => {
            matches!(operands.first(), Some(Opnd::Term(Term::Int(_))))
        }
        Term::Op(op::PACKAGE | op::VAR_PACKAGE, operands) => {
            operands.iter().all(|operand| match operand {
                Opnd::Byte(_) | Opnd::Term(Term::Int(_)) => true,
                Opnd::Terms(elements) => elements.iter().all(constant),
                _ => false,
            })
        }
        _ => false,
    }
}

/// A mutex: of the namespace, or declared in a method of the residual.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum MutexKey {
    Global(ObjId),
    Own { routine: usize, local: usize },
}

type Held = BTreeMap<MutexKey, u32>;

/// For each local, the mutex whose `Acquire` result it holds, and whether that acquire
/// succeeded on this path.
type Pending = [Option<(MutexKey, bool)>; 8];

/// What tells paths apart.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    held: Held,
    pending: Pending,
}

/// What paths with the same [`Key`] share once they join: the locals assigned on all of them,
/// and the longest sleep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Facet {
    /// Bit i: Local i is assigned.
    init: u8,
    sleep: u64,
}

#[derive(Clone, Debug, Default)]
struct States(BTreeMap<Key, Facet>);

impl States {
    fn one(key: Key, facet: Facet) -> Self {
        Self(BTreeMap::from([(key, facet)]))
    }

    fn insert(&mut self, key: Key, facet: Facet) {
        self.0
            .entry(key)
            .and_modify(|joined| {
                joined.init &= facet.init;
                joined.sleep = joined.sleep.max(facet.sleep);
            })
            .or_insert(facet);
    }

    fn union(&mut self, other: Self) {
        for (key, facet) in other.0 {
            self.insert(key, facet);
        }
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn map(self, mut change: impl FnMut(&mut Key, &mut Facet)) -> Self {
        let mut out = Self::default();
        for (mut key, mut facet) in self.0 {
            change(&mut key, &mut facet);
            out.insert(key, facet);
        }
        out
    }

    fn filter(&self, mut keep: impl FnMut(&Key) -> bool) -> Self {
        Self(
            self.0
                .iter()
                .filter(|(key, _)| keep(key))
                .map(|(key, facet)| (key.clone(), *facet))
                .collect(),
        )
    }

    fn max_sleep(&self) -> u64 {
        self.0.values().map(|facet| facet.sleep).max().unwrap_or(0)
    }
}

/// Where the paths through a list of terms go.
#[derive(Debug, Default)]
struct Exits {
    fall: States,
    ret: States,
    brk: States,
    cont: States,
}

impl Exits {
    fn merge(&mut self, other: Self) {
        self.fall.union(other.fall);
        self.ret.union(other.ret);
        self.brk.union(other.brk);
        self.cont.union(other.cont);
    }
}

struct Checker<'a> {
    ns: &'a Namespace,
    residual: &'a Residual,
    failures: BTreeSet<Failure>,
    facts: Facts,
    uses_mutex: bool,
    /// The ends of each callee for each held state it was called in: the held state and the
    /// time slept.
    memo: HashMap<(usize, Held), Vec<(Held, u64)>>,
    /// For each method, the variables that may hold a reference or a namespace object.
    holders: Vec<BTreeSet<Holder>>,
    calls: u32,
    /// How deep the analysis recurses, calls included (the specialiser bounds each method, but
    /// a method it reused may be called deeper than where it was specialised).
    nesting: u32,
    steps: u64,
}

impl Checker<'_> {
    fn fail(&mut self, failure: Failure) {
        self.failures.insert(failure);
    }

    /// Counts a step; false once the analysis has taken too many.
    fn step(&mut self) -> bool {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            self.fail(Failure::Incomplete);
            return false;
        }
        true
    }

    /// Counts a step and one level deeper; false, and the analysis incomplete, past either
    /// bound. Every `true` is paired with a `self.nesting -= 1`.
    fn enter(&mut self) -> bool {
        if !self.step() {
            return false;
        }
        if self.nesting >= MAX_NESTING {
            self.fail(Failure::Incomplete);
            return false;
        }
        self.nesting += 1;
        true
    }

    fn cap(&mut self, mut states: States) -> States {
        if states.0.len() > MAX_STATES {
            self.fail(Failure::MutexUnknown);
            if let Some(key) = states.0.keys().nth(MAX_STATES).cloned() {
                states.0.split_off(&key);
            }
        }
        states
    }

    fn argc(&self, routine: usize) -> u8 {
        self.residual.routines[routine].argc
    }

    fn locals(&self, routine: usize) -> &[Local] {
        &self.residual.routines[routine].locals
    }

    /// The variable may hold a reference or a namespace object.
    fn shared(&self, routine: usize, holder: Holder) -> bool {
        self.holders
            .get(routine)
            .is_none_or(|holders| holders.contains(&holder))
    }

    // What does not depend on the path.

    /// The reads, stores and effects of a term and of every term below it.
    fn scan(&mut self, routine: usize, term: &Term) {
        if !self.enter() {
            return;
        }
        self.scan_here(routine, term);
        self.nesting -= 1;
    }

    fn scan_here(&mut self, routine: usize, term: &Term) {
        match term {
            Term::Global(id) => {
                if let ObjKind::Field(unit) = &self.ns.object(*id).kind {
                    let seg = self.ns.object(*id).path.last().copied();
                    self.field(unit, seg, &[], false);
                }
            }
            Term::Own(local) => {
                let locals = self.residual.routines[routine].locals.as_slice();
                if let Some(Local {
                    kind: ObjKind::Field(unit),
                    path,
                    ..
                }) = locals.get(*local)
                {
                    self.field(unit, path.last().copied(), locals, false);
                }
            }
            Term::Unresolved(_) | Term::Err => self.fail(Failure::Incomplete),
            Term::Call(callee, args) => {
                if matches!(callee, Callee::Refused(_)) {
                    self.fail(Failure::Incomplete);
                }
                for arg in args {
                    self.scan(routine, arg);
                }
            }
            Term::Op(code, operands) => {
                self.effect(routine, *code, operands);
                for (index, operand) in operands.iter().enumerate() {
                    match operand {
                        Opnd::Term(term)
                            if is_target(*code, index)
                                || matches!(*code, op::INCREMENT | op::DECREMENT) =>
                        {
                            self.target(routine, term);
                        }
                        Opnd::Term(term) => self.scan(routine, term),
                        // Package elements are references, not reads.
                        Opnd::Terms(_) if matches!(*code, op::PACKAGE | op::VAR_PACKAGE) => {}
                        Opnd::Terms(terms) | Opnd::Else(terms) => {
                            for term in terms {
                                self.scan(routine, term);
                            }
                        }
                        Opnd::Fields(_)
                        | Opnd::Byte(_)
                        | Opnd::Word(_)
                        | Opnd::DWord(_)
                        | Opnd::Declared(_)
                        | Opnd::Bytes(_) => {}
                    }
                }
            }
            Term::Int(_)
            | Term::String(_)
            | Term::Local(_)
            | Term::Arg(_)
            | Term::Debug
            | Term::Null => {}
        }
    }

    /// The opcodes with an effect beyond their value and targets.
    fn effect(&mut self, routine: usize, code: u16, operands: &[Opnd]) {
        match code {
            op::NOTIFY => {
                self.fail(Failure::SideEffect(code));
                let kind = match operands.first() {
                    Some(Opnd::Term(Term::Global(id))) => match self.ns.object(*id).kind {
                        ObjKind::Device => "device",
                        ObjKind::Processor => "processor",
                        ObjKind::ThermalZone => "thermal-zone",
                        ObjKind::PowerResource => "power-resource",
                        _ => "other",
                    },
                    _ => "other",
                };
                self.facts.notifies.insert(kind);
            }
            op::LOAD
            | op::LOAD_TABLE
            | op::UNLOAD
            | op::FATAL
            | op::SIGNAL
            | op::RESET
            | op::WAIT => self.fail(Failure::SideEffect(code)),
            op::RELEASE => {
                let event = match operands.first() {
                    Some(Opnd::Term(Term::Global(id))) => {
                        matches!(self.ns.object(*id).kind, ObjKind::Event)
                    }
                    Some(Opnd::Term(Term::Own(local))) => matches!(
                        self.locals(routine).get(*local).map(|local| &local.kind),
                        Some(ObjKind::Event)
                    ),
                    _ => false,
                };
                if event {
                    self.fail(Failure::SideEffect(code));
                }
            }
            _ => {}
        }
    }

    /// A store into `target`.
    fn target(&mut self, routine: usize, target: &Term) {
        match target {
            Term::Local(_) | Term::Null | Term::Debug => {}
            // A store into an argument that holds a reference writes the object it refers to.
            Term::Arg(index) => {
                if self.shared(routine, Holder::Arg(*index)) {
                    self.fail(Failure::Writes);
                }
            }
            Term::Own(local) => self.write_own(routine, *local),
            Term::Global(id) => self.write_global(*id),
            Term::Op(op::INDEX, operands) => {
                if let Some(Opnd::Term(index)) = operands.get(1) {
                    self.scan(routine, index);
                }
                match operands.first() {
                    Some(Opnd::Term(source @ (Term::Local(_) | Term::Arg(_) | Term::Own(_)))) => {
                        if Holder::of(source).is_some_and(|holder| self.shared(routine, holder)) {
                            self.fail(Failure::Writes);
                        } else if let Term::Own(local) = source {
                            self.write_own(routine, *local);
                        }
                    }
                    Some(Opnd::Term(Term::Global(id))) => self.write_global(*id),
                    _ => self.fail(Failure::Writes),
                }
            }
            Term::Unresolved(_) | Term::Err => self.fail(Failure::Incomplete),
            _ => self.fail(Failure::Writes),
        }
    }

    fn write_global(&mut self, id: ObjId) {
        let object = self.ns.object(id);
        match &object.kind {
            ObjKind::Field(unit) => {
                let seg = object.path.last().copied();
                self.field(unit, seg, &[], true);
            }
            _ => self.fail(Failure::Writes),
        }
    }

    fn write_own(&mut self, routine: usize, local: usize) {
        let locals = self.residual.routines[routine].locals.as_slice();
        let Some(object) = locals.get(local) else {
            return self.fail(Failure::Incomplete);
        };
        match &object.kind {
            ObjKind::Name(_) => {}
            // A field over an argument, a local or the method's own buffer, none of which holds
            // a reference or a namespace object.
            ObjKind::BufferField(field) => {
                let source = match &field.source.kind {
                    Kind::Arg(index) => Some(Holder::Arg(*index)),
                    Kind::Local(index) => Some(Holder::Local(*index)),
                    Kind::Name(name) => match name.to {
                        super::Resolved::Local(source)
                            if matches!(
                                locals.get(source).map(|local| &local.kind),
                                Some(ObjKind::Name(_) | ObjKind::BufferField(_))
                            ) =>
                        {
                            Some(Holder::Own(source))
                        }
                        _ => None,
                    },
                    _ => None,
                };
                if source.is_none_or(|source| self.shared(routine, source)) {
                    self.fail(Failure::Writes);
                }
            }
            ObjKind::Field(unit) => self.field(unit, object.path.last().copied(), locals, true),
            _ => self.fail(Failure::Writes),
        }
    }

    /// An access to a field unit.
    fn field(&mut self, unit: &FieldUnit, seg: Option<Seg>, locals: &[Local], write: bool) {
        if write {
            self.fail(Failure::Writes);
            self.facts.writes.extend(seg);
        } else {
            self.facts.reads.extend(seg);
        }
        let FieldKind::Region(name) = &unit.kind else {
            return self.fail(Failure::IndexedField);
        };
        let region = match resolve_ref(self.ns, locals, name) {
            Some(Obj::Global(id)) => match &self.ns.object(id).kind {
                ObjKind::Region(region) => Some(region),
                _ => None,
            },
            Some(Obj::Own(index)) => match locals.get(index).map(|local| &local.kind) {
                Some(ObjKind::Region(region)) => Some(region),
                _ => None,
            },
            None => None,
        };
        let Some(region) = region else {
            return self.fail(Failure::Incomplete);
        };
        if region.space == SYSTEM_IO {
            let base = match &region.offset.kind {
                Kind::Int { value, .. } => Some(*value),
                Kind::Name(name) => self
                    .ns
                    .definite(name.to)
                    .ok()
                    .and_then(|id| self.ns.object(id).kind.constant()),
                _ => None,
            };
            if let Some(base) = base {
                self.facts
                    .io_ports
                    .insert(base.saturating_add(u64::from(unit.bit_offset / 8)));
            }
        }
        if region.space != SYSTEM_MEMORY && region.space != EMBEDDED_CONTROL {
            self.fail(Failure::Space(region.space));
        }
    }

    // What depends on the path: mutexes, locals assigned, sleeps.

    fn block(&mut self, routine: usize, terms: &[Term], states: States) -> Exits {
        let mut exits = Exits::default();
        let mut current = states;
        for index in 0..terms.len() {
            if current.is_empty() || !self.enter() {
                break;
            }
            let found = self.statement(routine, terms, index, current);
            self.nesting -= 1;
            exits.ret.union(found.ret);
            exits.brk.union(found.brk);
            exits.cont.union(found.cont);
            current = self.cap(found.fall);
        }
        exits.fall = current;
        exits
    }

    fn statement(&mut self, routine: usize, list: &[Term], index: usize, states: States) -> Exits {
        let term = &list[index];
        match term {
            Term::Op(op::IF, operands) => {
                let (Some(Opnd::Term(predicate)), Some(Opnd::Terms(then))) =
                    (operands.first(), operands.get(1))
                else {
                    self.fail(Failure::Incomplete);
                    return Exits {
                        fall: states,
                        ..Exits::default()
                    };
                };
                let otherwise = match operands.get(2) {
                    Some(Opnd::Else(terms)) => terms.as_slice(),
                    _ => &[],
                };
                let (yes, no) = self.condition(routine, predicate, states);
                let mut exits = self.block(routine, then, yes);
                exits.merge(self.block(routine, otherwise, no));
                exits.fall = self.cap(exits.fall);
                exits
            }
            Term::Op(op::WHILE, operands) => self.loop_(routine, list, index, operands, states),
            Term::Op(op::RETURN, operands) => {
                let ret = match operands.first() {
                    Some(Opnd::Term(value)) => self.expr(routine, value, states),
                    _ => states,
                };
                Exits {
                    ret,
                    ..Exits::default()
                }
            }
            Term::Op(op::BREAK, _) => Exits {
                brk: states,
                ..Exits::default()
            },
            Term::Op(op::CONTINUE, _) => Exits {
                cont: states,
                ..Exits::default()
            },
            term => Exits {
                fall: self.expr(routine, term, states),
                ..Exits::default()
            },
        }
    }

    /// The paths on which a condition is true and false. The results of `Acquire` are followed
    /// into the arm they lead to.
    fn condition(&mut self, routine: usize, predicate: &Term, states: States) -> (States, States) {
        match predicate {
            Term::Op(op::LNOT, operands) => {
                if let Some(Opnd::Term(inner)) = operands.first() {
                    let (yes, no) = self.condition(routine, inner, states);
                    return (no, yes);
                }
            }
            Term::Op(op::LEQUAL, operands) => {
                if let [Opnd::Term(a), Opnd::Term(b)] = operands.as_slice() {
                    let other = match (a, b) {
                        (Term::Int(0), other) | (other, Term::Int(0)) => Some(other),
                        _ => None,
                    };
                    match other {
                        Some(Term::Op(op::ACQUIRE, acquire)) => {
                            let (_, acquired, timed_out) = self.acquire(routine, acquire, states);
                            return (acquired, timed_out);
                        }
                        Some(Term::Local(local)) => {
                            self.read_local(*local, &states);
                            return split(&states, *local);
                        }
                        _ => {}
                    }
                }
            }
            // Acquire returns non-zero when it timed out.
            Term::Op(op::ACQUIRE, acquire) => {
                let (_, acquired, timed_out) = self.acquire(routine, acquire, states);
                return (timed_out, acquired);
            }
            Term::Local(local) => {
                self.read_local(*local, &states);
                let (acquired, timed_out) = split(&states, *local);
                return (timed_out, acquired);
            }
            _ => {}
        }
        let states = self.expr(routine, predicate, states);
        (states.clone(), states)
    }

    /// A loop: its body is followed from the states at its head, and again from every state
    /// a pass through it brings back to the head that was not there yet (or with fewer locals
    /// assigned), until there is none.
    fn loop_(
        &mut self,
        routine: usize,
        list: &[Term],
        index: usize,
        operands: &[Opnd],
        states: States,
    ) -> Exits {
        let (Some(Opnd::Term(predicate)), Some(Opnd::Terms(body))) =
            (operands.first(), operands.get(1))
        else {
            self.fail(Failure::Incomplete);
            return Exits {
                fall: states,
                ..Exits::default()
            };
        };
        let bound = bound(list, index, predicate, body, self.ns.width().mask());
        if bound.is_none() {
            self.fail(Failure::Unbounded);
        }
        // A constant condition is never false: the loop is left only by a Break.
        let forever = matches!(predicate, Term::Int(value) if *value != 0);
        let entry = self.expr(routine, predicate, states);
        let base = entry.max_sleep();
        let entry_held: BTreeSet<Held> = entry.0.keys().map(|key| key.held.clone()).collect();
        let mut head = entry.map(|_, facet| facet.sleep = 0);
        let mut pending = head.clone();
        let mut each = 0u64;
        let mut brk = States::default();
        let mut ret = States::default();
        while !pending.is_empty() {
            let exits = self.block(routine, body, pending);
            each = each
                .max(exits.fall.max_sleep())
                .max(exits.cont.max_sleep())
                .max(exits.brk.max_sleep())
                .max(exits.ret.max_sleep());
            brk.union(exits.brk);
            ret.union(exits.ret);
            let mut iteration = exits.fall;
            iteration.union(exits.cont);
            let iteration = iteration.map(|_, facet| facet.sleep = 0);
            if iteration
                .0
                .keys()
                .any(|key| !entry_held.contains(&key.held))
            {
                self.fail(Failure::MutexUnknown);
                head.union(iteration);
                break;
            }
            let again = self.expr(routine, predicate, iteration);
            pending = States::default();
            for (key, facet) in again.0 {
                match head.0.get_mut(&key) {
                    // Every local assigned there is assigned here too: nothing new.
                    Some(seen) if seen.init & facet.init == seen.init => {}
                    Some(seen) => {
                        seen.init &= facet.init;
                        pending.insert(key, *seen);
                    }
                    None => {
                        head.insert(key.clone(), facet);
                        pending.insert(key, facet);
                    }
                }
            }
            if head.0.len() > MAX_STATES {
                self.fail(Failure::MutexUnknown);
                break;
            }
            if !self.step() {
                break;
            }
        }
        let total = base.saturating_add(each.saturating_mul(bound.unwrap_or(1)));
        if total > MAX_SLEEP_US {
            self.fail(Failure::Sleep);
        }
        let mut fall = if forever { States::default() } else { head };
        fall.union(brk);
        let fall = fall.map(|_, facet| facet.sleep = total);
        let ret = ret.map(|_, facet| facet.sleep = total);
        Exits {
            fall: self.cap(fall),
            ret,
            ..Exits::default()
        }
    }

    /// Evaluates a term for its reads of locals and its effects on mutexes and time.
    fn expr(&mut self, routine: usize, term: &Term, states: States) -> States {
        if !self.enter() {
            return states;
        }
        let states = self.expr_here(routine, term, states);
        self.nesting -= 1;
        states
    }

    fn expr_here(&mut self, routine: usize, term: &Term, states: States) -> States {
        match term {
            Term::Int(_)
            | Term::String(_)
            | Term::Debug
            | Term::Null
            | Term::Global(_)
            | Term::Own(_) => states,
            Term::Local(local) => {
                self.read_local(*local, &states);
                states
            }
            Term::Arg(arg) => {
                if *arg >= self.argc(routine) {
                    self.fail(Failure::Uninitialised);
                }
                states
            }
            Term::Unresolved(_) | Term::Err => {
                self.fail(Failure::Incomplete);
                states
            }
            Term::Call(callee, args) => {
                let mut states = states;
                for arg in args {
                    states = self.expr(routine, arg, states);
                }
                self.call(callee, states)
            }
            Term::Op(code, operands) => self.op(routine, *code, operands, states),
        }
    }

    fn op(&mut self, routine: usize, code: u16, operands: &[Opnd], states: States) -> States {
        let term = |index: usize| match operands.get(index) {
            Some(Opnd::Term(term)) => Some(term),
            _ => None,
        };
        match code {
            op::STORE | op::COPY_OBJECT => {
                let (Some(source), Some(target)) = (term(0), term(1)) else {
                    self.fail(Failure::Incomplete);
                    return states;
                };
                if let (Term::Op(op::ACQUIRE, acquire), Term::Local(local)) = (source, target) {
                    let bit = 1u8 << local;
                    let local = usize::from(*local);
                    let (key, acquired, timed_out) = self.acquire(routine, acquire, states);
                    let mut states = acquired.map(|state, facet| {
                        state.pending[local] = key.map(|key| (key, true));
                        facet.init |= bit;
                    });
                    states.union(timed_out.map(|state, facet| {
                        state.pending[local] = key.map(|key| (key, false));
                        facet.init |= bit;
                    }));
                    return states;
                }
                let states = self.expr(routine, source, states);
                self.write(routine, target, states)
            }
            op::INCREMENT | op::DECREMENT => {
                let Some(target) = term(0) else {
                    self.fail(Failure::Incomplete);
                    return states;
                };
                let states = self.expr(routine, target, states);
                self.write(routine, target, states)
            }
            op::ACQUIRE => {
                let (_, mut acquired, timed_out) = self.acquire(routine, operands, states);
                acquired.union(timed_out);
                acquired
            }
            op::RELEASE => self.release(routine, term(0), states),
            op::SLEEP | op::STALL => {
                let Some(time) = term(0) else {
                    self.fail(Failure::Incomplete);
                    return states;
                };
                let states = self.expr(routine, time, states);
                let Term::Int(time) = time else {
                    self.fail(Failure::Sleep);
                    return states;
                };
                let us = if code == op::SLEEP {
                    time.saturating_mul(1000)
                } else {
                    *time
                };
                let states = states.map(|_, facet| facet.sleep = facet.sleep.saturating_add(us));
                if states.max_sleep() > MAX_SLEEP_US {
                    self.fail(Failure::Sleep);
                }
                states
            }
            op::NOTIFY => match term(1) {
                Some(value) => self.expr(routine, value, states),
                None => states,
            },
            _ => self.operands(routine, code, operands, states),
        }
    }

    /// The operands of an opcode in order, then its stores into its targets.
    fn operands(&mut self, routine: usize, code: u16, operands: &[Opnd], states: States) -> States {
        let mut states = states;
        let mut targets = Vec::new();
        for (index, operand) in operands.iter().enumerate() {
            match operand {
                Opnd::Term(term) if is_target(code, index) => targets.push(term),
                Opnd::Term(term) => states = self.expr(routine, term, states),
                // Package elements are references, not reads.
                Opnd::Terms(_) if matches!(code, op::PACKAGE | op::VAR_PACKAGE) => {}
                Opnd::Terms(terms) | Opnd::Else(terms) => {
                    for term in terms {
                        states = self.expr(routine, term, states);
                    }
                }
                Opnd::Fields(_)
                | Opnd::Byte(_)
                | Opnd::Word(_)
                | Opnd::DWord(_)
                | Opnd::Declared(_)
                | Opnd::Bytes(_) => {}
            }
        }
        for target in targets {
            states = self.write(routine, target, states);
        }
        states
    }

    fn read_local(&mut self, local: u8, states: &States) {
        let bit = 1u8 << local;
        if states.0.values().any(|facet| facet.init & bit == 0) {
            self.fail(Failure::Uninitialised);
        }
    }

    /// A store into `target`: what it reads, and the local it assigns.
    fn write(&mut self, routine: usize, target: &Term, states: States) -> States {
        match target {
            Term::Local(local) => {
                let bit = 1u8 << local;
                let local = usize::from(*local);
                states.map(|key, facet| {
                    facet.init |= bit;
                    key.pending[local] = None;
                })
            }
            Term::Op(_, operands) => {
                let mut states = states;
                for operand in operands {
                    match operand {
                        Opnd::Term(Term::Local(local)) => self.read_local(*local, &states),
                        Opnd::Term(term) => states = self.expr(routine, term, states),
                        _ => {}
                    }
                }
                states
            }
            _ => states,
        }
    }

    fn mutex(&self, routine: usize, term: &Term) -> Option<MutexKey> {
        match term {
            Term::Global(id) => matches!(self.ns.object(*id).kind, ObjKind::Mutex { .. })
                .then_some(MutexKey::Global(*id)),
            Term::Own(local) => matches!(
                self.locals(routine).get(*local).map(|local| &local.kind),
                Some(ObjKind::Mutex { .. })
            )
            .then_some(MutexKey::Own {
                routine,
                local: *local,
            }),
            _ => None,
        }
    }

    /// `Acquire (mutex, timeout)`: the mutex, and the paths where it was acquired and where it
    /// timed out.
    fn acquire(
        &mut self,
        routine: usize,
        operands: &[Opnd],
        states: States,
    ) -> (Option<MutexKey>, States, States) {
        let (Some(Opnd::Term(mutex)), Some(Opnd::Word(timeout))) =
            (operands.first(), operands.get(1))
        else {
            self.fail(Failure::Incomplete);
            return (None, states.clone(), states);
        };
        let Some(key) = self.mutex(routine, mutex) else {
            self.fail(Failure::MutexUnknown);
            return (None, states.clone(), states);
        };
        self.uses_mutex = true;
        let acquired = states.clone().map(|state, _| {
            *state.held.entry(key).or_insert(0) += 1;
        });
        if *timeout == FOREVER {
            self.fail(Failure::MayBlockForever);
            return (Some(key), acquired, States::default());
        }
        (Some(key), acquired, states)
    }

    fn release(&mut self, routine: usize, mutex: Option<&Term>, states: States) -> States {
        let Some(mutex) = mutex else {
            self.fail(Failure::Incomplete);
            return states;
        };
        let Some(key) = self.mutex(routine, mutex) else {
            // The release of an event fails as an effect ([`Self::effect`]).
            let event = match mutex {
                Term::Global(id) => matches!(self.ns.object(*id).kind, ObjKind::Event),
                Term::Own(local) => matches!(
                    self.locals(routine).get(*local).map(|local| &local.kind),
                    Some(ObjKind::Event)
                ),
                _ => false,
            };
            if !event {
                self.fail(Failure::MutexUnknown);
            }
            return states;
        };
        self.uses_mutex = true;
        let mut unheld = false;
        let states = states.map(|state, _| match state.held.get_mut(&key) {
            Some(count) if *count > 1 => *count -= 1,
            Some(_) => {
                state.held.remove(&key);
            }
            None => unheld = true,
        });
        if unheld {
            self.fail(Failure::ReleaseUnheld);
        }
        states
    }

    fn call(&mut self, callee: &Callee, states: States) -> States {
        let index = match callee {
            Callee::Spec(index) => *index,
            Callee::Back(_) => {
                self.fail(Failure::Recursion);
                self.fail(Failure::MutexUnknown);
                return states;
            }
            Callee::Refused(_) => {
                self.fail(Failure::Incomplete);
                return states;
            }
        };
        let residual = self.residual;
        let Some(routine) = residual.routines.get(index) else {
            self.fail(Failure::Incomplete);
            return states;
        };
        if self.calls >= MAX_CALLS {
            self.fail(Failure::Incomplete);
            return states;
        }
        let mut out = States::default();
        for (key, facet) in states.0 {
            let memo_key = (index, key.held.clone());
            let ends = match self.memo.get(&memo_key) {
                Some(ends) => ends.clone(),
                None => {
                    self.calls += 1;
                    let entry = States::one(
                        Key {
                            held: key.held.clone(),
                            pending: Pending::default(),
                        },
                        Facet::default(),
                    );
                    let exits = self.block(index, &routine.terms, entry);
                    self.calls -= 1;
                    let mut ends = exits.fall;
                    ends.union(exits.ret);
                    let ends: Vec<(Held, u64)> = ends
                        .0
                        .into_iter()
                        .map(|(key, facet)| (key.held, facet.sleep))
                        .collect();
                    self.memo.insert(memo_key, ends.clone());
                    ends
                }
            };
            for (held, sleep) in ends {
                out.insert(
                    Key {
                        held,
                        pending: key.pending,
                    },
                    Facet {
                        init: facet.init,
                        sleep: facet.sleep.saturating_add(sleep),
                    },
                );
            }
        }
        if out.max_sleep() > MAX_SLEEP_US {
            self.fail(Failure::Sleep);
        }
        self.cap(out)
    }
}

/// The paths where the local holding an `Acquire` result says acquired (it is zero), and where
/// it says timed out. A path where the local holds no such result goes both ways.
fn split(states: &States, local: u8) -> (States, States) {
    let local = usize::from(local);
    let acquired = states.filter(|key| !matches!(key.pending[local], Some((_, false))));
    let timed_out = states.filter(|key| !matches!(key.pending[local], Some((_, true))));
    (acquired, timed_out)
}

/// The direction a loop counter moves in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Count {
    /// Up while below this limit.
    Up(u64),
    /// Down while not zero.
    Down,
}

/// The number of iterations of the loop at `list[index]`, if it has a constant bound of at most
/// [`MAX_ITERATIONS`]: the `While (One) { … Break }` of a `Switch` with no `Continue` runs once;
/// otherwise a local set to a constant before the loop (and not written in between), tested
/// against a constant, stepped once at the top level of the body, written nowhere else in it,
/// and no `Continue` that could skip the step. `mask` is `Ones` of the tables' integers.
fn bound(list: &[Term], index: usize, predicate: &Term, body: &[Term], mask: u64) -> Option<u64> {
    if matches!(predicate, Term::Int(value) if *value != 0)
        && matches!(body.last(), Some(Term::Op(op::BREAK, _)))
        && !terms_exit_loop(body, op::CONTINUE)
    {
        return Some(1);
    }
    let (local, count) = counter(predicate, mask)?;
    let start = list[..index].iter().rev().find_map(|term| {
        if let Term::Op(op::STORE, operands) = term
            && let [
                Opnd::Term(Term::Int(start)),
                Opnd::Term(Term::Local(written)),
            ] = operands.as_slice()
            && *written == local
        {
            return Some(Some(*start));
        }
        (writes_local(term, local) > 0).then_some(None)
    })??;
    if terms_exit_loop(body, op::CONTINUE) {
        return None;
    }
    let steps = body
        .iter()
        .filter(|term| is_step(term, local, count))
        .count();
    let writes: usize = body.iter().map(|term| writes_local(term, local)).sum();
    if steps != 1 || writes != 1 {
        return None;
    }
    let iterations = match count {
        Count::Up(limit) => limit.saturating_sub(start),
        Count::Down => start,
    };
    (iterations <= MAX_ITERATIONS).then_some(iterations)
}

/// The local a loop condition counts with, and how. `Local <= Ones` is always true, so it is no
/// bound.
fn counter(predicate: &Term, mask: u64) -> Option<(u8, Count)> {
    let operand = |operands: &[Opnd], index: usize| match operands.get(index) {
        Some(Opnd::Term(term)) => Some(term.clone()),
        _ => None,
    };
    match predicate {
        Term::Local(local) => Some((*local, Count::Down)),
        Term::Op(code, operands) => {
            let (a, b) = (operand(operands, 0), operand(operands, 1));
            match (*code, a, b) {
                (op::LLESS, Some(Term::Local(l)), Some(Term::Int(n)))
                | (op::LGREATER, Some(Term::Int(n)), Some(Term::Local(l))) => {
                    Some((l, Count::Up(n)))
                }
                (op::LGREATER, Some(Term::Local(l)), Some(Term::Int(0)))
                | (op::LLESS, Some(Term::Int(0)), Some(Term::Local(l))) => Some((l, Count::Down)),
                (op::LNOT, Some(Term::Op(inner, operands)), _) => {
                    let (a, b) = (operand(&operands, 0), operand(&operands, 1));
                    match (inner, a, b) {
                        // LLessEqual.
                        (op::LGREATER, Some(Term::Local(l)), Some(Term::Int(n)))
                        | (op::LLESS, Some(Term::Int(n)), Some(Term::Local(l)))
                            if n < mask =>
                        {
                            Some((l, Count::Up(n + 1)))
                        }
                        // LNotEqual zero.
                        (op::LEQUAL, Some(Term::Local(l)), Some(Term::Int(0)))
                        | (op::LEQUAL, Some(Term::Int(0)), Some(Term::Local(l))) => {
                            Some((l, Count::Down))
                        }
                        _ => None,
                    }
                }
                (op::LAND, Some(a), Some(b)) => counter(&a, mask).or_else(|| counter(&b, mask)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// One step of the counter: `Increment (Local)`, `Local = Local + 1` or
/// `Add (Local, 1, Local)` (and the same downward).
fn is_step(term: &Term, local: u8, count: Count) -> bool {
    let (single, arithmetic) = match count {
        Count::Up(_) => (op::INCREMENT, op::ADD),
        Count::Down => (op::DECREMENT, op::SUBTRACT),
    };
    let me = Term::Local(local);
    let Term::Op(code, operands) = term else {
        return false;
    };
    let terms: Vec<&Term> = operands
        .iter()
        .filter_map(|operand| match operand {
            Opnd::Term(term) => Some(term),
            _ => None,
        })
        .collect();
    match (*code, terms.as_slice()) {
        (code, [target]) if code == single => **target == me,
        (code, [a, Term::Int(1), target]) if code == arithmetic => **a == me && **target == me,
        (op::STORE, [Term::Op(code, inner), target]) if *code == arithmetic && **target == me => {
            matches!(
                inner.as_slice(),
                [Opnd::Term(a), Opnd::Term(Term::Int(1)), Opnd::Term(Term::Null)] if *a == me
            )
        }
        _ => false,
    }
}

/// How many times a term writes `Local local` (or takes a reference to it).
fn writes_local(term: &Term, local: u8) -> usize {
    let me = Term::Local(local);
    match term {
        Term::Call(_, args) => args.iter().map(|arg| writes_local(arg, local)).sum(),
        Term::Op(code, operands) => {
            let mut count = 0;
            for (index, operand) in operands.iter().enumerate() {
                match operand {
                    Opnd::Term(term) => {
                        let written = is_target(*code, index)
                            || matches!(*code, op::INCREMENT | op::DECREMENT | op::REF_OF);
                        if written && *term == me {
                            count += 1;
                        }
                        count += writes_local(term, local);
                    }
                    Opnd::Terms(terms) | Opnd::Else(terms) => {
                        count += terms
                            .iter()
                            .map(|term| writes_local(term, local))
                            .sum::<usize>();
                    }
                    _ => {}
                }
            }
            count
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aml::asm::{self, Aml};
    use crate::aml::specialise::testing::{Machine, fan_arm, load, run, wmab};

    fn check_on(machine: &Machine, wmi: &[Aml], method: u8, input: &[u8]) -> Check {
        let ns = machine.load(wmi);
        check(&ns, &run(&ns, method, Some(input)))
    }

    fn failures(check: &Check) -> Vec<Failure> {
        check.failures.iter().copied().collect()
    }

    fn seg(text: &str) -> Seg {
        Seg::new(text).unwrap()
    }

    #[test]
    fn a_getter_guarded_by_acquire_passes() {
        let machine = Machine::default();
        let check = check_on(&machine, &[wmab(&fan_arm(&machine, "FAN1"))], 7, &[0]);
        assert!(check.passes(), "{:?}", check.failures);
        assert_eq!(check.mutex, MutexFact::Balanced);
        assert_eq!(check.facts.reads, BTreeSet::from([seg("FAN1")]));
        assert!(check.facts.writes.is_empty() && check.facts.notifies.is_empty());
        // The other forms of the guard.
        let ecmx = machine.ec("ECMX");
        let read = asm::store(asm::path(&machine.ec("FAN2")), asm::local(0));
        let forms = [
            vec![
                asm::store(asm::zero(), asm::local(0)),
                asm::if_(
                    asm::op(op::LNOT, &[asm::acquire(&ecmx, 0x100)]),
                    &[read.clone(), asm::release(&ecmx)],
                ),
                asm::ret(asm::local(0)),
            ],
            vec![
                asm::store(asm::acquire(&ecmx, 0x100), asm::local(1)),
                asm::store(asm::ones(), asm::local(0)),
                asm::if_(
                    asm::equal(asm::local(1), asm::zero()),
                    &[read.clone(), asm::release(&ecmx)],
                ),
                asm::ret(asm::local(0)),
            ],
            vec![
                asm::store(asm::ones(), asm::local(0)),
                asm::if_else(
                    asm::acquire(&ecmx, 0x100),
                    &[asm::ret(asm::ones())],
                    &[read, asm::release(&ecmx)],
                ),
                asm::ret(asm::local(0)),
            ],
        ];
        for form in forms {
            let check = check_on(&machine, &[wmab(&form)], 7, &[0]);
            assert!(check.passes(), "{:?}", check.failures);
            assert_eq!(check.mutex, MutexFact::Balanced);
        }
        let check = check_on(&machine, &[wmab(&[asm::ret(asm::one())])], 7, &[0]);
        assert!(check.passes());
        assert_eq!(check.mutex, MutexFact::Unused);
    }

    #[test]
    fn a_mutex_a_callee_keeps_may_be_held() {
        let machine = Machine::default();
        let wmi = [
            wmab(&[
                asm::store(asm::call("LOCK", &[]), asm::local(0)),
                asm::ret(asm::path(&machine.ec("FAN1"))),
            ]),
            asm::method(
                "LOCK",
                0,
                false,
                0,
                &[asm::ret(asm::acquire(&machine.ec("ECMX"), 0x200))],
            ),
        ];
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(failures(&check), [Failure::MayHold]);
        assert_eq!(check.mutex, MutexFact::MayHold);
        // Released by the caller when the call returns zero.
        let wmi = [
            wmab(&[
                asm::if_(
                    asm::equal(asm::call("LOCK", &[]), asm::zero()),
                    &[asm::release(&machine.ec("ECMX"))],
                ),
                asm::ret(asm::path(&machine.ec("FAN1"))),
            ]),
            wmi[1].clone(),
        ];
        // The result of a call is not followed: either arm may run with the mutex held or not.
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(failures(&check), [Failure::ReleaseUnheld, Failure::MayHold]);
    }

    /// The shape the plan reports for the 82RG's FAN 7: arms on `ToInteger (Arg2)` that read
    /// the EC without the mutex, and a tail after them that releases it.
    #[test]
    fn a_tail_that_releases_an_unheld_mutex_fails_only_where_it_is_reached() {
        let machine = Machine::default();
        let wmi = [wmab(&[
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(7)),
                &[
                    asm::if_(
                        asm::equal(asm::to_integer(asm::arg(2)), asm::one()),
                        &[asm::ret(asm::path(&machine.ec("FAN1")))],
                    ),
                    asm::if_(
                        asm::equal(asm::to_integer(asm::arg(2)), asm::zero()),
                        &[asm::ret(asm::path(&machine.ec("FAN2")))],
                    ),
                ],
            ),
            asm::release(&machine.ec("ECMX")),
            asm::ret(asm::zero()),
        ])];
        for sub in [0, 1] {
            let check = check_on(&machine, &wmi, 7, &[sub]);
            assert!(check.passes(), "sub {sub}: {:?}", check.failures);
            assert_eq!(check.mutex, MutexFact::Unused);
        }
        let check = check_on(&machine, &wmi, 7, &[2]);
        assert_eq!(failures(&check), [Failure::ReleaseUnheld]);
        assert_eq!(check.mutex, MutexFact::ReleaseUnheld);
    }

    #[test]
    fn an_acquire_without_a_timeout_may_block_forever() {
        let machine = Machine::default();
        let ecmx = machine.ec("ECMX");
        let wmi = [wmab(&[
            asm::acquire(&ecmx, 0xFFFF),
            asm::store(asm::path(&machine.ec("FAN1")), asm::local(0)),
            asm::release(&ecmx),
            asm::ret(asm::local(0)),
        ])];
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(failures(&check), [Failure::MayBlockForever]);
        assert_eq!(check.mutex, MutexFact::MayBlockForever);
        // With a timeout and the result ignored, the release may be of a mutex not held.
        let wmi = [wmab(&[
            asm::acquire(&ecmx, 0x10),
            asm::store(asm::path(&machine.ec("FAN1")), asm::local(0)),
            asm::release(&ecmx),
            asm::ret(asm::local(0)),
        ])];
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(failures(&check), [Failure::ReleaseUnheld]);
    }

    #[test]
    fn a_loop_that_is_not_balanced_is_unknown() {
        let machine = Machine::default();
        let ecmx = machine.ec("ECMX");
        let counted = |body: Vec<Aml>| {
            let mut body = body;
            body.push(asm::op(op::INCREMENT, &[asm::local(0)]));
            vec![wmab(&[
                asm::store(asm::zero(), asm::local(0)),
                asm::while_(asm::op(op::LLESS, &[asm::local(0), asm::byte(3)]), &body),
                asm::ret(asm::path(&machine.ec("FAN1"))),
            ])]
        };
        let balanced = counted(vec![asm::if_(
            asm::equal(asm::acquire(&ecmx, 0x10), asm::zero()),
            &[asm::release(&ecmx)],
        )]);
        let check = check_on(&machine, &balanced, 7, &[0]);
        assert!(check.passes(), "{:?}", check.failures);
        assert!(check.facts.loops);
        let unbalanced = counted(vec![asm::if_(
            asm::equal(asm::acquire(&ecmx, 0x10), asm::zero()),
            &[asm::store(asm::one(), asm::local(1))],
        )]);
        let check = check_on(&machine, &unbalanced, 7, &[0]);
        assert!(check.failures.contains(&Failure::MutexUnknown), "{check:?}");
        assert_eq!(check.mutex, MutexFact::Unknown);
    }

    /// The 82WS shape the plan reports: the local returned is assigned only when the acquire
    /// succeeded.
    #[test]
    fn a_local_read_before_it_is_assigned_fails() {
        let machine = Machine::default();
        let ecmx = machine.ec("ECMX");
        let wmi = [wmab(&[
            asm::if_(
                asm::equal(asm::acquire(&ecmx, 0xA000), asm::zero()),
                &[
                    asm::store(
                        asm::op(
                            op::MULTIPLY,
                            &[asm::path(&machine.ec("FAN1")), asm::byte(100), asm::null()],
                        ),
                        asm::local(0),
                    ),
                    asm::release(&ecmx),
                ],
            ),
            asm::ret(asm::local(0)),
        ])];
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(failures(&check), [Failure::Uninitialised]);
        // An argument the method does not have.
        let check = check_on(&machine, &[wmab(&[asm::ret(asm::arg(4))])], 7, &[0]);
        assert_eq!(failures(&check), [Failure::Uninitialised]);
    }

    #[test]
    fn only_reads_of_the_ec_and_memory_pass() {
        let machine = Machine::default();
        let one = |body: Vec<Aml>| check_on(&machine, &[wmab(&body)], 7, &[0]);
        let check = one(vec![asm::ret(asm::path("\\GMOD"))]);
        assert!(check.passes(), "{:?}", check.failures);

        let check = one(vec![
            asm::store(asm::one(), asm::path(&machine.ec("FAN1"))),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Writes]);
        assert_eq!(check.facts.writes, BTreeSet::from([seg("FAN1")]));

        let check = one(vec![
            asm::op(op::ADD, &[asm::one(), asm::one(), asm::path("\\GVER")]),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Writes]);

        let check = one(vec![
            asm::store(asm::byte(0xC1), asm::path(&machine.lpc("SMIC"))),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Writes, Failure::Space(1)]);
        assert_eq!(check.facts.io_ports, BTreeSet::from([0xB2]));

        let check = one(vec![asm::ret(asm::path(&machine.lpc("CMS0")))]);
        assert_eq!(failures(&check), [Failure::IndexedField]);

        let check = one(vec![
            asm::notify("\\_SB.WMI1", asm::byte(0xD0)),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::SideEffect(op::NOTIFY)]);
        assert_eq!(check.facts.notifies, BTreeSet::from(["device"]));

        for effect in [
            asm::op(op::SIGNAL, &[asm::path("\\GEVT")]),
            asm::op(op::RESET, &[asm::path("\\GEVT")]),
            asm::release("\\GEVT"),
        ] {
            let check = one(vec![effect, asm::ret(asm::zero())]);
            assert!(
                matches!(failures(&check)[..], [Failure::SideEffect(_)]),
                "{check:?}"
            );
        }

        // Stores into the method's own objects and into the input are fine.
        let check = one(vec![
            asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::zero(), "SUB0"),
            asm::name("TEMP", asm::zero()),
            asm::store(asm::path(&machine.ec("TMP1")), asm::path("SUB0")),
            asm::store(asm::path("SUB0"), asm::path("TEMP")),
            asm::store(asm::path("TEMP"), asm::arg(1)),
            asm::ret(asm::arg(1)),
        ]);
        assert!(check.passes(), "{:?}", check.failures);
        assert!(check.facts.writes_arg);
    }

    #[test]
    fn sleeps_add_up_to_at_most_fifty_milliseconds() {
        let machine = Machine::default();
        let one = |body: Vec<Aml>| check_on(&machine, &[wmab(&body)], 7, &[0]);
        let check = one(vec![
            asm::op(op::SLEEP, &[asm::byte(10)]),
            asm::op(op::STALL, &[asm::byte(50)]),
            asm::ret(asm::zero()),
        ]);
        assert!(check.passes(), "{:?}", check.failures);
        assert_eq!(check.facts.sleep_us, 10_050);
        let check = one(vec![
            asm::op(op::SLEEP, &[asm::byte(60)]),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Sleep]);
        let check = one(vec![
            asm::op(op::SLEEP, &[asm::path("\\GVER")]),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Sleep]);
        // A bounded loop: its bound times its sleep.
        let polls = |count: u8| {
            vec![
                asm::store(asm::zero(), asm::local(0)),
                asm::while_(
                    asm::op(
                        op::LAND,
                        &[
                            asm::path(&machine.ec("TMP1")),
                            asm::op(op::LLESS, &[asm::local(0), asm::byte(count)]),
                        ],
                    ),
                    &[
                        asm::op(op::SLEEP, &[asm::one()]),
                        asm::op(op::INCREMENT, &[asm::local(0)]),
                    ],
                ),
                asm::ret(asm::path(&machine.ec("TMP1"))),
            ]
        };
        let check = one(polls(10));
        assert!(check.passes(), "{:?}", check.failures);
        assert_eq!(check.facts.sleep_us, 10_000);
        assert_eq!(failures(&one(polls(100))), [Failure::Sleep]);
        // Counting down from a constant.
        let check = one(vec![
            asm::store(asm::byte(20), asm::local(2)),
            asm::while_(
                asm::local(2),
                &[
                    asm::op(op::STALL, &[asm::byte(100)]),
                    asm::op(op::DECREMENT, &[asm::local(2)]),
                ],
            ),
            asm::ret(asm::zero()),
        ]);
        assert!(check.passes(), "{:?}", check.failures);
        assert_eq!(check.facts.sleep_us, 2_000);
    }

    #[test]
    fn a_loop_without_a_constant_bound_fails() {
        let machine = Machine::default();
        let one = |body: Vec<Aml>| check_on(&machine, &[wmab(&body)], 7, &[0]);
        // Waits for the EC, with no counter.
        let check = one(vec![
            asm::while_(
                asm::path(&machine.ec("TMP1")),
                &[asm::op(op::STALL, &[asm::byte(1)])],
            ),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Unbounded]);
        // A counter that starts from a value read at run time.
        let check = one(vec![
            asm::store(asm::path(&machine.ec("TMP1")), asm::local(0)),
            asm::while_(asm::local(0), &[asm::op(op::DECREMENT, &[asm::local(0)])]),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Unbounded]);
        // A Continue that may skip the step.
        let check = one(vec![
            asm::store(asm::zero(), asm::local(0)),
            asm::while_(
                asm::op(op::LLESS, &[asm::local(0), asm::byte(3)]),
                &[
                    asm::if_(
                        asm::path(&machine.ec("TMP1")),
                        &[asm::op(op::CONTINUE, &[])],
                    ),
                    asm::op(op::INCREMENT, &[asm::local(0)]),
                ],
            ),
            asm::ret(asm::zero()),
        ]);
        assert_eq!(failures(&check), [Failure::Unbounded]);
    }

    #[test]
    fn recursion_and_unresolved_names_fail() {
        let machine = Machine::default();
        let wmi = [
            wmab(&[asm::ret(asm::call("LOOP", &[asm::byte(3)]))]),
            asm::method(
                "LOOP",
                1,
                false,
                0,
                &[
                    asm::if_(asm::arg(0), &[asm::ret(asm::call("LOOP", &[asm::zero()]))]),
                    asm::ret(asm::one()),
                ],
            ),
        ];
        let recursive = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(
            failures(&recursive),
            [Failure::MutexUnknown, Failure::Recursion],
            "LOOP (3) calls LOOP (0), which is LOOP again"
        );
        let unresolved = check_on(&machine, &[wmab(&[asm::ret(asm::path("\\NOPE"))])], 7, &[0]);
        assert_eq!(failures(&unresolved), [Failure::Incomplete]);
        // Bytes that cannot be decoded, on the path.
        let ns = load(&[machine.dsdt(&[wmab(&[asm::ret(asm::one())])])]);
        let mut residual = run(&ns, 7, Some(&[0]));
        residual.routines[0]
            .terms
            .insert(0, crate::aml::specialise::Term::Err);
        residual.gap = Some(crate::aml::specialise::Gap::Unparsed);
        assert_eq!(failures(&check(&ns, &residual)), [Failure::Incomplete]);
    }

    /// An arm that a first pass through a loop cannot reach (the acquire result it tests says
    /// otherwise) runs on the second: its store is found all the same.
    #[test]
    fn what_a_second_pass_through_a_loop_reaches_is_checked() {
        let machine = Machine::default();
        let ecmx = machine.ec("ECMX");
        let wmi = [wmab(&[
            asm::store(asm::acquire(&ecmx, 100), asm::local(0)),
            asm::if_(
                asm::equal(asm::local(0), asm::zero()),
                &[asm::release(&ecmx), asm::ret(asm::zero())],
            ),
            // Here Local0 says timed out.
            asm::store(asm::zero(), asm::local(2)),
            asm::while_(
                asm::op(op::LLESS, &[asm::local(2), asm::byte(2)]),
                &[
                    asm::if_(
                        asm::equal(asm::local(0), asm::zero()),
                        &[asm::store(asm::byte(0x55), asm::path(&machine.ec("FAN1")))],
                    ),
                    asm::store(asm::acquire(&ecmx, 100), asm::local(0)),
                    asm::if_(
                        asm::equal(asm::local(0), asm::zero()),
                        &[asm::release(&ecmx)],
                    ),
                    asm::op(op::INCREMENT, &[asm::local(2)]),
                ],
            ),
            asm::ret(asm::zero()),
        ])];
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(failures(&check), [Failure::Writes]);
        assert_eq!(check.facts.writes, BTreeSet::from([seg("FAN1")]));
        assert_eq!(check.mutex, MutexFact::Balanced);
        // Local3 is assigned only when the first acquire succeeds, and read only when the
        // last one did: on a second pass after a first that timed out, it is read unassigned.
        let wmi = [wmab(&[
            asm::store(asm::zero(), asm::local(4)),
            asm::store(asm::acquire(&ecmx, 100), asm::local(0)),
            asm::if_(
                asm::equal(asm::local(0), asm::zero()),
                &[asm::store(asm::one(), asm::local(3)), asm::release(&ecmx)],
            ),
            asm::store(asm::zero(), asm::local(2)),
            asm::while_(
                asm::op(op::LLESS, &[asm::local(2), asm::byte(2)]),
                &[
                    asm::if_(
                        asm::equal(asm::local(0), asm::zero()),
                        &[asm::store(asm::local(3), asm::local(4))],
                    ),
                    asm::store(asm::acquire(&ecmx, 100), asm::local(0)),
                    asm::if_(
                        asm::equal(asm::local(0), asm::zero()),
                        &[asm::release(&ecmx)],
                    ),
                    asm::op(op::INCREMENT, &[asm::local(2)]),
                ],
            ),
            asm::ret(asm::local(4)),
        ])];
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert_eq!(failures(&check), [Failure::Uninitialised]);
        assert_eq!(check.mutex, MutexFact::Balanced);
    }

    /// A store into an argument that holds a reference writes the object it refers to.
    #[test]
    fn a_write_through_a_reference_argument_fails() {
        let machine = Machine::default();
        let fan = || asm::path(&machine.ec("FAN1"));
        let sets = |body: Vec<Aml>| asm::method("HSTO", 1, false, 0, &body);
        let into_arg = || sets(vec![asm::store(asm::byte(5), asm::arg(0))]);
        for wmi in [
            // In the handler.
            vec![wmab(&[
                asm::store(asm::op(op::REF_OF, &[fan()]), asm::arg(0)),
                asm::store(asm::byte(0x55), asm::arg(0)),
                asm::ret(asm::zero()),
            ])],
            // In a callee given the reference.
            vec![
                wmab(&[asm::ret(asm::call(
                    "HSTO",
                    &[asm::op(op::REF_OF, &[fan()])],
                ))]),
                into_arg(),
            ],
            vec![
                wmab(&[asm::ret(asm::call(
                    "HSTO",
                    &[asm::op(op::REF_OF, &[asm::path("\\GVER")])],
                ))]),
                into_arg(),
            ],
            // The reference held in a local first.
            vec![
                wmab(&[
                    asm::store(asm::op(op::REF_OF, &[fan()]), asm::local(0)),
                    asm::ret(asm::call("HSTO", &[asm::local(0)])),
                ]),
                into_arg(),
            ],
            vec![
                wmab(&[asm::ret(asm::call(
                    "HSTO",
                    &[asm::op(op::REF_OF, &[fan()])],
                ))]),
                sets(vec![asm::op(op::INCREMENT, &[asm::arg(0)])]),
            ],
        ] {
            let check = check_on(&machine, &wmi, 7, &[0]);
            assert!(check.failures.contains(&Failure::Writes), "{check:?}");
        }
        // A callee that writes an argument it was given a number in is fine.
        let wmi = [wmab(&[asm::ret(asm::call("HSTO", &[fan()]))]), into_arg()];
        let check = check_on(&machine, &wmi, 7, &[0]);
        assert!(check.passes(), "{check:?}");
    }

    /// A buffer of the namespace given to a method is that buffer, not a copy.
    #[test]
    fn a_global_buffer_written_by_a_callee_fails() {
        let machine = Machine::default();
        let element = asm::method(
            "HIDX",
            1,
            false,
            0,
            &[asm::store(
                asm::one(),
                asm::op(op::INDEX, &[asm::arg(0), asm::zero(), asm::null()]),
            )],
        );
        let field = asm::method(
            "HFLD",
            1,
            false,
            0,
            &[
                asm::create(op::CREATE_BYTE_FIELD, asm::arg(0), asm::zero(), "HBF0"),
                asm::store(asm::byte(5), asm::path("HBF0")),
            ],
        );
        for helper in ["HIDX", "HFLD"] {
            let wmi = [
                asm::name("GBUF", asm::buffer(&[0, 0, 0, 0])),
                element.clone(),
                field.clone(),
                wmab(&[
                    asm::call(helper, &[asm::path("GBUF")]),
                    asm::ret(asm::zero()),
                ]),
            ];
            let check = check_on(&machine, &wmi, 7, &[0]);
            assert_eq!(failures(&check), [Failure::Writes], "{helper}");
            // A copy in a local, or a buffer the handler makes, may be written.
            let wmi = [
                asm::name("GBUF", asm::buffer(&[0, 0, 0, 0])),
                element.clone(),
                field.clone(),
                wmab(&[
                    asm::store(asm::path("GBUF"), asm::local(0)),
                    asm::call(helper, &[asm::local(0)]),
                    asm::call(helper, &[asm::buffer(&[0, 0])]),
                    asm::call(helper, &[asm::arg(2)]),
                    asm::ret(asm::zero()),
                ]),
            ];
            let check = check_on(&machine, &wmi, 7, &[0]);
            assert!(check.passes(), "{helper}: {check:?}");
        }
    }

    #[test]
    fn a_counted_loop_needs_a_bound_it_reaches() {
        for revision in [1, 2] {
            let machine = Machine {
                revision,
                ..Machine::default()
            };
            let counted = |test: Aml| {
                let wmi = [wmab(&[
                    asm::store(asm::zero(), asm::local(1)),
                    asm::store(asm::zero(), asm::local(0)),
                    asm::while_(
                        test,
                        &[
                            asm::store(asm::path(&machine.ec("FAN1")), asm::local(1)),
                            asm::op(op::INCREMENT, &[asm::local(0)]),
                        ],
                    ),
                    asm::ret(asm::local(1)),
                ])];
                failures(&check_on(&machine, &wmi, 7, &[0]))
            };
            let at_most =
                |limit: Aml| asm::op(op::LNOT, &[asm::op(op::LGREATER, &[asm::local(0), limit])]);
            let below = |limit: Aml| asm::op(op::LLESS, &[asm::local(0), limit]);
            // Local0 <= Ones is always true.
            assert_eq!(counted(at_most(asm::ones())), [Failure::Unbounded]);
            assert_eq!(counted(at_most(asm::dword(u32::MAX))), [Failure::Unbounded]);
            // Bounds past the most iterations.
            assert_eq!(counted(below(asm::dword(u32::MAX))), [Failure::Unbounded]);
            assert_eq!(counted(below(asm::word(10_001))), [Failure::Unbounded]);
            assert_eq!(counted(below(asm::word(10_000))), []);
            assert_eq!(counted(at_most(asm::word(9_999))), []);
        }
    }

    /// Callees the specialiser reused, each nested as deep as it allows, called in a chain:
    /// the check stops with incomplete before the stack does.
    #[test]
    fn cached_callees_in_a_chain_stop_before_the_stack_does() {
        let check = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(|| {
                let machine = Machine::default();
                let nested = |depth: usize, last: Vec<u8>| {
                    let mut term = last;
                    for i in 0..depth {
                        term = asm::if_else(
                            asm::equal(asm::path(&machine.ec("FAN1")), asm::int(i as u64)),
                            &[term],
                            &[asm::store(asm::one(), asm::local(1))],
                        );
                    }
                    term
                };
                let methods = 40;
                // Each method is first called alone, then the chain from the first under the
                // mutex.
                let mut body: Vec<Aml> = (0..methods)
                    .rev()
                    .map(|i| asm::call(&format!("D{i:03}"), &[]))
                    .collect();
                body.push(asm::if_(
                    asm::equal(asm::acquire(&machine.ec("ECMX"), 100), asm::zero()),
                    &[asm::call("D000", &[]), asm::release(&machine.ec("ECMX"))],
                ));
                body.push(asm::ret(asm::zero()));
                let mut wmi = vec![wmab(&body)];
                for i in 0..methods {
                    let next = if i + 1 == methods {
                        asm::ret(asm::path(&machine.ec("FAN2")))
                    } else {
                        asm::ret(asm::call(&format!("D{:03}", i + 1), &[]))
                    };
                    wmi.push(asm::method(
                        &format!("D{i:03}"),
                        0,
                        false,
                        0,
                        &[nested(60, next), asm::ret(asm::zero())],
                    ));
                }
                let ns = machine.load(&wmi);
                let residual = run(&ns, 1, Some(&[0]));
                crate::aml::specialise::testing::hashes(&ns, &residual, 1, Some(&[0]));
                check(&ns, &residual)
            })
            .expect("a thread")
            .join()
            .expect("no stack overflow");
        assert!(check.failures.contains(&Failure::Incomplete), "{check:?}");
    }
}
