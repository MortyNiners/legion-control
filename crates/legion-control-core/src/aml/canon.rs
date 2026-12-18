//! The canonical form of a [`Residual`] and its hashes.
//!
//! The canonical form writes what the code does and leaves out what only says where it is on one
//! machine. It is prefix-free: every term starts with a tag byte, integers and lengths are ULEB128,
//! and every list starts with its length, so two different residuals never encode the same way.
//!
//! | Term | Encoding |
//! |---|---|
//! | no target, `Debug` as a target | `00` |
//! | integer v (whatever its encoding: Zero, One, Ones, Byte … QWord) | `01 uleb(v)` |
//! | string | `02 uleb(len) bytes` |
//! | buffer of constant size | `03 uleb(size) uleb(len) bytes` |
//! | buffer of a computed size | `13 canon(size) uleb(len) bytes` |
//! | package | `04 uleb(count) uleb(listed) elements` |
//! | Local i, Arg i | `05 i`, `06 i` |
//! | opcode | `07 le16(opcode, 0x5Bxx when extended) operands` (an `If` writes `u8 has_else` before its `Else`; lists `uleb(len) …`) |
//! | call | `08 argc H16(callee hash) args` |
//! | call back into a method being run | `09 uleb(depth) argc args` |
//! | call of a method the closure may not include | `14 argc uleb(len) name args` |
//! | field unit | `0A region le32(bit offset) le32(bit width) u8(access, lock, update)` |
//! | index field unit | `0B F(index) F(data) le32 le32 u8` |
//! | bank field unit | `0C region F(bank) canon(bank value) le32 le32 u8` |
//! | region | `0D u8(space) offset length` |
//! | memory address outside 0xFE000000..0xFF000000 | `0E` |
//! | other namespace object | `0F u8(kind) uleb(ordinal) [u8(sync level) of a mutex]` |
//! | undecodable bytes | `10` |
//! | name not resolved | `11 uleb(len) text` |
//! | an object the method declares | `12 uleb(ordinal in the method)` |
//!
//! * A region's offset is exact for every space but SystemMemory, where it is exact only inside
//!   0xFE000000..0xFF000000 (the chipset's fixed registers) and `0E` elsewhere: the firmware puts
//!   its RAM areas (GNVS …) at an address that differs between machines and BIOS builds. A `Name`
//!   as the offset counts as its value under the same rule. A region's length is always exact,
//!   as the plan's table says, so a GNVS area of another length is other code; whether to write
//!   it as a class like the address is a question for the plan.
//! * A region the method declares is written as its declaration was specialised: an address
//!   computed into a local is the value it was computed to.
//! * Namespace objects other than fields and regions are numbered in the order they first appear
//!   (alpha-renaming), so `\_SB.PCI0.LPC0.EC0` and `\_SB.PC00.LPCB.EC0` are the same; the value of
//!   a `Name` is never written.
//! * A field is written by where its bits are, never by its name.
//! * The handler and every method of its closure start with `u8 argc, u8 serialized, u8 sync`;
//!   the closure follows the handler, in the order of first call, numbered with the handler.
//!
//! Hashes (SHA-256, the first 16 bytes; [`ENGINE`] is the version of these rules):
//! * path: `"lc-fwtest\0" ‖ le32(ENGINE) ‖ u8 width ‖ guid ‖ u8 method ‖ input ‖
//!   canon(handler, closure)`, where input is `uleb(len) bytes`, or `uleb(2^64 - 1)` for a setter
//!   checked without one;
//! * callee: `"lc-fwtest\0" ‖ le32(ENGINE) ‖ u8 width ‖ canon(callee, its closure)`; a call
//!   writes it as `H16`, so a different helper gives a different path hash;
//! * shape: as the path, but with every call written `08 argc args` and no closure, so that the
//!   same handler with a different helper is visible to maintainers.
//!
//! The width is not in the plan's construction. It is 0 when the code (with its closure) computes
//! the same on 32-bit and on 64-bit integers ([`width_neutral`]), else the bytes of an integer:
//! 4 below revision 2 of the DSDT, else 8. Most getters read a narrow field and return it, and
//! are then the same code on both; but the same bytes compute other values on the other width
//! when the code wraps (`Add`, `ShiftLeft`, `Not` …), converts (`ToBuffer`, a buffer compared
//! with an integer …), reads a field wider than 32 bits (a buffer below revision 2), or uses
//! `Ones` or a true (all ones) as a value. Whatever the check does not know keeps the width.

use std::collections::HashMap;
use std::ops::Range;

use super::Namespace;
use super::namespace::{FieldKind, FieldUnit, Local, ObjId, ObjKind, Ref, Region, Resolved};
use super::parse::{Kind, Node, Operand, op};
use super::sha256::{Sha256, hex};
use super::specialise::{Callee, FieldSpec, Obj, Opnd, Residual, Term, resolve_ref};

/// The version of the analysis: a hash made by other rules is a different hash.
pub const ENGINE: u32 = 1;

const DOMAIN: &[u8] = b"lc-fwtest\0";

const SYSTEM_MEMORY: u8 = 0;

/// The SystemMemory addresses written exactly: the chipset's fixed registers.
const FIXED: Range<u64> = 0xFE00_0000..0xFF00_0000;

/// How deep field and region tokens may refer to each other (an index field's registers are
/// fields too).
const MAX_TOKEN_DEPTH: u32 = 8;

/// The input of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input<'a> {
    Bytes(&'a [u8]),
    /// A setter, checked without a concrete input.
    Symbolic,
}

/// The call a residual was specialised for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call<'a> {
    /// The 16 bytes of the GUID, as `_WDG` stores them.
    pub guid: [u8; 16],
    pub method: u8,
    pub input: Input<'a>,
}

/// The hashes of one residual, as 32 lowercase hex digits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hashes {
    pub path: String,
    pub shape: String,
    /// The callee hash of every method of the closure, in the order of
    /// [`Residual::routines`] (the handler left out).
    pub callees: Vec<String>,
}

/// How calls are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// With the callee hash, and the closure after the handler.
    Path,
    /// `08 argc args`, without the closure.
    Shape,
}

pub fn hashes(ns: &Namespace, residual: &Residual, call: &Call) -> Hashes {
    let memo = callee_hashes(ns, residual);
    let width = width_of(ns, residual, 0);
    Hashes {
        path: key_hash(ns, residual, call, Form::Path, &memo, width),
        shape: key_hash(ns, residual, call, Form::Shape, &memo, width),
        callees: memo.iter().skip(1).map(|hash| hex(hash)).collect(),
    }
}

/// The canonical bytes of the handler (and, for [`Form::Path`], its closure).
pub fn canonical(ns: &Namespace, residual: &Residual, form: Form) -> Vec<u8> {
    let memo = callee_hashes(ns, residual);
    encode(ns, residual, 0, form, &memo)
}

/// The methods `root` calls, directly or not, in the order of first call (depth first).
pub fn closure(residual: &Residual, root: usize) -> Vec<usize> {
    let mut seen = vec![false; residual.routines.len()];
    let mut order = Vec::new();
    if root < seen.len() {
        seen[root] = true;
        visit(residual, root, &mut seen, &mut order);
    }
    order
}

