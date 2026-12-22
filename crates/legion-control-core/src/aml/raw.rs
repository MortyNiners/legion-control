//! What the sensors module (`legion_control_sensors`, `kernel/sensors`) finds in the firmware's
//! tables, worked out here by the same rules, so that the firmware test can say beforehand what the
//! module would do. The module's C code and this file are two copies of one thing: the same
//! grammar, the same limits, the same records, the same codes. The tables and answers in
//! `kernel/sensors/tests` hold them together.
//!
//! It is not [`super::Namespace`], on purpose: the full reader accepts more than the module does,
//! and an answer from it could promise readings that the module then refuses.
//!
//! # The walk
//!
//! [`Index::read`] reads everything a table declares outside methods. A method's body is skipped
//! by its length. The bytes alone do not say how many arguments a name takes, so every table is
//! read twice: the first walk builds the tree, and a name it does not know yet takes no
//! argument; the second takes the argument counts from that tree, and must declare the same
//! objects: the definitions of one path come in the same order in both walks, so the second
//! compares each one with the next one of the first walk, and their number at the end. The first
//! fault in reading order ends the walk.
//!
//! * **Tables:** the DSDT, then the SSDTs, at most [`MAX_TABLES`]. A `PSDT` or an `OSDT`, which
//!   the interpreter loads too, makes the index incomplete, and so does a missing DSDT.
//! * **Statements** (in a table, a container, an `If`, `Else` or `While`): containers, methods,
//!   the declarations, fields, and any expression. An `Else` stands only right after the `If` it
//!   belongs to. What stands in an `If`, `Else` or `While` is conditional. A local or an argument
//!   as a statement is a fault in the second walk only: in the first it may be the argument of a
//!   call not yet known as one.
//! * **Expressions** (a TermArg): integers, strings, locals, arguments, `Debug`, buffers and
//!   packages (skipped by their length), a name with its arguments, and the opcodes of
//!   [`EXPRESSIONS`]. A declaration in an expression, `Load`, `Return` and every other opcode is
//!   a fault.
//! * **Other places:** a SuperName is a name, a local, an argument, `Debug`, `RefOf`, `DerefOf` or
//!   `Index`; a Target may also be the zero byte; a SimpleName is a name, a local or an
//!   argument; the data of a `Name` is an integer, a string, a buffer, a package or a name. A
//!   name in these places is never a call.
//! * **Names:** at most 255 `^`, and an absolute path of at most [`MAX_PATH`] segments. A
//!   declaration above the root or of no segment is a fault; an `External` above the root, or
//!   deeper than that, is ignored, as iasl writes such ones.
//! * **What the interpreter has:** it creates the objects of a table in reading order, and skips
//!   what it cannot open. So the body of a `Scope` is conditional unless the object it opens was
//!   declared before it, unconditionally, or is predefined; and so is the body of an object whose
//!   path was taken already.
//! * **A `Scope` that is searched for:** where a single segment without a prefix is not surely there
//!   yet, the interpreter searches upward, and puts the body's objects below what it finds. A
//!   predefined name, or no declaration before it here but one further up, is a fault. With a
//!   conditional one here, every object of that name further up is doubtful: nothing below it is
//!   taken as known.
//! * **Aliases:** what is below an `Alias` is, for the interpreter, below the object it stands for.
//!   Nothing is found there, so a declaration with such a path is a fault in the second walk.
//! * **Argument count of a name:** the nearest object of that name decides, by the ACPI rules. A
//!   method gives its count and anything else 0; `\_OSI` takes 1 and the other predefined names
//!   0; then an `External` of type 8 gives its count and one of another type 0 (the first
//!   `External` of a path counts). Two definitions with different counts, an `External` method
//!   with more than 7 arguments, or a name nobody declares: a fault in the second walk, 0 in the
//!   first.
//! * **Limits:** [`MAX_TABLES`], [`MAX_NODES`], [`MAX_CONTAINERS`] open at once (checked before the
//!   first byte of a body, after the container is declared), and [`MAX_EXPRESSION`]: a statement
//!   is at depth 0, an operand or an argument of a call one deeper than what it belongs to, the
//!   condition of an `If` or a `While`, and an operand of a declaration, at depth 1.
//! * **Cost:** no limit says how many definitions a path may have, or how often it is named, so
//!   neither may cost more for that: a path's first node keeps where its definitions end, which
//!   one the second walk must find next, and whether their argument counts differ. The walk never
//!   goes through the definitions of a path. A name then costs at most two searches for a child
//!   in each scope from its own to the root, [`MAX_PATH`]` + 1` of them, and the time grows only
//!   with the length of the tables. The service also spends a [`Budget`] on every byte and scope,
//!   which the module does not need; running out of it is a `LIMIT`.
//!
//! # The records
//!
//! The digest of an object is the first 16 bytes of `SHA-256 ("lc-raw\0" ‖ record)`, where a path
//! is `u8 n ‖ n × 4 bytes`:
//! * method: `'M' ‖ le32 (length) ‖ the bytes of the whole definition`;
//! * `Name`: `'N'`, the same;
//! * mutex: `'X' ‖ sync level` (the low four bits);
//! * field of a region: `'F' ‖ path of the region ‖ le32 (bit offset) ‖ le32 (bits) ‖ access ‖
//!   attribute ‖ lock ‖ update rule`, where the region is what its name means in the scope of the
//!   `Field`. The interpreter binds the field when it comes to the `Field`, to the nearest region
//!   there is by then. So a region declared after its `Field` (further down in the same table, or
//!   in a later one) gives no record: the field may be one of another region further up;
//! * region: `'R' ‖ space ‖ offset ‖ length`. An integer constant is `'E' ‖ le64`, a constant
//!   offset in SystemMemory outside `0xFE000000..=0xFEFFFFFF` is `'M'` alone (firmware gives it
//!   per machine), and anything else, `Ones` included, is `'D'`.
//!
//! # The check
//!
//! [`check`] gives one code per manifest, the first that holds in the order of [`KernelCode`].

use std::collections::HashMap;

use super::cursor::{self, Cursor, starts_name};
use super::namespace::{MAX_PATH, METHOD_TYPE, NameString, Path, Seg, Span};
use super::parse::{Arg, op, opcode};
use super::sha256::{Sha256, hex};
use super::table::{HEADER_LEN, Table};
use super::{Budget, Error, Limits};
use crate::fwtest::known::{Manifest, RawRef, RefKind, SensorKind, UnusableFanTest, Wdg};
use crate::fwtest::wmi_map::guid_bytes;
use crate::ids;
use crate::model::KernelCode;

/// The most tables read: the DSDT and the SSDTs.
pub const MAX_TABLES: usize = 64;
/// The most nodes of the tree: the root, one for each segment of every path declared, opened by a
/// `Scope` or named by an `External`, and one for each further definition of the same path.
pub const MAX_NODES: usize = 100_000;
/// The most containers open at once, `If`, `Else` and `While` included.
pub const MAX_CONTAINERS: u32 = 32;
/// The deepest operand of an expression.
pub const MAX_EXPRESSION: u32 = 16;
/// The largest `_WDG` buffer read.
pub const MAX_WDG: u64 = 0xFFFF;

