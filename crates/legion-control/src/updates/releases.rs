//! The list of releases that GitHub's API gives for the repository: the newest one, drafts left out
//! and pre-releases counted (every version so far is a beta). Whatever can't be read is left out,
//! and a list that can't be read at all counts as no news.

use serde_json::Value;

use super::{markdown, version::Version};
use crate::{i18n::verbatim, pages::settings::store};

/// A few are enough: the newest comes first, and drafts are only seen by the owner.
const PER_PAGE: u32 = 10;
/// The notes shown, at most: a release's are a few lines.
const MAX_NOTES: usize = 6000;

/// A release newer than this build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Its notes as plain text, perhaps empty.
    pub notes: String,
    /// Its page on GitHub.
    pub page: String,
}

/// The address of the list: a plain GET, with nothing about the laptop in it.
pub fn list_url(repository: &str) -> Option<String> {
    let path = repository.trim_end_matches('/');
    let path = path.strip_prefix(verbatim!("https://github.com/"))?;
    let (owner, name) = path.split_once('/')?;
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    (plain(owner) && plain(name)).then(|| {
        format!("https://api.github.com/repos/{owner}/{name}/releases?per_page={PER_PAGE}",)
    })
}

/// The answer held no release that could be read: not a list, or none of its entries is a published
/// version. It says nothing about the releases there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// The newest release of `body` (the API's JSON), if it is newer than `running`; `None` when a list
/// was read and holds nothing newer. Only its notes are read: the others are not shown.
pub fn newer(
    body: &[u8],
    running: &Version,
    repository: &str,
) -> Result<Option<Release>, Unreadable> {
    let list: Value = serde_json::from_slice(body).map_err(|_| Unreadable)?;
    let (newest, entry, tag) = list
        .as_array()
        .ok_or(Unreadable)?
        .iter()
        .filter_map(|entry| {
            let (version, tag) = published(entry)?;
            Some((version, entry, tag))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .ok_or(Unreadable)?;
    Ok((newest > *running).then(|| Release {
        page: page(entry, repository, tag),
        notes: notes(entry),
        version: newest,
    }))
}

/// The version and tag of a published release.
fn published(entry: &Value) -> Option<(Version, &str)> {
    // A draft is not published; a missing flag counts as one, to be safe.
    if entry.get("draft").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    let tag = entry.get("tag_name").and_then(Value::as_str)?;
    Some((Version::parse(tag)?, tag))
}

/// The release's notes as plain text, cut to [`MAX_NOTES`]: notes far longer are cut before they
/// are read, so that they cost little.
fn notes(entry: &Value) -> String {
    let body = entry
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut chars = body.chars();
    let cut: String = chars.by_ref().take(MAX_NOTES * 2).collect();
    let longer = chars.next().is_some();
    let notes = markdown::to_text(&cut);
    if longer || notes.chars().count() > MAX_NOTES {
        notes.chars().take(MAX_NOTES).collect::<String>() + "…"
    } else {
        notes
    }
}

/// The release's page: the address the API gives, when it is one of this repository's releases,
/// else the one of its tag.
fn page(entry: &Value, repository: &str, tag: &str) -> String {
    let given = entry.get("html_url").and_then(Value::as_str);
    match given.filter(|url| own_page(url, repository)) {
        Some(url) => url.to_owned(),
        None => {
            let tag = gtk::glib::Uri::escape_string(tag, None, false);
            format!("{}tag/{tag}", releases_of(repository))
        }
    }
}

fn releases_of(repository: &str) -> String {
    format!("{}/releases/", repository.trim_end_matches('/'))
}

/// An address of this repository's releases, plain enough to open.
fn own_page(url: &str, repository: &str) -> bool {
    url.starts_with(&releases_of(repository))
        && !url.contains("..")
        && url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"\"'<>\\`".contains(&b))
}

/// A release stored by an earlier check, for its notice after a restart: only while it is newer
/// than `running` and its page is one of this repository's.
pub fn stored(found: &store::FoundVersion, running: &Version, repository: &str) -> Option<Release> {
    let version = Version::parse(&found.version)?;
    let notes: String = found.notes.chars().take(MAX_NOTES + 1).collect();
    (version > *running && own_page(&found.page, repository)).then(|| Release {
        version,
        notes,
        page: found.page.clone(),
    })
}

/// What is stored of a release found.
pub fn to_store(release: &Release) -> store::FoundVersion {
    store::FoundVersion {
        version: release.version.to_string(),
        page: release.page.clone(),
        notes: release.notes.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "https://github.com/MortyNiners/legion-control";

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// The newer release that `body` holds.
    fn found(body: &[u8], running: &Version) -> Release {
        newer(body, running, REPO).unwrap().unwrap()
    }

    #[test]
    fn asks_for_the_list_of_this_repository() {
        assert_eq!(
            list_url(REPO).as_deref(),
            Some("https://api.github.com/repos/MortyNiners/legion-control/releases?per_page=10")
        );
        assert_eq!(list_url(env!("CARGO_PKG_REPOSITORY")), list_url(REPO));
        assert_eq!(list_url(&format!("{REPO}/")), list_url(REPO));
        for other in [
            "https://gitlab.com/a/b",
            "http://github.com/a/b",
            "https://github.com/a",
            "https://github.com/a/b?x=1",
            "https://github.com/a/b/c",
            "https://github.com//b",
        ] {
            assert_eq!(list_url(other), None, "{other}");
        }
    }

    #[test]
    fn takes_the_newest_published_release_pre_releases_included() {
        let body = br###"[
            {"tag_name": "v0.2.0-beta.12", "draft": true, "prerelease": true, "body": "draft",
             "html_url": "https://github.com/MortyNiners/legion-control/releases/tag/untagged-1"},
            {"tag_name": "v0.2.0-beta.9", "draft": false, "prerelease": true, "body": "nine",
             "html_url": "https://github.com/MortyNiners/legion-control/releases/tag/v0.2.0-beta.9"},
            {"tag_name": "v0.2.0-beta.10", "draft": false, "prerelease": true,
             "body": "## Changes\r\n- **Faster** start\r\n- [Notes](https://example.org)",
             "html_url": "https://github.com/MortyNiners/legion-control/releases/tag/v0.2.0-beta.10"},
            {"tag_name": "v0.2.0-beta.2", "draft": false, "prerelease": true}
        ]"###;
        let found = found(body, &v("0.2.0-beta.3"));
        assert_eq!(found.version, v("0.2.0-beta.10"));
        assert_eq!(found.notes, "Changes\n• Faster start\n• Notes");
        assert_eq!(
            found.page,
            "https://github.com/MortyNiners/legion-control/releases/tag/v0.2.0-beta.10"
        );
        // Not newer than the running one: nothing.
        assert_eq!(newer(body, &v("0.2.0-beta.10"), REPO), Ok(None));
        assert_eq!(newer(body, &v("0.2.0"), REPO), Ok(None));
        // The final release comes after every beta.
        let final_release = br#"[
            {"tag_name": "v0.2.0-beta.11", "draft": false},
            {"tag_name": "v0.2.0", "draft": false}
        ]"#;
        let found = self::found(final_release, &v("0.2.0-beta.10"));
        assert_eq!(found.version, v("0.2.0"));
        assert_eq!(found.notes, "");
        assert_eq!(
            found.page,
            "https://github.com/MortyNiners/legion-control/releases/tag/v0.2.0"
        );
    }

    #[test]
    fn leaves_out_what_it_cant_read() {
        let running = v("0.2.0-beta.3");
        for body in [
            &b""[..],
            b"garbage",
            b"{}",
            b"null",
            b"[]",
            b"{\"message\": \"API rate limit exceeded\"}",
            b"[1, \"v9.0.0\", null, []]",
            // No tag, a tag that is no version, a draft flag missing or of the wrong type.
            br#"[{"draft": false}, {"tag_name": 9, "draft": false},
                 {"tag_name": "nightly", "draft": false}, {"tag_name": "v9.0.0"},
                 {"tag_name": "v9.0.0", "draft": "no"}]"#,
            b"[{\"tag_name\": \"v9.0.0\", \"draft\": false",
        ] {
            assert_eq!(
                newer(body, &running, REPO),
                Err(Unreadable),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        // One bad entry does not hide a good one; a body of the wrong type is no body.
        let mixed = br#"[{"tag_name": "x"}, {"tag_name": "v0.3.0", "draft": false, "body": 5,
                         "html_url": 7}]"#;
        let found = found(mixed, &running);
        assert_eq!(found.version, v("0.3.0"));
        assert_eq!(found.notes, "");
        assert_eq!(found.page, format!("{REPO}/releases/tag/v0.3.0"));
    }

    #[test]
    fn opens_only_pages_of_this_repository() {
        for given in [
            "https://evil.example/releases/tag/v0.3.0",
            "https://github.com/MortyNiners/legion-control-x/releases/tag/v0.3.0",
            "https://github.com/MortyNiners/legion-control/releases/../../other",
            "https://github.com/MortyNiners/legion-control/releases/tag/v0.3.0 x",
            "javascript:alert(1)",
        ] {
            let body = serde_json::json!([
                {"tag_name": "v0.3.0", "draft": false, "html_url": given}
            ])
            .to_string();
            let found = found(body.as_bytes(), &v("0.2.0"));
            assert_eq!(found.page, format!("{REPO}/releases/tag/v0.3.0"), "{given}");
        }
    }

    /// A release stored by an earlier check comes back while it is newer than this build and its
    /// page is one of this repository's.
    #[test]
    fn a_stored_release_comes_back_while_it_is_newer() {
        let body = serde_json::json!([
            {"tag_name": "v0.2.0-beta.4", "draft": false, "body": "- **New**",
             "html_url": format!("{REPO}/releases/tag/v0.2.0-beta.4")}
        ])
        .to_string();
        let found = found(body.as_bytes(), &v("0.2.0-beta.3"));
        let kept = to_store(&found);
        assert_eq!(kept.version, "0.2.0-beta.4");
        assert_eq!(stored(&kept, &v("0.2.0-beta.3"), REPO), Some(found));
        // Updated meanwhile: no notice.
        assert_eq!(stored(&kept, &v("0.2.0-beta.4"), REPO), None);
        assert_eq!(stored(&kept, &v("0.2.0"), REPO), None);
        for (version, page) in [
            ("garbage", kept.page.as_str()),
            (
                "0.2.0-beta.4",
                "https://evil.example/releases/tag/v0.2.0-beta.4",
            ),
            ("0.2.0-beta.4", "javascript:alert(1)"),
        ] {
            let bad = store::FoundVersion {
                version: version.into(),
                page: page.into(),
                notes: String::new(),
            };
            assert_eq!(
                stored(&bad, &v("0.2.0-beta.3"), REPO),
                None,
                "{version} {page}"
            );
        }
    }

    #[test]
    fn long_notes_are_cut() {
        let body = serde_json::json!([
            {"tag_name": "v0.3.0", "draft": false, "body": "a".repeat(MAX_NOTES * 2)}
        ])
        .to_string();
        let found = found(body.as_bytes(), &v("0.2.0"));
        assert_eq!(found.notes.chars().count(), MAX_NOTES + 1);
        assert!(found.notes.ends_with('…'));
    }
}
