//! Whether the translations in this repository fit the code.

use legion_control_l10n::{problems, repository, sources, unmarked};

/// After a change of a text: `cargo run -p legion-control-l10n`.
#[test]
fn template_po_files_and_data_are_up_to_date() {
    let problems = problems(&repository()).unwrap();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Files without texts of the app: the command line, logs, details for bug reports, what other programs
/// and the kernel call things, and the demo's data.
const NO_TEXTS: [&str; 20] = [
    "cli.rs",
    "data/daemon.rs",
    "data/demo.rs",
    "data/desktop.rs",
    "data/details/readers.rs",
    "data/metrics.rs",
    "games/library.rs",
    "macros/engine.rs",
    "macros/evdev.rs",
    "pages/battery/data.rs",
    "pages/graphics/demo.rs",
    "pages/graphics/probe.rs",
    "pages/settings/autostart.rs",
    "pages/system/demo.rs",
    "pages/system/fwupd.rs",
    "pages/system/hardware.rs",
    "refresh/saved.rs",
    "refresh/service.rs",
    "screenshot.rs",
    "widgets/icon.rs",
];

/// Every text the user sees has to be marked (see `i18n.rs` of the app): `tr!`, `trn!`, `texts!`, or
/// `verbatim!` for what is the same in every language.
#[test]
fn no_text_is_forgotten() {
    let root = repository();
    let mut forgotten = Vec::new();
    for file in sources(&root).unwrap() {
        let name = file.trim_start_matches("crates/legion-control/src/");
        if NO_TEXTS.contains(&name) {
            continue;
        }
        let found = unmarked(&std::fs::read_to_string(root.join(&file)).unwrap());
        let found = found.iter();
        forgotten.extend(found.map(|(line, text)| format!("{file}:{line}: {text:?}")));
    }
    assert!(
        forgotten.is_empty(),
        "not marked:\n{}",
        forgotten.join("\n")
    );
}
