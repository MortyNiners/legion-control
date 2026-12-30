//! Sample data for `--demo` and the screenshots in docs/screenshots.

use std::time::Duration;

use legion_control_core::{
    BatteryInfo, BatteryMode, Capabilities, CustomLimit, DgpuPower, FanCurve, FanCurveLimits,
    Feature, GpuAutoHolder, GpuAutoReason, GpuAutoState, GpuAutoStatus, GpuBootReason, GpuMode,
    GpuOcLimits, GpuOverclock, LimitRange, LimitValue, PowerSource, PowerSourceModes, ThermalMode,
    Unavailable, profile::PROFILE_82RG, read, support,
};

use super::{
    Command, CpuMetrics, DeviceInfo, DiskInfo, GpuMetrics, History, MemoryInfo, PowerInfo,
    ServiceStatus, Settings, Shortcuts, Trace, UiModel,
    desktop::{AdaptiveRefresh, ChargeLimit, ProfileSync, RefreshLock},
    details::{
        AppCpu, AppMemory, Core, CpuDetail, Detail, Dgpu, DgpuReading, Drive, FansDetail,
        GpuDetail, HeldBack, Igpu, MemoryDetail, MemoryModule, PowerDetail, StorageDetail, Thread,
        Tile, Usage,
    },
    firmware_fans::{FanSet, FirmwareFan},
    gpu_awake::DgpuAwake,
    sensors_module::{SensorsModule, SensorsState},
};
use crate::{
    i18n::verbatim,
    pages::system::module::NotLoaded,
    refresh::{Reason, Status, layout::Rates},
    strings,
};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const GB: u64 = 1_000_000_000;

/// The sparkline paths of the sample are drawn in a 120×32 viewBox; these are their y values,
/// turned into heights above the bottom edge with a fixed 0–32 range.
fn svg_trace(ys: &[f64]) -> Trace {
    Trace {
        values: ys.iter().map(|y| 32.0 - y).collect(),
        range: Some((0.0, 32.0)),
    }
}

pub fn model(service_down: bool) -> UiModel {
    let mut m = UiModel::empty(true);
    m.device = DeviceInfo {
        model: "Legion 5 Pro 16ARH7H".into(),
        cpu_name: "Ryzen 9 6900HX".into(),
        gpu_name: Some("RTX 3070 Ti Laptop".into()),
        gpu_mode: Some(GpuMode::Hybrid),
        has_dgpu: true,
        nvidia_dgpu: true,
        machine_type: Some("82RG".into()),
        bios: Some("JUCN68WW".into()),
        lenovo: true,
        wmi_other_fans: false,
        linux_before_7: false,
        support: Some(legion_control_core::support::reference()),
        desktop_performance_is_extreme: false,
    };
    m.cpu = CpuMetrics {
        temp_c: Some(54.0),
        freq_ghz: Some(3.42),
        load_pct: Some(18.0),
    };
    m.gpu = GpuMetrics {
        power: DgpuPower::Active,
        temp_c: Some(61.0),
        reading: Some(GPU_PLUGGED_IN),
        awake: None,
    };
    m.memory = Some(MemoryInfo {
        used_bytes: (11.4 * GIB) as u64,
        total_bytes: (32.0 * GIB) as u64,
        installed_bytes: None,
    });
    m.disks = vec![
        DiskInfo {
            device: "nvme0n1".into(),
            mount: "/".into(),
            used_bytes: 612 * GB,
            total_bytes: 1000 * GB,
            fs_type: "ext4".into(),
            drive: "nvme0n1".into(),
        },
        DiskInfo {
            device: "nvme1n1".into(),
            mount: "/games".into(),
            used_bytes: 1790 * GB,
            total_bytes: 2000 * GB,
            fs_type: "btrfs".into(),
            drive: "nvme1n1".into(),
        },
    ];
    // The 82RG reports fans in 100 rpm steps.
    m.fans = Some([2900, 3100]);
    m.power = PowerInfo {
        ac_online: Some(true),
        battery: BatteryInfo {
            percent: Some(87),
            status: Some("Charging".into()),
            cycle_count: Some(214),
            health_percent: Some(89.0),
            power_watts: Some(41.0),
        },
        minutes: Some(25),
        unplugged_at: None,
        sampled_at: Some(DEMO_UPTIME),
    };
    m.settings = Settings {
        extreme_active: false,
        thermal_mode: Some(ThermalMode::Performance),
        battery_mode: Some(BatteryMode::Normal),
        battery_mode_waiting: None,
        fn_lock: None,
        usb_charging: None,
        keyboard_backlight: None,
        gpu_mode: Some(GpuMode::Hybrid),
        display_overdrive: Some(true),
        touchpad_lock: Some(false),
        win_key_lock: Some(false),
        effective_thermal_mode: Some(ThermalMode::Performance),
        custom_active: Some(false),
        ac_full_power: Some(true),
        ac_online: Some(true),
        fan_full_speed: Some(false),
        fan_curve: Some(FanCurve {
            mode: 2,
            levels: PROFILE_82RG.fan_curve.min_levels,
        }),
        // Stored values = what entering Custom applies (the profile's defaults).
        custom_limits: CustomLimit::ALL
            .into_iter()
            .filter_map(|limit| {
                Some(LimitValue {
                    limit,
                    value: u32::try_from(slider(limit)?.custom_default).ok()?,
                })
            })
            .collect(),
        thermal_warning: None,
        gpu_mode_active: Some(GpuMode::Hybrid),
        gpu_mode_pending: None,
        gpu_mode_unconfirmed: false,
        gpu_auto: None,
        // "Only in games", and a game runs (`crate::games`).
        gpu_overclock: Some(GpuOverclock {
            enabled: true,
            core_mhz: 100,
            memory_mhz: 200,
        }),
        gpu_overclock_applied: Some(true),
        power_source: Some(PowerSource::PluggedIn),
        power_source_modes: Some(PowerSourceModes::default()),
        battery_mode_restore: None,
        cpu_power_watts: Some(38),
    };
    m.adaptive = Some(AdaptiveRefresh {
        on: false,
        lock: None,
        rates: Some(Rates {
            plugged_in: 165.004,
            on_battery: 60.002,
        }),
        status: None,
    });
    m.profile_sync = Some(ProfileSync::InSync);
    // GNOME's “Preserve Battery Health” is off.
    m.charge_limit = Some(ChargeLimit {
        supported: true,
        enabled: false,
        strategy: None,
    });
    m.caps = Capabilities {
        model: m.device.model.clone(),
        bios_version: "JUCN68WW".into(),
        thermal_modes: ThermalMode::ALL.to_vec(),
        battery_modes: vec![
            BatteryMode::Normal,
            BatteryMode::Conservation,
            BatteryMode::Rapid,
        ],
        fn_lock: false,
        usb_charging: false,
        keyboard_backlight_max: None,
        fan_sensors: true,
        win_key_lock: true,
        touchpad_lock: true,
        panel_overdrive: true,
        fan_full_speed: true,
        fan_curve: Some(FanCurveLimits {
            min_levels: PROFILE_82RG.fan_curve.min_levels,
            max_level: 10,
        }),
        custom_limits: CustomLimit::ALL
            .into_iter()
            .filter_map(|limit| {
                let spec = slider(limit)?;
                Some(LimitRange {
                    limit,
                    min: u32::try_from(spec.min).ok()?,
                    max: u32::try_from(spec.max).ok()?,
                    step: u32::try_from(spec.step).ok()?,
                    default: None,
                })
            })
            .collect(),
        mainline_custom: false,
        // As the service offers them after a boot the start-up helper decided.
        gpu_modes: GpuMode::ALL.to_vec(),
        gpu_auto_lock: true,
        gpu_overclock: PROFILE_82RG.gpu_oc.map(|oc| GpuOcLimits {
            core_max_mhz: oc.core_max_mhz,
            core_preset_mhz: oc.core_preset_mhz,
            memory_max_mhz: oc.memory_max_mhz,
            memory_preset_mhz: oc.memory_preset_mhz,
        }),
        power_source_modes: true,
        battery_mode_restore: true,
        cpu_power: true,
        lll_sensors: false,
        lll_instance: None,
        unavailable: Vec::new(),
    };
    m.service = if service_down {
        ServiceStatus::NotRunning {
            reason: "demo".into(),
        }
    } else {
        ServiceStatus::Running {
            version: Some(env!("CARGO_PKG_VERSION").into()),
        }
    };
    m.history = History {
        cpu: svg_trace(&[
            22.0, 20.0, 24.0, 18.0, 19.0, 14.0, 16.0, 12.0, 15.0, 10.0, 13.0, 9.0, 11.0,
        ]),
        gpu: svg_trace(&[
            26.0, 24.0, 25.0, 20.0, 16.0, 17.0, 12.0, 13.0, 10.0, 11.0, 8.0, 9.0, 7.0,
        ]),
        fan_cpu: svg_trace(&[
            18.0, 18.0, 17.0, 17.0, 16.0, 17.0, 16.0, 16.0, 15.0, 16.0, 15.0, 15.0, 15.0,
        ]),
        fan_gpu: svg_trace(&[
            22.0, 21.0, 21.0, 20.0, 19.0, 19.0, 18.0, 17.0, 17.0, 16.0, 16.0, 15.0, 14.0,
        ]),
        // The demo is the tested laptop: our kernel module's fans.
        firmware_fans: Default::default(),
    };
    m.shortcuts = shortcuts();
    m
}

