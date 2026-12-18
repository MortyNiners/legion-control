//! The merged namespace of every table, and how a name is found in it (ACPI 6.5 section 5.3).
//!
//! Tables are read in load order (DSDT, then the SSDTs). A `Scope` adds to the object at its path,
//! so an SSDT's `Scope (\_SB.PCI0)` adds to the DSDT's device. Every other object, containers
//! included, may be defined once: a second `Device`, `Method`, `Name` … at the same path makes the
//! path [`Resolved::Duplicate`], as the interpreter refuses it too. Neither a `Scope` nor an
//! `External` defines anything: an `External` only gives the kind (and for a method the argument
//! count) when no table defines the name. The root and the predefined scopes (`\_SB_`, `\_GPE` …)
//! are defined by the interpreter. A definition inside a table-level `If`, `Else` or `While` is
//! marked conditional.
//!
//! A name is found by the ACPI rules: `\` starts at the root; each `^` moves to the parent; a name
//! of more than one segment is looked up only from the current scope; a single segment is looked
//! up in the current scope, then in each parent up to the root, and the first scope that defines
//! it wins. A path that only an `External` or a table's `Scope` names does not stop the search; it
//! is the answer only when no scope further up defines the name. In a method, the names it
//! declares itself are found first. Finding a name spends the [`Budget`]: a step per path segment
//! and per object looked at.
//!
//! The names inside what a declaration holds (a region's offset, a `Name`'s package …) are
//! resolved again once every table is read, as the interpreter evaluates them against the whole
//! namespace.
//!
//! [`Namespace::definite`] is what the firmware test relies on: it refuses a name that is defined
//! twice, only declared `External`, conditional, or below a container that no table defines, and
//! every name at all when some bytes between declarations could not be read (a declaration missed
//! there could be a nearer object of the same name).

use std::collections::HashMap;
use std::fmt;

use super::parse::{self, Kind, Node};
use super::table::{IntWidth, Table};
use super::{Budget, Error, Limits};

/// A NameSeg: four characters, `[A-Z_][A-Z0-9_]{3}`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Seg(pub [u8; 4]);

impl Seg {
    /// A segment from text of one to four characters, padded with `_` as ASL does.
    pub fn new(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.is_empty() || bytes.len() > 4 {
            return None;
        }
        let mut seg = [b'_'; 4];
        seg[..bytes.len()].copy_from_slice(bytes);
        let valid = super::cursor::is_lead_name_char(seg[0])
            && seg[1..].iter().all(|c| super::cursor::is_name_char(*c));
        valid.then_some(Self(seg))
    }

    pub fn as_str(&self) -> &str {
        // Only made from name characters, which are ASCII.
        std::str::from_utf8(&self.0).unwrap_or("????")
    }
}

impl fmt::Display for Seg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Seg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

/// An absolute path: the segments below the root (none for the root itself).
pub type Path = Vec<Seg>;

/// An absolute path as ASL writes it: `\_SB_.PCI0`, or `\` for the root.
pub fn path_text(path: &[Seg]) -> String {
    let segs: Vec<&str> = path.iter().map(Seg::as_str).collect();
    format!("\\{}", segs.join("."))
}

/// A NameString as written: a root prefix or a number of parent prefixes, then segments.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct NameString {
    pub root: bool,
    pub parents: u8,
    pub segs: Vec<Seg>,
}

impl NameString {
    /// One segment, with no prefix.
    pub fn seg(seg: Seg) -> Self {
        Self {
            root: false,
            parents: 0,
            segs: vec![seg],
        }
    }

    /// From ASL text: `\_SB.PCI0`, `^^FOO`, `FOO.BAR`, `\`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut name = Self::default();
        let mut rest = text;
        if let Some(after) = rest.strip_prefix('\\') {
            name.root = true;
            rest = after;
        } else {
            while let Some(after) = rest.strip_prefix('^') {
                name.parents = name.parents.checked_add(1)?;
                rest = after;
            }
        }
        if !rest.is_empty() {
            for part in rest.split('.') {
                name.segs.push(Seg::new(part)?);
            }
        }
        Some(name)
    }

    /// The absolute path this name declares in `scope`; `None` if its `^` go above the root or
    /// the path is longer than [`MAX_PATH`].
    pub fn absolute(&self, scope: &[Seg]) -> Option<Path> {
        let keep = if self.root {
            0
        } else {
            scope.len().checked_sub(self.parents.into())?
        };
        if keep + self.segs.len() > MAX_PATH {
            return None;
        }
        let mut path = Path::with_capacity(keep + self.segs.len());
        path.extend_from_slice(&scope[..keep]);
        path.extend_from_slice(&self.segs);
        Some(path)
    }

    /// A single segment with no prefix: searched for upward.
    fn searches_upward(&self) -> bool {
        !self.root && self.parents == 0 && self.segs.len() == 1
    }
}

/// The most segments an absolute path may have. Firmware nests about ten deep; a declaration
/// deeper than this is a name that cannot be read, and a reference to one is never found. The cap
/// bounds the work of finding a name and the memory of every path kept.
pub const MAX_PATH: usize = 64;

impl fmt::Display for NameString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.root {
            f.write_str("\\")?;
        }
        for _ in 0..self.parents {
            f.write_str("^")?;
        }
        for (i, seg) in self.segs.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            write!(f, "{seg}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for NameString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

/// The place of an object's definition in a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    /// The index of the table in load order.
    pub table: u16,
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn len(&self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// An index into [`Namespace::objects`].
pub type ObjId = usize;

/// A name and the scope it was written in, to be resolved when needed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ref {
    pub scope: Path,
    pub name: NameString,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Method {
    pub argc: u8,
    pub serialized: bool,
    pub sync_level: u8,
    /// The terms of the body (after the flags), read by [`Namespace::body`].
    pub body: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// The address space (0 SystemMemory, 1 SystemIO, 2 PCI_Config, 3 EmbeddedControl …).
    pub space: u8,
    /// A constant, a name or an expression.
    pub offset: Node,
    pub length: Node,
}

/// Where a field unit's bits are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Region(Ref),
    Index { index: Ref, data: Ref },
    Bank { region: Ref, bank: Ref, value: Node },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldUnit {
    pub kind: FieldKind,
    pub bit_offset: u32,
    pub bit_width: u32,
    /// The access type (bits 3-0 of the field flags or of the last `AccessAs`).
    pub access: u8,
    /// The access attribute of the last `AccessAs`.
    pub attrib: u8,
    pub lock: bool,
    pub update: u8,
}

/// A field made by `CreateBitField` … `CreateQWordField` or `CreateField`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BufferField {
    /// The opcode that made it.
    pub op: u16,
    pub source: Node,
    pub index: Node,
    /// `CreateField`'s number of bits.
    pub width: Option<Node>,
}

/// What an object is. The ACPI object type numbers of `External` are those of `ObjectType`
/// (8 a method, 9 a mutex …).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjKind {
    /// A `Scope` that names a path without defining it (the root and the predefined scopes too).
    Scope,
    Device,
    Processor,
    PowerResource,
    ThermalZone,
    Method(Method),
    /// A `Name` and its data.
    Name(Node),
    Region(Region),
    Field(FieldUnit),
    BufferField(BufferField),
    Mutex {
        sync_level: u8,
    },
    Event,
    Alias(Ref),
    External {
        object_type: u8,
        argc: u8,
    },
    DataTableRegion,
    /// An object that the interpreter makes, not a table (`\_OSI`, `\_GL_` …).
    Predefined {
        object_type: u8,
        argc: u8,
    },
}

