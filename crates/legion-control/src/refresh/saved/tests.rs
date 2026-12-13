//! The saved layout: the 82RG's own file, and made-up ones with what a file can also hold.

use std::os::unix::fs::symlink;

use super::{
    super::layout::testing::{SCALE, external, laptop, panel, shown, spec, state},
    *,
};

const HIGH: &str = "2560x1600@165.004+vrr";
const HIGH_FIXED: &str = "2560x1600@165.004";
const LOW: &str = "2560x1600@60.002+vrr";

/// The 82RG's file (GNOME 50.1, 2026-12), left at 60 Hz by a change that was kept: the panel on the
/// AMD GPU in Hybrid (eDP-2), and on the NVIDIA one in dGPU only (eDP-1).
const REAL: &str = r#"<monitors version="2">
  <configuration>
    <layoutmode>logical</layoutmode>
    <logicalmonitor>
      <x>0</x>
      <y>0</y>
      <scale>1.3333333730697632</scale>
      <primary>yes</primary>
      <monitor>
        <monitorspec>
          <connector>eDP-2</connector>
          <vendor>BOE</vendor>
          <product>0x0a9b</product>
          <serial>0x00000000</serial>
        </monitorspec>
        <mode>
          <width>2560</width>
          <height>1600</height>
          <rate>60.002</rate>
          <ratemode>variable</ratemode>
        </mode>
      </monitor>
    </logicalmonitor>
  </configuration>
  <configuration>
    <layoutmode>logical</layoutmode>
    <logicalmonitor>
      <x>0</x>
      <y>0</y>
      <scale>1.3333333730697632</scale>
      <primary>yes</primary>
      <monitor>
        <monitorspec>
          <connector>eDP-1</connector>
          <vendor>BOE</vendor>
          <product>0x0a9b</product>
          <serial>0x00000000</serial>
        </monitorspec>
        <mode>
          <width>2560</width>
          <height>1600</height>
          <rate>165.004</rate>
          <ratemode>variable</ratemode>
        </mode>
      </monitor>
    </logicalmonitor>
  </configuration>
</monitors>
"#;

/// A `<monitor>` as Mutter writes it; `rate` is "60.002" or "60.002+vrr".
fn monitor(connector: &str, size: &str, rate: &str) -> String {
    let (connector, vendor, product, serial) = spec(connector);
    let (width, height) = size.split_once('x').unwrap();
    let (rate, ratemode) = match rate.strip_suffix("+vrr") {
        Some(rate) => (rate, "\n          <ratemode>variable</ratemode>"),
        None => (rate, ""),
    };
    format!(
        "      <monitor>
        <monitorspec>
          <connector>{connector}</connector>
          <vendor>{vendor}</vendor>
          <product>{product}</product>
          <serial>{serial}</serial>
        </monitorspec>
        <mode>
          <width>{width}</width>
          <height>{height}</height>
          <rate>{rate}</rate>{ratemode}
        </mode>
      </monitor>
"
    )
}

fn logical(x: i32, scale: &str, monitors: &[String]) -> String {
    let primary = if x == 0 {
        "      <primary>yes</primary>\n"
    } else {
        ""
    };
    format!(
        "    <logicalmonitor>
      <x>{x}</x>
      <y>0</y>
      <scale>{scale}</scale>
{primary}{}    </logicalmonitor>
",
        monitors.concat()
    )
}

fn configuration(logical: &[String], disabled: &[&str]) -> String {
    let disabled: String = disabled
        .iter()
        .map(|c| {
            let (connector, vendor, product, serial) = spec(c);
            format!(
                "    <disabled>
      <monitorspec>
        <connector>{connector}</connector>
        <vendor>{vendor}</vendor>
        <product>{product}</product>
        <serial>{serial}</serial>
      </monitorspec>
    </disabled>
"
            )
        })
        .collect();
    format!(
        "  <configuration>\n    <layoutmode>logical</layoutmode>\n{}{disabled}  </configuration>\n",
        logical.concat()
    )
}

fn file(configurations: &[String]) -> String {
    format!(
        "<monitors version=\"2\">\n{}</monitors>\n",
        configurations.concat()
    )
}

const SCALE_TEXT: &str = "1.3333333730697632";

