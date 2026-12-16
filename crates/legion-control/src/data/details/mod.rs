//! What an open tile of "System status" shows beyond the tile itself: one [`Detail`] per [`Tile`].
//!
//! Nothing here is read unless it is on screen. [`Controller::open_tile`](super::Controller::open_tile)
//! and [`Controller::show_details`](super::Controller::show_details) send a [`Request`] to the
//! `legion-details` thread, which reads that one tile at the Sensor refresh of Settings and sleeps
//! on its channel otherwise. It is a thread of its own because a firmware-backed attribute, UDisks2
//! or the NVIDIA driver may take long to answer, and the tiles must not wait for them.
//!
//! What the [`UiModel`](super::UiModel) has anyway is not read again: the temperatures and fan
//! speeds of the tiles, the filesystems ([`DiskInfo`](super::DiskInfo)), the battery's charge and
//! the settings.
//!
//! The dedicated GPU has rules of its own, see [`dgpu`].

mod dgpu;
mod readers;

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread,
    time::{Duration, Instant},
};

use futures_channel::mpsc::{self, UnboundedReceiver};
use legion_control_core::read::Sysfs;

pub use dgpu::{Dgpu, DgpuReading, HeldBack, has_screen};
pub use readers::{read_modules, read_power};

use super::metrics::FIRST_TICK;
use dgpu::DgpuReader;
use readers::Reader;

/// The apps listed under CPU and Memory.
pub const TOP_APPS: usize = 5;

/// The tiles, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Cpu,
    Gpu,
    Memory,
    Storage,
    Fans,
    Power,
}

impl Tile {
    pub const ALL: [Tile; 6] = [
        Self::Cpu,
        Self::Gpu,
        Self::Memory,
        Self::Storage,
        Self::Fans,
        Self::Power,
    ];

    /// Stable id, used for `--tile`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
            Self::Memory => "memory",
            Self::Storage => "storage",
            Self::Fans => "fans",
            Self::Power => "power",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == id)
    }
}

/// The details of one tile. A value the machine does not have is `None` or an empty list.
#[derive(Clone, Debug, PartialEq)]
pub enum Detail {
    Cpu(CpuDetail),
    Gpu(GpuDetail),
    Memory(MemoryDetail),
    Storage(StorageDetail),
    Fans(FansDetail),
    Power(PowerDetail),
}

