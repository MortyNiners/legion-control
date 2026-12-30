//! What the panel of a tile says, as plain data: columns of label/value lines. A value that the
//! machine does not have leaves its line out; a list whose length changes keeps its height.

use std::borrow::Cow;

use legion_control_core::{DgpuPower, read};

use super::strings as s;
use crate::{
    data::{
        UiModel,
        details::{
            AppCpu, Core, CpuDetail, Detail, Dgpu, DgpuReading, Drive, FansDetail, GpuDetail, Igpu,
            MemoryDetail, PowerDetail, StorageDetail, TOP_APPS, Usage,
        },
        firmware_fans::FirmwareFan,
    },
    i18n::verbatim,
    pages::dashboard::{DISK_FULL, GB, GIB},
    strings as app,
    widgets::meter::MeterTone,
};

/// How a section shares the panel: `flex: <grow> 1 <basis>px`, its lines in columns of at least
/// `column` px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shape {
    pub basis: i32,
    pub grow: f32,
    pub column: i32,
}

const fn shape(basis: i32, grow: f32, column: i32) -> Shape {
    Shape {
        basis,
        grow,
        column,
    }
}

/// Short labels with short values: three sections fit beside each other at the window's first size.
const SLIM: Shape = shape(220, 1.0, 200);
const CORES: Shape = shape(430, 2.0, 200);
const WIDE: Shape = shape(300, 1.0, 270);
/// A few lines that belong below each other, such as bars to compare.
const STACK: Shape = shape(280, 1.0, 600);

/// A part of a panel. One without lines and note is not shown, but keeps its place.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub shape: Shape,
    pub title: String,
    /// The title is a name, such as a drive's: it is cut rather than wrapped.
    pub named: bool,
    /// Beside the title.
    pub caption: String,
    pub lines: Vec<Line>,
    /// A sentence below the lines, or in their place.
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub label: String,
    pub value: String,
    /// Bars between label and value, each 0 to 1.
    pub bars: Vec<f64>,
    /// Something to look at: warning colour.
    pub warn: bool,
    /// The label is a name, such as an app's: it is cut rather than wrapped.
    pub name: bool,
    pub tip: Cow<'static, str>,
}

impl Section {
    fn new(shape: Shape, title: &str) -> Self {
        Self {
            shape,
            title: title.to_owned(),
            ..Self::default()
        }
    }

    /// Titled by its own name, with what it is beside it.
    fn named(shape: Shape, name: Option<&str>, kind: &str) -> Self {
        match name {
            Some(name) => Self {
                named: true,
                ..Self::new(shape, name).caption(kind)
            },
            None => Self::new(shape, kind),
        }
    }

    fn caption(self, caption: impl Into<String>) -> Self {
        Self {
            caption: caption.into(),
            ..self
        }
    }

    fn note(self, note: impl Into<String>) -> Self {
        Self {
            note: note.into(),
            ..self
        }
    }

    fn lines(mut self, lines: impl IntoIterator<Item = Option<Line>>) -> Self {
        self.lines.extend(lines.into_iter().flatten());
        self
    }

    /// An app list: always as tall as a full one.
    fn apps(self, apps: impl IntoIterator<Item = Line>) -> Self {
        let blank = std::iter::repeat_with(Line::default);
        self.lines(apps.into_iter().chain(blank).take(TOP_APPS).map(Some))
    }

    fn reading(self, r: &DgpuReading) -> Self {
        let power = r.power_w.map(|w| s::power_of(w, r.power_limit_w));
        let temperature = r.temp_c.map(|c| s::temperature_of(c, r.temp_limit_c));
        self.lines([
            load(r.load_pct),
            usage(s::VIDEO_MEMORY(), r.memory),
            line(s::PACKAGE_POWER(), power),
            line(s::TEMPERATURE(), temperature),
            line(s::CORE_CLOCK(), r.core_mhz.map(app::mhz)),
            line(s::MEMORY_CLOCK(), r.memory_mhz.map(app::mhz)),
            line(s::HELD_BACK(), Some(s::held_back(r.held_back)))
                .map(|l| l.tip(s::HELD_BACK_TIP())),
        ])
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.note.is_empty()
    }
}

impl Line {
    fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            ..Self::default()
        }
    }

    fn bar(self, fraction: f64) -> Self {
        Self {
            bars: vec![fraction],
            ..self
        }
    }

    fn tip(self, tip: impl Into<Cow<'static, str>>) -> Self {
        Self {
            tip: tip.into(),
            ..self
        }
    }

    fn named(label: &str, value: impl Into<String>) -> Self {
        Self {
            name: true,
            ..Self::new(label, value)
        }
    }

    pub fn is_blank(&self) -> bool {
        self.label.is_empty()
    }

    pub fn tone(&self) -> MeterTone {
        if self.warn {
            MeterTone::Warning
        } else {
            MeterTone::Info
        }
    }
}

