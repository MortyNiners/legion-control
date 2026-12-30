use std::cell::RefCell;

use legion_control_core::fake::FakeLaptop;
use zbus::Variant;

use super::*;

const CHOICES_82RG: &str = "low-power balanced performance custom";

#[test]
fn each_mode_has_the_profile_that_writes_it() {
    let of = |name| profile_for(name, CHOICES_82RG);
    assert_eq!(of("low-power"), Some("power-saver"));
    assert_eq!(of("balanced"), Some("balanced"));
    assert_eq!(of("performance"), Some("performance"));
    for name in ["custom", "max-power", "cool", "", "Performance"] {
        assert_eq!(of(name), None, "{name}");
    }
}

#[test]
fn a_profile_that_would_write_another_name_is_never_asked_for() {
    // Linux 6.17 and 6.18 with GameZone: Performance is `balanced-performance` there. The profile
    // it is read as writes `balanced`.
    let gamezone = "low-power balanced balanced-performance performance custom";
    assert_eq!(profile_for("balanced-performance", gamezone), None);
    assert_eq!(
        profile_for("quiet", "quiet balanced performance"),
        Some("power-saver")
    );
    assert_eq!(
        profile_for("quiet", "low-power quiet balanced performance"),
        None
    );
    // Neither name for its Power Saver, which then writes `balanced` too: a Power Saver chosen in
    // the desktop is not to be taken for a change it missed.
    let no_saver = "balanced balanced-performance performance";
    assert_eq!(profile_for("balanced", no_saver), None);
    assert_eq!(profile_for("performance", no_saver), Some("performance"));
    let quiet = "quiet balanced performance";
    assert_eq!(profile_for("balanced", quiet), Some("balanced"));
    assert_eq!(expected(FakeLaptop::new("lll-0.0.20-6.18").sysfs()), None);
    // Not used by power-profiles-daemon.
    assert_eq!(profile_for("low-power", "low-power balanced"), None);
    assert_eq!(profile_for("low-power", "low-power performance"), None);
}

#[test]
fn the_mode_is_read_from_the_kernels_file() {
    let tree = FakeLaptop::new("82rg");
    for (name, profile) in [
        ("low-power", Some("power-saver")),
        ("balanced", Some("balanced")),
        ("performance", Some("performance")),
        ("custom", None),
    ] {
        tree.put(paths::PLATFORM_PROFILE, &format!("{name}\n"));
        assert_eq!(expected(tree.sysfs()), profile, "{name}");
    }
    tree.remove(paths::PLATFORM_PROFILE);
    assert_eq!(expected(tree.sysfs()), None);
}

#[test]
fn extreme_is_never_asked_for() {
    let laptop = FakeLaptop::new("83ky-linux-6.17");
    laptop.put(paths::PLATFORM_PROFILE, "performance\n");
    assert!(laptop.sysfs().profiles().is_extreme("performance"));
    assert_eq!(expected(laptop.sysfs()), None);
    laptop.put(paths::PLATFORM_PROFILE, "low-power\n");
    assert_eq!(expected(laptop.sysfs()), Some("power-saver"));
}

/// power-profiles-daemon, as far as it is used.
struct FakeService {
    active: RefCell<String>,
    driver: (&'static str, &'static str),
    refuses: bool,
}

impl Service for FakeService {
    async fn profiles(&self) -> zbus::Result<Vec<HashMap<String, OwnedVariant>>> {
        let text = |s: &str| Variant::from(s).try_to_owned().unwrap();
        let entry = |name| {
            HashMap::from([
                ("Profile".to_owned(), text(name)),
                (self.driver.0.to_owned(), text(self.driver.1)),
            ])
        };
        Ok(["power-saver", "balanced", "performance"].map(entry).into())
    }

    async fn active(&self) -> zbus::Result<String> {
        Ok(self.active.borrow().clone())
    }

    async fn activate(&self, profile: &str) -> zbus::Result<()> {
        if self.refuses {
            return Err(zbus::Error::Failure("Not Authorized".into()));
        }
        *self.active.borrow_mut() = profile.to_owned();
        Ok(())
    }
}

/// Asks the fake service for `profile`; what came of it and the profile it has then.
fn asked(
    active: &str,
    driver: (&'static str, &'static str),
    refuses: bool,
    profile: &'static str,
) -> (anyhow::Result<Followed>, String) {
    let service = FakeService {
        active: RefCell::new(active.to_owned()),
        driver,
        refuses,
    };
    let result = zruntime::block_on(ask(&service, profile, async { true }));
    (result, service.active.into_inner())
}

const PLATFORM: (&str, &str) = ("PlatformDriver", "platform_profile");

#[test]
fn a_missed_change_is_made_up_for() {
    let (result, now) = asked("performance", PLATFORM, false, "power-saver");
    let from = "performance".to_owned();
    assert_eq!(result.unwrap(), Followed::Asked { from });
    assert_eq!(now, "power-saver");
    // The key of older versions.
    let old = ("Driver", "platform_profile");
    let (result, now) = asked("power-saver", old, false, "balanced");
    let from = "power-saver".to_owned();
    assert_eq!(result.unwrap(), Followed::Asked { from });
    assert_eq!(now, "balanced");
}

#[test]
fn nothing_is_asked_when_it_followed_or_is_not_about_the_platform_profile() {
    // It would refuse a change: none is tried.
    let (result, _) = asked("power-saver", PLATFORM, true, "power-saver");
    assert_eq!(result.unwrap(), Followed::Already);
    let tuned = ("Driver", "tuned");
    let (result, now) = asked("performance", tuned, true, "power-saver");
    assert_eq!(result.unwrap(), Followed::NotOurs);
    assert_eq!(now, "performance");
}

#[test]
fn a_mode_picked_during_the_look_is_not_undone() {
    let service = FakeService {
        active: RefCell::new("balanced".to_owned()),
        driver: PLATFORM,
        refuses: false,
    };
    let result = zruntime::block_on(ask(&service, "power-saver", async { false }));
    assert_eq!(result.unwrap(), Followed::Moved);
    assert_eq!(*service.active.borrow(), "balanced");
}

#[test]
fn a_refusal_is_an_error() {
    let (result, now) = asked("performance", PLATFORM, true, "power-saver");
    assert!(result.is_err());
    assert_eq!(now, "performance");
}
