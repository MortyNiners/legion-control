//! Specialisation: the code that one concrete firmware call can run.
//!
//! A WMI method handler dispatches on its arguments: Arg0 is the instance, Arg1 the method id
//! and Arg2 the input buffer. Given the values of one call, [`specialise`] walks the handler as a
//! partial evaluator does: what depends only on those values is computed, a branch whose
//! condition is known keeps only the arm taken, the `While (One) { … Break }` that iasl writes
//! for a `Switch` runs once on what is known before it (and becomes its body when no other
//! `Break` is left), and each method called is specialised in turn on what is known at the call
//! (the helper closure). What is left, the [`Residual`], is the code that call can run:
//! [`super::canon`] hashes it and [`super::props`] checks it.
//!
//! What is known is dropped wherever code not followed may change it: after another loop, what
//! the loop writes; after a call, a buffer or package the method may change through an
//! argument (it is given the caller's object, not a copy); after a `Store` into a `Name`, the
//! value unless the conversion to the `Name`'s type is one ACPI defines plainly.
//!
//! Values are typed as the interpreter holds them ([`Value`]): an integer, a buffer, a string, or
//! unknown. Only what ACPI 6.5 defines without an implicit conversion is computed: integer
//! arithmetic and comparisons of integers, `ToInteger` of an integer or a buffer, `SizeOf` and
//! `DerefOf (Index (…))` of a buffer, the fields `CreateXField` makes over a known buffer, and the
//! `Match` iasl writes for `Case (Package () {…})`. A comparison of a buffer or a string with an
//! integer is never computed: the interpreter converts one operand to the type of the other, and
//! a firmware that compares the input buffer with a number gets a result that depends on those
//! rules. Nothing that reads a namespace object is computed either: a `Name`'s value differs
//! between machines and may change at run time.
//!
//! Stores of a known constant into a local whose every later read was replaced by that constant
//! are dropped, and so are the declarations nothing refers to any more (iasl's `_T_n`, a
//! `CreateByteField` over the input): that is what makes `If (Arg1 == 7)`, an `ElseIf` chain and an
//! iasl `Switch (ToInteger (Arg1))` the same code once specialised.
//!
//! Nothing here runs AML: no field is read and no method is evaluated.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::namespace::{Local, NameString, ObjId, ObjKind, Path, Ref, Resolved, Seg};
use super::parse::{self, Arg, Connection, FieldElement, Kind, NameRef, Node, Operand, op};
use super::table::IntWidth;
use super::{Budget, Error, Namespace};

/// What the specialiser knows of a value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    /// An integer, already cut to the width of the tables' integers.
    Int(u64),
    Buf(Vec<u8>),
    Str(Vec<u8>),
    Unknown,
}

impl Value {
    pub fn int(&self) -> Option<u64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

/// How large a specialisation may grow before it gives up with [`Gap::TooComplex`].
///
/// The plan's bound on merged states needs no counter here: what is known is joined as soon as
/// two paths meet, so there is one environment at each point of the code, and the work grows
/// with the terms of the residual, which `nodes` bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// Terms in the residual, every method of the closure counted. They are counted as they are
    /// made, so the specialisation stops as soon as it has made that many.
    pub nodes: usize,
    /// Distinct methods called, besides the handler, whatever their arguments.
    pub closure: usize,
    /// Specialisations, the handler's included: a method called with different constants is
    /// specialised once for each.
    pub routines: usize,
    /// Calls in a row.
    pub depth: usize,
}

impl Bounds {
    pub const DEFAULT: Self = Self {
        nodes: 20_000,
        closure: 64,
        routines: 256,
        depth: 16,
    };
}

impl Default for Bounds {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How deep terms nest, method calls included, before the specialisation gives up. Each method
/// body nests at most [`super::Limits::depth`] deep, but calls add up, and the specialiser and
/// the property check recurse once per level: this keeps both within a test thread's 2 MiB stack
/// (the test `deep_code_stops_before_the_stack_does`).
pub(crate) const MAX_NESTING: u32 = 256;

/// The largest buffer whose bytes are kept as a known value.
const MAX_BUFFER: u64 = 0x1_0000;

/// One term of the residual. Unlike a [`Node`], it holds no offset: names are resolved to the
/// object they mean, and calls to the specialised method they run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Term {
    Int(u64),
    String(Vec<u8>),
    Local(u8),
    Arg(u8),
    Debug,
    /// No target.
    Null,
    /// An object of the namespace that nothing makes uncertain ([`Namespace::definite`]).
    Global(ObjId),
    /// An object the method declares itself: an index into its [`Routine::locals`].
    Own(usize),
    /// A name not found, or found but not definite; the key is then unparsed.
    Unresolved(NameString),
    Call(Callee, Vec<Term>),
    /// An opcode with its operands, in the order of [`parse::OpInfo::args`]; an `If` with an
    /// `Else` has one more, [`Opnd::Else`]. A `Noop` with one operand is a statement without an
    /// effect that is kept for what it reads: the interpreter stops on a local not yet assigned
    /// or an argument the method does not have, and the property check must see that read.
    Op(u16, Vec<Opnd>),
    /// Bytes the parser could not decode.
    Err,
}

impl Term {
    /// Calls `visit` on this term and every term below it, in order.
    pub fn walk<'t>(&'t self, visit: &mut impl FnMut(&'t Term)) {
        visit(self);
        match self {
            Self::Call(_, args) => args.iter().for_each(|arg| arg.walk(visit)),
            Self::Op(_, operands) => {
                for operand in operands {
                    match operand {
                        Opnd::Term(term) => term.walk(visit),
                        Opnd::Terms(terms) | Opnd::Else(terms) => {
                            terms.iter().for_each(|term| term.walk(visit))
                        }
                        Opnd::Fields(fields) => {
                            for field in fields {
                                if let FieldSpec::Connect(term) = field {
                                    term.walk(visit);
                                }
                            }
                        }
                        Opnd::Byte(_)
                        | Opnd::Word(_)
                        | Opnd::DWord(_)
                        | Opnd::Declared(_)
                        | Opnd::Bytes(_) => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// What a call runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callee {
    /// The method at this index of [`Residual::routines`].
    Spec(usize),
    /// A call back into a method already being specialised, this many calls up.
    Back(usize),
    /// A method the closure may not include: only an `External`, defined twice or
    /// conditionally, one of the method's own, or a predefined `_XXX` method.
    Refused(NameString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opnd {
    Term(Term),
    Byte(u8),
    Word(u16),
    DWord(u32),
    /// The object a declaration in the method declares: an index into its locals.
    Declared(usize),
    Bytes(Vec<u8>),
    /// Terms or package elements.
    Terms(Vec<Term>),
    /// The terms of the `Else` that follows an `If`.
    Else(Vec<Term>),
    Fields(Vec<FieldSpec>),
}

/// An element of a field list declared in a method; the names of the units are left out (a unit
/// is known by its place, [`Term::Own`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldSpec {
    Named { seg: Seg, bits: u32 },
    Reserved(u32),
    Access { kind: u8, attrib: u8 },
    ExtendedAccess { kind: u8, attrib: u8, length: u8 },
    Connect(Term),
}

/// One specialised method: the handler or a method of its closure.
#[derive(Clone, Debug)]
pub struct Routine {
    pub id: ObjId,
    pub argc: u8,
    pub serialized: bool,
    pub sync_level: u8,
    /// The values it was specialised on.
    pub args: Vec<Value>,
    pub terms: Vec<Term>,
    /// The objects its body declares, which [`Term::Own`] indexes.
    pub locals: Vec<Local>,
}

/// What the specialisation saw, for the report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// A condition stayed unknown though it depends on Arg1 or Arg2.
    pub dispatch_unfolded: bool,
    /// The code writes to one of its arguments.
    pub writes_arg: bool,
    /// A loop other than an iasl `Switch` stays.
    pub loops: bool,
}

/// Why a residual is not the whole code of the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Gap {
    /// Bytes on the path could not be decoded.
    Unparsed,
    /// A name on the path is not found, or not definite.
    Unresolved,
    /// A method called may not be part of the closure.
    Closure,
    /// A [`Bounds`] or [`super::Limits`] limit was reached.
    TooComplex,
}

/// The code one call can run: the handler first, then the methods it calls, in the order of
/// their first call.
#[derive(Clone, Debug)]
pub struct Residual {
    pub routines: Vec<Routine>,
    pub facts: Facts,
    /// `None` when the residual is the whole code.
    pub gap: Option<Gap>,
}

impl Residual {
    pub fn is_complete(&self) -> bool {
        self.gap.is_none()
    }

    /// The firmware has nothing for this call: every `Return` of the residual returns a constant
    /// (or there is none, the implicit return), and it refers to no object, calls no method,
    /// has no opcode with an effect (a `Sleep`, a `Fatal` …), no loop, no statement kept for
    /// what it reads, and reads no argument the handler does not have. This is the case of an id
    /// with no branch (`Return (Zero)` after the dispatch) and of a getter that returns a
    /// constant.
    pub fn is_missing(&self) -> bool {
        let Some(handler) = self.routines.first() else {
            return false;
        };
        if self.gap.is_some() {
            return false;
        }
        let mut missing = true;
        for term in &handler.terms {
            term.walk(&mut |term| match term {
                Term::Global(_)
                | Term::Own(_)
                | Term::Unresolved(_)
                | Term::Call(..)
                | Term::Err => missing = false,
                Term::Arg(index) if *index >= handler.argc => missing = false,
                Term::Op(code, _)
                    if matches!(*code, op::WHILE | op::NOOP) || EFFECTS.contains(code) =>
                {
                    missing = false;
                }
                Term::Op(op::RETURN, operands)
                    if !matches!(operands.first(), Some(Opnd::Term(value)) if is_literal(value)) =>
                {
                    missing = false;
                }
                _ => {}
            });
        }
        missing
    }
}

/// A constant: an integer, a string, a buffer of constant size, or a package of these.
pub fn is_literal(term: &Term) -> bool {
    match term {
        Term::Int(_) | Term::String(_) => true,
        Term::Op(op::BUFFER, operands) => {
            matches!(operands.first(), Some(Opnd::Term(Term::Int(_))))
        }
        Term::Op(op::PACKAGE, operands) => operands.iter().all(|operand| match operand {
            Opnd::Byte(_) => true,
            Opnd::Terms(elements) => elements.iter().all(is_literal),
            _ => false,
        }),
        _ => false,
    }
}

/// An object a [`Ref`] resolves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Obj {
    Global(ObjId),
    Own(usize),
}

/// What a name kept by a declaration (a field's region, an index field's registers) refers to,
/// with the objects of a method found first. `None` when it is not found or not definite.
pub fn resolve_ref(ns: &Namespace, locals: &[Local], name: &Ref) -> Option<Obj> {
    if !locals.is_empty() {
        let upward = !name.name.root && name.name.parents == 0 && name.name.segs.len() == 1;
        let mut candidates: Vec<Path> = Vec::new();
        if upward {
            for keep in (0..=name.scope.len()).rev() {
                let mut path = name.scope[..keep].to_vec();
                path.push(name.name.segs[0]);
                candidates.push(path);
            }
        } else if let Some(path) = name.name.absolute(&name.scope) {
            candidates.push(path);
        }
        for path in candidates {
            let found: Vec<usize> = (0..locals.len())
                .filter(|index| locals[*index].path == path)
                .collect();
            match found[..] {
                [] => {}
                [index] => return Some(Obj::Own(index)),
                _ => return None,
            }
        }
    }
    ns.definite(ns.resolve(&name.scope, &name.name))
        .ok()
        .map(Obj::Global)
}

/// Specialises the method `handler` on the values of its arguments, within the default bounds.
pub fn specialise(ns: &Namespace, handler: ObjId, args: &[Value]) -> Residual {
    let budget = Budget::new(super::Limits::DEFAULT);
    specialise_with(ns, handler, args, Bounds::DEFAULT, &budget)
}

/// [`specialise`] within `bounds`, spending `budget`.
pub fn specialise_with(
    ns: &Namespace,
    handler: ObjId,
    args: &[Value],
    bounds: Bounds,
    budget: &Budget,
) -> Residual {
    let mut specialiser = Specialiser {
        ns,
        width: ns.width(),
        bounds,
        budget,
        routines: Vec::new(),
        calls_back: Vec::new(),
        cache: HashMap::new(),
        methods: BTreeSet::new(),
        stack: Vec::new(),
        loops: Vec::new(),
        emitted: 0,
        nesting: 0,
        facts: Facts::default(),
    };
    // Arg1 and Arg2 are what the firmware dispatches on.
    let tainted: Vec<bool> = (0..args.len())
        .map(|index| index == 1 || index == 2)
        .collect();
    let stop = specialiser.routine(handler, args.to_vec(), &tainted).err();
    let Specialiser {
        routines, facts, ..
    } = specialiser;
    let mut gap = match stop {
        Some(Stop::TooComplex) => Some(Gap::TooComplex),
        Some(Stop::NoBody) => Some(Gap::Unparsed),
        None => None,
    };
    let mut nodes = 0usize;
    for routine in &routines {
        for term in &routine.terms {
            term.walk(&mut |term| {
                nodes += 1;
                let found = match term {
                    Term::Err => Some(Gap::Unparsed),
                    Term::Unresolved(_) => Some(Gap::Unresolved),
                    Term::Call(Callee::Refused(_), _) => Some(Gap::Closure),
                    _ => None,
                };
                if gap.is_none() {
                    gap = found;
                }
            });
        }
    }
    if nodes > bounds.nodes {
        gap = Some(Gap::TooComplex);
    }
    Residual {
        routines,
        facts,
        gap,
    }
}

/// Why a specialisation stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    TooComplex,
    NoBody,
}

impl From<Error> for Stop {
    fn from(err: Error) -> Self {
        if err.is_limit() {
            Self::TooComplex
        } else {
            Self::NoBody
        }
    }
}

/// A variable whose value the specialiser may know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Var {
    Local(u8),
    Arg(u8),
    Own(usize),
}

fn var_of(term: &Term) -> Option<Var> {
    match term {
        Term::Local(index) => Some(Var::Local(*index)),
        Term::Arg(index) => Some(Var::Arg(*index)),
        Term::Own(index) => Some(Var::Own(*index)),
        _ => None,
    }
}

/// What is known at one point of a method.
#[derive(Clone, Debug, Default)]
struct Env {
    /// Only known values.
    values: BTreeMap<Var, Value>,
    /// The buffer fields of the method, with the variable whose buffer each one is part of.
    aliases: BTreeMap<usize, Var>,
    /// Variables whose value comes from Arg1 or Arg2.
    tainted: BTreeSet<Var>,
}

impl Env {
    fn get(&self, var: Var) -> Value {
        self.values.get(&var).cloned().unwrap_or(Value::Unknown)
    }

