//! The whole service but its event loop, over a fake laptop: discovery, filter (run by an
//! interpreter), holders, state machine and status together.

use legion_control_core::GpuAutoHolder;

use super::facts::testing::{AUDIO, GPU, HDMI, PANEL_DGPU, PANEL_IGPU, PORT, RESOURCE};
use super::lock::testing::{CARD, CARD_NODE, FakeKernel, LOGIND, SHELL, SOUND, World};
use super::*;

const NEW: u32 = 5000;

struct Laptop {
    world: World,
    supervisor: Supervisor<FakeKernel>,
    now: Duration,
    front: Front,
}

impl Laptop {
    /// Plugged in; the user logged in long ago.
    fn new() -> Self {
        let world = World::new();
        let supervisor = Supervisor::new(world.kernel.clone(), world.places());
        Self {
            world,
            supervisor,
            now: Duration::from_secs(1000),
            front: Front {
                session: Login::User {
                    uid: 1000,
                    since: Duration::from_secs(20),
                },
                logind: Some(LOGIND),
            },
        }
    }

    fn after(&mut self, seconds: u64) -> GpuAutoStatus {
        self.look(Duration::from_secs(seconds), false).0
    }

    /// `screens`: the kernel sent an event that may be about a screen.
    fn look(&mut self, time: Duration, screens: bool) -> (GpuAutoStatus, Duration) {
        self.now += time;
        let events = Events {
            resumed: false,
            screens,
        };
        let (status, tick) = self.supervisor.look(self.now, events, &self.front);
        assert!(tick <= Duration::from_secs(60));
        // What the status says is what the kernel does.
        let attached = self.world.kernel.attached();
        assert_eq!(attached, usize::from(status.state.is_locked()));
        (status, tick)
    }

    /// Unplugged, and looked at until the first verdict.
    fn unplugged(&mut self) -> GpuAutoStatus {
        self.world.tree.plug(false);
        for seconds in [0, 3, 10, 10] {
            self.after(seconds);
        }
        self.after(10)
    }

    fn awake(&self, ms: u64) {
        let tree = &self.world.tree;
        tree.put(&format!("{GPU}/power/runtime_status"), "active");
        tree.put(&format!("{GPU}/power_state"), "D0");
        tree.put(&format!("{PORT}/power_state"), "D0");
        tree.put(&format!("{PORT}/{RESOURCE}"), "1");
        tree.put(&format!("{GPU}/power/runtime_active_time"), &ms.to_string());
    }
}

#[test]
fn pulling_and_plugging_the_cable() {
    let mut l = Laptop::new();
    let status = l.after(0);
    assert_eq!(
        (status.state, status.reason),
        (GpuAutoState::PluggedIn, None)
    );
    assert!(status.holders.is_empty());
    assert!(l.world.kernel.lets(NEW, CARD));

    l.world.tree.plug(false);
    assert_eq!(l.after(0).state, GpuAutoState::Waiting);
    assert!(l.world.kernel.lets(NEW, CARD));
    let status = l.after(3);
    assert_eq!(status.state, GpuAutoState::Settling);
    assert!(!l.world.kernel.lets(NEW, CARD));
    assert!(l.world.kernel.lets(SHELL, CARD) && l.world.kernel.lets(LOGIND, CARD));
    let status = l.after(30);
    assert_eq!((status.state, status.reason), (GpuAutoState::Asleep, None));
    assert_eq!(status.holders.len(), 1);

    // Back in: unlocked by the same look, whatever else is going on.
    l.world.tree.plug(true);
    l.front = Front::default();
    assert_eq!(l.after(0).state, GpuAutoState::PluggedIn);
    assert!(l.world.kernel.lets(NEW, CARD));
}

#[test]
fn an_unknown_power_source_never_locks_and_releases_a_lock() {
    let mut l = Laptop::new();
    let online = "/sys/class/power_supply/ADP0/online";
    l.world.tree.put(online, "garbage");
    for _ in 0..10 {
        assert_eq!(l.after(60).state, GpuAutoState::PluggedIn);
    }
    assert_eq!(l.world.kernel.log(), "", "no filter was ever attached");
    assert_eq!(l.unplugged().state, GpuAutoState::Asleep);
    l.world.tree.remove(online);
    assert_eq!(l.after(1).state, GpuAutoState::PluggedIn);
    assert!(l.world.kernel.lets(NEW, CARD));
}

