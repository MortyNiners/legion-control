//! The desktop entry, the polkit action and the AppStream metainfo carry every language inside:
//! their translations are written here from the PO files, behind each English line.

use crate::po::{Catalog, Entry};

pub const DESKTOP: &str = "data/io.github.legioncontrol.LegionControl.desktop";
pub const POLICY: &str = "data/io.github.legioncontrol.policy";
pub const METAINFO: &str = "data/io.github.legioncontrol.LegionControl.metainfo.xml";

/// The translation of `key` in every language that has one, with the language's tag.
pub type Translations<'a> = dyn Fn(&str) -> Vec<(String, String)> + 'a;

fn entry(file: &str, id: &str, comment: &str) -> Entry {
    Entry {
        id: id.to_owned(),
        comments: vec![comment.to_owned()],
        files: vec![file.to_owned()],
        ..Entry::default()
    }
}

/// What the translators are told about a key of the desktop entry; `None`: it is not translated.
fn desktop_comment(key: &str, in_action: bool) -> Option<&'static str> {
    match key {
        "Name" if in_action => Some("App menu of the desktop: an action of the app’s icon."),
        "GenericName" => Some("App menu of the desktop: what kind of app this is."),
        "Comment" => Some("App menu of the desktop: the app in one line."),
        "Keywords" => Some(
            "App menu of the desktop: words that find the app when you search. Keep the semicolons, \
             the last one too. The English words work in every language: leave out names, and add \
             the words people would type in yours.",
        ),
        _ => None,
    }
}

pub fn texts(desktop: &str, policy: &str, metainfo: &str) -> Vec<Entry> {
    let mut action = false;
    let mut out = Vec::new();
    for line in desktop.lines() {
        if line.starts_with('[') {
            action = line.starts_with("[Desktop Action");
        } else if let Some((key, text)) = line.split_once('=')
            && let Some(comment) = desktop_comment(key, action)
        {
            out.push(entry(DESKTOP, text, comment));
        }
    }
    for line in policy.lines() {
        if let Some((tag, text)) = policy_text(line) {
            let comment = match tag {
                "message" => "Password dialog of the system: why it asks.",
                _ => "Name of the permission, in the system’s list of them.",
            };
            out.push(entry(POLICY, &from_xml(text), comment));
        }
    }
    for (_, text) in metainfo_lines(metainfo) {
        if let Some((tag, text)) = text {
            let comment = metainfo_comment(tag).unwrap_or_default();
            out.push(entry(METAINFO, &from_xml(text), comment));
        }
    }
    out
}

pub fn desktop(source: &str, translations: &Translations) -> String {
    let mut out = String::new();
    let mut action = false;
    for line in source.lines() {
        if line.starts_with('[') {
            action = line.starts_with("[Desktop Action");
        }
        let (key, text) = line.split_once('=').unwrap_or_default();
        if key.ends_with(']') && !line.starts_with('[') {
            continue; // written again below
        }
        out.push_str(line);
        out.push('\n');
        if desktop_comment(key, action).is_some() {
            for (tag, translated) in translations(text) {
                let translated = match key {
                    "Keywords" => with_english(&translated, text),
                    _ => translated,
                };
                out.push_str(&format!("{key}[{tag}]={translated}\n"));
            }
        }
    }
    out
}

/// A search of the desktop goes by the keywords of its language alone: the English ones that a
/// translation does not have come after its own, so that they work in every language.
fn with_english(own: &str, english: &str) -> String {
    let mut out = own.trim_end_matches(';').to_owned() + ";";
    let words = |list: &str| -> Vec<String> {
        let words = list.split(';').map(|w| w.trim().to_lowercase());
        words.filter(|w| !w.is_empty()).collect()
    };
    let have = words(own);
    for word in english.split(';').filter(|w| !w.trim().is_empty()) {
        if !have.contains(&word.trim().to_lowercase()) {
            out.push_str(word);
            out.push(';');
        }
    }
    out
}

/// `<message>Text</message>` in one line: the tag and the text.
fn policy_text(line: &str) -> Option<(&str, &str)> {
    ["description", "message"].into_iter().find_map(|tag| {
        let rest = line.trim().strip_prefix(&format!("<{tag}>"))?;
        Some((tag, rest.strip_suffix(&format!("</{tag}>"))?))
    })
}

pub fn policy(source: &str, translations: &Translations) -> String {
    let mut out = String::new();
    for line in source.lines().filter(|l| !l.contains(" xml:lang=")) {
        out.push_str(line);
        out.push('\n');
        if let Some((name, text)) = policy_text(line) {
            let indent = &line[..line.len() - line.trim_start().len()];
            for (tag, text) in translations(&from_xml(text)) {
                let text = to_xml(&text);
                out.push_str(&format!(
                    "{indent}<{name} xml:lang=\"{tag}\">{text}</{name}>\n"
                ));
            }
        }
    }
    out
}

/// What the translators are told about an element of the metainfo; `None`: it is not translated.
fn metainfo_comment(tag: &str) -> Option<&'static str> {
    match tag {
        "summary" => Some("Software centre (such as GNOME Software): the app in one line."),
        "p" => {
            Some("Software centre (such as GNOME Software): a paragraph of the app’s description.")
        }
        "li" => Some(
            "Software centre (such as GNOME Software): an item of a list in the app’s description.",
        ),
        "caption" => Some("Software centre (such as GNOME Software): the caption of a screenshot."),
        _ => None,
    }
}

