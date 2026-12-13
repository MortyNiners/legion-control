//! The saved layout, `monitors.xml` in the user's config folder: what a login starts with.
//!
//! The service sets the rate for the session only, so every login starts at the rate saved there. A
//! panel saved at 60 Hz goes from the login screen's highest rate down to 60 Hz and, 3 s later, back up:
//! the screen goes black twice. So the built-in panel's rate in the saved layout of the monitors
//! connected now is kept at the rate the service gives it when plugged in ([`keep`]), once per session.
//! A login on the charger then needs no new mode at all, one on battery one, as before.
//!
//! Mutter reads the file only when it starts, so this is for the next login. When somebody keeps new
//! display settings it writes the file again from what it read at the start; the next session puts
//! the rate right again. Turning the feature off leaves the file as it is.
//!
//! Only the text of `<rate>` changes: every other byte stays as it is. Variable refresh rate
//! (`<ratemode>`) stays as saved, since the service keeps the one the panel runs with: the rate is
//! written only where the panel has it with that setting. A file the user made read-only is left alone.
//! Checked in Mutter 50.1 (`src/backends/meta-monitor-config-store.c`,
//! `meta-monitor-config-manager.c`, `meta-monitor.c`): a configuration is found by its monitors
//! (connector, vendor, product, serial; the enabled and the disabled ones) and its layout mode; the
//! rate is written as `%.3f`, like the one in the mode's ID, and matches a mode within 0.001 Hz;
//! `<ratemode>` is written only for `variable`, and read as `fixed` or `variable`; Mutter saves through
//! GLib, which opens the old file for writing first, so a read-only one stays as it is. Whatever is
//! not understood here is a reason to leave the file alone.

use std::{
    fmt,
    fs::{self, OpenOptions, Permissions},
    io::{self, Write as _},
    ops::Range,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use gtk::glib;

use super::layout::{self, Spec, State};

/// Mutter's file in the user's config folder.
const FILE: &str = "monitors.xml";
/// The only version of the file that is touched; Mutter 50.1 writes it.
const VERSION: &str = "2";
/// How far apart two rates may be and still be one (`MAXIMUM_REFRESH_RATE_DIFF`).
const SAME_RATE: f32 = 0.001;

pub fn path() -> PathBuf {
    glib::user_config_dir().join(FILE)
}

/// What the saved layout of the monitors connected now should hold for the built-in panel.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// Connected now, sorted: the configuration with exactly these is the one a login takes.
    monitors: Vec<Spec>,
    /// `layout-mode` of `GetCurrentState`: 1 logical, 2 physical.
    layout_mode: Option<u32>,
    panel: Spec,
    width: i32,
    height: i32,
    /// As Mutter writes it, "165.004".
    rate: String,
    /// The panel has a mode at this resolution and rate with a fixed refresh rate, and one with a
    /// variable refresh rate: the saved setting stays, so it needs the one that has that.
    has_fixed: bool,
    has_variable: bool,
}

