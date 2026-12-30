//! legion-controld: the privileged D-Bus service of Legion Control.
//!
//! Serves `io.github.legioncontrol.Daemon1` (see `legion_control_core::dbus`) as
//! `io.github.legioncontrol.Daemon` on the system bus. It is the only component that writes, and
//! it writes only the allowlist in [`setter::Target`], after polkit authorization and validation.
//!
//! The same binary is the GPU start-up helper (`--gpu-boot`, [`gpu::boot`]), a short synchronous
//! run early in every boot that starts no runtime and no bus connection, and the lock service of
//! Hybrid-Auto (`--gpu-auto`, [`gpu::auto`]), which runs in its own unit and serves no bus name.
//!
//! Runtime: zbus 6 runs its connections on zruntime by default, so the daemon uses zruntime as
//! well (block_on, timers, its blocking pool, an async mutex) and pulls in no other executor.
//! Tokio would require zbus's `tokio` feature, and Cargo unifies features across the workspace,
//! which would also switch the GUI's zbus (driven from the GLib main loop) to Tokio. async-io is
//! not in the dependency tree at all. The daemon is tiny and I/O bound: one thread runs the
//! connection and the poll loop, and every sysfs access goes to the blocking pool because
//! firmware-backed attributes can block for over a second.

mod charging;
mod cpu_power;
mod firmware;
mod firmware_test;
mod gpu;
mod hooks;
mod monitor;
mod polkit;
mod power_modes;
mod profile_sync;
mod service;
mod setter;
mod store;
mod systemd;

use std::convert::Infallible;
use std::ffi::OsString;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::process::ExitCode;
use std::sync::Arc;
use std::task::Poll;

use anyhow::{Context as _, bail};
use legion_control_core::read::{self, SYSFS_ROOT_ENV, Sysfs};
use legion_control_core::{Capabilities, ids};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zbus::Connection;
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::object_server::SignalEmitter;
use zruntime::signal::{Signal, Signals};
use zruntime::{Shared, SharedRuntime};

use crate::charging::Charging;
use crate::cpu_power::CpuPower;
use crate::firmware::Firmware;
use crate::gpu::Gpu;
use crate::hooks::Cause;
use crate::polkit::Polkit;
use crate::power_modes::PowerModes;
use crate::service::{Authorization, Ctx, Daemon};
use crate::setter::Hw;
use crate::store::Store;

const USAGE: &str = "\
Usage: legion-controld [--session-bus | --gpu-boot | --gpu-auto | --gpu-auto-stopped]

Privileged service of Legion Control (unofficial, not affiliated with Lenovo).

Options:
  --session-bus   Development mode: serve on the session bus and SKIP polkit authorization.
                  Combine with LEGION_CONTROL_SYSFS_ROOT=<dir> to read and write a fake tree.
                  Refused when run as root.
  --gpu-boot      Run the GPU start-up helper once and exit (legion-control-gpu-boot.service,
                  before udev): block the NVIDIA driver for this boot if iGPU only was chosen
                  and the hardware checks pass. Always the live system; needs root.
  --gpu-auto      Run the lock service of Hybrid-Auto (legion-control-gpu-auto.service): on
                  battery no new program can open the NVIDIA GPU. The lock ends with the
                  process. Always the live system; needs root.
  --gpu-auto-stopped
                  Clean up after that service (its ExecStopPost=); needs root.
  -h, --help      Show this help.
  -V, --version   Show the version.

Environment:
  LEGION_CONTROL_SYSFS_ROOT   With --session-bus only: root that /sys paths are resolved
                              against (default /). Ignored on the system bus.
  LEGION_CONTROL_BOOT_ID      This boot's ID; the unit sets it (%b), since it hides
                              /proc/sys/kernel/random/boot_id. A fake tree has its own file.
  LEGION_CONTROL_STATE_DIR    With --session-bus only: where settings are stored (default
                              $XDG_STATE_HOME/legion-controld-dev). The system service uses
                              /var/lib/legion-controld and /run/legion-controld.
  RUST_LOG                    Log filter (default info).