/// The laptop alone, saved with the panel at `rate`.
fn alone(rate: &str) -> String {
    let panel = monitor("eDP-2", "2560x1600", rate);
    configuration(&[logical(0, SCALE_TEXT, &[panel])], &[])
}

/// With a monitor on DP-1 to its right.
fn docked(rate: &str) -> String {
    let panel = monitor("eDP-2", "2560x1600", rate);
    let dell = monitor("DP-1", "3840x2160", "59.997");
    configuration(
        &[
            logical(0, SCALE_TEXT, &[panel]),
            logical(1920, "1.5", &[dell]),
        ],
        &[],
    )
}

fn docked_state(mode: &str) -> State {
    state(
        vec![
            panel(Some(mode)),
            external("DP-1", Some("3840x2160@59.997")),
        ],
        vec![
            shown(0, 0, SCALE, true, &["eDP-2"]),
            shown(1920, 0, 1.5, false, &["DP-1"]),
        ],
    )
}

fn plugged_in(state: &State) -> Target {
    target(state, HIGH).unwrap()
}

/// The new text, checked to be the one that needs nothing more.
fn edited(text: &str, target: &Target) -> String {
    let (new, _) = edit(text, target).unwrap().expect("a change");
    assert!(edit(&new, target).unwrap().is_none(), "{new}");
    new
}

fn skipped(text: &str, target: &Target) -> String {
    match edit(text, target) {
        Err(skip) => format!("{skip:?}"),
        Ok(done) => panic!("{done:?}"),
    }
}

#[test]
fn the_82rgs_file_gets_the_rate_and_nothing_else() {
    let target = plugged_in(&laptop(LOW));
    let (new, was) = edit(REAL, &target).unwrap().unwrap();
    assert_eq!(was, "60.002");
    assert_eq!(
        new,
        REAL.replacen("<rate>60.002</rate>", "<rate>165.004</rate>", 1)
    );
    assert_eq!(edit(&new, &target).unwrap(), None);
    // The same when the session already runs at 165 Hz.
    assert_eq!(
        edit(REAL, &plugged_in(&laptop(HIGH))).unwrap().unwrap().0,
        new
    );

    // In dGPU only the panel is eDP-1, whose layout has the rate.
    let mut dgpu = laptop(HIGH);
    dgpu.1[0].0 = spec("eDP-1");
    dgpu.2[0].5 = vec![spec("eDP-1")];
    assert_eq!(edit(REAL, &plugged_in(&dgpu)).unwrap(), None);
}

#[test]
fn only_the_layout_of_the_monitors_connected_now() {
    let both = |a: &str, b: &str| file(&[alone(a), docked(b)]);
    let saved = both("60.002+vrr", "60.002+vrr");
    // The second <rate>60.002</rate> in the file is the docked layout's.
    let second = saved.rfind("<rate>60.002</rate>").unwrap();
    let mut only_docked = saved.clone();
    only_docked.replace_range(second..second + 19, "<rate>165.004</rate>");
    assert_eq!(
        edited(&saved, &plugged_in(&laptop(HIGH))),
        both("165.004+vrr", "60.002+vrr")
    );
    assert_eq!(
        edited(&saved, &plugged_in(&docked_state(HIGH))),
        only_docked
    );
    // The other monitor's rate stays.
    assert!(only_docked.contains("<rate>59.997</rate>"));

    // Connected but off is in the set too: its layout has it in <disabled>, which stays as it is.
    let off = configuration(
        &[logical(
            0,
            SCALE_TEXT,
            &[monitor("eDP-2", "2560x1600", "60.002+vrr")],
        )],
        &["HDMI-1"],
    );
    let saved = file(&[alone("165.004+vrr"), off.clone()]);
    let hdmi_off = state(
        vec![panel(Some(HIGH)), external("HDMI-1", None)],
        vec![shown(0, 0, SCALE, true, &["eDP-2"])],
    );
    let new = edited(&saved, &plugged_in(&hdmi_off));
    assert_eq!(
        new,
        saved.replacen("<rate>60.002</rate>", "<rate>165.004</rate>", 1)
    );

    // A monitor the file does not know.
    let other = state(
        vec![
            panel(Some(HIGH)),
            external("DP-2", Some("3840x2160@59.997")),
        ],
        vec![
            shown(0, 0, SCALE, true, &["eDP-2"]),
            shown(1920, 0, 1.5, false, &["DP-2"]),
        ],
    );
    assert_eq!(skipped(&saved, &plugged_in(&other)), "NoConfiguration");
    assert_eq!(
        skipped(&file(&[]), &plugged_in(&laptop(HIGH))),
        "NoConfiguration"
    );
}

