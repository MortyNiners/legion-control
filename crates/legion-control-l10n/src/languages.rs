//! What the PO files cannot say about a language: its own name and how it writes numbers (from the
//! Unicode CLDR). A PO file for a language that is not listed here needs a new row first.

use crate::plural::Plurals;

pub struct Language {
    /// Name of the PO file: `ro`, `pt_BR`.
    pub tag: &'static str,
    /// What its speakers call it.
    pub name: &'static str,
    /// `Plural-Forms:` of the PO file.
    pub plurals: &'static str,
    pub decimal: &'static str,
    /// Between groups of three digits.
    pub group: &'static str,
    /// The first number of digits that is grouped: 4, or 5 where "1234" is written without.
    pub group_from: usize,
    /// "{}" is the number.
    pub percent: &'static str,
}

const ONE: &str = "nplurals=2; plural=(n != 1);";
const ZERO_AND_ONE: &str = "nplurals=2; plural=(n > 1);";
const SAME: &str = "nplurals=1; plural=0;";
const EAST_SLAVIC: &str = "nplurals=3; plural=(n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);";
const POLISH: &str =
    "nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);";
const CZECH: &str = "nplurals=3; plural=(n==1) ? 0 : (n>=2 && n<=4) ? 1 : 2;";
const ROMANIAN: &str =
    "nplurals=3; plural=(n==1 ? 0 : (n==0 || (n%100 > 0 && n%100 < 20)) ? 1 : 2);";

/// A no-break space: a number never wraps in the middle.
const NBSP: &str = "\u{a0}";
const SPACED: &str = "{}\u{a0}%";
const TIGHT: &str = "{}%";

/// English is written in the code, in the app's number style ("1 410", "87 %").
pub const ENGLISH: Language = row("en", "English", ONE, ".", " ", 4, "{} %");

/// In the order of the list in Settings, English included.
pub const LANGUAGES: &[Language] = &[
    row("cs", "Čeština", CZECH, ",", NBSP, 4, SPACED),
    row("da", "Dansk", ONE, ",", ".", 4, SPACED),
    row("de", "Deutsch", ONE, ",", ".", 4, SPACED),
    ENGLISH,
    row("es", "Español", ONE, ",", ".", 5, SPACED),
    row("fr", "Français", ZERO_AND_ONE, ",", NBSP, 4, SPACED),
    row("it", "Italiano", ONE, ",", ".", 4, TIGHT),
    row("hu", "Magyar", ONE, ",", NBSP, 4, TIGHT),
    row("nl", "Nederlands", ONE, ",", ".", 4, TIGHT),
    row("pl", "Polski", POLISH, ",", NBSP, 5, TIGHT),
    row(
        "pt_BR",
        "Português (Brasil)",
        ZERO_AND_ONE,
        ",",
        ".",
        4,
        TIGHT,
    ),
    row("ro", "Română", ROMANIAN, ",", ".", 4, SPACED),
    row("sk", "Slovenčina", CZECH, ",", NBSP, 4, SPACED),
    row("fi", "Suomi", ONE, ",", NBSP, 4, SPACED),
    row("sv", "Svenska", ONE, ",", NBSP, 4, SPACED),
    row("tr", "Türkçe", ONE, ",", ".", 4, "%{}"),
    row("bg", "Български", ONE, ",", NBSP, 5, TIGHT),
    row("ru", "Русский", EAST_SLAVIC, ",", NBSP, 4, SPACED),
    row("uk", "Українська", EAST_SLAVIC, ",", NBSP, 4, TIGHT),
    row("ja", "日本語", SAME, ".", ",", 4, TIGHT),
    row("zh_CN", "简体中文", SAME, ".", ",", 4, TIGHT),
    row("ko", "한국어", SAME, ".", ",", 4, TIGHT),
];

const fn row(
    tag: &'static str,
    name: &'static str,
    plurals: &'static str,
    decimal: &'static str,
    group: &'static str,
    group_from: usize,
    percent: &'static str,
) -> Language {
    Language {
        tag,
        name,
        plurals,
        decimal,
        group,
        group_from,
        percent,
    }
}

impl Language {
    pub fn find(tag: &str) -> Result<&'static Self, String> {
        LANGUAGES
            .iter()
            .find(|l| l.tag == tag && tag != ENGLISH.tag)
            .ok_or_else(|| format!("“{tag}” is not in crates/legion-control-l10n/src/languages.rs"))
    }

    pub fn rule(&self) -> Plurals {
        Plurals::parse(self.plurals).expect("the plural rules above")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which form each number takes, as the languages' own rules have it.
    #[test]
    fn plural_forms_follow_the_language() {
        let forms = |tag: &str, numbers: &[u64]| -> Vec<usize> {
            let rule = LANGUAGES.iter().find(|l| l.tag == tag).unwrap().rule();
            numbers.iter().map(|&n| rule.form(n)).collect()
        };
        // 1 joc; 0, 2–19, 101–119 jocuri; 20–100, 120 de jocuri
        let ro = [0, 1, 2, 19, 20, 21, 100, 101, 119, 120, 1000, 1001];
        assert_eq!(forms("ro", &ro), [1, 0, 1, 1, 2, 2, 2, 1, 1, 2, 2, 1]);
        for tag in ["ru", "uk"] {
            let n = [0, 1, 2, 4, 5, 11, 12, 21, 22, 25, 101, 111, 112, 122];
            let want = [2, 0, 1, 1, 2, 2, 2, 0, 1, 2, 0, 2, 2, 1];
            assert_eq!(forms(tag, &n), want, "{tag}");
        }
        let pl = [0, 1, 2, 4, 5, 12, 21, 22, 25, 101, 102, 112];
        assert_eq!(forms("pl", &pl), [2, 0, 1, 1, 2, 2, 2, 1, 2, 2, 1, 2]);
        assert_eq!(forms("cs", &[0, 1, 2, 4, 5, 21, 22]), [2, 0, 1, 1, 2, 2, 2]);
        for tag in ["de", "es", "it", "hu", "nl", "tr", "en"] {
            assert_eq!(forms(tag, &[0, 1, 2, 21, 101]), [1, 0, 1, 1, 1], "{tag}");
        }
        for tag in ["fr", "pt_BR"] {
            assert_eq!(forms(tag, &[0, 1, 2, 21]), [0, 0, 1, 1], "{tag}");
        }
        for tag in ["zh_CN", "ja"] {
            assert_eq!(forms(tag, &[0, 1, 2, 21]), [0, 0, 0, 0], "{tag}");
        }
    }

    #[test]
    fn rows_are_complete() {
        for (i, l) in LANGUAGES.iter().enumerate() {
            assert!(
                l.percent.contains("{}") && !l.decimal.is_empty(),
                "{}",
                l.tag
            );
            assert!(LANGUAGES[..i].iter().all(|other| other.tag != l.tag));
            l.rule();
        }
    }
}