fn visit(residual: &Residual, routine: usize, seen: &mut [bool], order: &mut Vec<usize>) {
    let mut called = Vec::new();
    for term in &residual.routines[routine].terms {
        term.walk(&mut |term| {
            if let Term::Call(Callee::Spec(index), _) = term {
                called.push(*index);
            }
        });
    }
    for index in called {
        if index < seen.len() && !seen[index] {
            seen[index] = true;
            order.push(index);
            visit(residual, index, seen, order);
        }
    }
}

fn key_hash(
    ns: &Namespace,
    residual: &Residual,
    call: &Call,
    form: Form,
    memo: &[[u8; 16]],
    width: u8,
) -> String {
    let mut sha = Sha256::new();
    sha.update(DOMAIN)
        .update(&ENGINE.to_le_bytes())
        .update(&[width])
        .update(&call.guid)
        .update(&[call.method]);
    let mut input = Vec::new();
    match call.input {
        Input::Bytes(bytes) => {
            uleb(&mut input, bytes.len() as u64);
            input.extend_from_slice(bytes);
        }
        Input::Symbolic => uleb(&mut input, u64::MAX),
    }
    sha.update(&input);
    sha.update(&encode(ns, residual, 0, form, memo));
    hex(&sha.finish()[..16])
}

/// The callee hash of every routine, the handler's included (it is the hash of the handler as a
/// callee). The specialiser never makes a cycle of calls (a call back is [`Callee::Back`]), so
/// each callee's hash is made from those of the methods it calls.
fn callee_hashes(ns: &Namespace, residual: &Residual) -> Vec<[u8; 16]> {
    let count = residual.routines.len();
    let mut memo: Vec<Option<[u8; 16]>> = vec![None; count];
    for routine in (0..count).rev() {
        callee_hash(ns, residual, routine, &mut memo, 0);
    }
    memo.into_iter().map(Option::unwrap_or_default).collect()
}

fn callee_hash(
    ns: &Namespace,
    residual: &Residual,
    routine: usize,
    memo: &mut [Option<[u8; 16]>],
    depth: usize,
) -> [u8; 16] {
    if let Some(hash) = memo[routine] {
        return hash;
    }
    if depth > memo.len() {
        return [0; 16];
    }
    for callee in closure(residual, routine) {
        callee_hash(ns, residual, callee, memo, depth + 1);
    }
    let known: Vec<[u8; 16]> = memo.iter().map(|hash| hash.unwrap_or_default()).collect();
    let bytes = encode(ns, residual, routine, Form::Path, &known);
    let mut sha = Sha256::new();
    sha.update(DOMAIN)
        .update(&ENGINE.to_le_bytes())
        .update(&[width_of(ns, residual, routine)])
        .update(&bytes);
    let mut hash = [0; 16];
    hash.copy_from_slice(&sha.finish()[..16]);
    memo[routine] = Some(hash);
    hash
}

fn encode(
    ns: &Namespace,
    residual: &Residual,
    root: usize,
    form: Form,
    memo: &[[u8; 16]],
) -> Vec<u8> {
    let mut encoder = Encoder {
        ns,
        residual,
        form,
        memo,
        globals: HashMap::new(),
        own: HashMap::new(),
        locals: &[],
        regions: HashMap::new(),
        out: Vec::new(),
        depth: 0,
    };
    if root >= residual.routines.len() {
        return encoder.out;
    }
    encoder.routine(root);
    if form == Form::Path {
        let order = closure(residual, root);
        uleb(&mut encoder.out, order.len() as u64);
        for routine in order {
            encoder.routine(routine);
        }
    }
    encoder.out
}

/// What the hashes of `root` (and its closure) write as the width: 0 when the code computes the
/// same on either width, else the bytes of an integer of the tables.
fn width_of(ns: &Namespace, residual: &Residual, root: usize) -> u8 {
    let mut routines = vec![root];
    routines.extend(closure(residual, root));
    if width_neutral(ns, residual, &routines) {
        0
    } else {
        ns.width().bytes() as u8
    }
}

/// How a term's value is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    /// Not at all (a statement), or only as zero or not (a condition).
    Truth,
    Value,
}

/// Whether `routines` compute the same on 32-bit and on 64-bit integers. A whitelist: every term
/// must be one the check knows to be the same on both, and anything else keeps the width.
///
/// * Integers below `0xFFFFFFFF` (so `Ones` below revision 2 is not one), strings, locals and
///   arguments as values; fields and buffer fields of at most 32 bits (wider ones are integers
///   on one width and buffers on the other); other objects as values. Integer `Name`s count as
///   narrow integers ([`Neutral::narrow_integer`]).
/// * `If` and `While` on a condition ([`Neutral::condition`]), `Return`, `Break`, `Continue`,
///   `Noop`, declarations, `Release`, `Notify`, `Sleep`, `Stall`, `Signal`, `Reset`, `Fatal`,
///   `Index`, `RefOf`, `DerefOf`, `ObjectType`, `CreateBitField` … `CreateDWordField`, buffers
///   and packages.
/// * `And`, `Or`, `Xor`, `ShiftRight`, `Divide`, `Mod`, `FindSetLeftBit`, `FindSetRightBit`
///   only on integers known to be narrow ([`Neutral::narrow_integer`]): their result is narrow
///   too.
/// * A comparison only between narrow integers; a logical operator, `Acquire`, `Wait`,
///   `CondRefOf` and `Match` (whose true or "not found" is all ones) only as a condition or a
///   statement, or compared with a narrow constant.
/// * A store only into a local, a narrow field or nothing (storing into a buffer object, an
///   argument or an element converts).
fn width_neutral(ns: &Namespace, residual: &Residual, routines: &[usize]) -> bool {
    routines.iter().all(|index| {
        let Some(routine) = residual.routines.get(*index) else {
            return false;
        };
        let check = Neutral {
            ns,
            locals: &routine.locals,
        };
        routine
            .terms
            .iter()
            .all(|term| check.term(term, Use::Truth))
    })
}

struct Neutral<'a> {
    ns: &'a Namespace,
    locals: &'a [Local],
}