/// Why the file is left as it is.
#[derive(Debug)]
pub enum Skip {
    /// The panel does not show a picture of its own.
    NoPanel,
    /// The mode is none of the panel's, or one whose rate cannot be written.
    NotAMode,
    /// Mutter has no saved layout: a login takes the panel's preferred mode.
    Missing,
    /// A link or no plain file, or another user's.
    NotOurs,
    /// The user took away their own right to write it: kept as it is on purpose.
    ReadOnly,
    Unreadable(io::Error),
    Unparsable(String),
    Version(String),
    /// The monitors connected now have no saved layout.
    NoConfiguration,
    Several,
    /// The panel is off or shows the same picture as another monitor there.
    PanelOff,
    Mirrored,
    /// At another resolution there ("1920x1200").
    Resolution(String),
    /// The panel has no mode at the rate with variable refresh rate on or off as saved there.
    VrrDiffers,
    Interlaced,
    /// Content that is more than text where the text has to change.
    Odd(&'static str),
    /// Written by somebody else while it was read.
    Changed,
    Unwritable(io::Error),
}

impl Skip {
    /// Worth a warning: anything but what is normal on some desktops.
    pub fn is_fault(&self) -> bool {
        !matches!(self, Self::Missing | Self::NoConfiguration | Self::NoPanel)
    }
}

impl fmt::Display for Skip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPanel => write!(f, "the built-in panel does not show a picture of its own"),
            Self::NotAMode => write!(f, "the mode is not one of the panel's"),
            Self::Missing => write!(f, "there is none (a login takes the preferred mode)"),
            Self::NotOurs => write!(f, "it is a link, not a file, or another user's"),
            Self::ReadOnly => write!(f, "it is read-only"),
            Self::Unreadable(err) => write!(f, "cannot read it: {err}"),
            Self::Unparsable(why) => write!(f, "cannot understand it: {why}"),
            Self::Version(version) => write!(f, "version {version:?}, not {VERSION}"),
            Self::NoConfiguration => write!(f, "it has no layout for the monitors connected now"),
            Self::Several => write!(f, "it has more than one layout for these monitors"),
            Self::PanelOff => write!(f, "the built-in panel is off in that layout"),
            Self::Mirrored => write!(f, "the built-in panel is mirrored in that layout"),
            Self::Resolution(size) => write!(f, "the built-in panel is at {size} in that layout"),
            Self::VrrDiffers => write!(
                f,
                "the panel has no mode at this rate with variable refresh rate as saved in that layout"
            ),
            Self::Interlaced => write!(f, "the mode is interlaced"),
            Self::Odd(what) => write!(f, "{what} holds more than text"),
            Self::Changed => write!(f, "it changed while it was being read"),
            Self::Unwritable(err) => write!(f, "cannot write it: {err}"),
        }
    }
}

/// What [`keep`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Kept {
    /// The saved layout has the rate already.
    Already,
    /// Written; the rate there was this.
    Written { was: String },
}

/// What the saved layout of the layout `state` should hold, for the panel's `mode` (an ID of
/// `GetCurrentState`, the one the service gives it when plugged in).
pub fn target(state: &State, mode: &str) -> Result<Target, Skip> {
    let (panel, modes, _) = layout::active_panel(state).map_err(|_| Skip::NoPanel)?;
    let found = modes.iter().find(|m| m.0 == mode).ok_or(Skip::NotAMode)?;
    if layout::flag(&found.6, "is-interlaced") {
        return Err(Skip::Interlaced);
    }
    // The ID has the rate as Mutter writes it into the file; both say the same, or this is a
    // Mutter that is not understood.
    let rate = format!("{:.3}", found.3);
    let in_id = mode
        .split_once('@')
        .map(|(_, r)| r.trim_end_matches("+vrr"));
    if in_id != Some(rate.as_str()) || found.1 <= 0 || found.2 <= 0 {
        return Err(Skip::NotAMode);
    }
    let layout_mode = state
        .3
        .get("layout-mode")
        .and_then(|v| u32::try_from(v).ok());
    // The panel's mode at this resolution and rate with variable refresh rate on or off, by the ID
    // Mutter gives it.
    let has = |variable: bool| {
        let vrr = if variable { "+vrr" } else { "" };
        let id = format!("{}x{}@{rate}{vrr}", found.1, found.2);
        modes.iter().any(|m| {
            m.0 == id
                && layout::is_variable(m) == variable
                && !layout::flag(&m.6, "is-interlaced")
                && format!("{:.3}", m.3) == rate
        })
    };
    Ok(Target {
        monitors: layout::connected(state),
        layout_mode,
        panel: panel.clone(),
        width: found.1,
        height: found.2,
        has_fixed: has(false),
        has_variable: has(true),
        rate,
    })
}

