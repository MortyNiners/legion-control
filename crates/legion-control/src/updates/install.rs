//! How Legion Control was installed, for the words of "How to update": from the project's PPA, as a
//! `.deb` file installed by hand, or otherwise (the Arch Linux packages, which the AUR does not have
//! yet, the source code, `scripts/install.sh`). Reads only a few world-readable places: the names
//! and the text of APT's source lists, and dpkg's status file. Nothing is run. The root is a
//! parameter, so that the tests use trees of their own.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use crate::i18n::verbatim;

/// APT's source lists.
const APT_SOURCES: &str = "etc/apt/sources.list.d";
const DPKG_STATUS: &str = "var/lib/dpkg/status";
/// The PPA's owner and name, both in the name or the text of its source list.
const PPA_OWNER: &str = "mariussirbu";
const PACKAGE: &str = "legion-control";
/// A source list is a few lines; a larger file is not read.
const MAX_LIST: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// From the PPA: the system's updates bring the new version.
    Ppa,
    /// A `.deb` file installed by hand.
    Deb,
    /// Anything else: the Arch Linux packages, the source code, `scripts/install.sh`.
    Other,
}

impl Source {
    /// Looks at the system. Blocks on the filesystem: call it from a worker thread.
    pub fn of_system() -> Self {
        Self::under(Path::new("/"))
    }

    pub fn under(root: &Path) -> Self {
        if ppa(&root.join(APT_SOURCES)) {
            return Self::Ppa;
        }
        if dpkg(&root.join(DPKG_STATUS)) {
            return Self::Deb;
        }
        Self::Other
    }

    /// The command to show (never run): `None` where there is none.
    pub fn command(self) -> Option<&'static str> {
        match self {
            Self::Ppa => Some(verbatim!("sudo apt update && sudo apt upgrade")),
            Self::Deb | Self::Other => None,
        }
    }
}

fn names(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .collect()
}

/// A source list of the PPA, switched on: its name
/// (`mariussirbu-ubuntu-legion-control-resolute.sources`) or the entry names both, and the entry is
/// not switched off. A release upgrade of Ubuntu switches
/// such lists off (`Enabled: no` in a `.sources` file, a `#` before the line of a `.list`); then
/// the system's updates no longer bring the app.
fn ppa(dir: &Path) -> bool {
    let both = |text: &str| {
        let text = text.to_ascii_lowercase();
        text.contains(PPA_OWNER) && text.contains(PACKAGE)
    };
    names(dir).into_iter().any(|(name, path)| {
        let named = both(&name);
        let Some(text) = read_small(&path) else {
            return false;
        };
        let entries = if name.ends_with(".list") {
            one_line_entries(&text)
        } else if name.ends_with(".sources") {
            deb822_entries(&text)
        } else {
            return false;
        };
        entries.into_iter().any(|entry| named || both(&entry))
    })
}

/// The lines of a `.list` file that are switched on: `deb …`, without what follows a `#`.
fn one_line_entries(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| line.starts_with(verbatim!("deb")))
        .map(str::to_owned)
        .collect()
}

/// The stanzas of a `.sources` file that are switched on: with `URIs`, and without `Enabled: no`.
/// Comment lines don't count.
fn deb822_entries(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut stanza: Vec<&str> = Vec::new();
    let mut end = |stanza: &mut Vec<&str>| {
        let field = |name: &str| {
            stanza.iter().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_ascii_lowercase())
            })
        };
        let off = field(verbatim!("Enabled")).is_some_and(|v| v == "no" || v == "false");
        if field(verbatim!("URIs")).is_some() && !off {
            entries.push(stanza.join("\n"));
        }
        stanza.clear();
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            end(&mut stanza);
        } else if !line.trim_start().starts_with('#') {
            stanza.push(line);
        }
    }
    end(&mut stanza);
    entries
}

fn read_small(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_LIST).read_to_string(&mut text).ok()?;
    Some(text)
}

