//! The texts of the System page. The plain-text report of "Copy all" and the exported sensor readings use
//! them, too, but in English ([`i18n::in_english`]): they are for bug reports.
//!
//! Translators: System page

use std::time::Duration;

use super::{
    module::{Dkms, NotLoaded},
    sensors::{Kind, What},
    updater::Updater,
};
use crate::{
    i18n::{self, texts, tr, trn, verbatim},
    strings::{self as app, thousands},
};

// ---- this laptop ----
texts! {
    /// Heading above what the laptop is made of.
    pub const THIS_LAPTOP: &str = "This laptop";
    /// Button.
    pub const COPY_ALL: &str = "Copy all";
    /// On the button for a moment after a click.
    pub const COPIED: &str = "Copied";
    /// Tooltip of the button “Copy all”. The copied text is in English.
    pub const COPY_ALL_TIP: &str =
        "Copies everything below except the serial number, for a bug report";
    /// Heading: the laptop as a whole.
    pub const GROUP_DEVICE: &str = "Device";
    /// Heading: the parts of the laptop.
    pub const GROUP_COMPONENTS: &str = "Components";
    /// Heading.
    pub const GROUP_SOFTWARE: &str = "Software";
    /// In place of values that are being read.
    pub const READING: &str = "Reading…";

    /// Above the name of the laptop's model.
    pub const KEY_MODEL: &str = "Model";
    /// Above a short code such as “82RG”.
    pub const KEY_MACHINE_TYPE: &str = "Machine type";
    pub const KEY_SERIAL: &str = "Serial number";
    pub const KEY_BATTERY: &str = "Battery";
    /// The CPU.
    pub const KEY_CPU: &str = "Processor";
    /// Above the name of the dedicated GPU.
    pub const KEY_DGPU: &str = "Discrete graphics";
    /// Above the name of the GPU that is part of the processor.
    pub const KEY_IGPU: &str = "Integrated graphics";
    pub const KEY_DISPLAY: &str = "Built-in display";
    pub const KEY_OS: &str = "Operating system";
    /// Above the version of Linux itself.
    pub const KEY_KERNEL: &str = "Kernel";
    /// The part of the app that runs in the background with administrator rights.
    pub const KEY_SERVICE: &str = "System service";
    /// The part of the app that is a driver.
    pub const KEY_MODULE: &str = "Kernel module";

    /// Button next to the hidden serial number.
    pub const SERIAL_SHOW: &str = "serial number" | "Show";
    /// Button next to the serial number.
    pub const SERIAL_HIDE: &str = "serial number" | "Hide";
    /// In place of the serial number.
    pub const SERIAL_ROOT_ONLY: &str = "Only readable with administrator rights";
    /// Tooltip. “Copy all” is a button.
    pub const SERIAL_SHOW_TIP: &str = "The serial number is never included in “Copy all”";

    /// Under “System service”.
    pub const SERVICE_NOT_RUNNING: &str = "system service" | "Not running";
    /// Under “System service”.
    pub const SERVICE_CONNECTING: &str = "Connecting…";
    /// Under “System service”. legion-controld is the name of a program.
    pub const SERVICE_DETAIL: &str = "legion-controld · changes settings for the app";
    /// Under “Kernel module”.
    pub const MODULE_LOADED: &str = "Loaded · sensors and firmware settings";
    /// Under “Kernel module”.
    pub const MODULE_NOT_LOADED: &str = "Not loaded · fan speeds are unavailable";
    /// Under “Kernel module”: Secure Boot refuses the module until the key it is signed with is
    /// enrolled, which waits for the next start. The blue screen is shim's MokManager, in English;
    /// “Enroll MOK” is one of its menu entries and stays in English.
    pub const MODULE_KEY_PENDING: &str = "Not loaded · Secure Boot loads it once its key is \
         enrolled: restart, choose “Enroll MOK” in the blue screen and type the password you chose \
         when installing";
    /// Under “Kernel module”: Secure Boot refuses the module, and no key it could be enrolled with
    /// was found.
    pub const MODULE_SECURE_BOOT: &str =
        "Not loaded · Secure Boot loads it only once the key it is signed with is enrolled";
    /// Under “Kernel module”: this laptop model doesn't use the app's driver.
    pub const MODULE_NOT_USED: &str = "Not used on this model";
    /// Under “LenovoLegionLinux” (the name of another program, whose driver is legion_laptop):
    /// its driver is loaded but works with nothing on this laptop, so the app keeps every setting
    /// (Ubuntu 26.04's version of it does so on Linux 7.0).
    pub const LLL_IDLE: &str =
        "Loaded, but not in use on this laptop · this app keeps all its functions";
    /// Under “LenovoLegionLinux”, on a laptop where this app could offer these settings: its driver
    /// works with this laptop and changes them too, so the app leaves them alone while it does.
    /// “Custom” is a thermal mode.
    pub const LLL_BOUND: &str =
        "In use · Custom mode, the fan curve and the GPU modes stay off while it is in use";
    /// Under “LenovoLegionLinux”: as above, and its driver took the part of the firmware that the
    /// thermal modes go through before Linux's own driver could, so no thermal mode can be chosen
    /// for as long as the laptop runs this time (at the next start the same may happen again).
    /// GameZone is the name of that part of the firmware; keep it. “Custom” is a thermal mode.
    pub const LLL_HOLDS_GAMEZONE: &str = "In use and holds GameZone · no thermal modes in this \
         start; Custom mode, the fan curve and the GPU modes stay off";
    /// Under “LenovoLegionLinux”, on a laptop where this app offers only what Linux's own drivers
    /// do: its driver works with this laptop.
    pub const LLL_IN_USE: &str = "LenovoLegionLinux" | "In use";
    /// Under “LenovoLegionLinux”, on such a laptop: its driver works with this laptop, and this app
    /// reads the temperatures and fan speeds it shows, never changing them. “Performance & cooling”
    /// is a page of the app.
    pub const LLL_IN_USE_SENSORS: &str =
        "In use · its sensors are read on the Dashboard and the Performance & cooling page";
    /// Under “LenovoLegionLinux”, on such a laptop: its driver took the part of the firmware that
    /// the thermal modes go through before Linux's own driver could, so no thermal mode can be
    /// chosen for as long as the laptop runs this time (at the next start the same may happen
    /// again). GameZone is the name of that part of the firmware; keep it.
    pub const LLL_HOLDS_GAMEZONE_ONLY: &str =
        "In use and holds GameZone · no thermal modes in this start";
    /// Under the name of this app.
    pub const APP_DETAIL: &str = "Unofficial, not affiliated with Lenovo";

    /// State of the dedicated GPU, after its driver and “ · ”.
    pub const GPU_AWAKE: &str = "GPU" | "awake";
    /// State of the dedicated GPU, after its driver and “ · ”.
    pub const GPU_SLEEPING: &str = "GPU" | "sleeping to save power";
    /// State of the dedicated GPU, after its driver and “ · ”.
    pub const GPU_OFF: &str = "GPU" | "turned off";
    /// After the state of a GPU and “ · ”: the laptop's screen is connected to it.
    pub const GPU_DRIVES_PANEL: &str = "drives the built-in display";
}
pub const KEY_BIOS: &str = verbatim!("BIOS");
pub const SERIAL_MASK: &str = "••••••••";