pub fn shortcuts() -> Shortcuts {
    Shortcuts {
        macros: Some(strings::macros_assigned(4)),
        // As the 82RG has it: a white backlight and key locks, no lighting effects.
        lighting: strings::SC_LIGHTING_SUB().into(),
        game_tools: Some(strings::games_detected(12)),
        firmware: strings::SC_FIRMWARE_SUB().into(),
        firmware_badge: Some(strings::updates_available(1)),
    }
}

/// The dGPU's clock in MHz, load in % and power in W.
const GPU_PLUGGED_IN: (u32, u32, u32) = (1410, 42, 78);
const GPU_ON_BATTERY: (u32, u32, u32) = (780, 31, 24);

/// The chart's lines are drawings, not temperatures.
pub const CPU_PEAK_C: f64 = 63.0;

/// "71.6 of 80 Wh design capacity".
pub const BATTERY: PowerDetail = PowerDetail {
    energy_wh: None,
    full_wh: Some(71.6),
    design_wh: Some(80.0),
    voltage_v: Some(16.9),
};

/// The details of an open tile, matching what the tiles show.
pub fn detail(tile: Tile, m: &UiModel) -> Detail {
    let gib = |v: f64| (v * GIB) as u64;
    let usage = |used, total| Usage {
        used: gib(used),
        total: gib(total),
    };
    match tile {
        Tile::Cpu => {
            let core = |a, b, ghz| Core {
                threads: [a, b]
                    .map(|load_pct| Thread {
                        load_pct,
                        ghz: Some(ghz),
                    })
                    .to_vec(),
            };
            let app = |name: &str, load_pct| AppCpu {
                name: name.into(),
                load_pct,
            };
            Detail::Cpu(CpuDetail {
                cores: vec![
                    core(46.0, 12.0, 4.52),
                    core(38.0, 8.0, 4.31),
                    core(30.0, 14.0, 3.87),
                    core(22.0, 10.0, 3.42),
                    core(26.0, 6.0, 3.31),
                    core(18.0, 8.0, 2.86),
                    core(16.0, 10.0, 2.64),
                    core(14.0, 10.0, 2.43),
                ],
                package_w: Some(38.4),
                apps: Some(vec![
                    app("Steam", 11.2),
                    app("Firefox", 2.6),
                    app("Discord", 1.1),
                    app("Spotify", 0.4),
                ]),
            })
        }
        Tile::Gpu => Detail::Gpu(GpuDetail {
            dedicated: demo_dgpu(m),
            driver_version: (m.gpu.power != DgpuPower::Off).then(|| "580.95.05".into()),
            integrated: Some(Igpu {
                name: Some("Radeon 680M".into()),
                load_pct: Some(6.0),
                core_mhz: Some(400),
                temp_c: Some(46.0),
                reserved: Some(usage(0.4, 0.5)),
                shared: Some(usage(0.9, 15.6)),
            }),
        }),
        Tile::Memory => {
            let (used, total) = m
                .memory
                .map_or((0, 0), |mem| (mem.used_bytes, mem.total_bytes));
            let module = MemoryModule {
                size: gib(16.0),
                kind: Some("DDR5".into()),
                speed: Some(4800),
                maker: Some("Samsung".into()),
            };
            let app = |name: &str, used| AppMemory {
                name: name.into(),
                bytes: gib(used),
            };
            Detail::Memory(MemoryDetail {
                used,
                cache: gib(8.7),
                available: total - used,
                swap: Some(usage(0.3, 8.0)),
                modules: vec![module.clone(), module],
                module_temps_c: vec![44.5, 43.8],
                apps: vec![
                    app("Steam", 6.1),
                    app("Firefox", 1.8),
                    app("Discord", 0.6),
                    app("Spotify", 0.4),
                    app("Files", 0.1),
                ],
            })
        }
        Tile::Storage => {
            let drive = |name: &str, model: &str, gb, temp_c, read, written, hours| Drive {
                name: name.into(),
                model: Some(model.into()),
                size: gb * GB,
                temp_c: Some(temp_c),
                read,
                written,
                power_on_hours: Some(hours),
                warnings: Some(Vec::new()),
            };
            Detail::Storage(StorageDetail {
                drives: vec![
                    drive(
                        "nvme0n1",
                        "SAMSUNG MZVL21T0HCLR-00BL2",
                        1000,
                        41.9,
                        1.2e6,
                        3.4e6,
                        3110,
                    ),
                    drive(
                        "nvme1n1",
                        "WD_BLACK SN770 2TB",
                        2000,
                        47.9,
                        186.0e6,
                        0.0,
                        842,
                    ),
                ],
            })
        }
        Tile::Fans => Detail::Fans(FansDetail {
            cpu_c: Some(56.0),
            gpu_c: m.gpu.temp_c,
            full_speed: m.settings.fan_full_speed,
            top_rpm: Some(PROFILE_82RG.fan_full_speed_rpm),
        }),
        Tile::Power => Detail::Power(PowerDetail {
            energy_wh: m
                .power
                .battery
                .percent
                .zip(BATTERY.full_wh)
                .map(|(percent, full)| f64::from(percent) / 100.0 * full),
            ..BATTERY
        }),
    }
}