#[test]
fn comments_odd_spaces_and_crlf_stay() {
    let target = plugged_in(&laptop(HIGH));
    let by_hand = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!-- written by hand -->
<!DOCTYPE monitors>
<monitors version='2' >
\t<configuration>
\t\t<logicalmonitor><x>0</x><y>0</y><scale>1.3333333730697632</scale><primary>yes</primary>
\t\t\t<monitor>
\t\t\t\t<monitorspec><connector>eDP-2</connector><!-- the panel --><vendor>BOE</vendor><product>&#x30;x0a9b</product><serial><![CDATA[0x00000000]]></serial></monitorspec>
\t\t\t\t<mode><width> 2560 </width><height>1600</height><rate>60.002</rate><ratemode>variable</ratemode></mode>
\t\t\t\t<colormode>default</colormode><unknown later=\"a &amp; b\"/>
\t\t\t</monitor>
\t\t</logicalmonitor>
\t\t<layoutmode>logical</layoutmode>
\t</configuration >
</monitors>
<!-- the end -->
";
    let new = edited(by_hand, &target);
    assert_eq!(
        new,
        by_hand.replace("<rate>60.002</rate>", "<rate>165.004</rate>")
    );

    let crlf = REAL.replace('\n', "\r\n");
    let expected = REAL.replacen("<rate>60.002</rate>", "<rate>165.004</rate>", 1);
    assert_eq!(edited(&crlf, &target), expected.replace('\n', "\r\n"));
    // Saved without <ratemode>: no line is added, whatever the session runs with.
    let fixed = file(&[alone("60.002")]).replace('\n', "\r\n");
    assert_eq!(
        edited(&fixed, &target),
        fixed.replacen("<rate>60.002</rate>", "<rate>165.004</rate>", 1)
    );

    // Where the text is to change it has to be text alone.
    let commented = REAL.replacen(
        "<rate>60.002</rate>",
        "<rate>60.002<!-- 60 Hz --></rate>",
        1,
    );
    assert_eq!(skipped(&commented, &target), "Odd(\"<rate>\")");
    // A comment in a rate that stays is no matter.
    let mut right = laptop(HIGH);
    right.1[0].0 = spec("eDP-1");
    right.2[0].5 = vec![spec("eDP-1")];
    let commented = REAL.replacen("<rate>165.004</rate>", "<rate>165.004<!-- x --></rate>", 1);
    assert_eq!(edit(&commented, &plugged_in(&right)).unwrap(), None);
}

#[test]
fn the_rate_is_one_of_the_panels_at_the_saved_resolution() {
    let laptop_now = laptop(HIGH);
    let not = |mode| format!("{:?}", target(&laptop_now, mode).unwrap_err());
    assert_eq!(not("2560x1600@144.000"), "NotAMode");
    assert_eq!(not("165.004"), "NotAMode");
    // A rate whose ID does not say what Mutter would write.
    let mut odd = laptop(HIGH);
    odd.1[0].1[0].3 = 165.0;
    assert_eq!(
        format!("{:?}", target(&odd, HIGH_FIXED).unwrap_err()),
        "NotAMode"
    );
    // As written into the file: three decimals of the rate Mutter reports (a float).
    let mut real = laptop(HIGH);
    real.1[0].1[0].3 = f64::from(165.004_f32);
    assert_eq!(target(&real, HIGH_FIXED).unwrap().rate, "165.004");
    // Not while the panel is off or mirrored.
    let off = state(
        vec![panel(None), external("DP-1", Some("3840x2160@59.997"))],
        vec![shown(0, 0, 1.5, true, &["DP-1"])],
    );
    assert_eq!(format!("{:?}", target(&off, HIGH).unwrap_err()), "NoPanel");

    // Saved at another resolution, or the service's mode is at another one.
    let lower = file(&[configuration(
        &[logical(
            0,
            "1.25",
            &[monitor("eDP-2", "1920x1200", "60.002+vrr")],
        )],
        &[],
    )]);
    assert_eq!(
        skipped(&lower, &plugged_in(&laptop(HIGH))),
        "Resolution(\"1920x1200\")"
    );
    let at_1920 = target(&laptop(HIGH), "1920x1200@165.004+vrr").unwrap();
    assert_eq!(skipped(REAL, &at_1920), "Resolution(\"2560x1600\")");
    let interlaced = REAL.replacen("</ratemode>", "</ratemode>\n<flag>interlace</flag>", 1);
    assert_eq!(
        skipped(&interlaced, &plugged_in(&laptop(HIGH))),
        "Interlaced"
    );
}