pub fn model_value(vendor: Option<&str>, model: &str) -> String {
    match vendor {
        Some(v) if !model.to_lowercase().starts_with(&v.to_lowercase()) => format!("{v} {model}"),
        _ => model.to_owned(),
    }
}

/// Under the version of the BIOS. {date} is "5 Dec 2024".
pub fn bios_detail(date: Option<&str>, release: Option<&str>, ec: Option<&str>) -> String {
    const EC: &str = verbatim!("EC");
    let date = date.map(|date| tr!("Released {date}", date));
    let release = release.map(|version| format!("{KEY_BIOS} {version}"));
    let ec = ec.map(|version| format!("{EC} {version}"));
    parts([date, release, ec])
}

fn parts<const N: usize>(parts: [Option<String>; N]) -> String {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    parts.join(" · ")
}

/// Under the name of the processor: "8 cores · 16 threads · boost up to 4 925 MHz". Cores and threads are its
/// parts, the boost is its highest clock speed.
// `boost_mhz`: the model's stock maximum boost (hardware profile), or what the kernel reports when there is no
// profile. `bios_oc_mhz`: the maximum the firmware reports with the BIOS's CPU overclock on.
pub fn cpu_detail(
    cores: Option<u32>,
    threads: Option<u32>,
    boost_mhz: Option<u32>,
    bios_oc_mhz: Option<u32>,
) -> String {
    let boost = boost_mhz.map(|boost| {
        let clock = app::mhz(boost);
        match bios_oc_mhz.filter(|oc| *oc > boost) {
            Some(oc) => tr!(
                // Translators: {overclocked} is a number such as "5 125".
                "boost up to {clock} ({overclocked} reported with the BIOS overclock)",
                clock,
                overclocked = thousands(oc.into())
            ),
            None => tr!("boost up to {clock}", clock),
        }
    });
    parts([
        cores.map(|n| trn!(n, "{n} core", "{n} cores")),
        threads.map(|n| trn!(n, "{n} thread", "{n} threads")),
        boost,
    ])
}

/// Under the name of a GPU. {name} is the name of a driver, such as “nvidia”.
pub fn gpu_detail(driver: Option<&str>, state: Option<&str>) -> String {
    let driver = match driver {
        Some(name) => tr!("{name} driver", name),
        None => tr!("no driver loaded").to_owned(),
    };
    parts([Some(driver), state.map(str::to_owned)])
}

/// Under the size of the memory. {usable} is "14.3 GB".
// RAM is sold in binary gigabytes (16 GB of RAM = 16 GiB), as on the Dashboard.
pub fn memory_detail(usable_gib: f64) -> String {
    tr!(
        "{usable} usable · the rest is set aside at start-up",
        usable = app::gigabytes(usable_gib, 1)
    )
}

/// The built-in display: "16.0″ · 2560 × 1600 · up to 165 Hz".
pub fn display_value(
    diagonal_in: Option<f64>,
    width: u32,
    height: u32,
    max_hz: Option<u32>,
) -> String {
    parts([
        diagonal_in.map(|d| format!("{}″", i18n::decimal(d, 1))),
        Some(format!("{width} × {height}")),
        // Translators: {rate} is "165 Hz".
        max_hz.map(|rate| tr!("up to {rate}", rate = app::hz(rate))),
    ])
}

pub fn display_detail(name: Option<&str>, connector: &str) -> String {
    match name {
        Some(n) => format!("{n} · {connector}"),
        None => connector.to_owned(),
    }
}

/// Under the name of the battery: "71.6 of 80 Wh (89 %) · 214 cycles". How much energy it holds now, and how
/// much when it was new; a cycle is one full charge.
pub fn battery_detail(
    design_wh: Option<f64>,
    full_wh: Option<f64>,
    cycles: Option<u32>,
    technology: Option<&str>,
) -> String {
    let energy = match (design_wh, full_wh) {
        // Rounded down, as on the Battery page, so health never looks better than the
        // capacities next to it ("71.6 of 80 Wh" is 89.5 %, shown as 89 %).
        (Some(design), Some(full)) if design > 0.0 => Some(tr!(
            "{full} of {design}\u{a0}Wh ({percent})",
            full = i18n::decimal(full, 1),
            design = i18n::decimal(design, 0),
            percent = app::percent((full / design * 100.0).floor())
        )),
        // Translators: How much energy the battery held when it was new.
        (Some(design), None) => Some(tr!(
            "{design}\u{a0}Wh design",
            design = i18n::decimal(design, 0)
        )),
        _ => None,
    };
    parts([
        energy,
        cycles.map(|n| trn!(n, "{n} cycle", "{n} cycles", n = thousands(n.into()))),
        technology.map(str::to_owned),
    ])
}

pub fn desktop_detail(desktop: Option<&str>, session: Option<&str>) -> String {
    parts([desktop, session].map(|p| p.map(str::to_owned)))
}

/// Under “System service”.
pub fn service_value(version: Option<&str>) -> String {
    match version {
        Some(version) => tr!("{version} · running", version),
        None => tr!("system service" | "Running").to_owned(),
    }
}