fn line(label: &str, value: Option<impl Into<String>>) -> Option<Line> {
    Some(Line::new(label, value?))
}

fn part(of: f64, total: f64) -> f64 {
    of / total.max(f64::EPSILON)
}

fn load(percent: Option<f64>) -> Option<Line> {
    let percent = percent?;
    Some(Line::new(s::LOAD(), app::percent(percent)).bar(percent / 100.0))
}

fn usage(label: &str, usage: Option<Usage>) -> Option<Line> {
    let Usage { used, total } = usage?;
    let line = Line::new(label, s::memory_of(used, total));
    Some(line.bar(part(used as f64, total as f64)))
}

pub fn sections(m: &UiModel, detail: &Detail) -> Vec<Section> {
    match detail {
        Detail::Cpu(d) => cpu(m, d),
        Detail::Gpu(d) => gpu(m, d),
        Detail::Memory(d) => memory(m, d),
        Detail::Storage(d) => storage(m, d),
        Detail::Fans(d) => fans(m, d),
        Detail::Power(d) => power(m, d),
    }
}

fn cpu(m: &UiModel, d: &CpuDetail) -> Vec<Section> {
    let counts = (!d.cores.is_empty()).then(|| format!("{} / {}", d.cores.len(), d.threads()));
    let core = |(i, core): (usize, &Core)| {
        Some(Line {
            bars: core.threads.iter().map(|t| t.load_pct / 100.0).collect(),
            ..Line::new((i + 1).to_string(), s::core(core.load_pct(), core.ghz()))
        })
    };
    let app = |a: &AppCpu| Line::named(&a.name, s::share(a.load_pct));
    let apps = Section::new(SLIM, s::CPU_APPS());
    let apps = match d.apps.as_deref() {
        None => apps,
        Some([]) => apps.apps([Line::new(s::NO_BUSY_APPS(), "")]),
        Some(busy) => apps.apps(busy.iter().map(app)),
    };
    vec![
        Section::new(SLIM, s::PROCESSOR()).lines([
            line(s::TEMPERATURE(), m.cpu.temp_c.map(app::celsius)),
            line(s::PEAK(), m.cpu_peak_c().map(app::celsius)),
            line(s::TOP_CLOCK(), d.top_ghz().map(app::ghz)),
            package_power(m, d),
            line(s::CORES_AND_THREADS(), counts),
        ]),
        Section::new(CORES, s::CORES())
            .caption(s::CORES_CAPTION())
            .lines(d.cores.iter().enumerate().map(core)),
        apps,
    ]
}

/// What the processor package draws: the service's mean in whole watts, as on the tile, where it
/// reports one (none in its first 2 s); else what the integrated GPU of an AMD processor tells.
fn package_power(m: &UiModel, d: &CpuDetail) -> Option<Line> {
    if m.caps.cpu_power {
        let watts = m.cpu_power_watts().map(|w| app::watts(w.into(), 0));
        line(s::PACKAGE_POWER(), watts).map(|l| l.tip(s::PACKAGE_POWER_MEAN_TIP()))
    } else {
        line(s::PACKAGE_POWER(), d.package_w.map(|w| app::watts(w, 1)))
            .map(|l| l.tip(s::PACKAGE_POWER_TIP()))
    }
}

fn gpu(m: &UiModel, d: &GpuDetail) -> Vec<Section> {
    let name = m.device.gpu_name.as_deref();
    let dedicated = Section::named(shape(440, 2.0, 255), name, s::DEDICATED());
    // Known without asking it.
    let known = [
        line(
            app::GPU_OVERCLOCK(),
            m.settings.gpu_overclock_applied.map(s::overclock),
        ),
        line(s::DRIVER(), d.driver_version.clone()),
    ];
    let dedicated = match d.dedicated {
        None if d.integrated.is_none() => dedicated.note(s::NO_GPU()),
        None => dedicated,
        Some(Dgpu::Off) => dedicated.note(s::DGPU_OFF()),
        Some(Dgpu::Asleep) => dedicated.lines(known).note(s::DGPU_ASLEEP()),
        Some(Dgpu::Locked) => dedicated.lines(known).note(s::DGPU_LOCKED()),
        Some(Dgpu::Unreadable) => dedicated.lines(known).note(s::DGPU_UNREADABLE()),
        Some(Dgpu::Unknown) => dedicated.lines(known).note(s::DGPU_UNKNOWN()),
        Some(Dgpu::Awake { reading, can_sleep }) => dedicated
            .reading(&reading)
            .lines(known)
            .note(if can_sleep { s::DGPU_AWAKE() } else { "" }),
        Some(Dgpu::Idle(r)) if r == DgpuReading::default() => {
            dedicated.lines(known).note(s::DGPU_IDLE())
        }
        Some(Dgpu::Idle(r)) => dedicated
            .reading(&r)
            .lines(known)
            .note(s::DGPU_IDLE_VALUES()),
    };
    let integrated = d.integrated.as_ref().map(integrated_gpu);
    let none = Section::new(WIDE, s::INTEGRATED());
    vec![dedicated, integrated.unwrap_or(none)]
}