fn demo_dgpu(m: &UiModel) -> Option<Dgpu> {
    let locked = m
        .settings
        .gpu_auto
        .as_ref()
        .is_some_and(|auto| auto.state.is_locked());
    let on_battery = m.power.ac_online == Some(false);
    let (mhz, load, watts) = if on_battery {
        GPU_ON_BATTERY
    } else {
        GPU_PLUGGED_IN
    };
    match m.gpu.power {
        DgpuPower::Off => Some(Dgpu::Off),
        DgpuPower::Suspended => Some(Dgpu::Asleep),
        DgpuPower::Unknown => Some(Dgpu::Unknown),
        DgpuPower::Active if locked => Some(Dgpu::Locked),
        DgpuPower::Active => Some(Dgpu::Awake {
            // It has the screen then.
            can_sleep: m.settings.gpu_mode_active != Some(GpuMode::Dgpu),
            reading: DgpuReading {
                load_pct: Some(load.into()),
                core_mhz: Some(mhz),
                memory_mhz: Some(7001),
                memory: Some(Usage {
                    used: (6.0 * GIB) as u64,
                    total: (8.0 * GIB) as u64,
                }),
                power_w: Some(watts.into()),
                power_limit_w: Some(if on_battery { 55.0 } else { 140.0 }),
                temp_c: m.gpu.temp_c,
                temp_limit_c: Some(87.0),
                held_back: HeldBack::default(),
            },
        }),
    }
}

/// The GPU modes the demo starts with: `<running>` or `<running>:<after the restart>`, each
/// `hybrid`, `auto` (Hybrid-Auto), `igpu-only` or `dgpu`. Default: Hybrid with nothing pending, like
/// the sample. After them, in any order:
/// * `:unconfirmed`, `:not-applied`, `:old-service` or `:no-module`, one of the [`Trouble`]s;
/// * while `auto` runs, what its lock service reports (default: plugged in): the name of a
///   [`GpuAutoState`] or of a [`GpuAutoReason`], or `not-running`. Everything but `plugged-in` is on
///   battery.
pub const GPU_ENV: &str = "LEGION_CONTROL_DEMO_GPU";

/// What can be in the way of a GPU mode, for [`GPU_ENV`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trouble {
    /// The last change failed and may have reached the firmware.
    Unconfirmed,
    /// The start-up helper left iGPU only out of this start, although the MUX is on Hybrid.
    NotApplied,
    /// The service is the version before Hybrid-Auto.
    OldService,
    /// Our kernel module is not loaded.
    NoModule,
}

impl Trouble {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "unconfirmed" => Some(Self::Unconfirmed),
            "not-applied" => Some(Self::NotApplied),
            "old-service" => Some(Self::OldService),
            "no-module" => Some(Self::NoModule),
            _ => None,
        }
    }
}

/// What Hybrid-Auto's lock service does, for [`GPU_ENV`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockService {
    NotRunning,
    Reports(GpuAutoState, Option<GpuAutoReason>),
}

impl LockService {
    fn parse(name: &str) -> Option<Self> {
        if name == "not-running" {
            return Some(Self::NotRunning);
        }
        if let Some(state) = GpuAutoState::ALL.into_iter().find(|s| s.code() == name) {
            // A failure always has a reason.
            let reason = (state == GpuAutoState::Failed).then_some(GpuAutoReason::NotRefused);
            return Some(Self::Reports(state, reason));
        }
        let reason = GpuAutoReason::ALL.into_iter().find(|r| r.code() == name)?;
        let state = match reason {
            GpuAutoReason::ExternalScreen
            | GpuAutoReason::SleepDisabled
            | GpuAutoReason::Unknown => GpuAutoState::InUse,
            GpuAutoReason::NoDriver
            | GpuAutoReason::NoDeviceNumbers
            | GpuAutoReason::FilterRefused
            | GpuAutoReason::NotRefused
            | GpuAutoReason::Unverifiable
            | GpuAutoReason::DisplayOnDgpu => GpuAutoState::Failed,
        };
        Some(Self::Reports(state, Some(reason)))
    }
}

/// What [`GPU_ENV`] asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GpuStart {
    running: GpuMode,
    next: GpuMode,
    trouble: Option<Trouble>,
    lock: Option<LockService>,
}

