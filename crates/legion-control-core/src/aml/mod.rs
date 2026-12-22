//! Reads ACPI Machine Language (AML), the code in the firmware's DSDT and SSDT tables, without
//! running any of it: for the firmware test, which compares the code a firmware call would run
//! with versions Legion Control knows.
//!
//! Written from the ACPI specification 6.5: the AML grammar of chapter 20 ([`parse`]) and the
//! namespace rules of section 5.3 ([`namespace`]). Nothing here opens a file, calls the firmware
//! or evaluates AML; it only decodes bytes it is given.
//!
//! What it does:
//! * [`table`]: the 36-byte header of a table, its checksum and the integer width (32 bits below
//!   revision 2 of the DSDT, else 64).
//! * [`cursor`]: a bounds-checked reader with a step budget ([`Budget`]).
//! * [`parse`]: the opcode table and the term parser, in two passes. The first reads the
//!   declarations of every table (methods are skipped by their length); the second reads the
//!   body of a method only when asked, so that a name that is a method takes as many arguments
//!   as that method (or its `External`) declares.
//! * [`namespace`]: the merged namespace of every table, and name resolution by the ACPI rules.
//! * [`specialise`]: the code one concrete firmware call can run (a partial evaluation of the
//!   handler on the call's arguments), with the methods it calls.
//! * [`canon`]: the canonical, machine-independent form of that code and its hashes.
//! * [`props`]: the property check of that code (read-only, mutexes balanced, locals assigned
//!   before use, bounded loops and sleeps), and the facts the report shows.
//! * [`raw`]: what the sensors module finds in the same tables, by its own stricter rules: which
//!   objects there are, the digests of their bytes, and whether a reviewed firmware is there.
//! * [`sha256`]: SHA-256 (FIPS 180-4), our own, so the root service needs no new crate.
//! * `asm`, for the tests only: an assembler that writes synthetic tables.
//!
//! It fails closed: bytes it cannot decode become an error node (in a method) or are counted as
//! unparsed (between declarations, and then [`Namespace::definite`] relies on no name), a name it
//! cannot find is marked unresolved, and a name defined twice, only inside a table-level `If`, or
//! below a scope no table defines is marked so that nothing relies on it. Every input, also a
//! hostile one, ends in a result or an [`Error`]: [`Limits`] bounds the nesting depth, the number
//! of steps (finding names included) and the number of objects, and
//! [`namespace::MAX_PATH`] the length of a path.

#[cfg(any(test, feature = "fake-laptops"))]
pub mod asm;
pub mod canon;
pub mod cursor;
pub mod namespace;
pub mod parse;
pub mod props;
pub mod raw;
pub mod sha256;
pub mod specialise;
pub mod table;

use std::cell::Cell;

pub use namespace::{
    Body, Local, NameString, Namespace, ObjId, ObjKind, Object, Path, Resolved, Seg,
};
pub use parse::{Kind, Node, Operand};
pub use table::{IntWidth, Table};

/// How far decoding may go before it gives up with [`Error::TooComplex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The deepest nesting of terms. Every term counts, operands included, and each `ElseIf`
    /// is one level more than the `If` before it: with 64, a method's `If` nests at most 62 deep
    /// (the innermost `Return (One)` adds two), and an iasl `Switch` (an `Else { If … }` chain in
    /// a `While`) has at most about 60 cases.
    ///
    /// The parser recurses once per level, at about 2-4 KiB of stack each, and a stack overflow
    /// aborts the process. 64 fits a thread's default 2 MiB stack with room to spare; a higher
    /// limit needs the reading moved to a thread with a stack sized for it.
    pub depth: u32,
    /// Steps: one per byte read, one per term, and one per path segment and per object looked
    /// at while finding a name.
    pub fuel: u64,
    /// Objects declared, in the namespace or in one method.
    pub objects: usize,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        depth: 64,
        fuel: 50_000_000,
        objects: 100_000,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Which of the [`Limits`] was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Depth,
    Fuel,
    Objects,
}

/// Why decoding stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the AML ends inside a term")]
    Truncated,
    #[error("unknown opcode {0:#04x}")]
    Opcode(u16),
    #[error("not a valid name")]
    Name,
    #[error("not a valid package length")]
    PkgLength,
    #[error("a string without its end")]
    String,
    #[error("opcode {0:#04x} cannot stand here")]
    Misplaced(u16),
    #[error("a field list that does not add up")]
    Field,
    #[error("not a method with a body")]
    NoBody,
    #[error("too complex: {0:?}")]
    TooComplex(Limit),
}

impl Error {
    /// A limit was reached: the whole result is unusable, not just the bytes at hand.
    pub fn is_limit(self) -> bool {
        matches!(self, Self::TooComplex(_))
    }
}

/// What a decoding may still spend; shared by everything one call decodes.
#[derive(Debug)]
pub struct Budget {
    limits: Limits,
    used: Cell<u64>,
    objects: Cell<usize>,
}

impl Budget {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            used: Cell::new(0),
            objects: Cell::new(0),
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The steps spent so far.
    pub fn used(&self) -> u64 {
        self.used.get()
    }

    /// Spends `steps`.
    pub fn spend(&self, steps: u64) -> Result<(), Error> {
        let used = self.used.get().saturating_add(steps);
        if used > self.limits.fuel {
            // Stays exhausted: every later step fails too.
            self.used.set(self.limits.fuel.saturating_add(1));
            return Err(Error::TooComplex(Limit::Fuel));
        }
        self.used.set(used);
        Ok(())
    }

    /// Counts one more declared object.
    pub fn object(&self) -> Result<(), Error> {
        let objects = self.objects.get() + 1;
        if objects > self.limits.objects {
            return Err(Error::TooComplex(Limit::Objects));
        }
        self.objects.set(objects);
        Ok(())
    }

    /// Starts counting objects again (for the next pass or method).
    pub(crate) fn reset_objects(&self) {
        self.objects.set(0);
    }
}