fn integrated_gpu(d: &Igpu) -> Section {
    let section = Section::named(WIDE, d.name.as_deref(), s::INTEGRATED()).lines([
        load(d.load_pct),
        usage(s::RESERVED_MEMORY(), d.reserved),
        usage(s::SHARED_MEMORY(), d.shared).map(|l| l.tip(s::SHARED_MEMORY_TIP())),
        line(s::TEMPERATURE(), d.temp_c.map(app::celsius)),
        line(s::CORE_CLOCK(), d.core_mhz.map(app::mhz)),
    ]);
    if section.lines.is_empty() {
        section.note(s::IGPU_ASLEEP())
    } else {
        section
    }
}

fn memory(m: &UiModel, d: &MemoryDetail) -> Vec<Section> {
    let total = m.memory.map_or(d.used + d.available, |mem| mem.total_bytes);
    let installed = m.memory.and_then(|mem| mem.installed_bytes);
    let reserved = installed.map_or(0, |installed| installed.saturating_sub(total));
    let all = (total + reserved) as f64;
    let amount =
        |label, bytes: u64| Line::new(label, s::memory(bytes)).bar(part(bytes as f64, all));
    let modules = d.modules.iter().enumerate().map(|(i, module)| {
        let size = module.size as f64 / GIB;
        let kind = s::module_kind(size, module.kind.as_deref(), module.speed);
        Some(match &module.maker {
            Some(maker) => Line::named(maker, kind),
            None => Line::new(s::module(i + 1), kind),
        })
    });
    let temps: Vec<_> = d.module_temps_c.iter().map(|c| app::celsius(*c)).collect();
    let apps = d
        .apps
        .iter()
        .map(|a| Line::named(&a.name, s::memory(a.bytes)));
    vec![
        Section::new(WIDE, s::MEMORY_USE()).lines([
            Some(amount(s::USED(), d.used)),
            (reserved > 0).then(|| amount(s::RESERVED(), reserved).tip(s::RESERVED_TIP())),
            Some(amount(s::AVAILABLE(), d.available).tip(s::AVAILABLE_TIP())),
            Some(amount(s::CACHED(), d.cache).tip(s::CACHED_TIP())),
            usage(s::SWAP(), d.swap),
        ]),
        Section::new(shape(270, 1.0, 250), s::MODULES())
            .lines(modules)
            .lines([line(
                s::TEMPERATURE(),
                (!temps.is_empty()).then(|| temps.join(" / ")),
            )]),
        if d.apps.is_empty() {
            Section::new(SLIM, s::MEMORY_APPS())
        } else {
            Section::new(SLIM, s::MEMORY_APPS()).apps(apps)
        },
    ]
}

fn storage(m: &UiModel, d: &StorageDetail) -> Vec<Section> {
    if d.drives.is_empty() {
        return vec![Section::new(WIDE, "").note(app::NO_DISKS())];
    }
    d.drives
        .iter()
        .map(|drive| drive_section(m, drive))
        .collect()
}

fn drive_section(m: &UiModel, d: &Drive) -> Section {
    let filesystems = m.filesystems(&d.name).map(|fs| {
        let used = part(fs.used_bytes as f64, fs.total_bytes as f64);
        let free = fs.total_bytes.saturating_sub(fs.used_bytes) / GB;
        let line = Line::named(&s::filesystem(&fs.mount, &fs.fs_type), s::free(free));
        Some(Line {
            warn: used >= DISK_FULL,
            ..line.bar(used)
        })
    });
    let warnings = d.warnings.iter().flatten().map(|warning| {
        Some(Line {
            warn: true,
            ..Line::new(s::WARNING(), s::warning(*warning))
        })
    });
    let no_warnings = d.warnings.as_ref().filter(|w| w.is_empty());
    let size = d.size / GB;
    Section::named(
        shape(340, 1.0, 300),
        d.model.as_deref(),
        &s::drive(&d.name, size),
    )
    .lines(filesystems)
    .lines([
        line(s::READ_WRITE(), Some(s::read_write(d.read, d.written))),
        line(s::TEMPERATURE(), d.temp_c.map(app::celsius)),
        line(s::POWERED_ON(), d.power_on_hours.map(s::hours)),
        line(s::WARNINGS(), no_warnings.map(|_| s::NO_WARNINGS())),
    ])
    .lines(warnings)
}

