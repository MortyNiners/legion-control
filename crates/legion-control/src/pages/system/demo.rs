//! Fixture data for `--demo`: the reference laptop (Legion 5 Pro 16ARH7H, 82RG) as read on it,
//! in a typical state (Performance, dGPU awake, plugged in) and with the one firmware update the
//! dashboard's shortcut announces. Values shown on other pages too are taken from there: battery
//! capacity and cycles from the Battery page's demo, fan speeds in the EC's 100 rpm steps
//! (2 900 / 3 100 rpm). With `LEGION_CONTROL_DEMO_SENSORS` the laptop is the other one that the
//! demo's model then holds, with what differs there.

use legion_control_core::{
    Capabilities, FirmwareFunction, FirmwareTest, FunctionResult, Generation, HandlerFact,
    InterfaceFacts, KernelCode, KernelFacts, KernelIndex, KeyResult, ManifestCode, MapSource,
    TableFacts, UnparsedBytes, Verdict,
    firmware_report::{self, FirmwareReport},
    fwtest::{catalogue, known},
    ids::SENSORS_MODULE,
    report::{self, Report as ModelReport},
};

use super::{
    fwupd::{self, Device, Release, Report, Status},
    hardware::{BatteryHw, Cpu, Gpu, GpuRole, HardwareInfo, Panel, Serial},
    sensors::{Channel, Chip, Kind, Reading, What},
};

use crate::data::{
    UiModel,
    demo::{SENSORS_BIOS, SENSORS_FIRMWARE},
};

const GIB: u64 = 1024 * 1024 * 1024;

/// What the daemon reports on the 82RG: the firmware features of the app's demo model, plus the
/// keyboard and charging rows the System page lists as detected; on the demo's other laptop what
/// its model holds.
pub fn capabilities(m: &UiModel) -> Capabilities {
    Capabilities {
        fn_lock: true,
        usb_charging: true,
        keyboard_backlight_max: Some(2),
        ..if m.sensors_here() {
            m.caps.clone()
        } else {
            crate::data::demo::model(false).caps
        }
    }
}

/// The laptop of the demo's model.
pub fn hardware(m: &UiModel) -> HardwareInfo {
    let mut hw = reference_hardware();
    if m.sensors_here() {
        hw.model = Some(m.device.model.clone());
        hw.machine_type.clone_from(&m.device.machine_type);
        hw.bios_version.clone_from(&m.device.bios);
        if let Some(cpu) = &mut hw.cpu {
            cpu.name = "AMD Ryzen 7 6800H with Radeon Graphics".into();
            cpu.max_mhz = Some(4785);
        }
        hw.gpus[0].name = "NVIDIA GeForce RTX 3060 Laptop GPU".into();
        if m.device.linux_before_7 {
            hw.kernel = Some("6.17.0-5-generic".into());
        }
        hw.module_loaded = false;
        hw.support.clone_from(&m.device.support);
    }
    hw
}

fn reference_hardware() -> HardwareInfo {
    HardwareInfo {
        vendor: Some("Lenovo".into()),
        model: Some("Legion 5 Pro 16ARH7H".into()),
        machine_type: Some("82RG".into()),
        serial: Serial::Readable("PF0DEMO1".into()),
        bios_version: Some("JUCN68WW".into()),
        bios_date: Some((2024, 12, 5)),
        bios_release: Some("1.68".into()),
        ec_release: Some("1.66".into()),
        cpu: Some(Cpu {
            name: "AMD Ryzen 9 6900HX with Radeon Graphics".into(),
            cores: Some(8),
            threads: Some(16),
            // What amd-pstate reports in cpuinfo_max_freq on the reference laptop; the page
            // shows the profile's stock boost instead.
            max_mhz: Some(5169),
        }),
        gpus: vec![
            Gpu {
                name: "NVIDIA GeForce RTX 3070 Ti Laptop GPU".into(),
                role: GpuRole::Discrete,
                driver: Some("nvidia".into()),
                runtime: Some("active".into()),
                drives_panel: false,
            },
            Gpu {
                name: "AMD Radeon 680M".into(),
                role: GpuRole::Integrated,
                driver: Some("amdgpu".into()),
                runtime: Some("active".into()),
                drives_panel: true,
            },
        ],
        memory_installed: Some(32 * GIB),
        memory_usable: Some((30.6 * GIB as f64) as u64),
        panel: Some(Panel {
            name: Some("BOE NE160QDM-NY1".into()),
            width: 2560,
            height: 1600,
            max_hz: Some(165),
            diagonal_in: Some(15.97),
            connector: "eDP".into(),
        }),
        battery: Some(BatteryHw {
            vendor: Some("BYD".into()),
            model: Some("L21B4PC0".into()),
            technology: Some("Li-poly".into()),
            // The Battery page's demo: 71.6 of 80 Wh, 214 cycles.
            design_wh: Some(80.0),
            full_wh: Some(71.6),
            cycles: Some(214),
        }),
        os: Some("Ubuntu 26.04.1 LTS".into()),
        kernel: Some("7.0.0-48-generic".into()),
        desktop: Some("GNOME".into()),
        session: Some("Wayland".into()),
        module_loaded: true,
        module_not_loaded: None,
        support: Some(legion_control_core::support::reference()),
    }
}