impl Detail {
    pub fn tile(&self) -> Tile {
        match self {
            Self::Cpu(_) => Tile::Cpu,
            Self::Gpu(_) => Tile::Gpu,
            Self::Memory(_) => Tile::Memory,
            Self::Storage(_) => Tile::Storage,
            Self::Fans(_) => Tile::Fans,
            Self::Power(_) => Tile::Power,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpuDetail {
    pub cores: Vec<Core>,
    /// What the whole processor package draws, the integrated GPU included.
    pub package_w: Option<f64>,
    /// The busiest first; only those that do something. `None` on a desktop whose apps cannot be told
    /// apart.
    pub apps: Option<Vec<AppCpu>>,
}

/// A physical core with its threads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Core {
    pub threads: Vec<Thread>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Thread {
    pub load_pct: f64,
    pub ghz: Option<f64>,
}

impl Core {
    /// The mean of its threads, so that the cores add up to the tile's load.
    pub fn load_pct(&self) -> f64 {
        let sum: f64 = self.threads.iter().map(|t| t.load_pct).sum();
        sum / self.threads.len().max(1) as f64
    }

    /// The threads share one clock, but a resting one may still report an old value.
    pub fn ghz(&self) -> Option<f64> {
        self.threads.iter().filter_map(|t| t.ghz).reduce(f64::max)
    }
}

impl CpuDetail {
    pub fn threads(&self) -> usize {
        self.cores.iter().map(|c| c.threads.len()).sum()
    }

    /// The highest clock of any core now.
    pub fn top_ghz(&self) -> Option<f64> {
        self.cores.iter().filter_map(Core::ghz).reduce(f64::max)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppCpu {
    pub name: String,
    /// Of the whole processor, like the tile's load.
    pub load_pct: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuDetail {
    /// `None` without one.
    pub dedicated: Option<Dgpu>,
    /// Of the loaded NVIDIA driver.
    pub driver_version: Option<String>,
    pub integrated: Option<Igpu>,
}

/// The integrated Radeon. Only the name while it sleeps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Igpu {
    pub name: Option<String>,
    pub load_pct: Option<f64>,
    pub core_mhz: Option<u32>,
    pub temp_c: Option<f64>,
    /// The part of the RAM that the firmware set aside for it.
    pub reserved: Option<Usage>,
    /// What it uses of the RAM besides; the total is the most it may take.
    pub shared: Option<Usage>,
}

/// Used of total, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub used: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryDetail {
    /// In use by programs and the kernel, without what the firmware reserves
    /// ([`MemoryInfo`](super::MemoryInfo) has that: installed less total).
    pub used: u64,
    /// Files kept in memory until the space is needed, like `buff/cache` of `free`.
    pub cache: u64,
    /// For programs to take, cache that can be dropped included.
    pub available: u64,
    /// `None` without swap space.
    pub swap: Option<Usage>,
    pub modules: Vec<MemoryModule>,
    /// Of the modules that have a sensor, in the order of the slots.
    pub module_temps_c: Vec<f64>,
    /// The largest first, without the files they have in the cache.
    pub apps: Vec<AppMemory>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryModule {
    pub size: u64,
    /// "DDR5".
    pub kind: Option<String>,
    /// The speed it runs at, in MT/s.
    pub speed: Option<u32>,
    pub maker: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppMemory {
    pub name: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StorageDetail {
    pub drives: Vec<Drive>,
}

/// A physical drive. Its filesystems: [`UiModel::filesystems`](super::UiModel::filesystems).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drive {
    /// "nvme0n1".
    pub name: String,
    pub model: Option<String>,
    pub size: u64,
    pub temp_c: Option<f64>,
    /// Bytes per second since the last reading.
    pub read: f64,
    pub written: f64,
    pub power_on_hours: Option<u64>,
    /// What the drive itself warns about; `None` when UDisks2 cannot tell.
    pub warnings: Option<Vec<DriveWarning>>,
}

/// The critical warnings of an NVMe drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveWarning {
    /// Few spare blocks are left.
    Spare,
    /// Too hot or too cold.
    Temperature,
    /// Media or internal errors.
    Degraded,
    ReadOnly,
    /// The backup of its volatile memory failed.
    MemoryBackup,
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FansDetail {
    /// What the fans follow: the EC's own temperatures. The GPU has none while it sleeps.
    pub cpu_c: Option<f64>,
    pub gpu_c: Option<f64>,
    /// The firmware runs both fans at full speed.
    pub full_speed: Option<bool>,
    /// The speeds they reach then; `None` on a model nobody has measured.
    pub top_rpm: Option<[u32; 2]>,
}

impl FansDetail {
    /// How much of its top speed fan 0 (CPU) or 1 (GPU) runs at.
    pub fn percent(&self, fan: usize, rpm: u32) -> Option<f64> {
        let top = *self.top_rpm?.get(fan)?;
        Some((f64::from(rpm) / f64::from(top) * 100.0).min(100.0))
    }
}

/// What decides about the fans ([`UiModel::fan_control`](super::UiModel::fan_control)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanControl {
    /// The firmware, by the thermal mode.
    Automatic,
    /// The curve of Custom mode.
    Curve,
    /// Switched to full speed.
    FullSpeed,
    /// The service's temperature watchdog holds them at full speed.
    Watchdog,
}

/// What the model's `BatteryInfo` lacks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PowerDetail {
    pub energy_wh: Option<f64>,
    /// What a full charge holds now, and what it held when new.
    pub full_wh: Option<f64>,
    pub design_wh: Option<f64>,
    pub voltage_v: Option<f64>,
}

/// The tile to read and how often; `None` = nothing.
pub type Request = Option<(Tile, Duration)>;
pub type Handle = Sender<Request>;

/// Starts the thread. It reads nothing before the first request and ends with the app.
pub fn spawn() -> (Handle, UnboundedReceiver<Detail>) {
    let (tx, rx) = mpsc::unbounded();
    let (handle, requests) = channel();
    thread::Builder::new()
        .name("legion-details".into())
        .spawn(move || {
            let sysfs = Sysfs::from_env();
            let mut dgpu = DgpuReader::new(sysfs.clone());
            serve(
                &requests,
                |tile| Reader::new(tile, &sysfs),
                |reader| reader.read(&mut dgpu),
                |detail| tx.unbounded_send(detail).is_ok(),
            );
        })
        .expect("spawning the details thread");
    (handle, rx)
}

/// Serves `requests` until the app is gone: `open` a reader for a tile, `read` it when due and
/// `tell` the result. A reader that needs two readings (a load, a speed) has nothing to tell after
/// the first one; the second comes soon.
fn serve<R>(
    requests: &Receiver<Request>,
    open: impl Fn(Tile) -> R,
    mut read: impl FnMut(&mut R) -> Option<Detail>,
    tell: impl Fn(Detail) -> bool,
) {
    let mut now_open: Option<(Tile, R)> = None;
    let mut every = Duration::MAX;
    let mut due = Instant::now();
    loop {
        let request = match &mut now_open {
            // Closed: asleep until somebody asks.
            None => match requests.recv() {
                Ok(request) => request,
                Err(_) => return,
            },
            Some((_, reader)) => {
                match requests.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(request) => request,
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {
                        let detail = read(reader);
                        due = Instant::now() + detail.as_ref().map_or(FIRST_TICK, |_| every);
                        if detail.is_some_and(|d| !tell(d)) {
                            return;
                        }
                        continue;
                    }
                }
            }
        };
        // More may have come during a slow reading: only the last one counts.
        match requests.try_iter().last().unwrap_or(request) {
            None => now_open = None,
            Some((tile, interval)) => {
                every = interval;
                if now_open.as_ref().is_some_and(|(t, _)| *t == tile) {
                    due = due.min(Instant::now() + every);
                } else {
                    now_open = Some((tile, open(tile)));
                    due = Instant::now();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn fans(n: u32) -> Detail {
        Detail::Fans(FansDetail {
            cpu_c: Some(f64::from(n)),
            ..FansDetail::default()
        })
    }

    #[test]
    fn reads_only_the_open_tile() {
        let ms = Duration::from_millis;
        let (handle, requests) = channel();
        let (tell, told) = channel();
        let reads = std::sync::Arc::new(AtomicU32::new(0));
        let counter = reads.clone();
        let worker = thread::spawn(move || {
            serve(
                &requests,
                |tile| (tile, 0),
                |(tile, n)| {
                    counter.fetch_add(1, Ordering::SeqCst);
                    *n += 1;
                    // Memory stands for a tile that needs two readings.
                    (*tile != Tile::Memory || *n > 1).then(|| fans(*n))
                },
                |detail| tell.send(detail).is_ok(),
            );
        });
        let count = || reads.load(Ordering::SeqCst);

        thread::sleep(ms(50));
        assert_eq!(count(), 0, "nothing is open");

        handle.send(Some((Tile::Fans, ms(20)))).unwrap();
        for n in 1..=3 {
            assert_eq!(told.recv_timeout(ms(2000)), Ok(fans(n)));
        }
        // Closed: one reading may be on its way, then nothing is read however long it takes.
        handle.send(None).unwrap();
        thread::sleep(ms(50));
        let closed = count();
        thread::sleep(ms(150));
        assert_eq!(count(), closed);
        while told.try_recv().is_ok() {}

        // Opened again: starts over. The reading at once, the next one after the interval.
        handle
            .send(Some((Tile::Fans, Duration::from_secs(600))))
            .unwrap();
        assert_eq!(told.recv_timeout(ms(2000)), Ok(fans(1)));
        thread::sleep(ms(50));
        assert!(told.try_recv().is_err());
        // Another interval does not wait for the old one to end, and keeps the reader.
        handle.send(Some((Tile::Fans, ms(20)))).unwrap();
        assert_eq!(told.recv_timeout(ms(2000)), Ok(fans(2)));

        // Another tile: its first result is the second reading, long before the interval is over.
        handle
            .send(Some((Tile::Memory, Duration::from_secs(600))))
            .unwrap();
        // Readings of the tile before may still be in the channel.
        let mut last = None;
        while let Ok(detail) = told.recv_timeout(ms(2000)) {
            last = Some(detail);
        }
        assert_eq!(last, Some(fans(2)));

        // The app is gone.
        drop(handle);
        worker.join().unwrap();
    }

    #[test]
    fn cores_add_up_to_the_processor() {
        let thread = |load_pct, ghz| Thread {
            load_pct,
            ghz: Some(ghz),
        };
        let cpu = CpuDetail {
            cores: vec![
                Core {
                    threads: vec![thread(80.0, 4.5), thread(20.0, 3.0)],
                },
                Core {
                    threads: vec![thread(0.0, 1.2), thread(10.0, 1.4)],
                },
            ],
            ..CpuDetail::default()
        };
        assert_eq!(cpu.threads(), 4);
        assert_eq!(cpu.cores[0].load_pct(), 50.0);
        assert_eq!(cpu.cores[0].ghz(), Some(4.5));
        assert_eq!(cpu.top_ghz(), Some(4.5));
        assert_eq!(CpuDetail::default().top_ghz(), None);
        assert_eq!(Core::default().load_pct(), 0.0);
    }

    #[test]
    fn fans_in_percent_of_their_top_speed() {
        let fans = FansDetail {
            top_rpm: Some([5600, 5700]),
            ..FansDetail::default()
        };
        assert_eq!(fans.percent(0, 2800), Some(50.0));
        assert_eq!(fans.percent(1, 5800), Some(100.0));
        assert_eq!(FansDetail::default().percent(0, 2800), None);
    }
}
