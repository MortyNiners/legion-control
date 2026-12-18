//! The AML term parser, written from the grammar of ACPI 6.5 chapter 20.
//!
//! One table of opcodes ([`OPCODES`]) gives each opcode's arguments; the parser reads them in that
//! order. It runs in two modes:
//! * declarations (pass 1, from [`super::Namespace::load`]): every term of a table outside method
//!   bodies, to fill the namespace. A method's body is skipped by its PkgLength and only its place
//!   is kept. Declarations inside a table-level `If`, `Else` or `While` are marked conditional.
//! * a body (pass 2, from [`super::Namespace::body`]): the terms of one method. A name in the place
//!   of a term that resolves to a method (or to an `External` method) is a call with as many
//!   argument terms as that declaration gives; a name that resolves to nothing is a reference with
//!   no arguments, marked unresolved. Names declared in the body (`Name`, `CreateXField` …) are the
//!   method's own and are found first.
//!
//! Bytes that cannot be decoded end the list of terms they are in: in a body they become a
//! [`Kind::Err`] node, and in both modes they are counted in `unparsed`. Reaching one of the
//! [`super::Limits`] ends everything with [`Error::TooComplex`].

use std::mem;

use super::cursor::{self, Cursor};
use super::namespace::{
    BufferField, FieldKind, FieldUnit, Local, Locals, Method, NameString, Namespace, ObjId,
    ObjKind, Object, Path, Ref, Region, Resolved, Seg, Span,
};
use super::table::{HEADER_LEN, IntWidth};
use super::{Budget, Error, Limit};

/// The opcodes, by their ASL names. Extended opcodes (after the prefix 0x5B) are `0x5Bxx`.
pub mod op {
    pub const ZERO: u16 = 0x00;
    pub const ONE: u16 = 0x01;
    pub const ALIAS: u16 = 0x06;
    pub const NAME: u16 = 0x08;
    pub const BYTE_PREFIX: u16 = 0x0A;
    pub const WORD_PREFIX: u16 = 0x0B;
    pub const DWORD_PREFIX: u16 = 0x0C;
    pub const STRING_PREFIX: u16 = 0x0D;
    pub const QWORD_PREFIX: u16 = 0x0E;
    pub const SCOPE: u16 = 0x10;
    pub const BUFFER: u16 = 0x11;
    pub const PACKAGE: u16 = 0x12;
    pub const VAR_PACKAGE: u16 = 0x13;
    pub const METHOD: u16 = 0x14;
    pub const EXTERNAL: u16 = 0x15;
    pub const EXT_PREFIX: u16 = 0x5B;
    pub const LOCAL0: u16 = 0x60;
    pub const LOCAL7: u16 = 0x67;
    pub const ARG0: u16 = 0x68;
    pub const ARG6: u16 = 0x6E;
    pub const STORE: u16 = 0x70;
    pub const REF_OF: u16 = 0x71;
    pub const ADD: u16 = 0x72;
    pub const CONCAT: u16 = 0x73;
    pub const SUBTRACT: u16 = 0x74;
    pub const INCREMENT: u16 = 0x75;
    pub const DECREMENT: u16 = 0x76;
    pub const MULTIPLY: u16 = 0x77;
    pub const DIVIDE: u16 = 0x78;
    pub const SHIFT_LEFT: u16 = 0x79;
    pub const SHIFT_RIGHT: u16 = 0x7A;
    pub const AND: u16 = 0x7B;
    pub const NAND: u16 = 0x7C;
    pub const OR: u16 = 0x7D;
    pub const NOR: u16 = 0x7E;
    pub const XOR: u16 = 0x7F;
    pub const NOT: u16 = 0x80;
    pub const FIND_SET_LEFT_BIT: u16 = 0x81;
    pub const FIND_SET_RIGHT_BIT: u16 = 0x82;
    pub const DEREF_OF: u16 = 0x83;
    pub const CONCAT_RES: u16 = 0x84;
    pub const MOD: u16 = 0x85;
    pub const NOTIFY: u16 = 0x86;
    pub const SIZE_OF: u16 = 0x87;
    pub const INDEX: u16 = 0x88;
    pub const MATCH: u16 = 0x89;
    pub const CREATE_DWORD_FIELD: u16 = 0x8A;
    pub const CREATE_WORD_FIELD: u16 = 0x8B;
    pub const CREATE_BYTE_FIELD: u16 = 0x8C;
    pub const CREATE_BIT_FIELD: u16 = 0x8D;
    pub const OBJECT_TYPE: u16 = 0x8E;
    pub const CREATE_QWORD_FIELD: u16 = 0x8F;
    pub const LAND: u16 = 0x90;
    pub const LOR: u16 = 0x91;
    pub const LNOT: u16 = 0x92;
    pub const LEQUAL: u16 = 0x93;
    pub const LGREATER: u16 = 0x94;
    pub const LLESS: u16 = 0x95;
    pub const TO_BUFFER: u16 = 0x96;
    pub const TO_DECIMAL_STRING: u16 = 0x97;
    pub const TO_HEX_STRING: u16 = 0x98;
    pub const TO_INTEGER: u16 = 0x99;
    pub const TO_STRING: u16 = 0x9C;
    pub const COPY_OBJECT: u16 = 0x9D;
    pub const MID: u16 = 0x9E;
    pub const CONTINUE: u16 = 0x9F;
    pub const IF: u16 = 0xA0;
    pub const ELSE: u16 = 0xA1;
    pub const WHILE: u16 = 0xA2;
    pub const NOOP: u16 = 0xA3;
    pub const RETURN: u16 = 0xA4;
    pub const BREAK: u16 = 0xA5;
    pub const BREAK_POINT: u16 = 0xCC;
    pub const ONES: u16 = 0xFF;
    pub const MUTEX: u16 = 0x5B01;
    pub const EVENT: u16 = 0x5B02;
    pub const COND_REF_OF: u16 = 0x5B12;
    pub const CREATE_FIELD: u16 = 0x5B13;
    pub const LOAD_TABLE: u16 = 0x5B1F;
    pub const LOAD: u16 = 0x5B20;
    pub const STALL: u16 = 0x5B21;
    pub const SLEEP: u16 = 0x5B22;
    pub const ACQUIRE: u16 = 0x5B23;
    pub const SIGNAL: u16 = 0x5B24;
    pub const WAIT: u16 = 0x5B25;
    pub const RESET: u16 = 0x5B26;
    pub const RELEASE: u16 = 0x5B27;
    pub const FROM_BCD: u16 = 0x5B28;
    pub const TO_BCD: u16 = 0x5B29;
    pub const UNLOAD: u16 = 0x5B2A;
    pub const REVISION: u16 = 0x5B30;
    pub const DEBUG: u16 = 0x5B31;
    pub const FATAL: u16 = 0x5B32;
    pub const TIMER: u16 = 0x5B33;
    pub const OP_REGION: u16 = 0x5B80;
    pub const FIELD: u16 = 0x5B81;
    pub const DEVICE: u16 = 0x5B82;
    pub const PROCESSOR: u16 = 0x5B83;
    pub const POWER_RES: u16 = 0x5B84;
    pub const THERMAL_ZONE: u16 = 0x5B85;
    pub const INDEX_FIELD: u16 = 0x5B86;
    pub const BANK_FIELD: u16 = 0x5B87;
    pub const DATA_REGION: u16 = 0x5B88;
}