    fn set(&mut self, var: Var, value: Value, tainted: bool) {
        if value.is_known() {
            self.values.insert(var, value);
        } else {
            self.values.remove(&var);
        }
        if tainted {
            self.tainted.insert(var);
        } else {
            self.tainted.remove(&var);
        }
        // A field over this variable's buffer no longer has a known value.
        let fields: Vec<usize> = self
            .aliases
            .iter()
            .filter(|(_, source)| **source == var)
            .map(|(field, _)| *field)
            .collect();
        for field in fields {
            self.values.remove(&Var::Own(field));
            self.aliases.remove(&field);
        }
    }

    /// What holds on both of two paths that join.
    fn meet(&mut self, other: &Self) {
        self.values
            .retain(|var, value| other.values.get(var) == Some(value));
        self.aliases
            .retain(|field, source| other.aliases.get(field) == Some(source));
        self.tainted.extend(other.tainted.iter().copied());
    }

    /// Makes `var` unknown, as something not followed may have changed it; whether it comes
    /// from Arg1 or Arg2 stays as it was.
    fn forget(&mut self, var: Var) {
        let tainted = self.tainted.contains(&var);
        self.set(var, Value::Unknown, tainted);
    }

    /// Before a loop whose body runs an unknown number of times: what the loop may write is
    /// no longer known.
    fn forget_for_loop(&mut self, written: &Written, frame: &Frame) {
        if written.anything {
            self.values.clear();
            self.aliases.clear();
            return;
        }
        let mut vars = written.vars.clone();
        // A buffer field written changes the buffer it is part of.
        for var in &written.vars {
            if let Var::Own(field) = var {
                let source = self.aliases.get(field).copied().or_else(|| {
                    match frame.locals.get(*field).map(|local| &local.kind) {
                        Some(ObjKind::BufferField(field)) => node_var(&field.source),
                        _ => None,
                    }
                });
                vars.extend(source);
            }
        }
        for var in vars {
            self.forget(var);
        }
    }
}

/// The variables code may write.
#[derive(Clone, Debug, Default)]
struct Written {
    /// A write through a reference: any variable.
    anything: bool,
    vars: BTreeSet<Var>,
}

/// A term with what is known of it.
#[derive(Clone, Debug)]
struct Ev {
    term: Term,
    value: Value,
    /// It has no effect: it may be dropped or replaced by its value.
    pure: bool,
    /// Its value comes from Arg1 or Arg2.
    tainted: bool,
}

impl Ev {
    fn constant(value: u64) -> Self {
        Self {
            term: Term::Int(value),
            value: Value::Int(value),
            pure: true,
            tainted: false,
        }
    }

    fn plain(term: Term) -> Self {
        Self {
            term,
            value: Value::Unknown,
            pure: true,
            tainted: false,
        }
    }

    fn effect(term: Term) -> Self {
        Self {
            term,
            value: Value::Unknown,
            pure: false,
            tainted: false,
        }
    }

    /// Nothing left to keep.
    fn nothing() -> Self {
        Self::plain(Term::Null)
    }
}

/// Where a term stands: where its value is used, or where it is only named (a target, a
/// reference, a declaration's data).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pos {
    Value,
    Ref,
}

/// The method being specialised.
struct Frame<'b> {
    locals: &'b [Local],
    /// The objects each declaring term declares, by the offset of the term.
    declared: HashMap<u32, Vec<usize>>,
    argc: u8,
    /// Buffer fields made over a known buffer from pure operands: their declaration may go
    /// once nothing refers to them.
    droppable: BTreeSet<usize>,
    /// The method's `Name`s a `CopyObject` may have given another type.
    retyped: BTreeSet<usize>,
}

impl Frame<'_> {
    fn single(&self, at: u32) -> Option<usize> {
        match self.declared.get(&at).map(Vec::as_slice) {
            Some([index]) => Some(*index),
            _ => None,
        }
    }
}

/// Opcodes with an effect beyond their value and targets.
const EFFECTS: [u16; 14] = [
    op::NOTIFY,
    op::LOAD,
    op::LOAD_TABLE,
    op::UNLOAD,
    op::STALL,
    op::SLEEP,
    op::ACQUIRE,
    op::SIGNAL,
    op::WAIT,
    op::RESET,
    op::RELEASE,
    op::FATAL,
    op::TIMER,
    op::BREAK_POINT,
];

/// Opcodes that hold terms and declare a scope; inside a method they are not followed.
const CONTAINERS: [u16; 6] = [
    op::SCOPE,
    op::DEVICE,
    op::METHOD,
    op::PROCESSOR,
    op::POWER_RES,
    op::THERMAL_ZONE,
];

/// Declarations whose operands may all be constant: they stay in the residual all the same,
/// as what they declare is used by its place, and a region's address is part of the code.
const DECLARATIONS: [u16; 4] = [op::OP_REGION, op::DATA_REGION, op::MUTEX, op::EVENT];

/// A loop being specialised, for its `Break`s.
enum Exit {
    /// The loop stays: what is known after it does not depend on where it is left.
    Kept,
    /// A loop that runs once (iasl's `Switch`): what is known where it is left, joined.
    Once(Option<Env>),
}

/// The key of a specialised method: the method, the values of its arguments and which come
/// from Arg1 or Arg2.
type CacheKey = (ObjId, Vec<Value>, Vec<bool>);

struct Specialiser<'a> {
    ns: &'a Namespace,
    width: IntWidth,
    bounds: Bounds,
    budget: &'a Budget,
    routines: Vec<Routine>,
    /// For each routine, whether it calls back into a method being specialised, directly or
    /// not: such a routine is not reused from another call, where the methods being
    /// specialised are others.
    calls_back: Vec<bool>,
    cache: HashMap<CacheKey, usize>,
    /// Every method specialised, whatever its arguments.
    methods: BTreeSet<ObjId>,
    /// The methods being specialised, the handler first.
    stack: Vec<ObjId>,
    /// The loops being specialised, the innermost last.
    loops: Vec<Exit>,
    /// Terms made so far, every routine counted.
    emitted: usize,
    nesting: u32,
    facts: Facts,
}

type Result<T> = std::result::Result<T, Stop>;

