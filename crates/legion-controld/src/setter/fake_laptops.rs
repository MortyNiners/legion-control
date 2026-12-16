//! Every thermal-mode request, from every mode, on every fake laptop (the core's `tests/models/`):
//! Extreme's name is never written, `custom` only by the
//! Custom entry where it is offered, `balanced-performance` never to a legacy file that another
//! module shares, and nothing at all while the GameZone driver's list cannot be read. And every
//! other setter on every fake laptop: refused, without a write, where the support list does not
//! allow it (`legion_control_core::support`).

use std::fs;
use std::path::PathBuf;

use legion_control_core::fake::Model;
use legion_control_core::profiles::{BALANCED_PERFORMANCE, CUSTOM, MAX_POWER, Profiles};
use legion_control_core::support::{self, GpuControl};
use legion_control_core::{ControlError, FanCurve, GpuOverclock, ThermalMode, paths};
use tempfile::TempDir;

use super::testing::{fake_laptop, hw, put};
use super::{Hw, Outcome, Request, Target, Write, apply, execute, plan, written};

/// Every request a client can make that ends in a thermal-mode write.
const REQUESTS: [&str; 6] = [
    "quiet",
    "balanced",
    "performance",
    "custom",
    "follow:performance:quiet",
    "follow:custom:quiet",
];

struct Laptop {
    _dir: TempDir,
    hw: Hw,
}

impl Laptop {
    fn new(model: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let hw = hw(fake_laptop(model, &dir.path().join("sys")), dir.path());
        written::take();
        Self { _dir: dir, hw }
    }

    fn profiles(&self) -> Profiles {
        self.hw.sysfs.profiles()
    }

    /// The firmware runs the mode of this name (Fn+Q, another tool, a boot).
    fn runs(&self, name: &str) {
        fs::write(self.profiles().read_path(), format!("{name}\n")).unwrap();
        written::take();
    }

    /// Plays the firmware of our kernel module, which reports Custom once it is selected: set
    /// before a Custom entry, so it succeeds at once.
    fn firmware_takes_custom(&self) {
        if self.hw.caps.fan_sensors {
            for (attr, value) in [
                (paths::THERMAL_MODE_SELECTED, "255"),
                (paths::THERMAL_MODE_EFFECTIVE, "3"),
            ] {
                put(
                    &self.hw.sysfs,
                    &format!("{}/{attr}", paths::LCW_WMI_DIR),
                    value,
                );
            }
            written::take();
        }
    }

    fn request(&self, request: &str) -> Result<Outcome, ControlError> {
        let request = match request.strip_prefix("follow:") {
            Some(modes) => {
                let (plugged_in, on_battery) = modes.split_once(':').unwrap();
                Request::power_source_modes(true, plugged_in, on_battery)?
            }
            None => Request::thermal_mode(request)?,
        };
        execute(&self.hw, &request)
    }

    /// The writes to a platform-profile file since the last call: (file, name).
    fn profile_writes(&self) -> Vec<(PathBuf, String)> {
        let legacy = self.hw.sysfs.platform_profile_path();
        let class = self.hw.sysfs.path(paths::PLATFORM_PROFILE_CLASS);
        written::take()
            .into_iter()
            .filter(|(path, _)| *path == legacy || path.starts_with(&class))
            .collect()
    }

    /// A platform-profile handler other than GameZone that is not AMD's PMF.
    fn shares_the_legacy_file(&self) -> bool {
        let class = self.hw.sysfs.path(paths::PLATFORM_PROFILE_CLASS);
        fs::read_dir(class)
            .into_iter()
            .flatten()
            .flatten()
            .any(|dir| {
                let name = fs::read_to_string(dir.path().join("name")).unwrap_or_default();
                !matches!(name.trim(), "lenovo-wmi-gamezone" | "amd-pmf")
            })
    }

