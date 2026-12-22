//! Legion Control shared crate: identifiers, data model and the D-Bus contract
//! between the privileged daemon (`legion-controld`) and the GUI (`legion-control`).
//!
//! Rules that every component follows:
//! * Reads come from world-readable sysfs/procfs (see [`paths`]); the GUI may read them directly.
//!   One exception: the service's firmware test ([`fwtest`]) reads the root-only DSDT and SSDTs,
//!   and only facts derived from their code leave it ([`FirmwareTest`]).
//! * Writes go ONLY through the daemon, which validates values against [`Capabilities`]
//!   and writes a fixed allowlist of kernel interfaces. Never raw ACPI/EC/port access.
//! * Unsupported or unsafe features are reported with a reason instead of being hidden silently.

pub mod aml;
pub mod dbus;
#[cfg(any(test, feature = "fake-laptops"))]
pub mod fake;
pub mod firmware_report;
pub mod follow;
pub mod fwtest;
pub mod ids;
pub mod lll;
pub mod model;
pub mod paths;
pub mod profile;
pub mod profiles;
pub mod read;
pub mod report;
#[cfg(test)]
mod sensors_tables;
pub mod support;
pub mod uevents;

pub use model::*;