/// The length of a `_WDG` record.
const RECORD: usize = 20;
/// The flags of a method GUID and nothing else. `0x4` would make the kernel pass the input as a
/// string, `0x1` would ask for an enabling call and `0x8` is an event: other calls than the ones
/// reviewed.
const METHOD_FLAGS: u8 = 0x02;

/// The opcodes that may stand in an expression, besides the data, the locals and the names.
const EXPRESSIONS: &[u16] = &[
    op::STORE,
    op::REF_OF,
    op::ADD,
    op::CONCAT,
    op::SUBTRACT,
    op::INCREMENT,
    op::DECREMENT,
    op::MULTIPLY,
    op::DIVIDE,
    op::SHIFT_LEFT,
    op::SHIFT_RIGHT,
    op::AND,
    op::NAND,
    op::OR,
    op::NOR,
    op::XOR,
    op::NOT,
    op::FIND_SET_LEFT_BIT,
    op::FIND_SET_RIGHT_BIT,
    op::DEREF_OF,
    op::CONCAT_RES,
    op::MOD,
    op::NOTIFY,
    op::SIZE_OF,
    op::INDEX,
    op::MATCH,
    op::OBJECT_TYPE,
    op::LAND,
    op::LOR,
    op::LNOT,
    op::LEQUAL,
    op::LGREATER,
    op::LLESS,
    op::TO_BUFFER,
    op::TO_DECIMAL_STRING,
    op::TO_HEX_STRING,
    op::TO_INTEGER,
    op::TO_STRING,
    op::COPY_OBJECT,
    op::MID,
    op::NOOP,
    op::COND_REF_OF,
    op::STALL,
    op::SLEEP,
    op::ACQUIRE,
    op::SIGNAL,
    op::WAIT,
    op::RESET,
    op::RELEASE,
    op::FROM_BCD,
    op::TO_BCD,
    op::REVISION,
    op::TIMER,
];

/// What a definition is. The numbers are those of `enum lcs_kind` in the module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RawKind {
    Alias = 1,
    Name = 2,
    Mutex = 3,
    Event = 4,
    Region = 5,
    DataRegion = 6,
    BufferField = 7,
    Field = 8,
    IndexField = 9,
    BankField = 10,
    Device = 11,
    Processor = 12,
    PowerResource = 13,
    ThermalZone = 14,
    Method = 15,
}

/// One definition of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Definition {
    pub kind: RawKind,
    /// The arguments of a method; 0 for anything else.
    pub argc: u8,
    /// The interpreter may skip it: inside a table-level `If`, `Else` or `While`, or in the body of
    /// a `Scope` of something that may not be there yet, or of an object whose path is taken.
    pub conditional: bool,
    /// From its opcode to its end; a field unit has the span of its whole `Field`.
    pub span: Span,
}

/// Why there is no index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Something the walk does not read.
    Incomplete,
    /// One of the limits.
    Limit,
}

impl From<Error> for Fault {
    fn from(err: Error) -> Self {
        if err.is_limit() {
            Self::Limit
        } else {
            Self::Incomplete
        }
    }
}

/// The index of a node.
type NodeId = usize;
const ROOT: NodeId = 0;

#[derive(Clone, Debug)]
struct Node {
    parent: NodeId,
    seg: Seg,
    /// The segments of its path.
    depth: usize,
    definition: Option<Definition>,
    /// The type and the argument count of the first `External` of its path.
    external: Option<(u8, u8)>,
    /// The next definition of the same path, in reading order.
    next: Option<NodeId>,
    /// In the first node of a path with definitions: the last of them.
    last: NodeId,
    /// There too: the one the second walk must find next, `None` after the last.
    again: Option<NodeId>,
    /// There too: not all of them take as many arguments as the first.
    counts_differ: bool,
    /// There too: one of them is an `Alias`, so nothing is looked for below it.
    alias: bool,
    /// A `Scope` further down may have declared objects below this one.
    doubtful: bool,
}

impl Node {
    fn new(parent: NodeId, seg: Seg, depth: usize) -> Self {
        Self {
            parent,
            seg,
            depth,
            definition: None,
            external: None,
            next: None,
            last: ROOT,
            again: None,
            counts_differ: false,
            alias: false,
            doubtful: false,
        }
    }
}

#[derive(Debug, Default)]
struct Tree {
    nodes: Vec<Node>,
    children: HashMap<(NodeId, Seg), NodeId>,
}

/// What is defined at one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    Nothing,
    One(Definition),
    More,
}

impl Tree {
    fn new() -> Self {
        Self {
            nodes: vec![Node::new(ROOT, Seg(*b"____"), 0)],
            children: HashMap::new(),
        }
    }

    fn add(&mut self, node: Node) -> Result<NodeId, Fault> {
        if self.nodes.len() >= MAX_NODES {
            return Err(Fault::Limit);
        }
        self.nodes.push(node);
        Ok(self.nodes.len() - 1)
    }

    fn child(&self, parent: NodeId, seg: Seg) -> Option<NodeId> {
        self.children.get(&(parent, seg)).copied()
    }

    /// Where `name`, written in `scope`, starts: the root, or the scope its `^` go up to. `None`
    /// above the root, or when the path would be longer than [`MAX_PATH`].
    fn start(&self, name: &NameString, scope: NodeId) -> Option<NodeId> {
        let mut at = if name.root { ROOT } else { scope };
        for _ in 0..name.parents {
            if at == ROOT {
                return None;
            }
            at = self.nodes[at].parent;
        }
        (self.nodes[at].depth + name.segs.len() <= MAX_PATH).then_some(at)
    }

    /// The node at exactly the path `name` gives in `scope`. Nothing is found below an `Alias`.
    fn exact(&self, name: &NameString, scope: NodeId) -> Option<NodeId> {
        name.segs
            .iter()
            .try_fold(self.start(name, scope)?, |at, seg| {
                self.child(at, *seg).filter(|_| !self.nodes[at].alias)
            })
    }

    /// [`Tree::exact`], making the nodes that are not there.
    fn make(&mut self, name: &NameString, scope: NodeId) -> Result<Option<NodeId>, Fault> {
        let Some(mut at) = self.start(name, scope) else {
            return Ok(None);
        };
        for seg in &name.segs {
            at = match self.child(at, *seg) {
                Some(child) => child,
                None => {
                    let child = self.add(Node::new(at, *seg, self.nodes[at].depth + 1))?;
                    self.children.insert((at, *seg), child);
                    child
                }
            };
        }
        Ok(Some(at))
    }

    /// Adds a definition of the path of `node`, after those already there.
    fn define(&mut self, node: NodeId, definition: Definition) -> Result<(), Fault> {
        self.nodes[node].alias |= definition.kind == RawKind::Alias;
        let Some(first) = self.nodes[node].definition else {
            let new = &mut self.nodes[node];
            new.definition = Some(definition);
            new.last = node;
            new.again = Some(node);
            return Ok(());
        };
        let Node {
            parent, seg, depth, ..
        } = self.nodes[node];
        let further = self.add(Node {
            definition: Some(definition),
            ..Node::new(parent, seg, depth)
        })?;
        let last = self.nodes[node].last;
        self.nodes[last].next = Some(further);
        self.nodes[node].last = further;
        self.nodes[node].counts_differ |= definition.argc != first.argc;
        Ok(())
    }