/// The ObjectType number of a method.
pub const METHOD_TYPE: u8 = 8;
/// A method has at most seven arguments (`Arg0`-`Arg6`).
pub const MAX_ARGS: u8 = 7;

impl ObjKind {
    /// Only names a path: another object at the same path is its definition.
    fn is_scope(&self) -> bool {
        matches!(self, Self::Scope)
    }

    fn is_external(&self) -> bool {
        matches!(self, Self::External { .. })
    }

    /// The argument count of a method. Only an `External` of type method gives one: iasl writes
    /// 0xFF as the count of the other types.
    pub fn argc(&self) -> Option<u8> {
        match self {
            Self::Method(method) => Some(method.argc),
            Self::External { object_type, argc } | Self::Predefined { object_type, argc }
                if *object_type == METHOD_TYPE && *argc <= MAX_ARGS =>
            {
                Some(*argc)
            }
            _ => None,
        }
    }

    /// The value of a `Name` whose data is an integer constant.
    pub fn constant(&self) -> Option<u64> {
        match self {
            Self::Name(data) => data.int(),
            _ => None,
        }
    }

    /// The terms a declaration holds: a `Name`'s data, a region's offset and length, a buffer
    /// field's source, index and width, a bank field's value.
    pub fn data(&self) -> Vec<&Node> {
        match self {
            Self::Name(data) => vec![data],
            Self::Region(region) => vec![&region.offset, &region.length],
            Self::BufferField(field) => {
                let mut nodes = vec![&field.source, &field.index];
                nodes.extend(&field.width);
                nodes
            }
            Self::Field(FieldUnit {
                kind: FieldKind::Bank { value, .. },
                ..
            }) => vec![value],
            _ => Vec::new(),
        }
    }

    fn data_mut(&mut self) -> Vec<&mut Node> {
        match self {
            Self::Name(data) => vec![data],
            Self::Region(region) => vec![&mut region.offset, &mut region.length],
            Self::BufferField(field) => {
                let mut nodes = vec![&mut field.source, &mut field.index];
                nodes.extend(&mut field.width);
                nodes
            }
            Self::Field(FieldUnit {
                kind: FieldKind::Bank { value, .. },
                ..
            }) => vec![value],
            _ => Vec::new(),
        }
    }
}

/// One definition (or scope, or `External`) from a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub path: Path,
    pub kind: ObjKind,
    /// `None` for what the interpreter predefines.
    pub span: Option<Span>,
    /// Inside a table-level `If`, `Else` or `While`.
    pub conditional: bool,
}

/// An object a method declares in its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub path: Path,
    pub kind: ObjKind,
    pub span: Span,
    /// Inside an `If`, `Else` or `While` of the body.
    pub conditional: bool,
}

/// What a name was found to be.
///
/// The ids are indexes that depend on the machine (the order of its tables and objects): compare
/// two machines' code by structure, never with `==` on a `Resolved` or on what holds one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// The only definition at its path, or a scope no table defines (when nothing further up
    /// defines the name either).
    Object(ObjId),
    /// Nothing but `External` at its path, and no definition further up.
    External(ObjId),
    /// One of the method's own objects ([`Body::locals`]).
    Local(usize),
    /// More than one definition at its path.
    Duplicate,
    /// Only while the declarations are read: declared later in load order. Every name a
    /// declaration keeps is resolved again once every table is read, so none stays `Forward`.
    Forward,
    Unresolved,
}

/// Why [`Namespace::definite`] refuses a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("not found")]
    Unresolved,
    #[error("defined more than once")]
    Duplicate,
    #[error("only declared External")]
    External,
    #[error("defined inside a table-level If")]
    Conditional,
    #[error("an object of the method itself")]
    Local,
    /// It, or a container above it, is only named by a `Scope` or an `External`: the
    /// interpreter would not load it.
    #[error("below a scope no table defines")]
    Undefined,
    /// Bytes between declarations could not be read, so a declaration may be missing.
    #[error("the tables could not be read whole")]
    Incomplete,
}

/// The objects a method declares in its body, found by path.
#[derive(Debug, Default)]
pub(crate) struct Locals {
    list: Vec<Local>,
    by_path: HashMap<Path, Vec<usize>>,
}

impl Locals {
    pub(crate) fn push(&mut self, local: Local) {
        self.by_path
            .entry(local.path.clone())
            .or_default()
            .push(self.list.len());
        self.list.push(local);
    }

    fn at(&self, path: &[Seg]) -> &[usize] {
        self.by_path.get(path).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn into_list(self) -> Vec<Local> {
        self.list
    }
}

/// The body of one method, read in pass 2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub terms: Vec<Node>,
    /// The objects the body declares, in order.
    pub locals: Vec<Local>,
    /// Byte ranges that could not be decoded (each is a [`parse::Kind::Err`] node too).
    pub unparsed: Vec<Span>,
}

impl Body {
    /// Every byte was decoded.
    pub fn is_complete(&self) -> bool {
        self.unparsed.is_empty()
    }
}

/// The objects the interpreter makes before any table: the root, the predefined scopes and
/// `_GL_`, `_OSI`, `_OS_`, `_REV` (ACPI 6.5 sections 5.3.1 and 5.7).
const PREDEFINED: [(&str, ObjKind); 9] = [
    ("_GPE", ObjKind::Scope),
    ("_PR_", ObjKind::Scope),
    ("_SB_", ObjKind::Scope),
    ("_SI_", ObjKind::Scope),
    ("_TZ_", ObjKind::Scope),
    (
        "_GL_",
        ObjKind::Predefined {
            object_type: 9,
            argc: 0,
        },
    ),
    (
        "_OSI",
        ObjKind::Predefined {
            object_type: METHOD_TYPE,
            argc: 1,
        },
    ),
    (
        "_OS_",
        ObjKind::Predefined {
            object_type: 2,
            argc: 0,
        },
    ),
    (
        "_REV",
        ObjKind::Predefined {
            object_type: 1,
            argc: 0,
        },
    ),
];

/// How many aliases in a row are followed.
const MAX_ALIAS_HOPS: u32 = 8;

/// Every object of every table, merged.
#[derive(Debug)]
pub struct Namespace {
    tables: Vec<Table>,
    width: IntWidth,
    limits: Limits,
    objects: Vec<Object>,
    by_path: HashMap<Path, Vec<ObjId>>,
    unparsed: Vec<Span>,
    /// The steps [`Namespace::load`] spent.
    steps: u64,
}

