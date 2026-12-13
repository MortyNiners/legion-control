//! The template, what happens to the PO files when it changes, and what is wrong with a translation.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::{
    languages::Language,
    plural::Plurals,
    po::{Catalog, Entry, Key, quote},
};

/// Flag that makes the translators' tools check the `{names}`.
const BRACES: &str = "python-brace-format";

/// Puts the same text of several places into one entry.
pub fn template(texts: Vec<Entry>) -> Result<Catalog, String> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut places: HashMap<Key, usize> = HashMap::new();
    for mut text in texts {
        let english = text.plural.as_ref().unwrap_or(&text.id);
        if !placeholders(english).is_empty() {
            text.flags = vec![BRACES.to_owned()];
        }
        let Some(&i) = places.get(&text.key()) else {
            places.insert(text.key(), entries.len());
            entries.push(text);
            continue;
        };
        let entry = &mut entries[i];
        if entry.plural != text.plural {
            return Err(format!(
                "“{}” has two plurals, or is used with and without one: give one of them a context",
                text.id
            ));
        }
        for comment in text.comments {
            if !entry.comments.contains(&comment) {
                entry.comments.push(comment);
            }
        }
        for file in text.files {
            if !entry.files.contains(&file) {
                entry.files.push(file);
            }
        }
    }
    let header = "Project-Id-Version: legion-control\nLanguage: \nMIME-Version: 1.0\n\
                  Content-Type: text/plain; charset=UTF-8\nContent-Transfer-Encoding: 8bit\n";
    let header = Entry {
        notes: [
            "Texts of Legion Control, which is not affiliated with Lenovo.",
            "Written by `cargo run -p legion-control-l10n`; see po/README.md.",
        ]
        .map(str::to_owned)
        .to_vec(),
        text: vec![header.to_owned()],
        ..Entry::default()
    };
    Ok(Catalog { header, entries })
}

/// An empty PO file for `language`.
pub fn new_file(language: &Language) -> Catalog {
    let mut header = template(Vec::new()).expect("no texts").header;
    header.notes = vec![format!("{} translation of Legion Control.", language.name)];
    header.text[0] = header.text[0]
        .replace("Language: \n", &format!("Language: {}\n", language.tag))
        + &format!("Plural-Forms: {}\n", language.plurals);
    Catalog {
        header,
        entries: Vec::new(),
    }
}

/// Brings a PO file up to date with the template. No translation is lost: one whose English text has
/// changed goes to the most similar new text as fuzzy, and the others stay at the end as obsolete.
pub fn merge(template: &Catalog, file: &Catalog) -> Catalog {
    let wanted: HashSet<Key> = template.entries.iter().map(Entry::key).collect();
    // Where a key is there twice, the one in use wins.
    let mut have: HashMap<Key, &Entry> = HashMap::new();
    for entry in &file.entries {
        let known = have.entry(entry.key()).or_insert(entry);
        if known.obsolete && !entry.obsolete {
            *known = entry;
        }
    }
    let mut spare: Vec<&Entry> = file
        .entries
        .iter()
        .filter(|e| !wanted.contains(&e.key()) && e.is_translated())
        .collect();
    let mut entries = Vec::new();
    for new in &template.entries {
        let mut entry = new.clone();
        if let Some(old) = have.get(&new.key()) {
            entry.notes = old.notes.clone();
            entry.text = old.text.clone();
            entry.fuzzy = old.fuzzy || (old.plural != new.plural && old.is_translated());
            entry.previous = match entry.fuzzy {
                true if old.previous.is_empty() => previous(old),
                true => old.previous.clone(),
                false => Vec::new(),
            };
            let own = old.flags.iter().filter(|f| *f != BRACES);
            entry.flags.extend(own.cloned());
        } else if let Some(i) = most_similar(new, &spare) {
            let old = spare.remove(i);
            entry.notes = old.notes.clone();
            entry.text = old.text.clone();
            entry.fuzzy = true;
            entry.previous = previous(old);
        }
        if entry.plural.is_none() {
            entry.text.truncate(1);
        }
        entries.push(entry);
    }
    entries.extend(spare.into_iter().map(|old| Entry {
        obsolete: true,
        comments: Vec::new(),
        files: Vec::new(),
        ..old.clone()
    }));
    Catalog {
        header: file.header.clone(),
        entries,
    }
}

fn previous(old: &Entry) -> Vec<String> {
    let line = |keyword: &str, text: &String| format!("{keyword} {}", quote(text));
    let context = old.context.iter().map(|c| line("msgctxt", c));
    let plural = old.plural.iter().map(|p| line("msgid_plural", p));
    context
        .chain([line("msgid", &old.id)])
        .chain(plural)
        .collect()
}

/// The text that `new` was most likely made of, if any is close enough.
fn most_similar(new: &Entry, old: &[&Entry]) -> Option<usize> {
    let score = |e: &Entry| {
        if e.plural.is_some() == new.plural.is_some() {
            similarity(&e.id, &new.id)
        } else {
            0.0
        }
    };
    let scores = old.iter().map(|e| score(e)).enumerate();
    let (i, best) = scores.max_by(|a, b| a.1.total_cmp(&b.1))?;
    (best >= 0.6).then_some(i)
}

