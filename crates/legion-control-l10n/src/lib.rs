//! Translations of Legion Control, from the code to the app:
//!
//! 1. The texts are marked in the app's sources ([`scan`]) and in three files of `data/` ([`data`]).
//! 2. `cargo run -p legion-control-l10n` ([`update`]) writes them to `po/legion-control.pot`, brings
//!    `po/*.po` up to date and puts the translations of the `data/` files in.
//! 3. The app's build script puts the languages of `po/LINGUAS` into the program ([`embed`]), so
//!    that neither gettext nor the system's locales are needed.
//!
//! `tests/repository.rs` fails when step 2 was forgotten or a PO file has mistakes.

mod catalog;
mod data;
mod languages;
mod plural;
mod po;
mod scan;

use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub use languages::{ENGLISH, LANGUAGES, Language};
use po::{Catalog, Entry};
pub use scan::unmarked;

const SOURCES: &str = "crates/legion-control/src";
const TEMPLATE: &str = "po/legion-control.pot";

/// Separators in the catalogs that the app reads; no text has them.
pub const ENTRY_END: char = '\u{1e}';
pub const KEY_END: char = '\u{1f}';
pub const FORM_END: char = '\0';
/// Between a context and its text, as in gettext's own catalogs.
pub const CONTEXT_END: char = '\u{4}';

/// The folder of the repository.
pub fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The app's Rust files below `root`, as paths from there; the shared texts come first.
pub fn sources(root: &Path) -> Result<Vec<String>, String> {
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                collect(&path, out)?;
            } else if path.extension().is_some_and(|e| e == "rs")
                // The tests, and the macros themselves.
                && !path.ends_with("tests.rs")
                && !path.ends_with("i18n.rs")
            {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(&root.join(SOURCES), &mut files).map_err(|e| format!("{SOURCES}: {e}"))?;
    let name = |p: PathBuf| Some(p.strip_prefix(root).ok()?.to_str()?.to_owned());
    let mut files: Vec<String> = files.into_iter().filter_map(name).collect();
    files.sort_by_key(|f| (f != &format!("{SOURCES}/strings.rs"), f.clone()));
    Ok(files)
}

fn template(root: &Path) -> Result<Catalog, String> {
    let mut texts = Vec::new();
    for file in sources(root)? {
        texts.extend(scan::texts(&file, &read(&root.join(&file))?)?);
    }
    texts.extend(data::texts(
        &read(&root.join(data::DESKTOP))?,
        &read(&root.join(data::POLICY))?,
        &read(&root.join(data::METAINFO))?,
    ));
    catalog::template(texts)
}