    /// The second walk found `definition` at the path of `node`: it must be the next one there.
    fn find_again(&mut self, node: NodeId, definition: Definition) -> Result<(), Fault> {
        let next = self.nodes[node].again.ok_or(Fault::Incomplete)?;
        if self.nodes[next].definition != Some(definition) {
            return Err(Fault::Incomplete);
        }
        self.nodes[node].again = self.nodes[next].next;
        Ok(())
    }

    /// The nodes `name` may mean from `scope`, nearest first: a single segment is searched for
    /// upward.
    fn candidates<'a>(
        &'a self,
        name: &'a NameString,
        scope: NodeId,
    ) -> impl Iterator<Item = NodeId> + 'a {
        let scopes = std::iter::successors(Some(scope), move |at| {
            (is_searched(name) && *at != ROOT).then(|| self.nodes[*at].parent)
        });
        scopes.filter_map(move |scope| self.exact(name, scope))
    }

    /// The nearest node with a definition that `name` means in `scope`.
    fn resolve(&self, name: &NameString, scope: NodeId) -> Option<NodeId> {
        self.candidates(name, scope)
            .find(|node| self.nodes[*node].definition.is_some())
    }

    /// How many arguments `name` takes in `scope`; `None` when the tables do not say.
    fn argc(&self, name: &NameString, scope: NodeId) -> Option<u8> {
        if name.segs.is_empty() {
            return None;
        }
        if let Some(node) = self.resolve(name, scope) {
            let node = &self.nodes[node];
            return node
                .definition
                .filter(|_| !node.counts_differ)
                .map(|d| d.argc);
        }
        if let Some(argc) = self.predefined(name, scope) {
            return Some(argc);
        }
        let external = self
            .candidates(name, scope)
            .find_map(|node| self.nodes[node].external)?;
        match external {
            (METHOD_TYPE, argc) => (argc <= 7).then_some(argc),
            _ => Some(0),
        }
    }

    /// The argument count of an object the interpreter makes at the root. Its path may have no
    /// node, so only the name tells.
    fn predefined(&self, name: &NameString, scope: NodeId) -> Option<u8> {
        let [seg] = name.segs[..] else {
            return None;
        };
        if !is_searched(name) && self.start(name, scope) != Some(ROOT) {
            return None;
        }
        root_object(seg)
    }

    /// The interpreter makes the object at `node` itself: the root, or one right below it.
    fn is_made(&self, node: NodeId) -> bool {
        let at = &self.nodes[node];
        node == ROOT || (at.depth == 1 && root_object(at.seg).is_some())
    }

    /// What is below `node` may be other objects than those read there.
    fn is_doubtful(&self, node: NodeId) -> bool {
        std::iter::successors(Some(node), |at| Some(self.nodes[*at].parent))
            .take_while(|at| *at != ROOT)
            .any(|at| self.nodes[at].doubtful)
    }

    fn path(&self, node: NodeId) -> Path {
        let mut path: Path = std::iter::successors(Some(node), |at| Some(self.nodes[*at].parent))
            .take_while(|at| *at != ROOT)
            .map(|at| self.nodes[at].seg)
            .collect();
        path.reverse();
        path
    }
}

/// A single segment without a prefix is searched for upward.
fn is_searched(name: &NameString) -> bool {
    !name.root && name.parents == 0 && name.segs.len() == 1
}

/// The argument count of an object the interpreter makes at the root.
fn root_object(seg: Seg) -> Option<u8> {
    match &seg.0 {
        b"_OSI" => Some(1),
        b"_GL_" | b"_OS_" | b"_REV" | b"_SB_" | b"_GPE" | b"_PR_" | b"_SI_" | b"_TZ_" => Some(0),
        _ => None,
    }
}

/// One walk over every table.
struct Walk<'a> {
    tree: &'a mut Tree,
    /// The second walk: the tree is complete, and only compared with.
    second: bool,
    table: u16,
    /// The definitions read.
    declared: usize,
}