impl GpuStart {
    /// `<running>[:<next>][:<trouble>][:<lock service>]`.
    fn parse(value: &str) -> Option<Self> {
        let mut words = value.split(':').peekable();
        let running = parse_gpu_mode(words.next()?)?;
        let next = words.peek().and_then(|word| parse_gpu_mode(word));
        if next.is_some() {
            words.next();
        }
        let mut start = Self {
            running,
            next: next.unwrap_or(running),
            trouble: None,
            lock: None,
        };
        for word in words {
            match (Trouble::parse(word), LockService::parse(word)) {
                (Some(trouble), _) if start.trouble.is_none() => start.trouble = Some(trouble),
                (None, Some(lock)) if start.lock.is_none() && running == GpuMode::Auto => {
                    start.lock = Some(lock);
                }
                _ => return None,
            }
        }
        Some(start)
    }
}

/// The demo as it starts: [`model`] in the GPU modes of [`GPU_ENV`].
pub fn start(service_down: bool) -> UiModel {
    let mut m = model(service_down);
    if let Ok(value) = std::env::var(GPU_ENV) {
        match GpuStart::parse(&value) {
            Some(start) => start_gpu(&mut m, start),
            None => tracing::warn!("{GPU_ENV}: {value:?} is not a GPU mode or state"),
        }
    }
    if let Ok(value) = std::env::var(CHARGER_ENV) {
        for word in value.split(':') {
            if !charger(&mut m, word) {
                tracing::warn!("{CHARGER_ENV}: {word:?} is not a state");
            }
        }
    }
    if let Ok(value) = std::env::var(SENSORS_ENV)
        && !sensors_module(&mut m, &value)
    {
        tracing::warn!("{SENSORS_ENV}: {value:?} is not a state");
    }
    m
}

/// Shows a laptop the read-only sensors module is for, a Legion 5 the project did not test, in
/// place of the reference laptop, with that module in the state of this name (see
/// [`sensors_module`]).
pub const SENSORS_ENV: &str = "LEGION_CONTROL_DEMO_SENSORS";
/// The states of [`SENSORS_ENV`].
pub const SENSORS_STATES: [&str; 10] = [
    "offered",
    "unknown",
    "needs-linux-7",
    "key",
    "key-waits",
    "on",
    "nothing",
    "stopped",
    "lll",
    "lll-loaded",
];

/// The firmware of the sensors module's list that the demo's other laptop has, with this BIOS.
pub const SENSORS_FIRMWARE: &str = "g1-sensors-a";
pub const SENSORS_BIOS: &str = "JUCN63WW";

/// Puts the demo on the other laptop, with the sensors module in the state `word`; false if there
/// is none by that name.
pub fn sensors_module(m: &mut UiModel, word: &str) -> bool {
    if !SENSORS_STATES.contains(&word) {
        return false;
    }
    m.device = DeviceInfo {
        model: "Legion 5 15ARH7H".into(),
        cpu_name: "Ryzen 7 6800H".into(),
        gpu_name: Some("RTX 3060 Laptop".into()),
        machine_type: Some("82RE".into()),
        // A BIOS with other code, which the module does not know.
        bios: Some(
            if ["unknown", "nothing"].contains(&word) {
                "JUCN99WW"
            } else {
                SENSORS_BIOS
            }
            .into(),
        ),
        linux_before_7: word == "needs-linux-7",
        // No laptop is there: the answer for one that no list names.
        support: Some(support::of(&read::Sysfs::new("/dev/null"))),
        ..m.device.clone()
    };
    if let Some(support) = &m.device.support {
        support.restrict(&mut m.caps);
    }
    // What only our full kernel module gives.
    m.fans = None;
    m.gpu.temp_c = None;
    m.gpu.reading = None;
    m.history.gpu.values.clear();
    m.settings.display_overdrive = None;
    m.settings.touchpad_lock = None;
    m.settings.win_key_lock = None;
    m.settings.fan_full_speed = None;
    m.settings.fan_curve = None;
    m.settings.gpu_mode_active = None;
    m.settings.gpu_overclock = None;

    let loaded = ["on", "nothing", "stopped", "lll"].contains(&word);
    let knows = word != "nothing";
    m.sensors = SensorsState {
        module: loaded.then(|| SensorsModule {
            instance: 1,
            version: Some("0.1.0".into()),
            stopped: word == "stopped",
            codes: vec![(
                SENSORS_FIRMWARE.into(),
                if knows { "OK" } else { "DIGEST" }.into(),
            )],
            fans: if knows {
                FanSet::NONE.with(1).with(2)
            } else {
                FanSet::NONE
            },
            cpu_temp: knows,
            gpu_temp: knows,
        }),
        present: loaded,
        opted_in: loaded || word.starts_with("key"),
        mainline_fans: false,
        lll_bound: word == "lll",
        lll_loaded: word.starts_with("lll"),
    };
    m.sensors_not_loaded = match word {
        "key" => Some(NotLoaded::KeyNotEnrolled {
            command: verbatim!("sudo update-secureboot-policy --enroll-key"),
        }),
        "key-waits" => Some(NotLoaded::KeyPending),
        _ => None,
    };
    if word == "on" {
        let fan = |number, rpm| FirmwareFan {
            number,
            rpm: Some(rpm),
            max: None,
        };
        m.firmware_fans = Some(vec![fan(1, 2300), fan(2, 2500)]);
        let trace = |rpm: [f64; 8]| Trace {
            values: rpm.into(),
            range: None,
        };
        m.history.firmware_fans = [
            trace([
                1900.0, 1900.0, 2000.0, 2100.0, 2100.0, 2200.0, 2300.0, 2300.0,
            ]),
            trace([
                2000.0, 2100.0, 2100.0, 2200.0, 2300.0, 2300.0, 2400.0, 2500.0,
            ]),
        ];
        m.ec_cpu_temp = Some(52.0);
        m.gpu.temp_c = Some(49.0);
        m.history.gpu = trace([44.0, 44.0, 45.0, 46.0, 46.0, 47.0, 48.0, 49.0]);
    }
    true
}

/// What the charger changes by itself, as words separated by `:`, applied in order (see
/// [`charger`]). Default: plugged in, everything off.
pub const CHARGER_ENV: &str = "LEGION_CONTROL_DEMO_CHARGER";