/// Under “Kernel module” or “Sensors module” while it is not loaded: what keeps it away, and what to do. {kernel} is
/// the version of Linux, {package} and {command} are the names of a package and a command, {log}
/// the name of a file; they stay as they are. The blue screen is shim's MokManager, in English;
/// “Enroll MOK” is one of its menu entries and stays in English.
pub fn module_not_loaded(why: Option<&NotLoaded>, dkms: &Dkms) -> String {
    match why {
        None | Some(NotLoaded::NotInstalled) => MODULE_NOT_LOADED().to_owned(),
        Some(NotLoaded::NotBuilt { kernel, package }) => tr!(
            "Not loaded · it isn’t built for Linux {kernel}: install {package}, then restart the \
             laptop",
            kernel,
            package
        ),
        // Translators: DKMS is the program that builds the kernel module.
        Some(NotLoaded::BuildFailed {
            kernel,
            version,
            log,
        }) => tr!(
            "Not loaded · DKMS couldn’t build it for Linux {kernel}: please report it with {log}. \
             To try again, run {command}, then restart the laptop",
            kernel,
            log,
            command = format!("sudo dkms install {}/{version} -k {kernel}", dkms.package)
        ),
        Some(NotLoaded::KeyPending) => dkms.key_pending().to_owned(),
        Some(NotLoaded::KeyNotEnrolled { command }) => tr!(
            "Not loaded · Secure Boot loads it only once its key is enrolled: run {command}, choose \
             a password, restart, then choose “Enroll MOK” in the blue screen and type that \
             password",
            command
        ),
        Some(NotLoaded::SecureBoot) => MODULE_SECURE_BOOT().to_owned(),
        Some(NotLoaded::Installed) => tr!(
            "Not loaded · it loads at the next start, or now with {command}",
            command = dkms.load
        ),
    }
}

/// A month in a date such as "5 Dec 2024", as short as your language writes it there.
fn month_name(month: u32) -> &'static str {
    match month {
        1 => tr!("month" | "Jan"),
        2 => tr!("month" | "Feb"),
        3 => tr!("month" | "Mar"),
        4 => tr!("month" | "Apr"),
        5 => tr!("month" | "May"),
        6 => tr!("month" | "Jun"),
        7 => tr!("month" | "Jul"),
        8 => tr!("month" | "Aug"),
        9 => tr!("month" | "Sep"),
        10 => tr!("month" | "Oct"),
        11 => tr!("month" | "Nov"),
        12 => tr!("month" | "Dec"),
        _ => "?",
    }
}

/// A date: "5 Dec 2024". {month} is the month's short name. Put the three in the order of your language.
pub fn date(year: i32, month: u32, day: u32) -> String {
    tr!("{day} {month} {year}", day, month = month_name(month), year)
}

/// Heading of the plain-text report behind "Copy all".
pub fn report_title(version: &str) -> String {
    format!(verbatim!("Legion Control {} · system information"), version)
}

// ---- firmware updates ----
// fwupd: the program that updates firmware on Linux.
texts! {
    /// Button.
    pub const CHECK_AGAIN: &str = "Check again";
    /// Tooltip of a button such as “Open Firmware Updater”.
    pub const OPEN_UPDATER_TIP: &str = "Firmware updates are installed there, when you choose to";
    /// On that button for a moment: the app couldn't be opened.
    pub const OPEN_UPDATER_FAILED: &str = "Couldn’t open it";
    /// Above a command to copy.
    // `updater::COMMAND`, where no updater is installed.
    pub const FW_COMMAND: &str = "To install updates, run this in a terminal";
    /// Button next to a command.
    pub const COPY: &str = "Copy";
    /// fwupd is the name of a program.
    pub const FW_CHECKING: &str = "Asking fwupd for updatable devices…";
    /// fwupd is the name of a program.
    pub const FW_NOT_INSTALLED: &str = "fwupd isn’t installed";
    /// LVFS is the name of a service, fwupd of a program. Distribution: such as Ubuntu or Fedora.
    pub const FW_NOT_INSTALLED_BODY: &str = "Firmware updates on Linux come from the LVFS through \
         fwupd. Install your distribution’s fwupd package to see them here.";
    /// fwupd is the name of a program.
    pub const FW_FAILED: &str = "fwupd didn’t answer";
    /// fwupd is the name of a program.
    pub const FW_NO_DEVICES: &str = "fwupd found no device it can update on this laptop.";
    /// Under the list. fwupd is the name of a program, Legion Control of this app.
    pub const FW_READ_ONLY: &str =
        "This list only reads what fwupd reports. Legion Control never installs firmware itself.";
    pub const FW_UPDATE_WARNING: &str = "Before you install a firmware update: plug the laptop in and \
         don’t turn it off until it has finished.";
    /// Badge of a device: its firmware is the newest. At most about 18 letters.
    pub const FW_UP_TO_DATE: &str = "Up to date";
    /// Badge of a device. At most about 18 letters.
    // For a release whose version is fwupd's bare integer (nothing readable to show).
    pub const FW_UPDATE_AVAILABLE: &str = "Update available";
    /// Badge of a device: nobody publishes firmware for it. At most about 18 letters.
    pub const FW_NO_RELEASES: &str = "No releases";
    /// Tooltip of “No releases”. LVFS is the name of a service.
    pub const FW_NO_RELEASES_TIP: &str = "The LVFS publishes no firmware for this device";
    /// Badge of a device: whether it has an update is not known. At most about 18 letters.
    pub const FW_CANT_CHECK: &str = "Can’t check";
    /// Under the name of a device, after “ · ”: the update needs the charger.
    pub const FW_NEEDS_AC: &str = "needs AC power";
    /// Under the name of a device, after “ · ”: the update.
    pub const FW_NEEDS_REBOOT: &str = "installs on restart";
    /// Tooltip of a device's version. fwupd is the name of a program.
    // Shown as it is, because nothing better is known.
    pub const FW_NUMERIC_VERSION_TIP: &str =
        "Raw version number, as the firmware reports it to fwupd";
}

/// Button that opens another app. Use the app's name in your language.
pub fn open_updater(updater: Updater) -> &'static str {
    match updater {
        // Translators: “Firmware Updater” is an app of Ubuntu.
        Updater::Ubuntu => tr!("Open Firmware Updater"),
        // Translators: “Firmware” is an app of GNOME.
        Updater::GnomeFirmware => tr!("Open Firmware"),
        // Translators: “Software” is an app of GNOME.
        Updater::GnomeSoftware => tr!("Open Software"),
    }
}

