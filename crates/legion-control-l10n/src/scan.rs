//! Finds the texts in the Rust sources: what `tr!`, `trn!`, `marked!` and `texts!` of the app's `i18n`
//! module mark for translation, and what looks like a text but is not marked.
//!
//! The translators get, for each text: where it shows (the `//! Translators:` line of its file and the
//! `// ---- section ----` above it), the `///` comment of the text or of the function it is in, and a
//! `// Translators:` comment right before it.

use crate::po::Entry;

const MARK: &str = "Translators:";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    /// `//!`
    FileDoc(String),
    /// `///`
    Doc(String),
    Comment(String),
    Text(String),
    Word(String),
    Sign(char),
}

struct Lexer<'a> {
    rest: &'a str,
    line: usize,
    tokens: Vec<(Token, usize)>,
}

/// The tokens with their lines. Reads what `cargo fmt` accepts; it does not look for mistakes.
fn tokens(source: &str) -> Vec<(Token, usize)> {
    let mut lexer = Lexer {
        rest: source,
        line: 1,
        tokens: Vec::new(),
    };
    while !lexer.rest.is_empty() {
        lexer.next();
    }
    lexer.tokens
}

impl Lexer<'_> {
    fn skip(&mut self, bytes: usize) {
        let (skipped, rest) = self.rest.split_at(bytes);
        self.line += skipped.matches('\n').count();
        self.rest = rest;
    }

    fn push(&mut self, token: Token, bytes: usize) {
        self.tokens.push((token, self.line));
        self.skip(bytes);
    }

    fn next(&mut self) {
        let rest = self.rest;
        let first = rest.chars().next().unwrap_or_default();
        if let Some(comment) = rest.strip_prefix("//") {
            let comment = comment.lines().next().unwrap_or_default();
            let len = 2 + comment.len();
            let text = |c: &str| c.trim().to_owned();
            let token = match comment.as_bytes().first() {
                Some(b'!') => Token::FileDoc(text(&comment[1..])),
                Some(b'/') => Token::Doc(text(&comment[1..])),
                _ => Token::Comment(text(comment)),
            };
            self.push(token, len);
        } else if rest.starts_with("/*") {
            self.skip(rest.find("*/").map_or(rest.len(), |i| i + 2));
        } else if let Some((text, len)) = string(rest) {
            self.push(Token::Text(text), len);
        } else if first == '\'' {
            // 'a' or '\n', but not the lifetime 'a.
            let mut chars = rest.char_indices().skip(1);
            let len = match chars.next() {
                Some((_, '\\')) => rest[3..].find('\'').map_or(1, |i| i + 4),
                _ => chars
                    .next()
                    .filter(|(_, c)| *c == '\'')
                    .map_or(1, |(i, _)| i + 1),
            };
            self.skip(len);
        } else if first.is_alphanumeric() || first == '_' {
            let len = rest
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            self.push(Token::Word(rest[..len].to_owned()), len);
        } else if first.is_whitespace() {
            self.skip(first.len_utf8());
        } else {
            self.push(Token::Sign(first), first.len_utf8());
        }
    }
}

