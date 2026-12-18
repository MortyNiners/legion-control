//! A small AML assembler, for the tests only: it writes synthetic tables from made-up names, so
//! that no firmware's bytes are needed (and none is in the repository). Written from the same
//! grammar as [`super::parse`]; [`encode`] writes back any tree the parser reads, so every
//! construct the parser handles can be produced.
//!
//! Each function returns the bytes of one term; terms are put together by passing them on.
//! Names are given as ASL text (`\_SB.PCI0`, `^FOO`, `FOO`); a bad name panics, as a mistake in a
//! test should.

use super::namespace::{NameString, Seg};
use super::parse::{Connection, FieldElement, IntEnc, Kind, Node, Operand, op};
use super::table::{HEADER_LEN, checksum};

pub type Aml = Vec<u8>;

/// The bytes of several terms, one after the other.
pub fn cat(terms: &[Aml]) -> Aml {
    terms.concat()
}

/// The opcode bytes of `code` (extended opcodes with their prefix).
pub fn opcode(code: u16) -> Aml {
    if code > 0xFF {
        vec![(code >> 8) as u8, code as u8]
    } else {
        vec![code as u8]
    }
}

/// `value` in exactly `count` PkgLength bytes.
fn pkg_bytes(value: u32, count: usize) -> Aml {
    if count == 1 {
        return vec![value as u8 & 0x3F];
    }
    let mut bytes = vec![((count as u8 - 1) << 6) | (value as u8 & 0x0F)];
    for i in 0..count - 1 {
        bytes.push((value >> (4 + 8 * i)) as u8);
    }
    bytes
}

/// The largest value of a PkgLength of `count` bytes, plus one.
fn pkg_limit(count: usize) -> u64 {
    if count == 1 {
        64
    } else {
        1 << (4 + 8 * (count - 1))
    }
}

/// The PkgLength of a package whose contents (after it) are `contents` bytes long, in as few
/// bytes as it fits.
pub fn pkg_length(contents: usize) -> Aml {
    let count = pkg_length_size(contents);
    pkg_bytes((contents + count) as u32, count)
}

/// How many bytes [`pkg_length`] takes.
pub fn pkg_length_size(contents: usize) -> usize {
    (1..=4)
        .find(|count| ((contents + count) as u64) < pkg_limit(*count))
        .expect("a package below 256 MiB")
}

/// A PkgLength that holds a plain value (the bits of a field), in as few bytes as it fits.
pub fn pkg_value(value: u32) -> Aml {
    let count = (1..=4)
        .find(|count| u64::from(value) < pkg_limit(*count))
        .expect("a value below 2^28");
    pkg_bytes(value, count)
}

/// `lead` (an opcode), a PkgLength, then `contents`.
pub fn pkg(code: u16, contents: Aml) -> Aml {
    cat(&[opcode(code), pkg_length(contents.len()), contents])
}

pub fn seg(text: &str) -> Seg {
    Seg::new(text).unwrap_or_else(|| panic!("{text:?} is not a NameSeg"))
}

/// A NameString from ASL text (an empty text is the NullName).
pub fn name_string(text: &str) -> Aml {
    encode_name(&NameString::parse(text).unwrap_or_else(|| panic!("{text:?} is not a name")))
}

pub fn encode_name(name: &NameString) -> Aml {
    let mut bytes = Vec::new();
    if name.root {
        bytes.push(b'\\');
    }
    bytes.extend(std::iter::repeat_n(b'^', name.parents.into()));
    match name.segs.len() {
        0 => bytes.push(0x00),
        1 => {}
        2 => bytes.push(0x2E),
        count => bytes.extend([0x2F, count as u8]),
    }
    for seg in &name.segs {
        bytes.extend(seg.0);
    }
    bytes
}

// Data.

pub fn zero() -> Aml {
    vec![0x00]
}

pub fn one() -> Aml {
    vec![0x01]
}

pub fn ones() -> Aml {
    vec![0xFF]
}

pub fn byte(value: u8) -> Aml {
    vec![0x0A, value]
}

pub fn word(value: u16) -> Aml {
    cat(&[vec![0x0B], value.to_le_bytes().to_vec()])
}

pub fn dword(value: u32) -> Aml {
    cat(&[vec![0x0C], value.to_le_bytes().to_vec()])
}

pub fn qword(value: u64) -> Aml {
    cat(&[vec![0x0E], value.to_le_bytes().to_vec()])
}

/// An integer in its shortest form, as iasl writes it.
pub fn int(value: u64) -> Aml {
    match value {
        0 => zero(),
        1 => one(),
        2..=0xFF => byte(value as u8),
        0x100..=0xFFFF => word(value as u16),
        0x1_0000..=0xFFFF_FFFF => dword(value as u32),
        _ => qword(value),
    }
}

pub fn string(text: &str) -> Aml {
    cat(&[vec![0x0D], text.as_bytes().to_vec(), vec![0x00]])
}

