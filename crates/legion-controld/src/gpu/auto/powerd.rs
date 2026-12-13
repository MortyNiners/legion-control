//! nvidia-powerd (NVIDIA's Dynamic Boost) and the lock.
//!
//! It starts before the desktop, has the GPU open and so keeps it. But when it ends while the GPU
//! is locked, its new process is refused, and systemd takes that for a clean exit or gives up after
//! a few starts: the GPU would run without Dynamic Boost until the next boot, also plugged in. So a
//! marker in the runtime directory notes that it ran when the lock engaged, and it is started again
//! after the lock if it no longer does. Like the one of [`super::switcheroo`], the marker also
//! works after a crash, through the unit's `ExecStopPost=`. The lock does not depend on any of this.

use std::fs;
use std::path::Path;

use tracing::{debug, info};

use crate::systemd::{Units, Verb};

const UNIT: &str = "nvidia-powerd.service";
/// In the runtime directory of the lock service.
pub const MARKER: &str = "/run/legion-control-gpu-auto/powerd-was-active";

#[derive(Debug, Default)]
pub struct Powerd {
    /// Looked at under this lock already: only what ran when it engaged counts.
    noted: bool,
}

impl Powerd {
    /// Called on every look: asks systemd once when the lock has engaged, and once or twice after
    /// it.
    pub async fn follow(&mut self, units: &impl Units, marker: &Path, locked: bool) {
        let result = if !locked {
            self.noted = false;
            resume(units, marker).await
        } else if self.noted {
            Ok(())
        } else {
            let noted = note(units, marker).await;
            self.noted = noted.is_ok();
            noted
        };
        if let Err(err) = result {
            debug!("cannot look after {UNIT}: {err:#}");
        }
    }
}

async fn note(units: &impl Units, marker: &Path) -> anyhow::Result<()> {
    if units.is_active(UNIT).await? {
        fs::write(marker, "")?;
    }
    Ok(())
}

/// Starts it again if it ran when the lock engaged and does not any more, unless it was switched
/// off in the meantime.
pub async fn resume(units: &impl Units, marker: &Path) -> anyhow::Result<()> {
    if !marker.exists() {
        return Ok(());
    }
    if !units.is_active(UNIT).await? && !units.is_disabled(UNIT).await? {
        units.queue(Verb::Start, UNIT).await?;
        info!("{UNIT} ended while the NVIDIA GPU was locked; started again");
    }
    fs::remove_file(marker)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::systemd::testing::FakeUnit;

    #[test]
    fn powerd_is_started_again_only_if_it_ended_under_the_lock() {
        let dir = tempfile::TempDir::new().unwrap();
        let marker = dir.path().join("active");
        let unit = FakeUnit::new(UNIT);
        let mut powerd = Powerd::default();
        let mut follow = |locked| zruntime::block_on(powerd.follow(&unit, &marker, locked));

        // It runs on through a lock: nothing to do.
        unit.active.set(true);
        follow(false);
        follow(true);
        assert!(marker.exists());
        follow(true);
        follow(false);
        assert!(!marker.exists());
        assert!(unit.calls().is_empty());

        // It ended: started once, after the lock and not under it.
        follow(true);
        unit.active.set(false);
        follow(true);
        assert!(unit.calls().is_empty());
        follow(false);
        follow(false);
        assert_eq!(unit.calls(), [Verb::Start]);
        assert!(!marker.exists());

        // It did not run when the lock engaged: never started, whatever it did since.
        unit.active.set(false);
        follow(true);
        unit.active.set(true);
        follow(true);
        unit.active.set(false);
        follow(false);
        assert!(unit.calls().is_empty() && !marker.exists());

        // Switched off by the user meanwhile.
        unit.active.set(true);
        follow(true);
        unit.active.set(false);
        unit.disabled.set(true);
        follow(false);
        assert!(unit.calls().is_empty() && !marker.exists());
        unit.disabled.set(false);

        // systemd does not answer: asked again at the next look.
        unit.active.set(true);
        unit.broken.set(true);
        follow(true);
        assert!(!marker.exists());
        unit.broken.set(false);
        follow(true);
        assert!(marker.exists());
        unit.active.set(false);
        unit.broken.set(true);
        follow(false);
        assert!(marker.exists() && unit.calls().is_empty());
        // The service was killed: the marker tells the clean-up.
        unit.broken.set(false);
        zruntime::block_on(resume(&unit, &marker)).unwrap();
        assert_eq!(unit.calls(), [Verb::Start]);
        assert!(!marker.exists());
    }
}