#[test]
fn variable_refresh_rate_stays_as_saved() {
    let vrr = plugged_in(&laptop(HIGH));
    let fixed = target(&laptop(HIGH_FIXED), HIGH_FIXED).unwrap();
    let only_rate = |saved: &str| saved.replacen("<rate>60.002</rate>", "<rate>165.004</rate>", 1);

    // Saved without <ratemode> (fixed, as Mutter writes it), as variable, or as fixed in words: only
    // the rate changes, also when the session runs with the other setting (one that was not kept, or
    // Mutter's preferred mode after the saved one was gone).
    let without = file(&[alone("60.002")]);
    let variable = file(&[alone("60.002+vrr")]);
    let said = variable.replace("<ratemode>variable<", "<ratemode>fixed<");
    for saved in [&without, &variable, &said] {
        for now in [&vrr, &fixed] {
            assert_eq!(edited(saved, now), only_rate(saved), "{saved}");
        }
    }
    let odd = said.replace("<ratemode>fixed<", "<ratemode>sometimes<");
    assert!(skipped(&odd, &vrr).starts_with("Unparsable"));
    // Not changed, so a comment in it is no matter.
    let commented = variable.replace("<ratemode>variable<", "<ratemode>variable<!-- VRR --><");
    assert_eq!(edited(&commented, &fixed), only_rate(&commented));

    // Only where the panel has the rate with the saved setting: not on one without variable refresh
    // rate (no longer offered by the kernel or Mutter), or with it only at other rates.
    let mut none = laptop(HIGH_FIXED);
    none.1[0].1.retain(|m| !layout::is_variable(m));
    let none = target(&none, HIGH_FIXED).unwrap();
    assert_eq!(skipped(&variable, &none), "VrrDiffers");
    assert_eq!(skipped(&file(&[alone("165.004+vrr")]), &none), "VrrDiffers");
    assert_eq!(edited(&without, &none), only_rate(&without));
    assert_eq!(edited(&said, &none), only_rate(&said));
    let mut no_fixed = laptop(HIGH);
    no_fixed.1[0].1.retain(|m| m.0 != HIGH_FIXED);
    let no_fixed = target(&no_fixed, HIGH).unwrap();
    assert_eq!(skipped(&without, &no_fixed), "VrrDiffers");
    assert_eq!(skipped(&said, &no_fixed), "VrrDiffers");
    assert_eq!(edited(&variable, &no_fixed), only_rate(&variable));
    // Found by the exact ID: an interlaced mode at that rate is not one.
    let mut interlaced = laptop(HIGH_FIXED);
    interlaced.1[0].1.retain(|m| !layout::is_variable(m));
    let mut odd = interlaced.1[0].1[0].clone();
    odd.0 = "2560x1600i@165.004+vrr".into();
    odd.6.insert(
        "refresh-rate-mode".into(),
        layout::testing::value("variable"),
    );
    odd.6
        .insert("is-interlaced".into(), layout::testing::value(true));
    odd.6.remove("is-current");
    interlaced.1[0].1.push(odd);
    let interlaced = target(&interlaced, HIGH_FIXED).unwrap();
    assert_eq!(skipped(&variable, &interlaced), "VrrDiffers");

    // Within 0.001 Hz it is the same rate to Mutter.
    for same in ["165.004", " 165.0040", "165.0045"] {
        let saved = file(&[alone("165.004+vrr")]).replace(">165.004<", &format!(">{same}<"));
        assert_eq!(edit(&saved, &vrr).unwrap(), None, "{same}");
    }
}