pub fn local(index: u8) -> Aml {
    assert!(index < 8);
    vec![0x60 + index]
}

pub fn arg(index: u8) -> Aml {
    assert!(index < 7);
    vec![0x68 + index]
}

pub fn debug() -> Aml {
    opcode(op::DEBUG)
}

pub fn revision() -> Aml {
    opcode(op::REVISION)
}

/// No target.
pub fn null() -> Aml {
    vec![0x00]
}

/// A name as a term (a call if it is a method with no arguments) or as a reference.
pub fn path(text: &str) -> Aml {
    name_string(text)
}

/// `Buffer () { bytes }`.
pub fn buffer(bytes: &[u8]) -> Aml {
    buffer_sized(int(bytes.len() as u64), bytes)
}

/// `Buffer (size) { bytes }` with a size of any term.
pub fn buffer_sized(size: Aml, bytes: &[u8]) -> Aml {
    pkg(op::BUFFER, cat(&[size, bytes.to_vec()]))
}

pub fn package(elements: &[Aml]) -> Aml {
    pkg(
        op::PACKAGE,
        cat(&[vec![elements.len() as u8], cat(elements)]),
    )
}

pub fn var_package(count: Aml, elements: &[Aml]) -> Aml {
    pkg(op::VAR_PACKAGE, cat(&[count, cat(elements)]))
}

/// The EISA id ASL's `EisaId ("PNP0C14")` makes.
pub fn eisa_id(id: &str) -> u32 {
    let b = id.as_bytes();
    assert_eq!(b.len(), 7, "{id:?}");
    let letter = |c: u8| u32::from(c - b'@') & 0x1F;
    let hex = |c: u8| (c as char).to_digit(16).expect("a hex digit");
    let value = (letter(b[0]) << 26)
        | (letter(b[1]) << 21)
        | (letter(b[2]) << 16)
        | (hex(b[3]) << 12)
        | (hex(b[4]) << 8)
        | (hex(b[5]) << 4)
        | hex(b[6]);
    value.swap_bytes()
}

// Namespace.

pub fn scope(path: &str, body: &[Aml]) -> Aml {
    pkg(op::SCOPE, cat(&[name_string(path), cat(body)]))
}

pub fn device(path: &str, body: &[Aml]) -> Aml {
    pkg(op::DEVICE, cat(&[name_string(path), cat(body)]))
}

pub fn thermal_zone(path: &str, body: &[Aml]) -> Aml {
    pkg(op::THERMAL_ZONE, cat(&[name_string(path), cat(body)]))
}

pub fn processor(path: &str, id: u8, pblk: u32, pblk_len: u8, body: &[Aml]) -> Aml {
    pkg(
        op::PROCESSOR,
        cat(&[
            name_string(path),
            vec![id],
            pblk.to_le_bytes().to_vec(),
            vec![pblk_len],
            cat(body),
        ]),
    )
}

pub fn power_resource(path: &str, level: u8, order: u16, body: &[Aml]) -> Aml {
    pkg(
        op::POWER_RES,
        cat(&[
            name_string(path),
            vec![level],
            order.to_le_bytes().to_vec(),
            cat(body),
        ]),
    )
}

pub fn method(path: &str, argc: u8, serialized: bool, sync_level: u8, body: &[Aml]) -> Aml {
    assert!(argc < 8 && sync_level < 16);
    let flags = argc | if serialized { 0x08 } else { 0 } | sync_level << 4;
    pkg(
        op::METHOD,
        cat(&[name_string(path), vec![flags], cat(body)]),
    )
}

pub fn name(path: &str, data: Aml) -> Aml {
    cat(&[opcode(op::NAME), name_string(path), data])
}

pub fn alias(source: &str, alias: &str) -> Aml {
    cat(&[opcode(op::ALIAS), name_string(source), name_string(alias)])
}

/// `External (path, type, argc)`, the type an ObjectType number (8 a method).
pub fn external(path: &str, object_type: u8, argc: u8) -> Aml {
    cat(&[
        opcode(op::EXTERNAL),
        name_string(path),
        vec![object_type, argc],
    ])
}

pub fn mutex(path: &str, sync_level: u8) -> Aml {
    cat(&[opcode(op::MUTEX), name_string(path), vec![sync_level]])
}

pub fn event(path: &str) -> Aml {
    cat(&[opcode(op::EVENT), name_string(path)])
}

/// `OperationRegion (path, space, offset, length)`.
pub fn region(path: &str, space: u8, offset: Aml, length: Aml) -> Aml {
    cat(&[
        opcode(op::OP_REGION),
        name_string(path),
        vec![space],
        offset,
        length,
    ])
}

pub fn data_region(path: &str, signature: Aml, oem_id: Aml, oem_table_id: Aml) -> Aml {
    cat(&[
        opcode(op::DATA_REGION),
        name_string(path),
        signature,
        oem_id,
        oem_table_id,
    ])
}

