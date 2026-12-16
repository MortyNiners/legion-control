//! The texts of the panels that the tiles of "System status" open, with the helpers that build values.
//!
//! Translators: Details under a tile of the Dashboard

use crate::{
    data::details::{DriveWarning, FanControl, HeldBack},
    i18n::{self, texts, tr},
    strings::{self as app, thousands},
};

texts! {
    /// While the first reading takes unusually long.
    pub const READING: &str = "Reading…";
    /// Before its value.
    pub const TEMPERATURE: &str = "Temperature";
    /// Before a percentage: how busy the processor or GPU is.
    pub const LOAD: &str = "Load";
}

// ---- CPU ----
texts! {
    /// Heading.
    pub const PROCESSOR: &str = "Processor";
    /// Before a temperature. More than about 28 letters take two lines.
    pub const PEAK: &str = "Highest in the last minute";
    /// Before a clock speed: "4.52 GHz".
    pub const TOP_CLOCK: &str = "Fastest core";
    /// Before what the processor or GPU uses, in watts.
    pub const PACKAGE_POWER: &str = "watts" | "Power";
    /// Tooltip of “Power”.
    pub const PACKAGE_POWER_TIP: &str = "The whole processor, its integrated graphics included";
    /// Tooltip of “Power” where the processor counts its own energy.
    pub const PACKAGE_POWER_MEAN_TIP: &str = "The whole processor package, as it counts its own \
         energy: the mean of 2 seconds or more, in whole watts";
    /// Before two numbers: "8 / 16".
    pub const CORES_AND_THREADS: &str = "Cores / threads";
    /// Heading above a bar for each core of the processor.
    pub const CORES: &str = "Cores";
    /// Next to the heading “Cores”. A core has two threads.
    pub const CORES_CAPTION: &str = "One bar per thread";
    /// Heading above the apps that use the processor most. More than about 22 letters take two lines.
    pub const CPU_APPS: &str = "Busiest apps";
    /// In place of the busiest apps. At most about 30 letters.
    // Services and commands are not looked at.
    pub const NO_BUSY_APPS: &str = "No desktop app is busy";
}

// ---- GPU ----
texts! {
    /// Heading, or next to the GPU's name.
    pub const DEDICATED: &str = "Dedicated GPU";
    /// Heading, or next to the GPU's name: it is part of the processor.
    pub const INTEGRATED: &str = "Integrated GPU";
    /// Before a clock speed: that of the GPU itself.
    pub const CORE_CLOCK: &str = "Core clock";
    /// Before a clock speed: that of the GPU's memory.
    pub const MEMORY_CLOCK: &str = "Memory clock";
    /// Before how much of it is used.
    pub const VIDEO_MEMORY: &str = "Video memory";
    /// Before “Power limit”, “Temperature” or “Nothing”: what keeps the GPU from being faster.
    pub const HELD_BACK: &str = "Held back by";
    /// Tooltip of “Held back by”: the GPU's clock speeds.
    pub const HELD_BACK_TIP: &str = "What keeps its clocks lower than they could be";
    /// Before its version.
    pub const DRIVER: &str = "NVIDIA driver";
    /// Before how much of it is used: memory of the laptop that only the integrated GPU has.
    pub const RESERVED_MEMORY: &str = "Reserved memory";
    /// Before how much of it is used: memory of the laptop that the integrated GPU shares with programs.
    pub const SHARED_MEMORY: &str = "Shared memory";
    /// Tooltip of “Shared memory”.
    pub const SHARED_MEMORY_TIP: &str = "Taken from the laptop’s memory when it is needed";

    /// The dedicated GPU.
    pub const DGPU_OFF: &str = "Turned off. Everything runs on the integrated GPU.";
    /// The dedicated GPU.
    pub const DGPU_ASLEEP: &str = "Asleep to save power. Reading more would wake it up.";
    /// The dedicated GPU. “Hybrid-Auto” is a GPU mode; the name stays.
    pub const DGPU_LOCKED: &str = "Awake, but Hybrid-Auto keeps new programs off it on battery, and that \
         includes these readings.";
    /// The dedicated GPU.
    pub const DGPU_UNREADABLE: &str = "Awake, but its driver gives no readings.";
    /// The dedicated GPU.
    pub const DGPU_UNKNOWN: &str = "Not read, because it can’t be told whether it is awake.";
    /// The dedicated GPU.
    // Not for one that cannot sleep: that one is always read.
    pub const DGPU_AWAKE: &str =
        "These values pause when the GPU has nothing to do, so that it can sleep.";
    /// The dedicated GPU.
    pub const DGPU_IDLE: &str = "Nothing to do, so it is left alone to fall asleep.";
    /// The dedicated GPU.
    pub const DGPU_IDLE_VALUES: &str = "Nothing to do, so it is left alone to fall asleep. These are \
         its last values.";
    /// The integrated GPU.
    pub const IGPU_ASLEEP: &str = "Asleep to save power.";
    pub const NO_GPU: &str = "No GPU gives readings right now.";
}