/// The lines of the metainfo, each with its element and text where that is translated:
/// `<summary>`, `<p>`, `<li>` and `<caption>` in one line, without attributes, outside
/// `<releases>` (release notes stay in English).
fn metainfo_lines(source: &str) -> Vec<(&str, Option<(&str, &str)>)> {
    let mut releases = false;
    source
        .lines()
        .map(|line| {
            releases |= line.trim_start().starts_with("<releases>");
            let text = if releases { None } else { metainfo_text(line) };
            releases &= !line.contains("</releases>");
            (line, text)
        })
        .collect()
}

fn metainfo_text(line: &str) -> Option<(&str, &str)> {
    let (tag, rest) = line.trim().strip_prefix('<')?.split_once('>')?;
    metainfo_comment(tag)?;
    Some((tag, rest.strip_suffix(&format!("</{tag}>"))?))
}

pub fn metainfo(source: &str, translations: &Translations) -> String {
    let mut out = String::new();
    for (line, text) in metainfo_lines(source) {
        if line.contains(" xml:lang=") {
            continue; // written again below
        }
        out.push_str(line);
        out.push('\n');
        if let Some((name, text)) = text {
            let indent = &line[..line.len() - line.trim_start().len()];
            for (tag, text) in translations(&from_xml(text)) {
                let text = to_xml(&text);
                out.push_str(&format!(
                    "{indent}<{name} xml:lang=\"{tag}\">{text}</{name}>\n"
                ));
            }
        }
    }
    out
}

fn to_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn from_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The used translations of the PO files, for [`desktop`], [`policy`] and [`metainfo`].
pub fn translations(files: &[(String, Catalog)], id: &str) -> Vec<(String, String)> {
    let of = |catalog: &Catalog| {
        let entry = catalog
            .entries
            .iter()
            .find(|e| e.id == id && e.context.is_none())?;
        (entry.is_translated() && !entry.fuzzy && !entry.obsolete).then(|| entry.text[0].clone())
    };
    files
        .iter()
        .filter_map(|(tag, c)| Some((tag.clone(), of(c)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "[Desktop Entry]\nName=App\nComment=Fans & more\nComment[de]=Alt\n\n[Desktop Action quit]\nName=Quit\n";
    const ACTION: &str = "<a>\n  <message>Fans &amp; more</message>\n  <message xml:lang=\"de\">Alt</message>\n</a>\n";

    #[test]
    fn writes_the_languages_behind_the_english_line() {
        let found = texts(ENTRY, ACTION, "");
        let ids: Vec<&str> = found.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["Fans & more", "Quit", "Fans & more"]);
        let ro = |id: &str| match id {
            "Fans & more" => vec![("ro".to_owned(), "Ventilatoare & altele".to_owned())],
            _ => Vec::new(),
        };
        let new = desktop(ENTRY, &ro);
        assert_eq!(new, ENTRY.replace("[de]=Alt", "[ro]=Ventilatoare & altele"));
        assert_eq!(desktop(&new, &ro), new);
        let new = policy(ACTION, &ro);
        assert_eq!(
            new,
            ACTION.replace("\"de\">Alt", "\"ro\">Ventilatoare &amp; altele")
        );
        assert_eq!(policy(&new, &ro), new);
    }

    #[test]
    fn the_metainfo_gets_its_languages_but_not_in_the_release_notes() {
        const INFO: &str = "<component>\n  <summary>Fans &amp; more</summary>\n  \
            <summary xml:lang=\"de\">Alt</summary>\n  <name>App</name>\n  <description>\n    \
            <p>One</p>\n    <ul>\n      <li>Two</li>\n    </ul>\n  </description>\n  \
            <screenshot>\n    <caption>Three</caption>\n  </screenshot>\n  <releases>\n    \
            <release>\n      <p>Four</p>\n    </release>\n  </releases>\n  \
            <keyword translate=\"no\">Five</keyword>\n</component>\n";
        let found = texts("", "", INFO);
        let ids: Vec<&str> = found.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["Fans & more", "One", "Two", "Three"]);
        assert!(found.iter().all(|e| e.files == [METAINFO]));
        let ro = |id: &str| match id {
            "Fans & more" => vec![("ro".to_owned(), "Ventilatoare & altele".to_owned())],
            "Two" | "Four" | "Five" => vec![("ro".to_owned(), "Doi".to_owned())],
            _ => Vec::new(),
        };
        let new = metainfo(INFO, &ro);
        let want = INFO
            .replace("\"de\">Alt", "\"ro\">Ventilatoare &amp; altele")
            .replace(
                "<li>Two</li>\n",
                "<li>Two</li>\n      <li xml:lang=\"ro\">Doi</li>\n",
            );
        assert_eq!(new, want);
        assert_eq!(metainfo(&new, &ro), new);
    }

    #[test]
    fn keywords_keep_the_english_ones() {
        let entry = "[Desktop Entry]\nKeywords=fan;gpu;battery;\nKeywords[de]=alt;\n";
        let de = |id: &str| match id {
            "fan;gpu;battery;" => vec![("de".to_owned(), "lüfter;GPU;akku;".to_owned())],
            _ => Vec::new(),
        };
        let new = desktop(entry, &de);
        let want = "[Desktop Entry]\nKeywords=fan;gpu;battery;\nKeywords[de]=lüfter;GPU;akku;fan;battery;\n";
        assert_eq!(new, want);
        assert_eq!(desktop(&new, &de), new);
    }
}
