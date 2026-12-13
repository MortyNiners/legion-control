//! `cargo run -p legion-control-l10n`: brings the template, the PO files and the translated files in
//! `data/` up to date with the code. With a language (`-- ro`) it starts a PO file for it first.

use std::process::ExitCode;

fn main() -> ExitCode {
    let new: Vec<String> = std::env::args().skip(1).collect();
    if new.iter().any(|a| a.starts_with('-')) {
        eprintln!("Usage: cargo run -p legion-control-l10n [-- LANGUAGE…]   (see po/README.md)");
        return ExitCode::from(2);
    }
    match legion_control_l10n::update(&legion_control_l10n::repository(), &new) {
        Ok(report) => {
            report.iter().for_each(|line| println!("{line}"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