/// After “GPU overclock”.
pub fn overclock(applied: bool) -> &'static str {
    if applied {
        tr!("overclock" | "Applied")
    } else {
        tr!("overclock" | "Not applied")
    }
}

/// After “Held back by”: what keeps the GPU from being faster.
pub fn held_back(by: HeldBack) -> &'static str {
    match (by.by_power, by.by_temperature) {
        (false, false) => tr!("held back by" | "Nothing"),
        (true, false) => tr!("held back by" | "Power limit"),
        (false, true) => tr!("held back by" | "Temperature"),
        (true, true) => tr!("held back by" | "Power and temperature"),
    }
}

// ---- memory ----
texts! {
    /// Heading: how the memory (RAM) is used.
    pub const MEMORY_USE: &str = "Usage";
    /// Before an amount of memory: what they use.
    // Not "Used": the tile counts the reserved part as used too.
    pub const USED: &str = "Programs and system";
    /// Before an amount of memory.
    pub const RESERVED: &str = "memory" | "Reserved";
    /// Tooltip of “Reserved”. Start-up: of the laptop. Tile: “Memory” on the Dashboard.
    pub const RESERVED_TIP: &str = "Set aside at start-up for the firmware, the integrated graphics \
         and the system. The tile counts it as used.";
    /// Before an amount of memory.
    pub const AVAILABLE: &str = "memory" | "Available";
    /// Tooltip of “Available”.
    pub const AVAILABLE_TIP: &str = "What programs can still take, most cached files included";
    /// Before an amount of memory.
    pub const CACHED: &str = "Cached files";
    /// Tooltip of “Cached files”.
    pub const CACHED_TIP: &str = "Kept to open them faster, dropped when programs need the space";
    /// Before how much of it is used: space on a disk that stands in for memory.
    pub const SWAP: &str = "Swap";
    /// Heading: the pieces of memory in the laptop.
    pub const MODULES: &str = "memory" | "Modules";
    /// Heading above the apps that use most memory. More than about 22 letters take two lines.
    pub const MEMORY_APPS: &str = "Largest apps";
}

/// A piece of memory whose maker is not known. {number}: 1 or 2.
pub fn module(number: usize) -> String {
    tr!("Module {number}", number)
}

/// How fast memory is: millions of transfers per second. Use the unit as your language writes it.
// "16 GB DDR5 · 4 800 MT/s"
pub fn module_kind(size_gb: f64, kind: Option<&str>, speed: Option<u32>) -> String {
    let mut text = app::gigabytes(size_gb, 0);
    if let Some(kind) = kind {
        text = format!("{text} {kind}");
    }
    match speed {
        Some(speed) => {
            let speed = tr!("{value} MT/s", value = thousands(speed.into()));
            format!("{text} · {speed}")
        }
        None => text,
    }
}

// ---- storage ----
texts! {
    /// Before two speeds: "1.2 / 186 MB/s".
    pub const READ_WRITE: &str = "Read / write now";
    /// Before a number of hours: how long the disk has run since it was made.
    pub const POWERED_ON: &str = "disk" | "Powered on";
    /// Before “None”.
    pub const WARNINGS: &str = "Drive warnings";
    /// After “Drive warnings”.
    pub const NO_WARNINGS: &str = "drive warnings" | "None";
    /// Before a warning such as “Few spare blocks left”.
    pub const WARNING: &str = "Drive warning";
}