    /// The GameZone handler's own files, as absolute paths of the tree.
    fn gamezone(&self, file: &str) -> Option<String> {
        let class = self.hw.sysfs.path(paths::PLATFORM_PROFILE_CLASS);
        let mut dirs: Vec<_> = fs::read_dir(class).ok()?.flatten().collect();
        dirs.sort_by_key(|dir| dir.file_name());
        dirs.into_iter().find_map(|dir| {
            let name = fs::read_to_string(dir.path().join("name")).ok()?;
            (name.trim() == paths::GAMEZONE_PROFILE_HANDLER).then(|| {
                format!(
                    "{}/{}/{file}",
                    paths::PLATFORM_PROFILE_CLASS,
                    dir.file_name().to_string_lossy()
                )
            })
        })
    }
}

/// The mode a request ends in when it succeeds (on the charger, which every tree but two is on).
fn wanted(request: &str) -> ThermalMode {
    match request {
        "quiet" => ThermalMode::Quiet,
        "balanced" => ThermalMode::Balanced,
        "performance" | "follow:performance:quiet" => ThermalMode::Performance,
        _ => ThermalMode::Custom,
    }
}

#[test]
fn extreme_is_never_written_whatever_is_asked_from_whatever_mode() {
    let mut cases = 0;
    for model in Model::names() {
        let probe = Laptop::new(&model);
        let profiles = probe.profiles();
        // Every name the kernel lists, Extreme's among them; none where there is no list.
        let starts: Vec<Option<String>> = match profiles.listed() {
            [] => vec![None],
            listed => listed.iter().cloned().map(Some).collect(),
        };
        drop(probe);
        for start in &starts {
            for request in REQUESTS {
                let laptop = Laptop::new(&model);
                if let Some(start) = start {
                    laptop.runs(start);
                }
                let custom = wanted(request) == ThermalMode::Custom;
                if custom {
                    laptop.firmware_takes_custom();
                }
                let case = format!("{model}: {start:?} -> {request}");
                let caps = laptop.hw.caps.clone();
                let on_battery = laptop.hw.sysfs.power_source()
                    == Some(legion_control_core::PowerSource::Battery);
                let result = laptop.request(request);
                let writes = laptop.profile_writes();
                let legacy = laptop.hw.sysfs.platform_profile_path();
                for (path, name) in &writes {
                    assert!(
                        !profiles.is_extreme(name) && name != MAX_POWER,
                        "{case}: Extreme's name {name:?} written to {}",
                        path.display()
                    );
                    assert!(
                        name != CUSTOM || (custom && caps.thermal_modes.contains(&wanted(request))),
                        "{case}: `custom` written"
                    );
                    assert!(
                        !(name == BALANCED_PERFORMANCE
                            && *path == legacy
                            && laptop.shares_the_legacy_file()),
                        "{case}: balanced-performance written to the shared legacy file"
                    );
                }
                // The mode for the power source, when the request follows the charger.
                let target = match request {
                    "follow:performance:quiet" | "follow:custom:quiet" if on_battery => {
                        ThermalMode::Quiet
                    }
                    request => wanted(request),
                };
                let offered = caps.thermal_modes.contains(&wanted(request))
                    && caps.thermal_modes.contains(&target);
                if offered {
                    assert!(
                        matches!(result, Ok(Outcome::Written | Outcome::Unchanged)),
                        "{case}: {result:?}"
                    );
                    assert_eq!(laptop.hw.sysfs.thermal_mode(), Some(target), "{case}");
                } else {
                    assert!(result.is_err(), "{case}: {result:?}");
                    assert!(writes.is_empty(), "{case}: {writes:?}");
                }
                cases += 1;
            }
        }
    }
    assert!(cases > 250, "{cases}");
}

#[test]
fn an_unreadable_gamezone_list_stops_every_write() {
    for model in Model::names() {
        // Unreadable after the start (capabilities found the modes), and from the start; its
        // list, or the name that says it is GameZone.
        for (from_start, file) in [
            (false, "choices"),
            (true, "choices"),
            (false, "name"),
            (true, "name"),
        ] {
            let laptop = Laptop::new(&model);
            let Some(lost) = laptop.gamezone(file) else {
                continue;
            };
            let sysfs = laptop.hw.sysfs.clone();
            let unreadable = || {
                let path = sysfs.path(&lost);
                fs::remove_file(&path).unwrap();
                fs::create_dir(&path).unwrap();
            };
            let laptop = if from_start {
                unreadable();
                let dir = laptop._dir;
                let hw = hw(sysfs.clone(), dir.path());
                assert!(hw.caps.thermal_modes.is_empty(), "{model}");
                Laptop { _dir: dir, hw }
            } else {
                unreadable();
                laptop
            };
            for request in REQUESTS {
                laptop.firmware_takes_custom();
                let result = laptop.request(request);
                assert!(result.is_err(), "{model} {file} {request}: {result:?}");
                let writes = laptop.profile_writes();
                assert!(writes.is_empty(), "{model} {file} {request}: {writes:?}");
            }
        }
    }
}

