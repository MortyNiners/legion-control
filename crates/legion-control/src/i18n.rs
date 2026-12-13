//! The app's language: the macros that mark a text for translation, the catalogs that the build script
//! takes from `po/` (see `legion-control-l10n`), numbers, and which language is used.
//!
//! * [`tr!`] translates a text. `tr!("Off")` is a `&'static str`; with values it is a `String`:
//!   `tr!("Open {app}", app = name)`, or `tr!("{app} is open", app)` for a variable of that name.
//! * [`trn!`] picks the form for a number: `trn!(n, "{n} game", "{n} games")`. It fills in `{n}`. A text
//!   for 1 alone ("every second") is a `tr!`: other languages use the singular for more numbers.
//! * A context in front tells the same English word of two meanings apart: `tr!("verb" | "Open")`.
//! * [`texts!`] goes around a list of constants and makes each a function: `strings::OPEN()`.
//! * [`verbatim!`] marks what is the same in every language: names, such as the app's.
//!
//! The English text stays in the code and is what is looked up; a text without a translation shows in
//! English. Sentences are never put together from parts: languages order and bend them differently.
//! A value can be a text of its own where it stands alone, as after " · ".
//!
//! `LEGION_CONTROL_LANG` starts the app in another language, for tests and screenshots: a tag such as
//! `ro`, or `pseudo`, which is in no list. It makes every text longer, with accents and in brackets: a
//! text without them cannot be translated, and one without its last bracket is cut off.

use std::{
    cell::Cell,
    collections::HashMap,
    sync::{LazyLock, Mutex, OnceLock, RwLock},
};

/// Stored for "System default".
pub const SYSTEM: &str = "system";
const ENV: &str = "LEGION_CONTROL_LANG";
const PSEUDO: &str = "pseudo";

type Texts = HashMap<&'static str, &'static str>;

pub struct Language {
    /// As in the name of its PO file: `ro`, `pt_BR`.
    pub tag: &'static str,
    /// What its speakers call it.
    pub name: &'static str,
    decimal: &'static str,
    group: &'static str,
    /// From how many digits on they are grouped.
    group_from: usize,
    /// Around "{}".
    percent: &'static str,
    /// The plural form of the numbers below 200; after that their last two digits decide.
    plurals: &'static [u8],
    /// Written by `legion_control_l10n::embed`.
    catalog: &'static str,
    /// The catalog, once the language is used.
    texts: OnceLock<Texts>,
}

// LANGUAGES: those that can be chosen, in the order of the list, English included.
include!(concat!(env!("OUT_DIR"), "/languages.rs"));

static PSEUDO_LANGUAGE: Language = Language {
    tag: PSEUDO,
    name: PSEUDO,
    decimal: ",",
    group: "’",
    group_from: 4,
    percent: "%{}",
    plurals: &[1, 0],
    catalog: "",
    texts: OnceLock::new(),
};

static CURRENT: RwLock<Option<&'static Language>> = RwLock::new(None);
/// What the user chose.
static CHOICE: RwLock<&str> = RwLock::new(SYSTEM);

thread_local! {
    /// The language of [`in_english`], and of a test: they share one process.
    static HERE: Cell<Option<&'static Language>> = const { Cell::new(None) };
}

fn english() -> &'static Language {
    let english = LANGUAGES.iter().find(|l| l.tag == "en");
    english.expect("English is always in the list")
}

/// The language in use: English until [`start`].
pub fn language() -> &'static Language {
    if let Some(language) = HERE.get() {
        return language;
    }
    let current = CURRENT.read().unwrap_or_else(|e| e.into_inner());
    current.unwrap_or_else(english)
}

fn with<R>(language: &'static Language, f: impl FnOnce() -> R) -> R {
    let around = HERE.replace(Some(language));
    let result = f();
    HERE.set(around);
    result
}

/// Runs `f` in English: for a text that goes into a bug report.
pub fn in_english<R>(f: impl FnOnce() -> R) -> R {
    with(english(), f)
}

