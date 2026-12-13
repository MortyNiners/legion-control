//! The few calls to systemd's manager (org.freedesktop.systemd1): starting and stopping units of
//! this project, and what Hybrid-Auto's lock does about switcheroo-control and nvidia-powerd
//! ([`crate::gpu::auto`]). Unit names are constants; nothing a client sends reaches them.

use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context as _, bail};
use zbus::Connection;
use zbus::OwnedObjectPath;
use zruntime::SharedRuntime;

/// How long a start or stop may take: both units answer within moments or something is wrong.
const JOB_LIMIT: Duration = Duration::from_secs(10);
/// For a call that only asks or queues.
const CALL_LIMIT: Duration = Duration::from_secs(2);

/// One row of ListUnitsByNames: name, description, load, active and sub state, followed unit,
/// path, and the job's ID, type and path.
type UnitRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait Manager {
    /// Signals are sent only while someone subscribed.
    fn subscribe(&self) -> zbus::Result<()>;
    fn unsubscribe(&self) -> zbus::Result<()>;
    fn reset_failed_unit(&self, name: &str) -> zbus::Result<()>;
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    fn list_units_by_names(&self, names: &[&str]) -> zbus::Result<Vec<UnitRow>>;
    fn get_unit_file_state(&self, name: &str) -> zbus::Result<String>;
    #[zbus(signal)]
    fn job_removed(
        &self,
        id: u32,
        job: OwnedObjectPath,
        unit: String,
        result: String,
    ) -> zbus::Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Start,
    Stop,
}

impl Verb {
    async fn queue(self, manager: &ManagerProxy<'_>, unit: &str) -> zbus::Result<OwnedObjectPath> {
        match self {
            Self::Start => {
                // Asked for on purpose, so earlier failures do not count against this start.
                manager.reset_failed_unit(unit).await.ok();
                manager.start_unit(unit, "replace").await
            }
            Self::Stop => manager.stop_unit(unit, "replace").await,
        }
    }
}

/// Starts or stops `unit` and waits until it is done. A start skipped by the unit's own conditions
/// counts as done.
pub async fn finish(conn: &Connection, verb: Verb, unit: &'static str) -> anyhow::Result<()> {
    let runtime = SharedRuntime::current().context("no zruntime runtime on this thread")?;
    let manager = ManagerProxy::new(conn).await?;
    let job = async {
        // Listening before the job exists, or its end could be missed.
        let mut removed = manager.receive_job_removed().await?;
        manager.subscribe().await.ok();
        let job = verb.queue(&manager, unit).await?;
        loop {
            let next = std::future::poll_fn(|cx| {
                futures_core::Stream::poll_next(Pin::new(&mut removed), cx)
            });
            let Some(signal) = next.await else {
                bail!("the connection to systemd ended");
            };
            let args = signal.args()?;
            if *args.job() == job {
                match args.result().as_str() {
                    "done" => return Ok(()),
                    result => bail!("systemd reports \"{result}\""),
                }
            }
        }
    };
    let result = runtime
        .timeout(JOB_LIMIT, job)
        .await
        .unwrap_or_else(|_| bail!("no answer from systemd in time"));
    manager.unsubscribe().await.ok();
    result
}

/// What [`crate::gpu::auto`] needs to know and do about another package's unit, without waiting
/// for the result (replaced by a fake in the tests).
pub trait Units {
    async fn is_active(&self, unit: &str) -> anyhow::Result<bool>;
    /// Switched off or masked: not to be started on its own.
    async fn is_disabled(&self, unit: &str) -> anyhow::Result<bool>;
    async fn queue(&self, verb: Verb, unit: &str) -> anyhow::Result<()>;
}

impl Units for Connection {
    async fn is_active(&self, unit: &str) -> anyhow::Result<bool> {
        let runtime = SharedRuntime::current()?;
        let call = async {
            let manager = ManagerProxy::new(self).await?;
            manager.list_units_by_names(&[unit]).await
        };
        let rows = runtime.timeout(CALL_LIMIT, call).await??;
        Ok(rows.first().is_some_and(|row| row.3 == "active"))
    }

    async fn is_disabled(&self, unit: &str) -> anyhow::Result<bool> {
        let runtime = SharedRuntime::current()?;
        let call = async {
            let manager = ManagerProxy::new(self).await?;
            manager.get_unit_file_state(unit).await
        };
        let state = runtime.timeout(CALL_LIMIT, call).await??;
        Ok(matches!(
            state.as_str(),
            "disabled" | "masked" | "masked-runtime"
        ))
    }

    async fn queue(&self, verb: Verb, unit: &str) -> anyhow::Result<()> {
        let runtime = SharedRuntime::current()?;
        let call = async {
            let manager = ManagerProxy::new(self).await?;
            verb.queue(&manager, unit).await
        };
        runtime.timeout(CALL_LIMIT, call).await??;
        Ok(())
    }
}

#[cfg(test)]
pub mod testing {
    use std::cell::{Cell, RefCell};

    use super::{Units, Verb};

    /// One unit that starts and stops as asked.
    #[derive(Debug)]
    pub struct FakeUnit {
        name: &'static str,
        pub active: Cell<bool>,
        pub disabled: Cell<bool>,
        /// systemd does not answer.
        pub broken: Cell<bool>,
        calls: RefCell<Vec<Verb>>,
    }

    impl FakeUnit {
        pub fn new(name: &'static str) -> Self {
            Self {
                name,
                active: Cell::new(false),
                disabled: Cell::new(false),
                broken: Cell::new(false),
                calls: RefCell::default(),
            }
        }

        /// What was asked for since the last call.
        pub fn calls(&self) -> Vec<Verb> {
            self.calls.take()
        }

        fn answer(&self, unit: &str) -> anyhow::Result<()> {
            assert_eq!(unit, self.name);
            anyhow::ensure!(!self.broken.get(), "no systemd");
            Ok(())
        }
    }

    impl Units for FakeUnit {
        async fn is_active(&self, unit: &str) -> anyhow::Result<bool> {
            self.answer(unit)?;
            Ok(self.active.get())
        }

        async fn is_disabled(&self, unit: &str) -> anyhow::Result<bool> {
            self.answer(unit)?;
            Ok(self.disabled.get())
        }

        async fn queue(&self, verb: Verb, unit: &str) -> anyhow::Result<()> {
            self.answer(unit)?;
            self.active.set(verb == Verb::Start);
            self.calls.borrow_mut().push(verb);
            Ok(())
        }
    }
}