impl Specialiser<'_> {
    fn mask(&self) -> u64 {
        self.width.mask()
    }

    fn truth(&self, value: bool) -> u64 {
        if value { self.mask() } else { 0 }
    }

    /// Specialises one method on `args`; its index in the routines.
    fn routine(&mut self, id: ObjId, args: Vec<Value>, tainted: &[bool]) -> Result<usize> {
        let ObjKind::Method(info) = &self.ns.object(id).kind else {
            return Err(Stop::NoBody);
        };
        self.methods.insert(id);
        // The handler is not part of its closure.
        if self.methods.len() > self.bounds.closure + 1
            || self.routines.len() >= self.bounds.routines
        {
            return Err(Stop::TooComplex);
        }
        let index = self.routines.len();
        self.routines.push(Routine {
            id,
            argc: info.argc,
            serialized: info.serialized,
            sync_level: info.sync_level,
            args: args.clone(),
            terms: Vec::new(),
            locals: Vec::new(),
        });
        self.calls_back.push(false);
        self.cache
            .insert((id, args.clone(), tainted.to_vec()), index);
        let body = self.ns.body_with(id, self.budget)?;
        let mut declared: HashMap<u32, Vec<usize>> = HashMap::new();
        for (local, object) in body.locals.iter().enumerate() {
            declared.entry(object.span.start).or_default().push(local);
        }
        let mut frame = Frame {
            locals: &body.locals,
            declared,
            argc: info.argc,
            droppable: BTreeSet::new(),
            retyped: BTreeSet::new(),
        };
        let mut env = Env::default();
        for (arg, value) in args.into_iter().enumerate().take(usize::from(info.argc)) {
            let taint = tainted.get(arg).copied().unwrap_or(false);
            env.set(Var::Arg(arg as u8), value, taint);
        }
        self.stack.push(id);
        let loops = std::mem::take(&mut self.loops);
        let result = self.block(&body.terms, &mut env, &mut frame);
        self.loops = loops;
        self.stack.pop();
        let (terms, _) = result?;
        let terms = prune(terms, frame.locals, &frame.droppable);
        let mut calls_back = false;
        for term in &terms {
            term.walk(&mut |term| match term {
                Term::Call(Callee::Back(_), _) => calls_back = true,
                Term::Call(Callee::Spec(callee), _) => {
                    calls_back |= self.calls_back.get(*callee).copied().unwrap_or(true);
                }
                _ => {}
            });
        }
        self.calls_back[index] = calls_back;
        let routine = &mut self.routines[index];
        routine.terms = terms;
        routine.locals = body.locals;
        Ok(index)
    }

    fn enter(&mut self) -> Result<()> {
        self.budget.spend(1)?;
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            return Err(Stop::TooComplex);
        }
        Ok(())
    }

    /// Appends a term to a list, counting the terms it is made of (the lists of an `If` or a
    /// `While` were counted as they were made).
    fn emit(&mut self, out: &mut Vec<Term>, term: Term) -> Result<()> {
        let mut size = 0usize;
        match &term {
            Term::Op(op::IF | op::WHILE, operands) => {
                size += 1;
                if let Some(Opnd::Term(predicate)) = operands.first() {
                    predicate.walk(&mut |_| size += 1);
                }
            }
            term => term.walk(&mut |_| size += 1),
        }
        self.emitted = self.emitted.saturating_add(size);
        out.push(term);
        if self.emitted > self.bounds.nodes {
            return Err(Stop::TooComplex);
        }
        Ok(())
    }

    /// The terms of a list, and whether control can reach its end.
    fn block(
        &mut self,
        nodes: &[Node],
        env: &mut Env,
        frame: &mut Frame,
    ) -> Result<(Vec<Term>, bool)> {
        let mut out = Vec::new();
        for node in nodes {
            self.enter()?;
            let falls = self.statement(node, env, frame, &mut out);
            self.nesting -= 1;
            if !falls? {
                return Ok((out, false));
            }
        }
        Ok((out, true))
    }

    /// One term of a list; whether control goes on after it.
    fn statement(
        &mut self,
        node: &Node,
        env: &mut Env,
        frame: &mut Frame,
        out: &mut Vec<Term>,
    ) -> Result<bool> {
        let Kind::Op(code, operands) = &node.kind else {
            let ev = self.expr(node, env, frame, Pos::Value)?;
            self.keep(out, ev, frame)?;
            return Ok(true);
        };
        match *code {
            op::IF => self.if_(operands, env, frame, out),
            op::WHILE => self.while_(operands, env, frame, out),
            op::RETURN => {
                let term = match operands.as_slice() {
                    [Operand::Node(value)] => self.expr(value, env, frame, Pos::Value)?.term,
                    _ => Term::Err,
                };
                self.emit(out, Term::Op(op::RETURN, vec![Opnd::Term(term)]))?;
                Ok(false)
            }
            op::BREAK | op::CONTINUE => {
                if *code == op::BREAK
                    && let Some(Exit::Once(after)) = self.loops.last_mut()
                {
                    match after {
                        Some(after) => after.meet(env),
                        None => *after = Some(env.clone()),
                    }
                }
                self.emit(out, Term::Op(*code, Vec::new()))?;
                Ok(false)
            }
            op::NOOP | op::BREAK_POINT => Ok(true),
            _ => {
                let ev = self.op(*code, operands, node.at, env, frame, Some(out))?;
                self.keep(out, ev, frame)?;
                Ok(true)
            }
        }
    }

    /// Keeps a statement in the list if it has an effect, or if it reads a local or an
    /// argument the method does not have (as a `Noop` that holds it): the interpreter stops on
    /// such a read when the local is not assigned, and the property check must see it.
    fn keep(&mut self, out: &mut Vec<Term>, ev: Ev, frame: &Frame) -> Result<()> {
        if !ev.pure {
            return self.emit(out, ev.term);
        }
        let mut reads = false;
        ev.term.walk(&mut |term| {
            reads |= matches!(term, Term::Local(_))
                || matches!(term, Term::Arg(index) if *index >= frame.argc);
        });
        if reads {
            self.emit(out, Term::Op(op::NOOP, vec![Opnd::Term(ev.term)]))?;
        }
        Ok(())
    }

    fn if_(
        &mut self,
        operands: &[Operand],
        env: &mut Env,
        frame: &mut Frame,
        out: &mut Vec<Term>,
    ) -> Result<bool> {
        let (predicate, then, otherwise): (&Node, &[Node], &[Node]) = match operands {
            [Operand::Node(p), Operand::Terms(t)] => (p, t, &[]),
            [Operand::Node(p), Operand::Terms(t), Operand::Else(e)] => (p, t, e),
            _ => {
                self.emit(out, Term::Err)?;
                return Ok(true);
            }
        };
        let predicate = self.expr(predicate, env, frame, Pos::Value)?;
        if predicate.pure
            && let Some(value) = predicate.value.int()
        {
            let arm = if value != 0 { then } else { otherwise };
            let (terms, falls) = self.block(arm, env, frame)?;
            out.extend(terms);
            return Ok(falls);
        }
        if predicate.tainted {
            self.facts.dispatch_unfolded = true;
        }
        let mut then_env = env.clone();
        let (then_terms, then_falls) = self.block(then, &mut then_env, frame)?;
        let mut else_env = env.clone();
        let (else_terms, else_falls) = self.block(otherwise, &mut else_env, frame)?;
        match (then_falls, else_falls) {
            (true, true) => {
                then_env.meet(&else_env);
                *env = then_env;
            }
            (true, false) => *env = then_env,
            (false, true) => *env = else_env,
            (false, false) => {}
        }
        let mut operands = vec![Opnd::Term(predicate.term), Opnd::Terms(then_terms)];
        if !else_terms.is_empty() {
            operands.push(Opnd::Else(else_terms));
        }
        self.emit(out, Term::Op(op::IF, operands))?;
        Ok(then_falls || else_falls)
    }

    fn while_(
        &mut self,
        operands: &[Operand],
        env: &mut Env,
        frame: &mut Frame,
        out: &mut Vec<Term>,
    ) -> Result<bool> {
        let [Operand::Node(predicate), Operand::Terms(body)] = operands else {
            self.emit(out, Term::Err)?;
            return Ok(true);
        };
        // iasl's Switch: While (One) { …; Break }, with no Continue. Every path of the body
        // returns or reaches a Break, so the body runs once.
        if body
            .last()
            .is_some_and(|last| matches!(last.kind, Kind::Op(op::BREAK, _)))
            && !nodes_exit_loop(body, op::CONTINUE)
        {
            let mut scratch = env.clone();
            let test = self.expr(predicate, &mut scratch, frame, Pos::Value)?;
            if test.pure && test.value.int().is_some_and(|value| value != 0) {
                return self.once(test.term, body, env, frame, out);
            }
        }
        self.facts.loops = true;
        let mut written = loop_writes(std::slice::from_ref(predicate), frame);
        let in_body = loop_writes(body, frame);
        written.anything |= in_body.anything;
        written.vars.extend(in_body.vars);
        env.forget_for_loop(&written, frame);
        let test = self.expr(predicate, env, frame, Pos::Value)?;
        let forever = test.pure && test.value.int().is_some_and(|value| value != 0);
        let mut inner = env.clone();
        self.loops.push(Exit::Kept);
        let result = self.block(body, &mut inner, frame);
        self.loops.pop();
        let (terms, _) = result?;
        // What the body computed from Arg1 or Arg2 may be what a variable holds after it.
        env.tainted.extend(inner.tainted);
        let breaks = terms_exit_loop(&terms, op::BREAK);
        self.emit(
            out,
            Term::Op(op::WHILE, vec![Opnd::Term(test.term), Opnd::Terms(terms)]),
        )?;
        Ok(!forever || breaks)
    }

    /// A loop that runs once: its body, specialised on what is known before it. What is known
    /// after it is what holds at every `Break` reached. When no `Break` is left but the last,
    /// the loop is replaced by its body; else it stays, with its `Break`s, and the property
    /// check counts one iteration.
    fn once(
        &mut self,
        test: Term,
        body: &[Node],
        env: &mut Env,
        frame: &mut Frame,
        out: &mut Vec<Term>,
    ) -> Result<bool> {
        self.loops.push(Exit::Once(None));
        let result = self.block(body, env, frame);
        let exit = self.loops.pop();
        let (mut terms, _) = result?;
        let after = match exit {
            Some(Exit::Once(after)) => after,
            _ => None,
        };
        let falls = after.is_some();
        if let Some(after) = after {
            *env = after;
        }
        let last_break = matches!(terms.last(), Some(Term::Op(op::BREAK, _)));
        let rest = if last_break {
            &terms[..terms.len() - 1]
        } else {
            &terms[..]
        };
        if terms_exit_loop(rest, op::BREAK) || terms_exit_loop(rest, op::CONTINUE) {
            self.emit(
                out,
                Term::Op(op::WHILE, vec![Opnd::Term(test), Opnd::Terms(terms)]),
            )?;
        } else {
            if last_break {
                terms.pop();
            }
            out.extend(terms);
        }
        Ok(falls)
    }

    fn expr(&mut self, node: &Node, env: &mut Env, frame: &mut Frame, pos: Pos) -> Result<Ev> {
        self.enter()?;
        let ev = self.expr_here(node, env, frame, pos);
        self.nesting -= 1;
        ev
    }

    fn expr_here(&mut self, node: &Node, env: &mut Env, frame: &mut Frame, pos: Pos) -> Result<Ev> {
        Ok(match &node.kind {
            Kind::Int { value, .. } => Ev::constant(*value & self.mask()),
            Kind::String(text) => Ev {
                term: Term::String(text.clone()),
                value: Value::Str(text.clone()),
                pure: true,
                tainted: false,
            },
            Kind::Local(index) => var(Var::Local(*index), Term::Local(*index), env, pos),
            Kind::Arg(index) if *index < frame.argc => {
                var(Var::Arg(*index), Term::Arg(*index), env, pos)
            }
            Kind::Arg(index) => Ev::plain(Term::Arg(*index)),
            Kind::Debug => Ev::plain(Term::Debug),
            Kind::Null => Ev::plain(Term::Null),
            Kind::Name(name) => self.name(name, env, frame, pos),
            Kind::Call(name, args) => self.call(name, args, env, frame)?,
            Kind::Op(code, operands) => self.op(*code, operands, node.at, env, frame, None)?,
            Kind::Err(_) => Ev::effect(Term::Err),
        })
    }

    fn name(&self, name: &NameRef, env: &Env, frame: &Frame, pos: Pos) -> Ev {
        match name.to {
            Resolved::Local(index) => {
                let mut ev = var(Var::Own(index), Term::Own(index), env, pos);
                ev.pure = matches!(
                    frame.locals.get(index).map(|local| &local.kind),
                    Some(ObjKind::Name(_) | ObjKind::BufferField(_))
                );
                ev
            }
            to => match self.ns.definite(to) {
                Ok(id) => Ev::effect(Term::Global(id)),
                Err(_) => Ev::effect(Term::Unresolved(name.name.clone())),
            },
        }
    }

    fn call(
        &mut self,
        name: &NameRef,
        args: &[Node],
        env: &mut Env,
        frame: &mut Frame,
    ) -> Result<Ev> {
        let mut terms = Vec::with_capacity(args.len());
        let mut values = Vec::with_capacity(args.len());
        let mut taints = Vec::with_capacity(args.len());
        for arg in args {
            let ev = self.expr(arg, env, frame, Pos::Value)?;
            terms.push(ev.term);
            values.push(ev.value);
            taints.push(ev.tainted);
        }
        let tainted = taints.iter().any(|taint| *taint);
        let callee = match self.callee(name) {
            None => Callee::Refused(name.name.clone()),
            Some(id) => {
                let key = (id, values, taints);
                if let Some(at) = self.stack.iter().rposition(|on| *on == id) {
                    Callee::Back(self.stack.len() - at)
                } else if let Some(index) = self
                    .cache
                    .get(&key)
                    .filter(|index| !self.calls_back[**index])
                {
                    Callee::Spec(*index)
                } else {
                    if self.stack.len() > self.bounds.depth {
                        return Err(Stop::TooComplex);
                    }
                    let (id, values, taints) = key;
                    Callee::Spec(self.routine(id, values, &taints)?)
                }
            }
        };
        // A buffer or a package reaches the method as the caller's own object, not a copy:
        // what the method may change through an argument is no longer known here.
        for (position, term) in terms.iter().enumerate() {
            let changed = match &callee {
                Callee::Spec(index) => writes_through(&self.routines, *index, position as u8, 0),
                Callee::Back(_) | Callee::Refused(_) => true,
            };
            if changed {
                term.walk(&mut |term| {
                    if let Some(var) = var_of(term) {
                        // What the method writes may come from the other arguments.
                        let tainted = tainted || env.tainted.contains(&var);
                        env.set(var, Value::Unknown, tainted);
                    }
                });
            }
        }
        Ok(Ev {
            term: Term::Call(callee, terms),
            value: Value::Unknown,
            pure: false,
            tainted,
        })
    }

    /// The method a call runs, if the closure may include it.
    fn callee(&self, name: &NameRef) -> Option<ObjId> {
        if matches!(name.to, Resolved::Local(_)) {
            return None;
        }
        let id = self.ns.definite(name.to).ok()?;
        let object = self.ns.object(id);
        let predefined = object.path.last().is_none_or(|seg| seg.0[0] == b'_');
        (matches!(object.kind, ObjKind::Method(_)) && object.span.is_some() && !predefined)
            .then_some(id)
    }

    /// An opcode: computed if it can be, else kept with its operands specialised. In a list
    /// (`out` given), an opcode computed whose only effect is to store into its targets becomes
    /// those stores.
    fn op(
        &mut self,
        code: u16,
        operands: &[Operand],
        at: u32,
        env: &mut Env,
        frame: &mut Frame,
        out: Option<&mut Vec<Term>>,
    ) -> Result<Ev> {
        match code {
            op::STORE | op::COPY_OBJECT => {
                return self.assignment(code, operands, env, frame, out.is_some());
            }
            op::INCREMENT | op::DECREMENT => return self.step(code, operands, env, frame, out),
            op::DEREF_OF => {
                if let Some(ev) = self.deref_index(operands, env, frame)? {
                    return Ok(ev);
                }
            }
            op::CREATE_BIT_FIELD
            | op::CREATE_BYTE_FIELD
            | op::CREATE_WORD_FIELD
            | op::CREATE_DWORD_FIELD
            | op::CREATE_QWORD_FIELD
            | op::CREATE_FIELD => return self.create_field(code, operands, at, env, frame),
            op::NAME => return self.declare_name(operands, at, env, frame),
            op::IF | op::ELSE | op::WHILE | op::RETURN | op::BREAK | op::CONTINUE => {
                return Ok(Ev::effect(Term::Err));
            }
            code if CONTAINERS.contains(&code) => return Ok(Ev::effect(Term::Err)),
            _ => {}
        }
        let Some(info) = parse::opcode(code) else {
            return Ok(Ev::effect(Term::Err));
        };
        let mut converted = Vec::with_capacity(operands.len());
        let mut values: Vec<Option<Value>> = Vec::with_capacity(operands.len());
        let mut targets = Vec::new();
        let mut operands_pure = true;
        let mut tainted = false;
        for (index, (arg, operand)) in info.args.iter().zip(operands).enumerate() {
            let mut value = None;
            let converted_operand = match operand {
                Operand::Node(node) => {
                    let pos = if *arg == Arg::Term {
                        Pos::Value
                    } else {
                        Pos::Ref
                    };
                    let ev = self.expr(node, env, frame, pos)?;
                    if *arg == Arg::Target {
                        if !matches!(ev.term, Term::Null | Term::Debug) {
                            targets.push(index);
                        }
                    } else {
                        operands_pure &= ev.pure;
                        tainted |= ev.tainted;
                    }
                    value = Some(ev.value);
                    Opnd::Term(ev.term)
                }
                Operand::Byte(byte) => Opnd::Byte(*byte),
                Operand::Word(word) => Opnd::Word(*word),
                Operand::DWord(dword) => Opnd::DWord(*dword),
                Operand::Name(_) => match frame.single(at) {
                    Some(local) => Opnd::Declared(local),
                    None => Opnd::Term(Term::Err),
                },
                Operand::Bytes(bytes) => Opnd::Bytes(bytes.clone()),
                Operand::Terms(nodes) => {
                    let mut elements = Vec::with_capacity(nodes.len());
                    for node in nodes {
                        let ev = self.expr(node, env, frame, Pos::Ref)?;
                        operands_pure &= ev.pure;
                        elements.push(ev.term);
                    }
                    Opnd::Terms(elements)
                }
                Operand::Fields(fields) => Opnd::Fields(self.fields(fields, env, frame)?),
                Operand::Else(_) => Opnd::Term(Term::Err),
            };
            values.push(value);
            converted.push(converted_operand);
        }
        let folded = if operands_pure {
            self.fold(code, &values, operands)
        } else {
            None
        };
        let pure = operands_pure
            && targets.is_empty()
            && !EFFECTS.contains(&code)
            && !DECLARATIONS.contains(&code);
        let Some(result) = folded else {
            for target in &targets {
                if let Opnd::Term(term) = &converted[*target] {
                    self.assign(term, Value::Unknown, tainted, false, env, frame);
                }
            }
            let value = match code {
                op::BUFFER => buffer_value(&values, operands),
                _ => Value::Unknown,
            };
            return Ok(Ev {
                term: Term::Op(code, converted),
                value,
                pure,
                tainted,
            });
        };
        if targets.is_empty() {
            return Ok(Ev {
                term: Term::Int(result),
                value: Value::Int(result),
                pure: true,
                tainted,
            });
        }
        let stores = targets.iter().map(|target| {
            let value = self.target_value(code, *target, result, &values);
            match &converted[*target] {
                Opnd::Term(term) => (term.clone(), value),
                _ => (Term::Err, value),
            }
        });
        let stores: Vec<(Term, u64)> = stores.collect();
        for (term, value) in &stores {
            self.assign(term, Value::Int(*value), tainted, false, env, frame);
        }
        if let Some(out) = out {
            for (term, value) in stores {
                self.emit(
                    out,
                    Term::Op(
                        op::STORE,
                        vec![Opnd::Term(Term::Int(value)), Opnd::Term(term)],
                    ),
                )?;
            }
            return Ok(Ev {
                term: Term::Null,
                value: Value::Int(result),
                pure: true,
                tainted,
            });
        }
        Ok(Ev {
            term: Term::Op(code, converted),
            value: Value::Int(result),
            pure: false,
            tainted,
        })
    }

    /// The value an opcode computed from known integers stores into its target `index`.
    fn target_value(&self, code: u16, index: usize, result: u64, values: &[Option<Value>]) -> u64 {
        let int = |index: usize| values.get(index).and_then(|v| v.as_ref()?.int());
        match (code, index, int(0), int(1)) {
            // Divide (dividend, divisor, remainder, quotient).
            (op::DIVIDE, 2, Some(a), Some(b)) => a.checked_rem(b).unwrap_or(0) & self.mask(),
            _ => result,
        }
    }

    /// The value of an opcode whose operands are known, where ACPI defines it without implicit
    /// conversion.
    fn fold(&self, code: u16, values: &[Option<Value>], operands: &[Operand]) -> Option<u64> {
        let value = |index: usize| values.get(index).and_then(Option::as_ref);
        let int = |index: usize| value(index).and_then(Value::int);
        let mask = self.mask();
        let bits = self.width.bytes() as u64 * 8;
        Some(match code {
            op::TO_INTEGER => match value(0)? {
                Value::Int(v) => *v,
                Value::Buf(bytes) if !bytes.is_empty() => {
                    let mut v = 0u64;
                    for (i, byte) in bytes.iter().take(self.width.bytes()).enumerate() {
                        v |= u64::from(*byte) << (8 * i);
                    }
                    v
                }
                _ => return None,
            },
            op::SIZE_OF => match value(0)? {
                Value::Buf(bytes) => bytes.len() as u64 & mask,
                _ => return None,
            },
            op::NOT => !int(0)? & mask,
            op::LNOT => self.truth(int(0)? == 0),
            op::MATCH => self.match_(operands, values)?,
            _ => {
                let (a, b) = (int(0)?, int(1)?);
                let v = match code {
                    op::ADD => a.wrapping_add(b),
                    op::SUBTRACT => a.wrapping_sub(b),
                    op::MULTIPLY => a.wrapping_mul(b),
                    op::DIVIDE => a.checked_div(b)?,
                    op::MOD => a.checked_rem(b)?,
                    op::AND => a & b,
                    op::OR => a | b,
                    op::XOR => a ^ b,
                    op::NAND => !(a & b),
                    op::NOR => !(a | b),
                    op::SHIFT_LEFT if b >= bits => 0,
                    op::SHIFT_LEFT => a << b,
                    op::SHIFT_RIGHT if b >= bits => 0,
                    op::SHIFT_RIGHT => a >> b,
                    op::LAND => self.truth(a != 0 && b != 0),
                    op::LOR => self.truth(a != 0 || b != 0),
                    op::LEQUAL => self.truth(a == b),
                    op::LGREATER => self.truth(a > b),
                    op::LLESS => self.truth(a < b),
                    _ => return None,
                };
                v & mask
            }
        })
    }

    /// `Match (Package () { integers }, MEQ, value, MTR, any, start)`, as iasl writes a
    /// `Case (Package () {…})`: the index of the first element equal to `value`, or `Ones`.
    fn match_(&self, operands: &[Operand], values: &[Option<Value>]) -> Option<u64> {
        let [
            Operand::Node(package),
            Operand::Byte(1),
            _,
            Operand::Byte(0),
            _,
            _,
        ] = operands
        else {
            return None;
        };
        let Kind::Op(op::PACKAGE, elements) = &package.kind else {
            return None;
        };
        let [Operand::Byte(count), Operand::Terms(elements)] = elements.as_slice() else {
            return None;
        };
        if usize::from(*count) != elements.len() {
            return None;
        }
        let constants: Option<Vec<u64>> = elements.iter().map(Node::int).collect();
        let constants = constants?;
        let int = |index: usize| values.get(index).and_then(|v| v.as_ref()?.int());
        let (wanted, _, start) = (int(2)?, int(4)?, int(5)?);
        let start = usize::try_from(start).ok()?;
        Some(
            constants
                .iter()
                .enumerate()
                .skip(start)
                .find(|(_, constant)| **constant & self.mask() == wanted)
                .map_or(self.mask(), |(index, _)| index as u64),
        )
    }

    /// `DerefOf (Index (buffer, k))` over a known buffer.
    fn deref_index(
        &mut self,
        operands: &[Operand],
        env: &mut Env,
        frame: &mut Frame,
    ) -> Result<Option<Ev>> {
        let [Operand::Node(inner)] = operands else {
            return Ok(None);
        };
        let Kind::Op(op::INDEX, index_operands) = &inner.kind else {
            return Ok(None);
        };
        let [
            Operand::Node(source),
            Operand::Node(index),
            Operand::Node(target),
        ] = index_operands.as_slice()
        else {
            return Ok(None);
        };
        if !matches!(target.kind, Kind::Null) {
            return Ok(None);
        }
        let source = self.expr(source, env, frame, Pos::Value)?;
        let index = self.expr(index, env, frame, Pos::Value)?;
        let pure = source.pure && index.pure;
        let tainted = source.tainted || index.tainted;
        if pure
            && let (Value::Buf(bytes), Some(at)) = (&source.value, index.value.int())
            && let Some(byte) = usize::try_from(at).ok().and_then(|at| bytes.get(at))
        {
            let mut ev = Ev::constant(u64::from(*byte));
            ev.tainted = tainted;
            return Ok(Some(ev));
        }
        let indexed = Term::Op(
            op::INDEX,
            vec![
                Opnd::Term(source.term),
                Opnd::Term(index.term),
                Opnd::Term(Term::Null),
            ],
        );
        Ok(Some(Ev {
            term: Term::Op(op::DEREF_OF, vec![Opnd::Term(indexed)]),
            value: Value::Unknown,
            pure,
            tainted,
        }))
    }

    /// `Store` and `CopyObject`. A store into `Debug` keeps only what has an effect.
    fn assignment(
        &mut self,
        code: u16,
        operands: &[Operand],
        env: &mut Env,
        frame: &mut Frame,
        statement: bool,
    ) -> Result<Ev> {
        let [Operand::Node(source), Operand::Node(target)] = operands else {
            return Ok(Ev::effect(Term::Err));
        };
        let source = self.expr(source, env, frame, Pos::Value)?;
        let target = self.expr(target, env, frame, Pos::Ref)?;
        if statement && matches!(target.term, Term::Debug) {
            return Ok(if source.pure { Ev::nothing() } else { source });
        }
        self.assign(
            &target.term,
            source.value.clone(),
            source.tainted,
            code == op::COPY_OBJECT,
            env,
            frame,
        );
        Ok(Ev {
            term: Term::Op(code, vec![Opnd::Term(source.term), Opnd::Term(target.term)]),
            value: source.value,
            pure: false,
            tainted: source.tainted,
        })
    }

    /// `Increment` and `Decrement`: a store of the next value when it is known.
    fn step(
        &mut self,
        code: u16,
        operands: &[Operand],
        env: &mut Env,
        frame: &mut Frame,
        out: Option<&mut Vec<Term>>,
    ) -> Result<Ev> {
        let [Operand::Node(target)] = operands else {
            return Ok(Ev::effect(Term::Err));
        };
        let target = self.expr(target, env, frame, Pos::Ref)?;
        let var = var_of(&target.term);
        let tainted = var.is_some_and(|var| env.tainted.contains(&var));
        let next = var.and_then(|var| env.get(var).int()).map(|value| {
            let next = if code == op::INCREMENT {
                value.wrapping_add(1)
            } else {
                value.wrapping_sub(1)
            };
            next & self.mask()
        });
        let value = next.map_or(Value::Unknown, Value::Int);
        self.assign(&target.term, value.clone(), tainted, false, env, frame);
        if let (Some(out), Some(next), Some(Var::Local(_) | Var::Own(_))) = (out, next, var) {
            self.emit(
                out,
                Term::Op(
                    op::STORE,
                    vec![Opnd::Term(Term::Int(next)), Opnd::Term(target.term)],
                ),
            )?;
            return Ok(Ev::nothing());
        }
        Ok(Ev {
            term: Term::Op(code, vec![Opnd::Term(target.term)]),
            value,
            pure: false,
            tainted,
        })
    }

    /// `CreateBitField` … `CreateQWordField` and `CreateField`: over a known buffer, the field
    /// has a known value until that buffer changes.
    fn create_field(
        &mut self,
        code: u16,
        operands: &[Operand],
        at: u32,
        env: &mut Env,
        frame: &mut Frame,
    ) -> Result<Ev> {
        let mut evs = Vec::new();
        for operand in operands {
            if let Operand::Node(node) = operand {
                evs.push(self.expr(node, env, frame, Pos::Value)?);
            }
        }
        let expected = if code == op::CREATE_FIELD { 3 } else { 2 };
        let Some(declared) = frame.single(at).filter(|_| evs.len() == expected) else {
            return Ok(Ev::effect(Term::Err));
        };
        let value = self.field_value(code, &evs);
        let tainted = evs.iter().any(|ev| ev.tainted);
        let source = var_of(&evs[0].term);
        let pure = evs.iter().all(|ev| ev.pure);
        env.set(Var::Own(declared), value.clone(), tainted);
        if let Some(source) = source {
            env.aliases.insert(declared, source);
        }
        if value.is_known() && pure {
            frame.droppable.insert(declared);
        }
        let mut converted: Vec<Opnd> = evs.into_iter().map(|ev| Opnd::Term(ev.term)).collect();
        converted.push(Opnd::Declared(declared));
        Ok(Ev::effect(Term::Op(code, converted)))
    }

    fn field_value(&self, code: u16, evs: &[Ev]) -> Value {
        let Value::Buf(bytes) = &evs[0].value else {
            return Value::Unknown;
        };
        let Some(index) = evs[1].value.int() else {
            return Value::Unknown;
        };
        let place = match code {
            op::CREATE_BIT_FIELD => Some((index, 1)),
            op::CREATE_BYTE_FIELD => index.checked_mul(8).map(|start| (start, 8)),
            op::CREATE_WORD_FIELD => index.checked_mul(8).map(|start| (start, 16)),
            op::CREATE_DWORD_FIELD => index.checked_mul(8).map(|start| (start, 32)),
            op::CREATE_QWORD_FIELD => index.checked_mul(8).map(|start| (start, 64)),
            _ => evs
                .get(2)
                .and_then(|ev| ev.value.int())
                .map(|bits| (index, bits)),
        };
        let Some((start, bits)) = place else {
            return Value::Unknown;
        };
        let total = bytes.len() as u64 * 8;
        if bits == 0 || start.checked_add(bits).is_none_or(|end| end > total) {
            return Value::Unknown;
        }
        let bit = |at: u64| (bytes[(at / 8) as usize] >> (at % 8)) & 1;
        if bits <= self.width.bytes() as u64 * 8 {
            let mut value = 0u64;
            for i in 0..bits {
                value |= u64::from(bit(start + i)) << i;
            }
            Value::Int(value)
        } else {
            let mut out = vec![0u8; bits.div_ceil(8) as usize];
            for i in 0..bits {
                out[(i / 8) as usize] |= bit(start + i) << (i % 8);
            }
            Value::Buf(out)
        }
    }

    /// `Name (X, data)` in a method: X holds the value of its data.
    fn declare_name(
        &mut self,
        operands: &[Operand],
        at: u32,
        env: &mut Env,
        frame: &mut Frame,
    ) -> Result<Ev> {
        let [Operand::Name(_), Operand::Node(data)] = operands else {
            return Ok(Ev::effect(Term::Err));
        };
        let Some(declared) = frame.single(at) else {
            return Ok(Ev::effect(Term::Err));
        };
        let data = self.expr(data, env, frame, Pos::Ref)?;
        env.set(Var::Own(declared), data.value, false);
        Ok(Ev::effect(Term::Op(
            op::NAME,
            vec![Opnd::Declared(declared), Opnd::Term(data.term)],
        )))
    }

    fn fields(
        &mut self,
        fields: &[FieldElement],
        env: &mut Env,
        frame: &mut Frame,
    ) -> Result<Vec<FieldSpec>> {
        let mut specs = Vec::with_capacity(fields.len());
        for field in fields {
            specs.push(match field {
                FieldElement::Named { seg, bits } => FieldSpec::Named {
                    seg: *seg,
                    bits: *bits,
                },
                FieldElement::Reserved { bits } => FieldSpec::Reserved(*bits),
                FieldElement::Access { kind, attrib } => FieldSpec::Access {
                    kind: *kind,
                    attrib: *attrib,
                },
                FieldElement::ExtendedAccess {
                    kind,
                    attrib,
                    length,
                } => FieldSpec::ExtendedAccess {
                    kind: *kind,
                    attrib: *attrib,
                    length: *length,
                },
                FieldElement::Connect(Connection::Name(name)) => {
                    FieldSpec::Connect(self.name(name, env, frame, Pos::Ref).term)
                }
                FieldElement::Connect(Connection::Buffer(node)) => {
                    FieldSpec::Connect(self.expr(node, env, frame, Pos::Ref)?.term)
                }
            });
        }
        Ok(specs)
    }

    /// What a store into `target` changes in what is known. `copy`: a `CopyObject`, which
    /// replaces the object; a `Store` converts the value to the type of a named object.
    fn assign(
        &mut self,
        target: &Term,
        value: Value,
        tainted: bool,
        copy: bool,
        env: &mut Env,
        frame: &mut Frame,
    ) {
        match target {
            Term::Local(index) => env.set(Var::Local(*index), value, tainted),
            Term::Arg(index) => self.clobber(Var::Arg(*index), tainted, env),
            Term::Own(index) => match frame.locals.get(*index).map(|local| &local.kind) {
                Some(ObjKind::Name(data)) => {
                    let value = if copy {
                        frame.retyped.insert(*index);
                        value
                    } else if frame.retyped.contains(index) {
                        Value::Unknown
                    } else {
                        self.convert(value, data, &env.get(Var::Own(*index)))
                    };
                    env.set(Var::Own(*index), value, tainted);
                }
                Some(ObjKind::BufferField(field)) => {
                    // The bytes of the buffer the field is part of change.
                    let source = env
                        .aliases
                        .get(index)
                        .copied()
                        .or_else(|| node_var(&field.source));
                    let tainted = tainted || source.is_some_and(|var| env.tainted.contains(&var));
                    if let Some(source) = source {
                        self.clobber(source, tainted, env);
                    }
                    env.set(Var::Own(*index), Value::Unknown, tainted);
                }
                _ => {}
            },
            Term::Op(op::INDEX, operands) => {
                if let Some(Opnd::Term(source)) = operands.first()
                    && let Some(source) = var_of(source)
                {
                    self.clobber(source, tainted, env);
                }
            }
            Term::Op(op::DEREF_OF | op::REF_OF, _) => {
                // A store through a reference may change any variable.
                env.values.clear();
                env.aliases.clear();
                self.facts.writes_arg = true;
            }
            _ => {}
        }
    }

    /// The value a `Store` of `value` leaves in a `Name` declared with `data` that holds
    /// `current`: the interpreter converts it to the type of the `Name` (ACPI 6.5 section
    /// 19.3.5). Only the conversions that need no rule beyond `ToInteger` are followed.
    fn convert(&self, value: Value, data: &Node, current: &Value) -> Value {
        let integer = matches!(data.kind, Kind::Int { .. });
        match (value, current) {
            (Value::Int(value), _) if integer => Value::Int(value),
            (Value::Buf(bytes), _) if integer && !bytes.is_empty() => {
                let mut value = 0u64;
                for (i, byte) in bytes.iter().take(self.width.bytes()).enumerate() {
                    value |= u64::from(*byte) << (8 * i);
                }
                Value::Int(value)
            }
            // A buffer of the same length is copied as it is.
            (Value::Buf(bytes), Value::Buf(old)) if !integer && bytes.len() == old.len() => {
                Value::Buf(bytes)
            }
            _ => Value::Unknown,
        }
    }

    /// A part of `var` is written with a value that comes from Arg1 or Arg2 when `tainted`: its
    /// value is no longer known, and it comes from them if either it did or the value does.
    fn clobber(&mut self, var: Var, tainted: bool, env: &mut Env) {
        if matches!(var, Var::Arg(_)) {
            self.facts.writes_arg = true;
        }
        let tainted = tainted || env.tainted.contains(&var);
        env.set(var, Value::Unknown, tainted);
    }
}