/// Puts the demo into the state `word`; false if there is none by that name.
fn charger(m: &mut UiModel, word: &str) -> bool {
    match word {
        // Both switches.
        "on" => {
            let modes = m.settings.power_source_modes.unwrap_or_default();
            let on = PowerSourceModes {
                enabled: true,
                ..modes
            };
            apply(m, Command::SetPowerSourceModes(on));
            set_adaptive_refresh(m, true);
        }
        "battery" => {
            unplug(m);
            follow_charger(m);
        }
        // Custom when plugged in, with a charger that is too weak for it.
        "custom" => {
            if let Some(modes) = &mut m.settings.power_source_modes {
                modes.plugged_in = ThermalMode::Custom;
            }
            m.settings.ac_full_power = Some(false);
        }
        // The power source can't be read.
        "unknown" => {
            report(m, Some(Reason::PowerUnknown));
            m.settings.power_source = None;
            m.settings.ac_full_power = None;
            m.power.ac_online = None;
            m.power.battery.status = None;
        }
        // Adaptive refresh rate, while it is on.
        "picked" => {
            if let Some(status) = m.adaptive.as_mut().and_then(|a| a.status.as_mut()) {
                status.picked = true;
            }
        }
        "mirrored" => report(m, Some(Reason::Mirrored)),
        "just-changed" => report(m, Some(Reason::JustChanged)),
        "refused" => report(m, Some(Reason::Refused)),
        "not-running" => {
            if let Some(adaptive) = &mut m.adaptive {
                adaptive.status = None;
            }
        }
        // What is missing.
        "other-desktop" => {
            lock_adaptive(m, RefreshLock::Because(Reason::NoDesktop));
            m.profile_sync = Some(ProfileSync::NotRunning);
        }
        "not-installed" => lock_adaptive(m, RefreshLock::NotInstalled),
        "old-service" => {
            m.caps.power_source_modes = false;
            m.settings.power_source_modes = None;
        }
        _ => return false,
    }
    true
}

fn report(m: &mut UiModel, reason: Option<Reason>) {
    if let Some(status) = m.adaptive.as_mut().and_then(|a| a.status.as_mut()) {
        status.reason = reason;
    }
}

fn lock_adaptive(m: &mut UiModel, lock: RefreshLock) {
    if let Some(adaptive) = &mut m.adaptive {
        (adaptive.lock, adaptive.rates) = (Some(lock), None);
    }
}

pub fn set_adaptive_refresh(m: &mut UiModel, on: bool) {
    if let Some(adaptive) = &mut m.adaptive {
        adaptive.on = on;
        adaptive.status = on.then(|| Status {
            acted_on: m.settings.power_source,
            ..Status::default()
        });
    }
}

/// What the two automations do once the power source has changed.
fn follow_charger(m: &mut UiModel) {
    let source = m.settings.power_source;
    if let (Some(source), Some(modes)) = (source, m.settings.power_source_modes)
        && modes.enabled
    {
        m.settings.thermal_mode = Some(modes.mode_for(source));
        m.settings.effective_thermal_mode = m.settings.thermal_mode;
    }
    let on = m.adaptive.as_ref().is_some_and(|a| a.on);
    set_adaptive_refresh(m, on);
}

fn start_gpu(m: &mut UiModel, start: GpuStart) {
    run_gpu_mode(m, start.running);
    m.settings.gpu_mode_pending = (start.next != start.running).then_some(start.next);
    if let Some(lock) = start.lock {
        run_lock_service(m, lock);
    }
    match start.trouble {
        Some(Trouble::Unconfirmed) => m.settings.gpu_mode_unconfirmed = true,
        Some(Trouble::NotApplied) => m.caps.unavailable.push(igpu_not_applied()),
        Some(Trouble::OldService) => old_service(m),
        Some(Trouble::NoModule) => no_module(m),
        None => {}
    }
}

/// What the service reports on the Graphics page without our kernel module: no GPU modes and no
/// overdrive. The lock service of Hybrid-Auto runs on.
pub fn no_module(m: &mut UiModel) {
    m.caps.gpu_modes.clear();
    m.settings.gpu_mode_active = None;
    m.settings.gpu_mode_pending = None;
    m.caps.panel_overdrive = false;
    m.settings.display_overdrive = None;
    for feature in [Feature::GpuMode, Feature::PanelOverdrive] {
        m.caps.unavailable.push(Unavailable {
            feature,
            value: None,
            reason: "the legion_control_wmi kernel module is not loaded".into(),
            code: read::CODE_DRIVER_NOT_LOADED.into(),
        });
    }
}

/// The service before Hybrid-Auto: no marker, and a reason for not offering `auto`.
pub fn old_service(m: &mut UiModel) {
    m.caps.gpu_auto_lock = false;
    m.caps.gpu_modes.retain(|&mode| mode != GpuMode::Auto);
    m.caps.unavailable.push(Unavailable {
        feature: Feature::GpuMode,
        value: Some("auto".into()),
        reason: "switching the dedicated GPU off while the desktop runs is not safe with the \
                 NVIDIA driver"
            .into(),
        code: read::CODE_UNSAFE_NOT_IMPLEMENTED.into(),
    });
}

/// The demo's programs that had the GPU open when it was locked: process, kernel name, app name.
pub const PROGRAMS: [(u32, &str, &str); 3] = [
    (48211, "blender", "Blender"),
    (3104, "steam", "Steam"),
    (3190, "steamwebhelper", "Steam"),
];

/// What keeps the GPU open on the reference laptop without using it.
const DESKTOP_HOLDERS: [(u32, &str); 4] = [
    (1102, "nvidia-powerd"),
    (1720, "wireplumber"),
    (1877, "gnome-shell"),
    (2010, "Xwayland"),
];

/// Shows Hybrid-Auto with its lock service doing `lock`, and the laptop on battery unless that is
/// "plugged in".
pub fn run_lock_service(m: &mut UiModel, lock: LockService) {
    use GpuAutoState::{Asleep, InUse, PluggedIn, Settling};
    if lock != LockService::Reports(PluggedIn, None) {
        unplug(m);
    }
    let LockService::Reports(state, reason) = lock else {
        m.settings.gpu_auto = None;
        return;
    };
    if state == Asleep {
        m.power.battery.power_watts = Some(17.0);
        m.power.minutes = Some(186);
        m.gpu = GpuMetrics {
            power: DgpuPower::Suspended,
            temp_c: None,
            reading: None,
            awake: None,
        };
        m.history.gpu.values.clear();
    }
    let programs: &[(u32, &str, &str)] = match (state, reason) {
        (InUse, Some(GpuAutoReason::Unknown)) => &[],
        (Settling | InUse, _) => &PROGRAMS,
        // Idle: they don't keep it awake.
        (Asleep, _) => &PROGRAMS[1..],
        _ => &[],
    };
    let holder = |pid: u32, name: &str, desktop: bool| GpuAutoHolder {
        pid,
        name: name.into(),
        desktop,
    };
    let mut holders: Vec<GpuAutoHolder> = programs
        .iter()
        .map(|&(pid, name, _)| holder(pid, name, false))
        .collect();
    if state.is_locked() {
        holders.extend(DESKTOP_HOLDERS.map(|(pid, name)| holder(pid, name, true)));
    }
    m.settings.gpu_auto = Some(GpuAutoStatus {
        version: GpuAutoStatus::VERSION,
        state,
        reason,
        holders,
        awake_ms: if state.is_locked() { 22_000 } else { 0 },
    });
}