impl Namespace {
    /// Reads the declarations of `tables`, in load order (the DSDT first). Only a reached limit
    /// is an error; bytes that cannot be decoded are counted in [`Namespace::unparsed`].
    pub fn load(tables: Vec<Table>, limits: Limits) -> Result<Self, Error> {
        let width = tables
            .iter()
            .find(|table| table.signature() == *b"DSDT")
            .or(tables.first())
            .map_or(IntWidth::Bits64, Table::int_width);
        let budget = Budget::new(limits);
        // The first run learns the argument counts of methods declared after a call to them at
        // table level; the second reads every table again with them.
        let (first, _) = Self::declare(&tables, width, limits, &budget, None)?;
        budget.reset_objects();
        let (mut namespace, written) =
            Self::declare(&tables, width, limits, &budget, Some(&first))?;
        drop(first);
        namespace.relink(written, &budget)?;
        namespace.tables = tables;
        namespace.steps = budget.used();
        Ok(namespace)
    }

    /// Reads the declarations of every table once. Also returns the objects that hold names
    /// ([`ObjKind::data`]), with the scope they were written in.
    fn declare(
        tables: &[Table],
        width: IntWidth,
        limits: Limits,
        budget: &Budget,
        hint: Option<&Namespace>,
    ) -> Result<(Self, Vec<(ObjId, Path)>), Error> {
        let mut namespace = Self {
            tables: Vec::new(),
            width,
            limits,
            objects: Vec::new(),
            by_path: HashMap::new(),
            unparsed: Vec::new(),
            steps: 0,
        };
        namespace.add(Object {
            path: Path::new(),
            kind: ObjKind::Scope,
            span: None,
            conditional: false,
        });
        for (name, kind) in PREDEFINED {
            namespace.add(Object {
                path: vec![Seg::new(name).expect("a predefined name is a NameSeg")],
                kind,
                span: None,
                conditional: false,
            });
        }
        let mut written = Vec::new();
        for (index, table) in tables.iter().enumerate() {
            let index =
                u16::try_from(index).map_err(|_| Error::TooComplex(super::Limit::Objects))?;
            let declared =
                parse::declare_table(&mut namespace, hint, index, table.bytes(), width, budget)?;
            namespace.unparsed.extend(declared.unparsed);
            written.extend(declared.written);
        }
        Ok((namespace, written))
    }

    /// Resolves the names in what declarations hold again, now that every table is read: while
    /// they were read, a name defined further on was `Forward`, or an `External`, or an object
    /// further up than the one a later table defines.
    fn relink(&mut self, written: Vec<(ObjId, Path)>, budget: &Budget) -> Result<(), Error> {
        for (id, scope) in written {
            let mut found = Vec::new();
            let mut failed = None;
            for node in self.objects[id].kind.data() {
                node.walk(&mut |node| {
                    if let Kind::Name(name) | Kind::Call(name, _) = &node.kind
                        && failed.is_none()
                    {
                        match self.resolve_in(&scope, &name.name, None, Some(budget)) {
                            Ok((to, _)) => found.push(to),
                            Err(err) => failed = Some(err),
                        }
                    }
                });
            }
            if let Some(err) = failed {
                return Err(err);
            }
            let mut found = found.into_iter();
            for node in self.objects[id].kind.data_mut() {
                node.walk_mut(&mut |node| {
                    if let Kind::Name(name) | Kind::Call(name, _) = &mut node.kind
                        && let Some(to) = found.next()
                    {
                        name.to = to;
                    }
                });
            }
        }
        Ok(())
    }

    pub(crate) fn add(&mut self, object: Object) -> ObjId {
        let id = self.objects.len();
        self.by_path
            .entry(object.path.clone())
            .or_default()
            .push(id);
        self.objects.push(object);
        id
    }

    pub fn tables(&self) -> &[Table] {
        &self.tables
    }

    pub fn width(&self) -> IntWidth {
        self.width
    }

    pub fn objects(&self) -> &[Object] {
        &self.objects
    }

    pub fn object(&self, id: ObjId) -> &Object {
        &self.objects[id]
    }

    /// Byte ranges between declarations that could not be decoded.
    pub fn unparsed(&self) -> &[Span] {
        &self.unparsed
    }

    /// The steps the declarations took, of [`Limits::fuel`].
    pub fn steps(&self) -> u64 {
        self.steps
    }

    pub fn unparsed_bytes(&self) -> u64 {
        self.unparsed.iter().map(|span| u64::from(span.len())).sum()
    }

    /// Every object at exactly `path`, in load order.
    pub fn at(&self, path: &[Seg]) -> &[ObjId] {
        self.by_path.get(path).map_or(&[], Vec::as_slice)
    }

    /// What is at exactly `path` (no search, no alias followed).
    pub fn lookup(&self, path: &[Seg]) -> Resolved {
        match self.classify_at(path) {
            Found::Definition(id) | Found::Scope(id) => Resolved::Object(id),
            Found::External(id) => Resolved::External(id),
            Found::Duplicate => Resolved::Duplicate,
            Found::Nothing => Resolved::Unresolved,
        }
    }

    fn classify_at(&self, path: &[Seg]) -> Found {
        classify(self.at(path).iter().map(|id| {
            let object = &self.objects[*id];
            (*id, &object.kind, object.span.is_none())
        }))
    }

    /// What an absolute name in ASL text (`\_SB.PCI0.EC0`) is.
    pub fn find(&self, text: &str) -> Resolved {
        match NameString::parse(text) {
            Some(name) if name.root => self.resolve(&[], &name),
            _ => Resolved::Unresolved,
        }
    }

    /// What `name`, written in `scope`, refers to (aliases followed).
    pub fn resolve(&self, scope: &[Seg], name: &NameString) -> Resolved {
        // Without a budget the search cannot fail.
        self.resolve_in(scope, name, None, None)
            .map_or(Resolved::Unresolved, |(found, _)| found)
    }

    /// [`Namespace::resolve`] with a method's own objects first, spending `budget`; also gives
    /// the argument count if the name is a method.
    pub(crate) fn resolve_in(
        &self,
        scope: &[Seg],
        name: &NameString,
        locals: Option<&Locals>,
        budget: Option<&Budget>,
    ) -> Result<(Resolved, Option<u8>), Error> {
        let mut found = self.search(scope, name, locals, budget)?;
        for _ in 0..MAX_ALIAS_HOPS {
            let (Resolved::Object(id), _) = found else {
                return Ok(found);
            };
            let ObjKind::Alias(target) = &self.objects[id].kind else {
                return Ok(found);
            };
            found = self.search(&target.scope, &target.name, None, budget)?;
        }
        match found {
            (Resolved::Object(id), _) if matches!(self.objects[id].kind, ObjKind::Alias(_)) => {
                Ok((Resolved::Unresolved, None))
            }
            found => Ok(found),
        }
    }