/// One updatable device as fwupd lists it. `numeric`: fwupd's bare-integer version format.
struct Fixture {
    name: &'static str,
    vendor: Option<&'static str>,
    summary: Option<&'static str>,
    version: &'static str,
    numeric: bool,
    flags: u64,
    icon: Option<&'static str>,
    plugin: &'static str,
    status: Status,
}

impl Fixture {
    /// `index` keeps ids distinct, as fwupd's are (there are two "UEFI Device Firmware").
    fn device(self, index: usize) -> Device {
        Device {
            id: format!("demo-{index}"),
            name: self.name.into(),
            vendor: self.vendor.map(Into::into),
            summary: self.summary.map(Into::into),
            version: Some(self.version.into()),
            numeric_version: self.numeric,
            flags: self.flags | fwupd::FLAG_UPDATABLE,
            icon: self.icon.map(Into::into),
            plugin: Some(self.plugin.into()),
            status: self.status,
        }
    }
}

/// The nine updatable devices fwupd 2.1.6 lists on the reference laptop, in fwupd's own
/// formats: the ESRT system firmware reports the bare integer 1883717736, shown as the DMI BIOS
/// version. The one release is the update the dashboard's shortcut announces; its version is in
/// the same raw format as the device's.
pub fn firmware() -> Report {
    let internal = fwupd::FLAG_INTERNAL;
    let reboot = fwupd::FLAG_NEEDS_REBOOT;
    let ac = fwupd::FLAG_REQUIRE_AC;
    let esrt = Some("UEFI System Resource Table device (updated via NVRAM)");
    let cert = Some("application-certificate");
    let microsoft = Some("Microsoft");
    let mut devices: Vec<Device> = [
        Fixture {
            name: "System Firmware",
            vendor: Some("Lenovo"),
            summary: esrt,
            version: "1883717736",
            numeric: true,
            flags: internal | ac | reboot,
            icon: Some("computer"),
            plugin: "uefi_capsule",
            status: Status::Available(vec![Release {
                version: "1883717744".into(),
                // 18 Nov 2026
                created: Some(1_794_960_000),
                summary: Some("Lenovo Legion 5 Pro 16ARH7H system firmware".into()),
            }]),
        },
        Fixture {
            name: "KEK CA",
            vendor: microsoft,
            summary: None,
            version: "2023",
            numeric: true,
            flags: internal | reboot,
            icon: cert,
            plugin: "uefi_kek",
            status: Status::NoReleases,
        },
        Fixture {
            name: "MZVL21T0HCLR-00BL2",
            vendor: Some("Samsung"),
            summary: Some("NVM Express solid state drive"),
            version: "CL1QGXA7",
            numeric: false,
            flags: internal | ac | reboot,
            icon: Some("drive-harddisk"),
            plugin: "nvme",
            status: Status::NoReleases,
        },
        Fixture {
            name: "Option ROM UEFI CA",
            vendor: microsoft,
            summary: None,
            version: "2023",
            numeric: true,
            flags: internal | reboot,
            icon: cert,
            plugin: "uefi_db",
            status: Status::NoReleases,
        },
        Fixture {
            name: "SBAT",
            vendor: None,
            summary: Some("Generation number based revocation mechanism"),
            version: "1.7.4",
            numeric: false,
            flags: reboot,
            icon: cert,
            plugin: "uefi_sbat",
            status: Status::NoReleases,
        },
        Fixture {
            name: "UEFI CA",
            vendor: microsoft,
            summary: None,
            version: "2023",
            numeric: true,
            flags: internal | reboot,
            icon: cert,
            plugin: "uefi_db",
            status: Status::UpToDate,
        },
        Fixture {
            name: "UEFI Device Firmware",
            vendor: None,
            summary: esrt,
            version: "0",
            numeric: true,
            flags: internal | ac | reboot,
            icon: None,
            plugin: "uefi_capsule",
            status: Status::NoReleases,
        },
        Fixture {
            name: "UEFI Device Firmware",
            vendor: None,
            summary: esrt,
            version: "2",
            numeric: true,
            flags: internal | ac | reboot,
            icon: None,
            plugin: "uefi_capsule",
            status: Status::NoReleases,
        },
        Fixture {
            name: "Windows UEFI CA",
            vendor: microsoft,
            summary: None,
            version: "2023",
            numeric: true,
            flags: internal | reboot,
            icon: cert,
            plugin: "uefi_db",
            status: Status::UpToDate,
        },
    ]
    .into_iter()
    .enumerate()
    .map(|(i, f)| f.device(i))
    .collect();
    fwupd::sort_devices(&mut devices);
    Report {
        daemon_version: Some("2.1.6".into()),
        devices,
        others: 11,
        // 8 Dec 2026
        metadata_time: Some(1_796_719_750),
    }
}