/// What the user chose: a language's tag or [`SYSTEM`].
pub fn choice() -> &'static str {
    *CHOICE.read().unwrap_or_else(|e| e.into_inner())
}

/// Uses what the user chose. A language that this version does not have counts as [`SYSTEM`].
pub fn choose(choice: &str) {
    let language = LANGUAGES.iter().find(|l| l.tag == choice);
    *CHOICE.write().unwrap_or_else(|e| e.into_inner()) = language.map_or(SYSTEM, |l| l.tag);
    set(language.unwrap_or_else(|| of_system(&LANGUAGES, |name| std::env::var(name).ok())));
}

/// [`choose`] for the start of the app, where [`ENV`] comes first.
pub fn start(choice: &str) {
    choose(choice);
    let Ok(wanted) = std::env::var(ENV) else {
        return;
    };
    let pseudo = (wanted == PSEUDO).then_some(&PSEUDO_LANGUAGE);
    match pseudo.or_else(|| find(&LANGUAGES, &wanted)) {
        Some(language) => set(language),
        None => tracing::warn!("{ENV}: there is no language {wanted}"),
    }
}

/// Tells Pango the language of the app where the session has another one, before GTK starts: Chinese,
/// Japanese and Korean share signs that each of them draws in its own way, and Pango goes by the
/// session's language ("、" of a Chinese text in an English session is drawn as in Japanese). Not in the
/// C locale, where Pango takes every script for the session's. Call it while no other thread runs.
pub fn tell_pango() {
    let tag = language().tag;
    let shared_signs = ["zh", "ja", "ko"].iter().any(|t| tag.starts_with(t));
    if shared_signs && std::env::var_os("PANGO_LANGUAGE").is_none() {
        // SAFETY: no other thread reads the environment yet (see above).
        unsafe { std::env::set_var("PANGO_LANGUAGE", tag.replace('_', "-").to_lowercase()) };
    }
}

/// The language of the list that [`ENV`] asks for: what a screenshot shows as chosen.
pub fn forced() -> Option<&'static str> {
    let wanted = std::env::var(ENV).ok()?;
    find(&LANGUAGES, &wanted).map(|l| l.tag)
}

fn set(language: &'static Language) {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(language);
}

/// The system's language, by the variables that gettext looks at: `LANGUAGE`, a list, counts only when
/// the locale is not the C one.
fn of_system(
    languages: &'static [Language],
    var: impl Fn(&str) -> Option<String>,
) -> &'static Language {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(set);
    let locale = locale.unwrap_or_else(|| "C".to_owned());
    if locale == "C" || locale == "POSIX" {
        return english();
    }
    let list = set("LANGUAGE").unwrap_or_default();
    // Ubuntu's list for Taiwan is "zh_TW:zh:en_US:en": that "zh" is not the simplified one.
    let mut traditional = is_traditional(&locale);
    let mut wanted = list.split(':').chain([locale.as_str()]);
    let found = wanted.find_map(|locale| {
        traditional |= is_traditional(locale);
        find(languages, locale).filter(|_| locale != "zh" || !traditional)
    });
    found.unwrap_or_else(english)
}

/// Chinese for a region that writes it in the traditional way.
fn is_traditional(locale: &str) -> bool {
    let regions = ["TW", "HK", "MO", "Hant"];
    locale.starts_with("zh") && regions.iter().any(|r| locale.contains(r))
}