    /// One search for a name, aliases not followed. The candidate paths are made in one buffer,
    /// from the nearest scope up.
    fn search(
        &self,
        scope: &[Seg],
        name: &NameString,
        locals: Option<&Locals>,
        budget: Option<&Budget>,
    ) -> Result<(Resolved, Option<u8>), Error> {
        let upward = name.searches_upward();
        let mut path = if upward {
            // Nothing is deeper than MAX_PATH, so the search may start below it.
            let mut path = scope[..scope.len().min(MAX_PATH - 1)].to_vec();
            path.push(name.segs[0]);
            path
        } else {
            match name.absolute(scope) {
                Some(path) => path,
                None => return Ok((Resolved::Unresolved, None)),
            }
        };
        // What only an External or a table's Scope names: the answer if nothing further up
        // defines the name.
        let mut named = None;
        loop {
            spend(budget, path.len() + 1)?;
            if let Some(locals) = locals {
                let ids = locals.at(&path);
                spend(budget, ids.len())?;
                match classify(ids.iter().map(|i| (*i, &locals.list[*i].kind, false))) {
                    Found::Definition(i) => {
                        return Ok((Resolved::Local(i), locals.list[i].kind.argc()));
                    }
                    Found::External(i) => {
                        named.get_or_insert((Resolved::Local(i), locals.list[i].kind.argc()));
                    }
                    Found::Duplicate => {
                        let kinds = ids.iter().map(|i| &locals.list[*i].kind);
                        return Ok((Resolved::Duplicate, shared_argc(kinds)));
                    }
                    Found::Scope(_) | Found::Nothing => {}
                }
            }
            let ids = self.at(&path);
            spend(budget, ids.len())?;
            match self.classify_at(&path) {
                Found::Definition(id) => {
                    return Ok((Resolved::Object(id), self.objects[id].kind.argc()));
                }
                Found::External(id) => {
                    named.get_or_insert((Resolved::External(id), self.objects[id].kind.argc()));
                }
                Found::Scope(id) => {
                    named.get_or_insert((Resolved::Object(id), None));
                }
                Found::Duplicate => {
                    let kinds = ids.iter().map(|id| &self.objects[*id].kind);
                    return Ok((Resolved::Duplicate, shared_argc(kinds)));
                }
                Found::Nothing => {}
            }
            if !upward || path.len() == 1 {
                break;
            }
            path.truncate(path.len() - 2);
            path.push(name.segs[0]);
        }
        Ok(named.unwrap_or((Resolved::Unresolved, None)))
    }

    /// The object a name refers to, if nothing makes it uncertain: it is defined once, by a
    /// table (or by the interpreter); neither it nor a container above it is conditional or
    /// only named by a `Scope` or an `External`; and every byte between declarations was read.
    pub fn definite(&self, resolved: Resolved) -> Result<ObjId, Refusal> {
        let id = match resolved {
            Resolved::Object(id) => id,
            Resolved::External(_) => return Err(Refusal::External),
            Resolved::Duplicate => return Err(Refusal::Duplicate),
            Resolved::Local(_) => return Err(Refusal::Local),
            Resolved::Forward | Resolved::Unresolved => return Err(Refusal::Unresolved),
        };
        if !self.unparsed.is_empty() {
            return Err(Refusal::Incomplete);
        }
        let path = &self.objects[id].path;
        for keep in (0..=path.len()).rev() {
            match self.lookup(&path[..keep]) {
                Resolved::Object(above) => {
                    let above = &self.objects[above];
                    if above.conditional {
                        return Err(Refusal::Conditional);
                    }
                    if above.kind.is_scope() && above.span.is_some() {
                        return Err(Refusal::Undefined);
                    }
                }
                Resolved::External(_) | Resolved::Unresolved => {
                    return Err(Refusal::Undefined);
                }
                Resolved::Duplicate => return Err(Refusal::Duplicate),
                Resolved::Local(_) | Resolved::Forward => {}
            }
        }
        Ok(id)
    }

    /// Reads the body of a method (pass 2).
    pub fn body(&self, method: ObjId) -> Result<Body, Error> {
        self.body_with(method, &Budget::new(self.limits))
    }

    /// [`Namespace::body`] spending a budget shared with other reads: their fuel adds up, and
    /// the objects are counted for this method alone.
    pub fn body_with(&self, method: ObjId, budget: &Budget) -> Result<Body, Error> {
        budget.reset_objects();
        let object = self.objects.get(method).ok_or(Error::NoBody)?;
        let ObjKind::Method(info) = &object.kind else {
            return Err(Error::NoBody);
        };
        let table = self
            .tables
            .get(usize::from(info.body.table))
            .ok_or(Error::NoBody)?;
        let parsed = parse::body(self, table.bytes(), info.body, object.path.clone(), budget)?;
        Ok(Body {
            terms: parsed.terms,
            locals: parsed.locals,
            unparsed: parsed.unparsed,
        })
    }

    /// Every term of a table, method bodies included, as one body in the root scope: for tests
    /// and maintainers' tools. The table's scopes add to the nesting of the terms in them, so a
    /// table can reach [`Limits::depth`] here where each of its method bodies alone does not.
    pub fn tree(&self, table: usize) -> Result<Body, Error> {
        let bytes = self.tables.get(table).ok_or(Error::NoBody)?.bytes();
        let span = Span {
            table: u16::try_from(table).map_err(|_| Error::NoBody)?,
            start: super::table::HEADER_LEN as u32,
            end: bytes.len() as u32,
        };
        let parsed = parse::body(self, bytes, span, Path::new(), &Budget::new(self.limits))?;
        Ok(Body {
            terms: parsed.terms,
            locals: parsed.locals,
            unparsed: parsed.unparsed,
        })
    }
}

/// What the objects at one path amount to.
enum Found {
    Definition(usize),
    Scope(usize),
    External(usize),
    Duplicate,
    Nothing,
}

/// What the objects at one path amount to: each with its id, its kind and whether the
/// interpreter makes it. A predefined scope (`\_SB_`, `\_GPE` …) is a definition that a table's
/// `External` or `Scope` on it does not hide, and that a table's own definition replaces.
fn classify<'k>(objects: impl Iterator<Item = (usize, &'k ObjKind, bool)>) -> Found {
    let mut definitions = 0;
    let (mut definition, mut predefined, mut external, mut scope) = (None, None, None, None);
    for (id, kind, by_interpreter) in objects {
        if kind.is_scope() && by_interpreter {
            predefined.get_or_insert(id);
        } else if kind.is_scope() {
            scope.get_or_insert(id);
        } else if kind.is_external() {
            external.get_or_insert(id);
        } else {
            definitions += 1;
            definition.get_or_insert(id);
        }
    }
    if definitions > 1 {
        return Found::Duplicate;
    }
    match (definition.or(predefined), external, scope) {
        (Some(id), _, _) => Found::Definition(id),
        (None, Some(id), _) => Found::External(id),
        (None, None, Some(id)) => Found::Scope(id),
        (None, None, None) => Found::Nothing,
    }
}

/// The argument count of a name defined more than once, when every definition is a method with
/// the same count: a call to it still reads its arguments, though nothing relies on it.
fn shared_argc<'k>(kinds: impl Iterator<Item = &'k ObjKind>) -> Option<u8> {
    let mut argc = None;
    for kind in kinds.filter(|kind| !kind.is_scope() && !kind.is_external()) {
        let ObjKind::Method(method) = kind else {
            return None;
        };
        if *argc.get_or_insert(method.argc) != method.argc {
            return None;
        }
    }
    argc
}