#[test]
fn files_it_does_not_understand_are_left_alone() {
    let target = plugged_in(&laptop(HIGH));
    let saved = file(&[alone("60.002+vrr")]);
    let unparsable = |text: &str| {
        let skip = skipped(text, &target);
        assert!(skip.starts_with("Unparsable"), "{skip}\n{text}");
    };
    unparsable(&saved[..saved.len() / 2]);
    // Cut off in a text, or right after a tag.
    unparsable(&saved[..saved.find("60.0").unwrap() + 4]);
    unparsable(&saved[..saved.find("<rate>").unwrap() + 6]);
    unparsable("");
    unparsable("not xml");
    unparsable(&saved.replace("</rate>", "</width>"));
    unparsable(&saved.replace("BOE", "B&E"));
    unparsable(&saved.replace("BOE", "&nbsp;"));
    unparsable(&saved.replace("<rate>60.002<", "<rate>60 Hz<"));
    unparsable(&saved.replace(
        "<monitors",
        "<!DOCTYPE monitors [<!ENTITY a \"b\">]>\n<monitors",
    ));
    unparsable(&saved.replace("logical<", "sideways<"));
    unparsable(&format!("{saved}<monitors version=\"2\"/>"));
    unparsable(&format!("{saved}text"));
    unparsable(
        &saved
            .replace("<monitors", "<monitorz")
            .replace("</monitors", "</monitorz"),
    );
    unparsable(&saved.replace("<rate>", "<rate>60.002</rate><rate>"));
    assert_eq!(
        skipped(&saved.replace("version=\"2\"", "version=\"1\""), &target),
        "Version(\"1\")"
    );
    assert_eq!(
        skipped(&saved.replace(" version=\"2\"", ""), &target),
        "Version(\"\")"
    );

    // Two layouts for the same monitors.
    assert_eq!(
        skipped(&file(&[alone("60.002"), alone("60.002")]), &target),
        "Several"
    );
    // ...unless one is for the other layout mode, which only counts when it is said.
    let physical = alone("165.004").replace(">logical<", ">physical<");
    let two = file(&[physical.clone(), alone("60.002+vrr")]);
    assert_eq!(
        edited(&two, &target),
        file(&[physical, alone("165.004+vrr")])
    );
    let unsaid = alone("60.002+vrr").replace("    <layoutmode>logical</layoutmode>\n", "");
    assert!(edit(&file(&[unsaid]), &target).unwrap().is_some());

    // The panel is off or mirrored in that layout: not the service's business.
    let dell = monitor("DP-1", "3840x2160", "59.997");
    let off = configuration(
        &[logical(0, "1.5", std::slice::from_ref(&dell))],
        &["eDP-2"],
    );
    let docked_now = plugged_in(&docked_state(HIGH));
    assert_eq!(skipped(&file(&[off]), &docked_now), "PanelOff");
    let panel = monitor("eDP-2", "2560x1600", "60.002");
    let mirrored = configuration(&[logical(0, "1", &[panel, dell])], &[]);
    assert_eq!(skipped(&file(&[mirrored]), &docked_now), "Mirrored");
}