/// What an opcode reads after itself (and after its PkgLength, if it has one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arg {
    /// A TermArg: data, a local or argument, a name (a call if it is a method) or an expression.
    Term,
    /// A DataRefObject or a package element: data or a name, never a call.
    Data,
    /// A SuperName: a name (never a call), a local or argument, `Debug`, `RefOf`, `DerefOf` or
    /// `Index`.
    Super,
    /// A Target: a SuperName or the NullName (no target).
    Target,
    /// A SimpleName: a name, a local or an argument.
    Simple,
    /// The NameString an object is declared as, or that a `Scope` opens.
    Name,
    /// A NameString that refers to an object (a region, an alias's source …), never a call.
    Ref,
    Byte,
    Word,
    DWord,
    /// The rest of the package: bytes.
    Bytes,
    /// The rest of the package: package elements.
    Elements,
    /// The rest of the package: a field list.
    Fields,
    /// The rest of the package: terms.
    Terms,
}

/// One opcode of [`OPCODES`].
#[derive(Clone, Copy, Debug)]
pub struct OpInfo {
    pub code: u16,
    /// Its ASL name.
    pub name: &'static str,
    /// A PkgLength follows the opcode.
    pub pkg: bool,
    pub args: &'static [Arg],
}

const fn info(code: u16, name: &'static str, pkg: bool, args: &'static [Arg]) -> OpInfo {
    OpInfo {
        code,
        name,
        pkg,
        args,
    }
}

use Arg::{Byte, Bytes, DWord, Data, Elements, Fields, Simple, Super, Target, Term, Terms, Word};

/// Every opcode with arguments or of its own kind, sorted by code (ACPI 6.5 sections 20.2.5
/// and 20.3). Not here, because the parser reads them as data: `Zero`, `One`, `Ones`, the
/// integer and string prefixes, `Local0`-`Local7`, `Arg0`-`Arg6` and `Debug`.
pub const OPCODES: &[OpInfo] = &[
    info(op::ALIAS, "Alias", false, &[Arg::Ref, Arg::Name]),
    info(op::NAME, "Name", false, &[Arg::Name, Data]),
    info(op::SCOPE, "Scope", true, &[Arg::Name, Terms]),
    info(op::BUFFER, "Buffer", true, &[Term, Bytes]),
    info(op::PACKAGE, "Package", true, &[Byte, Elements]),
    info(op::VAR_PACKAGE, "VarPackage", true, &[Term, Elements]),
    info(op::METHOD, "Method", true, &[Arg::Name, Byte, Terms]),
    info(op::EXTERNAL, "External", false, &[Arg::Name, Byte, Byte]),
    info(op::STORE, "Store", false, &[Term, Super]),
    info(op::REF_OF, "RefOf", false, &[Super]),
    info(op::ADD, "Add", false, &[Term, Term, Target]),
    info(op::CONCAT, "Concatenate", false, &[Term, Term, Target]),
    info(op::SUBTRACT, "Subtract", false, &[Term, Term, Target]),
    info(op::INCREMENT, "Increment", false, &[Super]),
    info(op::DECREMENT, "Decrement", false, &[Super]),
    info(op::MULTIPLY, "Multiply", false, &[Term, Term, Target]),
    info(op::DIVIDE, "Divide", false, &[Term, Term, Target, Target]),
    info(op::SHIFT_LEFT, "ShiftLeft", false, &[Term, Term, Target]),
    info(op::SHIFT_RIGHT, "ShiftRight", false, &[Term, Term, Target]),
    info(op::AND, "And", false, &[Term, Term, Target]),
    info(op::NAND, "NAnd", false, &[Term, Term, Target]),
    info(op::OR, "Or", false, &[Term, Term, Target]),
    info(op::NOR, "NOr", false, &[Term, Term, Target]),
    info(op::XOR, "Xor", false, &[Term, Term, Target]),
    info(op::NOT, "Not", false, &[Term, Target]),
    info(
        op::FIND_SET_LEFT_BIT,
        "FindSetLeftBit",
        false,
        &[Term, Target],
    ),
    info(
        op::FIND_SET_RIGHT_BIT,
        "FindSetRightBit",
        false,
        &[Term, Target],
    ),
    info(op::DEREF_OF, "DerefOf", false, &[Term]),
    info(
        op::CONCAT_RES,
        "ConcatenateResTemplate",
        false,
        &[Term, Term, Target],
    ),
    info(op::MOD, "Mod", false, &[Term, Term, Target]),
    info(op::NOTIFY, "Notify", false, &[Super, Term]),
    info(op::SIZE_OF, "SizeOf", false, &[Super]),
    info(op::INDEX, "Index", false, &[Term, Term, Target]),
    info(
        op::MATCH,
        "Match",
        false,
        &[Term, Byte, Term, Byte, Term, Term],
    ),
    info(
        op::CREATE_DWORD_FIELD,
        "CreateDWordField",
        false,
        &[Term, Term, Arg::Name],
    ),
    info(
        op::CREATE_WORD_FIELD,
        "CreateWordField",
        false,
        &[Term, Term, Arg::Name],
    ),
    info(
        op::CREATE_BYTE_FIELD,
        "CreateByteField",
        false,
        &[Term, Term, Arg::Name],
    ),
    info(
        op::CREATE_BIT_FIELD,
        "CreateBitField",
        false,
        &[Term, Term, Arg::Name],
    ),
    info(op::OBJECT_TYPE, "ObjectType", false, &[Super]),
    info(
        op::CREATE_QWORD_FIELD,
        "CreateQWordField",
        false,
        &[Term, Term, Arg::Name],
    ),
    info(op::LAND, "LAnd", false, &[Term, Term]),
    info(op::LOR, "LOr", false, &[Term, Term]),
    info(op::LNOT, "LNot", false, &[Term]),
    info(op::LEQUAL, "LEqual", false, &[Term, Term]),
    info(op::LGREATER, "LGreater", false, &[Term, Term]),
    info(op::LLESS, "LLess", false, &[Term, Term]),
    info(op::TO_BUFFER, "ToBuffer", false, &[Term, Target]),
    info(
        op::TO_DECIMAL_STRING,
        "ToDecimalString",
        false,
        &[Term, Target],
    ),
    info(op::TO_HEX_STRING, "ToHexString", false, &[Term, Target]),
    info(op::TO_INTEGER, "ToInteger", false, &[Term, Target]),
    info(op::TO_STRING, "ToString", false, &[Term, Term, Target]),
    info(op::COPY_OBJECT, "CopyObject", false, &[Term, Simple]),
    info(op::MID, "Mid", false, &[Term, Term, Term, Target]),
    info(op::CONTINUE, "Continue", false, &[]),
    info(op::IF, "If", true, &[Term, Terms]),
    info(op::ELSE, "Else", true, &[Terms]),
    info(op::WHILE, "While", true, &[Term, Terms]),
    info(op::NOOP, "Noop", false, &[]),
    info(op::RETURN, "Return", false, &[Term]),
    info(op::BREAK, "Break", false, &[]),
    info(op::BREAK_POINT, "BreakPoint", false, &[]),
    info(op::MUTEX, "Mutex", false, &[Arg::Name, Byte]),
    info(op::EVENT, "Event", false, &[Arg::Name]),
    info(op::COND_REF_OF, "CondRefOf", false, &[Super, Target]),
    info(
        op::CREATE_FIELD,
        "CreateField",
        false,
        &[Term, Term, Term, Arg::Name],
    ),
    info(
        op::LOAD_TABLE,
        "LoadTable",
        false,
        &[Term, Term, Term, Term, Term, Term],
    ),
    info(op::LOAD, "Load", false, &[Arg::Ref, Target]),
    info(op::STALL, "Stall", false, &[Term]),
    info(op::SLEEP, "Sleep", false, &[Term]),
    info(op::ACQUIRE, "Acquire", false, &[Super, Word]),
    info(op::SIGNAL, "Signal", false, &[Super]),
    info(op::WAIT, "Wait", false, &[Super, Term]),
    info(op::RESET, "Reset", false, &[Super]),
    info(op::RELEASE, "Release", false, &[Super]),
    info(op::FROM_BCD, "FromBCD", false, &[Term, Target]),
    info(op::TO_BCD, "ToBCD", false, &[Term, Target]),
    info(op::UNLOAD, "Unload", false, &[Super]),
    info(op::REVISION, "Revision", false, &[]),
    info(op::FATAL, "Fatal", false, &[Byte, DWord, Term]),
    info(op::TIMER, "Timer", false, &[]),
    info(
        op::OP_REGION,
        "OperationRegion",
        false,
        &[Arg::Name, Byte, Term, Term],
    ),
    info(op::FIELD, "Field", true, &[Arg::Ref, Byte, Fields]),
    info(op::DEVICE, "Device", true, &[Arg::Name, Terms]),
    info(
        op::PROCESSOR,
        "Processor",
        true,
        &[Arg::Name, Byte, DWord, Byte, Terms],
    ),
    info(
        op::POWER_RES,
        "PowerResource",
        true,
        &[Arg::Name, Byte, Word, Terms],
    ),
    info(op::THERMAL_ZONE, "ThermalZone", true, &[Arg::Name, Terms]),
    info(
        op::INDEX_FIELD,
        "IndexField",
        true,
        &[Arg::Ref, Arg::Ref, Byte, Fields],
    ),
    info(
        op::BANK_FIELD,
        "BankField",
        true,
        &[Arg::Ref, Arg::Ref, Term, Byte, Fields],
    ),
    info(
        op::DATA_REGION,
        "DataTableRegion",
        false,
        &[Arg::Name, Term, Term, Term],
    ),
];