/// Brings the panel's rate in the saved layout at `path` to `target`, replacing the file in one step
/// and with the same permissions; writes nothing when there is nothing to change.
pub fn keep(path: &Path, target: &Target) -> Result<Kept, Skip> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(Skip::Missing),
        Err(err) => return Err(Skip::Unreadable(err)),
    };
    // SAFETY: geteuid has no failure mode.
    let me = unsafe { libc::geteuid() };
    if !meta.file_type().is_file() || meta.uid() != me {
        return Err(Skip::NotOurs);
    }
    // Renaming over it would need only the folder's permission.
    if meta.mode() & 0o200 == 0 {
        return Err(Skip::ReadOnly);
    }
    let read = fs::read(path).map_err(Skip::Unreadable)?;
    let text = std::str::from_utf8(&read).map_err(|_| Skip::Unparsable("not UTF-8".into()))?;
    match edit(text, target)? {
        None => Ok(Kept::Already),
        Some((text, was)) => {
            replace(path, &read, text.as_bytes(), meta.mode() & 0o7777)?;
            Ok(Kept::Written { was })
        }
    }
}

/// `text` with the panel's mode in the configuration of `target`'s monitors brought to `target`,
/// and the rate it had; `None` if it has it already.
pub fn edit(text: &str, target: &Target) -> Result<Option<(String, String)>, Skip> {
    let doc = xml::parse(text).map_err(Skip::Unparsable)?;
    let root = doc.at(0);
    if root.name != "monitors" {
        return Err(Skip::Unparsable(format!(
            "<{}> instead of <monitors>",
            root.name
        )));
    }
    let version = root.attribute("version").unwrap_or_default();
    if version != VERSION {
        return Err(Skip::Version(version.to_owned()));
    }
    let mut found = Vec::new();
    for config in doc.children(0, "configuration") {
        let config = Configuration::read(&doc, config).map_err(Skip::Unparsable)?;
        let layout_mode = match (config.layout_mode, target.layout_mode) {
            (Some(saved), Some(now)) => saved == now,
            _ => true,
        };
        if config.monitors == target.monitors && layout_mode {
            found.push(config);
        }
    }
    let config = match found.as_slice() {
        [] => return Err(Skip::NoConfiguration),
        [config] => config,
        _ => return Err(Skip::Several),
    };
    let (mode, shared) = match config.shown.iter().find(|s| s.0 == target.panel) {
        Some((_, mode, shared)) => (*mode, *shared),
        None => return Err(Skip::PanelOff),
    };
    if shared {
        return Err(Skip::Mirrored);
    }
    let mode = mode.ok_or_else(|| Skip::Unparsable("a <monitor> without <mode>".into()))?;
    let (range, was) = rate_text(&doc, mode, target)?;
    Ok(range.map(|range| {
        let mut new = text.to_owned();
        new.replace_range(range, &target.rate);
        (new, was)
    }))
}

/// Where the text of the rate in the panel's `<mode>` is to become `target`'s, if it is to change,
/// and the rate it had.
fn rate_text(
    doc: &xml::Document,
    mode: usize,
    target: &Target,
) -> Result<(Option<Range<usize>>, String), Skip> {
    let number = |name: &'static str| -> Result<i32, Skip> {
        let at = doc.only(mode, name).map_err(Skip::Unparsable)?;
        let at = at.ok_or_else(|| Skip::Unparsable(format!("a <mode> without <{name}>")))?;
        let value = doc.at(at).text.trim();
        value
            .parse()
            .map_err(|_| Skip::Unparsable(format!("<{name}>{value}</{name}>")))
    };
    let (width, height) = (number("width")?, number("height")?);
    if (width, height) != (target.width, target.height) {
        return Err(Skip::Resolution(format!("{width}x{height}")));
    }
    if doc.children(mode, "flag").next().is_some() {
        return Err(Skip::Interlaced);
    }
    // Fixed is what no element says. The setting stays as saved (the service keeps the one the panel
    // runs with), so the rate has to be one the panel has with it.
    let ratemode = doc.only(mode, "ratemode").map_err(Skip::Unparsable)?;
    let variable = match ratemode.map(|at| doc.at(at).text.as_str()) {
        None | Some("fixed") => false,
        Some("variable") => true,
        Some(other) => {
            return Err(Skip::Unparsable(format!("<ratemode>{other}</ratemode>")));
        }
    };
    let has = if variable {
        target.has_variable
    } else {
        target.has_fixed
    };
    if !has {
        return Err(Skip::VrrDiffers);
    }
    let rate = doc.only(mode, "rate").map_err(Skip::Unparsable)?;
    let rate = doc.at(rate.ok_or_else(|| Skip::Unparsable("a <mode> without <rate>".into()))?);
    let was = rate.text.clone();
    let saved: f32 = was
        .trim()
        .parse()
        .map_err(|_| Skip::Unparsable(format!("<rate>{was}</rate>")))?;
    let wanted: f32 = target.rate.parse().map_err(|_| Skip::NotAMode)?;
    if (saved - wanted).abs() < SAME_RATE {
        return Ok((None, was));
    }
    if !rate.plain {
        return Err(Skip::Odd("<rate>"));
    }
    Ok((Some(rate.inner.clone()), was))
}

