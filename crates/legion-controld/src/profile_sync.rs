//! Keeps the desktop's power profile (GNOME's power mode) with the thermal mode.
//!
//! power-profiles-daemon does that itself: it watches the kernel's `platform_profile` and, when the
//! mode changes, takes the profile of that mode, which also sets the processor's energy
//! preference. But it can miss a change. It watches the file's folder, and the kernel tells such a
//! watch about a changed sysfs file only while that file is still in its inode cache
//! (`kernfs_notify_workfn` looks it up with `ilookup`). When memory gets short the file is dropped
//! from there, and the next change goes unheard: Quiet on battery, with the processor still set for
//! performance.
//!
//! So a while after each change of the thermal mode ([`SETTLE`]) the service looks once whether the
//! profile followed, and asks for it over D-Bus if it did not. It asks only for a profile that
//! power-profiles-daemon turns into the very mode the firmware is in, and reads that mode once more
//! right before it asks: a choice made meanwhile in GNOME or with Fn+Q is not to be undone. Custom,
//! Extreme and the names it does not write have no such profile and are left alone. So is Balanced
//! where its Power Saver writes the same name, and a service that does not use the platform profile
//! (TuneD's stand-in). Like a choice in the desktop's menu, the request ends the hold of a program
//! that had asked for another profile.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context as _;
use legion_control_core::paths;
use legion_control_core::profiles::PERFORMANCE;
use legion_control_core::read::{Sysfs, read_trimmed};
use zbus::fdo::DBusProxy;
use zbus::proxy::CacheProperties;
use zbus::{Connection, OwnedVariant, Proxy};
use zruntime::SharedRuntime;

/// How long the mode must have stayed before the profile is looked at. power-profiles-daemon
/// follows 2 s after a change (the file monitor of GLib waits that long for more of them), and its
/// own write to the firmware can take another second.
pub const SETTLE: Duration = Duration::from_secs(5);

/// How long after a look that failed the second and last one is made.
pub const RETRY: Duration = Duration::from_secs(30);

/// For all the calls of one look together. Setting a profile writes to the firmware.
/// The hardware lock is held meanwhile, and logind waits just 5 s by default for the read before a
/// sleep that needs the lock too.
const CALL_LIMIT: Duration = Duration::from_secs(4);

/// The bus name (also the interface) and the path: since version 0.20, and before.
const SERVICES: [(&str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
    ),
    ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
];

const PLATFORM_DRIVER: &str = "platform_profile";

/// What a look did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Followed {
    /// No such service runs, or it does not use the platform profile.
    NotOurs,
    /// The profile had followed.
    Already,
    /// The mode changed during the look; that change gets a look of its own.
    Moved,
    /// It had not: it was `from`, and was asked to change.
    Asked { from: String },
}

/// The profile that belongs to the mode the firmware is in, if there is one: one firmware call.
pub fn expected(sysfs: &Sysfs) -> Option<&'static str> {
    // Only the LenovoLegionLinux module would answer: its handler is not asked for the mode.
    if sysfs.lll_mode_refusal().is_some() {
        return None;
    }
    let choices = read_trimmed(&sysfs.path(paths::PLATFORM_PROFILE_CHOICES))?;
    let name = read_trimmed(&sysfs.platform_profile_path())?;
    // On Linux 6.17 and 6.18 `performance` is Extreme, which this app never asks for.
    if sysfs.profiles().is_extreme(&name) {
        return None;
    }
    profile_for(&name, &choices)
}

/// The profile for which power-profiles-daemon writes `name` where the kernel offers `choices`.
fn profile_for(name: &str, choices: &str) -> Option<&'static str> {
    let offers = |choice: &str| choices.split_whitespace().any(|c| c == choice);
    // Without these two it does not use the platform profile at all.
    if !offers("balanced") || !offers(PERFORMANCE) {
        return None;
    }
    match name {
        "low-power" => Some("power-saver"),
        // It prefers `low-power`, so where both are offered it would change the name.
        "quiet" if !offers("low-power") => Some("power-saver"),
        // Without a name for its Power Saver it writes this one for that too: maybe the user's.
        "balanced" if offers("low-power") || offers("quiet") => Some("balanced"),
        PERFORMANCE => Some("performance"),
        _ => None,
    }
}

/// Looks at the running service and asks it for `profile` if it has another one and `still` says
/// that the firmware is in the mode of `profile` even then (awaited only in that case).
pub async fn follow(
    conn: &Connection,
    profile: &'static str,
    still: impl Future<Output = bool> + Send,
) -> anyhow::Result<Followed> {
    let runtime = SharedRuntime::current().context("no zruntime runtime on this thread")?;
    let look = async {
        match running(conn).await? {
            Some(service) => ask(&service, profile, still).await,
            None => Ok(Followed::NotOurs),
        }
    };
    runtime
        .timeout(CALL_LIMIT, look)
        .await
        .context("no answer in time")?
}

/// The service under the name it has now. Addressed by its connection, so that no call starts it.
async fn running(conn: &Connection) -> zbus::Result<Option<Proxy<'static>>> {
    let bus = DBusProxy::new(conn).await?;
    for (name, path) in SERVICES {
        if !bus.name_has_owner(name.try_into()?).await? {
            continue;
        }
        let owner = bus.get_name_owner(name.try_into()?).await?;
        let service = zbus::proxy::Builder::new(conn)
            .destination(owner)
            .path(path)
            .interface(name)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        return Ok(Some(service));
    }
    Ok(None)
}

/// The part of the service that is used (replaced by a fake in the tests).
trait Service {
    async fn profiles(&self) -> zbus::Result<Vec<HashMap<String, OwnedVariant>>>;
    async fn active(&self) -> zbus::Result<String>;
    async fn activate(&self, profile: &str) -> zbus::Result<()>;
}

impl Service for Proxy<'_> {
    async fn profiles(&self) -> zbus::Result<Vec<HashMap<String, OwnedVariant>>> {
        self.get_property("Profiles").await
    }

    async fn active(&self) -> zbus::Result<String> {
        self.get_property("ActiveProfile").await
    }

    async fn activate(&self, profile: &str) -> zbus::Result<()> {
        Ok(self.set_property("ActiveProfile", profile).await?)
    }
}

async fn ask(
    service: &impl Service,
    profile: &'static str,
    still: impl Future<Output = bool> + Send,
) -> anyhow::Result<Followed> {
    let profiles = service.profiles().await?;
    if !profiles.iter().any(|entry| makes(entry, profile)) {
        return Ok(Followed::NotOurs);
    }
    let from = service.active().await?;
    if from == profile {
        return Ok(Followed::Already);
    }
    // The service answers only after a change it was in the middle of.
    if !still.await {
        return Ok(Followed::Moved);
    }
    service.activate(profile).await?;
    Ok(Followed::Asked { from })
}

/// `entry` is `profile`, made of the platform profile. `PlatformDriver` is the driver's key, and
/// `Driver` in versions that had one driver per profile.
fn makes(entry: &HashMap<String, OwnedVariant>, profile: &str) -> bool {
    let text = |key: &str| entry.get(key).and_then(|v| <&str>::try_from(v).ok());
    text("Profile") == Some(profile)
        && ["PlatformDriver", "Driver"]
            .iter()
            .any(|key| text(key) == Some(PLATFORM_DRIVER))
}

#[cfg(test)]
mod tests;