impl Neutral<'_> {
    fn term(&self, term: &Term, at: Use) -> bool {
        match term {
            Term::Int(value) => *value < u64::from(u32::MAX),
            Term::String(_) | Term::Local(_) | Term::Arg(_) | Term::Debug | Term::Null => true,
            Term::Global(id) => narrow_object(&self.ns.object(*id).kind),
            Term::Own(index) => self
                .locals
                .get(*index)
                .is_some_and(|local| narrow_object(&local.kind)),
            Term::Unresolved(_) | Term::Err => false,
            Term::Call(_, args) => args.iter().all(|arg| self.term(arg, Use::Value)),
            Term::Op(code, operands) => self.op(*code, operands, at),
        }
    }

    fn terms(&self, operands: &[Opnd], at: Use) -> bool {
        operands.iter().all(|operand| match operand {
            Opnd::Term(term) => self.term(term, at),
            Opnd::Terms(terms) | Opnd::Else(terms) => terms.iter().all(|t| self.term(t, at)),
            Opnd::Fields(fields) => fields.iter().all(|field| match field {
                FieldSpec::Named { bits, .. } => *bits <= 32,
                FieldSpec::Connect(term) => self.term(term, Use::Value),
                _ => true,
            }),
            Opnd::Byte(_) | Opnd::Word(_) | Opnd::DWord(_) | Opnd::Declared(_) | Opnd::Bytes(_) => {
                true
            }
        })
    }

    fn op(&self, code: u16, operands: &[Opnd], at: Use) -> bool {
        let term = |index: usize| match operands.get(index) {
            Some(Opnd::Term(term)) => Some(term),
            _ => None,
        };
        match code {
            op::IF | op::WHILE => {
                term(0).is_some_and(|condition| self.condition(condition))
                    && self.terms(&operands[1..], Use::Truth)
            }
            op::RETURN | op::BREAK | op::CONTINUE | op::BREAK_POINT | op::NOOP => {
                self.terms(operands, Use::Value)
            }
            op::STORE => {
                term(0).is_some_and(|value| self.term(value, Use::Value))
                    && term(1).is_some_and(|target| self.target(target))
            }
            op::LAND | op::LOR | op::LNOT => at == Use::Truth
                && operands.iter().all(
                    |operand| matches!(operand, Opnd::Term(condition) if self.condition(condition)),
                ),
            op::LEQUAL | op::LGREATER | op::LLESS => {
                at == Use::Truth
                    && match (term(0), term(1)) {
                        (Some(a), Some(b)) => self.compared(a, b) || self.compared(b, a),
                        _ => false,
                    }
            }
            op::ACQUIRE | op::WAIT => at == Use::Truth && self.terms(operands, Use::Value),
            op::COND_REF_OF => {
                at == Use::Truth
                    && term(0).is_some_and(|object| self.term(object, Use::Value))
                    && term(1).is_some_and(|target| self.target(target))
            }
            op::MATCH => at == Use::Truth && self.terms(operands, Use::Value),
            op::AND
            | op::OR
            | op::XOR
            | op::SHIFT_RIGHT
            | op::MOD
            | op::DIVIDE
            | op::FIND_SET_LEFT_BIT
            | op::FIND_SET_RIGHT_BIT => self.narrow_op(code, operands),
            op::RELEASE
            | op::NOTIFY
            | op::SLEEP
            | op::STALL
            | op::SIGNAL
            | op::RESET
            | op::FATAL
            | op::REF_OF
            | op::DEREF_OF
            | op::OBJECT_TYPE
            | op::BUFFER
            | op::PACKAGE
            | op::VAR_PACKAGE
            | op::NAME
            | op::OP_REGION
            | op::FIELD
            | op::INDEX_FIELD
            | op::BANK_FIELD
            | op::MUTEX
            | op::EVENT
            | op::CREATE_BIT_FIELD
            | op::CREATE_BYTE_FIELD
            | op::CREATE_WORD_FIELD
            | op::CREATE_DWORD_FIELD => self.terms(operands, Use::Value),
            op::INDEX => {
                term(0).is_some_and(|source| self.term(source, Use::Value))
                    && term(1).is_some_and(|index| self.term(index, Use::Value))
                    && term(2).is_none_or(|target| self.target(target))
            }
            _ => false,
        }
    }

    /// A condition that is zero on one width exactly when it is on the other: a narrow integer,
    /// or a true or false. (A buffer as a condition is its first 4 or 8 bytes.)
    fn condition(&self, term: &Term) -> bool {
        self.narrow_integer(term)
            || (matches!(term, Term::Op(code, _) if TRUTHS.contains(code))
                && self.term(term, Use::Truth))
    }

    /// `a` compared with `b` gives the same on both widths: two narrow integers, or a true or
    /// false (all ones or zero) and a narrow constant.
    fn compared(&self, a: &Term, b: &Term) -> bool {
        let narrow_constant = matches!(b, Term::Int(value) if *value < u64::from(u32::MAX));
        (self.narrow_integer(a) && self.narrow_integer(b))
            || (narrow_constant
                && matches!(a, Term::Op(code, _) if TRUTHS.contains(code))
                && self.term(a, Use::Truth))
    }

    /// `And` … `FindSetRightBit` on narrow integers, into a target that does not convert.
    fn narrow_op(&self, code: u16, operands: &[Opnd]) -> bool {
        let (inputs, targets) = match code {
            op::FIND_SET_LEFT_BIT | op::FIND_SET_RIGHT_BIT => (1, 1),
            op::DIVIDE => (2, 2),
            _ => (2, 1),
        };
        operands.len() == inputs + targets
            && operands.iter().enumerate().all(|(index, operand)| {
                let Opnd::Term(term) = operand else {
                    return false;
                };
                if index < inputs {
                    self.narrow_integer(term)
                } else {
                    self.target(term)
                }
            })
    }

    /// An integer below 2^32 on both widths: a narrow constant, a field or buffer field of at
    /// most 32 bits, or a narrow operator on these; or an integer `Name`. A store into a `Name`
    /// converts to its type, so one that starts as an integer stays one; its value is set by code
    /// outside the key, which the hashes leave out on either width.
    fn narrow_integer(&self, term: &Term) -> bool {
        match term {
            Term::Int(value) => *value < u64::from(u32::MAX),
            Term::Global(id) => match &self.ns.object(*id).kind {
                ObjKind::Name(data) => matches!(data.kind, Kind::Int { .. }),
                kind => narrow_unit(kind),
            },
            Term::Own(index) => self
                .locals
                .get(*index)
                .is_some_and(|local| narrow_unit(&local.kind)),
            Term::Op(code, operands) => match *code {
                op::AND
                | op::OR
                | op::XOR
                | op::SHIFT_RIGHT
                | op::MOD
                | op::FIND_SET_LEFT_BIT
                | op::FIND_SET_RIGHT_BIT => self.narrow_op(*code, operands),
                _ => false,
            },
            _ => false,
        }
    }

    /// A target a store does not convert into: nothing, `Debug`, a local, or a narrow field (a
    /// `Name` converts what it is given to its type).
    fn target(&self, term: &Term) -> bool {
        match term {
            Term::Null | Term::Debug | Term::Local(_) => true,
            Term::Global(id) => narrow_unit(&self.ns.object(*id).kind),
            Term::Own(index) => self
                .locals
                .get(*index)
                .is_some_and(|local| narrow_unit(&local.kind)),
            _ => false,
        }
    }
}

/// The operators whose true is all ones: as a value, it differs between the widths.
const TRUTHS: [u16; 10] = [
    op::LAND,
    op::LOR,
    op::LNOT,
    op::LEQUAL,
    op::LGREATER,
    op::LLESS,
    op::ACQUIRE,
    op::WAIT,
    op::COND_REF_OF,
    op::MATCH,
];

/// An object that reads the same on both widths: anything but a field or buffer field wider
/// than 32 bits.
fn narrow_object(kind: &ObjKind) -> bool {
    match kind {
        ObjKind::Field(_) | ObjKind::BufferField(_) => narrow_unit(kind),
        _ => true,
    }
}

/// A field of at most 32 bits, or a buffer field made by `CreateBitField` … `CreateDWordField`.
fn narrow_unit(kind: &ObjKind) -> bool {
    match kind {
        ObjKind::Field(unit) => unit.bit_width <= 32,
        ObjKind::BufferField(field) => matches!(
            field.op,
            op::CREATE_BIT_FIELD
                | op::CREATE_BYTE_FIELD
                | op::CREATE_WORD_FIELD
                | op::CREATE_DWORD_FIELD
        ),
        _ => false,
    }
}