/// `label`: the driver's, empty where it gives none.
fn ch(kind: Kind, index: u32, label: &str, value: f64) -> Channel {
    Channel {
        kind,
        index,
        label: (!label.is_empty()).then(|| label.to_owned()),
        reading: Reading::Value(value),
        max: None,
        crit: None,
    }
}

fn chip(name: &str, node: &str, what: What, channels: Vec<Channel>) -> Chip {
    Chip {
        name: name.into(),
        node: node.into(),
        what,
        sleeping: false,
        channels,
    }
}

/// Readings consistent with the Dashboard's sample data (CPU 54 °C, GPU 61 °C; fan RPM in the
/// EC's 100 rpm steps). On the demo's other laptop the sensors module's device takes the place of our
/// full kernel module's, where it has readings.
pub fn sensors(m: &UiModel) -> Vec<Chip> {
    let mut chips = reference_sensors();
    if m.sensors_here() {
        chips.remove(0);
        if let Some(fans) = &m.firmware_fans {
            let temps = [(1, "EC CPU", m.ec_cpu_temp), (2, "EC GPU", m.gpu.temp_c)];
            let temps = temps
                .into_iter()
                .filter_map(|(index, label, value)| Some(ch(Kind::Temp, index, label, value?)));
            let fans = fans
                .iter()
                .filter_map(|fan| Some(ch(Kind::Fan, fan.number, "", f64::from(fan.rpm?))));
            let channels = temps.chain(fans).collect();
            chips.insert(0, chip(SENSORS_MODULE, "hwmon10", What::Nothing, channels));
        }
    }
    chips
}

fn reference_sensors() -> Vec<Chip> {
    let nvme = |label: &str, index: u32, v: f64| Channel {
        max: (index == 1).then_some(75.85),
        crit: (index == 1).then_some(86.85),
        ..ch(Kind::Temp, index, label, v)
    };
    vec![
        chip(
            "legion_control",
            "hwmon10",
            What::Nothing,
            vec![
                ch(Kind::Temp, 1, "EC CPU", 54.0),
                ch(Kind::Temp, 2, "EC GPU", 61.0),
                ch(Kind::Fan, 1, "", 2900.0),
                ch(Kind::Fan, 2, "", 3100.0),
            ],
        ),
        chip(
            "k10temp",
            "hwmon4",
            What::Nothing,
            vec![ch(Kind::Temp, 1, "Tctl", 54.6)],
        ),
        chip(
            "amdgpu",
            "hwmon9",
            What::IntegratedGpu,
            vec![
                ch(Kind::Temp, 1, "edge", 47.0),
                ch(Kind::Power, 1, "PPT", 12.4),
                ch(Kind::Volt, 0, "vddgfx", 1.143),
                ch(Kind::Freq, 1, "sclk", 1600.0),
            ],
        ),
        chip(
            "nvme",
            "hwmon3",
            What::Model("SAMSUNG MZVL21T0HCLR-00BL2".into()),
            vec![
                nvme("Composite", 1, 41.9),
                nvme("Sensor 1", 2, 41.9),
                nvme("Sensor 2", 3, 44.9),
            ],
        ),
        chip(
            "acpitz",
            "hwmon1",
            What::Nothing,
            vec![ch(Kind::Temp, 1, "", 52.0)],
        ),
        chip(
            "spd5118",
            "hwmon6",
            What::Slot(1),
            vec![ch(Kind::Temp, 1, "", 43.3)],
        ),
        chip(
            "spd5118",
            "hwmon7",
            What::Slot(2),
            vec![ch(Kind::Temp, 1, "", 42.8)],
        ),
        chip(
            "mt7921_phy0",
            "hwmon8",
            What::Nothing,
            vec![ch(Kind::Temp, 1, "", 49.0)],
        ),
        chip(
            "BAT0",
            "hwmon2",
            What::Nothing,
            vec![ch(Kind::Power, 1, "", 41.0), ch(Kind::Volt, 0, "", 17.39)],
        ),
    ]
}