#[test]
fn a_program_that_runs_on_goes_on_and_is_named() {
    let mut l = Laptop::new();
    l.world.proc.process(42, "blender", 1000, &[CARD_NODE]);
    std::fs::write(
        l.world.proc.0.join("42/maps"),
        "7f00-7f01 rw-s 00000000 00:06 901 /dev/nvidia0\n",
    )
    .unwrap();
    l.awake(50_000);
    l.world.tree.plug(false);
    l.after(0);
    l.after(3);
    for step in 1..=3 {
        l.awake(50_000 + step * 10_000);
        l.after(10);
    }
    let status = l.after(0);
    assert_eq!((status.state, status.reason), (GpuAutoState::InUse, None));
    assert_eq!(status.awake_ms, 30_000);
    assert_eq!(
        status.holders[0],
        GpuAutoHolder {
            pid: 42,
            name: "blender".into(),
            desktop: false
        }
    );
    assert!(l.world.kernel.lets(42, CARD), "not cut off");

    // Closed: nobody is left to blame while it is still awake, then it sleeps.
    l.world.proc.process(SHELL, "Xwayland", 1000, &[CARD_NODE]);
    l.world.proc.exits(42);
    l.awake(95_000);
    let status = l.after(15);
    assert_eq!(
        (status.state, status.reason),
        (GpuAutoState::InUse, Some(GpuAutoReason::Unknown))
    );
    assert!(status.holders.iter().all(|holder| holder.desktop));
    assert!(!l.world.kernel.lets(42, CARD), "its place is gone");
}

#[test]
fn what_keeps_the_gpu_awake_is_said() {
    let mut l = Laptop::new();
    l.awake(0);
    l.world.tree.plug(false);
    l.after(0);
    l.after(3);
    l.awake(30_000);
    let status = l.after(30);
    assert_eq!((status.state, status.reason), (GpuAutoState::InUse, None));
    let control = format!("{AUDIO}/power/control");
    l.world.tree.put(&control, "on");
    l.awake(45_000);
    assert_eq!(l.after(15).reason, Some(GpuAutoReason::SleepDisabled));
    // An external screen works on battery: the compositor keeps the GPU. It explains the most.
    l.world.tree.connect(HDMI, true);
    l.awake(60_000);
    let status = l.after(15);
    assert_eq!(
        (status.state, status.reason),
        (GpuAutoState::InUse, Some(GpuAutoReason::ExternalScreen))
    );
    assert!(
        !l.world.kernel.lets(NEW, CARD),
        "new programs are still refused"
    );
}

#[test]
fn a_screen_connected_while_locked_is_seen_and_heard_soon() {
    let mut l = Laptop::new();
    assert_eq!(l.unplugged().state, GpuAutoState::Asleep);
    let idle = l.look(Duration::ZERO, false).1;
    // The event comes first; the kernel knows the screen once the compositor has asked.
    let (_, mut tick) = l.look(Duration::from_secs(20), true);
    assert_eq!(tick, SCREEN_TICK);
    assert!(!l.world.kernel.lets(NEW, SOUND));
    l.world.tree.connect(HDMI, true);
    l.look(tick, false);
    assert!(l.world.kernel.lets(NEW, SOUND), "its sound");
    assert!(!l.world.kernel.lets(NEW, CARD), "and nothing else");
    let start = l.now;
    while tick == SCREEN_TICK {
        tick = l.look(tick, false).1;
    }
    assert_eq!(tick, idle, "only for a while");
    assert!(l.now - start <= SCREEN_WATCH);
    // Removed.
    l.look(Duration::ZERO, true);
    l.world.tree.connect(HDMI, false);
    let (status, _) = l.look(SCREEN_TICK, false);
    assert!(!l.world.kernel.lets(NEW, SOUND));
    assert_eq!(status.state, GpuAutoState::Asleep);
    // Plugged in there is nothing to watch for.
    l.world.tree.plug(true);
    assert_eq!(l.look(Duration::ZERO, true).1, idle);
}

#[test]
fn a_start_on_a_monitor_of_the_gpu_is_still_hybrid() {
    let mut l = Laptop::new();
    l.world.tree.put(&format!("{GPU}/boot_vga"), "1");
    l.world.tree.connect(HDMI, true);
    assert!(!drives_the_panel(&l.world.tree.sysfs));
    assert_eq!(l.unplugged().state, GpuAutoState::Asleep);
}