/// A string at the start of `source`: its value, and its length in the source.
fn string(source: &str) -> Option<(String, usize)> {
    let body = source.trim_start_matches(['b', 'c']);
    let prefix = source.len() - body.len();
    if prefix > 1 {
        return None;
    }
    if let Some(raw) = body.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        let text = raw[hashes..].strip_prefix('"')?;
        let end = text.find(&format!("\"{}", "#".repeat(hashes)))?;
        return Some((text[..end].to_owned(), prefix + 3 + 2 * hashes + end));
    }
    let text = body.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, prefix + 2 + i)),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '\n' => while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {},
                'u' => {
                    let code: String = chars
                        .by_ref()
                        .map(|(_, c)| c)
                        .take_while(|c| *c != '}')
                        .collect();
                    let code = u32::from_str_radix(code.trim_start_matches('{'), 16).ok()?;
                    out.push(char::from_u32(code)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// The tokens of the app itself: without `#[cfg(test)]` items and attributes.
fn without_tests(tokens: Vec<(Token, usize)>) -> Vec<(Token, usize)> {
    let word =
        |t: Option<&(Token, usize)>, w: &str| matches!(t, Some((Token::Word(x), _)) if x == w);
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let inner = matches!(tokens.get(i + 1), Some((Token::Sign('!'), _)));
        let open = i + 1 + usize::from(inner);
        if tokens[i].0 != Token::Sign('#')
            || !matches!(tokens.get(open), Some((Token::Sign('['), _)))
        {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        }
        let test = word(tokens.get(open + 1), "cfg") && word(tokens.get(open + 3), "test");
        i = group_end(&tokens, open);
        if test {
            // Up to the end of the item: its block, or a semicolon.
            while i < tokens.len() {
                match tokens[i].0 {
                    Token::Sign('{') => {
                        i = group_end(&tokens, i);
                        break;
                    }
                    Token::Sign('(' | '[') => i = group_end(&tokens, i),
                    Token::Sign(';') => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
        }
    }
    out
}

/// The place after the bracket that closes the one at `open`.
fn group_end(tokens: &[(Token, usize)], open: usize) -> usize {
    let mut depth = 0;
    for (i, (token, _)) in tokens.iter().enumerate().skip(open) {
        match token {
            Token::Sign('(' | '[' | '{') => depth += 1,
            Token::Sign(')' | ']' | '}') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return i + 1;
        }
    }
    tokens.len()
}

/// `name!` at `i`: the place of its opening bracket.
fn macro_at(tokens: &[(Token, usize)], i: usize) -> Option<(&str, usize)> {
    let (Token::Word(name), _) = &tokens[i] else {
        return None;
    };
    let bang = matches!(tokens.get(i + 1)?.0, Token::Sign('!'));
    let open = matches!(tokens.get(i + 2)?.0, Token::Sign('(' | '[' | '{'));
    (bang && open).then_some((name.as_str(), i + 2))
}

/// The texts of `file` that are marked for translation, in their order.
pub fn texts(file: &str, source: &str) -> Result<Vec<Entry>, String> {
    let tokens = without_tests(tokens(source));
    let mut finder = Finder {
        file,
        place: file_note(&tokens),
        ..Finder::default()
    };
    let mut i = 0;
    while i < tokens.len() {
        i = finder.look(&tokens, i)?;
    }
    Ok(finder.found)
}

#[derive(Default)]
struct Finder<'a> {
    file: &'a str,
    /// Where the texts of the file show.
    place: String,
    section: Option<String>,
    /// The doc comment so far.
    doc: Vec<String>,
    /// The `// Translators:` comment so far.
    note: Vec<String>,
    /// The doc comment of the function around, and where the function ends.
    function: (Vec<String>, usize),
    found: Vec<Entry>,
}

impl Finder<'_> {
    fn comment(&mut self, c: &str) {
        let section = c
            .strip_prefix("---- ")
            .and_then(|c| c.strip_suffix(" ----"));
        if let Some(name) = section {
            let mut letters = name.chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            self.section = Some(first.chain(letters).collect());
        } else if let Some(first) = c.strip_prefix(MARK) {
            self.note = vec![first.trim().to_owned()];
        } else if !self.note.is_empty() {
            self.note.push(c.to_owned());
        }
    }

    /// Returns where to go on.
    fn look(&mut self, tokens: &[(Token, usize)], i: usize) -> Result<usize, String> {
        match &tokens[i].0 {
            Token::Comment(c) => self.comment(c),
            Token::Doc(line) => self.doc.push(line.clone()),
            Token::Word(word) if word == "fn" => {
                let body = |j: &usize| matches!(tokens[*j].0, Token::Sign('{' | ';'));
                let end = (i..tokens.len())
                    .find(body)
                    .map_or(i, |b| group_end(tokens, b));
                self.function = (std::mem::take(&mut self.doc), end);
            }
            // It was about something else.
            Token::Sign(';' | '{' | '}') => self.doc.clear(),
            _ => {}
        }
        let Some((name, open)) = macro_at(tokens, i) else {
            return Ok(i + 1);
        };
        match name {
            "texts" => {
                let end = group_end(tokens, open);
                self.doc.clear();
                for j in open + 1..end {
                    match &tokens[j].0 {
                        Token::Doc(line) => self.doc.push(line.clone()),
                        Token::Sign('=') => {
                            let doc = std::mem::take(&mut self.doc);
                            self.add(&doc, tokens, j + 1, false)?;
                        }
                        _ => {}
                    }
                }
                Ok(end)
            }
            "tr" | "trn" | "marked" => {
                let mut start = open + 1;
                if name == "trn" {
                    // After the number, which may be a call with commas.
                    while !matches!(tokens[start].0, Token::Sign(',')) {
                        let opens = matches!(tokens[start].0, Token::Sign('(' | '[' | '{'));
                        start = if opens {
                            group_end(tokens, start)
                        } else {
                            start + 1
                        };
                    }
                    start += 1;
                }
                let doc = if i < self.function.1 {
                    self.function.0.clone()
                } else {
                    Vec::new()
                };
                while let Token::Comment(c) = &tokens[start].0 {
                    self.comment(c);
                    start += 1;
                }
                self.add(&doc, tokens, start, name == "trn")?;
                // Not past it: a value can have texts of its own.
                Ok(start + 1)
            }
            _ => Ok(i + 1),
        }
    }

    fn add(
        &mut self,
        doc: &[String],
        tokens: &[(Token, usize)],
        start: usize,
        plural: bool,
    ) -> Result<(), String> {
        let line = tokens[start - 1].1;
        let message = message(&tokens[start..], plural);
        let mut entry = message.map_err(|e| format!("{}:{line}: {e}", self.file))?;
        let place = match &self.section {
            Some(section) if self.place.is_empty() => format!("{section}."),
            Some(section) => format!("{}: {section}.", self.place),
            None if self.place.is_empty() => String::new(),
            None => format!("{}.", self.place),
        };
        let note = std::mem::take(&mut self.note);
        // One line for each place: the same text may have several.
        let comment = [vec![place], doc.to_vec(), note].concat().join(" ");
        entry.comments = vec![plain(comment.trim())];
        entry.comments.retain(|c| !c.is_empty());
        entry.files = vec![self.file.to_owned()];
        self.found.push(entry);
        Ok(())
    }
}

/// `["context" |] "text"`, and for a plural `, "texts"`.
fn message(tokens: &[(Token, usize)], plural: bool) -> Result<Entry, &'static str> {
    let text = |i: usize| match tokens.get(i) {
        Some((Token::Text(t), _)) => Ok(t.clone()),
        _ => Err("a text for translation has to be written out here"),
    };
    let mut entry = Entry {
        id: text(0)?,
        ..Entry::default()
    };
    let mut next = 1;
    if matches!(tokens.get(1), Some((Token::Sign('|'), _))) {
        entry.context = Some(std::mem::replace(&mut entry.id, text(2)?));
        next = 3;
    }
    if plural {
        entry.plural = Some(text(next + 1)?);
    }
    if entry.id.is_empty() {
        return Err("an empty text");
    }
    Ok(entry)
}

