//! Reading and writing PO files (the format of GNU gettext, which Poedit, Weblate and the others use).

use std::fmt::Write as _;

use crate::plural::Plurals;

/// What a text is found by: its context and the English text.
pub type Key = (Option<String>, String);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// `# `: the translator's own notes.
    pub notes: Vec<String>,
    /// `#. `: from the code, for the translator.
    pub comments: Vec<String>,
    /// `#: `: the files it comes from.
    pub files: Vec<String>,
    /// `#, `, without `fuzzy`.
    pub flags: Vec<String>,
    /// The English text has changed since: the translation is not used until somebody looks at it.
    pub fuzzy: bool,
    /// `#| `: the English text the translation was made for, as it stands in the file.
    pub previous: Vec<String>,
    pub context: Option<String>,
    pub id: String,
    pub plural: Option<String>,
    /// The translation, one for each plural form; empty while there is none.
    pub text: Vec<String>,
    /// `#~ `: no longer in the app, kept in case it comes back.
    pub obsolete: bool,
}

impl Entry {
    pub fn key(&self) -> Key {
        (self.context.clone(), self.id.clone())
    }

    pub fn is_translated(&self) -> bool {
        !self.text.is_empty() && self.text.iter().all(|t| !t.is_empty())
    }
}

/// A PO file or the template.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    /// The entry without an English text: notes about the file, and `Name: value` lines as its
    /// translation.
    pub header: Entry,
    pub entries: Vec<Entry>,
}

impl Catalog {
    pub fn field(&self, name: &str) -> Option<&str> {
        let lines = self.header.text.first()?.lines();
        lines
            .filter_map(|l| l.split_once(':'))
            .find(|(key, _)| *key == name)
            .map(|(_, v)| v.trim())
    }

    /// Equal apart from the order and what is only for people.
    pub fn same_texts(&self, other: &Self) -> bool {
        let bare = |c: &Self| {
            let entries = c.entries.iter().map(|e| Entry {
                context: e.context.clone(),
                id: e.id.clone(),
                plural: e.plural.clone(),
                text: e.text.clone(),
                fuzzy: e.fuzzy,
                obsolete: e.obsolete,
                ..Entry::default()
            });
            let mut entries: Vec<Entry> = entries.collect();
            entries.sort_by_key(|e| (e.key(), e.obsolete));
            entries
        };
        bare(self) == bare(other)
    }

    pub fn parse(source: &str) -> Result<Self, String> {
        let mut catalog = Self::default();
        let mut reader = Reader::default();
        for (i, line) in source.trim_start_matches('\u{feff}').lines().enumerate() {
            let at = |e: String| format!("line {}: {e}", i + 1);
            if let Some(done) = reader.line(line.trim()).map_err(at)? {
                catalog.add(done).map_err(at)?;
            }
        }
        if let Some(last) = reader.finish()? {
            catalog.add(last)?;
        }
        Ok(catalog)
    }

    fn add(&mut self, entry: Entry) -> Result<(), String> {
        if entry.id.is_empty() && entry.context.is_none() {
            if !self.entries.is_empty() || !self.header.text.is_empty() {
                return Err("an entry without msgid".into());
            }
            self.header = entry;
            return Ok(());
        }
        let same = |e: &Entry| e.obsolete == entry.obsolete && e.key() == entry.key();
        if self.entries.iter().any(same) {
            return Err(format!("“{}” is there twice", entry.id));
        }
        self.entries.push(entry);
        Ok(())
    }
}

/// One long line for each text, cut only after its own line breaks: the differences stay small.
impl std::fmt::Display for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A plural without a translation gets as many empty forms as the language has; the template,
        // which has no language, two.
        let rule = self.field("Plural-Forms").map(Plurals::parse);
        let forms = rule.and_then(Result::ok).map_or(2, |p| p.count);
        write_entry(f, &self.header, forms)?;
        let (gone, used): (Vec<_>, Vec<_>) = self.entries.iter().partition(|e| e.obsolete);
        for entry in used.into_iter().chain(gone) {
            f.write_char('\n')?;
            write_entry(f, entry, forms)?;
        }
        Ok(())
    }
}