fn fans(m: &UiModel, d: &FansDetail) -> Vec<Section> {
    if m.firmware_fans_offered() {
        let mut sections = firmware_fans(m);
        sections.extend(module_temperatures(m));
        return sections;
    }
    let Some(rpm) = m.fans else {
        let note = app::fan_driver_tooltip(m.fans_not_tested());
        let mut sections = vec![Section::new(WIDE, "").note(note)];
        sections.extend(module_temperatures(m));
        return sections;
    };
    let fan = |label, i: usize| {
        let percent = d.percent(i, rpm[i]);
        let line = Line::new(label, s::fan_speed(rpm[i], percent));
        Some(match percent {
            Some(p) => line.bar(p / 100.0),
            None => line,
        })
    };
    let ec = |label, c: Option<f64>| line(label, c.map(app::celsius)).map(|l| l.tip(app::EC_TIP()));
    vec![
        Section::new(STACK, s::SPEED()).lines([
            fan(s::CPU_FAN(), 0),
            fan(s::GPU_FAN(), 1),
            line(s::TOP_SPEED(), d.top_rpm.map(s::top_speed)),
        ]),
        Section::new(STACK, s::CONTROL()).lines([
            line(s::CONTROLLED_BY(), m.fan_control(d).map(s::fan_control)),
            ec(s::CPU_TEMPERATURE(), d.cpu_c),
            ec(s::GPU_TEMPERATURE(), d.gpu_c).or_else(|| {
                (m.gpu.power == DgpuPower::Suspended)
                    .then(|| Line::new(s::GPU_TEMPERATURE(), app::BADGE_SLEEPING()))
            }),
        ]),
    ]
}

/// The EC's temperatures through the read-only sensors module, where it has any: also where the
/// fan speeds come from elsewhere.
fn module_temperatures(m: &UiModel) -> Option<Section> {
    let used = m
        .sensors_used()
        .filter(|used| used.cpu_temp || used.gpu_temp)?;
    let cpu = line(s::CPU_TEMPERATURE(), m.ec_cpu_temp.map(app::celsius))
        .map(|l| l.tip(m.ec_cpu_temp_tip().unwrap_or_default()));
    let gpu = line(s::GPU_TEMPERATURE(), m.gpu.temp_c.map(app::celsius))
        .map(|l| l.tip(m.gpu_temp_tip().unwrap_or_default()))
        .or_else(|| {
            (m.gpu.power == DgpuPower::Suspended)
                .then(|| Line::new(s::GPU_TEMPERATURE(), app::BADGE_SLEEPING()))
        });
    Some(
        Section::new(STACK, s::TEMPERATURE())
            .lines([cpu.filter(|_| used.cpu_temp), gpu.filter(|_| used.gpu_temp)]),
    )
}

/// The fans of `lenovo-wmi-other`, of the LenovoLegionLinux module or of the read-only sensors
/// module: their speeds as the kernel numbers them. Neither a top speed of both nor what controls
/// them: those are our full kernel module's. The temperatures the sensors module has are a section
/// of their own ([`module_temperatures`]).
fn firmware_fans(m: &UiModel) -> Vec<Section> {
    let Some(fans) = m.firmware_fans.as_deref() else {
        // Before the first reading.
        return vec![Section::new(STACK, s::SPEED())];
    };
    if fans.is_empty() {
        return vec![Section::new(WIDE, "").note(m.other_fans_missing_tip())];
    }
    let fan = |fan: &FirmwareFan| {
        let label = app::fan(fan.number);
        let Some(rpm) = fan.rpm else {
            let reason = app::unavailable_reason(read::CODE_UNREADABLE, "");
            return Some(Line::new(label, reason));
        };
        let line = Line::new(label, s::fan_speed(rpm, fan.percent()));
        Some(match fan.percent() {
            Some(p) => line.bar(p / 100.0),
            None => line,
        })
    };
    vec![
        Section::new(STACK, s::SPEED())
            .lines(fans.iter().map(fan))
            .note(m.other_fans_note()),
    ]
}