impl Walk<'_> {
    /// The statements up to the end of `cur`. `open` containers are around them.
    fn statements(
        &mut self,
        cur: &mut Cursor,
        scope: NodeId,
        conditional: bool,
        open: u32,
    ) -> Result<(), Fault> {
        if open > MAX_CONTAINERS {
            return Err(Fault::Limit);
        }
        while !cur.at_end() {
            self.statement(cur, scope, conditional, open)?;
        }
        Ok(())
    }

    fn statement(
        &mut self,
        cur: &mut Cursor,
        scope: NodeId,
        conditional: bool,
        open: u32,
    ) -> Result<(), Fault> {
        let at = cur.pos();
        let code = peek_opcode(cur);
        match code {
            op::SCOPE | op::DEVICE | op::PROCESSOR | op::POWER_RES | op::THERMAL_ZONE => {
                let outer = package(cur, code)?;
                let end = cur.end();
                let name = cur.name_string()?;
                let (kind, extra) = match code {
                    op::SCOPE => (None, 0),
                    op::DEVICE => (Some(RawKind::Device), 0),
                    op::PROCESSOR => (Some(RawKind::Processor), 6),
                    op::POWER_RES => (Some(RawKind::PowerResource), 3),
                    _ => (Some(RawKind::ThermalZone), 0),
                };
                cur.take(extra)?;
                let (inner, sure) = match kind {
                    None => {
                        // The scopes the name may be searched for in.
                        let scopes = self.tree.nodes[scope].depth as u64 + 1;
                        cur.budget().spend(scopes)?;
                        self.open_scope(&name, scope)?
                    }
                    Some(kind) => {
                        let node = self.declare(kind, &name, scope, (at, end), conditional, 0)?;
                        // The interpreter skips one whose path is taken, with its body.
                        let first = self.tree.nodes[node].definition.map(|d| d.span);
                        let sure = !self.tree.is_made(node) && first == Some(self.span(at, end));
                        (node, sure)
                    }
                };
                self.statements(cur, inner, conditional || !sure, open + 1)?;
                cur.widen(outer);
            }
            op::METHOD => {
                let outer = package(cur, code)?;
                let end = cur.end();
                let name = cur.name_string()?;
                let argc = cur.byte()? & 0x07;
                self.declare(RawKind::Method, &name, scope, (at, end), conditional, argc)?;
                cur.seek(end);
                cur.widen(outer);
            }
            op::IF | op::WHILE => {
                let outer = package(cur, code)?;
                self.term(cur, Arg::Term, scope, 1)?;
                self.statements(cur, scope, true, open + 1)?;
                cur.widen(outer);
                if code == op::IF && peek_opcode(cur) == op::ELSE {
                    let outer = package(cur, op::ELSE)?;
                    self.statements(cur, scope, true, open + 1)?;
                    cur.widen(outer);
                }
            }
            op::FIELD | op::INDEX_FIELD | op::BANK_FIELD => {
                let outer = package(cur, code)?;
                let end = cur.end();
                cur.name_string()?;
                if code != op::FIELD {
                    cur.name_string()?;
                }
                if code == op::BANK_FIELD {
                    self.term(cur, Arg::Term, scope, 1)?;
                }
                let kind = match code {
                    op::FIELD => RawKind::Field,
                    op::INDEX_FIELD => RawKind::IndexField,
                    _ => RawKind::BankField,
                };
                let mut units = Units::new(cur.byte()?);
                while let Some(unit) = units.next(cur)? {
                    let name = NameString::seg(unit.seg);
                    self.declare(kind, &name, scope, (at, end), conditional, 0)?;
                }
                cur.widen(outer);
            }
            _ => match declares(code) {
                Some(kind) => {
                    cur.take(opcode_len(code))?;
                    self.declaration(cur, code, kind, scope, at, conditional)?;
                }
                None => {
                    let register = (op::LOCAL0..=op::ARG6).contains(&code);
                    if register && self.second {
                        return Err(Fault::Incomplete);
                    }
                    self.term(cur, Arg::Term, scope, 0)?;
                }
            },
        }
        Ok(())
    }

    /// A declaration without a body, after its opcode.
    fn declaration(
        &mut self,
        cur: &mut Cursor,
        code: u16,
        kind: Option<RawKind>,
        scope: NodeId,
        at: usize,
        conditional: bool,
    ) -> Result<(), Fault> {
        let info = opcode(code).ok_or(Fault::Incomplete)?;
        let mut declared = None;
        let mut bytes = Vec::new();
        for arg in info.args {
            match arg {
                Arg::Name => declared = Some(cur.name_string()?),
                Arg::Ref => {
                    cur.name_string()?;
                }
                Arg::Byte => bytes.push(cur.byte()?),
                other => self.term(cur, *other, scope, 1)?,
            }
        }
        let name = declared.ok_or(Fault::Incomplete)?;
        let Some(kind) = kind else {
            let [object_type, argc] = bytes[..] else {
                return Err(Fault::Incomplete);
            };
            return self.external(&name, scope, (object_type, argc));
        };
        self.declare(kind, &name, scope, (at, cur.pos()), conditional, 0)?;
        Ok(())
    }

    fn external(
        &mut self,
        name: &NameString,
        scope: NodeId,
        external: (u8, u8),
    ) -> Result<(), Fault> {
        if name.segs.is_empty() {
            return Err(Fault::Incomplete);
        }
        if self.second {
            // The first walk read the same one, unless it is ignored.
            return match self.tree.start(name, scope) {
                Some(_) => self
                    .tree
                    .exact(name, scope)
                    .filter(|node| self.tree.nodes[*node].external.is_some())
                    .map(drop)
                    .ok_or(Fault::Incomplete),
                None => Ok(()),
            };
        }
        if let Some(node) = self.tree.make(name, scope)? {
            self.tree.nodes[node].external.get_or_insert(external);
        }
        Ok(())
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span {
            table: self.table,
            start: start as u32,
            end: end as u32,
        }
    }

    /// By this statement the walk has read a definition of the path of `node`.
    fn is_read(&self, node: NodeId) -> bool {
        let at = &self.tree.nodes[node];
        // The second walk has read the first one once it looks for a further one.
        at.definition.is_some() && !(self.second && at.again == Some(node))
    }

    /// What `name` means for a `Scope`, and whether the interpreter surely has it by now; else it
    /// may skip the body.
    fn open_scope(&mut self, name: &NameString, scope: NodeId) -> Result<(NodeId, bool), Fault> {
        let node = if self.second {
            self.tree.exact(name, scope)
        } else {
            self.tree.make(name, scope)?
        };
        let node = node.ok_or(Fault::Incomplete)?;
        let conditional = self.tree.nodes[node]
            .definition
            .is_some_and(|d| d.conditional);
        let sure = self.tree.is_made(node) || (self.is_read(node) && !conditional);
        if self.second && !sure && is_searched(name) {
            self.search_scope(name, scope, node)?;
        }
        Ok((node, sure))
    }

    /// The `Scope` of `name` found no object that is surely at `node`, so the interpreter searches
    /// for it upward, and may put what the body declares below an object there. Nothing below such
    /// a one is sure then; a fault where this is no mere possibility.
    fn search_scope(
        &mut self,
        name: &NameString,
        scope: NodeId,
        node: NodeId,
    ) -> Result<(), Fault> {
        if self.tree.predefined(name, scope).is_some() {
            return Err(Fault::Incomplete);
        }
        let up: Vec<NodeId> = self
            .tree
            .candidates(name, scope)
            .filter(|at| *at != node && self.tree.nodes[*at].definition.is_some())
            .collect();
        if !up.is_empty() && !self.is_read(node) {
            return Err(Fault::Incomplete);
        }
        for at in up {
            self.tree.nodes[at].doubtful = true;
        }
        Ok(())
    }

    fn declare(
        &mut self,
        kind: RawKind,
        name: &NameString,
        scope: NodeId,
        (start, end): (usize, usize),
        conditional: bool,
        argc: u8,
    ) -> Result<NodeId, Fault> {
        if name.segs.is_empty() {
            return Err(Fault::Incomplete);
        }
        let definition = Definition {
            kind,
            argc,
            conditional,
            span: self.span(start, end),
        };
        self.declared += 1;
        if self.second {
            let node = self.tree.exact(name, scope).ok_or(Fault::Incomplete)?;
            self.tree.find_again(node, definition)?;
            return Ok(node);
        }
        let node = self.tree.make(name, scope)?.ok_or(Fault::Incomplete)?;
        self.tree.define(node, definition)?;
        Ok(node)
    }

    fn term(&self, cur: &mut Cursor, arg: Arg, scope: NodeId, depth: u32) -> Result<(), Fault> {
        let terms = Terms {
            tree: self.tree,
            strict: self.second,
        };
        terms.skip(cur, arg, scope, depth)
    }
}

/// Skips terms.
struct Terms<'a> {
    tree: &'a Tree,
    /// Every name must have an argument count.
    strict: bool,
}