/// One `<configuration>`, as far as it matters here.
struct Configuration {
    monitors: Vec<Spec>,
    layout_mode: Option<u32>,
    /// Each enabled monitor, its `<mode>`, and whether another monitor shows the same picture.
    shown: Vec<(Spec, Option<usize>, bool)>,
}

impl Configuration {
    fn read(doc: &xml::Document, config: usize) -> Result<Self, String> {
        let layout_mode = match doc.only(config, "layoutmode")? {
            None => None,
            Some(at) => match doc.at(at).text.as_str() {
                "logical" => Some(1),
                "physical" => Some(2),
                other => return Err(format!("<layoutmode>{other}</layoutmode>")),
            },
        };
        let mut monitors = Vec::new();
        let mut shown = Vec::new();
        for logical in doc.children(config, "logicalmonitor") {
            let inside: Vec<usize> = doc.children(logical, "monitor").collect();
            for &monitor in &inside {
                let spec = doc.only(monitor, "monitorspec")?;
                let spec = spec_of(doc, spec.ok_or("a <monitor> without <monitorspec>")?)?;
                if shown.iter().any(|s: &(Spec, _, _)| s.0 == spec) {
                    return Err(format!("{} twice in one layout", spec.0));
                }
                monitors.push(spec.clone());
                shown.push((spec, doc.only(monitor, "mode")?, inside.len() > 1));
            }
        }
        for disabled in doc.children(config, "disabled") {
            for spec in doc.children(disabled, "monitorspec") {
                monitors.push(spec_of(doc, spec)?);
            }
        }
        monitors.sort();
        Ok(Self {
            monitors,
            layout_mode,
            shown,
        })
    }
}

/// As Mutter compares it: every text as it is.
fn spec_of(doc: &xml::Document, spec: usize) -> Result<Spec, String> {
    let field = |name| -> Result<String, String> {
        Ok(doc
            .only(spec, name)?
            .map(|at| doc.at(at).text.clone())
            .unwrap_or_default())
    };
    Ok((
        field("connector")?,
        field("vendor")?,
        field("product")?,
        field("serial")?,
    ))
}

/// The new file that [`replace`] renames over `path`, always the same: `.monitors.xml.legion-control`.
fn temporary(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.legion-control"))
}

/// Replaces `path` with `new` in one step: a new file in the same folder with permissions `mode`,
/// renamed over it, unless the file no longer holds `old`.
fn replace(path: &Path, old: &[u8], new: &[u8], mode: u32) -> Result<(), Skip> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let temporary = temporary(path);
    let written = (|| {
        // Left by a service that was stopped while it wrote (systemd ends it at logout, and nothing
        // cleans up then); only one runs for a user. Not followed if it is a link.
        match fs::remove_file(&temporary) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(new)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        file.sync_all()
    })();
    let result = match (written, fs::read(path)) {
        (Err(err), _) => Err(Skip::Unwritable(err)),
        (_, Err(err)) => Err(Skip::Unreadable(err)),
        (_, Ok(now)) if now != old => Err(Skip::Changed),
        _ => fs::rename(&temporary, path).map_err(Skip::Unwritable),
    };
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    } else if let Ok(dir) = fs::File::open(dir) {
        let _ = dir.sync_all();
    }
    result
}