/// Appends `value` as ULEB128.
pub fn uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

struct Encoder<'a> {
    ns: &'a Namespace,
    residual: &'a Residual,
    form: Form,
    memo: &'a [[u8; 16]],
    /// The ordinal of each namespace object, in the order of first appearance.
    globals: HashMap<ObjId, u64>,
    /// The ordinal of each object of the current method.
    own: HashMap<usize, u64>,
    locals: &'a [Local],
    /// The regions the current method declares, by their index in its locals: the space, and
    /// the offset and length as specialised.
    regions: HashMap<usize, (u8, &'a Term, &'a Term)>,
    out: Vec<u8>,
    depth: u32,
}

impl<'a> Encoder<'a> {
    fn byte(&mut self, byte: u8) {
        self.out.push(byte);
    }

    fn uleb(&mut self, value: u64) {
        uleb(&mut self.out, value);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.uleb(bytes.len() as u64);
        self.out.extend_from_slice(bytes);
    }

    fn routine(&mut self, index: usize) {
        let routine = &self.residual.routines[index];
        self.own.clear();
        self.locals = &routine.locals;
        self.regions.clear();
        for term in &routine.terms {
            term.walk(&mut |term| {
                if let Term::Op(op::OP_REGION, operands) = term
                    && let [
                        Opnd::Declared(local),
                        Opnd::Byte(space),
                        Opnd::Term(offset),
                        Opnd::Term(length),
                    ] = operands.as_slice()
                {
                    self.regions.insert(*local, (*space, offset, length));
                }
            });
        }
        self.out.extend([
            routine.argc,
            u8::from(routine.serialized),
            routine.sync_level,
        ]);
        self.terms(&routine.terms);
    }

    fn terms(&mut self, terms: &[Term]) {
        self.uleb(terms.len() as u64);
        for term in terms {
            self.term(term);
        }
    }

    fn term(&mut self, term: &Term) {
        match term {
            Term::Null | Term::Debug => self.byte(0x00),
            Term::Int(value) => {
                self.byte(0x01);
                self.uleb(*value);
            }
            Term::String(text) => {
                self.byte(0x02);
                self.bytes(text);
            }
            Term::Local(index) => self.out.extend([0x05, *index]),
            Term::Arg(index) => self.out.extend([0x06, *index]),
            Term::Global(id) => self.object(*id),
            Term::Own(index) => self.own_object(*index),
            Term::Unresolved(name) => self.unresolved(&name.to_string()),
            Term::Call(callee, args) => {
                let argc = args.len() as u8;
                match (self.form, callee) {
                    (Form::Path, Callee::Spec(index)) => {
                        self.out.extend([0x08, argc]);
                        let hash = self.memo.get(*index).copied().unwrap_or_default();
                        self.out.extend_from_slice(&hash);
                    }
                    (Form::Path, Callee::Back(depth)) => {
                        self.byte(0x09);
                        self.uleb(*depth as u64);
                        self.byte(argc);
                    }
                    (Form::Path, Callee::Refused(name)) => {
                        self.out.extend([0x14, argc]);
                        self.bytes(name.to_string().as_bytes());
                    }
                    (Form::Shape, _) => self.out.extend([0x08, argc]),
                }
                for arg in args {
                    self.term(arg);
                }
            }
            Term::Op(op::BUFFER, operands) => self.buffer(operands),
            Term::Op(op::PACKAGE, operands) => self.package(operands),
            Term::Op(op::OP_REGION, operands) => self.region_declaration(operands),
            Term::Op(code, operands) => {
                self.byte(0x07);
                self.out.extend(code.to_le_bytes());
                for operand in operands {
                    if *code == op::IF && !matches!(operand, Opnd::Term(_) | Opnd::Terms(_)) {
                        continue;
                    }
                    self.operand(operand);
                }
                if *code == op::IF {
                    match operands
                        .iter()
                        .find(|operand| matches!(operand, Opnd::Else(_)))
                    {
                        Some(otherwise) => {
                            self.byte(1);
                            self.operand(otherwise);
                        }
                        None => self.byte(0),
                    }
                }
            }
            Term::Err => self.byte(0x10),
        }
    }

    fn operand(&mut self, operand: &Opnd) {
        match operand {
            Opnd::Term(term) => self.term(term),
            Opnd::Byte(byte) => self.byte(*byte),
            Opnd::Word(word) => self.out.extend(word.to_le_bytes()),
            Opnd::DWord(dword) => self.out.extend(dword.to_le_bytes()),
            Opnd::Declared(index) => self.own_ordinal(*index),
            Opnd::Bytes(bytes) => self.bytes(bytes),
            Opnd::Terms(terms) | Opnd::Else(terms) => self.terms(terms),
            Opnd::Fields(fields) => {
                self.uleb(fields.len() as u64);
                for field in fields {
                    match field {
                        FieldSpec::Reserved(bits) => {
                            self.byte(0x00);
                            self.uleb(u64::from(*bits));
                        }
                        FieldSpec::Named { bits, .. } => {
                            self.byte(0x01);
                            self.uleb(u64::from(*bits));
                        }
                        FieldSpec::Access { kind, attrib } => {
                            self.out.extend([0x02, *kind, *attrib]);
                        }
                        FieldSpec::ExtendedAccess {
                            kind,
                            attrib,
                            length,
                        } => self.out.extend([0x03, *kind, *attrib, *length]),
                        FieldSpec::Connect(term) => {
                            self.byte(0x04);
                            self.term(term);
                        }
                    }
                }
            }
        }
    }

    fn buffer(&mut self, operands: &[Opnd]) {
        let (Some(Opnd::Term(size)), Some(Opnd::Bytes(bytes))) =
            (operands.first(), operands.get(1))
        else {
            return self.byte(0x10);
        };
        match size {
            Term::Int(size) => {
                self.byte(0x03);
                self.uleb(*size);
            }
            size => {
                self.byte(0x13);
                self.term(size);
            }
        }
        self.bytes(bytes);
    }

    fn package(&mut self, operands: &[Opnd]) {
        let (Some(Opnd::Byte(count)), Some(Opnd::Terms(elements))) =
            (operands.first(), operands.get(1))
        else {
            return self.byte(0x10);
        };
        self.byte(0x04);
        self.uleb(u64::from(*count));
        self.terms(elements);
    }

    /// `OperationRegion` declared in a method: its offset under the SystemMemory rule.
    fn region_declaration(&mut self, operands: &[Opnd]) {
        let [
            Opnd::Declared(index),
            Opnd::Byte(space),
            Opnd::Term(offset),
            Opnd::Term(length),
        ] = operands
        else {
            return self.byte(0x10);
        };
        self.byte(0x07);
        self.out.extend(op::OP_REGION.to_le_bytes());
        self.own_ordinal(*index);
        self.byte(*space);
        self.place(*space, offset, length);
    }