impl Terms<'_> {
    /// Skips what stands in the place `arg`, at `depth`.
    fn skip(&self, cur: &mut Cursor, arg: Arg, scope: NodeId, depth: u32) -> Result<(), Fault> {
        if depth > MAX_EXPRESSION {
            return Err(Fault::Limit);
        }
        let lead = cur.peek().ok_or(Fault::Incomplete)?;
        let code = peek_opcode(cur);
        let value = matches!(arg, Arg::Term | Arg::Data);
        match code {
            op::LOCAL0..=op::ARG6 if arg != Arg::Data => {
                cur.byte()?;
            }
            _ if starts_name(lead) => {
                let name = cur.name_string()?;
                if arg == Arg::Term {
                    // The scopes the name may be searched for in, twice.
                    let scopes = self.tree.nodes[scope].depth as u64 + 1;
                    cur.budget().spend(2 * scopes)?;
                    let argc = match self.tree.argc(&name, scope) {
                        Some(argc) => argc,
                        None if self.strict => return Err(Fault::Incomplete),
                        None => 0,
                    };
                    for _ in 0..argc {
                        self.skip(cur, Arg::Term, scope, depth + 1)?;
                    }
                }
            }
            op::ZERO if arg == Arg::Target => {
                cur.byte()?;
            }
            op::ZERO
            | op::ONE
            | op::ONES
            | op::BYTE_PREFIX
            | op::WORD_PREFIX
            | op::DWORD_PREFIX
            | op::QWORD_PREFIX
                if value =>
            {
                integer(cur)?;
            }
            op::STRING_PREFIX if value => while cur.byte()? != 0 {},
            op::BUFFER | op::PACKAGE | op::VAR_PACKAGE if value => {
                let outer = package(cur, code)?;
                cur.seek(cur.end());
                cur.widen(outer);
            }
            op::DEBUG if arg != Arg::Data && arg != Arg::Simple => {
                cur.take(opcode_len(code))?;
            }
            _ => {
                let allowed = match arg {
                    Arg::Term => EXPRESSIONS.contains(&code),
                    Arg::Super | Arg::Target => {
                        matches!(code, op::REF_OF | op::DEREF_OF | op::INDEX)
                    }
                    _ => false,
                };
                let info = opcode(code).filter(|_| allowed).ok_or(Fault::Incomplete)?;
                cur.take(opcode_len(code))?;
                for arg in info.args {
                    match arg {
                        Arg::Byte => {
                            cur.byte()?;
                        }
                        Arg::Word => {
                            cur.word()?;
                        }
                        other => self.skip(cur, *other, scope, depth + 1)?,
                    }
                }
            }
        }
        Ok(())
    }
}

/// The opcode at the cursor, extended ones with their prefix; the prefix alone at the end.
fn peek_opcode(cur: &Cursor) -> u16 {
    let first = u16::from(cur.peek().unwrap_or(0));
    match cur.peek_at(1) {
        Some(second) if first == op::EXT_PREFIX => first << 8 | u16::from(second),
        _ => first,
    }
}

fn opcode_len(code: u16) -> usize {
    if code > 0xFF { 2 } else { 1 }
}

/// Reads `code` and its PkgLength, and reads no further than the package from here on; gives the
/// end for [`Cursor::widen`].
fn package(cur: &mut Cursor, code: u16) -> Result<usize, Fault> {
    cur.take(opcode_len(code))?;
    let end = cur.pkg_length()?;
    Ok(cur.narrow(end))
}

/// What the opcode of a declaration without a body declares: `Some (None)` for an `External`.
fn declares(code: u16) -> Option<Option<RawKind>> {
    Some(Some(match code {
        op::EXTERNAL => return Some(None),
        op::ALIAS => RawKind::Alias,
        op::NAME => RawKind::Name,
        op::MUTEX => RawKind::Mutex,
        op::EVENT => RawKind::Event,
        op::OP_REGION => RawKind::Region,
        op::DATA_REGION => RawKind::DataRegion,
        op::CREATE_BIT_FIELD
        | op::CREATE_BYTE_FIELD
        | op::CREATE_WORD_FIELD
        | op::CREATE_DWORD_FIELD
        | op::CREATE_QWORD_FIELD
        | op::CREATE_FIELD => RawKind::BufferField,
        _ => return None,
    }))
}

/// An integer constant, as written. `Ones` has no value here: it depends on the width of the
/// tables' integers.
fn integer(cur: &mut Cursor) -> Result<Option<u64>, Fault> {
    Ok(match u16::from(cur.byte()?) {
        op::ZERO => Some(0),
        op::ONE => Some(1),
        op::ONES => None,
        op::BYTE_PREFIX => Some(cur.byte()?.into()),
        op::WORD_PREFIX => Some(cur.word()?.into()),
        op::DWORD_PREFIX => Some(cur.dword()?.into()),
        op::QWORD_PREFIX => Some(cur.qword()?),
        _ => return Err(Fault::Incomplete),
    })
}

/// One unit of a field list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unit {
    seg: Seg,
    offset: u32,
    bits: u32,
    access: u8,
    attrib: u8,
}

/// Reads a field list, up to the end of the cursor.
struct Units {
    offset: u32,
    access: u8,
    attrib: u8,
}

impl Units {
    fn new(flags: u8) -> Self {
        Self {
            offset: 0,
            access: flags & 0x0F,
            attrib: 0,
        }
    }

    fn next(&mut self, cur: &mut Cursor) -> Result<Option<Unit>, Fault> {
        while let Some(lead) = cur.peek() {
            match lead {
                0x00 => {
                    cur.byte()?;
                    self.skip(cur.pkg_value()?)?;
                }
                0x01 | 0x03 => {
                    cur.byte()?;
                    self.access = cur.byte()? & 0x0F;
                    self.attrib = cur.byte()?;
                    if lead == 0x03 {
                        cur.byte()?;
                    }
                }
                0x02 => {
                    cur.byte()?;
                    if cur.peek() == Some(op::BUFFER as u8) {
                        let outer = package(cur, op::BUFFER)?;
                        cur.seek(cur.end());
                        cur.widen(outer);
                    } else {
                        cur.name_string()?;
                    }
                }
                _ if cursor::is_lead_name_char(lead) => {
                    let unit = Unit {
                        seg: cur.name_seg()?,
                        offset: self.offset,
                        bits: cur.pkg_value()?,
                        access: self.access,
                        attrib: self.attrib,
                    };
                    self.skip(unit.bits)?;
                    return Ok(Some(unit));
                }
                _ => return Err(Fault::Incomplete),
            }
        }
        Ok(None)
    }

    fn skip(&mut self, bits: u32) -> Result<(), Fault> {
        self.offset = self.offset.checked_add(bits).ok_or(Fault::Incomplete)?;
        Ok(())
    }
}

/// The definitions of every table.
#[derive(Debug)]
pub struct Index<'t> {
    tables: Vec<&'t Table>,
    tree: Tree,
}