/// The language for a locale such as `de_AT.UTF-8`: the same region, else the language without one,
/// else the one region that is there (`pt_PT` gets `pt_BR`). Not for traditional Chinese: the simplified
/// one is another script.
fn find(languages: &'static [Language], locale: &str) -> Option<&'static Language> {
    let locale = locale.split(['.', '@']).next()?.replace('-', "_");
    let name = locale.split('_').next()?;
    let tagged = |tag: &str| languages.iter().find(|l| l.tag == tag);
    let elsewhere = || {
        let same = |l: &&Language| l.tag.split('_').next() == Some(name);
        languages
            .iter()
            .find(same)
            .filter(|_| !is_traditional(&locale))
    };
    tagged(&locale).or_else(|| tagged(name)).or_else(elsewhere)
}

impl Language {
    fn texts(&self) -> &Texts {
        self.texts.get_or_init(|| {
            let entries = self.catalog.split('\u{1e}');
            entries.filter_map(|e| e.split_once('\u{1f}')).collect()
        })
    }

    /// The plural form for `n`.
    fn form(&self, n: u64) -> usize {
        let i = if n < 200 { n } else { 100 + n % 100 };
        self.plurals.get(i as usize).map_or(0, |&f| f.into())
    }

    fn decimal(&self, v: f64, digits: usize) -> String {
        format!("{v:.digits$}").replace('.', self.decimal)
    }

    fn integer(&self, v: u64) -> String {
        let digits = v.to_string();
        if digits.len() < self.group_from {
            return digits;
        }
        let mut out = String::with_capacity(digits.len() + digits.len() / 3 * self.group.len());
        for (i, digit) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push_str(self.group);
            }
            out.push(digit);
        }
        out
    }

    fn percent(&self, v: f64, digits: usize) -> String {
        self.percent.replace("{}", &self.decimal(v, digits))
    }
}

// ---------------------------------------------------------------------------------------------
// Numbers

/// "3.45" with as many digits after the point.
pub fn decimal(v: f64, digits: usize) -> String {
    language().decimal(v, digits)
}

/// "1 410": the thousands grouped.
pub fn integer(v: u64) -> String {
    language().integer(v)
}

/// "87 %" with as many digits after the point.
pub fn percent(v: f64, digits: usize) -> String {
    language().percent(v, digits)
}

// ---------------------------------------------------------------------------------------------
// Texts

/// What a text can be filled with. Not `f64`: how it looks depends on the language ([`decimal`]).
pub trait Value {
    fn add_to(&self, out: &mut String);
}

impl Value for str {
    fn add_to(&self, out: &mut String) {
        out.push_str(self);
    }
}

impl Value for String {
    fn add_to(&self, out: &mut String) {
        out.push_str(self);
    }
}

impl<T: Value + ?Sized> Value for &T {
    fn add_to(&self, out: &mut String) {
        (**self).add_to(out);
    }
}

macro_rules! whole_numbers {
    ($($t:ty)*) => {$(
        impl Value for $t {
            fn add_to(&self, out: &mut String) {
                out.push_str(&self.to_string());
            }
        }
    )*};
}
whole_numbers!(u8 u16 u32 u64 usize i32 i64);

/// The translation of `key`, the English text with its context in front. Called by the macros.
pub fn text(key: &'static str, english: &'static str) -> &'static str {
    let language = language();
    if language.tag == PSEUDO {
        return pseudo(english);
    }
    language.texts().get(key).copied().unwrap_or(english)
}