    /// The offset of a region (under the SystemMemory rule) and its length, as specialised.
    fn place(&mut self, space: u8, offset: &Term, length: &Term) {
        let constant = match offset {
            Term::Int(value) => Some(*value),
            Term::Global(id) => self.ns.object(*id).kind.constant(),
            _ => None,
        };
        match constant {
            Some(value) => self.address(space, value),
            None => self.term(offset),
        }
        self.term(length);
    }

    /// A region the current method declares, as its declaration was specialised.
    fn declared_region(&mut self, index: usize) -> bool {
        let Some((space, offset, length)) = self.regions.get(&index).copied() else {
            return false;
        };
        if self.deeper() {
            self.byte(0x0D);
            self.byte(space);
            self.place(space, offset, length);
            self.depth -= 1;
        }
        true
    }

    fn address(&mut self, space: u8, value: u64) {
        if space == SYSTEM_MEMORY && !FIXED.contains(&value) {
            self.byte(0x0E);
        } else {
            self.byte(0x01);
            self.uleb(value);
        }
    }

    fn unresolved(&mut self, text: &str) {
        self.byte(0x11);
        self.bytes(text.as_bytes());
    }

    fn ordinal(&mut self, id: ObjId) -> u64 {
        let next = self.globals.len() as u64;
        *self.globals.entry(id).or_insert(next)
    }

    fn own_ordinal(&mut self, index: usize) {
        let next = self.own.len() as u64;
        let ordinal = *self.own.entry(index).or_insert(next);
        self.byte(0x12);
        self.uleb(ordinal);
    }

    /// A namespace object.
    fn object(&mut self, id: ObjId) {
        let kind = match &self.ns.object(id).kind {
            ObjKind::Field(unit) => return self.field(unit, &[]),
            ObjKind::Region(region) => return self.region(region, &[]),
            ObjKind::Mutex { sync_level } => {
                let ordinal = self.ordinal(id);
                self.out.extend([0x0F, 1]);
                self.uleb(ordinal);
                return self.byte(*sync_level);
            }
            ObjKind::Event => 2,
            ObjKind::Name(_) => 3,
            ObjKind::Device => 4,
            ObjKind::ThermalZone => 5,
            ObjKind::Processor => 6,
            ObjKind::PowerResource => 7,
            ObjKind::BufferField(_) => 8,
            ObjKind::Method(_) => 9,
            ObjKind::Scope | ObjKind::Predefined { .. } => 10,
            ObjKind::DataTableRegion => 11,
            ObjKind::External { .. } => 12,
            ObjKind::Alias(_) => 13,
        };
        let ordinal = self.ordinal(id);
        self.out.extend([0x0F, kind]);
        self.uleb(ordinal);
    }

    /// An object the current method declares.
    fn own_object(&mut self, index: usize) {
        let locals = self.locals;
        match locals.get(index).map(|local| &local.kind) {
            Some(ObjKind::Field(unit)) => self.field(unit, locals),
            Some(ObjKind::Region(_)) if self.declared_region(index) => {}
            Some(ObjKind::Region(region)) => self.region(region, locals),
            _ => self.own_ordinal(index),
        }
    }

    fn deeper(&mut self) -> bool {
        self.depth += 1;
        if self.depth > MAX_TOKEN_DEPTH {
            self.depth -= 1;
            self.byte(0x10);
            return false;
        }
        true
    }

    fn field(&mut self, unit: &FieldUnit, locals: &[Local]) {
        if !self.deeper() {
            return;
        }
        let flags = (unit.access & 0x0F) | (u8::from(unit.lock) << 4) | ((unit.update & 0x03) << 5);
        match &unit.kind {
            FieldKind::Region(region) => {
                self.byte(0x0A);
                self.region_ref(region, locals);
            }
            FieldKind::Index { index, data } => {
                self.byte(0x0B);
                self.field_ref(index, locals);
                self.field_ref(data, locals);
            }
            FieldKind::Bank {
                region,
                bank,
                value,
            } => {
                self.byte(0x0C);
                self.region_ref(region, locals);
                self.field_ref(bank, locals);
                self.data(value);
            }
        }
        self.out.extend(unit.bit_offset.to_le_bytes());
        self.out.extend(unit.bit_width.to_le_bytes());
        self.byte(flags);
        self.depth -= 1;
    }

    fn region_ref(&mut self, name: &Ref, locals: &[Local]) {
        let found = resolve_ref(self.ns, locals, name);
        if let Some(Obj::Own(index)) = found
            && self.declared_region(index)
        {
            return;
        }
        let region = match found {
            Some(Obj::Global(id)) => match &self.ns.object(id).kind {
                ObjKind::Region(region) => Some(region.clone()),
                _ => None,
            },
            Some(Obj::Own(index)) => match locals.get(index).map(|local| &local.kind) {
                Some(ObjKind::Region(region)) => Some(region.clone()),
                _ => None,
            },
            None => None,
        };
        match region {
            Some(region) => self.region(&region, locals),
            None => self.unresolved(&name.name.to_string()),
        }
    }

    fn field_ref(&mut self, name: &Ref, locals: &[Local]) {
        let unit = match resolve_ref(self.ns, locals, name) {
            Some(Obj::Global(id)) => match &self.ns.object(id).kind {
                ObjKind::Field(unit) => Some(unit.clone()),
                _ => None,
            },
            Some(Obj::Own(index)) => match locals.get(index).map(|local| &local.kind) {
                Some(ObjKind::Field(unit)) => Some(unit.clone()),
                _ => None,
            },
            None => None,
        };
        match unit {
            Some(unit) => self.field(&unit, locals),
            None => self.unresolved(&name.name.to_string()),
        }
    }

    fn region(&mut self, region: &Region, locals: &[Local]) {
        if !self.deeper() {
            return;
        }
        self.byte(0x0D);
        self.byte(region.space);
        let constant = match &region.offset.kind {
            Kind::Int { value, .. } => Some(*value),
            Kind::Name(name) if locals.is_empty() || !matches!(name.to, Resolved::Local(_)) => self
                .ns
                .definite(name.to)
                .ok()
                .and_then(|id| self.ns.object(id).kind.constant()),
            _ => None,
        };
        match constant {
            Some(value) => self.address(region.space, value),
            None => self.data(&region.offset),
        }
        self.data(&region.length);
        self.depth -= 1;
    }

    /// A term a declaration holds (a region's offset or length, a bank's value).
    fn data(&mut self, node: &Node) {
        match &node.kind {
            Kind::Int { value, .. } => {
                self.byte(0x01);
                self.uleb(*value);
            }
            Kind::String(text) => {
                self.byte(0x02);
                self.bytes(text);
            }
            Kind::Local(index) => self.out.extend([0x05, *index]),
            Kind::Arg(index) => self.out.extend([0x06, *index]),
            Kind::Debug | Kind::Null => self.byte(0x00),
            Kind::Name(name) => self.data_name(name.to, &name.name.to_string()),
            Kind::Call(name, args) => {
                self.out.extend([0x08, args.len() as u8]);
                self.data_name(name.to, &name.name.to_string());
                for arg in args {
                    self.data(arg);
                }
            }
            Kind::Op(code, operands) => {
                self.byte(0x07);
                self.out.extend(code.to_le_bytes());
                for operand in operands {
                    match operand {
                        Operand::Node(node) => self.data(node),
                        Operand::Byte(byte) => self.byte(*byte),
                        Operand::Word(word) => self.out.extend(word.to_le_bytes()),
                        Operand::DWord(dword) => self.out.extend(dword.to_le_bytes()),
                        Operand::Bytes(bytes) => self.bytes(bytes),
                        Operand::Terms(nodes) | Operand::Else(nodes) => {
                            self.uleb(nodes.len() as u64);
                            for node in nodes {
                                self.data(node);
                            }
                        }
                        Operand::Name(_) | Operand::Fields(_) => self.byte(0x10),
                    }
                }
            }
            Kind::Err(_) => self.byte(0x10),
        }
    }