/// How long the demo laptop has been running, by `CLOCK_BOOTTIME`.
const DEMO_UPTIME: Duration = Duration::from_secs(3 * 3600);
/// How long it has been on battery once unplugged.
pub const ON_BATTERY: Duration = Duration::from_secs(38 * 60);

/// The cable is pulled, with the dGPU awake.
pub fn unplug(m: &mut UiModel) {
    m.power.ac_online = Some(false);
    m.power.unplugged_at = DEMO_UPTIME.checked_sub(ON_BATTERY);
    m.settings.power_source = Some(PowerSource::Battery);
    m.power.battery.percent = Some(64);
    m.power.battery.status = Some("Discharging".into());
    m.power.battery.power_watts = Some(41.0);
    m.power.minutes = Some(77);
    m.settings.ac_full_power = Some(false);
    m.settings.thermal_mode = Some(ThermalMode::Balanced);
    m.settings.effective_thermal_mode = Some(ThermalMode::Balanced);
    m.settings.gpu_overclock_applied = Some(false);
    m.gpu.temp_c = Some(48.0);
    m.gpu.reading = Some(GPU_ON_BATTERY);
    // Awake since the cable was pulled.
    m.gpu.awake = (m.gpu.power == DgpuPower::Active).then_some(DgpuAwake {
        ms: ON_BATTERY.as_millis() as u64,
        sleep_off: false,
        screen: false,
        seen_asleep: true,
    });
}

/// The service's entry next to an offered iGPU only that this start-up left out.
pub fn igpu_not_applied() -> Unavailable {
    Unavailable {
        feature: Feature::GpuMode,
        value: Some("igpu-only".into()),
        reason: "not applied at this start-up: the display started on the NVIDIA GPU".into(),
        code: GpuBootReason::DisplayOnDgpu.code().into(),
    }
}

/// A GPU mode by its wire name.
pub fn parse_gpu_mode(name: &str) -> Option<GpuMode> {
    match name {
        "hybrid" => Some(GpuMode::Hybrid),
        "auto" => Some(GpuMode::Auto),
        "igpu-only" => Some(GpuMode::IgpuOnly),
        "dgpu" => Some(GpuMode::Dgpu),
        _ => None,
    }
}

/// The demo's restart: the pending GPU mode runs.
pub fn restart(m: &mut UiModel) {
    if let Some(mode) = m.settings.gpu_mode_pending {
        run_gpu_mode(m, mode);
    }
}

/// Shows the demo as booted in `mode`, nothing pending. iGPU only switches the dGPU off and takes
/// the clock offsets away, as the service reports it; the other modes have the sample's values.
pub fn run_gpu_mode(m: &mut UiModel, mode: GpuMode) {
    // Auto does not show in sysfs.
    let seen = match mode {
        GpuMode::Auto => GpuMode::Hybrid,
        mode => mode,
    };
    m.device.gpu_mode = Some(seen);
    m.settings.gpu_mode = Some(seen);
    m.settings.gpu_mode_active = Some(mode);
    m.settings.gpu_mode_pending = None;
    m.settings.gpu_mode_unconfirmed = false;
    let design = model(false);
    m.gpu = design.gpu;
    m.history.gpu = design.history.gpu;
    m.caps.gpu_overclock = design.caps.gpu_overclock;
    m.caps.unavailable = design.caps.unavailable;
    set_auto(m, mode == GpuMode::Auto);
    if mode == GpuMode::IgpuOnly {
        m.gpu = GpuMetrics {
            power: DgpuPower::Off,
            temp_c: None,
            reading: None,
            awake: None,
        };
        m.history.gpu.values.clear();
        m.caps.gpu_overclock = None;
        m.caps.unavailable.push(Unavailable {
            feature: Feature::GpuOverclock,
            value: None,
            reason: "the NVIDIA driver is not loaded in iGPU-only mode".into(),
            code: read::CODE_DRIVER_NOT_LOADED.into(),
        });
        m.settings.gpu_overclock = None;
        m.settings.gpu_overclock_applied = None;
    } else if m.settings.gpu_overclock.is_none() {
        m.settings.gpu_overclock = design.settings.gpu_overclock;
        m.settings.gpu_overclock_applied = design.settings.gpu_overclock_applied;
    }
}

/// Starts the lock service of Hybrid-Auto, or stops it.
fn set_auto(m: &mut UiModel, on: bool) {
    let state = if m.power.ac_online == Some(false) {
        GpuAutoState::Asleep
    } else {
        GpuAutoState::PluggedIn
    };
    if on {
        run_lock_service(m, LockService::Reports(state, None));
    } else {
        m.settings.gpu_auto = None;
    }
}

/// The 82RG slider of a custom limit (demo ranges and defaults).
fn slider(limit: CustomLimit) -> Option<&'static legion_control_core::profile::SliderSpec> {
    PROFILE_82RG
        .custom_sliders
        .iter()
        .find(|s| s.key == limit.key())
}

/// The clock offsets as the service applies them.
fn apply_overclock(m: &mut UiModel) {
    let s = &mut m.settings;
    s.gpu_overclock_applied = s.gpu_overclock.map(|oc| {
        oc.enabled
            && (oc.core_mhz, oc.memory_mhz) != (0, 0)
            && s.thermal_mode != Some(ThermalMode::Quiet)
            && s.ac_full_power == Some(true)
    });
}