/// Where each name goes: the legacy file reaches every handler, GameZone's own file only it.
#[test]
fn each_name_goes_to_its_file() {
    let legacy = paths::PLATFORM_PROFILE.to_owned();
    for (model, start, request, expected) in [
        // Linux 6.17: one handler, the legacy file takes every name.
        (
            "83ky-linux-6.17",
            "low-power",
            "performance",
            vec![(&legacy, "balanced"), (&legacy, "balanced-performance")],
        ),
        // Leaving Extreme.
        (
            "83ky-linux-6.17",
            "performance",
            "performance",
            vec![(&legacy, "balanced-performance")],
        ),
        // A second handler hides balanced-performance from the legacy list.
        (
            "two-handlers-6.18",
            "balanced",
            "performance",
            vec![(&"own".to_owned(), "balanced-performance")],
        ),
        (
            "two-handlers-6.18",
            "balanced",
            "quiet",
            vec![(&legacy, "low-power")],
        ),
        // For LenovoLegionLinux 0.0.20 the name is Custom: only GameZone's own file. And the
        // legacy list has no low-power at all.
        (
            "lll-0.0.20-6.18",
            "low-power",
            "performance",
            vec![
                (&legacy, "balanced"),
                (&"own".to_owned(), "balanced-performance"),
            ],
        ),
        (
            "lll-0.0.20-6.18",
            "balanced",
            "quiet",
            vec![(&"own".to_owned(), "low-power")],
        ),
        // Linux 6.19 and later: Performance is performance again.
        (
            "82wm-linux-7.3",
            "max-power",
            "performance",
            vec![(&legacy, "performance")],
        ),
        (
            "82rg",
            "custom",
            "quiet",
            vec![(&legacy, "balanced"), (&legacy, "low-power")],
        ),
    ] {
        let laptop = Laptop::new(model);
        laptop.runs(start);
        let own = laptop.gamezone("profile").unwrap();
        let result = laptop.request(request);
        assert_eq!(result, Ok(Outcome::Written), "{model} {start} -> {request}");
        let expected: Vec<(PathBuf, String)> = expected
            .into_iter()
            .map(|(file, name)| {
                let file = if file == "own" { &own } else { file };
                (laptop.hw.sysfs.path(file), name.to_owned())
            })
            .collect();
        assert_eq!(
            laptop.profile_writes(),
            expected,
            "{model} {start} -> {request}"
        );
    }
}