/// A folder of its own for each test.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lc-saved-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn the_file_is_replaced_in_one_step_only_when_it_changes() {
    let dir = folder("write");
    let path = dir.join(FILE);
    let target = plugged_in(&laptop(HIGH));

    // No saved layout: a login takes the preferred mode, and none is made.
    assert!(matches!(keep(&path, &target), Err(Skip::Missing)));
    assert_eq!(listing(&dir), [""; 0]);

    fs::write(&path, REAL).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
    fs::write(dir.join("monitors.xml~"), "Mutter's backup").unwrap();
    let before = fs::metadata(&path).unwrap();
    assert_eq!(
        keep(&path, &target).unwrap(),
        Kept::Written {
            was: "60.002".into()
        }
    );
    let after = fs::metadata(&path).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        REAL.replacen("<rate>60.002</rate>", "<rate>165.004</rate>", 1)
    );
    assert_eq!(after.mode() & 0o7777, 0o640);
    assert_ne!(
        after.ino(),
        before.ino(),
        "a new file, renamed over the old one"
    );
    assert_eq!(listing(&dir), ["monitors.xml", "monitors.xml~"]);
    assert_eq!(
        fs::read_to_string(dir.join("monitors.xml~")).unwrap(),
        "Mutter's backup"
    );

    // Nothing to change: not even written.
    assert_eq!(keep(&path, &target).unwrap(), Kept::Already);
    let again = fs::metadata(&path).unwrap();
    assert_eq!(
        (again.ino(), again.mtime_nsec()),
        (after.ino(), after.mtime_nsec())
    );

    // Made read-only by the user, to keep it as it is: left so, although renaming over it would work.
    fs::write(&path, REAL).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o444)).unwrap();
    let pinned = fs::metadata(&path).unwrap();
    assert!(matches!(keep(&path, &target), Err(Skip::ReadOnly)));
    assert_eq!(fs::read_to_string(&path).unwrap(), REAL);
    assert_eq!(fs::metadata(&path).unwrap().ino(), pinned.ino());
    assert_eq!(listing(&dir), ["monitors.xml", "monitors.xml~"]);
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();

    // What a run that was stopped while it wrote left behind is cleared by the next write: a file,
    // even a read-only one, or a link, whose target stays as it is.
    let leftover = temporary(&path);
    assert_eq!(leftover, dir.join(".monitors.xml.legion-control"));
    fs::write(&leftover, "<monitors version=\"2\">").unwrap();
    fs::set_permissions(&leftover, Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(keep(&path, &target), Ok(Kept::Written { .. })));
    assert_eq!(listing(&dir), ["monitors.xml", "monitors.xml~"]);
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
    fs::write(&path, REAL).unwrap();
    fs::write(dir.join("elsewhere.xml"), REAL).unwrap();
    symlink("elsewhere.xml", &leftover).unwrap();
    assert!(matches!(keep(&path, &target), Ok(Kept::Written { .. })));
    assert_eq!(fs::read_to_string(dir.join("elsewhere.xml")).unwrap(), REAL);
    assert_eq!(
        listing(&dir),
        ["elsewhere.xml", "monitors.xml", "monitors.xml~"]
    );
    // Something that is not removed so: nothing is written.
    fs::write(&path, REAL).unwrap();
    fs::create_dir(&leftover).unwrap();
    assert!(matches!(keep(&path, &target), Err(Skip::Unwritable(_))));
    assert_eq!(fs::read_to_string(&path).unwrap(), REAL);
    fs::remove_dir(&leftover).unwrap();

    // Left as they are.
    for text in [&b"<monitors version=\"2\">"[..], b"\xff<monitors/>"] {
        fs::write(&path, text).unwrap();
        assert!(matches!(keep(&path, &target), Err(Skip::Unparsable(_))));
        assert_eq!(fs::read(&path).unwrap(), text);
    }
    fs::write(dir.join("elsewhere.xml"), REAL).unwrap();
    fs::remove_file(&path).unwrap();
    symlink("elsewhere.xml", &path).unwrap();
    assert!(matches!(keep(&path, &target), Err(Skip::NotOurs)));
    assert_eq!(fs::read_to_string(dir.join("elsewhere.xml")).unwrap(), REAL);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(matches!(keep(&path, &target), Err(Skip::NotOurs)));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_file_that_changes_meanwhile_wins() {
    let dir = folder("race");
    let path = dir.join(FILE);
    fs::write(&path, REAL).unwrap();
    let other = REAL.replace("60.002", "120.000");
    let result = replace(&path, b"what was read", other.as_bytes(), 0o664);
    assert!(matches!(result, Err(Skip::Changed)));
    assert_eq!(fs::read_to_string(&path).unwrap(), REAL);
    assert_eq!(listing(&dir), [FILE]);
    let _ = fs::remove_dir_all(&dir);
}

/// What a copy of a real file would become on the 82RG, plugged in; writes nothing:
/// `MONITORS_XML=<copy> cargo test -p legion-control saved_layout_of_a_copy -- --ignored --nocapture`.
#[test]
#[ignore]
fn saved_layout_of_a_copy() {
    let path = std::env::var("MONITORS_XML").expect("MONITORS_XML=<a copy of monitors.xml>");
    let text = fs::read_to_string(&path).unwrap();
    for (name, now) in [("laptop alone", laptop(LOW)), ("docked", docked_state(LOW))] {
        match edit(&text, &plugged_in(&now)) {
            Ok(None) => println!("{name}: right already"),
            Ok(Some((new, was))) => {
                println!("{name}: {was} -> 165.004");
                let old: Vec<&str> = text.lines().collect();
                for (n, line) in new.lines().enumerate() {
                    if old.get(n) != Some(&line) {
                        println!("  line {}: {:?} -> {line:?}", n + 1, old.get(n));
                    }
                }
            }
            Err(skip) => println!("{name}: left alone, {skip}"),
        }
    }
}