/// Demo setters change the fixture in place.
pub fn apply(m: &mut UiModel, command: Command) {
    if !m.can_change() {
        return;
    }
    match command {
        Command::SetThermalMode(mode) => {
            m.settings.thermal_mode = Some(mode);
            m.settings.effective_thermal_mode = Some(mode);
            m.settings.custom_active = Some(mode == ThermalMode::Custom);
            apply_overclock(m);
        }
        Command::SetBatteryMode(mode) => m.settings.battery_mode = Some(mode),
        Command::SetFnLock(v) => m.settings.fn_lock = Some(v),
        Command::SetUsbCharging(v) => m.settings.usb_charging = Some(v),
        Command::SetKeyboardBacklight(v) => m.settings.keyboard_backlight = Some(v),
        Command::SetWinKeyLock(v) => m.settings.win_key_lock = Some(v),
        Command::SetTouchpadLock(v) => m.settings.touchpad_lock = Some(v),
        Command::SetPanelOverdrive(v) => m.settings.display_overdrive = Some(v),
        Command::SetFanFullSpeed(v) => m.settings.fan_full_speed = Some(v),
        Command::SetFanCurve(curve) => m.settings.fan_curve = Some(curve),
        Command::SetCustomLimit(limit, value) => {
            let limits = &mut m.settings.custom_limits;
            match limits.iter_mut().find(|v| v.limit == limit) {
                Some(entry) => entry.value = value,
                None => limits.push(LimitValue { limit, value }),
            }
        }
        // Without the kernel module: only Hybrid, to leave Hybrid-Auto.
        Command::SetGpuMode(mode) if m.caps.gpu_modes.is_empty() => {
            if mode == GpuMode::Hybrid {
                set_auto(m, false);
            }
        }
        Command::SetGpuMode(mode) => {
            // Between Hybrid and Hybrid-Auto at once, else after a restart; asking for the running
            // mode cancels one.
            let hybrid = |mode| matches!(mode, GpuMode::Hybrid | GpuMode::Auto);
            if hybrid(mode) && m.settings.gpu_mode_active.is_some_and(hybrid) {
                let auto = mode == GpuMode::Auto;
                if auto != m.settings.gpu_auto.is_some() {
                    set_auto(m, auto);
                }
                m.settings.gpu_mode_active = Some(mode);
            }
            m.settings.gpu_mode_pending =
                (m.settings.gpu_mode_active != Some(mode)).then_some(mode);
            m.settings.gpu_mode_unconfirmed = false;
        }
        Command::SetGpuOverclock(oc) => {
            m.settings.gpu_overclock = Some(oc);
            apply_overclock(m);
        }
        Command::SetPowerSourceModes(modes) => {
            let before = m.settings.power_source_modes.replace(modes);
            // Turning it on applies the mode once; other modes wait for the next change.
            if modes.enabled && !before.is_some_and(|before| before.enabled) {
                follow_charger(m);
            }
        }
        // The firmware test of the demo is the dialog's own (`pages::system::demo`).
        Command::Reconnect | Command::ReadState | Command::RunFirmwareTest => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_match_the_tiles() {
        let m = model(false);
        for tile in Tile::ALL {
            assert_eq!(detail(tile, &m).tile(), tile);
        }
        let Detail::Cpu(cpu) = detail(Tile::Cpu, &m) else {
            unreachable!()
        };
        assert_eq!((cpu.cores.len(), cpu.threads()), (8, 16));
        let mean = |of: &dyn Fn(&Core) -> f64| cpu.cores.iter().map(of).sum::<f64>() / 8.0;
        assert_eq!(Some(mean(&Core::load_pct)), m.cpu.load_pct);
        let ghz = mean(&|c| c.ghz().unwrap());
        assert!((ghz - m.cpu.freq_ghz.unwrap()).abs() < 0.005, "{ghz}");
        assert!(cpu.apps.iter().flatten().map(|a| a.load_pct).sum::<f64>() < 18.0);
        assert!(m.cpu_peak_c() > m.cpu.temp_c);

        let Detail::Storage(storage) = detail(Tile::Storage, &m) else {
            unreachable!()
        };
        for drive in &storage.drives {
            assert!(m.filesystems(&drive.name).count() > 0, "{}", drive.name);
        }
        let Detail::Memory(memory) = detail(Tile::Memory, &m) else {
            unreachable!()
        };
        let installed: u64 = memory.modules.iter().map(|module| module.size).sum();
        assert_eq!(installed, memory.used + memory.available);
        assert!(memory.apps.iter().map(|a| a.bytes).sum::<u64>() < memory.used);

        // The GPU in every state the demo can start in.
        let dgpu = |start: &str| {
            let mut m = model(false);
            start_gpu(&mut m, GpuStart::parse(start).unwrap());
            demo_dgpu(&m)
        };
        let Some(Dgpu::Awake {
            reading,
            can_sleep: true,
        }) = dgpu("hybrid")
        else {
            panic!("asleep");
        };
        assert_eq!(
            (reading.core_mhz, reading.load_pct),
            (Some(1410), Some(42.0))
        );
        assert_eq!(dgpu("igpu-only"), Some(Dgpu::Off));
        assert_eq!(dgpu("auto:asleep"), Some(Dgpu::Asleep));
        assert_eq!(dgpu("auto:in-use"), Some(Dgpu::Locked));
        assert!(matches!(dgpu("auto"), Some(Dgpu::Awake { .. })));
        assert!(matches!(
            dgpu("dgpu"),
            Some(Dgpu::Awake {
                can_sleep: false,
                ..
            })
        ));
    }

    #[test]
    fn starts_in_the_gpu_modes_asked_for() {
        use GpuMode::*;
        let parse = |value| GpuStart::parse(value).map(|s| (s.running, s.next, s.trouble));
        for (value, modes) in [
            ("dgpu", (Dgpu, Dgpu, None)),
            ("auto", (Auto, Auto, None)),
            ("dgpu:auto", (Dgpu, Auto, None)),
            ("dgpu:igpu-only", (Dgpu, IgpuOnly, None)),
            ("igpu-only:hybrid", (IgpuOnly, Hybrid, None)),
            ("dgpu:unconfirmed", (Dgpu, Dgpu, Some(Trouble::Unconfirmed))),
            (
                "hybrid:igpu-only:not-applied",
                (Hybrid, IgpuOnly, Some(Trouble::NotApplied)),
            ),
            (
                "hybrid:old-service",
                (Hybrid, Hybrid, Some(Trouble::OldService)),
            ),
            (
                "hybrid:no-module",
                (Hybrid, Hybrid, Some(Trouble::NoModule)),
            ),
        ] {
            assert_eq!(parse(value), Some(modes), "{value}");
            assert_eq!(GpuStart::parse(value).unwrap().lock, None, "{value}");
        }
        for wrong in [
            "",
            "dgpu:",
            ":dgpu",
            "unconfirmed",
            "dgpu:x",
            "asleep",
            "hybrid:asleep",
            "auto:asleep:in-use",
            "auto:asleep:dgpu",
            "dgpu:unconfirmed:not-applied",
        ] {
            assert_eq!(GpuStart::parse(wrong), None, "{wrong}");
        }
        for mode in GpuMode::ALL {
            let wire = serde_json::to_value(mode).unwrap();
            assert_eq!(wire.as_str().and_then(parse_gpu_mode), Some(mode));
        }
    }

    #[test]
    fn starts_in_every_state_of_the_charger_automations() {
        let start = |value: &str| {
            let mut m = model(false);
            assert!(
                value.split(':').all(|word| charger(&mut m, word)),
                "{value}"
            );
            m
        };
        let m = start("on:battery");
        assert_eq!(m.settings.thermal_mode, Some(ThermalMode::Quiet));
        let status = |m: &UiModel| m.adaptive.as_ref().unwrap().status.clone();
        assert_eq!(status(&m).unwrap().acted_on, Some(PowerSource::Battery));
        // Both off: unplugging changes neither.
        let m = start("battery");
        assert_eq!(m.settings.thermal_mode, Some(ThermalMode::Balanced));
        assert_eq!(status(&m), None);
        assert!(status(&start("on:picked")).unwrap().picked);
        assert_eq!(status(&start("on:not-running")), None);
        for word in [
            "custom",
            "unknown",
            "mirrored",
            "just-changed",
            "refused",
            "old-service",
        ] {
            start(&format!("on:{word}"));
        }
        for word in ["other-desktop", "not-installed"] {
            assert!(start(word).adaptive.unwrap().lock.is_some(), "{word}");
        }
        assert!(!charger(&mut model(false), "x"));
    }

    #[test]
    fn igpu_only_switches_the_dgpu_off_until_another_mode_runs() {
        let mut m = model(false);
        run_gpu_mode(&mut m, GpuMode::IgpuOnly);
        assert_eq!((m.gpu.power, m.gpu.temp_c), (DgpuPower::Off, None));
        assert_eq!(m.caps.gpu_overclock, None);
        assert_eq!(m.settings.gpu_overclock, None);
        // Nothing waits: the restart changes nothing.
        restart(&mut m);
        assert_eq!(m.settings.gpu_mode_active, Some(GpuMode::IgpuOnly));

        apply(&mut m, Command::SetGpuMode(GpuMode::Dgpu));
        restart(&mut m);
        assert_eq!(m.settings.gpu_mode_active, Some(GpuMode::Dgpu));
        assert_eq!(m.gpu.power, DgpuPower::Active);
        assert!(m.caps.gpu_overclock.is_some() && m.settings.gpu_overclock.is_some());
        assert!(m.caps.unavailable.is_empty());
        assert_eq!(m.settings.gpu_mode, Some(GpuMode::Dgpu));
    }

    /// Every state and reason of the lock service by its own name, as the service writes it.
    #[test]
    fn starts_in_every_state_of_hybrid_auto() {
        let start = |value: &str| {
            let start = GpuStart::parse(value).unwrap_or_else(|| panic!("{value}"));
            let mut m = model(false);
            start_gpu(&mut m, start);
            assert_eq!(m.settings.gpu_mode_active, Some(GpuMode::Auto), "{value}");
            m
        };
        for state in GpuAutoState::ALL {
            let m = start(&format!("auto:{}", state.code()));
            let status = m.settings.gpu_auto.unwrap();
            assert_eq!(status.state, state);
            assert_eq!(status.reason.is_some(), state == GpuAutoState::Failed);
            assert_eq!(status.holders.is_empty(), !state.is_locked(), "{state:?}");
            let plugged_in = state == GpuAutoState::PluggedIn;
            assert_eq!(m.power.ac_online, Some(plugged_in), "{state:?}");
        }
        for reason in GpuAutoReason::ALL {
            let m = start(&format!("auto:{}", reason.code()));
            let status = m.settings.gpu_auto.unwrap();
            assert_eq!(status.reason, Some(reason));
            assert!(!status.state.is_locked() || status.state == GpuAutoState::InUse);
        }
        let m = start("auto:not-running");
        assert_eq!(
            (m.settings.gpu_auto, m.power.ac_online),
            (None, Some(false))
        );
        // Together with a change that waits for the restart.
        let m = start("auto:dgpu:asleep");
        assert_eq!(m.settings.gpu_mode_pending, Some(GpuMode::Dgpu));
        assert_eq!(m.gpu.power, DgpuPower::Suspended);
    }

    #[test]
    fn hybrid_and_hybrid_auto_switch_at_once() {
        use GpuMode::*;
        let mut m = model(false);
        // Also while another change waits for the restart.
        apply(&mut m, Command::SetGpuMode(Dgpu));
        apply(&mut m, Command::SetGpuMode(Auto));
        let modes = |m: &UiModel| (m.settings.gpu_mode_active, m.settings.gpu_mode_pending);
        assert_eq!(modes(&m), (Some(Auto), None));
        assert!(m.settings.gpu_auto.is_some());
        // dGPU only waits; taking it back returns to Hybrid-Auto.
        apply(&mut m, Command::SetGpuMode(Dgpu));
        assert_eq!(modes(&m), (Some(Auto), Some(Dgpu)));
        apply(&mut m, Command::SetGpuMode(Auto));
        assert_eq!(modes(&m), (Some(Auto), None));
        apply(&mut m, Command::SetGpuMode(Hybrid));
        assert_eq!(modes(&m), (Some(Hybrid), None));
        assert_eq!(m.settings.gpu_auto, None);

        // From the other modes it waits like Hybrid does.
        for from in [IgpuOnly, Dgpu] {
            run_gpu_mode(&mut m, from);
            apply(&mut m, Command::SetGpuMode(Auto));
            assert_eq!(modes(&m), (Some(from), Some(Auto)));
            assert_eq!(m.settings.gpu_auto, None);
            restart(&mut m);
            assert_eq!(modes(&m), (Some(Auto), None));
            assert!(m.settings.gpu_auto.is_some());
        }

        // A lock service that does not run: choosing the mode again starts it.
        run_lock_service(&mut m, LockService::NotRunning);
        apply(&mut m, Command::SetGpuMode(Auto));
        assert_eq!(
            m.settings.gpu_auto.map(|s| s.state),
            Some(GpuAutoState::Asleep)
        );
    }
}