/// The model report of the reference laptop for `--demo`, in the shape the real one has: the
/// values of the fake laptop `82rg` (`crates/legion-control-core/tests/models/82rg.txt`), our
/// kernel module's WMI device and GameZone's, and nothing that was not published.
pub fn model_report(ctx: report::Context) -> ModelReport {
    let text = |s: &str| Some(s.to_owned());
    let words = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    let wmi = |guid: &str, driver: Option<&str>| report::Wmi {
        guid: guid.into(),
        object_id: None,
        notify_id: None,
        instances: Some(report::Number::Value(1)),
        driver: driver.map(str::to_owned),
    };
    let choices = words("low-power balanced performance custom");
    ModelReport {
        format: report::FORMAT,
        machine: report::Machine {
            vendor: text("LENOVO"),
            machine_type: text("82RG"),
            name: text("Legion 5 Pro 16ARH7H"),
            bios: text("JUCN68WW"),
            ec: text("1.66"),
        },
        cpu: text("AMD Ryzen 9 6900HX with Radeon Graphics"),
        gpus: vec![
            report::Gpu {
                address: "01:00.0".into(),
                id: "10de:24e0".into(),
                subsystem: None,
                kind: "discrete",
                driver: text("nvidia"),
            },
            report::Gpu {
                address: "34:00.0".into(),
                id: "1002:1681".into(),
                subsystem: None,
                kind: "integrated",
                driver: text("amdgpu"),
            },
        ],
        keyboard: Vec::new(),
        system: report::System {
            distribution: text("ubuntu"),
            version: text("26.04"),
            kernel: text("7.0.0"),
            flavour: text("generic"),
            modules: vec![
                "legion_control_wmi",
                "ideapad_laptop",
                "lenovo_wmi_gamezone",
                "nvidia",
                "amdgpu",
            ],
            app: ctx.app_version,
            service: ctx.service_version,
        },
        wmi: vec![
            wmi("887B54E3-DDDC-4B2C-8B88-68A26A8835D0", None),
            wmi(
                "92549549-4BDE-4F06-AC04-CE8BF898DBAA",
                Some("legion_control_wmi"),
            ),
        ],
        acpi_tables: Default::default(),
        interfaces: report::Interfaces {
            platform_profile: Some(choices.clone()),
            profile_handlers: vec![report::Handler {
                name: text("lenovo-wmi-gamezone"),
                choices: Some(choices),
            }],
            ideapad: vec!["fan_mode", "fn_lock", "usb_charging"],
            battery: Some(report::Battery {
                name: "BAT0".into(),
                files: vec![
                    "charge_types",
                    "cycle_count",
                    "energy_full",
                    "energy_full_design",
                ],
                charge_types_writable: Some(true),
            }),
            leds: [(
                "platform::kbd_backlight".to_owned(),
                Some(report::Number::Value(2)),
            )]
            .into_iter()
            .collect(),
            fans: vec![report::Chip {
                chip: "legion_control",
                files: words("fan1_input fan1_label fan2_input fan2_label"),
            }],
            firmware_attributes: Default::default(),
            lenovo_legion_linux: None,
        },
        support: report::SupportPart {
            status: "verified",
            case: "verified",
            unavailable: Vec::new(),
        },
    }
}