/// The share of common pairs of letters, 0 to 1.
fn similarity(a: &str, b: &str) -> f64 {
    let pairs = |s: &str| -> HashMap<(char, char), usize> {
        let mut out = HashMap::new();
        for pair in s.chars().zip(s.chars().skip(1)) {
            *out.entry(pair).or_default() += 1;
        }
        out
    };
    if a == b {
        return 1.0;
    }
    let (a, b) = (pairs(a), pairs(b));
    let common: usize = a
        .iter()
        .map(|(pair, n)| n.min(b.get(pair).unwrap_or(&0)))
        .sum();
    2.0 * common as f64 / (a.values().sum::<usize>() + b.values().sum::<usize>()).max(1) as f64
}

/// The `{names}` in a text.
pub fn placeholders(text: &str) -> BTreeSet<&str> {
    text.split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}'))
        .map(|(name, _)| name)
        .collect()
}

/// What is wrong with a PO file, one line for each mistake.
pub fn mistakes(tag: &str, file: &Catalog) -> Vec<String> {
    let mut out = Vec::new();
    let language = match Language::find(tag) {
        Ok(language) => language,
        Err(e) => return vec![e],
    };
    if file.field("Language") != Some(tag) {
        out.push(format!("the header has to say “Language: {tag}”"));
    }
    if !file
        .field("Content-Type")
        .is_some_and(|c| c.to_lowercase().contains("charset=utf-8"))
    {
        out.push("the header has to say “Content-Type: text/plain; charset=UTF-8”".to_owned());
    }
    let rule = language.rule();
    // Another tool may write the same rule in other words.
    let same = |h: &str| {
        Plurals::parse(h).is_ok_and(|p| p.count == rule.count && p.table() == rule.table())
    };
    if !file.field("Plural-Forms").is_some_and(same) {
        out.push(format!(
            "the header has to say “Plural-Forms: {}”",
            language.plurals
        ));
    }
    for entry in &file.entries {
        if entry.obsolete || entry.fuzzy || entry.text.is_empty() {
            continue;
        }
        let found = entry_mistakes(entry, &rule).into_iter();
        out.extend(found.map(|m| format!("“{}”: {m}", entry.id.replace('\n', " "))));
    }
    out
}