fn write_entry(f: &mut std::fmt::Formatter<'_>, e: &Entry, forms: usize) -> std::fmt::Result {
    for note in &e.notes {
        writeln!(f, "{}", format!("# {note}").trim_end())?;
    }
    for comment in &e.comments {
        writeln!(f, "#. {comment}")?;
    }
    for file in &e.files {
        writeln!(f, "#: {file}")?;
    }
    let fuzzy = e.fuzzy.then_some("fuzzy");
    let flags: Vec<&str> = fuzzy
        .into_iter()
        .chain(e.flags.iter().map(String::as_str))
        .collect();
    if !flags.is_empty() {
        writeln!(f, "#, {}", flags.join(", "))?;
    }
    let gone = if e.obsolete { "#~ " } else { "" };
    for line in &e.previous {
        writeln!(f, "{}| {line}", if e.obsolete { "#~" } else { "#" })?;
    }
    if let Some(context) = &e.context {
        write_text(f, gone, "msgctxt", context)?;
    }
    write_text(f, gone, "msgid", &e.id)?;
    let first = e.text.first().map_or("", String::as_str);
    match &e.plural {
        None => write_text(f, gone, "msgstr", first),
        Some(plural) => {
            write_text(f, gone, "msgid_plural", plural)?;
            // A translation has its own number of forms: a wrong one stays visible as a mistake.
            let forms = if e.text.is_empty() {
                forms
            } else {
                e.text.len()
            };
            for i in 0..forms {
                let text = e.text.get(i).map_or("", String::as_str);
                write_text(f, gone, &format!("msgstr[{i}]"), text)?;
            }
            Ok(())
        }
    }
}

fn write_text(
    f: &mut std::fmt::Formatter<'_>,
    gone: &str,
    keyword: &str,
    text: &str,
) -> std::fmt::Result {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    match lines[..] {
        [] => writeln!(f, "{gone}{keyword} \"\""),
        [line] => writeln!(f, "{gone}{keyword} {}", quote(line)),
        _ => {
            writeln!(f, "{gone}{keyword} \"\"")?;
            lines
                .iter()
                .try_for_each(|l| writeln!(f, "{gone}{}", quote(l)))
        }
    }
}

pub fn quote(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{}\"", escaped.replace('\n', "\\n").replace('\t', "\\t"))
}

fn unquote(quoted: &str) -> Result<String, String> {
    let bad = || format!("not a text in quotes: {quoted}");
    let inner = quoted
        .strip_prefix('"')
        .and_then(|q| q.strip_suffix('"'))
        .ok_or_else(bad)?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '"' => return Err(bad()),
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some(c @ ('"' | '\\')) => c,
                _ => return Err(bad()),
            },
            c => c,
        });
    }
    Ok(out)
}

/// The text that the next line in quotes continues.
#[derive(Clone, Copy, Default)]
enum Part {
    #[default]
    None,
    Context,
    Id,
    Plural,
    Text,
}

#[derive(Default)]
struct Reader {
    entry: Entry,
    part: Part,
    has_id: bool,
}