/// `CreateBitField` … `CreateQWordField` (by their opcode).
pub fn create(code: u16, source: Aml, index: Aml, path: &str) -> Aml {
    cat(&[opcode(code), source, index, name_string(path)])
}

pub fn create_field(source: Aml, bit_index: Aml, bits: Aml, path: &str) -> Aml {
    cat(&[
        opcode(op::CREATE_FIELD),
        source,
        bit_index,
        bits,
        name_string(path),
    ])
}

/// One element of a field list, as ASL writes it.
#[derive(Clone, Debug)]
pub enum Fld {
    /// A unit of this many bits.
    Named(&'static str, u32),
    /// Bits skipped.
    Reserved(u32),
    /// `Offset (n)`: skips to byte `n`.
    Offset(u32),
    /// `AccessAs (type, attribute)`.
    Access(u8, u8),
    ExtendedAccess(u8, u8, u8),
    /// `Connection (…)`: a name string or a buffer, already encoded.
    Connect(Aml),
}

fn field_list(elements: &[Fld]) -> Aml {
    let mut bytes = Vec::new();
    let mut bits: u32 = 0;
    for element in elements {
        match element {
            Fld::Named(name, width) => {
                bytes.extend(seg(name).0);
                bytes.extend(pkg_value(*width));
                bits += width;
            }
            Fld::Reserved(width) => {
                bytes.push(0x00);
                bytes.extend(pkg_value(*width));
                bits += width;
            }
            Fld::Offset(byte) => {
                let skip = (byte * 8).checked_sub(bits).expect("an offset further on");
                bytes.push(0x00);
                bytes.extend(pkg_value(skip));
                bits = byte * 8;
            }
            Fld::Access(kind, attrib) => bytes.extend([0x01, *kind, *attrib]),
            Fld::ExtendedAccess(kind, attrib, length) => {
                bytes.extend([0x03, *kind, *attrib, *length]);
            }
            Fld::Connect(to) => {
                bytes.push(0x02);
                bytes.extend(to);
            }
        }
    }
    bytes
}

/// `Field (region, flags) { elements }`; flags as the byte (access type, lock rule, update rule).
pub fn field(region: &str, flags: u8, elements: &[Fld]) -> Aml {
    pkg(
        op::FIELD,
        cat(&[name_string(region), vec![flags], field_list(elements)]),
    )
}

pub fn index_field(index: &str, data: &str, flags: u8, elements: &[Fld]) -> Aml {
    pkg(
        op::INDEX_FIELD,
        cat(&[
            name_string(index),
            name_string(data),
            vec![flags],
            field_list(elements),
        ]),
    )
}

pub fn bank_field(region: &str, bank: &str, value: Aml, flags: u8, elements: &[Fld]) -> Aml {
    pkg(
        op::BANK_FIELD,
        cat(&[
            name_string(region),
            name_string(bank),
            value,
            vec![flags],
            field_list(elements),
        ]),
    )
}

// Statements and expressions.

/// Any opcode without a package: its bytes, then its operands as given.
pub fn op(code: u16, operands: &[Aml]) -> Aml {
    cat(&[opcode(code), cat(operands)])
}

/// A call of the method at `path`.
pub fn call(path: &str, args: &[Aml]) -> Aml {
    cat(&[name_string(path), cat(args)])
}

pub fn if_(predicate: Aml, then: &[Aml]) -> Aml {
    pkg(op::IF, cat(&[predicate, cat(then)]))
}

/// `If (predicate) { then } Else { otherwise }`. An `ElseIf` is an `If` alone in `otherwise`.
pub fn if_else(predicate: Aml, then: &[Aml], otherwise: &[Aml]) -> Aml {
    cat(&[if_(predicate, then), pkg(op::ELSE, cat(otherwise))])
}

pub fn while_(predicate: Aml, body: &[Aml]) -> Aml {
    pkg(op::WHILE, cat(&[predicate, cat(body)]))
}

pub fn store(value: Aml, target: Aml) -> Aml {
    op(op::STORE, &[value, target])
}

pub fn ret(value: Aml) -> Aml {
    op(op::RETURN, &[value])
}

pub fn equal(a: Aml, b: Aml) -> Aml {
    op(op::LEQUAL, &[a, b])
}

pub fn not_equal(a: Aml, b: Aml) -> Aml {
    op(op::LNOT, &[equal(a, b)])
}

pub fn to_integer(value: Aml) -> Aml {
    op(op::TO_INTEGER, &[value, null()])
}

pub fn acquire(mutex: &str, timeout: u16) -> Aml {
    cat(&[
        opcode(op::ACQUIRE),
        name_string(mutex),
        timeout.to_le_bytes().to_vec(),
    ])
}

pub fn release(mutex: &str) -> Aml {
    op(op::RELEASE, &[name_string(mutex)])
}

pub fn notify(object: &str, value: Aml) -> Aml {
    op(op::NOTIFY, &[name_string(object), value])
}

pub fn break_() -> Aml {
    opcode(op::BREAK)
}

/// The value of one `Case` of [`switch`].
#[derive(Clone, Debug)]
pub enum Case {
    /// `Case (constant)`.
    Value(Aml),
    /// `Case (Package () { constants })`.
    Any(Vec<Aml>),
}

/// `Switch (value) { Case … Default … }` as iasl expands it: a method-local `Name (temp, Zero)`,
/// which iasl puts at the start of the method, and
/// `While (One) { temp = value; If (temp == c1) {…} Else { If … Else { default } } Break }`, where
/// a package case is `Match (Package () {…}, MEQ, temp, MTR, Zero, Zero) != Ones`. Returns the
/// declaration and the loop.
pub fn switch(
    temp: &str,
    value: Aml,
    cases: &[(Case, Vec<Aml>)],
    default: Option<&[Aml]>,
) -> (Aml, Aml) {
    let declaration = name(temp, zero());
    let mut chain: Option<Aml> = default.map(cat);
    for (case, body) in cases.iter().rev() {
        let test = match case {
            Case::Value(constant) => equal(path(temp), constant.clone()),
            Case::Any(constants) => not_equal(
                op(
                    op::MATCH,
                    &[
                        package(constants),
                        vec![1],
                        path(temp),
                        vec![0],
                        zero(),
                        zero(),
                    ],
                ),
                ones(),
            ),
        };
        chain = Some(match chain {
            Some(otherwise) => if_else(test, body, &[otherwise]),
            None => if_(test, body),
        });
    }
    let mut body = vec![store(value, path(temp))];
    body.extend(chain);
    body.push(break_());
    (declaration, while_(one(), &body))
}

// Tables.

/// The fields of a table header; the length and the checksum are computed.
#[derive(Clone, Debug)]
pub struct Header {
    pub signature: [u8; 4],
    pub revision: u8,
    pub oem_id: [u8; 6],
    pub oem_table_id: [u8; 8],
    pub oem_revision: u32,
    pub creator_id: [u8; 4],
    pub creator_revision: u32,
}

impl Header {
    /// A header with made-up OEM fields.
    pub fn new(signature: &str, revision: u8, oem_table_id: &str) -> Self {
        let mut table_id = [b' '; 8];
        table_id[..oem_table_id.len()].copy_from_slice(oem_table_id.as_bytes());
        Self {
            signature: signature
                .as_bytes()
                .try_into()
                .expect("a 4-character signature"),
            revision,
            oem_id: *b"LCTEST",
            oem_table_id: table_id,
            oem_revision: 1,
            creator_id: *b"LCAS",
            creator_revision: 1,
        }
    }
}

pub fn table_with(header: &Header, body: &[Aml]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_LEN);
    bytes.extend(header.signature);
    bytes.extend([0; 4]);
    bytes.push(header.revision);
    bytes.push(0);
    bytes.extend(header.oem_id);
    bytes.extend(header.oem_table_id);
    bytes.extend(header.oem_revision.to_le_bytes());
    bytes.extend(header.creator_id);
    bytes.extend(header.creator_revision.to_le_bytes());
    bytes.extend(cat(body));
    fix_header(&mut bytes);
    bytes
}