/// A value with its unit. Use the unit as your language writes it.
// "nvme0n1 · 1 000 GB"
pub fn drive(name: &str, gb: u64) -> String {
    format!("{name} · {}", tr!("{value} GB", value = thousands(gb)))
}

// "/home · ext4"
pub fn filesystem(mount: &str, fs_type: &str) -> String {
    format!("{mount} · {fs_type}")
}

/// Free space on a disk. {value} is a number.
pub fn free(gb: u64) -> String {
    tr!("{value} GB free", value = thousands(gb))
}

/// A number of hours, after “Powered on”.
pub fn hours(h: u64) -> String {
    tr!("{h} h", h = thousands(h))
}

/// How fast a disk is read and written now: "1.2 / 186 MB/s".
// From bytes per second. The unit stays the same, so that the numbers can be followed.
pub fn read_write(read: f64, written: f64) -> String {
    let mb = |bytes: f64| match bytes / 1e6 {
        mb if mb < 99.95 => i18n::decimal(mb, 1),
        mb => thousands(mb.round() as u64),
    };
    tr!(
        "{read} / {write} MB/s",
        read = mb(read),
        write = mb(written)
    )
}

/// After “Drive warning”: what the disk reports about itself. More than about 28 letters take two lines.
pub fn warning(warning: DriveWarning) -> &'static str {
    match warning {
        DriveWarning::Spare => tr!("Few spare blocks left"),
        DriveWarning::Temperature => tr!("Temperature out of range"),
        DriveWarning::Degraded => tr!("Less reliable after errors"),
        // Translators: The disk takes no new data.
        DriveWarning::ReadOnly => tr!("disk" | "Read-only"),
        DriveWarning::MemoryBackup => tr!("Cache backup failed"),
        // Translators: A warning without a reason.
        DriveWarning::Other => tr!("Reported by the drive"),
    }
}

// ---- fans ----
texts! {
    /// Heading: how fast the fans turn.
    pub const SPEED: &str = "fans" | "Speed";
    /// Before its speed.
    pub const CPU_FAN: &str = "CPU fan";
    /// Before its speed.
    pub const GPU_FAN: &str = "GPU fan";
    /// Before the highest speeds of the two fans: "4 800 / 5 000 RPM".
    pub const TOP_SPEED: &str = "Top speed, CPU / GPU fan";
    /// Heading: what decides how fast the fans turn.
    pub const CONTROL: &str = "fans" | "Control";
    /// Before “Firmware, by thermal mode”, “Fan curve”, “Full speed switch” or “Temperature watchdog”.
    pub const CONTROLLED_BY: &str = "fans" | "Controlled by";
    /// Before its value.
    pub const CPU_TEMPERATURE: &str = "CPU temperature";
    /// Before its value.
    pub const GPU_TEMPERATURE: &str = "GPU temperature";
}

/// After “Controlled by”: what decides how fast the fans turn.
pub fn fan_control(control: FanControl) -> &'static str {
    match control {
        FanControl::Automatic => tr!("Firmware, by thermal mode"),
        FanControl::Curve => app::FAN_CURVE(),
        // Translators: The switch “Fans at full speed”.
        FanControl::FullSpeed => tr!("Full speed switch"),
        // Translators: The part of the app that turns the fans up when the laptop is too hot.
        FanControl::Watchdog => tr!("Temperature watchdog"),
    }
}

/// The speed of a fan: revolutions per minute.
// "2 900 RPM · 52 %"
pub fn fan_speed(rpm: u32, percent: Option<f64>) -> String {
    let rpm = tr!("{value} RPM", value = thousands(rpm.into()));
    match percent {
        Some(p) => format!("{rpm} · {}", app::percent(p)),
        None => rpm,
    }
}

/// The highest speeds of the two fans: revolutions per minute.
pub fn top_speed([cpu, gpu]: [u32; 2]) -> String {
    tr!(
        "{cpu} / {gpu} RPM",
        cpu = thousands(cpu.into()),
        gpu = thousands(gpu.into())
    )
}