impl<'t> Index<'t> {
    /// Reads `tables` in load order: the DSDT, then the SSDTs. A `PSDT` or an `OSDT` may be among
    /// them; any other table is ignored.
    pub fn read(tables: &'t [Table]) -> Result<Self, Fault> {
        let of = |signatures: &'static [&'static [u8; 4]]| {
            tables
                .iter()
                .filter(|table| signatures.contains(&&table.signature()))
        };
        let dsdt = of(&[b"DSDT"]).next();
        let used: Vec<&Table> = dsdt.into_iter().chain(of(&[b"SSDT"])).collect();
        if used.len() > MAX_TABLES {
            return Err(Fault::Limit);
        }
        if dsdt.is_none() || of(&[b"PSDT", b"OSDT"]).next().is_some() {
            return Err(Fault::Incomplete);
        }
        // The module spends no fuel: a step is a byte read, or a scope a name is searched for in,
        // so this bounds what hostile tables can cost the service.
        let budget = Budget::new(Limits::DEFAULT);
        let mut tree = Tree::new();
        let mut walk = |second: bool| -> Result<usize, Fault> {
            let mut walk = Walk {
                tree: &mut tree,
                second,
                table: 0,
                declared: 0,
            };
            for (index, table) in used.iter().enumerate() {
                walk.table = index as u16;
                let mut cur = Cursor::new(table.bytes(), HEADER_LEN, table.len(), &budget);
                walk.statements(&mut cur, ROOT, false, 0)?;
            }
            Ok(walk.declared)
        };
        let first = walk(false)?;
        if walk(true)? != first {
            return Err(Fault::Incomplete);
        }
        Ok(Self { tables: used, tree })
    }

    /// Every definition with its path, sorted by table, place and path.
    pub fn definitions(&self) -> Vec<(Path, Definition)> {
        let mut all: Vec<(Path, Definition)> = (0..self.tree.nodes.len())
            .filter_map(|node| Some((self.tree.path(node), self.tree.nodes[node].definition?)))
            .collect();
        all.sort_by(|(a, d), (b, e)| {
            (d.span.table, d.span.start, a).cmp(&(e.span.table, e.span.start, b))
        });
        all
    }

    /// How many nodes the tree has ([`MAX_NODES`]).
    pub fn nodes(&self) -> usize {
        self.tree.nodes.len()
    }

    fn node(&self, path: &[Seg]) -> Option<NodeId> {
        path.iter()
            .try_fold(ROOT, |at, seg| self.tree.child(at, *seg))
    }

    /// What is defined at exactly `path`.
    pub fn at(&self, path: &[Seg]) -> At {
        let Some(node) = self.node(path) else {
            return At::Nothing;
        };
        let node = &self.tree.nodes[node];
        match (node.definition, node.next) {
            (None, _) => At::Nothing,
            (Some(one), None) => At::One(one),
            (Some(_), Some(_)) => At::More,
        }
    }

    /// The path that `name` means in `scope`: the nearest one with a definition.
    pub fn resolve(&self, scope: &[Seg], name: &NameString) -> Option<Path> {
        // A method is a scope of its own, and it has a node; what has none holds no names.
        let node = self.tree.resolve(name, self.node(scope)?)?;
        Some(self.tree.path(node))
    }

    /// The bytes of a definition.
    pub fn bytes(&self, definition: &Definition) -> &'t [u8] {
        let span = definition.span;
        &self.tables[usize::from(span.table)].bytes()[span.start as usize..span.end as usize]
    }

    /// The object at `path` may be another one than the one read there. It is enough to ask this
    /// of the `_WDG` and of every object of a manifest: the handler is beside the `_WDG`, and each
    /// scope a name is searched from is the handler or has another of the objects.
    fn is_doubtful(&self, path: &[Seg]) -> bool {
        path.split_last()
            .and_then(|(_, above)| self.node(above))
            .is_some_and(|above| self.tree.is_doubtful(above))
    }

    /// How often the four bytes of `seg` are in the tables, at any offset after the headers.
    fn mentions(&self, seg: Seg) -> usize {
        self.tables
            .iter()
            .map(|table| mentions(&table.bytes()[HEADER_LEN..], seg))
            .sum()
    }

    /// The digest of the only definition at `path`, if it is unconditional and of the kind `kind`.
    pub fn digest(&self, path: &[Seg], kind: RefKind) -> Option<String> {
        let At::One(found) = self.at(path) else {
            return None;
        };
        if found.conditional || self.is_doubtful(path) || found.kind != raw_kind(kind) {
            return None;
        }
        let bytes = self.bytes(&found);
        match kind {
            RefKind::Method => Some(method_digest(bytes)),
            RefKind::Name => Some(sized_digest(b'N', bytes)),
            RefKind::Mutex => Some(digest(&[b'X', bytes.last()? & 0x0F])),
            RefKind::Region => self.region(path, bytes).map(|region| region.digest()),
            RefKind::Field => self.field(path, &found).map(|field| field.digest()),
        }
    }

    /// The geometry of the field or region at `path`, as the private review writes it.
    pub fn geometry(&self, path: &[Seg], kind: RefKind) -> Option<String> {
        let At::One(found) = self.at(path) else {
            return None;
        };
        let bytes = self.bytes(&found);
        match kind {
            RefKind::Method | RefKind::Name => Some(format!("{} bytes", bytes.len())),
            RefKind::Mutex => Some((bytes.last()? & 0x0F).to_string()),
            RefKind::Region => self.region(path, bytes).map(|region| region.text()),
            RefKind::Field => self.field(path, &found).map(|field| field.text()),
        }
    }

    /// The unit at `path` of the `Field` that `found` is; `None` also where the region is declared
    /// after it.
    fn field(&self, path: &[Seg], found: &Definition) -> Option<FieldRecord> {
        let (seg, scope) = path.split_last()?;
        let bytes = self.bytes(found);
        let budget = Budget::new(Limits::DEFAULT);
        let mut cur = Cursor::new(bytes, 0, bytes.len(), &budget);
        package(&mut cur, op::FIELD).ok()?;
        let region_name = cur.name_string().ok()?;
        let flags = cur.byte().ok()?;
        let mut units = Units::new(flags);
        while let Some(unit) = units.next(&mut cur).ok()? {
            if unit.seg == *seg {
                let region = self.tree.resolve(&region_name, self.node(scope)?)?;
                let declared = self.tree.nodes[region].definition?.span;
                if (declared.table, declared.start) >= (found.span.table, found.span.start) {
                    return None;
                }
                return Some(FieldRecord {
                    region: self.tree.path(region),
                    region_name,
                    unit,
                    lock: flags >> 4 & 1,
                    update: flags >> 5 & 3,
                });
            }
        }
        None
    }

    /// The `OperationRegion` in `bytes`, which declares `path`. Its terms are read again in the
    /// scope above it.
    fn region(&self, path: &[Seg], bytes: &[u8]) -> Option<RegionRecord> {
        let (_, scope) = path.split_last()?;
        let scope = self.node(scope)?;
        let budget = Budget::new(Limits::DEFAULT);
        let mut cur = Cursor::new(bytes, 0, bytes.len(), &budget);
        cur.take(opcode_len(op::OP_REGION)).ok()?;
        cur.name_string().ok()?;
        let space = cur.byte().ok()?;
        let terms = Terms {
            tree: &self.tree,
            strict: true,
        };
        let mut extent = || -> Option<Extent> {
            let integer_follows = matches!(
                peek_opcode(&cur),
                op::ZERO
                    | op::ONE
                    | op::BYTE_PREFIX
                    | op::WORD_PREFIX
                    | op::DWORD_PREFIX
                    | op::QWORD_PREFIX
            );
            if integer_follows {
                return integer(&mut cur).ok()?.map(Extent::Exact);
            }
            terms.skip(&mut cur, Arg::Term, scope, 1).ok()?;
            Some(Extent::Dynamic)
        };
        let (offset, length) = (extent()?, extent()?);
        Some(RegionRecord {
            space,
            offset: match offset {
                Extent::Exact(value) if space == 0 && !FIXED_WINDOW.contains(&value) => {
                    Extent::Machine
                }
                offset => offset,
            },
            length,
        })
    }

    /// The name of the region of the field at `path`, as its `Field` writes it. The scope it is
    /// written in is the one above the field.
    pub fn region_name(&self, path: &[Seg]) -> Option<NameString> {
        match self.at(path) {
            At::One(found) if found.kind == RawKind::Field => {
                Some(self.field(path, &found)?.region_name)
            }
            _ => None,
        }
    }
}