/// The same for a number; `key` is that of the English singular.
pub fn plural(key: &'static str, one: &'static str, more: &'static str, n: u64) -> &'static str {
    let language = language();
    let english = if n == 1 { one } else { more };
    if language.tag == PSEUDO {
        return pseudo(english);
    }
    let forms = language.texts().get(key).map(|forms| forms.split('\0'));
    let form = forms.and_then(|mut forms| forms.nth(language.form(n)));
    form.unwrap_or(english)
}

/// Every language's translation of a [`marked!`] text, with the language's tag: for a file that carries
/// them all.
pub fn all_languages(key: &'static str) -> impl Iterator<Item = (&'static str, &'static str)> {
    let found = |l: &'static Language| Some((l.tag, *l.texts().get(key)?));
    LANGUAGES.iter().filter_map(found)
}

/// Puts the values in place of their `{names}`.
pub fn fill(text: &str, values: &[(&str, &dyn Value)]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let Some((name, after)) = after.split_once('}') else {
            break;
        };
        if let Some((_, value)) = values.iter().find(|(n, _)| *n == name) {
            value.add_to(&mut out);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Stops the compiler when a `{name}` has no value or a value has no place. `n` is always there for
/// texts with a plural. If it shows, then in both: the form of the singular is also for 0 in French and for
/// 21 in Russian, so a text for 1 alone ("every second") is a [`tr!`].
pub const fn check(texts: &[&str], names: &[&str], plural: bool) {
    let mut t = 0;
    while t < texts.len() {
        let text = texts[t].as_bytes();
        let mut i = 0;
        while i < text.len() {
            assert!(text[i] != b'}', "a closing brace without its opening one");
            if text[i] == b'{' {
                let start = i + 1;
                while i < text.len() && text[i] != b'}' {
                    i += 1;
                }
                assert!(i < text.len(), "an opening brace without its closing one");
                let known = plural && i == start + 1 && text[start] == b'n';
                assert!(
                    known || contains(names, text, start, i),
                    "a name in braces has no value"
                );
            }
            i += 1;
        }
        t += 1;
    }
    let last = texts[texts.len() - 1].as_bytes();
    assert!(
        !plural || has_place(texts[0].as_bytes(), b"n") == has_place(last, b"n"),
        "the number is in only one of the two texts"
    );
    let mut n = 0;
    while n < names.len() {
        assert!(
            has_place(last, names[n].as_bytes()),
            "a value has no place in the text"
        );
        n += 1;
    }
}

const fn same(a: &[u8], text: &[u8], start: usize) -> bool {
    let mut i = 0;
    while i < a.len() && start + i < text.len() && a[i] == text[start + i] {
        i += 1;
    }
    i == a.len()
}

const fn contains(names: &[&str], text: &[u8], start: usize, end: usize) -> bool {
    let mut n = 0;
    while n < names.len() {
        if names[n].len() == end - start && same(names[n].as_bytes(), text, start) {
            return true;
        }
        n += 1;
    }
    false
}

const fn has_place(text: &[u8], name: &[u8]) -> bool {
    let mut i = 0;
    while i + name.len() + 1 < text.len() {
        if text[i] == b'{' && same(name, text, i + 1) && text[i + 1 + name.len()] == b'}' {
            return true;
        }
        i += 1;
    }
    false
}

/// A text for translation: see the [module](self).
macro_rules! tr {
    ($text:literal $(,)?) => {{
        const { $crate::i18n::check(&[$text], &[], false) };
        $crate::i18n::text($text, $text)
    }};
    ($context:literal | $text:literal $(,)?) => {{
        const { $crate::i18n::check(&[$text], &[], false) };
        $crate::i18n::text(concat!($context, "\u{4}", $text), $text)
    }};
    ($text:literal, $($name:ident $(= $value:expr)?),+ $(,)?) => {{
        const { $crate::i18n::check(&[$text], &[$(stringify!($name)),+], false) };
        $crate::i18n::fill(
            $crate::i18n::text($text, $text),
            &[$((stringify!($name), &$crate::i18n::value!($name $(= $value)?))),+],
        )
    }};
    ($context:literal | $text:literal, $($name:ident $(= $value:expr)?),+ $(,)?) => {{
        const { $crate::i18n::check(&[$text], &[$(stringify!($name)),+], false) };
        $crate::i18n::fill(
            $crate::i18n::text(concat!($context, "\u{4}", $text), $text),
            &[$((stringify!($name), &$crate::i18n::value!($name $(= $value)?))),+],
        )
    }};
}

/// A text for translation with a number in it: see the [module](self). Another `n = …` after the texts
/// shows the number in another way.
macro_rules! trn {
    ($n:expr, $one:literal, $more:literal $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::i18n::trn!(@ $n, $one, $one, $more, $(($name, $crate::i18n::value!($name $(= $value)?)),)*)
    };
    ($n:expr, $context:literal | $one:literal, $more:literal
        $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::i18n::trn!(@ $n, concat!($context, "\u{4}", $one), $one, $more,
            $(($name, $crate::i18n::value!($name $(= $value)?)),)*)
    };
    (@ $n:expr, $key:expr, $one:literal, $more:literal, $(($name:ident, $value:expr),)*) => {{
        const { $crate::i18n::check(&[$one, $more], &[$(stringify!($name)),*], true) };
        let n = $n;
        $crate::i18n::fill(
            $crate::i18n::plural($key, $one, $more, n as u64),
            &[$((stringify!($name), &$value),)* ("n", &n)],
        )
    }};
}

macro_rules! value {
    ($name:ident) => {
        $name
    };
    ($name:ident = $value:expr) => {
        $value
    };
}

/// Constants whose texts are for translation, as functions: see the [module](self). A `///` comment
/// goes to the translators, a `//` one does not.
macro_rules! texts {
    ($($(#[$meta:meta])* $vis:vis const $name:ident: &str = $($text:literal)|+;)+) => {$(
        $(#[$meta])*
        #[allow(non_snake_case)]
        $vis fn $name() -> &'static str {
            $crate::i18n::tr!($($text)|+)
        }
    )+};
}

/// Marks a text for translation but leaves it in English: the key for [`all_languages`].
macro_rules! marked {
    ($text:literal $(,)?) => {
        $text
    };
}

/// A text that is the same in every language: see the [module](self).
macro_rules! verbatim {
    ($text:literal) => {
        $text
    };
}

pub(crate) use {marked, texts, tr, trn, value, verbatim};

// ---------------------------------------------------------------------------------------------
// Pseudo language

/// `[Õöƒƒ~]`: about 40 % longer, with the `{names}` left alone.
fn pseudo(english: &'static str) -> &'static str {
    static MADE: LazyLock<Mutex<Texts>> = LazyLock::new(Mutex::default);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.entry(english)
        .or_insert_with(|| make_pseudo(english).leak())
}

fn make_pseudo(english: &str) -> String {
    const LETTERS: [&str; 2] = [
        "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "åƀçðéƒĝĥîĵķļɱñöþǫŕšţûṽŵẋýžÅƁÇÐÉƑĜĤÎĴĶĻṀÑÖÞǪŔŠŢÛṼŴẊÝŽ",
    ];
    let accent = |c: char| {
        let i = LETTERS[0].chars().position(|l| l == c);
        i.and_then(|i| LETTERS[1].chars().nth(i)).unwrap_or(c)
    };
    let mut in_name = false;
    let letters: Vec<(char, bool)> = english
        .chars()
        .map(|c| {
            in_name |= c == '{';
            let letter = (c, !in_name);
            in_name &= c != '}';
            letter
        })
        .collect();
    let own = letters.iter().filter(|(_, own)| *own).count();
    let mut missing = (own * 2).div_ceil(5);
    let mut out = String::from("[");
    for (c, own) in letters {
        if !own {
            out.push(c);
            continue;
        }
        out.push(accent(c));
        if missing > 0 && "aeiouAEIOU".contains(c) {
            out.push(accent(c.to_ascii_lowercase()));
            missing -= 1;
        }
    }
    out.extend(std::iter::repeat_n('~', missing));
    out.push(']');
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Runs `f` in the pseudo language.
    pub fn in_pseudo<R>(f: impl FnOnce() -> R) -> R {
        with(&PSEUDO_LANGUAGE, f)
    }

    /// Languages as the build script makes them, whatever is in `po/` now.
    fn languages(tags: &[&str], po: &str) -> &'static [Language] {
        let catalog = legion_control_l10n::compile_text(po).unwrap().leak();
        let all = legion_control_l10n::LANGUAGES.iter();
        let made: Vec<Language> = all
            .filter(|l| tags.contains(&l.tag))
            .map(|l| Language {
                tag: l.tag,
                name: l.name,
                decimal: l.decimal,
                group: l.group,
                group_from: l.group_from,
                percent: l.percent,
                plurals: l.rule().table().leak(),
                catalog,
                texts: OnceLock::new(),
            })
            .collect();
        made.leak()
    }

    const RO: &str = r#"
        msgid "Quit"
        msgstr "Închide"

        msgctxt "GPU"
        msgid "Off"
        msgstr "Oprit"

        msgid "Open {app}"
        msgstr "Deschide {app}"

        msgid "{app} of {total}"
        msgstr "din {total}, {app}"

        msgid "{n} game"
        msgid_plural "{n} games"
        msgstr[0] "un joc"
        msgstr[1] "{n} jocuri"
        msgstr[2] "{n} de jocuri"

        #, fuzzy
        msgid "Cancel"
        msgstr "Greșit"
    "#;

    fn games(n: u32) -> String {
        trn!(n, "{n} game", "{n} games")
    }

    #[test]
    fn english_is_what_the_code_says() {
        assert_eq!(tr!("Quit"), "Quit");
        assert_eq!(tr!("GPU" | "Off"), "Off");
        let app = "Blender";
        assert_eq!(tr!("Open {app}", app), "Open Blender");
        assert_eq!(tr!("{app} of {total}", app = 1, total = "2"), "1 of 2");
        assert_eq!([0, 1, 2].map(games), ["0 games", "1 game", "2 games"]);
        let many = trn!(1234u32, "{n} cycle", "{n} cycles", n = integer(1234));
        assert_eq!(many, "1 234 cycles");
    }

    #[test]
    fn looks_texts_up_one_by_one() {
        let ro = &languages(&["ro"], RO)[0];
        with(ro, || {
            assert_eq!(tr!("Quit"), "Închide");
            assert_eq!(tr!("GPU" | "Off"), "Oprit");
            assert_eq!(tr!("Off"), "Off", "another meaning");
            assert_eq!(tr!("Cancel"), "Cancel", "to be checked: not used");
            assert_eq!(tr!("Not there"), "Not there");
            assert_eq!(tr!("Open {app}", app = "Blender"), "Deschide Blender");
            assert_eq!(tr!("{app} of {total}", app = 1, total = 2), "din 2, 1");
            let shown = [1, 2, 19, 20, 101, 220].map(games);
            let want = [
                "un joc",
                "2 jocuri",
                "19 jocuri",
                "20 de jocuri",
                "101 jocuri",
                "220 de jocuri",
            ];
            assert_eq!(shown, want);
            assert_eq!(
                tr!("{x} left", x = "{app}"),
                "{app} left",
                "a value is not a text"
            );
        });
    }

    #[test]
    fn numbers_follow_the_language() {
        let show = |tag: &str| {
            let language = &languages(&[tag], "")[0];
            with(language, || {
                [
                    integer(1410),
                    integer(25_600),
                    decimal(3.456, 2),
                    percent(87.4, 0),
                    percent(2.25, 1),
                ]
            })
        };
        assert_eq!(show("en"), ["1 410", "25 600", "3.46", "87 %", "2.2 %"]);
        assert_eq!(
            show("ro"),
            ["1.410", "25.600", "3,46", "87\u{a0}%", "2,2\u{a0}%"]
        );
        assert_eq!(show("pl"), ["1410", "25\u{a0}600", "3,46", "87%", "2,2%"]);
        assert_eq!(show("tr"), ["1.410", "25.600", "3,46", "%87", "%2,2"]);
        assert_eq!(show("zh_CN"), ["1,410", "25,600", "3.46", "87%", "2.2%"]);
        assert_eq!(decimal(-0.5, 1), "-0.5");
        assert_eq!(integer(999), "999");
        assert_eq!(integer(1_000_000), "1 000 000");
    }

    #[test]
    fn the_system_decides_by_its_locale() {
        let tags = [
            "de", "en", "es", "fr", "it", "pl", "pt_BR", "ro", "ru", "zh_CN",
        ];
        let all = languages(&tags, "");
        let tag = |vars: &[(&str, &str)]| {
            let var = |name: &str| {
                vars.iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
            };
            of_system(all, var).tag
        };
        for (lang, want) in [
            ("ro_RO.UTF-8", "ro"),
            ("ro_MD.UTF-8", "ro"),
            ("de_DE.UTF-8", "de"),
            ("de_AT.UTF-8@euro", "de"),
            ("de_CH.UTF-8", "de"),
            ("es_ES.UTF-8", "es"),
            ("es_MX.UTF-8", "es"),
            ("fr_FR.UTF-8", "fr"),
            ("fr_CA.UTF-8", "fr"),
            ("it_IT.UTF-8", "it"),
            ("pl_PL.UTF-8", "pl"),
            ("ru_RU.UTF-8", "ru"),
            ("ru_UA.UTF-8", "ru"),
            ("pt_BR.UTF-8", "pt_BR"),
            ("pt_PT.UTF-8", "pt_BR"),
            ("pt", "pt_BR"),
            ("zh_CN.UTF-8", "zh_CN"),
            ("zh_SG.UTF-8", "zh_CN"),
            ("zh_TW.UTF-8", "en"),
            ("zh_HK.UTF-8", "en"),
            ("en_GB.UTF-8", "en"),
            ("el_GR.UTF-8", "en"),
            ("C.UTF-8", "en"),
            ("C", "en"),
            ("", "en"),
        ] {
            assert_eq!(tag(&[("LANG", lang)]), want, "{lang}");
        }
        assert_eq!(tag(&[]), "en");
        assert_eq!(
            tag(&[("LANG", "en_US.UTF-8"), ("LC_MESSAGES", "ro_RO.UTF-8")]),
            "ro"
        );
        assert_eq!(
            tag(&[("LANG", "ro_RO.UTF-8"), ("LC_ALL", "de_DE.UTF-8")]),
            "de"
        );
        assert_eq!(
            tag(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "el:ro:de")]),
            "ro"
        );
        assert_eq!(
            tag(&[("LANG", "ro_RO.UTF-8"), ("LANGUAGE", "en_GB:ro")]),
            "en"
        );
        assert_eq!(tag(&[("LANG", "C"), ("LANGUAGE", "ro")]), "en");
        // Ubuntu's lists for the regions that write Chinese.
        for (lang, list, want) in [
            ("zh_CN.UTF-8", "zh_CN:zh:en_US:en", "zh_CN"),
            ("zh_SG.UTF-8", "zh_SG:zh_CN:zh:en_US:en", "zh_CN"),
            ("zh_TW.UTF-8", "zh_TW:zh:en_US:en", "en"),
            ("zh_HK.UTF-8", "zh_HK:zh_TW:zh:en_US:en", "en"),
            ("en_US.UTF-8", "zh_TW:zh:ro", "ro"),
            ("zh_TW.UTF-8", "zh:en", "en"),
            ("zh_TW.UTF-8", "zh_TW:zh_CN:en", "zh_CN"),
        ] {
            assert_eq!(tag(&[("LANG", lang), ("LANGUAGE", list)]), want, "{list}");
        }
    }

    #[test]
    fn the_pseudo_language_shows_what_is_not_translated() {
        in_pseudo(|| {
            assert_eq!(tr!("Off"), "[Ööƒƒ~]");
            assert_eq!(tr!("Open {app}", app = "Blender"), "[Ööþééñ Blender]");
            assert_eq!(games(3), "[3 ĝååɱééš~]");
            assert_eq!(decimal(1.5, 1), "1,5");
            // For a bug report.
            assert_eq!(in_english(|| tr!("{v} V", v = decimal(1.5, 1))), "1.5 V");
            assert_eq!(tr!("Off"), "[Ööƒƒ~]", "only there");
        });
        for text in ["Plugged in", "Uses your limits from Performance & cooling"] {
            let (long, short) = (make_pseudo(text).chars().count(), text.chars().count());
            let more = (long - 2 - short) as f64 / short as f64;
            assert!((0.35..0.5).contains(&more), "{text}: {more}");
        }
    }
}