// ---- power ----
texts! {
    /// Before what the laptop gets its power from, such as “Plugged in”.
    pub const SOURCE: &str = "power" | "Source";
    /// Before what flows into or out of the battery, in watts.
    pub const BATTERY_POWER: &str = "Battery power";
    /// Before a time: "1 h 10 min".
    pub const FULL_IN: &str = "Full in about";
    /// Before a time: how long the battery lasts.
    pub const TIME_LEFT: &str = "Time left, about";
    /// Heading: how much energy the battery holds.
    pub const CAPACITY: &str = "battery" | "Capacity";
    /// Heading.
    pub const BATTERY: &str = "Battery";
    /// Before how much energy is in the battery.
    pub const CHARGE_NOW: &str = "battery" | "Charge now";
    /// Before how much energy the battery holds when it is full.
    pub const WHEN_FULL: &str = "battery" | "When full";
    /// Before how much energy the battery held when it was new.
    pub const WHEN_NEW: &str = "battery" | "When new";
    /// Before a percentage: how much of its first capacity the battery still has.
    pub const HEALTH: &str = "battery" | "Health";
    /// Before their number. A cycle is one full charge.
    pub const CYCLES: &str = "Charge cycles";
    /// Before its value.
    pub const VOLTAGE: &str = "Voltage";
}

/// After “Battery power”: {power} is "22.3 W".
// `charging` is `None` while nothing flows.
pub fn battery_power(w: f64, charging: Option<bool>) -> String {
    let power = app::watts(w, 1);
    match charging {
        Some(true) => tr!("{power}, charging", power),
        Some(false) => tr!("{power}, discharging", power),
        None => power,
    }
}

/// Energy: a value with its unit. Use the unit as your language writes it.
pub fn watt_hours(wh: f64) -> String {
    tr!("{value} Wh", value = i18n::decimal(wh, 1))
}

/// A value with its unit. Use the unit as your language writes it.
pub fn volts(v: f64) -> String {
    tr!("{value} V", value = i18n::decimal(v, 1))
}

// ---- values ----

// "27 % · 4.52 GHz"
pub fn core(load: f64, ghz_now: Option<f64>) -> String {
    let load = app::percent(load);
    match ghz_now {
        Some(v) => format!("{load} · {}", app::ghz(v)),
        None => load,
    }
}

// An app's part of the processor: mostly a few percent.
pub fn share(percent: f64) -> String {
    i18n::percent(percent, 1)
}

/// What the GPU uses, and what it may use: "78 of 140 W".
pub fn power_of(w: f64, limit: Option<f64>) -> String {
    match limit {
        Some(limit) => tr!(
            "{power} of {limit} W",
            power = i18n::decimal(w, 0),
            limit = i18n::decimal(limit, 0)
        ),
        None => app::watts(w, 0),
    }
}

/// How warm the GPU is, and how warm it may get: "61 °C, limit 87 °C".
pub fn temperature_of(c: f64, limit: Option<f64>) -> String {
    let temperature = app::celsius(c);
    match limit {
        Some(limit) => tr!(
            "{temperature}, limit {limit}",
            temperature,
            limit = app::celsius(limit)
        ),
        None => temperature,
    }
}

// 1 GB = 2³⁰ bytes like on the tile: "6.1 GB", "612 MB".
pub fn memory(bytes: u64) -> String {
    let mb = bytes as f64 / f64::from(1 << 20);
    if mb < 999.5 {
        app::megabytes(mb)
    } else {
        app::gigabytes(mb / 1024.0, 1)
    }
}

/// How much memory is used, and how much there is: "0.3 of 8.0 GB".
pub fn memory_of(used: u64, total: u64) -> String {
    let gb = |bytes: u64| i18n::decimal(bytes as f64 / f64::from(1 << 30), 1);
    tr!("{used} of {total} GB", used = gb(used), total = gb(total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_keep_their_unit_readable() {
        assert_eq!(read_write(0.0, 99.94e6), "0.0 / 99.9 MB/s");
        assert_eq!(read_write(99.96e6, 3512e6), "100 / 3 512 MB/s");
        assert_eq!(memory(612 << 20), "612 MB");
        assert_eq!(memory(1000 << 20), "1.0 GB");
        assert_eq!(
            module_kind(16.0, Some("DDR5"), Some(4800)),
            "16 GB DDR5 · 4 800 MT/s"
        );
        assert_eq!(module_kind(16.0, None, None), "16 GB");
    }
}