#[test]
fn a_display_that_may_run_on_the_gpu_is_reported() {
    let mut l = Laptop::new();
    l.world.tree.put(&format!("{GPU}/boot_vga"), "1");
    l.world.tree.connect(PANEL_IGPU, false);
    assert!(!drives_the_panel(&l.world.tree.sysfs), "not certain");
    assert_eq!(l.after(0).state, GpuAutoState::PluggedIn);
    let status = l.unplugged();
    assert_eq!(
        (status.state, status.reason),
        (GpuAutoState::Failed, Some(GpuAutoReason::DisplayOnDgpu))
    );
    assert_eq!(l.world.kernel.log(), "", "nothing was tried");
    // The kernel reports the built-in screen later than the service started.
    l.world.tree.connect(PANEL_IGPU, true);
    assert_eq!(l.after(1).state, GpuAutoState::Settling);

    // The MUX on dGPU only: the service ends at its start.
    let l = Laptop::new();
    l.world.tree.connect(PANEL_IGPU, false);
    l.world.tree.connect(PANEL_DGPU, true);
    assert!(drives_the_panel(&l.world.tree.sysfs));
}

#[test]
fn a_new_desktop_gets_the_gpu_before_the_lock() {
    let mut l = Laptop::new();
    l.world.tree.plug(false);
    l.world.proc.exits(SHELL);
    l.front.session = Login::Greeter;
    for _ in 0..5 {
        assert_eq!(l.after(60).state, GpuAutoState::Waiting);
    }
    l.front.session = Login::User {
        uid: 1000,
        since: l.now,
    };
    assert_eq!(
        l.after(11).state,
        GpuAutoState::Waiting,
        "no compositor yet"
    );
    // Somebody else's, or the login screen's that is still running.
    l.world.proc.process(901, "gnome-shell", 120, &[CARD_NODE]);
    assert_eq!(l.after(1).state, GpuAutoState::Waiting);
    l.world.proc.process(902, "gnome-shell", 1000, &[CARD_NODE]);
    assert_eq!(l.after(1).state, GpuAutoState::Settling);
    assert!(l.world.kernel.lets(902, CARD));
}

#[test]
fn a_lock_that_stops_working_is_noticed_and_reported() {
    let mut l = Laptop::new();
    assert_eq!(l.unplugged().state, GpuAutoState::Asleep);
    // Something detached the filter, or an update made it useless.
    l.world.kernel.ignore_filters(true);
    let status = l.after(60);
    assert_eq!(
        (status.state, status.reason),
        (GpuAutoState::Failed, Some(GpuAutoReason::NotRefused))
    );
    assert!(status.holders.is_empty());
    l.world.kernel.ignore_filters(false);
    assert_eq!(l.after(60).state, GpuAutoState::Failed);
    // The next unplugging tries again.
    l.world.tree.plug(true);
    assert_eq!(l.after(1).state, GpuAutoState::PluggedIn);
    assert_eq!(l.unplugged().state, GpuAutoState::Asleep);

    l.world.tree.plug(true);
    l.after(1);
    l.world.kernel.refuse_load(true);
    let status = l.unplugged();
    assert_eq!(
        (status.state, status.reason),
        (GpuAutoState::Failed, Some(GpuAutoReason::FilterRefused))
    );
}

#[test]
fn the_driver_can_come_and_go() {
    let mut l = Laptop::new();
    l.world.tree.driver(None);
    let status = l.unplugged();
    assert_eq!(
        (status.state, status.reason),
        (GpuAutoState::Failed, Some(GpuAutoReason::NoDriver))
    );
    // Loaded on battery: locked at the kernel's event, before anything can settle on it.
    l.world.tree.driver(Some("nvidia"));
    assert_eq!(l.after(1).state, GpuAutoState::Settling);
    l.world.tree.driver(None);
    assert_eq!(l.after(5).reason, Some(GpuAutoReason::NoDriver));
}

#[test]
fn stopping_unlocks() {
    let mut l = Laptop::new();
    l.unplugged();
    l.supervisor.release();
    assert!(l.world.kernel.lets(NEW, CARD));
    // A crash does the same: the filter goes with its owner.
    let mut l = Laptop::new();
    l.unplugged();
    let kernel = l.world.kernel.clone();
    drop(l);
    assert_eq!(kernel.attached(), 0);
}

#[test]
fn a_suspend_shows_in_the_clocks() {
    let secs = Duration::from_secs;
    let mut clocks = Clocks::default();
    assert!(!clocks.jumped(secs(5000), secs(1000)), "suspended before");
    assert!(!clocks.jumped(secs(5060), secs(1060)));
    let jitter = Duration::from_millis(900);
    assert!(!clocks.jumped(secs(5061) + jitter, secs(1061)));
    assert!(clocks.jumped(secs(9000), secs(1070)));
    assert!(!clocks.jumped(secs(9005), secs(1075)), "once");
    // The real ones.
    let mut clocks = Clocks::default();
    let (before, _) = clocks.read();
    let (after, _) = clocks.read();
    assert!(after >= before && !before.is_zero());
}