/// A table with made-up OEM fields.
pub fn table(signature: &str, revision: u8, oem_table_id: &str, body: &[Aml]) -> Vec<u8> {
    table_with(&Header::new(signature, revision, oem_table_id), body)
}

/// Sets the length and the checksum of a table again, after its bytes changed.
pub fn fix_header(bytes: &mut [u8]) {
    let length = bytes.len() as u32;
    bytes[4..8].copy_from_slice(&length.to_le_bytes());
    bytes[9] = 0;
    bytes[9] = 0u8.wrapping_sub(checksum(bytes));
}

// Writing back what the parser read.

/// The bytes of a parsed term, as the parser read them: integers keep their form, names their
/// prefixes, packages the shortest PkgLength.
pub fn encode(node: &Node) -> Aml {
    match &node.kind {
        Kind::Int { value, enc } => match enc {
            IntEnc::Zero => zero(),
            IntEnc::One => one(),
            IntEnc::Ones => ones(),
            IntEnc::Byte => byte(*value as u8),
            IntEnc::Word => word(*value as u16),
            IntEnc::DWord => dword(*value as u32),
            IntEnc::QWord(written) => qword(*written),
        },
        Kind::String(text) => cat(&[vec![0x0D], text.clone(), vec![0x00]]),
        Kind::Local(index) => local(*index),
        Kind::Arg(index) => arg(*index),
        Kind::Debug => debug(),
        Kind::Null => null(),
        Kind::Name(name) => encode_name(&name.name),
        Kind::Call(name, args) => cat(&[encode_name(&name.name), encode_all(args)]),
        Kind::Op(code, operands) => {
            let info = super::parse::opcode(*code).expect("a known opcode");
            let mut contents = Vec::new();
            let mut otherwise = None;
            for operand in operands {
                match operand {
                    Operand::Else(terms) => otherwise = Some(pkg(op::ELSE, encode_all(terms))),
                    operand => contents.extend(encode_operand(operand)),
                }
            }
            let mut bytes = if info.pkg {
                pkg(*code, contents)
            } else {
                cat(&[opcode(*code), contents])
            };
            bytes.extend(otherwise.unwrap_or_default());
            bytes
        }
        Kind::Err(err) => panic!("an undecoded term cannot be written back: {err}"),
    }
}