/// A variable read where it stands: replaced by its value when that is a known integer and
/// the value is used.
fn var(var: Var, term: Term, env: &Env, pos: Pos) -> Ev {
    let value = env.get(var);
    let tainted = env.tainted.contains(&var);
    let term = match (&value, pos) {
        (Value::Int(known), Pos::Value) => Term::Int(*known),
        _ => term,
    };
    Ev {
        term,
        value,
        pure: true,
        tainted,
    }
}

/// The variable a buffer field's source names, when it is one.
fn node_var(node: &Node) -> Option<Var> {
    match &node.kind {
        Kind::Local(index) => Some(Var::Local(*index)),
        Kind::Arg(index) => Some(Var::Arg(*index)),
        Kind::Name(NameRef {
            to: Resolved::Local(index),
            ..
        }) => Some(Var::Own(*index)),
        _ => None,
    }
}

/// The value of `Buffer (size) { bytes }` when its size is known.
fn buffer_value(values: &[Option<Value>], operands: &[Operand]) -> Value {
    let (Some(Some(Value::Int(size))), Some(Operand::Bytes(bytes))) =
        (values.first(), operands.get(1))
    else {
        return Value::Unknown;
    };
    if *size > MAX_BUFFER {
        return Value::Unknown;
    }
    let mut buffer = bytes.clone();
    if buffer.len() < *size as usize {
        buffer.resize(*size as usize, 0);
    }
    Value::Buf(buffer)
}