/// dpkg's status says that the package is installed.
fn dpkg(status: &Path) -> bool {
    let Ok(text) = fs::read_to_string(status) else {
        return false;
    };
    text.split("\n\n").any(|paragraph| {
        let field = |name: &str| {
            paragraph.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                (key == name).then(|| value.trim())
            })
        };
        field(verbatim!("Package")) == Some(PACKAGE)
            && field(verbatim!("Status")).is_some_and(|s| s.ends_with(" installed"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree of its own under the temporary directory, removed at the end.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("lc-install-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn file(&self, path: &str, text: &str) -> &Self {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
            self
        }

        fn dir(&self, path: &str) -> &Self {
            fs::create_dir_all(self.0.join(path)).unwrap();
            self
        }

        fn source(&self) -> Source {
            Source::under(&self.0)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const INSTALLED: &str = "Package: bash\nStatus: install ok installed\nVersion: 5.2\n\n\
        Package: legion-control\nStatus: install ok installed\nArchitecture: amd64\n\
        Version: 0.2.0~beta3-1\n\nPackage: zsh\nStatus: install ok installed\n";

    const PPA_SOURCES: &str = "Types: deb\n\
        URIs: https://ppa.launchpadcontent.net/mariussirbu/legion-control/ubuntu/\n\
        Suites: resolute\nComponents: main\nSigned-By: /etc/apt/keyrings/x.gpg\n";

    #[test]
    fn the_ppa_by_name_or_by_text() {
        let by_name = Tree::new("ppa-name");
        by_name
            .file(
                "etc/apt/sources.list.d/mariussirbu-ubuntu-legion-control-resolute.sources",
                PPA_SOURCES,
            )
            .file("var/lib/dpkg/status", INSTALLED);
        assert_eq!(by_name.source(), Source::Ppa);
        let by_text = Tree::new("ppa-text");
        by_text.file(
            "etc/apt/sources.list.d/extra.list",
            "# Legion Control\n\
             deb https://ppa.launchpadcontent.net/MariusSirbu/Legion-Control/ubuntu resolute main\n",
        );
        assert_eq!(by_text.source(), Source::Ppa);
        let in_a_stanza = Tree::new("ppa-stanza");
        in_a_stanza.file(
            "etc/apt/sources.list.d/extra.sources",
            &format!(
                "Types: deb\nURIs: https://example.org/other\nSuites: x\nComponents: main\n\n\
                 # The app\n{PPA_SOURCES}"
            ),
        );
        assert_eq!(in_a_stanza.source(), Source::Ppa);
        assert_eq!(
            Source::Ppa.command(),
            Some("sudo apt update && sudo apt upgrade")
        );
        // Another PPA of the same owner, a file that is no source list, or a list with no entry
        // is not it.
        let other = Tree::new("ppa-other");
        other
            .file(
                "etc/apt/sources.list.d/mariussirbu-ubuntu-other-resolute.sources",
                "URIs: https://ppa.launchpadcontent.net/mariussirbu/other/ubuntu\n",
            )
            .file(
                "etc/apt/sources.list.d/mariussirbu-ubuntu-legion-control.list.save",
                "deb https://ppa.launchpadcontent.net/mariussirbu/legion-control/ubuntu x main\n",
            )
            .file(
                "etc/apt/sources.list.d/mariussirbu-ubuntu-legion-control-noble.list",
                "",
            );
        assert_eq!(other.source(), Source::Other);
    }

    /// Switched off, as a release upgrade of Ubuntu does: the system's updates don't bring the
    /// app, so a `.deb` installed is told as one installed by hand.
    #[test]
    fn a_ppa_switched_off_is_not_it() {
        let sources = Tree::new("ppa-off-sources");
        sources
            .file(
                "etc/apt/sources.list.d/mariussirbu-ubuntu-legion-control-resolute.sources",
                &format!("{PPA_SOURCES}Enabled: no\n"),
            )
            .file("var/lib/dpkg/status", INSTALLED);
        assert_eq!(sources.source(), Source::Deb);
        let list = Tree::new("ppa-off-list");
        list.file(
            "etc/apt/sources.list.d/mariussirbu-ubuntu-legion-control-noble.list",
            "# deb https://ppa.launchpadcontent.net/mariussirbu/legion-control/ubuntu noble main \
             # disabled on upgrade to resolute\n",
        );
        assert_eq!(list.source(), Source::Other);
        // Every line of the stanza commented out.
        let commented = Tree::new("ppa-off-commented");
        commented.file(
            "etc/apt/sources.list.d/extra.sources",
            "# Types: deb\n# URIs: https://ppa.launchpadcontent.net/mariussirbu/legion-control/ubuntu/\n",
        );
        assert_eq!(commented.source(), Source::Other);
        // Switched on again.
        sources.file(
            "etc/apt/sources.list.d/mariussirbu-ubuntu-legion-control-resolute.sources",
            &format!("{PPA_SOURCES}Enabled: yes\n"),
        );
        assert_eq!(sources.source(), Source::Ppa);
    }

    /// The AUR does not have the packages yet, so no AUR helper is named: the release page says how.
    #[test]
    fn arch_linux_packages_have_the_release_page() {
        let tree = Tree::new("pacman");
        tree.dir("var/lib/pacman/local/legion-control-0.2.0beta3-1")
            .file("usr/bin/yay", "");
        assert_eq!(tree.source(), Source::Other);
        assert_eq!(Source::Other.command(), None);
    }

    #[test]
    fn a_deb_by_dpkgs_status() {
        let tree = Tree::new("deb");
        tree.file("var/lib/dpkg/status", INSTALLED);
        assert_eq!(tree.source(), Source::Deb);
        assert_eq!(Source::Deb.command(), None);
        // Removed, with its configuration left: not installed. Nor is another package.
        let removed = Tree::new("deb-removed");
        removed.file(
            "var/lib/dpkg/status",
            "Package: legion-control\nStatus: deinstall ok config-files\n\n\
             Package: legion-control-extras\nStatus: install ok installed\n",
        );
        assert_eq!(removed.source(), Source::Other);
    }

    #[test]
    fn otherwise_from_the_source_code() {
        let empty = Tree::new("none");
        assert_eq!(empty.source(), Source::Other);
        assert_eq!(Source::Other.command(), None);
        let unrelated = Tree::new("unrelated");
        unrelated
            .file(
                "etc/apt/sources.list.d/ubuntu.sources",
                "URIs: http://archive.ubuntu.com/ubuntu\n",
            )
            .file(
                "var/lib/dpkg/status",
                "Package: bash\nStatus: install ok installed\n",
            );
        assert_eq!(unrelated.source(), Source::Other);
    }
}