/// Under the heading “Firmware updates”: "Checked with fwupd 2.0.8 · LVFS metadata from 5 Dec 2024". fwupd is the
/// name of a program, LVFS of a service. The metadata is the list of updates that was downloaded last.
pub fn fw_caption(daemon_version: Option<&str>, metadata: Option<&str>) -> String {
    let checked = match daemon_version {
        Some(version) => tr!("Checked with fwupd {version}", version),
        None => tr!("Checked with fwupd").to_owned(),
    };
    let metadata = match metadata {
        Some(date) => tr!("LVFS metadata from {date}", date),
        None => tr!("no LVFS metadata downloaded yet").to_owned(),
    };
    format!("{checked} · {metadata}")
}

/// Badge of a device: there is newer firmware.
pub fn fw_available(version: &str) -> String {
    tr!("{version} available", version)
}

/// Tooltip of a badge such as “1.2.3 available”. {date} is "5 Dec 2024".
pub fn fw_release_tip(version: &str, date: Option<&str>, summary: Option<&str>) -> String {
    let release = match date {
        Some(date) => tr!("Version {version}, released {date}", version, date),
        None => tr!("Version {version}", version),
    };
    match summary {
        Some(summary) => format!("{release}\n{summary}"),
        None => release,
    }
}

/// Tooltip of a version. {version} is a long number. fwupd is the name of a program.
// Shown in place of fwupd's bare integer.
pub fn fw_raw_version_tip(raw: &str) -> String {
    tr!(
        "fwupd reports this firmware as version {version}, a raw number from the UEFI firmware table",
        version = raw
    )
}

/// Under the list: "9 devices report to fwupd · none has an update · 11 more get no updates through fwupd". fwupd is
/// the name of a program.
pub fn fw_footer(updatable: usize, updates: usize, others: usize) -> String {
    let devices = trn!(
        updatable,
        "{n} device reports to fwupd",
        "{n} devices report to fwupd"
    );
    let updates = match (updatable, updates) {
        // Translators: The one device.
        (1, 0) => tr!("it has no update").to_owned(),
        // Translators: None of the devices.
        (_, 0) => tr!("none has an update").to_owned(),
        // Translators: That many of the devices.
        (_, n) => trn!(n, "{n} has an update", "{n} have an update"),
    };
    let others = (others > 0).then(|| {
        trn!(
            others,
            "{n} more gets no updates through fwupd",
            "{n} more get no updates through fwupd"
        )
    });
    parts([Some(devices), Some(updates), others])
}

pub fn fw_device_caption(vendor: Option<&str>, summary: Option<&str>, notes: &[&str]) -> String {
    let parts: Vec<&str> = vendor.into_iter().chain(summary).collect();
    [&parts, notes].concat().join(" · ")
}

// ---- sensors ----
texts! {
    /// Heading above temperatures and fan speeds.
    pub const SENSORS: &str = "Sensors";
    /// Button. The dots say that a dialog opens.
    pub const EXPORT: &str = "Export…";
    /// The button while it works.
    pub const EXPORTING: &str = "Exporting…";
    /// On the button for a moment: the file was written.
    pub const EXPORTED: &str = "file" | "Saved";
    /// Title of the dialog that asks where to save the file.
    pub const EXPORT_TITLE: &str = "Export sensor readings";
    /// On the button for a moment.
    pub const EXPORT_FAILED: &str = "Couldn’t save the file";
    /// The file is in English.
    pub const SENSORS_FOOTER: &str =
        "The exported text file also lists voltages, power and clock readings.";
    pub const SENSORS_NONE: &str = "The kernel reports no temperature or fan sensors.";
    /// Tooltip.
    pub const NO_DATA_TIP: &str = "The sensor reports no reading right now";
    /// Tooltip.
    pub const SLEEPING_TIP: &str = "The device is asleep; reading it would wake it up";
    /// Tooltip. EC: embedded controller, a chip of the laptop. It stays “EC”.
    pub const GPU_SLEEPING_TIP: &str = "The discrete GPU is asleep, so the EC has no reading";
}

/// Under the heading “Sensors”.
pub fn sensors_sub(every: Duration) -> String {
    match every.as_secs() {
        1 => tr!(
            "Every temperature and fan speed the kernel reports · updates every second while this \
             page is open"
        )
        .to_owned(),
        n => trn!(
            n,
            // Translators: {n} is 2 or 5.
            "Every temperature and fan speed the kernel reports · updates every {n} second while \
             this page is open",
            "Every temperature and fan speed the kernel reports · updates every {n} seconds while \
             this page is open"
        ),
    }
}

/// Tooltip of the button “Export…”. {error} is the system's message.
pub fn export_failed(error: &str) -> String {
    tr!("Couldn’t save the file: {error}", error)
}

/// A device with sensors.
pub fn chip_description(driver: &str, what: &What) -> Option<String> {
    let name = match (driver, what) {
        ("spd5118" | "jc42", What::Slot(slot)) => {
            // Translators: A part of the laptop's memory. {slot} is its number.
            return Some(tr!("Memory module {slot}", slot));
        }
        ("nvme", What::Model(model)) => return Some(format!("{} · {model}", nvme_drive())),
        // Translators: The GPU that is part of the processor.
        ("i915" | "xe", What::IntegratedGpu) => tr!("Integrated graphics (Intel)"),
        // Translators: A dedicated GPU of Intel.
        ("i915" | "xe", What::DiscreteGpu) => tr!("Discrete graphics (Intel)"),
        // Translators: The GPU that is part of the processor.
        ("amdgpu", What::IntegratedGpu) => tr!("Integrated graphics (AMD)"),
        // Translators: The dedicated GPU.
        ("amdgpu", What::DiscreteGpu) => tr!("Discrete graphics (AMD)"),
        // Translators: A chip of the laptop.
        ("legion_control", _) => tr!("Embedded controller"),
        // Translators: The fan speeds that the laptop's firmware reports through a driver of the
        // kernel (Linux 7.0 and newer).
        ("lenovo_wmi_other", _) => tr!("Fans (firmware)"),
        ("legion_hwmon", _) => app::lll_sensors(),
        ("legion_control_sensors", _) => SENSORS_MODULE(),
        ("k10temp", _) => tr!("Processor (AMD)"),
        ("coretemp", _) => tr!("Processor (Intel)"),
        ("amdgpu", _) => tr!("AMD graphics"),
        ("nouveau", _) => tr!("NVIDIA graphics"),
        ("nvme", _) => nvme_drive(),
        // Translators: A temperature of the laptop as its firmware reports it. ACPI stays.
        ("acpitz", _) => tr!("ACPI thermal zone"),
        ("spd5118" | "jc42", _) => tr!("Memory module"),
        ("drivetemp", _) => tr!("SATA drive"),
        ("BAT0" | "BAT1", _) => KEY_BATTERY(),
        // Translators: The charger of the laptop.
        ("ADP0" | "ADP1" | "AC", _) => tr!("Power adapter"),
        ("ucsi_source_psy_USBC000:001", _) => tr!("USB-C port"),
        _ if ["iwlwifi_1", "mt79", "ath1"]
            .iter()
            .any(|d| driver.starts_with(d)) =>
        {
            tr!("Wi-Fi adapter")
        }
        _ => return None,
    };
    Some(name.to_owned())
}