/// An opcode `code` (`Break` or `Continue`) of this loop (not of a loop inside it) among
/// `nodes`.
fn nodes_exit_loop(nodes: &[Node], code: u16) -> bool {
    nodes.iter().any(|node| match &node.kind {
        Kind::Op(found, _) if *found == code => true,
        Kind::Op(op::IF, operands) => operands.iter().any(|operand| match operand {
            Operand::Terms(terms) | Operand::Else(terms) => nodes_exit_loop(terms, code),
            _ => false,
        }),
        _ => false,
    })
}

/// An opcode `code` (`Break` or `Continue`) of this loop among `terms`.
pub(crate) fn terms_exit_loop(terms: &[Term], code: u16) -> bool {
    terms.iter().any(|term| match term {
        Term::Op(found, _) if *found == code => true,
        Term::Op(op::IF, operands) => operands.iter().any(|operand| match operand {
            Opnd::Terms(terms) | Opnd::Else(terms) => terms_exit_loop(terms, code),
            _ => false,
        }),
        _ => false,
    })
}

/// The variables `nodes` may write: the targets of stores and opcodes, the buffer a store into
/// one of its elements changes, what a declaration declares, the variables a reference is
/// taken to, and those passed to a method (which may change a buffer it is given). A store
/// through a reference may write anything.
fn loop_writes(nodes: &[Node], frame: &Frame) -> Written {
    fn target(node: &Node, written: &mut Written) {
        match &node.kind {
            Kind::Debug | Kind::Null => {}
            Kind::Op(op::INDEX, operands) => match operands.first() {
                Some(Operand::Node(source)) => target(source, written),
                _ => written.anything = true,
            },
            Kind::Name(name) if !matches!(name.to, Resolved::Local(_)) => {}
            _ => match node_var(node) {
                Some(var) => {
                    written.vars.insert(var);
                }
                None => written.anything = true,
            },
        }
    }
    let mut written = Written::default();
    for node in nodes {
        node.walk(&mut |node| match &node.kind {
            Kind::Call(_, args) => {
                for arg in args {
                    arg.walk(&mut |node| written.vars.extend(node_var(node)));
                }
            }
            Kind::Op(code, operands) => {
                if let Some(declared) = frame.declared.get(&node.at)
                    && operands
                        .iter()
                        .any(|operand| matches!(operand, Operand::Name(_)))
                {
                    written
                        .vars
                        .extend(declared.iter().map(|index| Var::Own(*index)));
                }
                let Some(info) = parse::opcode(*code) else {
                    return;
                };
                for (index, (arg, operand)) in info.args.iter().zip(operands).enumerate() {
                    let Operand::Node(operand) = operand else {
                        continue;
                    };
                    let reference = matches!(*code, op::REF_OF | op::COND_REF_OF) && index == 0;
                    if *arg == Arg::Target
                        || is_target(*code, index)
                        || matches!(*code, op::INCREMENT | op::DECREMENT)
                        || reference
                    {
                        target(operand, &mut written);
                    }
                }
            }
            _ => {}
        });
    }
    written
}

/// Whether the specialised method `routine` may change, through its argument `arg`, the
/// object its caller passed: a store into the argument (which writes through a reference it
/// holds), into an element of it or into a field over it, a reference taken to it, the argument
/// passed on to a method that may, or a store through any reference.
fn writes_through(routines: &[Routine], routine: usize, arg: u8, depth: usize) -> bool {
    let Some(code) = routines.get(routine) else {
        return true;
    };
    if depth > MAX_NESTING as usize {
        return true;
    }
    code.terms
        .iter()
        .any(|term| term_writes_through(routines, code, term, arg, depth))
}

fn term_writes_through(
    routines: &[Routine],
    method: &Routine,
    term: &Term,
    arg: u8,
    depth: usize,
) -> bool {
    let me = Term::Arg(arg);
    let mentions = |term: &Term| {
        let mut found = false;
        term.walk(&mut |term| found |= *term == me);
        found
    };
    let over_arg = |field: usize| {
        matches!(
            method.locals.get(field).map(|local| &local.kind),
            Some(ObjKind::BufferField(field)) if matches!(field.source.kind, Kind::Arg(index) if index == arg)
        )
    };
    let written = |target: &Term| match target {
        Term::Arg(index) => *index == arg,
        Term::Own(field) => over_arg(*field),
        Term::Op(op::INDEX, operands) => {
            matches!(operands.first(), Some(Opnd::Term(source)) if mentions(source))
        }
        Term::Op(op::DEREF_OF | op::REF_OF, _) => true,
        _ => false,
    };
    let recurse = |term: &Term| term_writes_through(routines, method, term, arg, depth);
    match term {
        Term::Call(callee, args) => args.iter().enumerate().any(|(position, value)| {
            recurse(value)
                || (mentions(value)
                    && match callee {
                        Callee::Spec(index) => {
                            writes_through(routines, *index, position as u8, depth + 1)
                        }
                        Callee::Back(_) | Callee::Refused(_) => true,
                    })
        }),
        Term::Op(op::REF_OF | op::COND_REF_OF, operands) if matches!(operands.first(), Some(Opnd::Term(target)) if mentions(target)) => {
            true
        }
        // `DerefOf (Index (Arg, k))` reads an element.
        Term::Op(op::DEREF_OF, operands) => match operands.first() {
            Some(Opnd::Term(Term::Op(op::INDEX, inner))) => {
                inner.iter().any(|operand| match operand {
                    Opnd::Term(term) => recurse(term),
                    _ => false,
                })
            }
            Some(Opnd::Term(term)) => recurse(term),
            _ => false,
        },
        // An element taken as a reference may be written through.
        Term::Op(op::INDEX, operands) if matches!(operands.first(), Some(Opnd::Term(source)) if mentions(source)) => {
            true
        }
        Term::Op(code, operands) => {
            operands
                .iter()
                .enumerate()
                .any(|(index, operand)| match operand {
                    Opnd::Term(term) => {
                        let target = is_target(*code, index)
                            || matches!(*code, op::INCREMENT | op::DECREMENT);
                        (target && written(term)) || recurse(term)
                    }
                    Opnd::Terms(terms) | Opnd::Else(terms) => terms.iter().any(recurse),
                    _ => false,
                })
        }
        _ => false,
    }
}

/// Whether the operand `index` of `code` is written to, not read.
pub(crate) fn is_target(code: u16, index: usize) -> bool {
    match code {
        op::STORE | op::COPY_OBJECT => index == 1,
        _ => parse::opcode(code).is_some_and(|info| info.args.get(index) == Some(&Arg::Target)),
    }
}

/// Drops what the specialisation made useless in one method: stores of a constant into a local
/// that is never read (every read was replaced by the value), then declarations of the method's
/// own objects that nothing refers to.
fn prune(terms: Vec<Term>, locals: &[Local], droppable: &BTreeSet<usize>) -> Vec<Term> {
    let mut reads = BTreeSet::new();
    for term in &terms {
        count_reads(term, &mut reads);
    }
    let unread = |target: &Term| match target {
        Term::Local(index) => !reads.contains(&Var::Local(*index)),
        Term::Own(index) => {
            matches!(
                locals.get(*index).map(|local| &local.kind),
                Some(ObjKind::Name(_))
            ) && !reads.contains(&Var::Own(*index))
        }
        _ => false,
    };
    let terms = retain_statements(terms, &mut |term| match term {
        Term::Op(op::STORE, operands) => !matches!(
            operands.as_slice(),
            [Opnd::Term(source), Opnd::Term(target)] if is_literal(source) && unread(target)
        ),
        _ => true,
    });
    let mut referred = BTreeSet::new();
    for term in &terms {
        term.walk(&mut |term| {
            if let Term::Own(index) = term {
                referred.insert(*index);
            }
        });
    }
    retain_statements(terms, &mut |term| {
        let Term::Op(code, operands) = term else {
            return true;
        };
        let Some(index) = operands.iter().find_map(|operand| match operand {
            Opnd::Declared(index) => Some(index),
            _ => None,
        }) else {
            return true;
        };
        if referred.contains(index) {
            return true;
        }
        match *code {
            op::NAME => !matches!(operands.get(1), Some(Opnd::Term(data)) if is_literal(data)),
            op::CREATE_BIT_FIELD
            | op::CREATE_BYTE_FIELD
            | op::CREATE_WORD_FIELD
            | op::CREATE_DWORD_FIELD
            | op::CREATE_QWORD_FIELD
            | op::CREATE_FIELD => !droppable.contains(index),
            _ => true,
        }
    })
}