/// The entry of `code` in [`OPCODES`].
pub fn opcode(code: u16) -> Option<&'static OpInfo> {
    OPCODES
        .binary_search_by_key(&code, |info| info.code)
        .ok()
        .map(|index| &OPCODES[index])
}

/// How an integer was written; the value is the same whatever the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntEnc {
    Zero,
    One,
    Ones,
    Byte,
    Word,
    DWord,
    /// The eight bytes as written: in a table of 32-bit integers the value drops their high half.
    QWord(u64),
}

/// A name as written, and what it was found to be where it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameRef {
    pub name: NameString,
    pub to: Resolved,
}

/// One term.
///
/// `at` and the ids in [`NameRef::to`] depend on the machine (where the term is in its table, the
/// order of the tables and their objects). The derived `==` and `Debug` include them, so they
/// tell whether two nodes come from the same place, never whether two machines run the same
/// code: canonical forms and fingerprints compare by structure and leave both out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Where it starts in its table.
    pub at: u32,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An integer, of the table's width as the interpreter sees it (`Ones` and a `QWord` in a
    /// table of 32-bit integers are cut to 32 bits).
    Int {
        value: u64,
        enc: IntEnc,
    },
    /// A string, without its terminating zero.
    String(Vec<u8>),
    Local(u8),
    Arg(u8),
    Debug,
    /// The NullName as a target: no target.
    Null,
    /// A name that is not called.
    Name(NameRef),
    /// A method call, with its arguments.
    Call(NameRef, Vec<Node>),
    /// Any opcode of [`OPCODES`] with its operands, in the order of its [`OpInfo::args`]; an
    /// `If` with an `Else` has one more operand, [`Operand::Else`].
    Op(u16, Vec<Operand>),
    /// Bytes from here to the end of the list could not be decoded.
    Err(Error),
}

impl Node {
    /// The value of an integer constant.
    pub fn int(&self) -> Option<u64> {
        match self.kind {
            Kind::Int { value, .. } => Some(value),
            _ => None,
        }
    }