#[test]
fn the_flag_is_the_existence_of_the_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Store::new(dir.path());
    assert!(!Flag::is_set(&store));
    Flag::set(&store).unwrap();
    assert!(Flag::is_set(&store));
    let text = std::fs::read_to_string(dir.path().join("gpu-auto.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json, serde_json::json!({"version": 1}));
    // As the unit's condition sees it: made by hand counts too.
    Flag::clear(&store).unwrap();
    assert!(!Flag::is_set(&store));
    std::fs::write(dir.path().join("gpu-auto.json"), "").unwrap();
    assert!(Flag::is_set(&store));
}

/// The unit and this code have to agree on names and on what must not be in its sandbox.
#[test]
fn the_unit_matches_the_code() {
    let data = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/");
    let text = std::fs::read_to_string(format!("{data}{UNIT}")).unwrap();
    let settings: Vec<&str> = text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    for needed in [
        format!("ConditionPathExists={SYSTEM_STATE_DIR}/{GPU_AUTO_FILE}"),
        format!("ConditionPathExists=!{}", paths::GPU_BOOT_MODPROBE),
        "ExecStart=/usr/libexec/legion-controld --gpu-auto".into(),
        "ExecStopPost=-/usr/libexec/legion-controld --gpu-auto-stopped".into(),
        "Type=notify".into(),
    ] {
        assert!(settings.contains(&needed.as_str()), "{needed}");
    }
    let directory = settings
        .iter()
        .find_map(|line| line.strip_prefix("RuntimeDirectory="))
        .unwrap();
    for file in [paths::GPU_AUTO_STATUS, switcheroo::MARKER, powerd::MARKER] {
        assert!(file.starts_with(&format!("/run/{directory}/")), "{file}");
    }
    // Each would put systemd's own device filter on the unit (and so fake the check), hide other
    // processes, or keep the lock's directory when the service is gone.
    for harmful in [
        "PrivateDevices=",
        "DevicePolicy=",
        "DeviceAllow=",
        "ProtectClock=",
        "ProcSubset=",
        "ProtectProc=",
        "PrivatePIDs=",
        "RuntimeDirectoryPreserve=",
        "FileDescriptorStoreMax=",
    ] {
        assert!(
            !settings.iter().any(|s| s.starts_with(harmful)),
            "{harmful}"
        );
    }
}

/// What the service would see on this laptop, read as the current user; loads no filter and
/// changes nothing. `cargo test -p legion-controld -- --ignored --nocapture live_facts`
#[test]
#[ignore = "reads the live system"]
fn live_facts() {
    use crate::systemd::Units as _;

    let places = Places::live();
    let gpu = Gpu::find(&places.sysfs).expect("an NVIDIA GPU");
    println!("{gpu:#?}\nrole: {:?}", gpu.role(&places.sysfs));
    let before = gpu.power();
    println!("power source: {:?}", places.sysfs.power_source());
    println!(
        "{before:?}, external screen: {}, sleep disabled: {}",
        gpu.external_screen(),
        gpu.sleep_disabled()
    );
    let numbers = gpu.numbers(&places.sysfs).unwrap();
    println!("{numbers:?}");
    let started = std::time::Instant::now();
    for holder in holders::scan(&places.proc, &numbers) {
        println!("{holder:?}");
    }
    println!("scan: {:?}", started.elapsed());
    for node in gpu.nodes(&places.dev, &numbers.blocked).unwrap() {
        println!("{node:?} {:?}", facts::may_open(&node.path));
    }
    let exempt = std::collections::BTreeSet::from([1]);
    let program = filter::program(&numbers.blocked, &exempt).unwrap();
    println!("filter: {} instructions (not loaded)", program.len());

    zruntime::block_on(async {
        let runtime = SharedRuntime::current().unwrap();
        let wake = Arc::new(Event::new());
        let woken = wake.clone();
        let uevents = Uevents::listen(EVENTS, move || {
            woken.notify(usize::MAX);
        })
        .unwrap();
        let conn = Connection::system().await.unwrap();
        let logind = Logind::watch(&conn, &runtime, wake.clone()).await.unwrap();
        println!("{:?}, events: {}", logind.front().await, uevents.is_alive());
        for unit in ["switcheroo-control.service", "nvidia-powerd.service"] {
            let (active, disabled) = (conn.is_active(unit).await, conn.is_disabled(unit).await);
            println!("{unit} active: {active:?}, disabled: {disabled:?}");
        }
        let woken = runtime.timeout(Duration::from_secs(1), wake.listen()).await;
        println!("an event within a second: {}", woken.is_ok());
    });
    let after = gpu.power();
    assert_eq!(before.active_ms, after.active_ms, "looking woke the GPU");
}