/// The variables a term reads (a store's target is not read).
fn count_reads(term: &Term, reads: &mut BTreeSet<Var>) {
    match term {
        Term::Local(index) => {
            reads.insert(Var::Local(*index));
        }
        Term::Own(index) => {
            reads.insert(Var::Own(*index));
        }
        Term::Call(_, args) => args.iter().for_each(|arg| count_reads(arg, reads)),
        Term::Op(code, operands) => {
            for (index, operand) in operands.iter().enumerate() {
                match operand {
                    Opnd::Term(Term::Local(_) | Term::Own(_)) if is_target(*code, index) => {}
                    Opnd::Term(term) => count_reads(term, reads),
                    Opnd::Terms(terms) | Opnd::Else(terms) => {
                        terms.iter().for_each(|term| count_reads(term, reads))
                    }
                    Opnd::Fields(fields) => {
                        for field in fields {
                            if let FieldSpec::Connect(term) = field {
                                count_reads(term, reads);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Keeps the statements `keep` accepts, in every list (the arms of `If`, the body of `While`).
/// An `Else` left empty is dropped.
fn retain_statements(terms: Vec<Term>, keep: &mut impl FnMut(&Term) -> bool) -> Vec<Term> {
    let mut kept = Vec::with_capacity(terms.len());
    for term in terms {
        if !keep(&term) {
            continue;
        }
        let term = match term {
            Term::Op(code @ (op::IF | op::WHILE), operands) => {
                let mut inner = Vec::with_capacity(operands.len());
                for operand in operands {
                    match operand {
                        Opnd::Terms(terms) => {
                            inner.push(Opnd::Terms(retain_statements(terms, keep)))
                        }
                        Opnd::Else(terms) => {
                            let terms = retain_statements(terms, keep);
                            if !terms.is_empty() {
                                inner.push(Opnd::Else(terms));
                            }
                        }
                        operand => inner.push(operand),
                    }
                }
                Term::Op(code, inner)
            }
            term => term,
        };
        kept.push(term);
    }
    kept
}

/// Synthetic laptops for the tests of the specialiser, the canonical form and the property
/// check, built with the test assembler. Every name and number is made up.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::aml::asm::{self, Aml, Fld};
    use crate::aml::canon::{self, Call, Hashes, Input};
    use crate::aml::{Limits, Table};

    pub const SYSTEM_MEMORY: u8 = 0;
    pub const SYSTEM_IO: u8 = 1;
    pub const EMBEDDED_CONTROL: u8 = 3;

    /// A made-up GUID.
    pub const GUID: [u8; 16] = [
        0x4C, 0x43, 0x54, 0x31, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA,
        0xBB,
    ];

    /// What may differ between two synthetic laptops: the WMI device `\_SB.WMI1` holds the
    /// methods each test writes (the handler is `WMAB`), next to an EC with fan and temperature
    /// fields and a mutex, an SMI port, an index field, a memory region and a `Name`.
    #[derive(Clone, Debug)]
    pub struct Machine {
        pub pci: &'static str,
        pub lpc: &'static str,
        pub ec_space: u8,
        pub fan_offset: u32,
        pub gnvs: u64,
        pub smi_port: u64,
        pub oem_table_id: &'static str,
        pub oem_revision: u32,
        pub revision: u8,
        pub version: u64,
        /// Unrelated `Name`s declared first, which move every object to another id.
        pub padding: usize,
    }

    impl Default for Machine {
        fn default() -> Self {
            Self {
                pci: "PCI0",
                lpc: "LPC0",
                ec_space: EMBEDDED_CONTROL,
                fan_offset: 0x20,
                gnvs: 0x9A00_1018,
                smi_port: 0xB2,
                oem_table_id: "LCWMI",
                oem_revision: 1,
                revision: 2,
                version: 1,
                padding: 0,
            }
        }
    }

    impl Machine {
        /// The absolute path of an object of the EC.
        pub fn ec(&self, seg: &str) -> String {
            format!("\\_SB.{}.{}.EC0.{seg}", self.pci, self.lpc)
        }

        /// The absolute path of an object of the LPC bridge (`SMIC`, `CMS0`).
        pub fn lpc(&self, seg: &str) -> String {
            format!("\\_SB.{}.{}.{seg}", self.pci, self.lpc)
        }

        pub fn dsdt(&self, wmi: &[Aml]) -> Vec<u8> {
            let ec = asm::device(
                "EC0",
                &[
                    asm::name("_HID", asm::dword(asm::eisa_id("PNP0C09"))),
                    asm::region("ERAM", self.ec_space, asm::zero(), asm::int(0x100)),
                    asm::field(
                        "ERAM",
                        0x11,
                        &[
                            Fld::Offset(self.fan_offset),
                            Fld::Named("FAN1", 8),
                            Fld::Named("FAN2", 8),
                            Fld::Offset(0x40),
                            Fld::Named("TMP1", 8),
                            Fld::Named("TMP2", 8),
                        ],
                    ),
                    asm::mutex("ECMX", 0),
                ],
            );
            let lpc = asm::device(
                self.lpc,
                &[
                    ec,
                    asm::region("SMIP", SYSTEM_IO, asm::int(self.smi_port), asm::one()),
                    asm::field("SMIP", 0x01, &[Fld::Named("SMIC", 8)]),
                    asm::region("IDXP", SYSTEM_IO, asm::word(0x72), asm::byte(2)),
                    asm::field(
                        "IDXP",
                        0x01,
                        &[Fld::Named("IDX0", 8), Fld::Named("DAT0", 8)],
                    ),
                    asm::index_field("IDX0", "DAT0", 0x01, &[Fld::Named("CMS0", 8)]),
                ],
            );
            let pci = asm::device(self.pci, &[asm::name("_ADR", asm::zero()), lpc]);
            let mut device = vec![
                asm::name("_HID", asm::dword(asm::eisa_id("PNP0C14"))),
                asm::name("_UID", asm::string("LCT")),
            ];
            device.extend_from_slice(wmi);
            let header = asm::Header {
                oem_revision: self.oem_revision,
                ..asm::Header::new("DSDT", self.revision, self.oem_table_id)
            };
            let mut body: Vec<Aml> = (0..self.padding)
                .map(|i| asm::name(&format!("P{i:03}"), asm::zero()))
                .collect();
            body.extend([
                asm::region("GNVS", SYSTEM_MEMORY, asm::int(self.gnvs), asm::int(0x100)),
                asm::field("GNVS", 0x00, &[Fld::Offset(0x10), Fld::Named("GMOD", 8)]),
                asm::name("GVER", asm::int(self.version)),
                asm::event("GEVT"),
                asm::scope("\\_SB", &[pci, asm::device("WMI1", &device)]),
            ]);
            asm::table_with(&header, &body)
        }

        pub fn load(&self, wmi: &[Aml]) -> Namespace {
            load(&[self.dsdt(wmi)])
        }

        /// The path hash of `WMAB` for one call.
        pub fn path_hash(&self, wmi: &[Aml], method: u8, input: Option<&[u8]>) -> String {
            let ns = self.load(wmi);
            hashes(&ns, &run(&ns, method, input), method, input).path
        }
    }

    pub fn load(tables: &[Vec<u8>]) -> Namespace {
        let tables = tables
            .iter()
            .map(|bytes| Table::parse(bytes.clone()).expect("a table"))
            .collect();
        Namespace::load(tables, Limits::DEFAULT).expect("within the limits")
    }

    pub fn method(ns: &Namespace, path: &str) -> ObjId {
        match ns.find(path) {
            Resolved::Object(id) => id,
            other => panic!("{path}: {other:?}"),
        }
    }

    /// `WMAB` specialised for method `method` with `input` (`None`: a setter, unknown input).
    pub fn run(ns: &Namespace, method_id: u8, input: Option<&[u8]>) -> Residual {
        let input = input.map_or(Value::Unknown, |bytes| Value::Buf(bytes.to_vec()));
        specialise(
            ns,
            method(ns, "\\_SB.WMI1.WMAB"),
            &[Value::Int(0), Value::Int(method_id.into()), input],
        )
    }

    pub fn hashes(ns: &Namespace, residual: &Residual, method: u8, input: Option<&[u8]>) -> Hashes {
        let call = Call {
            guid: GUID,
            method,
            input: input.map_or(Input::Symbolic, Input::Bytes),
        };
        canon::hashes(ns, residual, &call)
    }

    /// The handler, `Method (WMAB, 3, Serialized)`.
    pub fn wmab(body: &[Aml]) -> Aml {
        asm::method("WMAB", 3, true, 0, body)
    }

    /// A fan getter under the EC mutex:
    /// `Local0 = Zero; If (Acquire (ECMX, 0xA000) == Zero) { Local0 = fan * 100;
    /// Release (ECMX) } Return (Local0)`.
    pub fn fan_arm(machine: &Machine, fan: &str) -> Vec<Aml> {
        vec![
            asm::store(asm::zero(), asm::local(0)),
            asm::if_(
                asm::equal(asm::acquire(&machine.ec("ECMX"), 0xA000), asm::zero()),
                &[
                    asm::store(
                        asm::op(
                            op::MULTIPLY,
                            &[asm::path(&machine.ec(fan)), asm::byte(100), asm::null()],
                        ),
                        asm::local(0),
                    ),
                    asm::release(&machine.ec("ECMX")),
                ],
            ),
            asm::ret(asm::local(0)),
        ]
    }

    /// Every term of every routine, flattened.
    pub fn all_terms(residual: &Residual) -> Vec<Term> {
        let mut terms = Vec::new();
        for routine in &residual.routines {
            for term in &routine.terms {
                term.walk(&mut |term| terms.push(term.clone()));
            }
        }
        terms
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::aml::asm::{self, Case};

    fn le(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    /// The G2 shape: `CreateByteField (Arg2, 3, X)`, `Switch (ToInteger (X))`, then
    /// `If (ToInteger (Arg2) == id)` in each case.
    fn g2_handler(machine: &Machine) -> Vec<u8> {
        let id_is = |id: u32| asm::equal(asm::to_integer(asm::arg(2)), asm::dword(id));
        let (temp, switch) = asm::switch(
            "_T_0",
            asm::to_integer(asm::path("IDB3")),
            &[
                (
                    Case::Value(asm::byte(4)),
                    vec![
                        asm::if_(id_is(0x0403_0001), &fan_arm(machine, "FAN1")),
                        asm::if_(id_is(0x0403_0002), &fan_arm(machine, "FAN2")),
                    ],
                ),
                (
                    Case::Value(asm::byte(5)),
                    vec![asm::if_(
                        id_is(0x0504_0000),
                        &[asm::ret(asm::path(&machine.ec("TMP1")))],
                    )],
                ),
            ],
            None,
        );
        machine.dsdt(&[wmab(&[
            temp,
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(0x11)),
                &[
                    asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::byte(3), "IDB3"),
                    switch,
                ],
            ),
            asm::ret(asm::zero()),
        ])])
    }

    #[test]
    fn the_g2_dispatch_folds_to_one_arm() {
        for revision in [1, 2] {
            let machine = Machine {
                revision,
                ..Machine::default()
            };
            let ns = load(&[g2_handler(&machine)]);
            for (id, fan) in [(0x0403_0001, "FAN1"), (0x0403_0002, "FAN2")] {
                let input = le(&[id, 0]);
                let residual = run(&ns, 0x11, Some(&input));
                assert!(residual.is_complete(), "{:?}", residual.gap);
                assert!(!residual.is_missing());
                assert_eq!(residual.facts, Facts::default());
                assert_eq!(residual.routines.len(), 1);
                // Nothing of the dispatch is left: no argument, no If on it, no temporary.
                assert!(
                    all_terms(&residual)
                        .iter()
                        .all(|term| !matches!(term, Term::Arg(_) | Term::Own(_))),
                    "{:?}",
                    residual.routines[0].terms
                );
                // The same code as a handler that is only that arm.
                let plain = machine.path_hash(&[wmab(&fan_arm(&machine, fan))], 0x11, Some(&input));
                assert_eq!(
                    hashes(&ns, &residual, 0x11, Some(&input)).path,
                    plain,
                    "{id:#x} on revision {revision}"
                );
            }
            // An id with no branch.
            let input = le(&[0x0403_0009, 0]);
            assert!(run(&ns, 0x11, Some(&input)).is_missing());
            let input = le(&[0x0604_0000, 0]);
            assert!(run(&ns, 0x11, Some(&input)).is_missing());
        }
    }

    #[test]
    fn a_buffer_compared_with_an_integer_is_not_folded() {
        let machine = Machine::default();
        let fan = asm::ret(asm::path(&machine.ec("FAN1")));
        // Arg2 is a buffer: `Arg2 == 3` converts, and stays.
        let ns = machine.load(&[wmab(&[
            asm::if_(
                asm::equal(asm::arg(2), asm::byte(3)),
                std::slice::from_ref(&fan),
            ),
            asm::ret(asm::zero()),
        ])]);
        let residual = run(&ns, 7, Some(&[3]));
        assert!(residual.facts.dispatch_unfolded);
        assert!(!residual.is_missing());
        assert!(matches!(residual.routines[0].terms[0], Term::Op(op::IF, _)));
        // ToInteger (Arg2) == 3 is an integer comparison, and folds.
        let ns = machine.load(&[wmab(&[
            asm::if_(
                asm::equal(asm::to_integer(asm::arg(2)), asm::byte(3)),
                &[fan],
            ),
            asm::ret(asm::zero()),
        ])]);
        let residual = run(&ns, 7, Some(&[3]));
        assert!(!residual.facts.dispatch_unfolded);
        let [Term::Op(op::RETURN, operands)] = residual.routines[0].terms.as_slice() else {
            panic!("{:?}", residual.routines[0].terms);
        };
        assert!(matches!(operands[0], Opnd::Term(Term::Global(_))));
        // A string is never converted either.
        let ns = machine.load(&[wmab(&[
            asm::if_(
                asm::equal(asm::to_integer(asm::string("3")), asm::byte(3)),
                &[asm::ret(asm::one())],
            ),
            asm::ret(asm::zero()),
        ])]);
        assert!(matches!(
            run(&ns, 7, Some(&[3])).routines[0].terms[0],
            Term::Op(op::IF, _)
        ));
    }

    #[test]
    fn a_buffer_written_without_the_arguments_does_not_come_from_them() {
        // The shape of firmware helpers that build a buffer from a field, then test it: the
        // test is not part of the dispatch, whatever the buffer field is written with.
        let machine = Machine::default();
        let handler = |value: asm::Aml| {
            wmab(&[
                asm::name("LBUF", asm::buffer_sized(asm::byte(4), &[])),
                asm::create(
                    op::CREATE_BYTE_FIELD,
                    asm::path("LBUF"),
                    asm::zero(),
                    "LB00",
                ),
                asm::store(value, asm::path("LB00")),
                asm::if_(
                    asm::equal(asm::path("LB00"), asm::one()),
                    &[asm::ret(asm::path(&machine.ec("FAN2")))],
                ),
                asm::ret(asm::path(&machine.ec("FAN1"))),
            ])
        };
        let ns = machine.load(&[handler(asm::path(&machine.ec("TMP1")))]);
        let residual = run(&ns, 7, Some(&[0]));
        assert!(residual.is_complete(), "{:?}", residual.gap);
        assert!(!residual.facts.dispatch_unfolded);
        assert!(matches!(residual.routines[0].terms[3], Term::Op(op::IF, _)));
        // Written with a value that comes from Arg2, the test is part of the dispatch.
        let from_arg = asm::op(
            op::ADD,
            &[
                asm::to_integer(asm::arg(2)),
                asm::path(&machine.ec("TMP1")),
                asm::null(),
            ],
        );
        let ns = machine.load(&[handler(from_arg)]);
        assert!(run(&ns, 7, Some(&[0])).facts.dispatch_unfolded);
    }

    #[test]
    fn an_absent_id_and_a_constant_getter_are_missing() {
        let machine = Machine::default();
        let wmi = [wmab(&[
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(7)),
                &fan_arm(&machine, "FAN1"),
            ),
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(18)),
                &[asm::ret(asm::byte(0x2D))],
            ),
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(19)),
                &[asm::ret(asm::buffer(&[1, 2]))],
            ),
            asm::ret(asm::zero()),
        ])];
        let ns = machine.load(&wmi);
        assert!(!run(&ns, 7, Some(&[0])).is_missing());
        for absent in [8, 18, 19] {
            assert!(run(&ns, absent, Some(&[0])).is_missing(), "{absent}");
        }
        // A method that returns nothing at all.
        let ns = machine.load(&[wmab(&[asm::store(asm::one(), asm::local(1))])]);
        let residual = run(&ns, 1, Some(&[0]));
        assert!(residual.routines[0].terms.is_empty());
        assert!(residual.is_missing());
        // Code that only sleeps, stops the machine or spins returns a constant, but is not
        // nothing.
        for (arm, passes) in [
            (asm::op(op::SLEEP, &[asm::word(1000)]), false),
            (asm::op(op::STALL, &[asm::byte(10)]), true),
            (
                asm::op(op::FATAL, &[vec![1], vec![2, 0, 0, 0], asm::zero()]),
                false,
            ),
            (asm::while_(asm::one(), &[]), false),
        ] {
            let ns = machine.load(&[wmab(&[arm, asm::ret(asm::zero())])]);
            let residual = run(&ns, 1, Some(&[0]));
            assert!(!residual.is_missing(), "{:?}", residual.routines[0].terms);
            assert_eq!(crate::aml::props::check(&ns, &residual).passes(), passes);
        }
        // A statement with no effect that reads a local not assigned stops the interpreter: it
        // stays, and the check sees the read.
        let ns = machine.load(&[wmab(&[
            asm::op(op::ADD, &[asm::local(3), asm::one(), asm::null()]),
            asm::ret(asm::zero()),
        ])]);
        let residual = run(&ns, 1, Some(&[0]));
        assert!(!residual.is_missing(), "{:?}", residual.routines[0].terms);
        let check = crate::aml::props::check(&ns, &residual);
        assert!(
            check
                .failures
                .contains(&crate::aml::props::Failure::Uninitialised),
            "{check:?}"
        );
    }

    #[test]
    fn a_callee_is_specialised_on_the_constants_of_its_call() {
        let machine = Machine::default();
        let helper = asm::method(
            "HLPR",
            1,
            false,
            0,
            &[
                asm::if_(
                    asm::equal(asm::arg(0), asm::one()),
                    &[asm::ret(asm::path(&machine.ec("FAN1")))],
                ),
                asm::ret(asm::path(&machine.ec("FAN2"))),
            ],
        );
        let ns = machine.load(&[
            wmab(&[
                asm::store(asm::call("HLPR", &[asm::one()]), asm::local(0)),
                asm::store(asm::call("HLPR", &[asm::one()]), asm::local(1)),
                asm::store(asm::call("HLPR", &[asm::byte(2)]), asm::local(2)),
                asm::ret(asm::op(
                    op::ADD,
                    &[asm::local(0), asm::local(2), asm::null()],
                )),
            ]),
            helper,
        ]);
        let residual = run(&ns, 7, Some(&[0]));
        assert!(residual.is_complete(), "{:?}", residual.gap);
        // HLPR (1) once, then HLPR (2): each folded to one Return.
        assert_eq!(residual.routines.len(), 3);
        assert_eq!(residual.routines[1].args, [Value::Int(1)]);
        assert_eq!(residual.routines[2].args, [Value::Int(2)]);
        for routine in &residual.routines[1..] {
            assert!(
                matches!(routine.terms.as_slice(), [Term::Op(op::RETURN, _)]),
                "{:?}",
                routine.terms
            );
        }
        let hashes = hashes(&ns, &residual, 7, Some(&[0]));
        assert_ne!(hashes.callees[0], hashes.callees[1]);
    }

    #[test]
    fn the_closure_refuses_what_is_uncertain() {
        let machine = Machine::default();
        let call_of = |name: &str, extra: Vec<Vec<u8>>| {
            let mut wmi = vec![wmab(&[asm::ret(asm::call(name, &[]))])];
            wmi.extend(extra);
            let ns = machine.load(&wmi);
            run(&ns, 1, Some(&[0])).gap
        };
        let helper = |name: &str| asm::method(name, 0, false, 0, &[asm::ret(asm::one())]);
        assert_eq!(call_of("HLPR", vec![helper("HLPR")]), None);
        // Only an External.
        assert_eq!(
            call_of("XTRN", vec![asm::external("XTRN", 8, 0)]),
            Some(Gap::Closure)
        );
        // A predefined method.
        assert_eq!(call_of("_STA", vec![helper("_STA")]), Some(Gap::Closure));
        // Defined twice.
        let ns = load(&[
            machine.dsdt(&[wmab(&[asm::ret(asm::call("TWCE", &[]))]), helper("TWCE")]),
            asm::table(
                "SSDT",
                2,
                "TWICE",
                &[asm::scope("\\_SB.WMI1", &[helper("TWCE")])],
            ),
        ]);
        assert_eq!(run(&ns, 1, Some(&[0])).gap, Some(Gap::Closure));
        // Defined only inside a table-level If.
        let ns = load(&[
            machine.dsdt(&[wmab(&[asm::ret(asm::call("COND", &[]))])]),
            asm::table(
                "SSDT",
                2,
                "COND",
                &[asm::if_(
                    asm::op(op::COND_REF_OF, &[asm::path("\\_OSI"), asm::null()]),
                    &[asm::scope("\\_SB.WMI1", &[helper("COND")])],
                )],
            ),
        ]);
        assert_eq!(run(&ns, 1, Some(&[0])).gap, Some(Gap::Closure));
        // A name found nowhere.
        let ns = machine.load(&[wmab(&[asm::ret(asm::path("\\NOPE"))])]);
        assert_eq!(run(&ns, 1, Some(&[0])).gap, Some(Gap::Unresolved));
        // A call that is not on the path does not count.
        let ns = machine.load(&[
            wmab(&[
                asm::if_(
                    asm::equal(asm::arg(1), asm::byte(9)),
                    &[asm::ret(asm::call("XTRN", &[]))],
                ),
                asm::ret(asm::one()),
            ]),
            asm::external("XTRN", 8, 0),
        ]);
        assert_eq!(run(&ns, 1, Some(&[0])).gap, None);
    }

    #[test]
    fn the_bounds_are_honoured() {
        let machine = Machine::default();
        // A chain of 16 calls in a row is within the bound, 17 are not.
        let chain = |length: usize| {
            let mut wmi = vec![wmab(&[asm::ret(asm::call("C000", &[]))])];
            for i in 0..length {
                let next = if i + 1 == length {
                    asm::ret(asm::one())
                } else {
                    asm::ret(asm::call(&format!("C{:03}", i + 1), &[]))
                };
                wmi.push(asm::method(&format!("C{i:03}"), 0, false, 0, &[next]));
            }
            run(&machine.load(&wmi), 1, Some(&[0])).gap
        };
        assert_eq!(chain(16), None);
        assert_eq!(chain(17), Some(Gap::TooComplex));

        // 64 methods in the closure are within the bound, 65 are not.
        let helpers = |count: usize| {
            let mut wmi = vec![wmab(
                &(0..count)
                    .map(|i| asm::store(asm::call(&format!("H{i:03}"), &[]), asm::local(0)))
                    .chain([asm::ret(asm::local(0))])
                    .collect::<Vec<_>>(),
            )];
            for i in 0..count {
                wmi.push(asm::method(
                    &format!("H{i:03}"),
                    0,
                    false,
                    0,
                    &[asm::ret(asm::one())],
                ));
            }
            run(&machine.load(&wmi), 1, Some(&[0])).gap
        };
        assert_eq!(helpers(64), None);
        assert_eq!(helpers(65), Some(Gap::TooComplex));
        // One helper on many constants is one method, specialised once for each, up to 256
        // specialisations in all.
        let constants = |count: u64| {
            let mut calls: Vec<Vec<u8>> = (0..count)
                .map(|i| asm::store(asm::call("HLPR", &[asm::int(i)]), asm::local(0)))
                .collect();
            calls.push(asm::ret(asm::local(0)));
            let helper = asm::method("HLPR", 1, false, 0, &[asm::ret(asm::arg(0))]);
            run(&machine.load(&[wmab(&calls), helper]), 1, Some(&[0])).gap
        };
        assert_eq!(constants(255), None);
        assert_eq!(constants(256), Some(Gap::TooComplex));

        // Conditions that stay unknown merge what is known as they go: there is no bound on
        // them, only on the terms they leave. Each If here is 7 terms (If, LEqual, the field,
        // the constant, Store, the other field, Local0): 2857 of them are 19 999 terms, 2858
        // are 20 006.
        let unknown = |count: u64| -> Vec<Vec<u8>> {
            (0..count)
                .map(|i| {
                    asm::if_(
                        asm::equal(asm::path(&machine.ec("FAN1")), asm::int(i)),
                        &[asm::store(asm::path(&machine.ec("FAN2")), asm::local(0))],
                    )
                })
                .collect()
        };
        let ns = machine.load(&[wmab(&unknown(2857))]);
        assert_eq!(run(&ns, 1, Some(&[0])).gap, None);
        let ns = machine.load(&[wmab(&unknown(2858))]);
        assert_eq!(run(&ns, 1, Some(&[0])).gap, Some(Gap::TooComplex));
    }

    /// Code nested as deep as the parser allows, in a chain of calls: the specialisation stops
    /// with too complex, and what it keeps is checked and hashed, all on a test thread's stack.
    #[test]
    fn deep_code_stops_before_the_stack_does() {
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
        // 13 Ifs deep in each of 17 methods is the deepest that is whole.
        for (depth, calls, gap) in [
            (60, 16, Some(Gap::TooComplex)),
            (14, 16, Some(Gap::TooComplex)),
            (13, 16, None),
            (60, 1, None),
        ] {
            let mut wmi = vec![wmab(&[
                nested(depth, asm::ret(asm::call("D000", &[]))),
                asm::ret(asm::zero()),
            ])];
            for i in 0..calls {
                let next = if i + 1 == calls {
                    asm::ret(asm::path(&machine.ec("FAN2")))
                } else {
                    asm::ret(asm::call(&format!("D{:03}", i + 1), &[]))
                };
                wmi.push(asm::method(
                    &format!("D{i:03}"),
                    0,
                    false,
                    0,
                    &[nested(depth, next), asm::ret(asm::zero())],
                ));
            }
            let ns = machine.load(&wmi);
            let residual = run(&ns, 1, Some(&[0]));
            assert_eq!(residual.gap, gap, "{depth} deep, {calls} calls");
            crate::aml::props::check(&ns, &residual);
            hashes(&ns, &residual, 1, Some(&[0]));
        }
    }

    /// Every single-byte change of the synthetic tables is specialised, checked and hashed
    /// for a few calls of each handler-like method, without a panic.
    #[test]
    fn every_flipped_byte_is_analysed_without_a_panic() {
        let machine = Machine::default();
        let original = g2_handler(&machine);
        let header = crate::aml::table::HEADER_LEN;
        let mut analysed = 0;
        for at in header..original.len() {
            for flip in [0xFF, 0x01, 0x40] {
                let mut bytes = original.clone();
                bytes[at] ^= flip;
                asm::fix_header(&mut bytes);
                let Ok(table) = crate::aml::Table::parse(bytes) else {
                    continue;
                };
                let Ok(ns) = Namespace::load(vec![table], crate::aml::Limits::DEFAULT) else {
                    continue;
                };
                for (id, object) in ns.objects().iter().enumerate() {
                    if !matches!(&object.kind, ObjKind::Method(info) if info.argc == 3) {
                        continue;
                    }
                    for (method, input) in [(0x11, le(&[0x0403_0001, 0])), (7, vec![2])] {
                        let args = [Value::Int(0), Value::Int(method), Value::Buf(input)];
                        let residual = specialise(&ns, id, &args);
                        crate::aml::props::check(&ns, &residual);
                        hashes(&ns, &residual, method as u8, None);
                        analysed += 1;
                    }
                }
            }
        }
        assert!(analysed > 1000, "{analysed}");
    }

    #[test]
    fn a_write_to_an_argument_makes_it_unknown() {
        let machine = Machine::default();
        let ns = machine.load(&[wmab(&[
            asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::zero(), "SUB0"),
            asm::store(asm::byte(9), asm::path("SUB0")),
            asm::if_(
                asm::equal(asm::to_integer(asm::arg(2)), asm::one()),
                &[asm::ret(asm::one())],
            ),
            asm::ret(asm::zero()),
        ])]);
        let residual = run(&ns, 1, Some(&[1]));
        assert!(residual.facts.writes_arg);
        assert!(residual.facts.dispatch_unfolded);
        assert!(
            residual.routines[0]
                .terms
                .iter()
                .any(|term| matches!(term, Term::Op(op::IF, _)))
        );
    }

    #[test]
    fn a_loop_that_is_not_a_switch_stays() {
        let machine = Machine::default();
        let ns = machine.load(&[wmab(&[
            asm::store(asm::zero(), asm::local(0)),
            asm::store(asm::zero(), asm::local(1)),
            asm::while_(
                asm::op(op::LLESS, &[asm::local(0), asm::byte(4)]),
                &[
                    asm::store(
                        asm::op(
                            op::ADD,
                            &[asm::local(1), asm::path(&machine.ec("FAN1")), asm::null()],
                        ),
                        asm::local(1),
                    ),
                    asm::op(op::INCREMENT, &[asm::local(0)]),
                ],
            ),
            asm::ret(asm::local(1)),
        ])]);
        let residual = run(&ns, 1, Some(&[0]));
        assert!(residual.facts.loops);
        let terms = &residual.routines[0].terms;
        // The counter's start stays: the loop reads it.
        assert!(matches!(terms[0], Term::Op(op::STORE, _)), "{terms:?}");
        assert!(
            terms
                .iter()
                .any(|term| matches!(term, Term::Op(op::WHILE, _)))
        );
        // The value of Local0 is not known inside or after the loop.
        let reads_local0 = all_terms(&residual)
            .iter()
            .any(|term| matches!(term, Term::Local(0)));
        assert!(reads_local0);
    }

    #[test]
    fn values_follow_the_acpi_rules() {
        let machine = Machine {
            revision: 1,
            ..Machine::default()
        };
        // Integers of 32 bits: Ones + 1 is 0; a QWord field of the input is a buffer.
        let ns = machine.load(&[wmab(&[
            asm::create(op::CREATE_QWORD_FIELD, asm::arg(2), asm::zero(), "QWD0"),
            asm::create(op::CREATE_BIT_FIELD, asm::arg(2), asm::byte(9), "BIT9"),
            asm::create_field(asm::arg(2), asm::byte(4), asm::byte(8), "MID8"),
            asm::if_(
                asm::op(
                    op::LAND,
                    &[
                        asm::equal(
                            asm::op(op::ADD, &[asm::ones(), asm::one(), asm::null()]),
                            asm::zero(),
                        ),
                        asm::op(
                            op::LAND,
                            &[
                                asm::equal(asm::path("BIT9"), asm::one()),
                                asm::equal(asm::path("MID8"), asm::byte(0x21)),
                            ],
                        ),
                    ],
                ),
                &[asm::ret(asm::op(op::SIZE_OF, &[asm::path("QWD0")]))],
            ),
            asm::ret(asm::path(&machine.ec("FAN1"))),
        ])]);
        let input = [0x10, 0x02, 0, 0, 0, 0, 0, 0];
        let residual = run(&ns, 1, Some(&input));
        let terms = &residual.routines[0].terms;
        // The condition folded and the SizeOf of the 8-byte field is 8.
        assert_eq!(
            terms[terms.len() - 1],
            Term::Op(op::RETURN, vec![Opnd::Term(Term::Int(8))]),
            "{terms:?}"
        );
        // DerefOf (Index (Arg2, 1)), Match, Divide with its remainder.
        let ns = machine.load(&[wmab(&[
            asm::op(
                op::DIVIDE,
                &[asm::byte(17), asm::byte(5), asm::local(1), asm::local(2)],
            ),
            asm::store(
                asm::op(
                    op::MATCH,
                    &[
                        asm::package(&[asm::byte(4), asm::byte(7)]),
                        vec![1],
                        asm::op(
                            op::DEREF_OF,
                            &[asm::op(op::INDEX, &[asm::arg(2), asm::one(), asm::null()])],
                        ),
                        vec![0],
                        asm::zero(),
                        asm::zero(),
                    ],
                ),
                asm::local(0),
            ),
            asm::ret(asm::op(
                op::ADD,
                &[
                    asm::op(op::MULTIPLY, &[asm::local(0), asm::byte(100), asm::null()]),
                    asm::op(op::ADD, &[asm::local(1), asm::local(2), asm::null()]),
                    asm::null(),
                ],
            )),
        ])]);
        let residual = run(&ns, 1, Some(&[0, 7]));
        // Match finds 7 at index 1; 17 / 5 is 3, remainder 2.
        assert_eq!(
            residual.routines[0].terms,
            [Term::Op(op::RETURN, vec![Opnd::Term(Term::Int(105))])]
        );
    }

    /// What `Return (value)` leaves on tables of `revision`: the constant it was computed to,
    /// or `None`.
    fn returned(revision: u8, value: Vec<u8>) -> Option<u64> {
        let machine = Machine {
            revision,
            ..Machine::default()
        };
        let ns = machine.load(&[wmab(&[asm::ret(value)])]);
        match run(&ns, 1, Some(&[0])).routines[0].terms.as_slice() {
            [Term::Op(op::RETURN, operands)] => match operands.as_slice() {
                [Opnd::Term(Term::Int(value))] => Some(*value),
                _ => None,
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn integer_opcodes_follow_the_acpi_rules_on_both_widths() {
        let two = |code: u16, a: Vec<u8>, b: Vec<u8>| asm::op(code, &[a, b, asm::null()]);
        let divide =
            |a: Vec<u8>, b: Vec<u8>| asm::op(op::DIVIDE, &[a, b, asm::null(), asm::null()]);
        for (revision, bits, ones) in [(1, 32, u64::from(u32::MAX)), (2, 64, u64::MAX)] {
            let at = |value| returned(revision, value);
            // By zero: not computed (the interpreter stops).
            assert_eq!(at(divide(asm::byte(17), asm::zero())), None);
            assert_eq!(at(two(op::MOD, asm::byte(17), asm::zero())), None);
            assert_eq!(at(divide(asm::byte(17), asm::byte(5))), Some(3));
            assert_eq!(at(two(op::MOD, asm::byte(17), asm::byte(5))), Some(2));
            // Shifts by the width or more give zero.
            assert_eq!(
                at(two(op::SHIFT_LEFT, asm::one(), asm::byte(bits))),
                Some(0)
            );
            assert_eq!(
                at(two(op::SHIFT_RIGHT, asm::ones(), asm::byte(bits))),
                Some(0)
            );
            assert_eq!(
                at(two(op::SHIFT_LEFT, asm::one(), asm::byte(bits - 1))),
                Some(1 << (bits - 1))
            );
            assert_eq!(
                at(two(op::SHIFT_RIGHT, asm::ones(), asm::byte(bits - 1))),
                Some(1)
            );
            // Bitwise and logical opcodes, cut to the width.
            assert_eq!(
                at(two(op::XOR, asm::byte(0xF0), asm::byte(0xFF))),
                Some(0x0F)
            );
            assert_eq!(
                at(two(op::NAND, asm::byte(0xF0), asm::byte(0xFF))),
                Some(ones & !0xF0)
            );
            assert_eq!(
                at(two(op::NOR, asm::byte(0xF0), asm::byte(0x0F))),
                Some(ones & !0xFF)
            );
            assert_eq!(
                at(asm::op(op::NOT, &[asm::zero(), asm::null()])),
                Some(ones)
            );
            assert_eq!(
                at(asm::op(op::LOR, &[asm::zero(), asm::byte(5)])),
                Some(ones)
            );
            assert_eq!(at(asm::op(op::LOR, &[asm::zero(), asm::zero()])), Some(0));
            assert_eq!(at(two(op::ADD, asm::ones(), asm::byte(2))), Some(1));
            // Match from a start other than the first element.
            let find = |start: u8| {
                asm::op(
                    op::MATCH,
                    &[
                        asm::package(&[asm::byte(4), asm::byte(7), asm::byte(4)]),
                        vec![1],
                        asm::byte(4),
                        vec![0],
                        asm::zero(),
                        asm::byte(start),
                    ],
                )
            };
            assert_eq!(at(find(0)), Some(0));
            assert_eq!(at(find(1)), Some(2));
            assert_eq!(at(find(3)), Some(ones));
            // ToInteger of an empty buffer is not computed; of a longer one, only the bytes
            // of an integer count.
            assert_eq!(at(asm::to_integer(asm::buffer(&[]))), None);
            assert_eq!(
                at(asm::to_integer(asm::buffer(&[1, 0, 0, 0, 2, 0, 0, 0, 3]))),
                Some(if bits == 32 { 1 } else { 0x2_0000_0001 })
            );
        }
    }

    #[test]
    fn a_value_equal_on_both_arms_stays_known() {
        let machine = Machine::default();
        let both = |then: u8, otherwise: u8| {
            let ns = machine.load(&[wmab(&[
                asm::if_else(
                    asm::equal(asm::path(&machine.ec("FAN1")), asm::one()),
                    &[asm::store(asm::byte(then), asm::local(0))],
                    &[asm::store(asm::byte(otherwise), asm::local(0))],
                ),
                asm::ret(asm::local(0)),
            ])]);
            run(&ns, 1, Some(&[0])).routines[0].terms.last().cloned()
        };
        assert_eq!(
            both(5, 5),
            Some(Term::Op(op::RETURN, vec![Opnd::Term(Term::Int(5))]))
        );
        assert_eq!(
            both(5, 6),
            Some(Term::Op(op::RETURN, vec![Opnd::Term(Term::Local(0))]))
        );
    }

    /// A buffer is given to a method as the caller's object: a callee that writes a field
    /// over it changes what the caller reads after the call.
    #[test]
    fn a_callee_that_changes_a_buffer_it_is_given_unfolds_its_caller() {
        let machine = Machine::default();
        let handler = |helper: &str| {
            wmab(&[
                asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::zero(), "IDB0"),
                asm::call(helper, &[asm::arg(2)]),
                asm::if_(
                    asm::equal(asm::path("IDB0"), asm::byte(9)),
                    &[asm::store(asm::byte(0x55), asm::path(&machine.ec("FAN1")))],
                ),
                asm::ret(asm::path(&machine.ec("FAN2"))),
            ])
        };
        let writes = asm::method(
            "HLPW",
            1,
            false,
            0,
            &[
                asm::create(op::CREATE_BYTE_FIELD, asm::arg(0), asm::zero(), "HB0"),
                asm::store(asm::byte(9), asm::path("HB0")),
            ],
        );
        let ns = machine.load(&[handler("HLPW"), writes]);
        let residual = run(&ns, 7, Some(&[0]));
        assert!(
            residual.routines[0]
                .terms
                .iter()
                .any(|term| matches!(term, Term::Op(op::IF, _))),
            "{:?}",
            residual.routines[0].terms
        );
        let check = crate::aml::props::check(&ns, &residual);
        assert!(
            check.failures.contains(&crate::aml::props::Failure::Writes),
            "{check:?}"
        );
        // A callee that only reads the buffer changes nothing the caller knows.
        let reads = asm::method(
            "HLPR",
            1,
            false,
            0,
            &[
                asm::create(op::CREATE_BYTE_FIELD, asm::arg(0), asm::zero(), "HB0"),
                asm::ret(asm::path("HB0")),
            ],
        );
        let ns = machine.load(&[handler("HLPR"), reads]);
        let residual = run(&ns, 7, Some(&[0]));
        assert!(
            residual.routines[0]
                .terms
                .iter()
                .all(|term| !matches!(term, Term::Op(op::IF, _))),
            "{:?}",
            residual.routines[0].terms
        );
        assert!(crate::aml::props::check(&ns, &residual).passes());
    }

    /// A `Store` into a `Name` converts the value to the type the `Name` has (ACPI 6.5 section
    /// 19.3.5): a computed value that ignored it could drop the arm that runs.
    #[test]
    fn a_store_into_a_name_takes_its_type() {
        let machine = Machine::default();
        let fan = || asm::path(&machine.ec("FAN1"));
        // 0x100 into a buffer of one byte is {0x00}: the If is not computed.
        let ns = machine.load(&[wmab(&[
            asm::name("BUFX", asm::buffer(&[0])),
            asm::store(asm::word(0x100), asm::path("BUFX")),
            asm::if_(
                asm::equal(asm::to_integer(asm::path("BUFX")), asm::zero()),
                &[asm::store(asm::byte(0x55), fan())],
            ),
            asm::ret(asm::zero()),
        ])]);
        let residual = run(&ns, 7, Some(&[0]));
        assert!(!residual.is_missing());
        let check = crate::aml::props::check(&ns, &residual);
        assert!(
            check.failures.contains(&crate::aml::props::Failure::Writes),
            "{check:?}"
        );
        // A buffer into an integer is its value, as ToInteger gives it.
        let ns = machine.load(&[wmab(&[
            asm::name("INTX", asm::zero()),
            asm::store(asm::buffer(&[0x02, 0x01]), asm::path("INTX")),
            asm::if_(
                asm::equal(asm::path("INTX"), asm::word(0x102)),
                &[asm::ret(fan())],
            ),
            asm::ret(asm::zero()),
        ])]);
        let terms = &run(&ns, 7, Some(&[0])).routines[0].terms;
        assert!(
            matches!(terms.as_slice(), [.., Term::Op(op::RETURN, operands)] if matches!(operands[0], Opnd::Term(Term::Global(_)))),
            "{terms:?}"
        );
        // After a CopyObject the type is another, and a later Store is not followed.
        let ns = machine.load(&[wmab(&[
            asm::name("INTX", asm::zero()),
            asm::op(op::COPY_OBJECT, &[asm::buffer(&[1]), asm::path("INTX")]),
            asm::store(asm::byte(5), asm::path("INTX")),
            asm::if_(
                asm::equal(asm::path("INTX"), asm::byte(5)),
                &[asm::ret(fan())],
            ),
            asm::ret(asm::zero()),
        ])]);
        let terms = &run(&ns, 7, Some(&[0])).routines[0].terms;
        assert!(
            terms.iter().any(|term| matches!(term, Term::Op(op::IF, _))),
            "{terms:?}"
        );
    }

    /// A loop that waits for the EC before the dispatch makes unknown only what it writes.
    #[test]
    fn a_loop_forgets_only_what_it_writes() {
        let machine = Machine::default();
        let ns = machine.load(&[wmab(&[
            asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::zero(), "SUB0"),
            asm::store(asm::to_integer(asm::arg(2)), asm::local(5)),
            asm::store(asm::zero(), asm::local(1)),
            asm::while_(
                asm::op(
                    op::LAND,
                    &[
                        asm::path(&machine.ec("TMP1")),
                        asm::op(op::LLESS, &[asm::local(1), asm::byte(10)]),
                    ],
                ),
                &[
                    asm::op(op::SLEEP, &[asm::one()]),
                    asm::op(op::INCREMENT, &[asm::local(1)]),
                ],
            ),
            asm::if_(
                asm::equal(asm::path("SUB0"), asm::one()),
                &[asm::ret(asm::path(&machine.ec("FAN1")))],
            ),
            asm::if_(
                asm::equal(asm::local(5), asm::byte(2)),
                &[asm::ret(asm::path(&machine.ec("FAN2")))],
            ),
            asm::ret(asm::zero()),
        ])]);
        for sub in [1, 2] {
            let residual = run(&ns, 1, Some(&[sub]));
            assert!(residual.facts.loops);
            assert!(!residual.facts.dispatch_unfolded);
            let terms = &residual.routines[0].terms;
            assert!(
                matches!(
                    terms.as_slice(),
                    [
                        Term::Op(op::STORE, _),
                        Term::Op(op::WHILE, _),
                        Term::Op(op::RETURN, _)
                    ]
                ),
                "sub {sub}: {terms:?}"
            );
            assert!(crate::aml::props::check(&ns, &residual).passes());
        }
        // What the loop writes is not known after it, a buffer field through its buffer.
        let ns = machine.load(&[wmab(&[
            asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::zero(), "SUB0"),
            asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::one(), "SUB1"),
            asm::store(asm::zero(), asm::local(1)),
            asm::while_(
                asm::op(op::LLESS, &[asm::local(1), asm::byte(2)]),
                &[
                    asm::store(asm::path(&machine.ec("TMP1")), asm::path("SUB1")),
                    asm::op(op::INCREMENT, &[asm::local(1)]),
                ],
            ),
            asm::if_(
                asm::equal(asm::path("SUB0"), asm::one()),
                &[asm::ret(asm::path(&machine.ec("FAN1")))],
            ),
            asm::ret(asm::zero()),
        ])]);
        let residual = run(&ns, 1, Some(&[1, 0]));
        assert!(residual.facts.dispatch_unfolded);
    }

    /// iasl writes `Switch` as `While (One) { … Break }`; a `Break` inside a case leaves it
    /// too. The loop runs once either way.
    #[test]
    fn a_switch_with_a_break_in_a_case_runs_once() {
        let machine = Machine::default();
        let (temp, switch) = asm::switch(
            "_T_0",
            asm::to_integer(asm::arg(1)),
            &[
                (
                    Case::Value(asm::byte(7)),
                    vec![
                        asm::store(asm::path(&machine.ec("FAN1")), asm::local(0)),
                        asm::if_(asm::equal(asm::local(0), asm::zero()), &[asm::break_()]),
                        asm::store(asm::path(&machine.ec("FAN2")), asm::local(0)),
                    ],
                ),
                (
                    Case::Value(asm::byte(8)),
                    vec![asm::store(asm::path(&machine.ec("TMP1")), asm::local(0))],
                ),
            ],
            Some(&[asm::store(asm::zero(), asm::local(0)), asm::break_()]),
        );
        let ns = machine.load(&[wmab(&[temp, switch, asm::ret(asm::local(0))])]);
        // Key 7: the Break inside the case stays, and so does the loop.
        let residual = run(&ns, 7, Some(&[0]));
        assert!(!residual.facts.loops && !residual.facts.dispatch_unfolded);
        let terms = &residual.routines[0].terms;
        assert!(
            matches!(
                terms.as_slice(),
                [Term::Op(op::WHILE, _), Term::Op(op::RETURN, ret)]
                    if ret[0] == Opnd::Term(Term::Local(0))
            ),
            "{terms:?}"
        );
        let check = crate::aml::props::check(&ns, &residual);
        assert!(check.passes(), "{check:?}");
        // Key 8: no Break is left but the last, and the loop goes.
        let residual = run(&ns, 8, Some(&[0]));
        assert!(
            all_terms(&residual)
                .iter()
                .all(|term| !matches!(term, Term::Op(op::WHILE | op::BREAK, _))),
            "{:?}",
            residual.routines[0].terms
        );
        // Key 9: the default leaves Local0 at zero by its own Break.
        assert!(run(&ns, 9, Some(&[0])).is_missing());
    }

    /// A helper specialised first on a value not from the input, then on one from it, is
    /// specialised again: what depends on the input is a fact of the report.
    #[test]
    fn a_callee_is_specialised_again_on_a_value_from_the_input() {
        let machine = Machine::default();
        let ns = machine.load(&[
            wmab(&[
                asm::store(
                    asm::call("HLPR", &[asm::path(&machine.ec("TMP1"))]),
                    asm::local(0),
                ),
                asm::ret(asm::call("HLPR", &[asm::to_integer(asm::arg(2))])),
            ]),
            asm::method(
                "HLPR",
                1,
                false,
                0,
                &[
                    asm::if_(
                        asm::equal(asm::arg(0), asm::byte(3)),
                        &[asm::ret(asm::path(&machine.ec("FAN1")))],
                    ),
                    asm::ret(asm::zero()),
                ],
            ),
        ]);
        let residual = run(&ns, 1, None);
        assert_eq!(residual.routines.len(), 3);
        assert!(residual.facts.dispatch_unfolded);
    }

    /// A helper of many terms called on many constants stops at the bound on terms as soon as
    /// it is reached, not once every call is specialised.
    #[test]
    fn the_residual_stops_growing_at_the_node_bound() {
        let machine = Machine::default();
        let body: Vec<Vec<u8>> = (0..2000)
            .map(|_| {
                asm::store(
                    asm::op(op::ADD, &[asm::arg(0), asm::local(1), asm::null()]),
                    asm::local(2),
                )
            })
            .collect();
        let mut handler: Vec<Vec<u8>> = (0..50u64)
            .map(|i| asm::call("HUGE", &[asm::int(i)]))
            .collect();
        handler.push(asm::ret(asm::zero()));
        let ns = machine.load(&[
            wmab(&handler),
            asm::method(
                "HUGE",
                1,
                false,
                0,
                &[asm::cat(&body), asm::ret(asm::zero())],
            ),
        ]);
        let residual = run(&ns, 1, Some(&[0]));
        assert_eq!(residual.gap, Some(Gap::TooComplex));
        // Each specialisation is 12 000 terms: the second one goes past 20 000.
        assert!(residual.routines.len() <= 3, "{}", residual.routines.len());
    }
}