pub fn encode_all(nodes: &[Node]) -> Aml {
    nodes.iter().flat_map(encode).collect()
}

fn encode_operand(operand: &Operand) -> Aml {
    match operand {
        Operand::Node(node) => encode(node),
        Operand::Byte(value) => vec![*value],
        Operand::Word(value) => value.to_le_bytes().to_vec(),
        Operand::DWord(value) => value.to_le_bytes().to_vec(),
        Operand::Name(name) => encode_name(name),
        Operand::Bytes(bytes) => bytes.clone(),
        Operand::Terms(nodes) | Operand::Else(nodes) => encode_all(nodes),
        Operand::Fields(fields) => fields.iter().flat_map(encode_field).collect(),
    }
}

fn encode_field(field: &FieldElement) -> Aml {
    match field {
        FieldElement::Named { seg, bits } => cat(&[seg.0.to_vec(), pkg_value(*bits)]),
        FieldElement::Reserved { bits } => cat(&[vec![0x00], pkg_value(*bits)]),
        FieldElement::Access { kind, attrib } => vec![0x01, *kind, *attrib],
        FieldElement::ExtendedAccess {
            kind,
            attrib,
            length,
        } => vec![0x03, *kind, *attrib, *length],
        FieldElement::Connect(Connection::Name(name)) => {
            cat(&[vec![0x02], encode_name(&name.name)])
        }
        FieldElement::Connect(Connection::Buffer(node)) => cat(&[vec![0x02], encode(node)]),
    }
}

/// Synthetic tables shared by the tests of this module. Every name is made up.
#[cfg(test)]
pub(crate) mod samples {
    use super::*;

    /// The address spaces used below.
    pub const SYSTEM_MEMORY: u8 = 0;
    pub const SYSTEM_IO: u8 = 1;
    pub const EMBEDDED_CONTROL: u8 = 3;

