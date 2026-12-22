//! Hardware and software facts for the "This laptop" panel.
//!
//! Everything comes from world-readable sysfs/procfs and is read on a worker thread
//! ([`read`] blocks on the filesystem). Nothing here talks to a GPU: names come from the PCI
//! core's cached IDs and the system `pci.ids`, the panel from the cached EDID blob, so a sleeping
//! dGPU stays asleep. Serial numbers are only shown when the kernel lets a normal user read them
//! (on most laptops it does not) and never go into the copied report.

use std::{
    fs,
    path::{Path, PathBuf},
};

use legion_control_core::read::{self as core_read, GpuKind, Sysfs};
use legion_control_core::support::{self, Support};

use super::module::{FULL, NotLoaded};
use crate::data::metrics;

const DMI: &str = "/sys/class/dmi/id";
const DRM: &str = "/sys/class/drm";
const PCI_IDS: [&str; 3] = [
    "/usr/share/misc/pci.ids",
    "/usr/share/hwdata/pci.ids",
    "/usr/share/pci.ids",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Serial {
    /// No serial attribute at all.
    #[default]
    Absent,
    Readable(String),
    /// Present but readable by root only (mode 0400, the usual case).
    RootOnly,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cpu {
    pub name: String,
    pub cores: Option<u32>,
    pub threads: Option<u32>,
    pub max_mhz: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuRole {
    Integrated,
    Discrete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    pub name: String,
    pub role: GpuRole,
    pub driver: Option<String>,
    /// PCI runtime-PM state ("active", "suspended") at the time of reading.
    pub runtime: Option<String>,
    pub drives_panel: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Panel {
    /// "BOE NE160QDM-NY1".
    pub name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub max_hz: Option<u32>,
    pub diagonal_in: Option<f64>,
    /// Connector type: "eDP" or "LVDS".
    pub connector: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatteryHw {
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub technology: Option<String>,
    pub design_wh: Option<f64>,
    pub full_wh: Option<f64>,
    pub cycles: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HardwareInfo {
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub machine_type: Option<String>,
    pub serial: Serial,
    pub bios_version: Option<String>,
    /// (year, month, day) from the DMI date.
    pub bios_date: Option<(i32, u32, u32)>,
    pub bios_release: Option<String>,
    pub ec_release: Option<String>,
    pub cpu: Option<Cpu>,
    pub gpus: Vec<Gpu>,
    pub memory_installed: Option<u64>,
    pub memory_usable: Option<u64>,
    pub panel: Option<Panel>,
    pub battery: Option<BatteryHw>,
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub desktop: Option<String>,
    pub session: Option<String>,
    pub module_loaded: bool,
    /// What keeps our kernel module away, while it is not loaded on a machine type that uses it.
    pub module_not_loaded: Option<NotLoaded>,
    /// What the project tested of this configuration ([`support`]).
    pub support: Option<Support>,
}

fn text(path: impl AsRef<Path>) -> Option<String> {
    core_read::read_trimmed(path.as_ref()).filter(|s| !s.is_empty() && !is_placeholder(s))
}

/// DMI fields that firmware leaves at a filler value.
fn is_placeholder(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    [
        "none",
        "default string",
        "to be filled by o.e.m.",
        "not applicable",
        "n/a",
    ]
    .contains(&l.as_str())
}

fn num<T: std::str::FromStr>(path: impl AsRef<Path>) -> Option<T> {
    text(path)?.parse().ok()
}

/// Reads everything. Blocks on sysfs; call from a worker thread.
pub fn read() -> HardwareInfo {
    let sysfs = Sysfs::from_env();
    let dmi = |attr: &str| text(sysfs.path(DMI).join(attr));
    let gpus = read_gpus(&sysfs);
    let module_loaded = sysfs
        .path(&format!("/sys/module/{}", core_read::KERNEL_MODULE_NAME))
        .exists();
    let support = support::of(&sysfs);
    let module_not_loaded =
        (!module_loaded && support.module).then(|| NotLoaded::read(&sysfs, &FULL));
    HardwareInfo {
        vendor: dmi("sys_vendor").map(|v| vendor_name(&v)),
        model: dmi("product_version").or_else(|| dmi("product_family")),
        machine_type: dmi("product_name"),
        serial: read_serial(&sysfs.path(DMI).join("product_serial")),
        bios_version: dmi("bios_version"),
        bios_date: dmi("bios_date").and_then(|d| parse_dmi_date(&d)),
        bios_release: dmi("bios_release"),
        ec_release: dmi("ec_firmware_release"),
        cpu: read_cpu(&sysfs),
        memory_installed: metrics::installed_memory(),
        memory_usable: text("/proc/meminfo").and_then(|m| meminfo_total(&m)),
        panel: read_panel(&sysfs),
        battery: read_battery(&sysfs),
        os: text("/etc/os-release")
            .or_else(|| text("/usr/lib/os-release"))
            .and_then(|s| os_release_name(&s)),
        kernel: text("/proc/sys/kernel/osrelease"),
        desktop: std::env::var("XDG_CURRENT_DESKTOP")
            .ok()
            .and_then(|d| d.rsplit(':').next().map(str::to_owned))
            .filter(|d| !d.is_empty()),
        session: std::env::var("XDG_SESSION_TYPE")
            .ok()
            .map(|s| session_name(&s)),
        module_loaded,
        module_not_loaded,
        support: Some(support),
        gpus,
    }
}

/// "LENOVO" → "Lenovo"; other vendors as written.
fn vendor_name(raw: &str) -> String {
    match raw {
        "LENOVO" => "Lenovo".to_owned(),
        _ => raw.to_owned(),
    }
}

fn session_name(raw: &str) -> String {
    match raw {
        "wayland" => "Wayland".to_owned(),
        "x11" => "X11".to_owned(),
        other => other.to_owned(),
    }
}

fn read_serial(path: &Path) -> Serial {
    match fs::read_to_string(path) {
        Ok(s) => {
            let s = s.trim();
            if s.is_empty() || is_placeholder(s) {
                Serial::Absent
            } else {
                Serial::Readable(s.to_owned())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Serial::RootOnly,
        Err(_) => Serial::Absent,
    }
}

/// DMI dates are `MM/DD/YYYY`.
pub fn parse_dmi_date(s: &str) -> Option<(i32, u32, u32)> {
    let mut it = s.split('/');
    let month: u32 = it.next()?.parse().ok()?;
    let day: u32 = it.next()?.parse().ok()?;
    let year: i32 = it.next()?.parse().ok()?;
    let year = if year < 100 { year + 2000 } else { year };
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some((year, month, day))
}

fn os_release_name(content: &str) -> Option<String> {
    let field = |key: &str| {
        content.lines().find_map(|l| {
            l.strip_prefix(key)
                .and_then(|v| v.strip_prefix('='))
                .map(|v| v.trim().trim_matches('"').to_owned())
        })
    };
    field("PRETTY_NAME")
        .or_else(|| field("NAME"))
        .filter(|s| !s.is_empty())
}

fn meminfo_total(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find(|l| l.starts_with("MemTotal:"))?
        .split_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()
        .map(|kb| kb * 1024)
}

fn read_cpu(sysfs: &Sysfs) -> Option<Cpu> {
    let info = text("/proc/cpuinfo")?;
    let field = |key: &str| {
        info.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_once(':'))
            .map(|(_, v)| v.trim().to_owned())
    };
    let name = field("model name")?
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("(tm)", "");
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let threads = info.lines().filter(|l| l.starts_with("processor")).count() as u32;
    let max_khz: Option<u32> =
        num(sysfs.path("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq"));
    Some(Cpu {
        name,
        cores: field("cpu cores").and_then(|c| c.parse().ok()),
        threads: (threads > 0).then_some(threads),
        max_mhz: max_khz.map(|k| k / 1000),
    })
}

fn read_gpus(sysfs: &Sysfs) -> Vec<Gpu> {
    // What each one is: NVIDIA discrete, Intel integrated, the boot display only between two
    // AMD GPUs (core decides, for the whole app).
    let gpus = sysfs.gpus();
    let panel_card = panel_connector(sysfs).and_then(|c| fs::canonicalize(c.join("device")).ok());
    let db = PCI_IDS.iter().find_map(|p| fs::read_to_string(p).ok());
    let mut gpus: Vec<Gpu> = gpus
        .iter()
        .map(|gpu| {
            let dev = &gpu.dir;
            let vendor = text(dev.join("vendor")).unwrap_or_default();
            let device = text(dev.join("device")).unwrap_or_default();
            let name = db
                .as_deref()
                .and_then(|db| pci_name(db, &vendor, &device))
                .unwrap_or_else(|| {
                    let maker = pci_vendor(&vendor).map(|v| format!("{v} "));
                    format!(
                        "{}GPU ({}:{})",
                        maker.unwrap_or_default(),
                        vendor.trim_start_matches("0x"),
                        device.trim_start_matches("0x")
                    )
                });
            let canonical = fs::canonicalize(dev).ok();
            Gpu {
                name,
                role: match gpu.kind {
                    GpuKind::Integrated => GpuRole::Integrated,
                    GpuKind::Discrete => GpuRole::Discrete,
                },
                driver: fs::read_link(dev.join("driver"))
                    .ok()
                    .and_then(|l| l.file_name().map(|n| n.to_string_lossy().into_owned())),
                runtime: text(dev.join("power/runtime_status")),
                drives_panel: match (&panel_card, &canonical) {
                    (Some(card), Some(gpu)) => card.starts_with(gpu),
                    _ => false,
                },
            }
        })
        .collect();
    // Discrete first, as in the sidebar and the dashboard.
    gpus.sort_by_key(|g| g.role == GpuRole::Integrated);
    gpus
}

fn pci_vendor(id: &str) -> Option<&'static str> {
    match id.trim_start_matches("0x").to_ascii_lowercase().as_str() {
        "10de" => Some("NVIDIA"),
        "1002" => Some("AMD"),
        "8086" => Some("Intel"),
        _ => None,
    }
}

/// "NVIDIA GeForce RTX 3070 Ti Laptop GPU" from `10de 24e0  GA104M [GeForce RTX 3070 Ti Laptop GPU]`.
pub fn pci_name(db: &str, vendor: &str, device: &str) -> Option<String> {
    let vendor = vendor.trim_start_matches("0x").to_ascii_lowercase();
    let device = device.trim_start_matches("0x").to_ascii_lowercase();
    let mut vendor_name = None;
    for line in db.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if !line.starts_with('\t') {
            if vendor_name.is_some() {
                break;
            }
            if let Some(rest) = line.strip_prefix(&vendor) {
                vendor_name = Some(rest.trim().to_owned());
            }
        } else if vendor_name.is_some()
            && !line.starts_with("\t\t")
            && let Some(entry) = line.trim_start().strip_prefix(&device)
        {
            let entry = entry.trim();
            let inner = entry
                .split_once('[')
                .and_then(|(_, r)| r.split_once(']'))
                .map_or(entry, |(n, _)| n)
                .trim();
            let brand = pci_vendor(&vendor)
                .map(str::to_owned)
                .or(vendor_name.clone())
                .unwrap_or_default();
            return Some(if brand.is_empty() || inner.starts_with(&brand) {
                inner.to_owned()
            } else {
                format!("{brand} {inner}")
            });
        }
    }
    None
}

/// The connected internal panel's DRM connector directory.
fn panel_connector(sysfs: &Sysfs) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(sysfs.path(DRM))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    entries.into_iter().find(|p| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        (name.contains("-eDP-") || name.contains("-LVDS-"))
            && text(p.join("status")).as_deref() == Some("connected")
    })
}

fn read_panel(sysfs: &Sysfs) -> Option<Panel> {
    let conn = panel_connector(sysfs)?;
    let name = conn.file_name()?.to_string_lossy().into_owned();
    let connector = if name.contains("-LVDS-") {
        "LVDS"
    } else {
        "eDP"
    };
    let edid = fs::read(conn.join("edid"))
        .ok()
        .and_then(|b| Edid::parse(&b));
    let mode = text(conn.join("modes"))
        .and_then(|m| m.lines().next().map(str::to_owned))
        .and_then(|m| {
            let (w, h) = m.split_once('x')?;
            Some((w.parse().ok()?, h.trim_end_matches('i').parse().ok()?))
        });
    let (width, height) = mode.or(edid.as_ref().and_then(|e| e.preferred))?;
    Some(Panel {
        name: edid.as_ref().and_then(Edid::display_name),
        width,
        height,
        max_hz: edid.as_ref().and_then(|e| e.max_hz),
        diagonal_in: edid.as_ref().and_then(|e| e.diagonal_in),
        connector: connector.to_owned(),
    })
}

/// The few EDID facts the panel row shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edid {
    pub manufacturer: Option<String>,
    /// Monitor name descriptor (0xFC), else the last alphanumeric string (0xFE).
    pub model: Option<String>,
    pub preferred: Option<(u32, u32)>,
    pub max_hz: Option<u32>,
    pub diagonal_in: Option<f64>,
}

impl Edid {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 128 || b[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
            return None;
        }
        let m = u16::from(b[8]) << 8 | u16::from(b[9]);
        let manufacturer: String = [10u16, 5, 0]
            .iter()
            .map(|s| char::from(b'@' + ((m >> s) & 0x1f) as u8))
            .collect();
        let mut out = Edid {
            manufacturer: manufacturer
                .chars()
                .all(|c| c.is_ascii_uppercase())
                .then_some(manufacturer),
            ..Edid::default()
        };
        let mut name = None;
        let mut text_strings = Vec::new();
        let mut size_mm = None;
        let mut dtd_hz = None;
        for i in 0..4 {
            let d = &b[54 + 18 * i..72 + 18 * i];
            if d[0] == 0 && d[1] == 0 {
                let payload = || {
                    let s: String = d[5..18]
                        .iter()
                        .take_while(|&&c| c != 0x0a)
                        .map(|&c| char::from(c))
                        .collect();
                    let s = s.trim().to_owned();
                    (!s.is_empty()).then_some(s)
                };
                match d[3] {
                    0xfc => name = payload(),
                    0xfe => text_strings.extend(payload()),
                    0xfd => {
                        let max_v = u32::from(d[6]) + if d[4] & 0x02 != 0 { 255 } else { 0 };
                        out.max_hz = Some(max_v);
                    }
                    _ => {}
                }
            } else {
                let clock = (u32::from(d[0]) | u32::from(d[1]) << 8) as f64 * 10_000.0;
                let ha = u32::from(d[2]) | (u32::from(d[4]) & 0xf0) << 4;
                let hb = u32::from(d[3]) | (u32::from(d[4]) & 0x0f) << 8;
                let va = u32::from(d[5]) | (u32::from(d[7]) & 0xf0) << 4;
                let vb = u32::from(d[6]) | (u32::from(d[7]) & 0x0f) << 8;
                let hmm = u32::from(d[12]) | (u32::from(d[14]) & 0xf0) << 4;
                let vmm = u32::from(d[13]) | (u32::from(d[14]) & 0x0f) << 8;
                if out.preferred.is_none() && ha > 0 && va > 0 {
                    out.preferred = Some((ha, va));
                    let total = f64::from((ha + hb) * (va + vb));
                    if total > 0.0 {
                        dtd_hz = Some((clock / total).round() as u32);
                    }
                    if hmm > 0 && vmm > 0 {
                        size_mm = Some((f64::from(hmm), f64::from(vmm)));
                    }
                }
            }
        }
        let size_mm = size_mm.or_else(|| {
            (b[21] > 0 && b[22] > 0).then(|| (f64::from(b[21]) * 10.0, f64::from(b[22]) * 10.0))
        });
        out.diagonal_in = size_mm.map(|(w, h)| (w * w + h * h).sqrt() / 25.4);
        out.max_hz = match (out.max_hz, dtd_hz) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        out.model = name.or_else(|| text_strings.pop());
        Some(out)
    }

    /// "BOE NE160QDM-NY1".
    pub fn display_name(&self) -> Option<String> {
        let model = self.model.clone()?;
        Some(match &self.manufacturer {
            Some(m) if !model.starts_with(m.as_str()) => format!("{m} {model}"),
            _ => model,
        })
    }
}

fn read_battery(sysfs: &Sysfs) -> Option<BatteryHw> {
    let dir = sysfs.battery_dir()?;
    let field = |name: &str| text(dir.join(name));
    let micro = |name: &str| num::<f64>(dir.join(name));
    let wh = |energy: &str, charge: &str| {
        micro(energy)
            .map(|uwh| uwh / 1e6)
            .or_else(|| Some(micro(charge)? / 1e6 * micro("voltage_min_design")? / 1e6))
    };
    Some(BatteryHw {
        vendor: field("manufacturer"),
        model: field("model_name"),
        technology: field("technology"),
        design_wh: wh("energy_full_design", "charge_full_design"),
        full_wh: wh("energy_full", "charge_full"),
        cycles: num(dir.join("cycle_count")).filter(|&c: &u32| c > 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dmi_and_os_release() {
        assert_eq!(parse_dmi_date("12/05/2024"), Some((2024, 12, 5)));
        assert_eq!(parse_dmi_date("13/05/2024"), None);
        assert_eq!(
            os_release_name("NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 26.04.1 LTS\"\n").as_deref(),
            Some("Ubuntu 26.04.1 LTS")
        );
        assert_eq!(
            meminfo_total("MemTotal:       15004316 kB\n"),
            Some(15_004_316 * 1024)
        );
    }

    #[test]
    fn names_pci_devices() {
        let db = "# comment\n10de  NVIDIA Corporation\n\t24e0  GA104M [GeForce RTX 3070 Ti Laptop GPU]\n\t\t17aa 3b09  sub\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t1681  Rembrandt [Radeon 680M]\n";
        assert_eq!(
            pci_name(db, "0x10de", "0x24e0").as_deref(),
            Some("NVIDIA GeForce RTX 3070 Ti Laptop GPU")
        );
        assert_eq!(
            pci_name(db, "0x1002", "0x1681").as_deref(),
            Some("AMD Radeon 680M")
        );
        assert_eq!(pci_name(db, "0x1002", "0x9999"), None);
    }

    #[test]
    fn parses_edid() {
        // Header, BOE id, 2560×1600 DTD (282.67 MHz, 344×215 mm), range limits 60–165 Hz and
        // two text strings, as on the 82RG panel.
        let mut b = vec![0u8; 128];
        b[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        b[8] = 0x09;
        b[9] = 0xe5;
        b[21] = 34;
        b[22] = 21;
        let dtd = [
            0x6b, 0x6e, 0x00, 0xa0, 0xa0, 0x40, 0x84, 0x60, 0, 0, 0, 0, 0x58, 0xd7, 0x10, 0, 0, 0,
        ];
        b[54..72].copy_from_slice(&dtd);
        let mut range = [0u8; 18];
        range[3] = 0xfd;
        range[5] = 60;
        range[6] = 165;
        b[72..90].copy_from_slice(&range);
        let mut t1 = [0u8; 18];
        t1[3] = 0xfe;
        t1[5..18].copy_from_slice(b"BOE CQ\n      ");
        b[90..108].copy_from_slice(&t1);
        let mut t2 = [0u8; 18];
        t2[3] = 0xfe;
        t2[5..18].copy_from_slice(b"NE160QDM-NY1\n");
        b[108..126].copy_from_slice(&t2);
        let e = Edid::parse(&b).unwrap();
        assert_eq!(e.manufacturer.as_deref(), Some("BOE"));
        assert_eq!(e.preferred, Some((2560, 1600)));
        assert_eq!(e.max_hz, Some(165));
        assert_eq!(e.display_name().as_deref(), Some("BOE NE160QDM-NY1"));
        assert!((e.diagonal_in.unwrap() - 15.97).abs() < 0.05);
        assert!(Edid::parse(&[0; 64]).is_none());
    }

    #[test]
    fn what_each_gpu_is_and_where_the_battery_is() {
        use legion_control_core::fake::FakeLaptop;
        let roles = |laptop: &FakeLaptop| {
            let mut gpus: Vec<(String, GpuRole)> = read_gpus(laptop.sysfs())
                .into_iter()
                .map(|gpu| (gpu.name, gpu.role))
                .collect();
            gpus.sort_by(|a, b| a.0.cmp(&b.0));
            gpus.into_iter().map(|(_, role)| role).collect::<Vec<_>>()
        };
        // Intel and NVIDIA, also in dGPU-only mode, where the NVIDIA GPU is the boot display.
        let laptop = FakeLaptop::new("83f5");
        let hybrid = roles(&laptop);
        laptop.put("/sys/bus/pci/devices/0000:02:00.0/boot_vga", "1");
        laptop.put("/sys/bus/pci/devices/0000:00:02.0/boot_vga", "0");
        assert_eq!(roles(&laptop), hybrid);
        assert_eq!(hybrid.len(), 2);
        let gpus = read_gpus(laptop.sysfs());
        assert_eq!(gpus[0].role, GpuRole::Discrete, "discrete first");
        assert_eq!(gpus[1].role, GpuRole::Integrated);
        // An AMD processor alone.
        let laptop = FakeLaptop::new("no-dgpu");
        assert_eq!(roles(&laptop), [GpuRole::Integrated]);
        // The battery of the LOQ is BAT1.
        let laptop = FakeLaptop::new("loq-bat1");
        let battery = read_battery(laptop.sysfs()).unwrap();
        assert_eq!(battery.cycles, None);
        assert_eq!(battery.full_wh, Some(57.0));
    }
}