/// A disk.
fn nvme_drive() -> &'static str {
    tr!("NVMe drive")
}

/// A sensor without a name, by its number. At most about 24 letters with the number.
pub fn channel(kind: Kind, number: u32) -> String {
    match kind {
        Kind::Temp => tr!("Temperature {number}", number),
        Kind::Fan => app::fan(number),
        // Translators: In watts.
        Kind::Power => tr!("Power {number}", number),
        Kind::Volt => tr!("Voltage {number}", number),
        // Translators: Electric current, in amperes.
        Kind::Current => tr!("Current {number}", number),
        // Translators: The speed at which a chip works, in MHz.
        Kind::Freq => tr!("Clock {number}", number),
    }
}

/// Tooltip of a sensor: the highest value that is normal, such as "75.9 °C".
pub fn limit_max(value: &str) -> String {
    tr!("max {value}", value)
}

/// Tooltip of a sensor: from this value on it is dangerous for the device.
pub fn limit_critical(value: &str) -> String {
    tr!("critical {value}", value)
}

/// A value with its unit. Use the unit as your language writes it.
pub fn value(kind: Kind, v: f64) -> String {
    let whole = v.max(0.0).round();
    match kind {
        Kind::Temp => tr!("{value} °C", value = i18n::decimal(v, 1)),
        // Translators: The speed of a fan: revolutions per minute.
        Kind::Fan => tr!("{value} RPM", value = thousands(whole as u64)),
        Kind::Power => app::watts(v, 1),
        Kind::Volt => tr!("{value} V", value = i18n::decimal(v, 3)),
        Kind::Current => tr!("{value} A", value = i18n::decimal(v, 2)),
        Kind::Freq => app::mhz(whole as u32),
    }
}

// The exported file, always in English.
pub const NO_DATA: &str = verbatim!("no data");
pub const NOT_READ: &str = verbatim!("not read (device asleep)");
pub const NO_READINGS: &str = verbatim!("(no readings)");

pub fn export_file_name(date: &str) -> String {
    format!("legion-control-sensors-{date}.txt")
}

pub fn export_title(version: &str, when: &str) -> String {
    format!(
        verbatim!("Legion Control {} · sensor readings · {}"),
        version, when
    )
}

// ---- the model report ----
// The dialog “Send my model’s data”: what the app reads about the laptop, to post it on GitHub. The
// report itself is in English.
texts! {
    /// In the dialog, under the text that explains it.
    pub const REPORT_PRIVACY: &str = "The list has no serial numbers, network addresses or personal \
         names. The issue on GitHub is public and shows your GitHub name.";
    /// What a screen reader calls the box with the report's text.
    pub const REPORT_TEXT: &str = "Model report";
    /// Button. The dots say that a dialog opens.
    pub const REPORT_SAVE: &str = "Save…";
    /// Button: opens GitHub, the website where the report is posted, in the browser.
    pub const REPORT_OPEN_GITHUB: &str = "Open GitHub";
    /// Tooltip of “Open GitHub”.
    pub const REPORT_GITHUB_TIP: &str =
        "Opens the form for a new report in your browser. Paste the text there.";
    /// Under the report, after a click on “Copy”.
    pub const REPORT_COPIED: &str = "Copied. Paste it into the form on GitHub.";
    /// Title of the dialog that asks where to save the file.
    pub const REPORT_SAVE_TITLE: &str = "Save the model report";
}

/// The first text of the dialog “Send my model’s data”. {app} is the name of this app.
pub fn report_intro() -> String {
    tr!(
        "This helps us check what works on your model. It does not turn on new functions. {app} \
         only read what is shown below and changed nothing. Nothing is sent until you post it \
         yourself.",
        app = app::APP_NAME
    )
}