    fn data_name(&mut self, to: Resolved, text: &str) {
        match to {
            Resolved::Local(index) => self.own_object(index),
            to => match self.ns.definite(to) {
                Ok(id) => self.object(id),
                Err(_) => self.unresolved(text),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Call, Form, Input, canonical, uleb};
    use crate::aml::asm::{self, Aml, Case};
    use crate::aml::parse::op;
    use crate::aml::specialise::testing::{
        Machine, SYSTEM_IO, SYSTEM_MEMORY, fan_arm, hashes, run, wmab,
    };

    /// `If (Arg1 == 7) { fan 1 } If (Arg1 == 8) { fan 2 } Return (Zero)`.
    fn if_chain(machine: &Machine) -> Vec<Aml> {
        vec![wmab(&[
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(7)),
                &fan_arm(machine, "FAN1"),
            ),
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(8)),
                &fan_arm(machine, "FAN2"),
            ),
            asm::ret(asm::zero()),
        ])]
    }

    fn assert_same(a: (&Machine, &[Aml]), b: (&Machine, &[Aml]), method: u8, what: &str) {
        let input = [0u8];
        assert_eq!(
            a.0.path_hash(a.1, method, Some(&input)),
            b.0.path_hash(b.1, method, Some(&input)),
            "{what}"
        );
    }

    fn assert_differ(a: (&Machine, &[Aml]), b: (&Machine, &[Aml]), method: u8, what: &str) {
        let input = [0u8];
        assert_ne!(
            a.0.path_hash(a.1, method, Some(&input)),
            b.0.path_hash(b.1, method, Some(&input)),
            "{what}"
        );
    }

    #[test]
    fn integers_compare_by_value_whatever_their_encoding() {
        let machine = Machine::default();
        let wide = vec![wmab(&[
            asm::if_(
                asm::equal(asm::arg(1), asm::dword(7)),
                &[
                    asm::store(asm::zero(), asm::local(0)),
                    asm::if_(
                        asm::equal(asm::acquire(&machine.ec("ECMX"), 0xA000), asm::dword(0)),
                        &[
                            asm::store(
                                asm::op(
                                    op::MULTIPLY,
                                    &[asm::path(&machine.ec("FAN1")), asm::qword(100), asm::null()],
                                ),
                                asm::local(0),
                            ),
                            asm::release(&machine.ec("ECMX")),
                        ],
                    ),
                    asm::ret(asm::local(0)),
                ],
            ),
            asm::ret(asm::word(0)),
        ])];
        assert_same(
            (&machine, &if_chain(&machine)),
            (&machine, &wide),
            7,
            "Byte against DWord and QWord",
        );
    }

    #[test]
    fn paths_names_and_machine_values_do_not_count() {
        let machine = Machine::default();
        let renamed = Machine {
            pci: "PC00",
            lpc: "LPCB",
            padding: 3,
            ..Machine::default()
        };
        assert_same(
            (&machine, &if_chain(&machine)),
            (&renamed, &if_chain(&renamed)),
            7,
            "PCI0.LPC0.EC0 against PC00.LPCB.EC0",
        );
        let other_oem = Machine {
            oem_table_id: "OTHER",
            oem_revision: 0x2026,
            ..Machine::default()
        };
        assert_same(
            (&machine, &if_chain(&machine)),
            (&other_oem, &if_chain(&other_oem)),
            7,
            "another OEM table id and revision",
        );

        // A memory region at another address; a Name of another value.
        let reads = || {
            vec![wmab(&[
                asm::if_(
                    asm::equal(asm::arg(1), asm::byte(45)),
                    &[asm::ret(asm::path("\\GMOD"))],
                ),
                asm::if_(
                    asm::equal(asm::arg(1), asm::byte(46)),
                    &[asm::ret(asm::path("\\GVER"))],
                ),
                asm::ret(asm::zero()),
            ])]
        };
        let moved = Machine {
            gnvs: 0x7FF0_0000,
            version: 0x1234,
            ..Machine::default()
        };
        assert_same(
            (&machine, &reads()),
            (&moved, &reads()),
            45,
            "GNVS at another address",
        );
        assert_same(
            (&machine, &reads()),
            (&moved, &reads()),
            46,
            "a Name of another value",
        );
        // In the chipset's window, the address counts.
        let fixed = |gnvs| Machine {
            gnvs,
            ..Machine::default()
        };
        assert_differ(
            (&fixed(0xFE00_1000), &reads()),
            (&fixed(0xFE00_2000), &reads()),
            45,
            "two fixed registers",
        );
        assert_differ(
            (&fixed(0xFE00_1000), &reads()),
            (&fixed(0x7FF0_0000), &reads()),
            45,
            "a fixed register and RAM",
        );
        // No name reaches the canonical form.
        let ns = machine.load(&if_chain(&machine));
        let bytes = canonical(&ns, &run(&ns, 7, Some(&[0])), Form::Path);
        for name in [&b"FAN1"[..], b"ECMX", b"EC0_", b"PCI0", b"WMAB"] {
            assert!(!bytes.windows(4).any(|w| w == name), "{name:?}");
        }
    }

    #[test]
    fn the_arms_for_other_keys_do_not_count() {
        let machine = Machine::default();
        let changed = vec![wmab(&[
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(9)),
                &[asm::notify("\\_SB.WMI1", asm::byte(0x80))],
            ),
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(7)),
                &fan_arm(&machine, "FAN1"),
            ),
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(8)),
                &[asm::ret(asm::path(&machine.ec("TMP2")))],
            ),
            asm::ret(asm::zero()),
        ])];
        let alone = vec![wmab(&fan_arm(&machine, "FAN1"))];
        for other in [&changed, &alone] {
            assert_same(
                (&machine, &if_chain(&machine)),
                (&machine, other),
                7,
                "arms of other keys",
            );
        }
        assert_differ(
            (&machine, &if_chain(&machine)),
            (&machine, &changed),
            8,
            "the arm of the key itself",
        );
    }

    #[test]
    fn an_if_chain_an_else_if_chain_and_a_switch_are_the_same() {
        let machine = Machine::default();
        let else_if = vec![wmab(&[
            asm::if_else(
                asm::equal(asm::arg(1), asm::byte(7)),
                &fan_arm(&machine, "FAN1"),
                &[asm::if_(
                    asm::equal(asm::arg(1), asm::byte(8)),
                    &fan_arm(&machine, "FAN2"),
                )],
            ),
            asm::ret(asm::zero()),
        ])];
        let (temp, switch) = asm::switch(
            "_T_0",
            asm::to_integer(asm::arg(1)),
            &[
                (Case::Value(asm::byte(7)), fan_arm(&machine, "FAN1")),
                (Case::Any(vec![asm::byte(8)]), fan_arm(&machine, "FAN2")),
            ],
            None,
        );
        let switched = vec![wmab(&[temp, switch, asm::ret(asm::zero())])];
        for method in [7, 8, 9] {
            for other in [&else_if, &switched] {
                assert_same(
                    (&machine, &if_chain(&machine)),
                    (&machine, other),
                    method,
                    &format!("key {method}"),
                );
            }
        }
        let ns = machine.load(&switched);
        assert!(run(&ns, 9, Some(&[0])).is_missing());
    }

    #[test]
    fn what_the_code_does_counts() {
        let machine = Machine::default();
        let chain = if_chain(&machine);
        let moved = Machine {
            fan_offset: 0x1D,
            ..Machine::default()
        };
        assert_differ(
            (&machine, &chain),
            (&moved, &if_chain(&moved)),
            7,
            "EC field at 0x1D against 0x20",
        );
        let memory = Machine {
            ec_space: SYSTEM_MEMORY,
            ..Machine::default()
        };
        assert_differ(
            (&machine, &chain),
            (&memory, &if_chain(&memory)),
            7,
            "another region space",
        );
        let notifies = vec![wmab(&[
            asm::notify("\\_SB.WMI1", asm::byte(0xD0)),
            asm::if_(
                asm::equal(asm::arg(1), asm::byte(7)),
                &fan_arm(&machine, "FAN1"),
            ),
            asm::ret(asm::zero()),
        ])];
        assert_differ(
            (&machine, &chain),
            (&machine, &notifies),
            7,
            "a Notify first",
        );

        // A setter, without an input: the SMI port is in the hash.
        let smi = |machine: &Machine| {
            vec![wmab(&[
                asm::if_(
                    asm::equal(asm::arg(1), asm::byte(42)),
                    &[
                        asm::store(asm::byte(0xC1), asm::path(&machine.lpc("SMIC"))),
                        asm::ret(asm::zero()),
                    ],
                ),
                asm::ret(asm::one()),
            ])]
        };
        let port = |smi_port| Machine {
            smi_port,
            ..Machine::default()
        };
        assert_ne!(
            port(0xB0).path_hash(&smi(&port(0xB0)), 42, None),
            port(0xB2).path_hash(&smi(&port(0xB2)), 42, None),
        );
        assert_eq!(
            port(0xB2).path_hash(&smi(&port(0xB2)), 42, None),
            Machine {
                pci: "PC00",
                ..port(0xB2)
            }
            .path_hash(
                &smi(&Machine {
                    pci: "PC00",
                    ..port(0xB2)
                }),
                42,
                None
            ),
        );
    }

    /// The handler calls a helper; only the helper differs.
    #[test]
    fn a_different_callee_changes_the_path_hash_but_not_the_shape() {
        let machine = Machine::default();
        let with_helper = |code: u16| {
            vec![
                wmab(&[
                    asm::if_(
                        asm::equal(asm::arg(1), asm::byte(7)),
                        &[asm::ret(asm::call("HLPR", &[asm::one()]))],
                    ),
                    asm::ret(asm::zero()),
                ]),
                asm::method(
                    "HLPR",
                    1,
                    false,
                    0,
                    &[asm::ret(asm::op(
                        code,
                        &[asm::path(&machine.ec("FAN1")), asm::arg(0), asm::null()],
                    ))],
                ),
            ]
        };
        let input = [0u8];
        let of = |code| {
            let ns = machine.load(&with_helper(code));
            hashes(&ns, &run(&ns, 7, Some(&input)), 7, Some(&input))
        };
        let (add, shift) = (of(op::ADD), of(op::SHIFT_LEFT));
        assert_eq!(add.shape, shift.shape);
        assert_ne!(add.path, shift.path);
        assert_ne!(add.callees, shift.callees);
        assert_eq!(of(op::ADD), add, "the same code hashes the same");
        // The call carries the callee hash.
        let ns = machine.load(&with_helper(op::ADD));
        let bytes = canonical(&ns, &run(&ns, 7, Some(&input)), Form::Path);
        let callee: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&add.callees[0][2 * i..2 * i + 2], 16).unwrap())
            .collect();
        assert!(bytes.windows(16).any(|w| w == callee));
        // The shape still sees the handler.
        let ns = machine.load(&[
            wmab(&[asm::ret(asm::call("HLPR", &[asm::byte(2)]))]),
            with_helper(op::ADD)[1].clone(),
        ]);
        assert_ne!(
            hashes(&ns, &run(&ns, 7, Some(&input)), 7, Some(&input)).shape,
            add.shape
        );
    }

    #[test]
    fn the_call_itself_is_in_the_path_hash() {
        let machine = Machine::default();
        let wmi = [wmab(&[asm::ret(asm::path(&machine.ec("FAN1")))])];
        let ns = machine.load(&wmi);
        let residual = run(&ns, 7, Some(&[0]));
        let hash = |method, input: Option<&[u8]>| hashes(&ns, &residual, method, input).path;
        let base = hash(7, Some(&[0]));
        assert_eq!(base.len(), 32);
        assert!(
            base.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(base, hash(8, Some(&[0])));
        assert_ne!(base, hash(7, Some(&[1])));
        assert_ne!(base, hash(7, Some(&[0, 0])));
        assert_ne!(hash(7, Some(&[])), hash(7, None));
        let other_guid = Call {
            guid: [0; 16],
            method: 7,
            input: Input::Bytes(&[0]),
        };
        assert_ne!(base, super::hashes(&ns, &residual, &other_guid).path);
    }

    /// Lists carry their length, so code moved out of an arm is different code.
    #[test]
    fn the_encoding_is_prefix_free() {
        let machine = Machine::default();
        let fan = || asm::path(&machine.ec("FAN1"));
        let inside = vec![wmab(&[
            asm::if_(
                asm::equal(fan(), asm::one()),
                &[
                    asm::store(asm::one(), asm::local(0)),
                    asm::store(fan(), asm::local(1)),
                ],
            ),
            asm::ret(asm::local(1)),
        ])];
        let after = vec![wmab(&[
            asm::if_(
                asm::equal(fan(), asm::one()),
                &[asm::store(asm::one(), asm::local(0))],
            ),
            asm::store(fan(), asm::local(1)),
            asm::ret(asm::local(1)),
        ])];
        assert_differ(
            (&machine, &inside),
            (&machine, &after),
            7,
            "a store out of the If",
        );
        // Buffer sizes whose ULEB starts with 0xFF are not a computed size.
        let buffers = |size: Aml| vec![wmab(&[asm::ret(asm::buffer_sized(size, &[1]))])];
        assert_differ(
            (&machine, &buffers(asm::word(0x17F))),
            (&machine, &buffers(asm::path(&machine.ec("FAN1")))),
            7,
            "a constant and a computed buffer size",
        );
        let mut out = Vec::new();
        for value in [0, 0x7F, 0x80, 0x3FFF, 0x4000, u64::MAX] {
            out.clear();
            uleb(&mut out, value);
            let decoded = out
                .iter()
                .enumerate()
                .fold(0u64, |v, (i, b)| v | (u64::from(b & 0x7F) << (7 * i)));
            assert_eq!(decoded, value);
            assert!(out[..out.len() - 1].iter().all(|b| b & 0x80 != 0));
            assert_eq!(out[out.len() - 1] & 0x80, 0);
        }
    }

    /// A region the method declares at an address computed into a local: the address is the
    /// value the local holds, so another register is other code.
    #[test]
    fn the_address_of_a_region_a_method_declares_counts() {
        let machine = Machine::default();
        let read = |space: u8, address: u64| {
            vec![wmab(&[
                asm::store(asm::int(address), asm::local(0)),
                asm::region("LREG", space, asm::local(0), asm::byte(4)),
                asm::field("LREG", 0x03, &[asm::Fld::Named("LVAL", 32)]),
                asm::ret(asm::path("LVAL")),
            ])]
        };
        for (space, a, b) in [
            (SYSTEM_MEMORY, 0xFED8_0300, 0xFED8_0400),
            (SYSTEM_IO, 0xB2, 0xB0),
        ] {
            assert_differ(
                (&machine, &read(space, a)),
                (&machine, &read(space, b)),
                7,
                &format!("space {space}: {a:#x} against {b:#x}"),
            );
        }
        // Outside the chipset's window a memory address is a class, as for the namespace's.
        assert_same(
            (&machine, &read(SYSTEM_MEMORY, 0x9A00_1018)),
            (&machine, &read(SYSTEM_MEMORY, 0x7FF0_0000)),
            7,
            "RAM at another address",
        );
        // An address the local holds on one path or the other is in the hash through the
        // stores that remain.
        let either = |a: u64| {
            vec![wmab(&[
                asm::if_else(
                    asm::path(&machine.ec("TMP1")),
                    &[asm::store(asm::int(a), asm::local(0))],
                    &[asm::store(asm::int(0x80), asm::local(0))],
                ),
                asm::region("LREG", SYSTEM_IO, asm::local(0), asm::one()),
                asm::field("LREG", 0x01, &[asm::Fld::Named("LVAL", 8)]),
                asm::ret(asm::path("LVAL")),
            ])]
        };
        assert_differ(
            (&machine, &either(0xB2)),
            (&machine, &either(0xB0)),
            7,
            "a port on one path",
        );
    }

    /// The same code on tables with 32-bit and with 64-bit integers computes other values when
    /// it can wrap (here `fan * 100`).
    #[test]
    fn the_width_of_integers_counts() {
        let narrow = Machine {
            revision: 1,
            ..Machine::default()
        };
        let wide = Machine::default();
        assert_differ(
            (&narrow, &if_chain(&narrow)),
            (&wide, &if_chain(&wide)),
            7,
            "32 against 64 bits",
        );
    }

    /// A getter that reads a narrow field under the EC mutex and returns it computes the same on
    /// both widths: one hash for revision 1 and revision 2 of the DSDT.
    #[test]
    fn narrow_code_is_the_same_on_both_widths() {
        let narrow = Machine {
            revision: 1,
            ..Machine::default()
        };
        let wide = Machine::default();
        let getter = |machine: &Machine, value: Aml| {
            vec![wmab(&[
                asm::if_(
                    asm::equal(asm::arg(1), asm::byte(7)),
                    &[
                        asm::store(asm::zero(), asm::local(0)),
                        asm::if_(
                            asm::equal(asm::acquire(&machine.ec("ECMX"), 0xA000), asm::zero()),
                            &[
                                asm::store(value, asm::local(0)),
                                asm::release(&machine.ec("ECMX")),
                            ],
                        ),
                        asm::ret(asm::local(0)),
                    ],
                ),
                asm::ret(asm::zero()),
            ])]
        };
        let field = |machine: &Machine| asm::path(&machine.ec("FAN1"));
        let masked = |machine: &Machine| {
            asm::op(
                op::AND,
                &[asm::path(&machine.ec("FAN1")), asm::byte(0x7F), asm::null()],
            )
        };
        for (what, value) in [
            ("a field", &field as &dyn Fn(&Machine) -> Aml),
            ("a masked field", &masked),
        ] {
            assert_same(
                (&narrow, &getter(&narrow, value(&narrow))),
                (&wide, &getter(&wide, value(&wide))),
                7,
                what,
            );
        }
        // Code that computes other values on the other width keeps it.
        let wrapping = |machine: &Machine| {
            asm::op(
                op::ADD,
                &[asm::path(&machine.ec("FAN1")), asm::one(), asm::null()],
            )
        };
        let inverted =
            |machine: &Machine| asm::op(op::NOT, &[asm::path(&machine.ec("FAN1")), asm::null()]);
        let ones = |_: &Machine| asm::ones();
        let truth = |machine: &Machine| asm::equal(asm::path(&machine.ec("FAN1")), asm::one());
        let local = |machine: &Machine| asm::path(&machine.ec("FAN1"));
        for (what, value) in [
            ("an addition", &wrapping as &dyn Fn(&Machine) -> Aml),
            ("a Not", &inverted),
            ("Ones", &ones),
            ("a true as a value", &truth),
        ] {
            assert_differ(
                (&narrow, &getter(&narrow, value(&narrow))),
                (&wide, &getter(&wide, value(&wide))),
                7,
                what,
            );
        }
        // A local compared with a constant may hold a buffer.
        let compare_local = |machine: &Machine| {
            vec![wmab(&[
                asm::store(asm::path(&machine.ec("FAN1")), asm::local(1)),
                asm::if_(
                    asm::equal(asm::local(1), asm::byte(3)),
                    &[asm::ret(local(machine))],
                ),
                asm::ret(asm::zero()),
            ])]
        };
        assert_differ(
            (&narrow, &compare_local(&narrow)),
            (&wide, &compare_local(&wide)),
            7,
            "a local in a comparison",
        );
    }

    /// A field wider than 32 bits is an integer on one width and a buffer on the other.
    #[test]
    fn a_wide_field_keeps_the_width() {
        let narrow = Machine {
            revision: 1,
            ..Machine::default()
        };
        let wide = Machine::default();
        let read = |bits: u32| {
            vec![wmab(&[
                asm::region("LREG", SYSTEM_IO, asm::word(0x300), asm::byte(8)),
                asm::field("LREG", 0x01, &[asm::Fld::Named("LVAL", bits)]),
                asm::ret(asm::path("LVAL")),
            ])]
        };
        assert_same((&narrow, &read(32)), (&wide, &read(32)), 7, "32 bits");
        assert_differ((&narrow, &read(64)), (&wide, &read(64)), 7, "64 bits");
    }

    /// A region's length is written exactly, as the plan's table has it: a GNVS of another
    /// length is other code.
    #[test]
    fn the_length_of_a_region_counts() {
        let machine = Machine::default();
        let read = |length: u64| {
            vec![wmab(&[
                asm::region(
                    "LREG",
                    SYSTEM_MEMORY,
                    asm::dword(0x9A00_2000),
                    asm::int(length),
                ),
                asm::field("LREG", 0x01, &[asm::Fld::Named("LVAL", 8)]),
                asm::ret(asm::path("LVAL")),
            ])]
        };
        assert_differ(
            (&machine, &read(0x100)),
            (&machine, &read(0x200)),
            7,
            "a region of another length",
        );
    }
}