";

struct Options {
    session_bus: bool,
}

enum Command {
    Run(Options),
    /// A part of its own, without the daemon.
    GpuHelper(GpuHelper),
    Exit(ExitCode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GpuHelper {
    /// The GPU start-up helper ([`gpu::boot::run_gate`]).
    Boot,
    /// The lock service of Hybrid-Auto ([`gpu::auto::run`]).
    Auto,
    /// Its clean-up ([`gpu::auto::run_stopped`]).
    AutoStopped,
}

impl GpuHelper {
    fn from_arg(arg: &str) -> Option<Self> {
        match arg {
            "--gpu-boot" => Some(Self::Boot),
            "--gpu-auto" => Some(Self::Auto),
            "--gpu-auto-stopped" => Some(Self::AutoStopped),
            _ => None,
        }
    }
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Command {
    let args: Vec<String> = args.into_iter().collect();
    if let Some(helper) = args.iter().find_map(|arg| GpuHelper::from_arg(arg)) {
        if args.len() == 1 {
            return Command::GpuHelper(helper);
        }
        eprint!("legion-controld: a --gpu-... argument stands alone\n\n{USAGE}");
        return Command::Exit(ExitCode::from(2));
    }
    let mut options = Options { session_bus: false };
    for arg in args {
        match arg.as_str() {
            "--session-bus" => options.session_bus = true,
            "-h" | "--help" => {
                print!("{USAGE}");
                return Command::Exit(ExitCode::SUCCESS);
            }
            "-V" | "--version" => {
                println!("legion-controld {}", env!("CARGO_PKG_VERSION"));
                return Command::Exit(ExitCode::SUCCESS);
            }
            other => {
                eprint!("legion-controld: unknown argument {other:?}\n\n{USAGE}");
                return Command::Exit(ExitCode::from(2));
            }
        }
    }
    Command::Run(options)
}

fn main() -> ExitCode {
    let options = match parse_args(std::env::args().skip(1)) {
        Command::Run(options) => options,
        Command::GpuHelper(helper) => {
            init_logging();
            return match helper {
                // Synchronous, before any runtime or bus connection: it runs before udev.
                GpuHelper::Boot => gpu::boot::run_gate(),
                GpuHelper::Auto => gpu::auto::run(),
                GpuHelper::AutoStopped => gpu::auto::run_stopped(),
            };
        }
        Command::Exit(code) => return code,
    };
    init_logging();
    match zruntime::block_on(run(options)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err:#}");
            ExitCode::FAILURE
        }
    }
}

fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    // Under systemd, journald timestamps every line itself.
    if std::env::var_os("JOURNAL_STREAM").is_some() {
        builder.without_time().with_ansi(false).init();
    } else {
        builder.init();
    }
}

/// Development mode never needs root, and root in it would let any process of the session make
/// root write files without authorization: on the live sysfs, or through links planted in a
/// fake tree. So it is refused for root whatever the sysfs root is.
fn check_privileges(options: &Options, is_root: bool) -> anyhow::Result<()> {
    if options.session_bus && is_root {
        bail!(
            "refusing --session-bus as root: development mode disables authorization, so any \
             process of the session could make root write files"
        );
    }
    Ok(())
}

/// The tree the daemon reads and writes. Only development mode honours [`SYSFS_ROOT_ENV`]
/// (`root_var` is its value); the real service always uses the live `/`.
fn sysfs_for(options: &Options, root_var: Option<OsString>) -> Sysfs {
    if options.session_bus {
        return Sysfs::from_root_var(root_var);
    }
    if root_var.is_some() {
        warn!("{SYSFS_ROOT_ENV} is ignored on the system bus");
    }
    Sysfs::default()
}

async fn run(options: Options) -> anyhow::Result<()> {
    check_privileges(&options, rustix::process::geteuid().is_root())?;
    let sysfs = sysfs_for(&options, std::env::var_os(SYSFS_ROOT_ENV));
    if !sysfs.is_live() {
        warn!(root = %sysfs.root().display(), "reading and writing a fake tree");
    }

    // The unit runs the daemon as PID 1 of its own PID namespace (PrivatePIDs=yes), where the
    // kernel ignores a SIGTERM that has no handler, so termination is handled explicitly.
    let runtime = SharedRuntime::current().context("no zruntime runtime on this thread")?;
    let mut signals = Signals::new(&runtime, [Signal::Terminate, Signal::Interrupt])
        .context("cannot handle termination signals")?;

    let (connection, auth) = if options.session_bus {
        warn!("development mode: serving on the SESSION bus with polkit authorization DISABLED");
        let connection = Connection::session()
            .await
            .context("cannot connect to the session bus")?;
        (connection, Authorization::Disabled)
    } else {
        let connection = Connection::system()
            .await
            .context("cannot connect to the system bus")?;
        let polkit = Polkit::new(&connection)
            .await
            .context("cannot reach polkit")?;
        (connection, Authorization::Polkit(polkit))
    };

    let firmware = Arc::new(Firmware::load(Store::state(options.session_bus)));
    let gpu = Arc::new(Gpu::load(
        &sysfs,
        Store::state(options.session_bus),
        Store::runtime(options.session_bus),
    ));
    let power_modes = Arc::new(PowerModes::load(Store::state(options.session_bus)));
    let boot = sysfs.boot_id();
    match &boot {
        Some(boot) => info!(boot, "boot ID"),
        None => warn!(
            "this boot's ID cannot be read: a charging mode changed while the laptop was off is \
             not set back"
        ),
    }
    let charging = Arc::new(Charging::load(Store::state(options.session_bus), boot));
    let cpu_power = {
        let sysfs = sysfs.clone();
        Arc::new(zruntime::unblock(move || CpuPower::find(&sysfs)).await)
    };
    let caps = {
        let (sysfs, firmware, gpu) = (sysfs.clone(), firmware.clone(), gpu.clone());
        let (power_modes, charging) = (power_modes.clone(), charging.clone());
        let cpu_power = cpu_power.clone();
        zruntime::unblock(move || {
            setter::start_capabilities(&sysfs, &firmware, &gpu, &power_modes, &charging, &cpu_power)
        })
        .await
    };
    log_capabilities(&sysfs, &caps);
    // A key lock never outlives a reboot or a restart of the service.
    {
        let (sysfs, caps) = (sysfs.clone(), caps.clone());
        zruntime::unblock(move || setter::unlock_key_locks(&sysfs, &caps)).await;
    }

    let emitter = SignalEmitter::new(&connection, ids::OBJECT_PATH)?;
    let hw = Hw {
        sysfs,
        caps: Arc::new(caps),
        firmware,
        gpu,
        power_modes,
        charging,
        cpu_power,
    };
    let ctx = Arc::new(Ctx::new(hw, auth, emitter).await);

    connection
        .object_server()
        .at(ids::OBJECT_PATH, Daemon::new(ctx.clone()))
        .await
        .context("cannot register the D-Bus object")?;
    // Claim the name last so clients never reach a half-initialised service. No queueing, and
    // no replacement by another process.
    let reply = connection
        .request_name_with_flags(ids::BUS_NAME, RequestNameFlags::DO_NOT_QUEUE)
        .await
        .with_context(|| format!("cannot own {}", ids::BUS_NAME))?;
    if !matches!(
        reply,
        RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner
    ) {
        bail!("{} is already owned by another process", ids::BUS_NAME);
    }
    info!(
        name = ids::BUS_NAME,
        bus = if options.session_bus {
            "session"
        } else {
            "system"
        },
        "ready"
    );

    // The feature modules see the start-up state once (re-apply what is still selected, set the
    // charging mode back after a change while the laptop was off).
    ctx.refresh(Cause::Start).await;

    let mut monitor = pin!(monitor::run(&connection, &ctx));
    let signal = until_signal(monitor.as_mut(), &mut signals).await?;
    info!(?signal, "stopping");
    // Let a write in progress finish all its steps, and keep new ones out until the exit. The
    // charging mode is read once more: the one this boot ends with.
    let _hardware = beside(monitor.as_mut(), ctx.stop()).await;
    Ok(())
}

/// Runs `work`, which only ends by failing, until a termination signal arrives.
async fn until_signal(
    work: impl Future<Output = anyhow::Result<Infallible>>,
    signals: &mut Signals<Shared>,
) -> anyhow::Result<Signal> {
    let mut work = pin!(work);
    let mut signal = pin!(signals.recv());
    poll_fn(|cx| {
        if let Poll::Ready(result) = work.as_mut().poll(cx) {
            return Poll::Ready(Err(match result {
                Err(err) => err,
                Ok(never) => match never {},
            }));
        }
        signal
            .as_mut()
            .poll(cx)
            .map(|received| received.context("cannot receive signals"))
    })
    .await
}

/// Runs `work` to its end while `background` goes on: what the monitor is doing holds the hardware lock
/// that the stop waits for.
async fn beside<T>(background: Pin<&mut impl Future>, work: impl Future<Output = T>) -> T {
    let mut background = Some(background);
    let mut work = pin!(work);
    poll_fn(|cx| {
        let done = work.as_mut().poll(cx);
        if done.is_pending()
            && let Some(future) = &mut background
            && future.as_mut().poll(cx).is_ready()
        {
            background = None;
        }
        done
    })
    .await
}

/// What the capabilities came from: the tested configurations
/// (`legion_control_core::support`). An untested model gets the mainline drivers' functions only.
fn log_capabilities(sysfs: &Sysfs, caps: &Capabilities) {
    let support = sysfs.support();
    let machine_type = sysfs.machine_type();
    let machine_type = machine_type.as_deref().unwrap_or("unknown");
    match support.module {
        true => info!(
            machine_type,
            status = ?support.status,
            custom = support.custom,
            gpu = ?support.gpu_control,
            tested_bios = ?support.tested_bios,
            "tested machine type"
        ),
        false if support.mainline_tested() => info!(
            machine_type,
            status = ?support.status,
            firmware_fans = support.firmware_fans(),
            gpu = ?support.gpu_control,
            custom = support.mainline_custom_limits().is_some(),
            custom_refused = ?support.custom_mode_refusal().map(|r| r.code),
            "machine type tested by its owner with the standard Linux drivers"
        ),
        false => warn!(
            machine_type,
            status = ?support.status,
            "untested model; only the standard Linux drivers are used"
        ),
    }
    let lll = support.lll();
    if support.conflicting_module() {
        warn!(
            "the LenovoLegionLinux kernel module is bound to this laptop: Custom mode and the fan \
             curve stay off, and on a tested machine type the GPU modes too"
        );
    } else if lll.idle() {
        info!(
            "the LenovoLegionLinux kernel module is loaded but bound to nothing: it changes nothing"
        );
    }
    if let Some(refusal) = read::lll_thermal_refusal(&lll, &sysfs.profiles()) {
        warn!("{}: no thermal mode is offered", refusal.reason);
    }
    if let Some(load) = caps.lll_instance.filter(|_| caps.lll_sensors) {
        info!(
            "the app may read the sensors of the LenovoLegionLinux module (read only), of this \
             load of it alone (inode {load} of /sys/module/legion_laptop)"
        );
    }
    info!(
        model = %caps.model,
        bios = %caps.bios_version,
        thermal_modes = ?caps.thermal_modes,
        battery_modes = ?caps.battery_modes,
        fn_lock = caps.fn_lock,
        usb_charging = caps.usb_charging,
        keyboard_backlight_max = ?caps.keyboard_backlight_max,
        fan_sensors = caps.fan_sensors,
        win_key_lock = caps.win_key_lock,
        touchpad_lock = caps.touchpad_lock,
        panel_overdrive = caps.panel_overdrive,
        fan_full_speed = caps.fan_full_speed,
        fan_curve = caps.fan_curve.is_some(),
        custom_limits = caps.custom_limits.len(),
        gpu_modes = ?caps.gpu_modes,
        gpu_auto_lock = caps.gpu_auto_lock,
        gpu_overclock = caps.gpu_overclock.is_some(),
        power_source_modes = caps.power_source_modes,
        battery_mode_restore = caps.battery_mode_restore,
        cpu_power = caps.cpu_power,
        "capabilities"
    );
    for missing in &caps.unavailable {
        info!(feature = ?missing.feature, value = ?missing.value, code = %missing.code, "unavailable: {}", missing.reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn argument_parsing() {
        assert!(matches!(
            parse_args(args(&[])),
            Command::Run(Options { session_bus: false })
        ));
        assert!(matches!(
            parse_args(args(&["--session-bus"])),
            Command::Run(Options { session_bus: true })
        ));
        assert!(matches!(parse_args(args(&["--bogus"])), Command::Exit(_)));
        for (arg, helper) in [
            ("--gpu-boot", GpuHelper::Boot),
            ("--gpu-auto", GpuHelper::Auto),
            ("--gpu-auto-stopped", GpuHelper::AutoStopped),
        ] {
            assert!(matches!(parse_args(args(&[arg])), Command::GpuHelper(h) if h == helper));
            for other in ["--session-bus", "--gpu-boot", "--bogus"] {
                for both in [[arg, other], [other, arg]] {
                    assert!(matches!(parse_args(args(&both)), Command::Exit(_)));
                }
            }
        }
    }

    /// A look of the monitor that has begun is finished before the service stops, and none follows.
    #[test]
    fn the_monitor_goes_on_until_the_stop_is_done() {
        use std::cell::Cell;
        use std::time::Duration;
        use zruntime::lock::Mutex;
        zruntime::block_on(async {
            let runtime = SharedRuntime::current().unwrap();
            let (hardware, looks) = (Mutex::new(()), Cell::new(0));
            let mut monitor = pin!(async {
                loop {
                    let hardware = hardware.lock().await;
                    let work = || std::thread::sleep(Duration::from_millis(50));
                    zruntime::unblock(work).await;
                    looks.set(looks.get() + 1);
                    drop(hardware);
                    runtime.sleep(Duration::from_millis(5)).await;
                }
            });
            let begun = poll_fn(|cx| Poll::Ready(monitor.as_mut().poll(cx).is_pending())).await;
            assert!(begun && looks.get() == 0);
            let stop = async {
                let _hardware = hardware.lock().await;
                zruntime::unblock(|| std::thread::sleep(Duration::from_millis(50))).await;
                looks.get()
            };
            assert_eq!(beside(monitor.as_mut(), stop).await, 1);
            // One that ended is not asked again.
            let mut ended = pin!(async {});
            let work = zruntime::unblock(|| std::thread::sleep(Duration::from_millis(20)));
            beside(ended.as_mut(), work).await;
        });
    }

    #[test]
    fn sysfs_root_is_honoured_only_in_development_mode() {
        let system = Options { session_bus: false };
        let dev = Options { session_bus: true };
        let fake = || Some(OsString::from("/tmp/fake-sysfs"));

        assert_eq!(sysfs_for(&system, fake()), Sysfs::default());
        assert_eq!(sysfs_for(&system, None), Sysfs::default());
        assert_eq!(sysfs_for(&dev, fake()), Sysfs::new("/tmp/fake-sysfs"));
        assert_eq!(sysfs_for(&dev, Some(OsString::new())), Sysfs::default());
        assert_eq!(sysfs_for(&dev, None), Sysfs::default());
    }

    #[test]
    fn development_mode_is_refused_for_root() {
        let system = Options { session_bus: false };
        let dev = Options { session_bus: true };
        assert!(check_privileges(&dev, true).is_err());
        assert!(check_privileges(&dev, false).is_ok());
        assert!(check_privileges(&system, true).is_ok());
    }
}