// ---- the firmware test ----
// The dialog “Test my laptop”: the app's system service reads the laptop's firmware tables (the
// descriptions of its hardware that the BIOS gives the system) and compares the code of the
// functions the app could use with versions it knows. It calls none of them and changes nothing.
texts! {
    /// Title of the dialog.
    pub const TEST_MY_LAPTOP: &str = "Test my laptop";
    /// The first text of the dialog. Legion Control is the name of this app.
    pub const FWTEST_INTRO: &str = "Legion Control reads this laptop’s firmware tables and \
         compares the parts it would use with versions it knows. No firmware function is called, \
         nothing is written to the firmware and nothing is sent.";
    /// Under the first text. “Send my model’s data” is the other dialog of this page; its model
    /// data is the same. Fingerprints: short codes computed from the firmware's code. Fields: the
    /// places where the firmware keeps its values.
    pub const FWTEST_PRIVACY: &str = "The result holds the same model data as “Send my model’s \
         data”, fingerprints of firmware code that are the same on every laptop with this BIOS, \
         and the names of the firmware fields that code uses. You decide whether to post it.";
    /// Under the text above, only where the sensors module is turned on or loaded. The result:
    /// the one of the firmware test. The sensors module is a part of Legion Control (see “Sensors
    /// module”); its readings are fan speeds and temperatures.
    pub const FWTEST_SENSORS_PRIVACY: &str = "The result also holds the state of the sensors \
         module: its version, whether it is turned on, loaded or stopped, whether it knows this \
         firmware, and which readings it has, without their values.";
    /// Button: starts the test.
    pub const FWTEST_RUN: &str = "Run the test";
    /// While the test runs.
    pub const FWTEST_RUNNING: &str = "Reading the firmware tables…";
    /// In the dialog, and the tooltip of the button “Test my laptop…”, while the system service
    /// does not run. Legion Control is the name of this app.
    pub const FWTEST_NEEDS_SERVICE: &str = "Needs the Legion Control service.";
    /// In the dialog: the system service is older than this test. Legion Control is the name of
    /// this app.
    pub const FWTEST_SERVICE_TOO_OLD: &str = "Update the Legion Control service to run this test.";
    /// In the dialog: the system service gave no result. The test can be run again.
    pub const FWTEST_FAILED: &str = "The test could not finish. Try again later.";

    /// Under a function of the firmware. Legion Control is the name of this app.
    pub const V_RECOGNISED: &str = "Matches a version Legion Control knows";
    /// Under a function of the firmware: its code is known, and known to be unsafe to call.
    /// Legion Control is the name of this app.
    pub const V_AVOID: &str = "A known version Legion Control never calls";
    /// Under a function of the firmware. Legion Control is the name of this app.
    pub const V_DIFFERENT: &str = "Differs from the versions Legion Control knows";
    /// Under a function: this laptop's firmware does not have it.
    pub const V_MISSING: &str = "Not in this firmware";
    /// Under a function of the firmware: the test could not read or follow its code.
    pub const V_UNREADABLE: &str = "Could not be checked";
    /// Under a function that the app does without the firmware (a GPU mode).
    pub const V_NOT_FIRMWARE: &str = "Not a firmware function";
    /// A function of the firmware: it tells which thermal mode runs.
    pub const F_MODE_READ: &str = "Thermal mode readout";
    /// A function of the firmware: it tells which power adapter is plugged in.
    pub const F_ADAPTER_READ: &str = "Power adapter readout";
    /// A function of the firmware: the power limits of the dedicated GPU.
    pub const F_GPU_LIMITS: &str = "GPU power limits";
    /// Under the results.
    pub const FWTEST_NOTHING_CHANGES: &str = "These results turn nothing on. Functions that change \
         settings come in later versions, after tests on this model.";
    /// Above the results, on a laptop model the project tested, so that rows such as “Different
    /// version” do not alarm its owner. Legion Control is the name of this app.
    pub const FWTEST_TESTED_MODEL: &str = "Legion Control already supports this laptop with its \
         tested settings. These results only compare its firmware with the versions it knows.";
    /// Button: shows the result as text, to copy or save and post on GitHub. The dots say that
    /// more follows.
    pub const FWTEST_REPORT: &str = "Send the result…";

    /// A switch under the results: shows the fan speeds of a standard Linux driver on the
    /// Dashboard and the Performance & cooling page, where the test recognised the firmware's code
    /// for them. Experimental: not tested with this app on this model.
    pub const EXPERIMENTAL_FANS_SWITCH: &str = "Show experimental fan speeds";
    /// Under that switch. lenovo-wmi-other is the name of a driver of Linux; keep it. Legion
    /// Control is the name of this app.
    pub const EXPERIMENTAL_FANS_SUB: &str = "Read-only, from the standard lenovo-wmi-other driver. \
         Not tested with Legion Control on this model.";
    /// Under that switch, which can't be turned on: the test did not recognise the firmware's code
    /// for the fan speeds.
    pub const EXPERIMENTAL_FANS_BLOCKED: &str =
        "Not offered: the firmware does not match a known version.";
    /// Under that switch, which can't be turned on. lenovo-wmi-other is the name of a driver of
    /// Linux; keep it.
    pub const EXPERIMENTAL_FANS_NO_DRIVER: &str = "Not offered: the lenovo-wmi-other driver shows \
         no fan speeds here (it needs Linux 7.0 or later).";
    /// In the dialog, and under that switch: it was on, and went off by itself after a BIOS update.
    /// Run the test: the button “Run the test” of this dialog.
    pub const EXPERIMENTAL_FANS_RESET: &str = "Experimental fan speeds were turned off because \
         the BIOS changed. Run the test again to turn them back on.";
}

// ---- the sensors module ----
// A separate driver of this app that only reads: fan speeds and, on some models, temperatures of
// the laptop's firmware. It is off until the user runs a command in a terminal. These texts are in
// the dialog “Test my laptop”, under the heading “Sensors module”, and some of them in the list
// “Software” of the System page, under the same name.
texts! {
    /// Heading in the dialog “Test my laptop”, before a line under “Software”, and the name of its
    /// card under “Sensors”: a driver of this app that only reads fan speeds and temperatures.
    pub const SENSORS_MODULE: &str = "Sensors module";
    /// Under “Sensors module”, where the test found that it would show something on this laptop. A
    /// command to copy follows.
    pub const SENSORS_TURN_ON: &str = "Knows this laptop’s firmware and can show its fan speeds, \
         on some models its temperatures too. Read-only and experimental. To turn it on, run this \
         command in a terminal:";
    /// Above a command to copy.
    pub const SENSORS_TURN_OFF: &str = "To turn it off again:";
    /// Under the command that turns the sensors module on. Secure Boot is a setting of the BIOS;
    /// the name stays.
    pub const SENSORS_SECURE_BOOT: &str = "With Secure Boot on, the command may ask you to enroll \
         a key and restart the laptop. The readings then appear after the restart.";
    /// Under “Sensors module”, in the dialog “Test my laptop”: this test's result can be sent to
    /// the project.
    pub const SENSORS_UNKNOWN: &str = "Does not know this laptop’s firmware yet, so there is \
         nothing to turn on. The result of this test helps add it.";
    /// Under “Sensors module”.
    pub const SENSORS_NEEDS_LINUX_7: &str =
        "Knows this laptop’s firmware, but needs Linux 7.0 or newer.";
    /// Under “Sensors module”, which the user turned on: the running Linux is too old for it.
    pub const SENSORS_OLD_LINUX: &str = "Not loaded · it needs Linux 7.0 or newer";
    /// Under “Sensors module”: Secure Boot refuses it until the key it is signed with is enrolled,
    /// which waits for the next start. The blue screen is shim's MokManager, in English; “Enroll
    /// MOK” is one of its menu entries and stays in English. The user chose the password when
    /// turning the module on, in a terminal.
    pub const SENSORS_KEY_PENDING: &str = "Not loaded · Secure Boot loads it once its key is \
         enrolled: restart, choose “Enroll MOK” in the blue screen and type the password you chose \
         for it";
    /// Under “Sensors module”.
    pub const SENSORS_NOTHING_TO_SHOW: &str = "Loaded, but it has nothing to show on this laptop";
    /// Under “Sensors module”: it asks the laptop's firmware nothing more until the next start.
    pub const SENSORS_STOPPED: &str =
        "Stopped: the firmware answered too slowly. It starts again after a restart.";
    /// Under “Sensors module”, which is loaded. LenovoLegionLinux is the name of another program;
    /// keep it.
    pub const SENSORS_LLL: &str = "Not used while LenovoLegionLinux is in use";
    /// Under “Sensors module”, which is not loaded: the driver of LenovoLegionLinux (the name of
    /// another program; keep it) is, whether or not it works with this laptop.
    pub const SENSORS_LLL_LOADED: &str =
        "Can’t be used while LenovoLegionLinux is loaded: remove it and restart the laptop";
}