impl Reader {
    /// Returns the entry that ends before this line.
    fn line(&mut self, line: &str) -> Result<Option<Entry>, String> {
        if line.is_empty() {
            return self.finish();
        }
        let (line, obsolete) = match line.strip_prefix("#~") {
            Some(rest) if !rest.starts_with('|') => (rest.trim_start(), true),
            Some(rest) => return self.comment(rest, true),
            None => (line, false),
        };
        if let Some(comment) = line.strip_prefix('#') {
            return self.comment(comment, false);
        }
        if line.starts_with('"') {
            let more = unquote(line)?;
            match self.part {
                Part::None => return Err("a text without a keyword".into()),
                Part::Context => self.entry.context.get_or_insert_default().push_str(&more),
                Part::Id => self.entry.id.push_str(&more),
                Part::Plural => self.entry.plural.get_or_insert_default().push_str(&more),
                Part::Text => {
                    if let Some(last) = self.entry.text.last_mut() {
                        last.push_str(&more);
                    }
                }
            }
            return Ok(None);
        }
        let (keyword, text) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| format!("not understood: {line}"))?;
        let text = unquote(text.trim_start())?;
        // Entries need no empty line between them.
        let starts = match keyword {
            "msgctxt" => true,
            "msgid" => !matches!(self.part, Part::Context),
            _ => false,
        };
        let done = if starts { self.next()? } else { None };
        self.entry.obsolete |= obsolete;
        self.part = match keyword {
            "msgctxt" => {
                self.entry.context = Some(text);
                Part::Context
            }
            "msgid" => {
                self.has_id = true;
                self.entry.id = text;
                Part::Id
            }
            "msgid_plural" if matches!(self.part, Part::Id) => {
                self.entry.plural = Some(text);
                Part::Plural
            }
            "msgstr" if matches!(self.part, Part::Id) => {
                self.entry.text = vec![text];
                Part::Text
            }
            _ if keyword == format!("msgstr[{}]", self.entry.text.len())
                && self.entry.plural.is_some() =>
            {
                self.entry.text.push(text);
                Part::Text
            }
            _ => return Err(format!("{keyword} does not belong here")),
        };
        Ok(done)
    }

    fn comment(&mut self, comment: &str, obsolete: bool) -> Result<Option<Entry>, String> {
        let done = self.next()?;
        let e = &mut self.entry;
        e.obsolete |= obsolete;
        let rest = |prefix: char| comment.strip_prefix(prefix).map(str::trim);
        if let Some(line) = rest('.') {
            e.comments.push(line.to_owned());
        } else if let Some(files) = rest(':') {
            e.files.extend(files.split_whitespace().map(str::to_owned));
        } else if let Some(flags) = rest(',') {
            for flag in flags.split(',').map(str::trim) {
                match flag {
                    "fuzzy" => e.fuzzy = true,
                    flag => e.flags.push(flag.to_owned()),
                }
            }
        } else if let Some(line) = rest('|') {
            e.previous.push(line.to_owned());
        } else {
            e.notes.push(comment.trim().to_owned());
        }
        Ok(done)
    }

    /// The entry so far, if its translation has been read.
    fn next(&mut self) -> Result<Option<Entry>, String> {
        match self.part {
            Part::None => Ok(None),
            Part::Text => self.finish(),
            _ => Err("the entry before has no msgstr".into()),
        }
    }

    fn finish(&mut self) -> Result<Option<Entry>, String> {
        let Self {
            mut entry,
            part,
            has_id,
        } = std::mem::take(self);
        match part {
            Part::None => Ok(None),
            Part::Text if has_id => {
                if !entry.is_translated() && entry.text.iter().all(String::is_empty) {
                    entry.text.clear();
                }
                Ok(Some(entry))
            }
            _ => Err("an entry without msgstr".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"# Notes about the file
msgid ""
msgstr ""
"Language: ro\n"
"Plural-Forms: nplurals=3; plural=(n==1 ? 0 : 1);\n"

# mine
#. Button
#: a.rs
msgctxt "verb"
msgid "Open \"{app}\""
msgstr "Deschide „{app}”"

#, fuzzy, c-format
#| msgid "{n} file"
msgid "{n} game"
msgid_plural "{n} games"
msgstr[0] "{n} joc"
msgstr[1] "{n} jocuri"
msgstr[2] "{n} de jocuri"

#: b.rs
msgid ""
"Two\n"
"lines"
msgstr ""

#~ msgid "Gone"
#~ msgstr "Dispărut"
"#;

    #[test]
    fn writes_what_it_read() {
        let c = Catalog::parse(FILE).unwrap();
        assert_eq!(c.field("Language"), Some("ro"));
        assert_eq!(c.entries.len(), 4);
        assert_eq!(c.entries[0].id, "Open \"{app}\"");
        assert!(c.entries[1].fuzzy && c.entries[1].flags == ["c-format"]);
        assert_eq!(c.entries[1].text.len(), 3);
        assert_eq!(c.entries[2].id, "Two\nlines");
        assert!(!c.entries[2].is_translated());
        assert!(c.entries[3].obsolete);
        assert_eq!(c.to_string(), FILE);
    }

    /// Chinese has one form: no empty second one is added to it.
    #[test]
    fn writes_as_many_forms_as_the_language_has() {
        let file = |forms: &str, plural: &str| {
            format!(
                "msgid \"\"\nmsgstr \"Plural-Forms: {forms}\\n\"\n\nmsgid \"{{n}} game\"\n\
                 msgid_plural \"{{n}} games\"\n{plural}\nmsgid \"x\"\nmsgid_plural \"xs\"\n"
            )
        };
        let one = "nplurals=1; plural=0;";
        let zh = file(one, "msgstr[0] \"{n} 个游戏\"\n") + "msgstr[0] \"\"\n";
        let c = Catalog::parse(&zh).unwrap();
        assert_eq!(c.entries[0].text.len(), 1);
        assert!(c.entries[1].text.is_empty());
        assert_eq!(c.to_string(), zh);
        // The template, without the header, has two empty ones.
        let three = "nplurals=3; plural=(n==1 ? 0 : (n==0 || (n%100 > 0 && n%100 < 20)) ? 1 : 2);";
        let ro = file(
            three,
            "msgstr[0] \"un joc\"\nmsgstr[1] \"{n} jocuri\"\nmsgstr[2] \"{n} de jocuri\"\n",
        );
        let ro = ro + "msgstr[0] \"\"\nmsgstr[1] \"\"\nmsgstr[2] \"\"\n";
        assert_eq!(Catalog::parse(&ro).unwrap().to_string(), ro);
        let mut template = Catalog::parse(&ro).unwrap();
        template.header.text.clear();
        assert!(
            template
                .to_string()
                .ends_with("msgstr[0] \"\"\nmsgstr[1] \"\"\n")
        );
    }

    #[test]
    fn reads_what_other_tools_write() {
        // Cut lines, several files in one line, no empty line in between, Windows line ends.
        let text = "msgid \"\"\r\nmsgstr \"Language: ro\\n\"\r\n#: a.rs b.rs\r\nmsgid \"\"\r\n\"One \"\r\n\
                    \"two\"\r\nmsgstr \"Unu \"\r\n\"doi\"\r\nmsgid \"x\"\r\nmsgstr \"\"\r\n";
        let c = Catalog::parse(text).unwrap();
        assert_eq!(
            (c.entries[0].id.as_str(), &c.entries[0].text[..]),
            ("One two", &["Unu doi".to_owned()][..])
        );
        assert_eq!(c.entries[0].files, ["a.rs", "b.rs"]);
        assert_eq!(c.entries[1].id, "x");
    }

    #[test]
    fn names_the_line_of_a_mistake() {
        for (text, line) in [
            ("msgid \"a\"\nmsgstr \"b", "line 2"),
            ("msgid \"a\"\nmsgstr \"b \"c\"\"", "line 2"),
            ("msgid \"a\"\n\nmsgstr \"b\"", "line 2"),
            ("msgid \"a\"\nmsgstr[0] \"b\"", "line 2"),
            (
                "msgid \"a\"\nmsgstr \"b\"\n\nmsgid \"a\"\nmsgstr \"b\"\n\n",
                "line 6",
            ),
            ("hello", "line 1"),
            ("\"a\"", "line 1"),
        ] {
            let e = Catalog::parse(text).unwrap_err();
            assert!(e.starts_with(line), "{text:?}: {e}");
        }
        assert!(Catalog::parse("msgid \"a\"").is_err());
    }
}