fn raw_kind(kind: RefKind) -> RawKind {
    match kind {
        RefKind::Field => RawKind::Field,
        RefKind::Region => RawKind::Region,
        RefKind::Mutex => RawKind::Mutex,
        RefKind::Name => RawKind::Name,
        RefKind::Method => RawKind::Method,
    }
}

fn mentions(bytes: &[u8], seg: Seg) -> usize {
    bytes.windows(4).filter(|window| **window == seg.0).count()
}

/// The digest of a record.
pub fn digest(record: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"lc-raw\0").update(record);
    hex(&hash.finish()[..16])
}

fn sized_digest(tag: u8, bytes: &[u8]) -> String {
    let mut record = vec![tag];
    record.extend((bytes.len() as u32).to_le_bytes());
    record.extend(bytes);
    digest(&record)
}

/// The digest of a method from the bytes of its whole definition.
pub fn method_digest(bytes: &[u8]) -> String {
    sized_digest(b'M', bytes)
}

/// A path as a record holds it.
pub fn path_record(path: &[Seg]) -> Vec<u8> {
    let mut record = vec![path.len() as u8];
    path.iter().for_each(|seg| record.extend(seg.0));
    record
}

struct FieldRecord {
    region: Path,
    region_name: NameString,
    unit: Unit,
    lock: u8,
    update: u8,
}

impl FieldRecord {
    fn digest(&self) -> String {
        let mut record = vec![b'F'];
        record.extend(path_record(&self.region));
        record.extend(self.unit.offset.to_le_bytes());
        record.extend(self.unit.bits.to_le_bytes());
        record.extend([self.unit.access, self.unit.attrib, self.lock, self.update]);
        digest(&record)
    }

    fn text(&self) -> String {
        let region = self.region.last().map_or("", Seg::as_str);
        format!(
            "{},{},{},{},{},{},{region}",
            self.unit.offset,
            self.unit.bits,
            self.unit.access,
            self.unit.attrib,
            self.lock,
            self.update,
        )
    }
}

/// The offset or length of a region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extent {
    Exact(u64),
    /// A constant that firmware gives per machine.
    Machine,
    Dynamic,
}

impl Extent {
    fn record(self) -> Vec<u8> {
        match self {
            Self::Exact(value) => [&b"E"[..], &value.to_le_bytes()].concat(),
            Self::Machine => vec![b'M'],
            Self::Dynamic => vec![b'D'],
        }
    }

    fn text(self) -> String {
        match self {
            Self::Exact(value) => format!("{value:#x}"),
            Self::Machine => "M".to_owned(),
            Self::Dynamic => "D".to_owned(),
        }
    }
}

/// The SystemMemory addresses that are the same on every machine of a firmware: the fixed window of
/// the chipset and its embedded controller.
pub const FIXED_WINDOW: std::ops::RangeInclusive<u64> = 0xFE00_0000..=0xFEFF_FFFF;

struct RegionRecord {
    space: u8,
    offset: Extent,
    length: Extent,
}

impl RegionRecord {
    fn digest(&self) -> String {
        let mut record = vec![b'R', self.space];
        record.extend(self.offset.record());
        record.extend(self.length.record());
        digest(&record)
    }

    fn text(&self) -> String {
        format!(
            "{},{},{}",
            self.space,
            self.offset.text(),
            self.length.text()
        )
    }
}

/// What [`check`] found for one manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub code: KernelCode,
    /// The channels the module would give: indexes into [`Manifest::channels`], none without
    /// [`KernelCode::Ok`].
    pub channels: Vec<usize>,
}

/// One record of a `_WDG` buffer.
#[derive(Clone)]
struct Record {
    /// The device whose `_WDG` it is.
    device: Path,
    guid: [u8; 16],
    object: [u8; 2],
    instances: u8,
    flags: u8,
}

/// What the module would say of `manifest` on these tables, the first that holds:
/// 1. `LIMIT` or `INCOMPLETE`: there is no index;
/// 2. `WDG_DYNAMIC`: the WMI mapping cannot be read from the tables. Every `_WDG` must be a method
///    or a `Name` with one constant buffer, defined once and unconditionally, and the four bytes
///    `_WDG` must be nowhere else in the tables. For [`Wdg::Static`] none may be a method. For
///    [`Wdg::Method`] exactly one is, on the manifest's device and with its digest, and each buffer
///    it returns is such a `Name` there, named once for its definition plus as often as in that
///    method;
/// 3. `NO_GUID`, `DUP_GUID`, `WDG_MAP`: in every list of records the kernel could have read (the
///    static ones, with each buffer of the method in turn), the manifest's GUID is there, once,
///    and its record is on the device, with the object id, the flags exactly `0x02` and at least
///    one instance. Each code is looked for in every list before the next one;
/// 4. `NO_HANDLER`: nothing at the handler's path; `CONDITIONAL`: defined twice or
///    conditionally; `NO_HANDLER` again: not a method; `DIGEST`: other bytes;
/// 5. `RESOLVE`: a name of the code means another object, or one that is not as reviewed;
/// 6. `FANS_MAINLINE`: the fans of "Other" are left to the mainline driver, and no channel stays.
///    They are when a list has the GUID of the Fan Test Data, unless it is as the manifest says
///    the driver cannot use it;
/// 7. `OK`.
///
/// The module then asks the kernel for the live device, which tables cannot tell
/// ([`crate::fwtest::kernel`] does it from sysfs).
pub fn check(index: Result<&Index, Fault>, manifest: &Manifest) -> Outcome {
    let refused = |code| Outcome {
        code,
        channels: Vec::new(),
    };
    let index = match index {
        Ok(index) => index,
        Err(Fault::Limit) => return refused(KernelCode::Limit),
        Err(Fault::Incomplete) => return refused(KernelCode::Incomplete),
    };
    match checked(index, manifest) {
        Ok(channels) => Outcome {
            code: KernelCode::Ok,
            channels,
        },
        Err(code) => refused(code),
    }
}

/// An absolute path in ASL text.
pub fn parse_path(text: &str) -> Option<Path> {
    NameString::parse(text)
        .filter(|name| name.root && !name.segs.is_empty())
        .and_then(|name| name.absolute(&[]))
}

/// `device` with one more segment.
fn below(device: &[Seg], seg: Seg) -> Path {
    [device, &[seg]].concat()
}