/// Spends `steps` of `budget`, if there is one.
fn spend(budget: Option<&Budget>, steps: usize) -> Result<(), Error> {
    match budget {
        Some(budget) => budget.spend(steps as u64),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aml::Limit;
    use crate::aml::asm::{self, Fld, samples};
    use crate::aml::parse::{Kind, NameRef, op};

    fn load(tables: &[Vec<u8>]) -> Namespace {
        let tables = tables
            .iter()
            .map(|bytes| Table::parse(bytes.clone()).expect("a table"))
            .collect();
        Namespace::load(tables, Limits::DEFAULT).expect("within the limits")
    }

    fn id(ns: &Namespace, path: &str) -> ObjId {
        match ns.find(path) {
            Resolved::Object(id) => id,
            other => panic!("{path}: {other:?}"),
        }
    }

    fn path(text: &str) -> Path {
        NameString::parse(text).unwrap().segs
    }

    /// Every name the terms refer to, with what it was found to be, in order.
    fn references(body: &Body) -> Vec<(String, Resolved, Option<usize>)> {
        let mut found = Vec::new();
        for term in &body.terms {
            term.walk(&mut |node| match &node.kind {
                Kind::Name(NameRef { name, to }) => found.push((name.to_string(), *to, None)),
                Kind::Call(NameRef { name, to }, args) => {
                    found.push((name.to_string(), *to, Some(args.len())))
                }
                _ => {}
            });
        }
        found
    }

    #[test]
    fn names_are_read_and_shown_as_asl_writes_them() {
        for text in ["\\", "\\_SB.PCI0", "^^FOO", "FOO.BAR._T_0", "ABCD"] {
            let name = NameString::parse(text).unwrap();
            let shown = name.to_string();
            assert_eq!(NameString::parse(&shown), Some(name), "{text}");
        }
        assert_eq!(
            NameString::parse("\\_SB.EC").unwrap().to_string(),
            "\\_SB_.EC__"
        );
        for bad in ["1ABC", "ABCDE", "A.", "\\^A", "a"] {
            assert_eq!(NameString::parse(bad), None, "{bad}");
        }
        assert_eq!(path_text(&path("\\_SB.PCI0")), "\\_SB_.PCI0");
        assert_eq!(path_text(&[]), "\\");
        let scope = path("\\_SB.DEV1.SUB1");
        assert_eq!(
            NameString::parse("^^X").unwrap().absolute(&scope),
            Some(path("\\_SB.X"))
        );
        assert_eq!(NameString::parse("^^^^X").unwrap().absolute(&scope), None);
    }

    /// The DSDT's device and the SSDT's `Scope` on it are one object; a table's definition wins
    /// over an `External`; declarations keep what they declare.
    #[test]
    fn the_tables_merge_into_one_namespace() {
        let ns = load(&samples::wmi_handler());
        assert_eq!(ns.unparsed_bytes(), 0);
        assert_eq!(ns.object(id(&ns, "\\_SB.WMI1")).kind, ObjKind::Device);
        let wmac = ns.object(id(&ns, "\\_SB.WMI1.WMAC"));
        assert_eq!(wmac.span.unwrap().table, 1);
        let hlpr = id(&ns, "\\_SB.WMI1.HLPR");
        assert_eq!(ns.object(hlpr).span.unwrap().table, 0);
        assert!(
            ns.at(&path("\\_SB.WMI1.HLPR")).len() == 2,
            "the External stays, unused"
        );
        let ObjKind::Method(wmab) = &ns.object(id(&ns, "\\_SB.WMI1.WMAB")).kind else {
            panic!("a method");
        };
        assert_eq!((wmab.argc, wmab.serialized, wmab.sync_level), (3, true, 0));
        assert_eq!(
            ns.object(id(&ns, "\\_SB.WMI1._HID")).kind.constant(),
            Some(u64::from(asm::eisa_id("PNP0C14")))
        );
        assert_eq!(asm::eisa_id("PNP0C14"), 0x140C_D041);
        let ObjKind::Region(region) = &ns.object(id(&ns, "\\_SB.PCI0.LPC0.EC0.ERAM")).kind else {
            panic!("a region");
        };
        assert_eq!(
            (region.space, region.offset.int(), region.length.int()),
            (3, Some(0), Some(0xFF))
        );
        assert_eq!(
            ns.object(id(&ns, "\\_SB.PCI0.LPC0.EC0.ECMX")).kind,
            ObjKind::Mutex { sync_level: 0 }
        );
        let unit = |name: &str| match &ns.object(id(&ns, name)).kind {
            ObjKind::Field(unit) => unit.clone(),
            other => panic!("{name}: {other:?}"),
        };
        let tmp1 = unit("\\_SB.PCI0.LPC0.EC0.TMP1");
        assert_eq!((tmp1.bit_offset, tmp1.bit_width), (0x30 * 8, 8));
        let FieldKind::Region(region) = &tmp1.kind else {
            panic!("a field of a region");
        };
        assert_eq!(
            ns.resolve(&region.scope, &region.name),
            ns.find("\\_SB.PCI0.LPC0.EC0.ERAM")
        );
        assert_eq!(unit("\\_SB.PCI0.LPC0.EC0.SPD2").bit_offset, 0x21 * 8);

        // The SSDT's method calls the DSDT's helper with the one argument it declares.
        let body = ns.body(id(&ns, "\\_SB.WMI1.WMAC")).unwrap();
        assert_eq!(
            references(&body),
            [("HLPR".into(), Resolved::Object(hlpr), Some(1))]
        );
    }

    #[test]
    fn field_units_get_their_bit_offsets_and_access() {
        let ns = load(&[samples::every_opcode()]);
        let unit = |name: &str| match &ns.object(id(&ns, name)).kind {
            ObjKind::Field(unit) => unit.clone(),
            other => panic!("{name}: {other:?}"),
        };
        let at = |name: &str| {
            let unit = unit(&format!("\\_SB.PCI0.LPC0.{name}"));
            (
                unit.bit_offset,
                unit.bit_width,
                unit.access,
                unit.attrib,
                unit.lock,
            )
        };
        assert_eq!(at("FAN1"), (0x80, 8, 1, 0, true));
        assert_eq!(at("FAN2"), (0x88, 16, 1, 0, true));
        assert_eq!(at("BIT1"), (0x9B, 1, 2, 0, true));
        assert_eq!(at("LONG"), (0x9C, 300, 1, 0x0B, true));
        assert!(matches!(
            unit("\\_SB.PCI0.LPC0.IXF0").kind,
            FieldKind::Index { .. }
        ));
        let FieldKind::Bank { value, .. } = unit("\\_SB.PCI0.LPC0.BKF0").kind else {
            panic!("a bank field");
        };
        assert_eq!(value.int(), Some(2));
        let ObjKind::BufferField(field) = &ns.object(id(&ns, "\\NBF2")).kind else {
            panic!("a buffer field");
        };
        assert_eq!(
            (field.op, field.width.as_ref().and_then(Node::int)),
            (op::CREATE_FIELD, Some(8))
        );
        assert_eq!(ns.object(id(&ns, "\\_PR.CPU0")).kind, ObjKind::Processor);
        assert_eq!(
            ns.object(id(&ns, "\\_SB.PWR0")).kind,
            ObjKind::PowerResource
        );
        assert_eq!(ns.object(id(&ns, "\\_SB.TZ00")).kind, ObjKind::ThermalZone);
        assert_eq!(ns.object(id(&ns, "\\DTR0")).kind, ObjKind::DataTableRegion);
        assert_eq!(ns.object(id(&ns, "\\NONS")).kind.constant(), Some(u64::MAX));
        assert_eq!(ns.object(id(&ns, "\\ROOT")).kind.constant(), Some(1));
        // An alias is followed to what it names.
        assert_eq!(ns.find("\\NALS"), ns.find("\\NINT"));
    }

    /// `\`, `^`, the search upward for one segment, none for several, the method's own names
    /// first, and the nearest of two methods of the same name.
    #[test]
    fn names_are_found_by_the_acpi_rules() {
        let bytes = asm::table(
            "DSDT",
            2,
            "RESOLVE",
            &[asm::scope(
                "\\_SB",
                &[
                    asm::name("TOPN", asm::one()),
                    asm::method("HELP", 1, false, 0, &[asm::ret(asm::arg(0))]),
                    asm::device(
                        "DEV1",
                        &[
                            asm::name("VALU", asm::one()),
                            asm::method("HELP", 2, false, 0, &[asm::ret(asm::arg(1))]),
                            asm::device(
                                "SUB1",
                                &[
                                    asm::name("VALU", asm::byte(2)),
                                    asm::method(
                                        "MTHD",
                                        0,
                                        true,
                                        0,
                                        &[
                                            asm::name("LOCN", asm::byte(5)),
                                            asm::store(asm::path("VALU"), asm::local(0)),
                                            asm::store(asm::path("^VALU"), asm::local(0)),
                                            asm::store(asm::path("^^VALU"), asm::local(0)),
                                            asm::store(asm::path("\\_SB.TOPN"), asm::local(0)),
                                            asm::store(asm::path("TOPN"), asm::local(0)),
                                            asm::store(asm::path("SUB1.VALU"), asm::local(0)),
                                            asm::store(asm::path("^^SUB1.VALU"), asm::local(0)),
                                            asm::store(asm::path("LOCN"), asm::local(0)),
                                            asm::store(
                                                asm::call("HELP", &[asm::one(), asm::zero()]),
                                                asm::local(0),
                                            ),
                                            asm::store(
                                                asm::call("_OSI", &[asm::string("Linux")]),
                                                asm::local(0),
                                            ),
                                        ],
                                    ),
                                ],
                            ),
                        ],
                    ),
                    asm::device(
                        "DEV2",
                        &[asm::method(
                            "CALL",
                            0,
                            false,
                            0,
                            &[asm::ret(asm::call("HELP", &[asm::local(0)]))],
                        )],
                    ),
                ],
            )],
        );
        let ns = load(&[bytes]);
        let body = ns.body(id(&ns, "\\_SB.DEV1.SUB1.MTHD")).unwrap();
        assert!(body.is_complete());
        assert_eq!(body.locals.len(), 1);
        assert_eq!(body.locals[0].path, path("\\_SB.DEV1.SUB1.MTHD.LOCN"));
        let object = |text| Resolved::Object(id(&ns, text));
        assert_eq!(
            references(&body),
            [
                ("VALU".into(), object("\\_SB.DEV1.SUB1.VALU"), None),
                ("^VALU".into(), object("\\_SB.DEV1.SUB1.VALU"), None),
                ("^^VALU".into(), object("\\_SB.DEV1.VALU"), None),
                ("\\_SB_.TOPN".into(), object("\\_SB.TOPN"), None),
                ("TOPN".into(), object("\\_SB.TOPN"), None),
                ("SUB1.VALU".into(), Resolved::Unresolved, None),
                ("^^SUB1.VALU".into(), object("\\_SB.DEV1.SUB1.VALU"), None),
                ("LOCN".into(), Resolved::Local(0), None),
                ("HELP".into(), object("\\_SB.DEV1.HELP"), Some(2)),
                ("_OSI".into(), object("\\_OSI"), Some(1)),
            ]
        );
        // From the other device, the same name is the helper of `\_SB`, with one argument.
        let body = ns.body(id(&ns, "\\_SB.DEV2.CALL")).unwrap();
        assert_eq!(
            references(&body),
            [("HELP".into(), object("\\_SB.HELP"), Some(1))]
        );
    }

    /// An `External` gives a method's argument count until a table defines it; one of another
    /// type gives none (iasl writes 0xFF there).
    #[test]
    fn an_external_gives_the_argument_count_of_a_method_only() {
        let bytes = asm::table(
            "SSDT",
            2,
            "EXTERNAL",
            &[
                asm::external("\\XMTH", 8, 2),
                asm::external("\\XINT", 1, 0xFF),
                asm::method(
                    "USER",
                    0,
                    false,
                    0,
                    &[
                        asm::store(
                            asm::call("XMTH", &[asm::one(), asm::byte(2)]),
                            asm::local(0),
                        ),
                        asm::store(asm::path("XINT"), asm::local(1)),
                    ],
                ),
            ],
        );
        let ns = load(&[bytes]);
        let body = ns.body(id(&ns, "\\USER")).unwrap();
        assert!(body.is_complete());
        let Resolved::External(xmth) = ns.find("\\XMTH") else {
            panic!("only an External");
        };
        let Resolved::External(xint) = ns.find("\\XINT") else {
            panic!("only an External");
        };
        assert_eq!(
            references(&body),
            [
                ("XMTH".into(), Resolved::External(xmth), Some(2)),
                ("XINT".into(), Resolved::External(xint), None),
            ]
        );
        assert_eq!(
            ns.definite(Resolved::External(xmth)),
            Err(Refusal::External)
        );
    }

    /// The call reads as many arguments as the later method takes; once every table is read, the
    /// name kept in the region is the method.
    #[test]
    fn a_call_at_table_level_to_a_later_method_takes_its_arguments() {
        let bytes = asm::table(
            "DSDT",
            2,
            "FORWARD",
            &[
                asm::region("RG01", 0, asm::call("FWDM", &[asm::one()]), asm::byte(0x10)),
                asm::method("FWDM", 1, false, 0, &[asm::ret(asm::arg(0))]),
                asm::name("AFTR", asm::one()),
            ],
        );
        let ns = load(&[bytes]);
        assert_eq!(ns.unparsed_bytes(), 0);
        let ObjKind::Region(region) = &ns.object(id(&ns, "\\RG01")).kind else {
            panic!("a region");
        };
        let Kind::Call(callee, args) = &region.offset.kind else {
            panic!("a call: {:?}", region.offset);
        };
        assert_eq!(
            (callee.to, args.len()),
            (Resolved::Object(id(&ns, "\\FWDM")), 1)
        );
        assert!(matches!(ns.find("\\AFTR"), Resolved::Object(_)));
    }

    /// Nothing relies on a name defined twice, or inside a table-level `If`, or below one.
    #[test]
    fn conditional_and_duplicate_definitions_fail_closed() {
        let bytes = asm::table(
            "DSDT",
            2,
            "CONDITNL",
            &[
                asm::if_else(
                    asm::op(op::COND_REF_OF, &[asm::path("\\_OSI"), asm::null()]),
                    &[
                        asm::device("\\CDEV", &[asm::method("CMTH", 0, false, 0, &[])]),
                        asm::name("\\CNAM", asm::one()),
                    ],
                    &[asm::name("\\CNAM", asm::zero())],
                ),
                asm::scope("\\CDEV", &[asm::method("UNDR", 0, false, 0, &[])]),
                asm::device("\\DUP1", &[]),
                asm::device("\\DUP1", &[asm::name("KIDS", asm::one())]),
                asm::name("\\SURE", asm::one()),
                asm::alias("\\SURE", "\\ALS1"),
                asm::field("\\SURE", 0x01, &[Fld::Named("FLD1", 8)]),
            ],
        );
        let ns = load(&[bytes]);
        assert_eq!(ns.unparsed_bytes(), 0);
        let definite = |text| ns.definite(ns.find(text));
        assert_eq!(definite("\\CDEV"), Err(Refusal::Conditional));
        assert_eq!(definite("\\CDEV.CMTH"), Err(Refusal::Conditional));
        assert_eq!(definite("\\CDEV.UNDR"), Err(Refusal::Conditional));
        assert_eq!(definite("\\CNAM"), Err(Refusal::Duplicate));
        assert_eq!(ns.find("\\CNAM"), Resolved::Duplicate);
        assert_eq!(definite("\\DUP1"), Err(Refusal::Duplicate));
        assert_eq!(definite("\\DUP1.KIDS"), Err(Refusal::Duplicate));
        assert_eq!(definite("\\NOPE"), Err(Refusal::Unresolved));
        let sure = definite("\\SURE").unwrap();
        assert_eq!(definite("\\ALS1"), Ok(sure));
        assert!(definite("\\FLD1").is_ok());
        assert!(definite("\\_SB").is_ok());
        assert!(!ns.object(sure).conditional);
    }

    #[test]
    fn bytes_between_declarations_that_cannot_be_read_are_counted() {
        let bytes = asm::table(
            "DSDT",
            2,
            "SKIPPED",
            &[
                asm::scope(
                    "\\_SB",
                    &[asm::name("GOOD", asm::one()), vec![0x02, 0x03, 0x04]],
                ),
                asm::name("\\NEXT", asm::one()),
            ],
        );
        let ns = load(&[bytes]);
        assert_eq!(ns.unparsed_bytes(), 3);
        assert!(matches!(ns.find("\\_SB.GOOD"), Resolved::Object(_)));
        assert!(matches!(ns.find("\\NEXT"), Resolved::Object(_)));
        // A declaration missed there could be a nearer object of a name: nothing is relied on.
        assert_eq!(ns.definite(ns.find("\\NEXT")), Err(Refusal::Incomplete));
        assert_eq!(ns.definite(ns.find("\\_SB")), Err(Refusal::Incomplete));
    }

    /// An `External` names nothing, so the search goes on upward to the definition, which also
    /// gives the argument count; only when nothing defines the name is the `External` the answer.
    #[test]
    fn an_external_nearer_does_not_hide_a_definition_further_up() {
        let dsdt = asm::table(
            "DSDT",
            2,
            "NEARER",
            &[
                asm::region("\\RG00", 0, asm::dword(0x1000), asm::byte(0x10)),
                asm::field("\\RG00", 0x01, &[Fld::Named("FLD0", 8)]),
                asm::method("\\HLPR", 1, false, 0, &[asm::ret(asm::arg(0))]),
            ],
        );
        let ssdt = asm::table(
            "SSDT",
            2,
            "NEARER",
            &[
                asm::external("\\_SB.HLPR", 8, 1),
                asm::external("\\_SB.FLD0", 5, 0),
                asm::external("\\_SB.DEV.ARGS", 8, 2),
                asm::external("\\_SB.ONLY", 8, 1),
                asm::scope(
                    "\\_SB",
                    &[asm::device(
                        "DEV",
                        &[
                            asm::method("ARGS", 1, false, 0, &[asm::ret(asm::arg(0))]),
                            asm::method(
                                "CALR",
                                0,
                                false,
                                0,
                                &[
                                    asm::store(asm::call("HLPR", &[asm::one()]), asm::local(0)),
                                    asm::store(asm::path("FLD0"), asm::local(1)),
                                    asm::store(asm::call("ARGS", &[asm::one()]), asm::local(2)),
                                    asm::store(asm::call("ONLY", &[asm::one()]), asm::local(3)),
                                ],
                            ),
                        ],
                    )],
                ),
            ],
        );
        let ns = load(&[dsdt, ssdt]);
        let body = ns.body(id(&ns, "\\_SB.DEV.CALR")).unwrap();
        assert!(body.is_complete());
        let object = |text| Resolved::Object(id(&ns, text));
        let Resolved::External(only) = ns.find("\\_SB.ONLY") else {
            panic!("only an External");
        };
        assert_eq!(
            references(&body),
            [
                ("HLPR".into(), object("\\HLPR"), Some(1)),
                ("FLD0".into(), object("\\FLD0"), None),
                ("ARGS".into(), object("\\_SB.DEV.ARGS"), Some(1)),
                ("ONLY".into(), Resolved::External(only), Some(1)),
            ]
        );
        assert!(ns.definite(object("\\HLPR")).is_ok());
    }

    /// The nearest object wins even when it is not a method: then the name takes no arguments,
    /// though a method of that name further up would take one.
    #[test]
    fn a_nearer_name_that_is_not_a_method_takes_no_arguments() {
        let bytes = asm::table(
            "DSDT",
            2,
            "NOTMTHD",
            &[
                asm::external("\\ADBX", 8, 1),
                asm::scope(
                    "\\_SB",
                    &[
                        asm::name("ADBX", asm::buffer(&[0])),
                        asm::device(
                            "DEV",
                            &[asm::method(
                                "MTHD",
                                0,
                                false,
                                0,
                                &[asm::call("ADBX", &[asm::one()])],
                            )],
                        ),
                    ],
                ),
            ],
        );
        let ns = load(&[bytes]);
        let body = ns.body(id(&ns, "\\_SB.DEV.MTHD")).unwrap();
        assert!(body.is_complete());
        assert_eq!(body.terms.len(), 2);
        let Kind::Name(adbx) = &body.terms[0].kind else {
            panic!("a name: {:?}", body.terms[0]);
        };
        assert_eq!(adbx.to, Resolved::Object(id(&ns, "\\_SB.ADBX")));
        assert_eq!(body.terms[1].int(), Some(1));
    }

    /// Only a `Scope` or an `External` names these containers, so the interpreter loads nothing
    /// in them; a predefined scope stays defined whatever a table declares `External`.
    #[test]
    fn a_container_no_table_defines_is_refused() {
        let bytes = asm::table(
            "SSDT",
            2,
            "NOCONT",
            &[
                asm::external("\\_SB.GHST", 6, 0),
                asm::scope("\\_SB.GHST", &[asm::method("MTHD", 0, false, 0, &[])]),
                asm::scope("\\_SB.NONE", &[asm::method("MTHD", 0, false, 0, &[])]),
                asm::name("\\_SB.NOPA.KIDS", asm::one()),
                asm::external("\\_GPE", 6, 0),
                asm::scope("\\_GPE", &[asm::method("_L08", 0, false, 0, &[])]),
                asm::device("\\_SB.REAL", &[asm::method("MTHD", 0, false, 0, &[])]),
            ],
        );
        let ns = load(&[bytes]);
        assert_eq!(ns.unparsed_bytes(), 0);
        let definite = |text| ns.definite(ns.find(text));
        assert_eq!(definite("\\_SB.GHST"), Err(Refusal::External));
        assert_eq!(definite("\\_SB.GHST.MTHD"), Err(Refusal::Undefined));
        assert_eq!(definite("\\_SB.NONE"), Err(Refusal::Undefined));
        assert_eq!(definite("\\_SB.NONE.MTHD"), Err(Refusal::Undefined));
        assert_eq!(definite("\\_SB.NOPA.KIDS"), Err(Refusal::Undefined));
        let gpe = id(&ns, "\\_GPE");
        assert_eq!(ns.object(gpe).span, None, "the interpreter's own scope");
        assert_eq!(definite("\\_GPE"), Ok(gpe));
        assert!(definite("\\_GPE._L08").is_ok());
        assert!(definite("\\_SB.REAL.MTHD").is_ok());
    }

    /// While the DSDT is read, `OFST` is only an `External` and `NEAR` the root's; once the SSDT
    /// is read, they are the SSDT's objects. A name is resolved in the scope it was written in,
    /// not in the parent of what it declares.
    #[test]
    fn names_in_declarations_are_resolved_once_every_table_is_read() {
        let dsdt = asm::table(
            "DSDT",
            2,
            "RELINK",
            &[
                asm::external("\\OFST", 1, 0),
                asm::region("\\RG01", 0, asm::path("OFST"), asm::byte(0x10)),
                asm::name("\\NEAR", asm::one()),
                asm::scope(
                    "\\_SB",
                    &[asm::region("\\RG02", 0, asm::path("NEAR"), asm::byte(0x10))],
                ),
                asm::name("\\PKG0", asm::package(&[asm::path("LATR")])),
                asm::name("\\BUF0", asm::buffer(&[0, 0])),
                asm::create(
                    op::CREATE_BYTE_FIELD,
                    asm::path("BUF0"),
                    asm::path("IDX0"),
                    "\\BFLD",
                ),
            ],
        );
        let ssdt = asm::table(
            "SSDT",
            2,
            "RELINK",
            &[
                asm::name("\\OFST", asm::dword(0x1000)),
                asm::name("\\LATR", asm::one()),
                asm::name("\\IDX0", asm::one()),
                asm::name("\\_SB.NEAR", asm::byte(2)),
            ],
        );
        let ns = load(&[dsdt, ssdt]);
        assert_eq!(ns.unparsed_bytes(), 0);
        let names = |object: &str| {
            let mut found = Vec::new();
            for node in ns.object(id(&ns, object)).kind.data() {
                node.walk(&mut |node| {
                    if let Kind::Name(name) = &node.kind {
                        found.push(name.to);
                    }
                });
            }
            found
        };
        let object = |text| Resolved::Object(id(&ns, text));
        assert_eq!(names("\\RG01"), [object("\\OFST")]);
        assert_eq!(names("\\RG02"), [object("\\_SB.NEAR")]);
        assert_eq!(names("\\PKG0"), [object("\\LATR")]);
        assert_eq!(names("\\BFLD"), [object("\\BUF0"), object("\\IDX0")]);
    }

    /// Nothing relies on a method defined twice, but a call to it still reads the arguments both
    /// definitions take, so the terms after it are read as they are.
    #[test]
    fn a_call_to_a_method_defined_twice_still_reads_its_arguments() {
        let bytes = asm::table(
            "DSDT",
            2,
            "TWICE",
            &[
                asm::method("\\DUPM", 1, false, 0, &[asm::ret(asm::arg(0))]),
                asm::method("\\DUPM", 1, false, 0, &[asm::ret(asm::arg(0))]),
                asm::method("\\DIFF", 1, false, 0, &[]),
                asm::method("\\DIFF", 2, false, 0, &[]),
                asm::method(
                    "\\USER",
                    0,
                    false,
                    0,
                    &[
                        asm::store(asm::call("DUPM", &[asm::one()]), asm::local(0)),
                        asm::store(asm::path("DIFF"), asm::local(1)),
                    ],
                ),
            ],
        );
        let ns = load(&[bytes]);
        let body = ns.body(id(&ns, "\\USER")).unwrap();
        assert!(body.is_complete());
        assert_eq!(
            references(&body),
            [
                ("DUPM".into(), Resolved::Duplicate, Some(1)),
                ("DIFF".into(), Resolved::Duplicate, None),
            ]
        );
    }

    #[test]
    fn paths_longer_than_the_cap_are_neither_declared_nor_found() {
        let segs = |count: usize| vec!["AAAA"; count].join(".");
        let longest = format!("\\{}", segs(MAX_PATH - 1));
        let bytes = asm::table(
            "DSDT",
            2,
            "LONG",
            &[
                asm::scope(&longest, &[asm::name("LAST", asm::one())]),
                asm::method(
                    "\\USER",
                    0,
                    false,
                    0,
                    &[asm::store(asm::path(&segs(255)), asm::local(0))],
                ),
                asm::scope(&segs(255), &[asm::name("DEEP", asm::one())]),
            ],
        );
        let ns = load(&[bytes]);
        assert!(matches!(
            ns.find(&format!("{longest}.LAST")),
            Resolved::Object(_)
        ));
        assert!(ns.unparsed_bytes() > 0, "the over-long scope is not read");
        let body = ns.body(id(&ns, "\\USER")).unwrap();
        assert!(matches!(
            references(&body)[..],
            [(_, Resolved::Unresolved, None)]
        ));
    }

    /// Each reference searches every scope from the method's up to the root, and pays a step for
    /// every segment and object it looks at: a body of many references in a deep scope runs out
    /// of fuel rather than running long.
    #[test]
    fn finding_names_costs_fuel() {
        let deep = format!("\\{}", vec!["AAAA"; MAX_PATH - 2].join("."));
        let mut terms: Vec<Vec<u8>> = (0..500)
            .map(|i| asm::name(&format!("L{i:03}"), asm::zero()))
            .collect();
        terms.extend((0..1000).map(|_| asm::path("NOPE")));
        let bytes = asm::table(
            "DSDT",
            2,
            "FUEL",
            &[asm::scope(
                &deep,
                &[asm::method("MTHD", 0, false, 0, &terms)],
            )],
        );
        let ns = load(&[bytes]);
        let method = id(&ns, &format!("{deep}.MTHD"));
        let budget = Budget::new(Limits::DEFAULT);
        let body = ns.body_with(method, &budget).unwrap();
        assert_eq!(body.locals.len(), 500);
        // 64 candidate paths of 32 segments on average, for each of the 1000 references.
        assert!(budget.used() > 1000 * 64 * 32, "{}", budget.used());
        let short = Budget::new(Limits {
            fuel: budget.used() - 1,
            ..Limits::DEFAULT
        });
        assert_eq!(
            ns.body_with(method, &short).unwrap_err(),
            Error::TooComplex(Limit::Fuel)
        );
    }
}