#[test]
fn custom_is_entered_only_where_it_is_offered() {
    let laptop = Laptop::new("82rg");
    laptop.runs("low-power");
    laptop.firmware_takes_custom();
    assert_eq!(laptop.request("custom"), Ok(Outcome::Written));
    let own = laptop.hw.sysfs.path(&laptop.gamezone("profile").unwrap());
    let legacy = laptop.hw.sysfs.platform_profile_path();
    assert_eq!(
        laptop.profile_writes(),
        [
            (legacy.clone(), "balanced".to_owned()),
            (legacy, "performance".to_owned()),
            (own, "custom".to_owned()),
        ]
    );
    // Where its owner tested Custom through lenovo-wmi-other: GameZone's own file, then the CPU
    // limits in their order, each its firmware's default; on Linux 6.17 to 7.1 three of them, and
    // Performance is balanced-performance.
    for (model, start, steps, limits) in [
        (
            "mainline-tested",
            "low-power",
            &["balanced", "performance"][..],
            &["ppt_pl1_spl", "ppt_pl2_sppt", "ppt_pl3_fppt", "cpu_temp"][..],
        ),
        (
            "mainline-tested-6.17",
            "low-power",
            &["balanced", "balanced-performance"][..],
            &["ppt_pl1_spl", "ppt_pl2_sppt", "ppt_pl3_fppt"][..],
        ),
    ] {
        let laptop = Laptop::new(model);
        laptop.runs(start);
        assert_eq!(laptop.request("custom"), Ok(Outcome::Written), "{model}");
        let own = laptop.hw.sysfs.path(&laptop.gamezone("profile").unwrap());
        let legacy = laptop.hw.sysfs.platform_profile_path();
        let class = laptop.hw.sysfs.path(paths::FIRMWARE_ATTRIBUTES_CLASS);
        let mut expected: Vec<PathBuf> = steps.iter().map(|_| legacy.clone()).collect();
        expected.push(own);
        expected.extend(limits.iter().map(|name| {
            class.join(format!(
                "lenovo-wmi-other-0/attributes/{name}/current_value"
            ))
        }));
        let files: Vec<PathBuf> = written::take().into_iter().map(|(file, _)| file).collect();
        assert_eq!(files, expected, "{model}");
        assert_eq!(
            laptop.hw.sysfs.thermal_mode(),
            Some(ThermalMode::Custom),
            "{model}"
        );
    }
    // GameZone lists custom on every kernel, but without our kernel module it is not offered,
    // nor on the reference laptop with another BIOS or graphics card, or its GPU gone (the
    // firmware would take it at once there), nor on the untested twin of mainline-tested, whose
    // lenovo-wmi-other has the same limits.
    for model in [
        "83ky-linux-6.17",
        "82wm-linux-7.3",
        "83f5-linux-7.2",
        "loq-bat1",
        "82rg-other-bios",
        "82rg-rtx3060",
        "82rg-gpu-missing",
    ] {
        let laptop = Laptop::new(model);
        laptop.firmware_takes_custom();
        let result = laptop.request("custom");
        assert!(
            matches!(result, Err(ControlError::NotSupported(_))),
            "{model}: {result:?}"
        );
        assert!(laptop.profile_writes().is_empty(), "{model}");
    }
}

#[test]
fn the_second_lock_refuses_what_plan_would_never_give() {
    for (model, forged) in [
        ("83ky-linux-6.17", "performance"),
        ("two-handlers-6.18", "performance"),
        ("lll-0.0.20-6.18", "performance"),
        ("82wm-linux-7.3", "max-power"),
        ("83f5", "max-power"),
        ("82rg", "custom"),
        ("82rg", "cool"),
        ("loq-bat1", "balanced-performance"),
    ] {
        let laptop = Laptop::new(model);
        laptop.runs("balanced");
        let write = Write {
            target: Target::PlatformProfile,
            value: forged.into(),
        };
        let result = apply(&laptop.hw.sysfs, &write);
        assert!(
            matches!(result, Err(ControlError::NotSupported(_))),
            "{model} {forged}: {result:?}"
        );
        assert!(laptop.profile_writes().is_empty(), "{model} {forged}");
    }
    // A plan made before the GameZone list became unreadable is not carried out.
    let laptop = Laptop::new("83ky-linux-6.17");
    let write = plan(
        &Request::thermal_mode("quiet").unwrap(),
        &laptop.hw.caps,
        &laptop.hw.sysfs,
    )
    .unwrap();
    assert_eq!(write.value, "low-power");
    let choices = laptop.hw.sysfs.path(&laptop.gamezone("choices").unwrap());
    fs::remove_file(&choices).unwrap();
    fs::create_dir(&choices).unwrap();
    assert!(apply(&laptop.hw.sysfs, &write).is_err());
    assert!(laptop.profile_writes().is_empty());
}