/// Just enough XML for `monitors.xml`, with where each element is in the text. Refuses what it does
/// not know (a DTD's own declarations, entities but the five and numbers, names outside ASCII).
mod xml {
    use std::ops::Range;

    type Attributes = Vec<(String, String)>;

    #[derive(Debug)]
    pub struct Element {
        pub name: String,
        attributes: Attributes,
        /// Between the two tags; empty for `<a/>`.
        pub inner: Range<usize>,
        children: Vec<usize>,
        /// The character data, references resolved and CDATA included, comments left out.
        pub text: String,
        /// Nothing between the tags but character data.
        pub plain: bool,
    }

    impl Element {
        pub fn attribute(&self, name: &str) -> Option<&str> {
            let found = self.attributes.iter().find(|(n, _)| n == name);
            found.map(|(_, value)| value.as_str())
        }
    }

    /// Every element, the root first.
    #[derive(Debug)]
    pub struct Document(Vec<Element>);

    impl Document {
        pub fn at(&self, element: usize) -> &Element {
            &self.0[element]
        }

        pub fn children<'a>(
            &'a self,
            of: usize,
            name: &'a str,
        ) -> impl Iterator<Item = usize> + 'a {
            let children = self.0[of].children.iter().copied();
            children.filter(move |&c| self.0[c].name == name)
        }

        /// The child `name`, if there is one; more than one is a mistake.
        pub fn only(&self, of: usize, name: &str) -> Result<Option<usize>, String> {
            let mut found = self.children(of, name);
            match (found.next(), found.next()) {
                (_, Some(_)) => Err(format!("<{name}> twice in <{}>", self.0[of].name)),
                (first, None) => Ok(first),
            }
        }
    }

    struct Reader<'a> {
        text: &'a str,
        at: usize,
    }

    impl Reader<'_> {
        fn rest(&self) -> &str {
            &self.text[self.at..]
        }

        fn eat(&mut self, what: &str) -> bool {
            let found = self.rest().starts_with(what);
            if found {
                self.at += what.len();
            }
            found
        }

        fn spaces(&mut self) -> usize {
            let rest = self.rest();
            let skipped = rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
            self.at += skipped;
            skipped
        }

        /// Up to and over `end`; returns what is before it.
        fn until(&mut self, end: &str, what: &str) -> Result<Range<usize>, String> {
            let found = self.rest().find(end).ok_or_else(|| self.fault(what))?;
            let range = self.at..self.at + found;
            self.at = range.end + end.len();
            Ok(range)
        }

        fn name(&mut self) -> Result<String, String> {
            let rest = self.rest().as_bytes();
            let first = |b: u8| b.is_ascii_alphabetic() || b == b'_' || b == b':';
            let next = |b: &u8| b.is_ascii_alphanumeric() || b"_:.-".contains(b);
            if !rest.first().copied().is_some_and(first) {
                return Err(self.fault("a name"));
            }
            let len = 1 + rest[1..].iter().take_while(|b| next(b)).count();
            let name = self.rest()[..len].to_owned();
            self.at += len;
            Ok(name)
        }

        fn fault(&self, what: &str) -> String {
            let line = self.text[..self.at.min(self.text.len())]
                .lines()
                .count()
                .max(1);
            format!("{what} expected on line {line}")
        }

        /// The tag from after `<`: its name, attributes and whether it is empty (`/>`).
        fn start_tag(&mut self) -> Result<(String, Attributes, bool), String> {
            let name = self.name()?;
            let mut attributes = Vec::new();
            loop {
                let spaced = self.spaces() > 0;
                if self.eat("/>") {
                    return Ok((name, attributes, true));
                }
                if self.eat(">") {
                    return Ok((name, attributes, false));
                }
                if !spaced {
                    return Err(self.fault("“>”"));
                }
                let attribute = self.name()?;
                self.spaces();
                if !self.eat("=") {
                    return Err(self.fault("“=”"));
                }
                self.spaces();
                let quote = match self.rest().chars().next() {
                    Some(q @ ('"' | '\'')) => q,
                    _ => return Err(self.fault("a quoted value")),
                };
                self.at += 1;
                let raw = self.until(&quote.to_string(), "the end of a value")?;
                let raw = &self.text[raw];
                if raw.contains('<') {
                    return Err(self.fault("a value without “<”"));
                }
                attributes.push((attribute, unescape(raw).map_err(|e| self.fault(&e))?));
            }
        }
    }

    pub fn parse(text: &str) -> Result<Document, String> {
        let mut r = Reader { text, at: 0 };
        r.eat("\u{feff}");
        let mut elements: Vec<Element> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        loop {
            let Some(&parent) = open.last() else {
                // Before and after the root.
                r.spaces();
                if r.rest().is_empty() {
                    break;
                }
                if r.eat("<!--") {
                    r.until("-->", "the end of a comment")?;
                } else if r.eat("<?") {
                    r.until("?>", "the end of an instruction")?;
                } else if elements.is_empty() && r.eat("<!DOCTYPE") {
                    let declaration = r.until(">", "the end of the DOCTYPE")?;
                    if text[declaration].contains('[') {
                        return Err("a DOCTYPE with declarations".into());
                    }
                } else if elements.is_empty() && r.rest().starts_with('<') {
                    open_element(&mut r, &mut elements, &mut open, None)?;
                } else {
                    return Err(r.fault("nothing more"));
                }
                continue;
            };
            let start = r.at;
            if r.rest().is_empty() {
                return Err(format!("the file ends inside <{}>", elements[parent].name));
            } else if r.eat("<!--") {
                r.until("-->", "the end of a comment")?;
                elements[parent].plain = false;
            } else if r.eat("<![CDATA[") {
                let data = r.until("]]>", "the end of CDATA")?;
                elements[parent].text.push_str(&text[data]);
                elements[parent].plain = false;
            } else if r.eat("<?") {
                r.until("?>", "the end of an instruction")?;
                elements[parent].plain = false;
            } else if r.eat("</") {
                let name = r.name()?;
                r.spaces();
                if name != elements[parent].name || !r.eat(">") {
                    return Err(r.fault(&format!("</{}>", elements[parent].name)));
                }
                elements[parent].inner.end = start;
                open.pop();
            } else if r.rest().starts_with("<!") {
                return Err(r.fault("an element"));
            } else if r.rest().starts_with('<') {
                elements[parent].plain = false;
                open_element(&mut r, &mut elements, &mut open, Some(parent))?;
            } else {
                let end = r.rest().find('<').map_or(text.len(), |n| r.at + n);
                let data = unescape(&text[start..end]).map_err(|e| r.fault(&e))?;
                elements[parent].text.push_str(&data);
                r.at = end;
            }
        }
        if elements.is_empty() {
            return Err("no element".into());
        }
        Ok(Document(elements))
    }

    fn open_element(
        r: &mut Reader,
        elements: &mut Vec<Element>,
        open: &mut Vec<usize>,
        parent: Option<usize>,
    ) -> Result<(), String> {
        r.at += 1;
        let (name, attributes, empty) = r.start_tag()?;
        let index = elements.len();
        elements.push(Element {
            name,
            attributes,
            inner: r.at..r.at,
            children: Vec::new(),
            text: String::new(),
            plain: true,
        });
        if let Some(parent) = parent {
            elements[parent].children.push(index);
        }
        if !empty {
            open.push(index);
        }
        Ok(())
    }

    fn unescape(raw: &str) -> Result<String, String> {
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(amp) = rest.find('&') {
            out.push_str(&rest[..amp]);
            let semicolon = rest[amp..].find(';').ok_or("“;” after “&”")?;
            let entity = &rest[amp + 1..amp + semicolon];
            let number = |digits: &str, radix| u32::from_str_radix(digits, radix).ok();
            let c = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => match entity.strip_prefix('#') {
                    Some(hex) if hex.starts_with(['x', 'X']) => number(&hex[1..], 16),
                    Some(decimal) => number(decimal, 10),
                    None => None,
                }
                .and_then(char::from_u32),
            };
            out.push(c.ok_or_else(|| format!("a known entity, not “&{entity};”"))?);
            rest = &rest[amp + semicolon + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