/// Every `po/*.po` with its tag, sorted.
fn po_files(root: &Path) -> Result<Vec<(String, Catalog)>, String> {
    let dir = fs::read_dir(root.join("po")).map_err(|e| format!("po: {e}"))?;
    let paths = dir.filter_map(|entry| Some(entry.ok()?.path()));
    let mut files = Vec::new();
    for path in paths.filter(|p| p.extension().is_some_and(|e| e == "po")) {
        let tag = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let file = Catalog::parse(&read(&path)?).map_err(|e| format!("po/{tag}.po: {e}"))?;
        files.push((tag, file));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

/// The languages that are in the app, from `po/LINGUAS`.
fn linguas(root: &Path) -> Result<Vec<String>, String> {
    let text = read(&root.join("po/LINGUAS"))?;
    let lines = text.lines().filter(|l| !l.starts_with('#'));
    Ok(lines
        .flat_map(str::split_whitespace)
        .map(str::to_owned)
        .collect())
}

/// What the files of the repository should contain, as (path, text); `new`: tags of languages that get
/// a PO file now.
fn expected(root: &Path, new: &[String]) -> Result<Vec<(String, String)>, String> {
    let template = template(root)?;
    let mut files = po_files(root)?;
    for tag in new {
        if files.iter().any(|(t, _)| t == tag) {
            return Err(format!("po/{tag}.po is there already"));
        }
        files.push((tag.clone(), catalog::new_file(Language::find(tag)?)));
    }
    let mut out = vec![(TEMPLATE.to_owned(), template.to_string())];
    for (tag, file) in &mut files {
        *file = catalog::merge(&template, file);
        out.push((format!("po/{tag}.po"), file.to_string()));
    }
    // Only the languages of the app: elsewhere the rest of it would be in English.
    let shown = linguas(root)?;
    files.retain(|(tag, _)| shown.contains(tag));
    let translations = |id: &str| data::translations(&files, id);
    let desktop = read(&root.join(data::DESKTOP))?;
    out.push((
        data::DESKTOP.to_owned(),
        data::desktop(&desktop, &translations),
    ));
    let policy = read(&root.join(data::POLICY))?;
    out.push((
        data::POLICY.to_owned(),
        data::policy(&policy, &translations),
    ));
    let metainfo = read(&root.join(data::METAINFO))?;
    out.push((
        data::METAINFO.to_owned(),
        data::metainfo(&metainfo, &translations),
    ));
    Ok(out)
}

/// Writes the template, the PO files and the `data/` files anew; returns a line about each language.
pub fn update(root: &Path, new: &[String]) -> Result<Vec<String>, String> {
    for (path, text) in expected(root, new)? {
        let path = root.join(path);
        if fs::read_to_string(&path).ok().as_ref() != Some(&text) {
            fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    let shown = linguas(root)?;
    let mut report = Vec::new();
    for (tag, file) in po_files(root)? {
        let used: Vec<&Entry> = file.entries.iter().filter(|e| !e.obsolete).collect();
        let done = used
            .iter()
            .filter(|e| e.is_translated() && !e.fuzzy)
            .count();
        let fuzzy = used.iter().filter(|e| e.fuzzy).count();
        let note = if shown.contains(&tag) {
            ""
        } else {
            " (not in LINGUAS: not in the app)"
        };
        report.push(format!(
            "{tag}: {done} of {} texts, {fuzzy} to check{note}",
            used.len()
        ));
        report.extend(
            catalog::mistakes(&tag, &file)
                .into_iter()
                .map(|m| format!("  {m}")),
        );
    }
    Ok(report)
}

/// What `tests/repository.rs` reports: files that [`update`] would change, and mistakes.
pub fn problems(root: &Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (path, text) in expected(root, &[])? {
        let now = read(&root.join(&path)).unwrap_or_default();
        // A PO file may come from another tool, which orders it and cuts its lines in its own way.
        let same = match (
            path.ends_with(".po"),
            Catalog::parse(&now),
            Catalog::parse(&text),
        ) {
            (true, Ok(now), Ok(text)) => now.same_texts(&text),
            _ => now == text,
        };
        if !same {
            out.push(format!(
                "{path} is out of date: cargo run -p legion-control-l10n"
            ));
        }
    }
    let files = po_files(root)?;
    for (tag, file) in &files {
        let mistakes = catalog::mistakes(tag, file).into_iter();
        out.extend(mistakes.map(|m| format!("po/{tag}.po: {m}")));
    }
    for tag in linguas(root)? {
        if files.iter().all(|(t, _)| *t != tag) {
            out.push(format!(
                "po/LINGUAS names {tag}, but there is no po/{tag}.po"
            ));
        }
    }
    Ok(out)
}

/// For the app's build script: writes `languages.rs`, which has the `LANGUAGES` of the app's `i18n`
/// module, and the catalogs it includes to `out`.
pub fn embed(root: &Path, out: &Path) -> Result<(), String> {
    let shown = linguas(root)?;
    let files = po_files(root)?;
    let mut rows = Vec::new();
    for language in LANGUAGES {
        let file = files.iter().find(|(tag, _)| tag == language.tag);
        let text = match file {
            _ if language.tag == ENGLISH.tag => String::new(),
            Some((tag, file)) if shown.contains(tag) => {
                if let Some(mistake) = catalog::mistakes(tag, file).first() {
                    return Err(format!("po/{tag}.po: {mistake}"));
                }
                compile(file)
            }
            _ => continue,
        };
        let path = out.join(format!("{}.catalog", language.tag));
        fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        rows.push(format!(
            "    Language {{ tag: {:?}, name: {:?}, decimal: {:?}, group: {:?}, group_from: {}, \
             percent: {:?}, plurals: &{:?}, catalog: include_str!({path:?}), texts: OnceLock::new() }},\n",
            language.tag,
            language.name,
            language.decimal,
            language.group,
            language.group_from,
            language.percent,
            language.rule().table(),
        ));
    }
    let code = format!(
        "pub static LANGUAGES: [Language; {}] = [\n{}];\n",
        rows.len(),
        rows.concat()
    );
    let path = out.join("languages.rs");
    fs::write(&path, code).map_err(|e| format!("{}: {e}", path.display()))
}

/// The used translations in the form that the app reads.
fn compile(file: &Catalog) -> String {
    let mut out = String::new();
    let used = |e: &&Entry| e.is_translated() && !e.fuzzy && !e.obsolete;
    for entry in file.entries.iter().filter(used) {
        if let Some(context) = &entry.context {
            out.push_str(context);
            out.push(CONTEXT_END);
        }
        out.push_str(&entry.id);
        out.push(KEY_END);
        out.push_str(&entry.text.join(&FORM_END.to_string()));
        out.push(ENTRY_END);
    }
    out
}

/// [`compile`] for a PO file in a text, for the app's tests.
pub fn compile_text(po: &str) -> Result<String, String> {
    Ok(compile(&Catalog::parse(po)?))
}