fn file_note(tokens: &[(Token, usize)]) -> String {
    let docs = tokens.iter().map_while(|(t, _)| match t {
        Token::FileDoc(line) => Some(line.as_str()),
        _ => None,
    });
    let from = docs
        .skip_while(|l| !l.starts_with(MARK))
        .take_while(|l| !l.is_empty());
    let note = from.collect::<Vec<_>>().join(" ");
    note.trim_start_matches(MARK)
        .trim()
        .trim_end_matches('.')
        .to_owned()
}

/// Without the links of a doc comment.
fn plain(comment: &str) -> String {
    comment.replace("[`", "").replace("`]", "").replace('`', "")
}

/// Macros and functions whose texts the user never sees: logs, the command line, programming errors.
const NOT_SHOWN: [&str; 23] = [
    "tr",
    "trn",
    "marked",
    "texts",
    "verbatim",
    "trace",
    "debug",
    "info",
    "warn",
    "error",
    "eprintln",
    "println",
    "panic",
    "unreachable",
    "assert",
    "assert_eq",
    "debug_assert",
    "anyhow",
    "bail",
    "concat",
    "env",
    "expect",
    "context",
];

/// `fn demo_…`: what the demo shows in place of the user's own data.
fn is_demo(tokens: &[(Token, usize)]) -> bool {
    matches!(tokens, [(Token::Word(word), _), (Token::Word(name), _), ..]
        if word == "fn" && name.starts_with("demo"))
}

/// Texts that nobody can translate, with their lines: in no macro above, and with words in them.
pub fn unmarked(source: &str) -> Vec<(usize, String)> {
    let tokens = without_tests(tokens(source));
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let call = match (&tokens[i].0, tokens.get(i + 1)) {
            (Token::Word(name), Some((Token::Sign('('), _))) => Some((name.as_str(), i + 1)),
            _ => macro_at(&tokens, i),
        };
        if let Some((_, open)) = call.filter(|(name, _)| NOT_SHOWN.contains(name)) {
            i = group_end(&tokens, open);
            continue;
        }
        if is_demo(&tokens[i..]) {
            let body = |j: &usize| matches!(tokens[*j].0, Token::Sign('{' | ';'));
            let body = (i..tokens.len()).find(body);
            i = body.map_or(tokens.len(), |body| group_end(&tokens, body));
            continue;
        }
        if let (Token::Text(text), line) = &tokens[i]
            && has_words(text)
        {
            out.push((*line, text.clone()));
        }
        i += 1;
    }
    out
}