    /// A DSDT that uses every opcode of [`super::super::parse::OPCODES`], every form of data
    /// and every kind of declaration, with the namespace-level ones in their usual places.
    pub fn every_opcode() -> Vec<u8> {
        let l = local;
        let handler = {
            let (temp, switch) = switch(
                "_T_0",
                to_integer(arg(1)),
                &[
                    (Case::Value(one()), vec![ret(byte(0x11))]),
                    (Case::Any(vec![byte(2), byte(3)]), vec![ret(byte(0x23))]),
                ],
                Some(&[store(zero(), l(0))]),
            );
            method(
                "HNDL",
                3,
                true,
                0,
                &[
                    temp,
                    store(arg(0), l(0)),
                    op(op::REF_OF, &[path("NINT")]),
                    store(op(op::ADD, &[l(0), one(), l(1)]), debug()),
                    op(op::CONCAT, &[string("a"), string(""), l(2)]),
                    op(op::SUBTRACT, &[l(1), one(), null()]),
                    op(op::INCREMENT, &[l(1)]),
                    op(op::DECREMENT, &[l(1)]),
                    op(op::MULTIPLY, &[l(1), byte(3), l(3)]),
                    op(op::DIVIDE, &[l(3), byte(2), l(4), l(5)]),
                    op(op::SHIFT_LEFT, &[one(), byte(4), l(6)]),
                    op(op::SHIFT_RIGHT, &[l(6), one(), l(6)]),
                    op(op::AND, &[l(6), word(0x0F0F), l(7)]),
                    op(op::NAND, &[l(6), dword(0x00FF_00FF), l(7)]),
                    op(op::OR, &[l(6), qword(0x1_0000_0000), l(7)]),
                    op(op::NOR, &[l(6), ones(), l(7)]),
                    op(op::XOR, &[l(6), l(7), l(7)]),
                    op(op::NOT, &[l(0), l(7)]),
                    op(op::FIND_SET_LEFT_BIT, &[l(0), null()]),
                    op(op::FIND_SET_RIGHT_BIT, &[l(0), null()]),
                    store(
                        op(
                            op::DEREF_OF,
                            &[op(op::INDEX, &[path("NPKG"), zero(), null()])],
                        ),
                        l(0),
                    ),
                    op(
                        op::CONCAT_RES,
                        &[buffer(&[0x79, 0]), buffer(&[0x79, 0]), l(0)],
                    ),
                    op(op::MOD, &[l(0), byte(7), l(1)]),
                    notify("\\_SB.PCI0", byte(0x80)),
                    store(op(op::SIZE_OF, &[path("NBUF")]), l(0)),
                    store(
                        op(
                            op::MATCH,
                            &[path("NPKG"), vec![1], one(), vec![0], zero(), zero()],
                        ),
                        l(0),
                    ),
                    create(op::CREATE_DWORD_FIELD, arg(2), zero(), "DW00"),
                    create(op::CREATE_WORD_FIELD, arg(2), byte(4), "WD00"),
                    create(op::CREATE_BYTE_FIELD, arg(2), byte(6), "BY00"),
                    create(op::CREATE_BIT_FIELD, arg(2), byte(56), "BI00"),
                    create(op::CREATE_QWORD_FIELD, arg(2), byte(8), "QW00"),
                    create_field(arg(2), byte(128), byte(4), "CF00"),
                    store(op(op::OBJECT_TYPE, &[path("NINT")]), l(0)),
                    if_(
                        op(
                            op::LAND,
                            &[
                                op(
                                    op::LOR,
                                    &[op(op::LNOT, &[l(0)]), equal(path("BY00"), one())],
                                ),
                                op(op::LGREATER, &[l(0), zero()]),
                            ],
                        ),
                        &[op(op::NOOP, &[])],
                    ),
                    store(op(op::TO_BUFFER, &[l(0), null()]), l(1)),
                    store(op(op::TO_DECIMAL_STRING, &[l(0), null()]), l(1)),
                    store(op(op::TO_HEX_STRING, &[l(0), null()]), l(1)),
                    store(to_integer(l(1)), l(1)),
                    op(op::TO_STRING, &[l(1), ones(), l(2)]),
                    op(op::COPY_OBJECT, &[l(0), l(1)]),
                    op(op::MID, &[string("abcdef"), one(), byte(2), l(3)]),
                    while_(
                        op(op::LLESS, &[l(0), byte(5)]),
                        &[
                            op(op::INCREMENT, &[l(0)]),
                            if_(equal(l(0), byte(2)), &[op(op::CONTINUE, &[])]),
                            op(op::BREAK_POINT, &[]),
                        ],
                    ),
                    mutex("LMTX", 1),
                    event("LEVT"),
                    if_(
                        op(op::COND_REF_OF, &[path("\\_SB.XTRN"), l(0)]),
                        &[call("\\_SB.XTRN", &[one(), byte(2)])],
                    ),
                    op(
                        op::LOAD_TABLE,
                        &[
                            string("OEM1"),
                            string(""),
                            string(""),
                            string(""),
                            zero(),
                            zero(),
                        ],
                    ),
                    op(op::LOAD, &[path("\\_SB.PCI0.LPC0.ECOR"), l(0)]),
                    op(op::STALL, &[byte(10)]),
                    op(op::SLEEP, &[one()]),
                    if_else(
                        equal(acquire("\\_SB.PCI0.LPC0.MUTX", 0xA000), zero()),
                        &[release("\\_SB.PCI0.LPC0.MUTX")],
                        &[ret(ones())],
                    ),
                    op(op::SIGNAL, &[path("LEVT")]),
                    op(op::WAIT, &[path("LEVT"), word(0x100)]),
                    op(op::RESET, &[path("LEVT")]),
                    op(op::FROM_BCD, &[byte(0x12), l(0)]),
                    op(op::TO_BCD, &[byte(12), l(0)]),
                    op(op::UNLOAD, &[l(1)]),
                    store(revision(), l(0)),
                    store(op(op::TIMER, &[]), l(0)),
                    op(
                        op::FATAL,
                        &[vec![1], 0x1234_5678u32.to_le_bytes().to_vec(), zero()],
                    ),
                    region("LREG", SYSTEM_MEMORY, dword(0xFE00_0000), byte(0x10)),
                    field("LREG", 0x01, &[Fld::Named("LFLD", 8)]),
                    store(var_package(byte(2), &[one(), l(0)]), l(0)),
                    method("NEST", 1, false, 0, &[ret(arg(0))]),
                    store(call("NEST", &[l(0)]), l(0)),
                    store(call("HELP", &[l(0)]), l(0)),
                    store(arg(3), l(0)),
                    store(arg(4), l(0)),
                    store(arg(5), l(0)),
                    store(arg(6), l(0)),
                    switch,
                    ret(l(0)),
                ],
            )
        };
        table(
            "DSDT",
            2,
            "EVERYOP",
            &[
                external("\\_SB.XTRN", 8, 2),
                external("\\XDEV", 6, 0),
                name("NINT", word(0x1234)),
                name("NSTR", string("text")),
                name(
                    "NBUF",
                    buffer(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
                ),
                name(
                    "NPKG",
                    package(&[
                        one(),
                        string("s"),
                        buffer(&[]),
                        package(&[zero()]),
                        path("\\NINT"),
                    ]),
                ),
                name("NVAR", var_package(byte(3), &[byte(5), dword(0x10000)])),
                name("NQWD", qword(0x1234_5678_9ABC_DEF0)),
                name("NONS", ones()),
                name("NREV", revision()),
                alias("\\NINT", "\\NALS"),
                data_region("DTR0", string("OEM1"), string(""), string("")),
                create(op::CREATE_BYTE_FIELD, path("NBUF"), one(), "NBF1"),
                create_field(path("NBUF"), byte(16), byte(8), "NBF2"),
                scope(
                    "\\_SB",
                    &[
                        device(
                            "PCI0",
                            &[
                                name("_HID", dword(eisa_id("PNP0A08"))),
                                method("HELP", 2, false, 0, &[ret(arg(1))]),
                                device(
                                    "LPC0",
                                    &[
                                        region("ECOR", EMBEDDED_CONTROL, zero(), byte(0xFF)),
                                        field(
                                            "ECOR",
                                            0x11,
                                            &[
                                                Fld::Offset(0x10),
                                                Fld::Named("FAN1", 8),
                                                Fld::Named("FAN2", 16),
                                                Fld::Access(2, 0),
                                                Fld::Reserved(3),
                                                Fld::Named("BIT1", 1),
                                                Fld::ExtendedAccess(1, 0x0B, 4),
                                                Fld::Connect(name_string("\\_SB.GPI0")),
                                                Fld::Connect(buffer(&[0x8C, 0x20, 0x00])),
                                                Fld::Named("LONG", 300),
                                            ],
                                        ),
                                        region("IOPT", SYSTEM_IO, word(0x0B2), byte(2)),
                                        field(
                                            "IOPT",
                                            0x01,
                                            &[Fld::Named("IDX0", 8), Fld::Named("DAT0", 8)],
                                        ),
                                        index_field("IDX0", "DAT0", 0x01, &[Fld::Named("IXF0", 8)]),
                                        bank_field(
                                            "ECOR",
                                            "FAN1",
                                            byte(2),
                                            0x01,
                                            &[Fld::Named("BKF0", 8)],
                                        ),
                                        mutex("MUTX", 0),
                                        event("EVT0"),
                                    ],
                                ),
                            ],
                        ),
                        device("GPI0", &[name("_HID", string("LCTS0001"))]),
                        method("HELP", 1, false, 0, &[ret(arg(0))]),
                        handler,
                        power_resource("PWR0", 0, 0, &[method("_STA", 0, false, 0, &[ret(one())])]),
                        thermal_zone("TZ00", &[method("_TMP", 0, false, 0, &[ret(word(0x0BB8))])]),
                    ],
                ),
                scope("\\_PR", &[processor("CPU0", 1, 0x410, 6, &[])]),
                scope("\\", &[name("ROOT", one())]),
                if_else(
                    op(op::COND_REF_OF, &[path("\\_OSI"), null()]),
                    &[name("CNDN", one())],
                    &[name("CNDN", zero())],
                ),
            ],
        )
    }

    /// A DSDT and an SSDT shaped like a WMI device and its handler: a `Switch` on Arg1, an EC
    /// read under a mutex, a helper in another scope, and an SSDT method added to the device.
    pub fn wmi_handler() -> [Vec<u8>; 2] {
        let (temp, switch) = switch(
            "_T_0",
            to_integer(arg(1)),
            &[
                (
                    Case::Value(byte(7)),
                    vec![if_(
                        equal(acquire("^^PCI0.LPC0.EC0.ECMX", 0xA000), zero()),
                        &[
                            store(
                                op(
                                    op::MULTIPLY,
                                    &[path("\\_SB.PCI0.LPC0.EC0.SPD1"), byte(100), null()],
                                ),
                                local(0),
                            ),
                            release("\\_SB.PCI0.LPC0.EC0.ECMX"),
                            ret(local(0)),
                        ],
                    )],
                ),
                (
                    Case::Value(byte(8)),
                    vec![ret(call("HLPR", &[path("SUBI")]))],
                ),
            ],
            None,
        );
        let dsdt = table(
            "DSDT",
            2,
            "WMISHAPE",
            &[scope(
                "\\_SB",
                &[
                    device(
                        "PCI0",
                        &[
                            name("_ADR", zero()),
                            device(
                                "LPC0",
                                &[device(
                                    "EC0",
                                    &[
                                        name("_HID", dword(eisa_id("PNP0C09"))),
                                        region("ERAM", EMBEDDED_CONTROL, zero(), byte(0xFF)),
                                        field(
                                            "ERAM",
                                            0x11,
                                            &[
                                                Fld::Offset(0x20),
                                                Fld::Named("SPD1", 8),
                                                Fld::Named("SPD2", 8),
                                                Fld::Offset(0x30),
                                                Fld::Named("TMP1", 8),
                                            ],
                                        ),
                                        mutex("ECMX", 0),
                                    ],
                                )],
                            ),
                        ],
                    ),
                    device(
                        "WMI1",
                        &[
                            name("_HID", dword(eisa_id("PNP0C14"))),
                            name("_UID", string("LCT")),
                            name("_WDG", buffer(&[0x5A; 20])),
                            method(
                                "WMAB",
                                3,
                                true,
                                0,
                                &[
                                    temp,
                                    create(op::CREATE_BYTE_FIELD, arg(2), zero(), "SUBI"),
                                    switch,
                                    ret(zero()),
                                ],
                            ),
                            method(
                                "HLPR",
                                1,
                                false,
                                0,
                                &[ret(path("\\_SB.PCI0.LPC0.EC0.TMP1"))],
                            ),
                        ],
                    ),
                ],
            )],
        );
        let ssdt = table(
            "SSDT",
            2,
            "WMIADD",
            &[
                external("\\_SB.WMI1", 6, 0),
                external("\\_SB.WMI1.HLPR", 8, 1),
                scope(
                    "\\_SB.WMI1",
                    &[method("WMAC", 3, false, 0, &[ret(call("HLPR", &[arg(2)]))])],
                ),
            ],
        );
        [dsdt, ssdt]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aml::{Limits, Namespace, Resolved, Table};

    /// `Switch` comes out as iasl writes it: the temporary, then
    /// `While (One) { Store; If … Else { If … Else { default } }; Break }`, a package case as
    /// `LNot (LEqual (Match (…), Ones))`.
    #[test]
    fn the_switch_is_expanded_as_iasl_does() {
        let (temp, switch) = switch(
            "_T_0",
            to_integer(arg(1)),
            &[
                (Case::Value(byte(4)), vec![ret(one())]),
                (Case::Any(vec![byte(5), byte(6)]), vec![ret(byte(2))]),
            ],
            Some(&[ret(byte(3))]),
        );
        let bytes = table(
            "DSDT",
            2,
            "SWITCH",
            &[method("DISP", 3, true, 0, &[temp, switch])],
        );
        let ns = Namespace::load(vec![Table::parse(bytes).unwrap()], Limits::DEFAULT).unwrap();
        let Resolved::Object(disp) = ns.find("\\DISP") else {
            panic!("a method");
        };
        let body = ns.body(disp).unwrap();
        assert!(body.is_complete());
        assert_eq!(body.locals.len(), 1, "the temporary is the method's own");
        let [declaration, looped] = &body.terms[..] else {
            panic!("{:?}", body.terms);
        };
        assert!(matches!(&declaration.kind, Kind::Op(op::NAME, _)));
        let Kind::Op(op::WHILE, operands) = &looped.kind else {
            panic!("{looped:?}");
        };
        let [Operand::Node(one), Operand::Terms(inside)] = &operands[..] else {
            panic!("{operands:?}");
        };
        assert_eq!(one.int(), Some(1));
        let codes: Vec<u16> = inside
            .iter()
            .map(|node| match node.kind {
                Kind::Op(code, _) => code,
                _ => 0,
            })
            .collect();
        assert_eq!(codes, [op::STORE, op::IF, op::BREAK]);
        let Kind::Op(op::IF, first) = &inside[1].kind else {
            unreachable!()
        };
        let Some(Operand::Else(otherwise)) = first.last() else {
            panic!("an Else: {first:?}");
        };
        let Kind::Op(op::IF, second) = &otherwise[0].kind else {
            panic!("{otherwise:?}");
        };
        let Operand::Node(test) = &second[0] else {
            panic!("{second:?}");
        };
        let Kind::Op(op::LNOT, not) = &test.kind else {
            panic!("{test:?}");
        };
        let [Operand::Node(equal)] = &not[..] else {
            panic!("{not:?}");
        };
        let Kind::Op(op::LEQUAL, compared) = &equal.kind else {
            panic!("{equal:?}");
        };
        assert!(matches!(
            &compared[0],
            Operand::Node(Node {
                kind: Kind::Op(op::MATCH, _),
                ..
            })
        ));
        assert!(
            matches!(second.last(), Some(Operand::Else(_))),
            "the default"
        );
    }

    #[test]
    fn integers_take_their_shortest_form() {
        assert_eq!(int(0), [0x00]);
        assert_eq!(int(1), [0x01]);
        assert_eq!(int(2), [0x0A, 2]);
        assert_eq!(int(0x100), [0x0B, 0x00, 0x01]);
        assert_eq!(int(0x1_0000), [0x0C, 0x00, 0x00, 0x01, 0x00]);
        assert_eq!(int(1 << 32).len(), 9);
        assert_eq!(name_string("\\_SB.PCI0.LPC0")[..3], [b'\\', 0x2F, 3]);
        assert_eq!(name_string("^^"), [b'^', b'^', 0x00]);
    }
}