fn checked(index: &Index, manifest: &Manifest) -> Result<Vec<usize>, KernelCode> {
    let device = parse_path(manifest.device).ok_or(KernelCode::WdgDynamic)?;
    let mut buffers: Vec<Seg> = Vec::new();
    let method = match &manifest.wdg {
        Wdg::Static => None,
        Wdg::Method {
            raw,
            buffers: names,
        } => {
            for name in *names {
                buffers.push(Seg::new(name).ok_or(KernelCode::WdgDynamic)?);
            }
            Some((*raw, &buffers[..]))
        }
    };
    let lists = records(index, &device, method).ok_or(KernelCode::WdgDynamic)?;
    let guid = manifest.interface.interface().guid;
    let guid = guid_bytes(guid).ok_or(KernelCode::NoGuid)?;
    let of = |guid: [u8; 16]| -> Vec<Vec<&Record>> {
        lists
            .iter()
            .map(|list| list.iter().filter(|r| r.guid == guid).collect())
            .collect()
    };
    let found = of(guid);
    if found.iter().any(|list| list.is_empty()) {
        return Err(KernelCode::NoGuid);
    }
    if found.iter().any(|list| list.len() > 1) {
        return Err(KernelCode::DupGuid);
    }
    let right = |record: &Record| {
        record.device == device
            && record.object == manifest.object.as_bytes()
            && record.flags == METHOD_FLAGS
            && record.instances >= 1
    };
    if !found.iter().flatten().all(|record| right(record)) {
        return Err(KernelCode::WdgMap);
    }

    let handler = parse_path(manifest.handler).ok_or(KernelCode::NoHandler)?;
    match index.at(&handler) {
        At::Nothing => return Err(KernelCode::NoHandler),
        At::More => return Err(KernelCode::Conditional),
        At::One(found) if found.conditional => return Err(KernelCode::Conditional),
        At::One(found) if found.kind != RawKind::Method => return Err(KernelCode::NoHandler),
        At::One(found) if method_digest(index.bytes(&found)) != manifest.raw => {
            return Err(KernelCode::Digest);
        }
        At::One(_) => {}
    }
    if !manifest.refs.iter().all(|wanted| resolves(index, wanted)) {
        return Err(KernelCode::Resolve);
    }

    let fan_test = guid_bytes(ids::WMI_FAN_TEST_DATA)
        .map(of)
        .unwrap_or_default();
    let declared = fan_test.iter().any(|list| !list.is_empty());
    let unusable = manifest.unusable_fan_test.as_ref().is_some_and(|wanted| {
        fan_test
            .iter()
            .flatten()
            .all(|r| r.device == device && r.object == wanted.object.as_bytes())
            && unusable(index, &device, wanted)
    });
    let drop_fans = manifest.interface.mainline_fans() && declared && !unusable;
    let channels: Vec<usize> = (0..manifest.channels.len())
        .filter(|i| !(drop_fans && manifest.channels[*i].kind == SensorKind::Fan))
        .collect();
    if channels.is_empty() {
        return Err(KernelCode::FansMainline);
    }
    Ok(channels)
}

/// The name of `wanted` means its path, and what is there has its digest.
fn resolves(index: &Index, wanted: &RawRef) -> bool {
    let (Some(scope), Some(name), Some(path)) = (
        parse_path(wanted.scope),
        NameString::parse(wanted.name),
        parse_path(wanted.path),
    ) else {
        return false;
    };
    index
        .resolve(&scope, &name)
        .is_some_and(|found| found == path)
        && index
            .digest(&path, wanted.kind)
            .is_some_and(|raw| raw == wanted.raw)
}

/// The Fan Test Data is the code the manifest says the mainline driver cannot use.
fn unusable(index: &Index, device: &[Seg], wanted: &UnusableFanTest) -> bool {
    let is = |seg: String, kind: RefKind, raw: &str| {
        Seg::new(&seg)
            .and_then(|seg| index.digest(&below(device, seg), kind))
            .is_some_and(|found| found == raw)
    };
    is(format!("WQ{}", wanted.object), RefKind::Method, wanted.raw)
        && is(wanted.data.to_owned(), RefKind::Name, wanted.data_raw)
}

/// A `_WDG` method: its digest and the buffers it returns.
pub type WdgMethod<'a> = (&'a str, &'a [Seg]);

/// Whether a list of records that the kernel could have read from `device`'s `_WDG` (`method`, or a
/// buffer) has `guid`; `None` when the tables do not say ([`check`], item 2).
pub fn lists_guid(
    index: &Index,
    device: &[Seg],
    method: Option<WdgMethod>,
    guid: &str,
) -> Option<bool> {
    let guid = guid_bytes(guid)?;
    let lists = records(index, device, method)?;
    Some(lists.iter().flatten().any(|record| record.guid == guid))
}

/// Every list of records the kernel could have read; `None` when the tables do not say.
fn records(index: &Index, device: &[Seg], method: Option<WdgMethod>) -> Option<Vec<Vec<Record>>> {
    let wdg = Seg(*b"_WDG");
    let mut fixed = Vec::new();
    let mut methods = Vec::new();
    let mut defined = 0;
    for (node, at) in index.tree.nodes.iter().enumerate() {
        let Some(found) = at.definition.filter(|_| at.seg == wdg) else {
            continue;
        };
        defined += 1;
        if found.conditional || at.next.is_some() || index.tree.is_doubtful(at.parent) {
            return None;
        }
        let mut path = index.tree.path(node);
        path.pop();
        match found.kind {
            RawKind::Method => methods.push((path, index.bytes(&found))),
            RawKind::Name => fixed.extend(buffer(&path, index.bytes(&found))?),
            _ => return None,
        }
    }
    if index.mentions(wdg) != defined {
        return None;
    }
    match method {
        None => methods.is_empty().then(|| vec![fixed]),
        Some((raw, buffers)) => {
            let [(path, method)] = &methods[..] else {
                return None;
            };
            if path != device || method_digest(method) != raw || buffers.is_empty() {
                return None;
            }
            let lists = buffers.iter().map(|seg| {
                let seg = *seg;
                let path = below(device, seg);
                let At::One(found) = index.at(&path) else {
                    return None;
                };
                let sure = !found.conditional
                    && !index.is_doubtful(&path)
                    && found.kind == RawKind::Name
                    && index.mentions(seg) == 1 + mentions(method, seg);
                let mut list = buffer(device, index.bytes(&found)).filter(|_| sure)?;
                list.extend(fixed.iter().cloned());
                Some(list)
            });
            lists.collect()
        }
    }
}

/// The records of the buffer that the `Name` in `definition`, of `device`, holds. The buffer is as
/// long as the larger of its size and its bytes, filled with zeros. `None` when it is not one
/// constant buffer of whole records, or larger than [`MAX_WDG`].
///
/// A record wholly of that filling has the GUID of zeros, which nothing looks for, so it is left
/// out: a few bytes of a table cannot ask for a long list.
fn buffer(device: &[Seg], definition: &[u8]) -> Option<Vec<Record>> {
    let budget = Budget::new(Limits::DEFAULT);
    let mut cur = Cursor::new(definition, 0, definition.len(), &budget);
    cur.take(opcode_len(op::NAME)).ok()?;
    cur.name_string().ok()?;
    if peek_opcode(&cur) != op::BUFFER {
        return None;
    }
    package(&mut cur, op::BUFFER).ok()?;
    let size = integer(&mut cur).ok()??;
    let mut bytes = cur.take(cur.remaining()).ok()?.to_vec();
    let len = size.max(bytes.len() as u64);
    if len > MAX_WDG || len % RECORD as u64 != 0 {
        return None;
    }
    // Not past `len`, which is a multiple too.
    bytes.resize(bytes.len().next_multiple_of(RECORD), 0);
    let (records, _) = bytes.as_chunks::<RECORD>();
    let records = records.iter().map(|record| Record {
        device: device.to_vec(),
        guid: record[..16].try_into().expect("16 bytes"),
        object: [record[16], record[17]],
        instances: record[18],
        flags: record[19],
    });
    Some(records.collect())
}