/// Under “Sensors module”: it is loaded and gives this many readings (fan speeds and temperatures).
pub fn sensors_loaded(readings: usize) -> String {
    trn!(readings, "Loaded · {n} reading", "Loaded · {n} readings")
}

// ---- compatibility ----
texts! {
    /// Heading above a list of features.
    pub const COMPAT: &str = "Compatibility";
    /// Legion Control is the name of the app.
    pub const COMPAT_SUB: &str =
        "What Legion Control can do on this laptop, and why some things are missing";
    /// Heading above features.
    pub const COMPAT_DETECTED: &str = "Detected on this laptop";
    pub const COMPAT_DETECTED_SUB: &str = "Read from the running system just now";
    /// Heading above features.
    pub const COMPAT_MODEL: &str = "Known for this model";
    pub const COMPAT_WAITING: &str = "Reading what this laptop supports…";

    /// Right of a feature. At most about 20 letters.
    pub const ST_SUPPORTED: &str = "feature" | "Supported";
    /// Right of a feature. At most about 20 letters.
    pub const ST_NOT_ON_MODEL: &str = "feature" | "Not on this model";
    /// Right of a feature. At most about 20 letters.
    pub const ST_UNAVAILABLE: &str = "feature" | "Unavailable";
    /// Right of a feature: nobody tested it on this model yet. At most about 20 letters.
    pub const ST_UNKNOWN: &str = "feature" | "Not tested";
    /// Right of a feature. At most about 20 letters.
    pub const ST_BIOS_ON: &str = "feature" | "Enabled in BIOS";
    /// Right of a feature: it was recognised in this laptop's firmware, but not tested with this
    /// app on this model. Also a badge next to fan speeds shown that way, on the Dashboard and the
    /// Performance & cooling page. At most about 20 letters.
    pub const ST_EXPERIMENTAL: &str = "feature" | "Experimental";

    /// A feature.
    pub const F_THERMAL: &str = "Thermal modes";
    /// A feature. “Custom” is a thermal mode.
    pub const F_CUSTOM: &str = "Custom mode and power limits";
    /// A feature.
    pub const F_BATTERY: &str = "Charging modes";
    /// A feature. EC: embedded controller, a chip of the laptop. It stays “EC”.
    pub const F_SENSORS: &str = "Fan speeds and EC temperatures";
    /// A feature: how fast the fans turn.
    pub const F_FAN_SPEEDS: &str = "Fan speeds";
    /// A feature. EC: embedded controller, a chip of the laptop. It stays “EC”.
    pub const F_EC_TEMPS: &str = "EC temperatures";
    /// A feature.
    pub const F_FULL_SPEED: &str = "Fans at full speed";
    /// A feature. Super is the key with the Windows logo.
    pub const F_WIN_LOCK: &str = "Super key lock";
    /// A feature. “dGPU only” is a GPU mode.
    pub const F_MUX: &str = "GPU mode switch (dGPU only)";
    /// A feature. “Hybrid-Auto” is a GPU mode; the name stays.
    pub const F_AUTO: &str = "Hybrid-Auto GPU mode";
    /// A feature. “iGPU only” is a GPU mode.
    pub const F_IGPU: &str = "iGPU-only GPU mode";
    /// A feature: higher clock speeds for the processor.
    pub const F_CPU_OC: &str = "CPU overclock";
    /// A feature: coloured light of the keys.
    pub const F_RGB: &str = "RGB keyboard lighting";
    /// A feature: a thermal mode of other laptops, with higher limits.
    pub const F_EXTREME: &str = "Extreme mode";
    /// A feature: the fans blow the dust out.
    pub const F_DUST: &str = "Dust cleaning";
    /// A feature: ready-made colour settings of the laptop's screen.
    pub const F_PANEL_MODES: &str = "Display colour modes";

    /// Under “Always-on USB charging” or “Fn lock”. ideapad-laptop is the name of a driver.
    pub const R_IDEAPAD: &str = "Through ideapad-laptop";
    /// Under “Fan speeds and EC temperatures”. legion_control_wmi is the name of a driver.
    pub const R_SENSORS: &str = "Read-only, through the legion_control_wmi kernel module";
    /// Under “Fan speeds”. lenovo-wmi-other is the name of a driver of Linux; Sensors is the card above
    /// on this page.
    pub const R_FAN_SPEEDS_FIRMWARE: &str =
        "Read-only, through the kernel’s lenovo-wmi-other driver: see Sensors";
    /// Under “Fan speeds”, where the user turned on the experimental fan speeds: the test “Test my
    /// laptop” recognised the firmware's code for them, but they were not tested with this app on
    /// this model.
    pub const R_FAN_SPEEDS_EXPERIMENTAL: &str =
        "Read-only · experimental · recognised in this laptop’s firmware";
    /// Under “Fan speeds” or “EC temperatures”, where the sensors module gives them: a separate
    /// driver of this app that only reads. Legion Control is the name of this app.
    pub const R_SENSORS_MODULE: &str =
        "Read-only · experimental · through Legion Control’s sensors module";
    /// Under “Fan speeds”, on a model whose fan readings are shown read-only on the Dashboard and the
    /// Performance & cooling page too, but were not tested with this app. lenovo-wmi-other is the name
    /// of a driver of Linux; Sensors is the card above on this page; “Performance & cooling” is a page
    /// of the app; Legion Control is the name of this app.
    pub const R_FAN_SPEEDS_UNTESTED: &str =
        "Read-only, through the kernel’s lenovo-wmi-other driver: see Sensors, the Dashboard and \
         the Performance & cooling page · not tested with Legion Control on this model";
    /// Under “Sensors through LenovoLegionLinux”: the temperatures and fan speeds of another program's
    /// driver are read, never changed; on this model they were not tested with this app. Sensors is
    /// the card above on this page; “Performance & cooling” is a page of the app; Legion Control is
    /// the name of this app.
    pub const R_SENSORS_LLL: &str =
        "Read-only: fan speeds and the GPU temperature on the Dashboard and the Performance & \
         cooling page, all of that module’s sensors under Sensors · not tested with Legion Control \
         on this model";
    /// Under a feature that the model has, but that doesn't work right now.
    pub const R_NOT_DETECTED: &str =
        "Not detected right now: needs this version’s kernel module and system service";
    /// Under “Custom mode and power limits”. The adapter that came with the laptop is meant.
    pub const R_CUSTOM: &str = "Power limits and a fan curve · only on the full-power adapter";
    /// Under “Custom mode and power limits”, where it has no fan curve. The adapter that came with the
    /// laptop is meant.
    pub const R_CUSTOM_MAINLINE: &str = "CPU power limits · only on the full-power adapter";
    /// Under “Fan curve”. “Custom” is a thermal mode.
    pub const R_FAN_CURVE: &str = "One curve with 10 levels, used while Custom mode runs";
    /// Under “Fans at full speed”.
    pub const R_FULL_SPEED: &str = "Both fans at maximum";
    /// Under “Display overdrive”. Panel: the laptop's screen.
    pub const R_OVERDRIVE: &str = "Panel overdrive on or off";
    /// Under “GPU mode switch (dGPU only)”. F2 is a key. “GPU working mode” and “Hybrid” are in BIOS setup, which
    /// is in English: they stay.
    pub const R_MUX: &str =
        "Applies after a restart · if the screen stays black: F2 › GPU working mode › Hybrid";
    /// Under “Hybrid-Auto GPU mode”. “Hybrid” is another GPU mode.
    pub const R_AUTO: &str =
        "Locks new programs out of the NVIDIA GPU on battery · no restart from or to Hybrid";
    /// Under “iGPU-only GPU mode”.
    pub const R_IGPU: &str = "Applies after a restart · the NVIDIA driver is not loaded";
    /// Under “CPU overclock”, with the verdict “Enabled in BIOS”. Legion Control is the name of the app.
    pub const R_CPU_OC: &str = "Read-only · as the BIOS reports it, not proof that it is applied. \
         It raises the CPU current limits in every mode; Legion Control doesn’t change it";
    /// Under “RGB keyboard lighting”.
    pub const R_RGB: &str = "Not supported by this app yet";
    /// Under “Extreme mode”.
    pub const R_EXTREME: &str = "The firmware of this model has no Extreme mode";
    /// Under “Dust cleaning”.
    pub const R_DUST: &str = "The firmware reports no dust-cleaning cycle";
    /// Under “Display colour modes”. Panel: the laptop's screen.
    pub const R_PANEL_MODES: &str = "The panel firmware reports no colour modes";
    /// Under a feature.
    pub const R_UNKNOWN_MODEL: &str = "Not tested on this model yet";
    /// Under a feature that the app leaves off on laptops it was not tested on.
    pub const R_OFF_UNTIL_TESTED: &str = "Stays off until it is tested on this model";
}