fn entry_mistakes(entry: &Entry, rule: &Plurals) -> Vec<String> {
    let mut out = Vec::new();
    let forms = if entry.plural.is_some() {
        rule.count
    } else {
        1
    };
    if entry.text.len() != forms {
        return vec![format!("has {} forms instead of {forms}", entry.text.len())];
    }
    if !entry.is_translated() {
        return vec!["some forms are empty".to_owned()];
    }
    let english = entry.plural.as_ref().unwrap_or(&entry.id);
    let wanted = placeholders(english);
    for (i, text) in entry.text.iter().enumerate() {
        let found = placeholders(text);
        for name in &wanted {
            // "a game": the form of a single number may do without it.
            let may_miss = entry.plural.is_some() && *name == "n" && rule.is_single(i);
            if !found.contains(name) && !may_miss {
                out.push(format!("{{{name}}} is missing in “{text}”"));
            }
        }
        for name in found.difference(&wanted) {
            out.push(format!("{{{name}}} is not in the English text"));
        }
        if text.matches(['{', '}']).count()
            != 2 * text.split('{').skip(1).filter(|r| r.contains('}')).count()
        {
            out.push(format!("a single {{ or }} in “{text}”"));
        }
        let ends = |t: &str| {
            (
                t.len() - t.trim_start().len() > 0,
                t.len() - t.trim_end().len() > 0,
            )
        };
        if ends(text) != ends(english) {
            out.push("spaces or line breaks at the ends differ from the English text".to_owned());
        }
        if english.ends_with(';') && !text.ends_with(';') {
            out.push("has to end with a semicolon".to_owned());
        }
        if text.contains('\n') && !english.contains('\n') {
            out.push("has a line break that the English text does not have".to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, text: &[&str]) -> Entry {
        Entry {
            id: id.into(),
            text: text.iter().map(|t| (*t).to_owned()).collect(),
            ..Entry::default()
        }
    }

    fn plural(id: &str, plural: &str, text: &[&str]) -> Entry {
        Entry {
            plural: Some(plural.into()),
            ..entry(id, text)
        }
    }

    fn file(tag: &str, entries: Vec<Entry>) -> Catalog {
        Catalog {
            entries,
            ..new_file(Language::find(tag).unwrap())
        }
    }

    #[test]
    fn one_entry_for_the_same_text() {
        let at = |id: &str, file: &str| Entry {
            files: vec![file.into()],
            comments: vec![file.into()],
            ..entry(id, &[])
        };
        let t = template(vec![at("Cancel", "a"), at("Off", "a"), at("Cancel", "b")]).unwrap();
        assert_eq!(t.entries.len(), 2);
        assert_eq!(
            (&t.entries[0].files[..], t.entries[0].comments.len()),
            (&["a".to_owned(), "b".to_owned()][..], 2)
        );
        assert!(template(vec![entry("{n} x", &[]), plural("{n} x", "{n} y", &[])]).is_err());
    }

    #[test]
    fn a_merge_loses_no_translation() {
        let old = file(
            "ro",
            vec![
                entry("Quit", &["Închide"]),
                entry("Start at login", &["Pornește la autentificare"]),
                entry("Colour", &["Culoare"]),
                entry("Never translated", &[]),
                plural(
                    "{n} game",
                    "{n} games",
                    &["{n} joc", "{n} jocuri", "{n} de jocuri"],
                ),
            ],
        );
        let t = template(vec![
            entry("New and different", &[]),
            entry("Quit", &[]),
            entry("Start at each login", &[]),
            plural("{n} game", "{n} games", &[]),
        ])
        .unwrap();
        let new = merge(&t, &old);
        let by = |id: &str| new.entries.iter().find(|e| e.id == id).unwrap();
        assert!(!by("New and different").is_translated());
        assert!(by("Quit").is_translated() && !by("Quit").fuzzy);
        let changed = by("Start at each login");
        assert!(changed.fuzzy && changed.text == ["Pornește la autentificare"]);
        assert_eq!(changed.previous, ["msgid \"Start at login\""]);
        assert_eq!(by("{n} game").text.len(), 3);
        assert!(by("Colour").obsolete);
        assert!(new.entries.iter().all(|e| e.id != "Never translated"));
        // Nothing more to do the second time, also after a visit to the disk.
        let read = Catalog::parse(&new.to_string()).unwrap();
        assert_eq!(merge(&t, &read), read);
        // An obsolete text that is back has its translation back.
        let t = template(vec![entry("Colour", &[])]).unwrap();
        let back = merge(&t, &new);
        assert!(
            back.entries[0].text == ["Culoare"]
                && !back.entries[0].fuzzy
                && !back.entries[0].obsolete
        );
    }

    #[test]
    fn another_context_needs_another_look() {
        let old = file("ro", vec![entry("Off", &["Oprit"])]);
        let gpu = Entry {
            context: Some("GPU".into()),
            ..entry("Off", &[])
        };
        let new = merge(&template(vec![gpu]).unwrap(), &old);
        assert!(new.entries[0].fuzzy && new.entries[0].text == ["Oprit"]);
    }

    #[test]
    fn finds_the_mistakes_of_a_translation() {
        let check = |e: Entry| mistakes("ro", &file("ro", vec![e])).join("\n");
        assert_eq!(check(entry("Open {app}", &["Deschide {app}"])), "");
        assert_eq!(check(entry("Open {app}", &[])), "");
        assert!(check(entry("Open {app}", &["Deschide"])).contains("{app} is missing"));
        assert!(
            check(entry("Open {app}", &["Deschide {aplicația}"])).contains("{aplicația} is not")
        );
        assert!(check(entry("Open", &["Deschide {app"])).contains("a single"));
        assert!(check(entry(" and ", &["și"])).contains("spaces"));
        assert!(check(entry("fan;", &["ventilator"])).contains("semicolon"));
        let games = |text: &[&str]| check(plural("{n} game", "{n} games", text));
        assert_eq!(games(&["un joc", "{n} jocuri", "{n} de jocuri"]), "");
        assert!(games(&["{n} joc", "{n} jocuri"]).contains("2 forms instead of 3"));
        assert!(games(&["{n} joc", "{n} jocuri", "multe jocuri"]).contains("{n} is missing"));
        assert!(games(&["{n} joc", "{n} jocuri", ""]).contains("empty"));
        // In Russian the first form is also for 21: it needs the number.
        let ru = file(
            "ru",
            vec![plural(
                "{n} game",
                "{n} games",
                &["одна игра", "{n} игры", "{n} игр"],
            )],
        );
        assert!(mistakes("ru", &ru).join("\n").contains("{n} is missing"));
        // In French and Brazilian Portuguese it is also for 0.
        for tag in ["fr", "pt_BR"] {
            let games = |one| {
                let games = plural("{n} game", "{n} games", &[one, "{n} x"]);
                mistakes(tag, &file(tag, vec![games])).join("\n")
            };
            assert_eq!(games("{n} y"), "");
            assert!(games("y").contains("{n} is missing"), "{tag}");
        }
        // What is not used may be wrong.
        assert_eq!(
            check(Entry {
                fuzzy: true,
                ..entry("Open {app}", &["Deschide"])
            }),
            ""
        );
        let mut wrong = file("ro", Vec::new());
        wrong.header.text[0] = wrong.header.text[0]
            .replace("nplurals=3", "nplurals=2")
            .replace(": ro", ": de");
        assert_eq!(mistakes("ro", &wrong).len(), 2);
        assert!(mistakes("xx", &wrong)[0].contains("languages.rs"));
    }
}