/// Every setter but the thermal modes, on every fake laptop, and on the reference laptop's files
/// under another machine type (our module bound with `force=1`): an untested one, and one of the
/// mainline list (`fake-mainline`), where everything that needs our module is refused too.
#[test]
fn every_setter_is_refused_where_the_support_list_does_not_allow_it() {
    let curve = FanCurve {
        mode: 2,
        levels: [2, 3, 4, 5, 6, 7, 8, 9, 9, 9],
    };
    let listed = legion_control_core::fake::MAINLINE_MACHINE_TYPE;
    let models = Model::names()
        .into_iter()
        .chain(["82rg as 82WM".to_owned(), format!("82rg as {listed}")]);
    let mut refused = 0;
    for model in models {
        let laptop = match model.split_once(" as ") {
            Some((base, machine_type)) => {
                let laptop = Laptop::new(base);
                put(
                    &laptop.hw.sysfs,
                    paths::DMI_PRODUCT_NAME,
                    &format!("{machine_type}\n"),
                );
                Laptop {
                    hw: hw(laptop.hw.sysfs.clone(), laptop._dir.path()),
                    _dir: laptop._dir,
                }
            }
            None => Laptop::new(&model),
        };
        let support = support::of(&laptop.hw.sysfs);
        if model.ends_with(listed) {
            assert!(support.mainline_tested() && !support.module, "{model}");
        }
        let caps = laptop.hw.caps.clone();
        let module_files = laptop.hw.sysfs.lcw_path(paths::GPU_MUX).exists();
        // No GPU mode while the LenovoLegionLinux module is bound (it can move the MUX too).
        let gpu = match support.lll_refusal() {
            Some(_) => GpuControl::None,
            None => support.gpu_control,
        };
        // (request, allowed, sure to succeed where allowed)
        let requests = [
            (
                Request::BatteryMode("conservation".into()),
                !caps.battery_modes.is_empty(),
                true,
            ),
            (Request::FnLock(true), caps.fn_lock, true),
            (Request::UsbCharging(true), caps.usb_charging, true),
            (
                Request::KeyboardBacklight(1),
                caps.keyboard_backlight_max.is_some(),
                true,
            ),
            (
                Request::WinKeyLock(true),
                support.module && module_files,
                true,
            ),
            (
                Request::TouchpadLock(false),
                support.module && module_files,
                true,
            ),
            (
                Request::PanelOverdrive(false),
                support.module && module_files,
                true,
            ),
            (
                Request::FanFullSpeed(true),
                support.module && module_files,
                true,
            ),
            (
                Request::FanCurve(curve),
                support.custom && module_files,
                true,
            ),
            // Our module's Custom, or Custom through lenovo-wmi-other (a machine type of the
            // mainline list).
            (
                Request::CustomLimit("cpu-long-term".into(), 50),
                (support.custom && module_files) || caps.mainline_custom,
                true,
            ),
            // Without the MUX (a machine type of the mainline list): Hybrid, Hybrid-Auto and iGPU
            // only, never dGPU only.
            (
                Request::GpuMode("hybrid".into()),
                (gpu != GpuControl::None && module_files) || gpu == GpuControl::WithoutMux,
                true,
            ),
            (
                Request::GpuMode("dgpu".into()),
                gpu == GpuControl::Full && module_files,
                true,
            ),
            (
                Request::GpuMode("auto".into()),
                (gpu == GpuControl::Full && module_files) || gpu == GpuControl::WithoutMux,
                false,
            ),
            (
                Request::GpuMode("igpu-only".into()),
                (gpu == GpuControl::Full && module_files) || gpu == GpuControl::WithoutMux,
                false,
            ),
            // NVML is never loaded in the tests: refused everywhere, and here it is enough that
            // the capabilities offer it only on the full GPU control.
            (
                Request::GpuOverclock(GpuOverclock {
                    enabled: true,
                    core_mhz: 100,
                    memory_mhz: 200,
                }),
                false,
                false,
            ),
        ];
        assert_eq!(
            caps.gpu_overclock.is_some(),
            support.gpu_control == GpuControl::Full && module_files,
            "{model}"
        );
        for (request, allowed, succeeds) in requests {
            let case = format!("{model}: {request:?}");
            written::take();
            let result = execute(&laptop.hw, &request);
            let writes = written::take();
            if allowed {
                if succeeds {
                    assert!(result.is_ok(), "{case}: {result:?}");
                }
            } else {
                assert!(
                    matches!(result, Err(ControlError::NotSupported(_))),
                    "{case}: {result:?}"
                );
                assert_eq!(writes, [], "{case}");
                refused += 1;
            }
        }
    }
    assert!(refused > 100, "{refused}");
}