fn power(m: &UiModel, d: &PowerDetail) -> Vec<Section> {
    let battery = &m.power.battery;
    let charging = match battery.status.as_deref() {
        Some(verbatim!("Charging")) => Some(true),
        Some(verbatim!("Discharging")) => Some(false),
        _ => None,
    };
    let minutes = m.battery_minutes().map(app::duration);
    let source = m
        .adapter()
        .map_or(app::POWER_SOURCE_UNKNOWN(), app::power_source);
    // The bars show what is left of the new battery.
    let energy = |label, wh: Option<f64>| {
        let wh = wh?;
        let line = Line::new(label, s::watt_hours(wh));
        Some(match d.design_wh {
            Some(design) => line.bar(part(wh, design).min(1.0)),
            None => line,
        })
    };
    vec![
        Section::new(STACK, app::POWER()).lines([
            line(s::SOURCE(), Some(source)),
            line(
                s::BATTERY_POWER(),
                battery.power_watts.map(|w| s::battery_power(w, charging)),
            ),
            match charging {
                Some(true) => line(s::FULL_IN(), minutes),
                Some(false) => line(s::TIME_LEFT(), minutes),
                None => None,
            },
            line(
                app::CHARGING_MODE(),
                // Among measured values: what the battery is in, not what waits.
                m.battery_mode_now().map(app::battery_mode_name),
            ),
        ]),
        Section::new(STACK, s::CAPACITY()).lines([
            energy(s::CHARGE_NOW(), d.energy_wh),
            energy(s::WHEN_FULL(), d.full_wh),
            energy(s::WHEN_NEW(), d.design_wh),
        ]),
        Section::new(STACK, s::BATTERY()).lines([
            line(s::HEALTH(), battery.health_percent.map(app::percent)),
            line(
                s::CYCLES(),
                battery.cycle_count.map(|n| app::thousands(n.into())),
            ),
            line(s::VOLTAGE(), d.voltage_v.map(s::volts)),
        ]),
    ]
}

#[cfg(test)]
mod tests {
    use legion_control_core::GpuMode;

    use super::*;
    use crate::data::{
        demo,
        details::{DriveWarning, HeldBack, Tile},
    };

    fn panel(m: &UiModel, tile: Tile) -> Vec<Section> {
        sections(m, &demo::detail(tile, m))
    }