/// "Plugged in", "Off", "{n} apps": a capitalised word, or two things of which one is a word. Not
/// `gtk-theme`, `org.gnome.Shell`, `GetDevices`, `Cached:`, `/sys/class` or `{kind} · {name}`.
fn has_words(text: &str) -> bool {
    let bare = |w: &str| -> String {
        let around = |c: char| c.is_ascii_punctuation() || "…“”’·×".contains(c);
        w.trim_matches(around).to_owned()
    };
    let is_word = |w: &&str| {
        let word = bare(w);
        word.chars().count() > 1
            && !w
                .trim_start_matches(['(', '+'])
                .starts_with(['{', '/', '-', '<', '.'])
            && word
                .chars()
                .all(|c| c.is_alphabetic() || "-’'/".contains(c))
    };
    let parts: Vec<&str> = text.split_whitespace().collect();
    if let [word] = parts[..] {
        let mut letters = word.chars();
        return is_word(&word)
            && !word.ends_with([':', '='])
            && letters.next().is_some_and(char::is_uppercase)
            && letters.all(|c| !c.is_uppercase());
    }
    parts.iter().any(is_word)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r##"//! Texts of the page.
//!
//! Translators: Settings page.

// ---- about ----
texts! {
    /// Button. At most 12 letters.
    pub const OPEN: &str = "verb" | "Open";
    // For developers.
    const LONG: &str = "Two \
         parts";
}

/// "3 games".
pub fn games(n: usize) -> String {
    let c = 'x';
    // Translators: {name} is a person.
    tr!("Hello, {name}", name = tr!("you"));
    trn!(f(n, 1), // Translators: Found ones.
        "{n} game", "{n} games")
}

fn other<'a>() { tr!("No comment") }

#[cfg(test)]
mod tests {
    fn f() { tr!("Not this one") }
}
"##;

    #[test]
    fn collects_texts_with_their_comments() {
        let found = texts("a.rs", SOURCE).unwrap();
        let ids: Vec<&str> = found.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Open",
                "Two parts",
                "Hello, {name}",
                "you",
                "{n} game",
                "No comment"
            ]
        );
        assert_eq!(found[0].context.as_deref(), Some("verb"));
        let place = "Settings page: About.";
        let comment = |i: usize| found[i].comments.join("\n").replace(place, "@");
        assert_eq!(comment(0), "@ Button. At most 12 letters.");
        assert_eq!(comment(1), "@");
        assert_eq!(comment(2), "@ \"3 games\". {name} is a person.");
        assert_eq!(found[4].plural.as_deref(), Some("{n} games"));
        assert_eq!(comment(4), "@ \"3 games\". Found ones.");
        assert_eq!(comment(5), "@");
        assert!(texts("a.rs", "fn f() { tr!(NAME) }").is_err());
        assert!(texts("a.rs", "fn f() { trn!(n, \"one\") }").is_err());
    }

    #[test]
    fn finds_texts_nobody_can_translate() {
        let source = r#"
            #[doc = "Not shown"]
            fn f() {
                label("Off"); label("{n} apps"); label("Plugged in");
                tr!("Marked"); verbatim!("Legion Control"); tracing::warn!("Went wrong: {e}");
                x.expect("a good reason"); css("set-row"); bus("org.gnome.Shell"); join(" · ");
                path("/sys/class"); call("GetDevices"); line("Cached:"); format!("{a} {b}"); format!("{a} (+{b})"); unit("{v:.1} / {w:.1}"); key("enable-x");
            }
            fn demo_games() { game("Hades II") }"#;
        let texts: Vec<String> = unmarked(source).into_iter().map(|(_, t)| t).collect();
        assert_eq!(texts, ["Off", "{n} apps", "Plugged in"]);
    }

    #[test]
    fn reads_every_kind_of_string() {
        let texts = |source: &str| -> Vec<String> {
            let found = tokens(source).into_iter();
            found
                .filter_map(|(t, _)| {
                    if let Token::Text(t) = t {
                        Some(t)
                    } else {
                        None
                    }
                })
                .collect()
        };
        assert_eq!(
            texts(r####""a\"b" r"c\d" r##"e"#f"## b"g" '"' "h" '\'' "i" 'a "j\u{a0}k""####),
            ["a\"b", "c\\d", "e\"#f", "g", "h", "i", "j\u{a0}k"]
        );
        assert_eq!(texts("/* \"no\" */ \"yes\" // \"no\"\n"), ["yes"]);
    }
}