    /// [`Node::walk`] that may change the nodes, in the same order.
    pub fn walk_mut(&mut self, visit: &mut impl FnMut(&mut Node)) {
        visit(self);
        match &mut self.kind {
            Kind::Call(_, args) => args.iter_mut().for_each(|arg| arg.walk_mut(visit)),
            Kind::Op(_, operands) => {
                for operand in operands {
                    match operand {
                        Operand::Node(node) => node.walk_mut(visit),
                        Operand::Terms(nodes) | Operand::Else(nodes) => {
                            nodes.iter_mut().for_each(|node| node.walk_mut(visit))
                        }
                        Operand::Fields(fields) => {
                            for field in fields {
                                if let FieldElement::Connect(Connection::Buffer(node)) = field {
                                    node.walk_mut(visit);
                                }
                            }
                        }
                        Operand::Byte(_)
                        | Operand::Word(_)
                        | Operand::DWord(_)
                        | Operand::Name(_)
                        | Operand::Bytes(_) => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Calls `visit` on this node and every node below it, in order.
    pub fn walk(&self, visit: &mut impl FnMut(&Node)) {
        visit(self);
        match &self.kind {
            Kind::Call(_, args) => args.iter().for_each(|arg| arg.walk(visit)),
            Kind::Op(_, operands) => {
                for operand in operands {
                    match operand {
                        Operand::Node(node) => node.walk(visit),
                        Operand::Terms(nodes) | Operand::Else(nodes) => {
                            nodes.iter().for_each(|node| node.walk(visit))
                        }
                        Operand::Fields(fields) => {
                            for field in fields {
                                if let FieldElement::Connect(Connection::Buffer(node)) = field {
                                    node.walk(visit);
                                }
                            }
                        }
                        Operand::Byte(_)
                        | Operand::Word(_)
                        | Operand::DWord(_)
                        | Operand::Name(_)
                        | Operand::Bytes(_) => {}
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operand {
    Node(Node),
    Byte(u8),
    Word(u16),
    DWord(u32),
    /// A declared name, as written.
    Name(NameString),
    Bytes(Vec<u8>),
    /// Terms or package elements. A method's body is empty in the declarations pass.
    Terms(Vec<Node>),
    Fields(Vec<FieldElement>),
    /// The terms of the `Else` that follows an `If`.
    Else(Vec<Node>),
}

/// One element of a field list (ACPI 6.5 section 20.2.5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldElement {
    Named { seg: Seg, bits: u32 },
    Reserved { bits: u32 },
    Access { kind: u8, attrib: u8 },
    ExtendedAccess { kind: u8, attrib: u8, length: u8 },
    Connect(Connection),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Name(NameRef),
    Buffer(Node),
}

/// Where a term stands, which decides what a name and a zero byte are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pos {
    Term,
    Data,
    Super,
    Simple,
}

/// Where declarations go.
enum Sink<'a> {
    Declare {
        ns: &'a mut Namespace,
        /// The namespace of an earlier declarations pass, for the argument counts of methods
        /// declared further on.
        hint: Option<&'a Namespace>,
    },
    Body {
        ns: &'a Namespace,
        locals: Locals,
    },
}

struct Parser<'a> {
    table: u16,
    width: IntWidth,
    budget: &'a Budget,
    depth: u32,
    scope: Path,
    /// How many `If`, `Else` or `While` the parser is inside.
    conditional: u32,
    sink: Sink<'a>,
    unparsed: Vec<Span>,
    /// The declared objects that hold names ([`ObjKind::data`]), with the scope they were
    /// written in.
    written: Vec<(ObjId, Path)>,
}

/// What [`declare_table`] read.
pub(crate) struct Declared {
    /// The byte ranges it could not decode.
    pub unparsed: Vec<Span>,
    /// The objects that hold names, with the scope to resolve them in.
    pub written: Vec<(ObjId, Path)>,
}

/// Pass 1 over one table: its declarations go into `ns`.
pub(crate) fn declare_table(
    ns: &mut Namespace,
    hint: Option<&Namespace>,
    table: u16,
    bytes: &[u8],
    width: IntWidth,
    budget: &Budget,
) -> Result<Declared, Error> {
    let mut parser = Parser {
        table,
        width,
        budget,
        depth: 0,
        scope: Path::new(),
        conditional: 0,
        sink: Sink::Declare { ns, hint },
        unparsed: Vec::new(),
        written: Vec::new(),
    };
    let mut cursor = Cursor::new(bytes, HEADER_LEN, bytes.len(), budget);
    parser.term_list(&mut cursor)?;
    Ok(Declared {
        unparsed: parser.unparsed,
        written: parser.written,
    })
}

/// What [`body`] read.
pub(crate) struct Parsed {
    pub terms: Vec<Node>,
    pub locals: Vec<Local>,
    pub unparsed: Vec<Span>,
}

/// Pass 2 over `span` of a table, in `scope` (a method's body, in the method's path).
pub(crate) fn body(
    ns: &Namespace,
    bytes: &[u8],
    span: Span,
    scope: Path,
    budget: &Budget,
) -> Result<Parsed, Error> {
    let mut parser = Parser {
        table: span.table,
        width: ns.width(),
        budget,
        depth: 0,
        scope,
        conditional: 0,
        sink: Sink::Body {
            ns,
            locals: Locals::default(),
        },
        unparsed: Vec::new(),
        written: Vec::new(),
    };
    let mut cursor = Cursor::new(bytes, span.start as usize, span.end as usize, budget);
    let terms = parser.term_list(&mut cursor)?;
    let Sink::Body { locals, .. } = parser.sink else {
        unreachable!("a body parser keeps its sink");
    };
    Ok(Parsed {
        terms,
        locals: locals.into_list(),
        unparsed: parser.unparsed,
    })
}

impl Parser<'_> {
    fn span(&self, start: usize, end: usize) -> Span {
        Span {
            table: self.table,
            start: start as u32,
            end: end as u32,
        }
    }

    fn term_list(&mut self, cur: &mut Cursor) -> Result<Vec<Node>, Error> {
        let mut nodes = Vec::new();
        while !cur.at_end() {
            let at = cur.pos();
            match self.term(cur, Pos::Term) {
                Ok(node) => nodes.push(node),
                Err(err) if err.is_limit() => return Err(err),
                Err(err) => {
                    self.unparsed.push(self.span(at, cur.end()));
                    nodes.push(Node {
                        at: at as u32,
                        kind: Kind::Err(err),
                    });
                    cur.seek(cur.end());
                }
            }
        }
        Ok(nodes)
    }

    fn term(&mut self, cur: &mut Cursor, pos: Pos) -> Result<Node, Error> {
        self.depth += 1;
        let node = if self.depth > self.budget.limits().depth {
            Err(Error::TooComplex(Limit::Depth))
        } else {
            self.budget.spend(1).and_then(|()| self.term_here(cur, pos))
        };
        self.depth -= 1;
        node
    }

    fn term_here(&mut self, cur: &mut Cursor, pos: Pos) -> Result<Node, Error> {
        let at = cur.pos();
        let lead = cur.peek().ok_or(Error::Truncated)?;
        let names_only = matches!(pos, Pos::Super | Pos::Simple);
        let kind = match u16::from(lead) {
            op::ZERO if names_only => {
                cur.byte()?;
                Kind::Null
            }
            local @ op::LOCAL0..=op::LOCAL7 => {
                cur.byte()?;
                Kind::Local((local - op::LOCAL0) as u8)
            }
            arg @ op::ARG0..=op::ARG6 => {
                cur.byte()?;
                Kind::Arg((arg - op::ARG0) as u8)
            }
            _ if cursor::starts_name(lead) => {
                let name = cur.name_string()?;
                let (to, argc) = self.resolve(&name)?;
                match (pos, argc) {
                    (Pos::Term, Some(argc)) => {
                        let mut args = Vec::with_capacity(argc.into());
                        for _ in 0..argc {
                            args.push(self.term(cur, Pos::Term)?);
                        }
                        Kind::Call(NameRef { name, to }, args)
                    }
                    _ => Kind::Name(NameRef { name, to }),
                }
            }
            _ if pos == Pos::Simple => return Err(Error::Misplaced(lead.into())),
            _ if names_only => match self.opcode(cur)? {
                op::DEBUG => Kind::Debug,
                code @ (op::REF_OF | op::DEREF_OF | op::INDEX) => self.op(cur, code, at)?,
                code => return Err(Error::Misplaced(code)),
            },
            op::ZERO | op::ONE | op::ONES => {
                cur.byte()?;
                match u16::from(lead) {
                    op::ZERO => int(0, IntEnc::Zero),
                    op::ONE => int(1, IntEnc::One),
                    _ => int(self.width.mask(), IntEnc::Ones),
                }
            }
            op::BYTE_PREFIX => {
                cur.byte()?;
                int(cur.byte()?.into(), IntEnc::Byte)
            }
            op::WORD_PREFIX => {
                cur.byte()?;
                int(cur.word()?.into(), IntEnc::Word)
            }
            op::DWORD_PREFIX => {
                cur.byte()?;
                int(cur.dword()?.into(), IntEnc::DWord)
            }
            op::QWORD_PREFIX => {
                cur.byte()?;
                let written = cur.qword()?;
                int(written & self.width.mask(), IntEnc::QWord(written))
            }
            op::STRING_PREFIX => {
                cur.byte()?;
                Kind::String(string(cur)?)
            }
            _ => match self.opcode(cur)? {
                op::DEBUG => Kind::Debug,
                op::ELSE => return Err(Error::Misplaced(op::ELSE)),
                code => self.op(cur, code, at)?,
            },
        };
        Ok(Node {
            at: at as u32,
            kind,
        })
    }

    /// One opcode, extended ones with their prefix.
    fn opcode(&mut self, cur: &mut Cursor) -> Result<u16, Error> {
        let first = u16::from(cur.byte()?);
        if first == op::EXT_PREFIX {
            Ok(first << 8 | u16::from(cur.byte()?))
        } else {
            Ok(first)
        }
    }

    fn op(&mut self, cur: &mut Cursor, code: u16, at: usize) -> Result<Kind, Error> {
        let info = opcode(code).ok_or(Error::Opcode(code))?;
        let mut operands = if info.pkg {
            let end = cur.pkg_length()?;
            let outer = cur.narrow(end);
            let operands = self.operands(cur, info, at);
            cur.widen(outer);
            let operands = operands?;
            cur.seek(end);
            operands
        } else {
            self.operands(cur, info, at)?
        };
        if code == op::IF && cur.peek() == Some(op::ELSE as u8) {
            cur.byte()?;
            let end = cur.pkg_length()?;
            let outer = cur.narrow(end);
            self.conditional += 1;
            let terms = self.term_list(cur);
            self.conditional -= 1;
            cur.widen(outer);
            cur.seek(end);
            operands.push(Operand::Else(terms?));
        }
        self.declare_op(code, &operands, at, cur.pos())?;
        Ok(Kind::Op(code, operands))
    }

    fn operands(
        &mut self,
        cur: &mut Cursor,
        info: &OpInfo,
        at: usize,
    ) -> Result<Vec<Operand>, Error> {
        let mut operands = Vec::with_capacity(info.args.len());
        for arg in info.args {
            let operand = match arg {
                Arg::Term => Operand::Node(self.term(cur, Pos::Term)?),
                Arg::Data => Operand::Node(self.term(cur, Pos::Data)?),
                Arg::Super | Arg::Target => Operand::Node(self.term(cur, Pos::Super)?),
                Arg::Simple => Operand::Node(self.term(cur, Pos::Simple)?),
                Arg::Name => Operand::Name(cur.name_string()?),
                Arg::Ref => Operand::Node(self.reference(cur)?),
                Arg::Byte => Operand::Byte(cur.byte()?),
                Arg::Word => Operand::Word(cur.word()?),
                Arg::DWord => Operand::DWord(cur.dword()?),
                Arg::Bytes => Operand::Bytes(cur.take(cur.remaining())?.to_vec()),
                Arg::Elements => {
                    let mut elements = Vec::new();
                    while !cur.at_end() {
                        elements.push(self.term(cur, Pos::Data)?);
                    }
                    Operand::Terms(elements)
                }
                Arg::Fields => Operand::Fields(self.fields(cur)?),
                Arg::Terms => Operand::Terms(self.inner(cur, info.code, &operands, at)?),
            };
            operands.push(operand);
        }
        Ok(operands)
    }

    /// A NameString that refers to an object; never a call.
    fn reference(&mut self, cur: &mut Cursor) -> Result<Node, Error> {
        let at = cur.pos();
        let name = cur.name_string()?;
        let (to, _) = self.resolve(&name)?;
        Ok(Node {
            at: at as u32,
            kind: Kind::Name(NameRef { name, to }),
        })
    }

    /// The terms of a package that holds terms: the body of a declared container is read in its
    /// scope, and a method's body only in a body pass.
    fn inner(
        &mut self,
        cur: &mut Cursor,
        code: u16,
        operands: &[Operand],
        at: usize,
    ) -> Result<Vec<Node>, Error> {
        let declared = match operands.first() {
            Some(Operand::Name(name)) => Some(name.clone()),
            _ => None,
        };
        let kind = match code {
            op::IF | op::ELSE | op::WHILE => {
                self.conditional += 1;
                let terms = self.term_list(cur);
                self.conditional -= 1;
                return terms;
            }
            op::METHOD => {
                let Some(Operand::Byte(flags)) = operands.get(1) else {
                    return Err(Error::Misplaced(code));
                };
                ObjKind::Method(Method {
                    argc: flags & 0x07,
                    serialized: flags & 0x08 != 0,
                    sync_level: flags >> 4,
                    body: self.span(cur.pos(), cur.end()),
                })
            }
            op::SCOPE => ObjKind::Scope,
            op::DEVICE => ObjKind::Device,
            op::PROCESSOR => ObjKind::Processor,
            op::POWER_RES => ObjKind::PowerResource,
            op::THERMAL_ZONE => ObjKind::ThermalZone,
            _ => return self.term_list(cur),
        };
        let name = declared.ok_or(Error::Misplaced(code))?;
        let path = self.declare(&name, kind, at, cur.end())?;
        if code == op::METHOD && matches!(self.sink, Sink::Declare { .. }) {
            cur.seek(cur.end());
            return Ok(Vec::new());
        }
        let outer = mem::replace(&mut self.scope, path);
        let terms = self.term_list(cur);
        self.scope = outer;
        terms
    }

    fn fields(&mut self, cur: &mut Cursor) -> Result<Vec<FieldElement>, Error> {
        let mut fields = Vec::new();
        while let Some(lead) = cur.peek() {
            let field = match lead {
                0x00 => {
                    cur.byte()?;
                    FieldElement::Reserved {
                        bits: cur.pkg_value()?,
                    }
                }
                0x01 => {
                    cur.byte()?;
                    FieldElement::Access {
                        kind: cur.byte()?,
                        attrib: cur.byte()?,
                    }
                }
                0x02 => {
                    cur.byte()?;
                    if cur.peek() == Some(op::BUFFER as u8) {
                        FieldElement::Connect(Connection::Buffer(self.term(cur, Pos::Data)?))
                    } else {
                        let name = cur.name_string()?;
                        let (to, _) = self.resolve(&name)?;
                        FieldElement::Connect(Connection::Name(NameRef { name, to }))
                    }
                }
                0x03 => {
                    cur.byte()?;
                    FieldElement::ExtendedAccess {
                        kind: cur.byte()?,
                        attrib: cur.byte()?,
                        length: cur.byte()?,
                    }
                }
                _ if cursor::is_lead_name_char(lead) => FieldElement::Named {
                    seg: cur.name_seg()?,
                    bits: cur.pkg_value()?,
                },
                _ => return Err(Error::Misplaced(lead.into())),
            };
            fields.push(field);
        }
        Ok(fields)
    }

    /// What a name refers to from the current scope, and the argument count if it is a method.
    /// While declarations are read, the argument count comes from the earlier pass, which saw
    /// every table: a definition further on wins over an `External` read so far.
    fn resolve(&self, name: &NameString) -> Result<(Resolved, Option<u8>), Error> {
        let budget = Some(self.budget);
        match &self.sink {
            Sink::Declare { ns, hint } => {
                let found = ns.resolve_in(&self.scope, name, None, budget)?;
                let Some(hint) = hint else {
                    return Ok(found);
                };
                Ok(
                    match (found, hint.resolve_in(&self.scope, name, None, budget)?) {
                        (found, (Resolved::Unresolved, _)) => found,
                        ((Resolved::Unresolved, _), (_, argc)) => (Resolved::Forward, argc),
                        ((to, _), (_, argc)) => (to, argc),
                    },
                )
            }
            Sink::Body { ns, locals } => ns.resolve_in(&self.scope, name, Some(locals), budget),
        }
    }

    /// Declares `name` in the current scope.
    fn declare(
        &mut self,
        name: &NameString,
        kind: ObjKind,
        start: usize,
        end: usize,
    ) -> Result<Path, Error> {
        if name.segs.is_empty() && !matches!(kind, ObjKind::Scope) {
            return Err(Error::Name);
        }
        let path = name.absolute(&self.scope).ok_or(Error::Name)?;
        self.budget.object()?;
        let span = self.span(start, end);
        let conditional = self.conditional > 0;
        match &mut self.sink {
            Sink::Declare { ns, .. } => {
                let holds_names = !kind.data().is_empty();
                let id = ns.add(Object {
                    path: path.clone(),
                    kind,
                    span: Some(span),
                    conditional,
                });
                if holds_names {
                    self.written.push((id, self.scope.clone()));
                }
            }
            Sink::Body { locals, .. } => locals.push(Local {
                path: path.clone(),
                kind,
                span,
                conditional,
            }),
        }
        Ok(path)
    }

    fn here(&self, node: &Node) -> Result<Ref, Error> {
        match &node.kind {
            Kind::Name(name) => Ok(Ref {
                scope: self.scope.clone(),
                name: name.name.clone(),
            }),
            _ => Err(Error::Name),
        }
    }

    /// Declares what an opcode without a body declares.
    fn declare_op(
        &mut self,
        code: u16,
        operands: &[Operand],
        start: usize,
        end: usize,
    ) -> Result<(), Error> {
        let node = |index: usize| match operands.get(index) {
            Some(Operand::Node(node)) => Ok(node),
            _ => Err(Error::Misplaced(code)),
        };
        let byte = |index: usize| match operands.get(index) {
            Some(Operand::Byte(byte)) => Ok(*byte),
            _ => Err(Error::Misplaced(code)),
        };
        let name = |index: usize| match operands.get(index) {
            Some(Operand::Name(name)) => Ok(name.clone()),
            _ => Err(Error::Misplaced(code)),
        };
        let (declared, kind) = match code {
            op::NAME => (name(0)?, ObjKind::Name(node(1)?.clone())),
            op::ALIAS => (name(1)?, ObjKind::Alias(self.here(node(0)?)?)),
            // iasl writes `External (^^X …)` at the root too; an External defines nothing and
            // the interpreter skips it, so one that names nothing is skipped here as well.
            op::EXTERNAL if name(0)?.absolute(&self.scope).is_none() => return Ok(()),
            op::EXTERNAL => (
                name(0)?,
                ObjKind::External {
                    object_type: byte(1)?,
                    argc: byte(2)?,
                },
            ),
            op::MUTEX => (
                name(0)?,
                ObjKind::Mutex {
                    sync_level: byte(1)? & 0x0F,
                },
            ),
            op::EVENT => (name(0)?, ObjKind::Event),
            op::OP_REGION => (
                name(0)?,
                ObjKind::Region(Region {
                    space: byte(1)?,
                    offset: node(2)?.clone(),
                    length: node(3)?.clone(),
                }),
            ),
            op::DATA_REGION => (name(0)?, ObjKind::DataTableRegion),
            op::CREATE_BIT_FIELD
            | op::CREATE_BYTE_FIELD
            | op::CREATE_WORD_FIELD
            | op::CREATE_DWORD_FIELD
            | op::CREATE_QWORD_FIELD => (
                name(2)?,
                ObjKind::BufferField(BufferField {
                    op: code,
                    source: node(0)?.clone(),
                    index: node(1)?.clone(),
                    width: None,
                }),
            ),
            op::CREATE_FIELD => (
                name(3)?,
                ObjKind::BufferField(BufferField {
                    op: code,
                    source: node(0)?.clone(),
                    index: node(1)?.clone(),
                    width: Some(node(2)?.clone()),
                }),
            ),
            op::FIELD | op::INDEX_FIELD | op::BANK_FIELD => {
                return self.declare_fields(code, operands, start, end);
            }
            _ => return Ok(()),
        };
        self.declare(&declared, kind, start, end).map(drop)
    }

    /// Declares the units of a field list, each at its bit offset.
    fn declare_fields(
        &mut self,
        code: u16,
        operands: &[Operand],
        start: usize,
        end: usize,
    ) -> Result<(), Error> {
        let node = |index: usize| match operands.get(index) {
            Some(Operand::Node(node)) => Ok(node),
            _ => Err(Error::Misplaced(code)),
        };
        let (kind, flags_at) = match code {
            op::FIELD => (FieldKind::Region(self.here(node(0)?)?), 1),
            op::INDEX_FIELD => (
                FieldKind::Index {
                    index: self.here(node(0)?)?,
                    data: self.here(node(1)?)?,
                },
                2,
            ),
            _ => (
                FieldKind::Bank {
                    region: self.here(node(0)?)?,
                    bank: self.here(node(1)?)?,
                    value: node(2)?.clone(),
                },
                3,
            ),
        };
        let (Some(Operand::Byte(flags)), Some(Operand::Fields(elements))) =
            (operands.get(flags_at), operands.get(flags_at + 1))
        else {
            return Err(Error::Misplaced(code));
        };
        let mut access = flags & 0x0F;
        let mut attrib = 0;
        let mut offset: u32 = 0;
        for element in elements {
            match element {
                FieldElement::Named { seg, bits } => {
                    let unit = FieldUnit {
                        kind: kind.clone(),
                        bit_offset: offset,
                        bit_width: *bits,
                        access,
                        attrib,
                        lock: flags & 0x10 != 0,
                        update: (flags >> 5) & 0x03,
                    };
                    self.declare(&NameString::seg(*seg), ObjKind::Field(unit), start, end)?;
                    offset = offset.checked_add(*bits).ok_or(Error::Field)?;
                }
                FieldElement::Reserved { bits } => {
                    offset = offset.checked_add(*bits).ok_or(Error::Field)?;
                }
                FieldElement::Access { kind, attrib: a } => {
                    access = kind & 0x0F;
                    attrib = *a;
                }
                FieldElement::ExtendedAccess {
                    kind, attrib: a, ..
                } => {
                    access = kind & 0x0F;
                    attrib = *a;
                }
                FieldElement::Connect(_) => {}
            }
        }
        Ok(())
    }
}

fn int(value: u64, enc: IntEnc) -> Kind {
    Kind::Int { value, enc }
}

/// The bytes of a string up to its terminating zero, which is read too.
fn string(cur: &mut Cursor) -> Result<Vec<u8>, Error> {
    let mut text = Vec::new();
    loop {
        match cur.byte() {
            Ok(0) => return Ok(text),
            Ok(byte) => text.push(byte),
            Err(Error::Truncated) => return Err(Error::String),
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::aml::asm::{self, samples};
    use crate::aml::{Limits, Namespace, ObjId, Table};

    fn load(tables: &[Vec<u8>]) -> Namespace {
        let tables = tables
            .iter()
            .map(|bytes| Table::parse(bytes.clone()).expect("a table"))
            .collect();
        Namespace::load(tables, Limits::DEFAULT).expect("within the limits")
    }

    fn method(ns: &Namespace, path: &str) -> ObjId {
        match ns.find(path) {
            Resolved::Object(id) => id,
            other => panic!("{path}: {other:?}"),
        }
    }

    /// Every opcode, data form and argument count is written back byte for byte.
    #[test]
    fn every_opcode_is_read_and_written_back() {
        let bytes = samples::every_opcode();
        let ns = load(std::slice::from_ref(&bytes));
        assert_eq!(ns.unparsed_bytes(), 0, "{:?}", ns.unparsed());
        let tree = ns.tree(0).expect("within the limits");
        assert!(tree.is_complete(), "{:?}", tree.unparsed);
        assert_eq!(asm::encode_all(&tree.terms), bytes[HEADER_LEN..]);

        let mut codes = BTreeSet::new();
        let mut encodings = BTreeSet::new();
        let mut kinds = BTreeSet::new();
        for term in &tree.terms {
            term.walk(&mut |node| match &node.kind {
                Kind::Op(code, operands) => {
                    codes.insert(*code);
                    if operands.iter().any(|o| matches!(o, Operand::Else(_))) {
                        codes.insert(op::ELSE);
                    }
                }
                Kind::Int { enc, .. } => {
                    // The form only, without what a QWord holds.
                    let form = format!("{enc:?}");
                    encodings.insert(form.split('(').next().unwrap_or_default().to_owned());
                }
                Kind::Local(i) => {
                    kinds.insert(format!("Local{i}"));
                }
                Kind::Arg(i) => {
                    kinds.insert(format!("Arg{i}"));
                }
                Kind::Debug => {
                    kinds.insert("Debug".into());
                }
                Kind::Null => {
                    kinds.insert("Null".into());
                }
                Kind::String(_) => {
                    kinds.insert("String".into());
                }
                Kind::Call(..) => {
                    kinds.insert("Call".into());
                }
                Kind::Name(_) => {
                    kinds.insert("Name".into());
                }
                Kind::Err(err) => panic!("{err}"),
            });
        }
        let missing: Vec<&str> = OPCODES
            .iter()
            .filter(|info| !codes.contains(&info.code))
            .map(|info| info.name)
            .collect();
        assert!(missing.is_empty(), "never used: {missing:?}");
        assert_eq!(encodings.len(), 7, "{encodings:?}");
        let mut every_kind: Vec<String> = (0..8).map(|i| format!("Local{i}")).collect();
        every_kind.extend((0..7).map(|i| format!("Arg{i}")));
        every_kind.extend(["Debug", "Null", "String", "Call", "Name"].map(String::from));
        for kind in every_kind {
            assert!(kinds.contains(&kind), "never used: {kind}");
        }
    }

    #[test]
    fn the_opcode_table_is_sorted_and_complete() {
        assert!(OPCODES.windows(2).all(|w| w[0].code < w[1].code));
        for info in OPCODES {
            assert_eq!(opcode(info.code).map(|i| i.name), Some(info.name));
            // A package's own arguments end with the rest of the package.
            let rest = matches!(
                info.args.last(),
                Some(Arg::Terms | Arg::Bytes | Arg::Elements | Arg::Fields)
            );
            assert_eq!(info.pkg, rest, "{}", info.name);
        }
        assert!(opcode(0x5B00).is_none() && opcode(0x02).is_none());
    }

    /// A name that is a method takes as many terms as its declaration says, also when that is an
    /// `External` or a method of the body itself; anything else takes none.
    #[test]
    fn a_call_takes_as_many_arguments_as_its_method_has() {
        let ns = load(&[samples::every_opcode()]);
        let body = ns.body(method(&ns, "\\_SB.HNDL")).unwrap();
        assert!(body.is_complete());
        let mut calls = Vec::new();
        for term in &body.terms {
            term.walk(&mut |node| {
                if let Kind::Call(name, args) = &node.kind {
                    calls.push((name.name.to_string(), args.len(), name.to));
                }
            });
        }
        let help = method(&ns, "\\_SB.HELP");
        let xtrn = match ns.find("\\_SB.XTRN") {
            Resolved::External(id) => id,
            other => panic!("{other:?}"),
        };
        let nest = body
            .locals
            .iter()
            .position(|local| matches!(local.kind, ObjKind::Method(_)))
            .expect("the nested method is the body's own");
        assert_eq!(
            calls,
            [
                ("\\_SB_.XTRN".to_owned(), 2, Resolved::External(xtrn)),
                ("NEST".to_owned(), 1, Resolved::Local(nest)),
                ("HELP".to_owned(), 1, Resolved::Object(help)),
            ]
        );
    }

    #[test]
    fn an_unknown_name_takes_no_arguments_and_is_marked() {
        let bytes = asm::table(
            "DSDT",
            2,
            "UNKNOWN",
            &[asm::method(
                "MTHD",
                0,
                false,
                0,
                &[asm::call("NOPE", &[]), asm::ret(asm::one())],
            )],
        );
        let ns = load(&[bytes]);
        let body = ns.body(method(&ns, "\\MTHD")).unwrap();
        assert!(body.is_complete());
        assert_eq!(body.terms.len(), 2);
        assert!(matches!(
            &body.terms[0].kind,
            Kind::Name(NameRef {
                to: Resolved::Unresolved,
                ..
            })
        ));
        assert!(matches!(&body.terms[1].kind, Kind::Op(op::RETURN, _)));
    }

    #[test]
    fn bytes_that_cannot_be_read_become_an_error_node() {
        let garbage = asm::method(
            "BAD0",
            0,
            false,
            0,
            &[asm::ret(asm::one()), vec![0x02, 0x03]],
        );
        let bytes = asm::table(
            "DSDT",
            2,
            "GARBAGE",
            &[garbage, asm::name("GOOD", asm::one())],
        );
        let ns = load(&[bytes]);
        // Between declarations every byte was read: the method was skipped whole.
        assert_eq!(ns.unparsed_bytes(), 0);
        assert!(matches!(ns.find("\\GOOD"), Resolved::Object(_)));
        let body = ns.body(method(&ns, "\\BAD0")).unwrap();
        assert!(!body.is_complete());
        assert_eq!(body.unparsed[0].len(), 2);
        assert!(matches!(body.terms[1].kind, Kind::Err(Error::Opcode(0x02))));
        assert_eq!(ns.body(method(&ns, "\\GOOD")).unwrap_err(), Error::NoBody);
    }

    /// A shared xorshift generator: deterministic, so a failure can be found again.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Reads tables the way the firmware test will, everything included: the declarations,
    /// every table as a tree and every method body. Never panics; only a limit is an error.
    fn read_everything(tables: &[Vec<u8>], limits: Limits) -> Result<Namespace, Error> {
        let tables = tables
            .iter()
            .filter_map(|bytes| Table::parse(bytes.clone()).ok())
            .collect();
        let ns = Namespace::load(tables, limits)?;
        for table in 0..ns.tables().len() {
            ns.tree(table)?;
        }
        for id in 0..ns.objects().len() {
            if matches!(ns.object(id).kind, ObjKind::Method(_)) {
                ns.body(id)?;
            }
        }
        Ok(ns)
    }

    fn fixtures() -> Vec<Vec<Vec<u8>>> {
        vec![
            vec![samples::every_opcode()],
            samples::wmi_handler().to_vec(),
        ]
    }

    /// The offsets where a table's AML may end and still be whole: between its top-level terms
    /// (and between an `If` and its `Else`).
    fn boundaries(ns: &Namespace, table: usize) -> BTreeSet<usize> {
        let tree = ns.tree(table).unwrap();
        let mut ends: BTreeSet<usize> = tree.terms.iter().map(|t| t.at as usize).collect();
        ends.insert(ns.tables()[table].len());
        for term in &tree.terms {
            if let Kind::Op(op::IF, operands) = &term.kind {
                let alone: Vec<Operand> = operands
                    .iter()
                    .filter(|o| !matches!(o, Operand::Else(_)))
                    .cloned()
                    .collect();
                let node = Node {
                    at: term.at,
                    kind: Kind::Op(op::IF, alone),
                };
                ends.insert(term.at as usize + asm::encode(&node).len());
            }
        }
        ends
    }

    #[test]
    fn every_truncation_is_an_error_and_never_a_panic() {
        for tables in fixtures() {
            let whole = read_everything(&tables, Limits::DEFAULT).unwrap();
            for (index, original) in tables.iter().enumerate() {
                let ends = boundaries(&whole, index);
                for end in HEADER_LEN..original.len() {
                    let mut cut = tables.clone();
                    cut[index].truncate(end);
                    asm::fix_header(&mut cut[index]);
                    let ns = read_everything(&cut, Limits::DEFAULT).expect("within the limits");
                    if !ends.contains(&end) {
                        assert!(
                            ns.unparsed_bytes() > 0,
                            "table {index} cut at {end} reads as whole"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_flipped_byte_is_read_without_a_panic() {
        for tables in fixtures() {
            for (index, original) in tables.iter().enumerate() {
                for at in HEADER_LEN..original.len() {
                    for flip in [0xFF, 0x01, 0x80] {
                        let mut changed = tables.clone();
                        changed[index][at] ^= flip;
                        asm::fix_header(&mut changed[index]);
                        read_everything(&changed, Limits::DEFAULT).expect("within the limits");
                    }
                }
            }
        }
    }

    /// Random edits, from a fixed seed: a different byte, bytes put in, taken out or copied, or a
    /// byte that starts a package, a name or an extended opcode.
    #[test]
    fn ten_thousand_seeded_mutations_are_read_without_a_panic() {
        const INTERESTING: [u8; 12] = [
            0x5B, 0x14, 0x10, 0xA0, 0xA1, 0xA2, 0x12, 0x11, 0x2F, 0x5C, 0x5E, 0xFF,
        ];
        let fixtures = fixtures();
        let mut rng = Rng(0x1EC0_2026_0001);
        let small = Limits {
            fuel: 200_000,
            ..Limits::DEFAULT
        };
        let mut limited = 0;
        for round in 0..10_000 {
            let mut tables = fixtures[round % fixtures.len()].clone();
            let index = rng.below(tables.len());
            let bytes = &mut tables[index];
            for _ in 0..1 + rng.below(4) {
                let len = bytes.len() - HEADER_LEN;
                let at = HEADER_LEN + rng.below(len);
                match rng.below(5) {
                    0 => bytes[at] = rng.next() as u8,
                    1 => bytes[at] = INTERESTING[rng.below(INTERESTING.len())],
                    2 => bytes.insert(at, rng.next() as u8),
                    3 => {
                        let count = 1 + rng.below(8).min(bytes.len() - at - 1);
                        bytes.drain(at..at + count);
                    }
                    _ => {
                        let count = 1 + rng.below(16).min(bytes.len() - at - 1);
                        let copy: Vec<u8> = bytes[at..at + count].to_vec();
                        let to = HEADER_LEN + rng.below(bytes.len() - HEADER_LEN);
                        bytes.splice(to..to, copy);
                    }
                }
            }
            asm::fix_header(bytes);
            match read_everything(&tables, small) {
                Ok(_) => {}
                Err(Error::TooComplex(_)) => limited += 1,
                Err(err) => panic!("round {round}: {err}"),
            }
        }
        // The fuel is enough for nearly every mutation of these small tables.
        assert!(limited < 100, "{limited}");
    }

    #[test]
    fn the_limits_are_honoured() {
        let tables = [samples::every_opcode()];
        let parsed: Vec<Table> = tables
            .iter()
            .map(|b| Table::parse(b.clone()).unwrap())
            .collect();
        let ns = Namespace::load(parsed.clone(), Limits::DEFAULT).unwrap();
        let steps = ns.steps();
        let fuel = |fuel| Limits {
            fuel,
            ..Limits::DEFAULT
        };
        assert!(Namespace::load(parsed.clone(), fuel(steps)).is_ok());
        assert_eq!(
            Namespace::load(parsed.clone(), fuel(steps - 1)).unwrap_err(),
            Error::TooComplex(Limit::Fuel)
        );
        let objects = ns.objects().iter().filter(|o| o.span.is_some()).count();
        let few = |objects| Limits {
            objects,
            ..Limits::DEFAULT
        };
        assert!(Namespace::load(parsed.clone(), few(objects)).is_ok());
        assert_eq!(
            Namespace::load(parsed.clone(), few(objects - 1)).unwrap_err(),
            Error::TooComplex(Limit::Objects)
        );

        // 70 nested scopes, then 70 nested Ifs in a method: deeper than 64.
        let mut deep = asm::name("DEEP", asm::one());
        for _ in 0..70 {
            deep = asm::scope("DEEP", &[deep]);
        }
        let deep = Table::parse(asm::table("DSDT", 2, "DEEP", &[deep])).unwrap();
        assert_eq!(
            Namespace::load(vec![deep], Limits::DEFAULT).unwrap_err(),
            Error::TooComplex(Limit::Depth)
        );
        let mut nested = asm::ret(asm::one());
        for _ in 0..70 {
            nested = asm::if_(asm::one(), &[nested]);
        }
        let shallow = Table::parse(asm::table(
            "DSDT",
            2,
            "NESTED",
            &[asm::method("NEST", 0, false, 0, &[nested])],
        ))
        .unwrap();
        let ns = Namespace::load(vec![shallow], Limits::DEFAULT).unwrap();
        assert_eq!(
            ns.body(method(&ns, "\\NEST")).unwrap_err(),
            Error::TooComplex(Limit::Depth)
        );
    }
    fn nested_ifs(count: u32) -> Vec<u8> {
        let mut nested = asm::ret(asm::one());
        for _ in 0..count {
            nested = asm::if_(asm::one(), &[nested]);
        }
        asm::table(
            "DSDT",
            2,
            "NESTED",
            &[asm::method("NEST", 0, false, 0, &[nested])],
        )
    }

    fn nested_scopes(count: u32) -> Vec<u8> {
        let mut deep = asm::name("DEEP", asm::one());
        for _ in 0..count {
            deep = asm::scope("DEEP", &[deep]);
        }
        asm::table("DSDT", 2, "DEEP", &[deep])
    }

    /// The innermost `Return (One)` (or `Name (DEEP, One)`) is two levels below the last `If`
    /// (or `Scope`): with the default limit of 64, 62 nest and 63 do not.
    #[test]
    fn the_depth_limit_is_exact() {
        let deepest = Limits::DEFAULT.depth - 2;
        let ns = load(&[nested_ifs(deepest)]);
        assert!(ns.body(method(&ns, "\\NEST")).unwrap().is_complete());
        let ns = load(&[nested_ifs(deepest + 1)]);
        assert_eq!(
            ns.body(method(&ns, "\\NEST")).unwrap_err(),
            Error::TooComplex(Limit::Depth)
        );
        let parsed = |bytes| vec![Table::parse(bytes).unwrap()];
        let ns = Namespace::load(parsed(nested_scopes(deepest)), Limits::DEFAULT).unwrap();
        assert_eq!(ns.unparsed_bytes(), 0);
        assert_eq!(
            Namespace::load(parsed(nested_scopes(deepest + 1)), Limits::DEFAULT).unwrap_err(),
            Error::TooComplex(Limit::Depth)
        );
    }

    /// Each body counts its own objects against [`Limits::objects`].
    #[test]
    fn the_objects_limit_holds_in_a_body() {
        let body = |count: usize| {
            let names: Vec<Vec<u8>> = (0..count)
                .map(|i| asm::name(&format!("L{i:03}"), asm::zero()))
                .collect();
            let bytes = asm::table(
                "DSDT",
                2,
                "OBJECTS",
                &[asm::method("MANY", 0, false, 0, &names)],
            );
            let limits = Limits {
                objects: 5,
                ..Limits::DEFAULT
            };
            let ns = Namespace::load(vec![Table::parse(bytes).unwrap()], limits).unwrap();
            ns.body(method(&ns, "\\MANY")).map(|body| body.locals.len())
        };
        assert_eq!(body(5), Ok(5));
        assert_eq!(body(6), Err(Error::TooComplex(Limit::Objects)));
    }

    /// Below revision 2 the interpreter's integers have 32 bits, and so does a `QWord`'s value;
    /// the bytes as written are kept.
    #[test]
    fn a_qword_in_a_table_of_32_bit_integers_is_cut_to_32_bits() {
        for (revision, value) in [(1, 0x1), (2, 0x1_0000_0001)] {
            let bytes = asm::table(
                "DSDT",
                revision,
                "QWORD",
                &[asm::name("QWRD", asm::qword(0x1_0000_0001))],
            );
            let ns = load(std::slice::from_ref(&bytes));
            assert_eq!(
                ns.object(method(&ns, "\\QWRD")).kind.constant(),
                Some(value)
            );
            let tree = ns.tree(0).unwrap();
            assert_eq!(asm::encode_all(&tree.terms), bytes[HEADER_LEN..]);
        }
    }
}