    fn value<'a>(section: &'a Section, label: &str) -> Option<&'a str> {
        let line = section.lines.iter().find(|l| l.label == label)?;
        Some(&line.value)
    }

    #[test]
    fn every_tile_has_something_to_say() {
        let m = demo::model(false);
        for tile in Tile::ALL {
            for section in panel(&m, tile) {
                assert!(!section.title.is_empty() && !section.is_empty(), "{tile:?}");
                for line in section.lines {
                    assert_ne!(line.value, app::NO_VALUE, "{tile:?}: {}", line.label);
                    assert!(line.bars.iter().all(|b| (0.0..=1.0).contains(b)));
                }
            }
        }
    }

    #[test]
    fn values_the_machine_lacks_leave_no_line() {
        let mut m = demo::model(false);
        // No mean of the service yet (its first 2 s).
        m.settings.cpu_power_watts = None;
        let cpu = cpu(&m, &CpuDetail::default());
        let labels: Vec<_> = cpu[0].lines.iter().map(|l| l.label.as_str()).collect();
        assert_eq!(labels, [s::TEMPERATURE(), s::PEAK()]);
        assert!(cpu[1].is_empty(), "no cores, no section");
        let fans = fans(&m, &FansDetail::default());
        assert_eq!(value(&fans[0], s::CPU_FAN()), Some("2 900 RPM"));
        assert_eq!(fans[0].lines.len(), 2);
    }

    /// What the processor package draws: the service's mean where it reports one (whole watts, as
    /// on the tile), else what the AMD processor's integrated GPU tells (tenths), as before.
    #[test]
    fn the_package_power_of_the_service_or_of_the_integrated_gpu() {
        let mut m = demo::model(false);
        let d = CpuDetail {
            package_w: Some(41.26),
            ..CpuDetail::default()
        };
        let power = |m: &UiModel| {
            let section = &cpu(m, &d)[0];
            let line = section
                .lines
                .iter()
                .find(|l| l.label == s::PACKAGE_POWER())?;
            Some((line.value.clone(), line.tip.clone().into_owned()))
        };
        assert_eq!(
            power(&m),
            Some(("38 W".to_owned(), s::PACKAGE_POWER_MEAN_TIP().to_owned()))
        );
        // Not yet one: no line, rather than the other source for 2 s.
        m.settings.cpu_power_watts = None;
        assert_eq!(power(&m), None);
        // A service without it (an older one, no zone, not root): the integrated GPU's.
        m.caps.cpu_power = false;
        m.settings.cpu_power_watts = Some(38);
        assert_eq!(
            power(&m),
            Some(("41.3 W".to_owned(), s::PACKAGE_POWER_TIP().to_owned()))
        );
    }

    /// Where the owner of the machine type tested the fans of the firmware: their speeds alone.
    #[test]
    fn the_fans_of_the_firmware() {
        use legion_control_core::fake::FakeLaptop;

        use crate::data::firmware_fans::FirmwareFan;
        let d = FansDetail::default();
        // The tested laptop: our kernel module's fans, as before.
        let tested = demo::model(false);
        assert_eq!(
            value(&fans(&tested, &d)[0], s::CPU_FAN()),
            Some("2 900 RPM")
        );

        let mut m = UiModel::of_sysfs(FakeLaptop::new("mainline-tested").sysfs());
        // Before the first reading the section keeps its place.
        let before = fans(&m, &d);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].title, s::SPEED());
        assert!(before[0].is_empty());

        let fan = |number, rpm, max| FirmwareFan { number, rpm, max };
        m.firmware_fans = Some(vec![
            fan(1, Some(2500), Some(5000)),
            fan(2, None, Some(5200)),
        ]);
        let sections = fans(&m, &d);
        assert_eq!(sections.len(), 1, "no control and no EC temperatures");
        let speed = &sections[0];
        assert_eq!(value(speed, "Fan 1"), Some("2 500 RPM · 50 %"));
        assert_eq!(speed.lines[0].bars, [0.5]);
        assert_eq!(value(speed, "Fan 2"), Some("can’t be read"));
        assert!(speed.lines[1].bars.is_empty());
        assert_eq!(value(speed, s::TOP_SPEED()), None);
        assert_eq!(
            speed.note,
            "Updates every 5 seconds: each reading asks the firmware"
        );
        // One fan without a top speed.
        m.firmware_fans = Some(vec![fan(1, Some(2500), None)]);
        let speed = fans(&m, &d).remove(0);
        assert_eq!(speed.lines.len(), 1);
        assert_eq!(value(&speed, "Fan 1"), Some("2 500 RPM"));
        assert!(speed.lines[0].bars.is_empty());
        // The kernel reports none.
        m.firmware_fans = Some(Vec::new());
        let none = fans(&m, &d).remove(0);
        assert!(none.lines.is_empty());
        assert_eq!(none.note, app::FIRMWARE_FANS_MISSING_TIP());
    }

    /// The sensors module's readings in the Fans panel: two fans and two temperatures, one
    /// temperature, or none; the GPU's while it sleeps; and the temperatures alone where the fan
    /// speeds come from elsewhere or not at all. The processor's tile keeps its own sensor.
    #[test]
    fn the_readings_of_the_sensors_module() {
        use crate::data::{
            firmware_fans::FirmwareFan,
            sensors_module::testing::{G0, G1, G2, laptop},
        };
        let d = FansDetail::default();
        let model = |channels: &[(&str, &str)]| {
            let mut m = UiModel::of_sysfs(laptop(channels).sysfs());
            let fan = |number, rpm| FirmwareFan {
                number,
                rpm: Some(rpm),
                max: None,
            };
            m.firmware_fans = Some(vec![fan(1, 2200), fan(2, 2400)]);
            m.cpu.temp_c = Some(58.0);
            m
        };
        let labels = |section: &Section| -> Vec<String> {
            section.lines.iter().map(|l| l.label.clone()).collect()
        };
        let mut g1 = model(&G1);
        g1.ec_cpu_temp = Some(52.0);
        g1.gpu.power = DgpuPower::Active;
        g1.gpu.temp_c = Some(47.0);
        let sections = fans(&g1, &d);
        assert_eq!(sections.len(), 2);
        assert_eq!(value(&sections[0], "Fan 1"), Some("2 200 RPM"));
        assert_eq!(value(&sections[0], "Fan 2"), Some("2 400 RPM"));
        assert_eq!(sections[0].note, g1.other_fans_note());
        let temps = &sections[1];
        assert_eq!(temps.title, s::TEMPERATURE());
        assert_eq!(value(temps, s::CPU_TEMPERATURE()), Some("52 °C"));
        assert_eq!(value(temps, s::GPU_TEMPERATURE()), Some("47 °C"));
        for line in &temps.lines {
            assert!(
                line.tip.starts_with(app::FAN_SPEEDS_EXPERIMENTAL_NOTE()),
                "{}",
                line.tip
            );
            assert_ne!(line.tip, app::EC_TIP());
        }
        // The processor's own sensor on its tile's panel.
        let cpu = cpu(&g1, &CpuDetail::default());
        assert_eq!(value(&cpu[0], s::TEMPERATURE()), Some("58 °C"));
        // The GPU asleep.
        g1.gpu.power = DgpuPower::Suspended;
        g1.gpu.temp_c = None;
        assert_eq!(
            value(&fans(&g1, &d)[1], s::GPU_TEMPERATURE()),
            Some(app::BADGE_SLEEPING())
        );
        // One temperature; none.
        let mut g0 = model(&G0);
        g0.ec_cpu_temp = Some(48.0);
        assert_eq!(labels(&fans(&g0, &d)[1]), [s::CPU_TEMPERATURE()]);
        assert_eq!(fans(&model(&G2), &d).len(), 1);
        // The kernel's own driver has the fans: the temperatures stay, no fan is there twice.
        g0.sensors.mainline_fans = true;
        g0.device.wmi_other_fans = true;
        assert!(!g0.firmware_fans_offered());
        let sections = fans(&g0, &d);
        assert_eq!(sections.len(), 2);
        assert!(sections[0].lines.is_empty() && !sections[0].note.is_empty());
        assert_eq!(labels(&sections[1]), [s::CPU_TEMPERATURE()]);
        // Its fans are gone right now.
        let mut gone = model(&G2);
        gone.firmware_fans = Some(Vec::new());
        assert_eq!(fans(&gone, &d)[0].note, app::SENSORS_FANS_MISSING_TIP());
    }

    #[test]
    fn app_lists_keep_their_height() {
        let m = demo::model(false);
        let Detail::Cpu(mut d) = demo::detail(Tile::Cpu, &m) else {
            unreachable!()
        };
        let busy = d.apps.unwrap();
        for n in 0..=busy.len() {
            d.apps = Some(busy[..n].to_vec());
            let apps = &cpu(&m, &d)[2];
            assert_eq!(apps.lines.len(), TOP_APPS);
            let said = apps.lines.iter().filter(|l| !l.is_blank()).count();
            assert_eq!(said, n.max(1), "or that there is none");
        }
        // Nobody looked, so nothing is said.
        d.apps = None;
        assert!(cpu(&m, &d)[2].is_empty());
    }

    #[test]
    fn the_dedicated_gpu_in_every_state() {
        let mut m = demo::model(false);
        m.settings.gpu_overclock_applied = Some(false);
        let show = |m: &UiModel, dedicated| {
            let Detail::Gpu(d) = demo::detail(Tile::Gpu, m) else {
                unreachable!()
            };
            let mut sections = gpu(m, &GpuDetail { dedicated, ..d });
            assert_eq!(sections[1].title, "Radeon 680M", "always there");
            sections.remove(0)
        };
        let reading = DgpuReading {
            load_pct: Some(97.0),
            power_w: Some(139.6),
            power_limit_w: Some(140.0),
            held_back: HeldBack {
                by_power: true,
                by_temperature: false,
            },
            ..DgpuReading::default()
        };
        let awake = |can_sleep| Some(Dgpu::Awake { reading, can_sleep });
        let always_awake = show(&m, awake(false));
        assert_eq!(always_awake.note, "", "it never pauses");
        let awake = show(&m, awake(true));
        assert_eq!(awake.lines, always_awake.lines);
        assert_eq!(awake.note, s::DGPU_AWAKE());
        assert_eq!(value(&awake, s::PACKAGE_POWER()), Some("140 of 140 W"));
        assert_eq!(value(&awake, s::HELD_BACK()), Some("Power limit"));
        assert_eq!(value(&awake, app::GPU_OVERCLOCK()), Some("Not applied"));
        assert_eq!(value(&awake, s::TEMPERATURE()), None);
        // Without work the last values stay, and it says that they are old: no line comes or goes.
        let idle = show(&m, Some(Dgpu::Idle(reading)));
        assert_eq!(idle.lines, awake.lines);
        assert_eq!(idle.note, s::DGPU_IDLE_VALUES());

        // Only what is known without waking it.
        for (state, note) in [
            (Dgpu::Asleep, s::DGPU_ASLEEP()),
            (Dgpu::Locked, s::DGPU_LOCKED()),
            (Dgpu::Unreadable, s::DGPU_UNREADABLE()),
            (Dgpu::Unknown, s::DGPU_UNKNOWN()),
            (Dgpu::Idle(DgpuReading::default()), s::DGPU_IDLE()),
        ] {
            let section = show(&m, Some(state));
            let labels: Vec<_> = section.lines.iter().map(|l| l.label.as_str()).collect();
            assert_eq!(labels, [app::GPU_OVERCLOCK(), s::DRIVER()], "{state:?}");
            assert_eq!(section.note, note);
        }
        demo::run_gpu_mode(&mut m, GpuMode::IgpuOnly);
        let off = show(&m, Some(Dgpu::Off));
        assert!(off.lines.is_empty());
        assert_eq!(off.note, s::DGPU_OFF());
        assert!(show(&m, None).is_empty());
    }

    #[test]
    fn memory_adds_up_to_what_is_installed() {
        let gib = |v: u64| v << 30;
        let mut m = demo::model(false);
        m.memory = Some(crate::data::MemoryInfo {
            used_bytes: gib(8),
            total_bytes: gib(14),
            installed_bytes: Some(gib(16)),
        });
        let d = MemoryDetail {
            used: gib(8),
            available: gib(6),
            ..MemoryDetail::default()
        };
        let usage = &memory(&m, &d)[0];
        assert_eq!(value(usage, s::RESERVED()), Some("2.0 GB"));
        let bar = |label| usage.lines.iter().find(|l| l.label == label).unwrap().bars[0];
        let all: f64 = [s::USED(), s::RESERVED(), s::AVAILABLE()]
            .map(bar)
            .iter()
            .sum();
        assert!((all - 1.0).abs() < 1e-9, "{all}");
        assert!(memory(&m, &d)[2].is_empty(), "no app could be read");
    }

    #[test]
    fn conservation_neither_fills_nor_empties_the_battery() {
        use legion_control_core::BatteryMode::{Conservation, Normal};
        let labels = |mode, status: &str, ac| {
            let mut m = demo::model(false);
            m.settings.battery_mode = Some(mode);
            m.power.battery.status = Some(status.into());
            m.power.ac_online = ac;
            let lines = panel(&m, Tile::Power).remove(0).lines;
            let estimates = [s::FULL_IN(), s::TIME_LEFT()].map(str::to_owned);
            let mut labels = lines.into_iter().map(|l| l.label);
            labels.find(|label| estimates.contains(label))
        };
        let (full_in, time_left) = (Some(s::FULL_IN().into()), Some(s::TIME_LEFT().into()));
        assert_eq!(labels(Normal, "Charging", Some(true)), full_in);
        assert_eq!(labels(Normal, "Discharging", Some(true)), time_left);
        // Up to the limit, and down to it on the charger.
        assert_eq!(labels(Conservation, "Charging", Some(true)), None);
        assert_eq!(labels(Conservation, "Charging", None), None);
        assert_eq!(labels(Conservation, "Discharging", Some(true)), None);
        assert_eq!(labels(Conservation, "Discharging", Some(false)), time_left);
    }

    /// Rapid charge is chosen and waits for its adapter: the battery charges in Normal.
    #[test]
    fn the_charging_mode_is_the_one_the_battery_is_in() {
        use legion_control_core::BatteryMode::{Normal, Rapid};
        let mut m = demo::model(false);
        m.settings.battery_mode = Some(Normal);
        m.settings.battery_mode_waiting = Some(Rapid);
        let mode = |m: &UiModel| {
            let sections = panel(m, Tile::Power);
            value(&sections[0], app::CHARGING_MODE()).map(str::to_owned)
        };
        assert_eq!(mode(&m).as_deref(), Some(app::battery_mode_name(Normal)));
        m.settings.battery_mode = Some(Rapid);
        m.settings.battery_mode_waiting = None;
        assert_eq!(mode(&m).as_deref(), Some(app::battery_mode_name(Rapid)));
    }

    #[test]
    fn a_drive_says_what_is_wrong() {
        let m = demo::model(false);
        let drive = Drive {
            name: "nvme1n1".into(),
            size: 2000 * GB,
            warnings: Some(vec![DriveWarning::Spare, DriveWarning::ReadOnly]),
            ..Drive::default()
        };
        let section = drive_section(&m, &drive);
        assert_eq!(section.title, "nvme1n1 · 2 000 GB", "without a model name");
        let warnings = section.lines.iter().filter(|l| l.label == s::WARNING());
        let warnings: Vec<_> = warnings.map(|l| (&*l.value, l.warn)).collect();
        let expected = [("Few spare blocks left", true), ("Read-only", true)];
        assert_eq!(warnings, expected, "one line each");
        assert_eq!(value(&section, s::WARNINGS()), None);
        let healthy = Drive {
            warnings: Some(Vec::new()),
            ..drive.clone()
        };
        let healthy = drive_section(&m, &healthy);
        assert_eq!(value(&healthy, s::WARNINGS()), Some(s::NO_WARNINGS()));
        assert!(healthy.lines.iter().all(|l| l.label != s::WARNING()));
        // The tile's warning colour for a full filesystem.
        assert_eq!(section.lines[0].value, "210 GB free");
        assert!(section.lines[0].warn);
    }
}
