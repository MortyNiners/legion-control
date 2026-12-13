//! switcheroo-control and the lock.
//!
//! GNOME starts an app that asks for the discrete GPU with variables from switcheroo-control that
//! allow NVIDIA's driver only, so the app would fail while the GPU is locked. Without that service
//! on the bus GNOME starts it normally, on the integrated GPU. So the service is stopped while the
//! lock is engaged and started again afterwards, but only if it was this service that stopped it:
//! a marker in the runtime directory says so, and the unit's `ExecStopPost=` acts on it after a
//! crash too (systemd removes the directory afterwards). The lock does not depend on any of this.

use std::fs;
use std::path::Path;

use tracing::{debug, info};

use crate::systemd::{Units, Verb};

const UNIT: &str = "switcheroo-control.service";
/// In the runtime directory of the lock service.
pub const MARKER: &str = "/run/legion-control-gpu-auto/switcheroo-paused";

/// Brings switcheroo-control in line with the lock. Called on every look: it costs nothing while
/// unlocked, and one question to systemd while locked.
pub async fn follow(units: &impl Units, marker: &Path, locked: bool) {
    let result = if locked {
        pause(units, marker).await
    } else {
        resume(units, marker).await
    };
    if let Err(err) = result {
        // Only apps started for the discrete GPU notice.
        debug!("cannot pause or resume {UNIT}: {err:#}");
    }
}

async fn pause(units: &impl Units, marker: &Path) -> anyhow::Result<()> {
    if !units.is_active(UNIT).await? {
        return Ok(());
    }
    // Before the stop: a crash in between must not leave it stopped.
    fs::write(marker, "")?;
    units.queue(Verb::Stop, UNIT).await?;
    info!("{UNIT} paused while the NVIDIA GPU is locked");
    Ok(())
}

/// Starts the service again if this one stopped it.
pub async fn resume(units: &impl Units, marker: &Path) -> anyhow::Result<()> {
    if !marker.exists() {
        return Ok(());
    }
    units.queue(Verb::Start, UNIT).await?;
    fs::remove_file(marker)?;
    info!("{UNIT} started again");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::systemd::testing::FakeUnit;

    #[test]
    fn switcheroo_is_paused_only_while_locked_and_only_by_us() {
        let dir = tempfile::TempDir::new().unwrap();
        let marker = dir.path().join("paused");
        let units = FakeUnit::new(UNIT);
        let follow = |locked| zruntime::block_on(follow(&units, &marker, locked));
        let calls = || units.calls();

        // Running: stopped once for a lock, started once after it.
        units.active.set(true);
        follow(false);
        assert!(calls().is_empty());
        follow(true);
        follow(true);
        assert_eq!(calls(), [Verb::Stop]);
        assert!(marker.exists());
        follow(false);
        follow(false);
        assert_eq!(calls(), [Verb::Start]);
        assert!(!marker.exists());

        // Not running (disabled, not installed): never started.
        units.active.set(false);
        follow(true);
        follow(false);
        assert!(calls().is_empty());

        // The service was killed while locked: the marker tells the clean-up.
        units.active.set(true);
        follow(true);
        assert_eq!(calls(), [Verb::Stop]);
        // systemd does not answer: the marker stays for the next try.
        units.broken.set(true);
        follow(false);
        assert!(marker.exists() && calls().is_empty());
        units.broken.set(false);
        zruntime::block_on(resume(&units, &marker)).unwrap();
        assert_eq!(calls(), [Verb::Start]);
        assert!(!marker.exists());
    }
}