/// The firmware test of the reference laptop for `--demo`: the verdict of every function as the
/// test gives it on the 82RG, and its keys that the known table lists, with the known table's
/// hashes and ids. No other value of its tables: the facts of the keys stay empty. On the demo's
/// other laptop, whose firmware has the same functions, with what the sensors module would say; with
/// another BIOS than the one it knows, other code for the fans.
pub fn firmware_test(m: &UiModel) -> FirmwareTest {
    let mut test = reference_firmware_test();
    if m.sensors_here() {
        let known = m.device.bios.as_deref() == Some(SENSORS_BIOS);
        let code = |ours| match (ours, known) {
            (true, true) => KernelCode::Ok,
            (true, false) => KernelCode::Digest,
            (false, _) => KernelCode::NoGuid,
        };
        test.kernel = Some(KernelFacts {
            index: KernelIndex::Whole,
            codes: known::KERNEL
                .iter()
                .map(|manifest| ManifestCode {
                    id: manifest.id.to_owned(),
                    code: code(manifest.id == SENSORS_FIRMWARE),
                })
                .collect(),
            handlers: Vec::new(),
        });
        if !known {
            test.functions[0].verdict = Verdict::Different;
            test.functions[0].implementation = None;
            test.keys.retain(|key| !key.key.starts_with("FAN.7."));
        }
    }
    test
}

fn reference_firmware_test() -> FirmwareTest {
    use FirmwareFunction as F;
    use Verdict as V;
    let function = |function, verdict, generation, implementation: Option<&str>| FunctionResult {
        function,
        verdict,
        generation,
        implementation: implementation.map(str::to_owned),
    };
    let (g0, g1) = (Some(Generation::G0), Some(Generation::G1));
    let functions = vec![
        function(F::FanRpm, V::Recognised, g1, Some("g1-fan-a")),
        function(F::EcTemp, V::Recognised, g1, Some("g1-temp-a")),
        function(F::ModeReadout, V::Different, g0, None),
        function(F::AdapterReadout, V::Similar, g0, None),
        function(F::FanCurve, V::Different, g1, None),
        function(F::FanMax, V::Similar, g1, None),
        function(F::Overdrive, V::KnownAvoid, g0, Some("io-write-c")),
        function(F::SuperKeyLock, V::Similar, g0, None),
        function(F::TouchpadLock, V::Similar, g0, None),
        function(F::CustomLimits, V::Different, g1, None),
        function(F::GpuLimits, V::Different, g1, None),
        function(F::Mux, V::Different, g0, None),
        function(F::OcTable, V::Similar, g0, None),
        function(F::IgpuOnly, V::NotApplicable, None, None),
        function(F::HybridAuto, V::NotApplicable, None, None),
    ];
    let known = [
        ("FAN.7.0", "g1-fan-a", V::Recognised),
        ("FAN.7.1", "g1-fan-a", V::Recognised),
        ("FAN.8.3", "g1-temp-a", V::Recognised),
        ("FAN.8.4", "g1-temp-a", V::Recognised),
        ("GZ.42", "gz-mux-set-d", V::KnownAvoid),
        ("GZ.50", "io-write-c", V::KnownAvoid),
        ("GZ.64", "never-called-d", V::KnownAvoid),
    ];
    let keys = known
        .into_iter()
        .filter_map(|(key, implementation, verdict)| {
            let row = known::KNOWN
                .iter()
                .find(|row| row.key.to_string() == key && row.implementation == implementation)?;
            Some(KeyResult {
                key: key.to_owned(),
                verdict,
                path: Some(row.path.to_owned()),
                implementation: Some(implementation.to_owned()),
                ..KeyResult::default()
            })
        })
        .collect();
    let interface = |guid: &str| InterfaceFacts {
        guid: guid.to_owned(),
        source: MapSource::Live,
        handler: HandlerFact::Found,
        ..InterfaceFacts::default()
    };
    FirmwareTest {
        engine: known::ENGINE,
        tables: TableFacts {
            count: 27,
            dynamic: 0,
            unreadable: 0,
            unparsed_bytes: UnparsedBytes::None,
        },
        interfaces: vec![
            interface(catalogue::GZ.guid),
            interface(catalogue::FAN.guid),
        ],
        functions,
        keys,
        mirrored_fans: false,
        kernel: None,
    }
}

/// The firmware-test report of the reference laptop for `--demo`: its model report with
/// [`firmware_test`].
pub fn firmware_report(ctx: firmware_report::Context) -> FirmwareReport {
    let model = model_report(ctx.model.clone());
    firmware_report::with_model(model, &ctx)
}