/// Under “Known for this model”. {model} is a short code such as “82RG”.
pub fn compat_model_sub(machine_type: Option<&str>) -> String {
    match machine_type {
        Some(model) => tr!("Measured by the project on the {model} it tested", model),
        None => tr!("This configuration was not tested yet").to_owned(),
    }
}

/// Under “Thermal modes”. {modes} is “Quiet, Balanced and Performance”. platform_profile is a name of the kernel.
pub fn r_thermal(modes: &[&str]) -> String {
    tr!(
        "{modes} through platform_profile",
        modes = app::name_list(modes, true)
    )
}

/// Under “Charging modes”. {modes} is “Normal, Conservation and Rapid”. charge_types is a name of the kernel.
pub fn r_battery(modes: &[&str]) -> String {
    tr!(
        "{modes} through the battery’s charge_types",
        modes = app::name_list(modes, true)
    )
}

/// Under “Keyboard backlight”: it can be off or as many levels bright.
pub fn r_backlight(levels: u32) -> String {
    match levels {
        // Translators: The keyboard backlight has one brightness only.
        1 => tr!("On or off").to_owned(),
        n => trn!(
            n,
            "Off and {n} brightness level",
            "Off and {n} brightness levels"
        ),
    }
}

/// Under “GPU overclock”: by how much the clock speeds of the GPU itself and of its memory can be raised, such
/// as "+150 MHz".
pub fn r_gpu_oc(core: u32, memory: u32, needs_full_adapter: bool) -> String {
    let up = |mhz| format!("+{}", app::mhz(mhz));
    let (core, memory) = (up(core), up(memory));
    if needs_full_adapter {
        tr!(
            // Translators: The adapter that came with the laptop is meant.
            "Core up to {core}, memory up to {memory} · needs the full-power adapter",
            core,
            memory
        )
    } else {
        tr!("Core up to {core}, memory up to {memory}", core, memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_values() {
        assert_eq!(date(2024, 12, 5), "5 Dec 2024");
        assert_eq!(value(Kind::Fan, 2000.0), "2 000 RPM");
        assert_eq!(value(Kind::Temp, 50.625), "50.6 °C");
        assert_eq!(value(Kind::Volt, 1.143), "1.143 V");
        assert_eq!(
            r_thermal(&["Quiet", "Balanced", "Performance"]),
            "Quiet, Balanced and Performance through platform_profile"
        );
        assert_eq!(
            model_value(Some("Lenovo"), "Legion 5 Pro 16ARH7H"),
            "Lenovo Legion 5 Pro 16ARH7H"
        );
        assert_eq!(
            model_value(Some("Lenovo"), "Lenovo Legion"),
            "Lenovo Legion"
        );
        assert_eq!(
            display_value(Some(15.97), 2560, 1600, Some(165)),
            "16.0″ · 2560 × 1600 · up to 165 Hz"
        );
        assert_eq!(
            fw_footer(9, 0, 11),
            "9 devices report to fwupd · none has an update · 11 more get no updates through fwupd"
        );
        assert_eq!(
            fw_footer(9, 1, 0),
            "9 devices report to fwupd · 1 has an update"
        );
        assert_eq!(
            battery_detail(Some(80.0), Some(71.6), Some(214), None),
            "71.6 of 80\u{a0}Wh (89 %) · 214 cycles"
        );
        assert_eq!(
            cpu_detail(Some(8), Some(16), Some(4925), Some(5125)),
            "8 cores · 16 threads · boost up to 4 925 MHz (5 125 reported with the BIOS overclock)"
        );
        assert_eq!(
            cpu_detail(None, None, Some(5169), None),
            "boost up to 5 169 MHz"
        );
    }
}
