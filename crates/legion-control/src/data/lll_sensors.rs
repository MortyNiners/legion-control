//! "Sensors through LenovoLegionLinux": the fan speeds and the GPU temperature of the
//! LenovoLegionLinux module's hwmon device (`legion_hwmon`, another project,
//! https://github.com/johnfanv2/LenovoLegionLinux) for the Dashboard and the Performance page, on a
//! machine type whose sensors that project confirmed (`support::LLL_CONFIRMED`).
//!
//! Read only, by the app as the user, and only while everything holds that the support list asks
//! (`Support::lll_sensors`, and the module's `force`, which the service reads: `Capabilities::
//! lll_sensors`). Before each reading the support list's checks are made again
//! ([`legion_control_core::lll::sensors_dir`]); `force`, which only root can read, is not: the
//! metrics thread reads only the load of the module whose `force` the service read
//! (`Capabilities::lll_instance`, compared with [`legion_control_core::lll::instance`] before each
//! reading), and nothing of another load until the service's next start. Only `fanN_input` of the
//! entry's fans (the first two, or fewer, `LllSensors::fans`) and `temp2_input` are read here, the
//! GPU's temperature only while the GPU is awake, through the app's one cache of such files
//! ([`firmware_fans::read_shared_every`]): at most once a second where the module reads in the EC,
//! once per 5 seconds where each reading is a firmware call (`LllAccess::every`). Never
//! `fanN_target`, `fanN_max` or a file of its fan curve; nothing of it is ever written. The metrics
//! thread reads them only while one of the two pages can be seen ([`firmware_fans::FanViews`]).

use std::{fs, path::Path};

use legion_control_core::lll;

use super::firmware_fans::{self, FirmwareFan};

/// What one reading gives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    /// The first fans by number, at most [`firmware_fans::SHOWN`]; empty while the module may not
    /// be read.
    pub fans: Vec<FirmwareFan>,
    /// The GPU's temperature in °C, while the GPU is awake and the module has a value.
    pub gpu_c: Option<f64>,
}

/// The first `count` fans of the module's hwmon device in `dir` (at most [`firmware_fans::SHOWN`]),
/// by number: each one that has `fanN_input`. Reads `fanN_input` through `read` and no other file;
/// their top speed is not read (on its WMI models a firmware call).
pub fn read_fans(
    dir: &Path,
    count: usize,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> Vec<FirmwareFan> {
    let mut numbers: Vec<u32> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !lll::is_sensor_file(&name) {
                return None;
            }
            name.strip_prefix("fan")?
                .strip_suffix("_input")?
                .parse()
                .ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers.truncate(count.min(firmware_fans::SHOWN));
    numbers
        .into_iter()
        .map(|number| FirmwareFan {
            number,
            rpm: read(&dir.join(format!("fan{number}_input"))).and_then(|v| v.parse().ok()),
            max: None,
        })
        .collect()
}

/// The GPU's temperature in °C: `temp2_input` through `read`. 0 (the module's reading while the GPU
/// sleeps, on some models) is no value.
pub fn read_gpu_temp(dir: &Path, read: impl FnOnce(&Path) -> Option<String>) -> Option<f64> {
    let file = dir.join(format!("temp{}_input", lll::GPU_TEMP_CHANNEL));
    read(&file)?
        .parse::<f64>()
        .ok()
        .map(|milli| milli / 1000.0)
        .filter(|celsius| *celsius > 0.0)
}

/// One reading: the first `fans` fans, and the GPU's temperature only while `gpu_awake`.
pub fn read(
    dir: &Path,
    fans: usize,
    gpu_awake: bool,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> Reading {
    Reading {
        fans: read_fans(dir, fans, &mut read),
        gpu_c: gpu_awake.then(|| read_gpu_temp(dir, &mut read)).flatten(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use legion_control_core::{fake::FakeLaptop, read::read_trimmed};

    use super::*;

    fn names(read: &[PathBuf]) -> Vec<String> {
        read.iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    /// Only the speeds of the first two fans, and the GPU's temperature only while it is awake:
    /// no other file of the module, in particular none of those it must never be asked for.
    #[test]
    fn reads_only_the_fans_and_the_gpu_temperature() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        let dir = laptop
            .sysfs()
            .path("/sys/devices/platform/legion/hwmon/hwmon23");
        laptop.put(
            "/sys/devices/platform/legion/hwmon/hwmon23/temp2_input",
            "44000\n",
        );
        for awake in [false, true] {
            let mut asked = Vec::new();
            let reading = read(&dir, 2, awake, |path| {
                asked.push(path.to_owned());
                read_trimmed(path)
            });
            let fan = |number, rpm| FirmwareFan {
                number,
                rpm: Some(rpm),
                max: None,
            };
            assert_eq!(reading.fans, [fan(1, 1910), fan(2, 2110)]);
            let mut want = vec!["fan1_input", "fan2_input"];
            if awake {
                want.push("temp2_input");
                assert_eq!(reading.gpu_c, Some(44.0));
            } else {
                assert_eq!(reading.gpu_c, None);
            }
            assert_eq!(names(&asked), want);
        }
    }

    #[test]
    fn what_the_module_shows() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let dir = laptop
            .sysfs()
            .path("/sys/devices/platform/legion/hwmon/hwmon7");
        // The GPU's temperature fails with ENODATA while nothing asked the GPU.
        let reading = read(&dir, 2, true, read_trimmed);
        assert_eq!(reading.gpu_c, None);
        assert_eq!(reading.fans.len(), 2);
        // 0 while the GPU sleeps is no value; a value that is no number neither.
        let dir = FakeLaptop::new("lll-0.1.11-7.0");
        let hwmon = dir
            .sysfs()
            .path("/sys/devices/platform/legion/hwmon/hwmon23");
        assert_eq!(read_gpu_temp(&hwmon, read_trimmed), None);
        dir.put(
            "/sys/devices/platform/legion/hwmon/hwmon23/fan1_input",
            "fast\n",
        );
        let fans = read_fans(&hwmon, 2, read_trimmed);
        assert_eq!(fans[0].rpm, None);
        // Up to four fans, the first two shown; a fifth is not one of the module's files.
        for number in [3, 4, 5] {
            dir.put(
                &format!("/sys/devices/platform/legion/hwmon/hwmon23/fan{number}_input"),
                "3000\n",
            );
        }
        let mut asked = Vec::new();
        let fans = read_fans(&hwmon, 4, |path| {
            asked.push(path.to_owned());
            read_trimmed(path)
        });
        assert_eq!(fans.iter().map(|f| f.number).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(names(&asked), ["fan1_input", "fan2_input"]);
        // An entry with one fan (the 83S0, whose second reads the first one's speed): only fan 1,
        // and fan 2 is not read.
        let mut asked = Vec::new();
        let fans = read_fans(&hwmon, 1, |path| {
            asked.push(path.to_owned());
            read_trimmed(path)
        });
        assert_eq!(fans.iter().map(|f| f.number).collect::<Vec<_>>(), [1]);
        assert_eq!(names(&asked), ["fan1_input"]);
        laptop.remove("/sys/devices/platform/legion/hwmon/hwmon7/fan1_input");
        let fans = read_fans(
            &laptop
                .sysfs()
                .path("/sys/devices/platform/legion/hwmon/hwmon7"),
            2,
            read_trimmed,
        );
        assert_eq!(fans.iter().map(|f| f.number).collect::<Vec<_>>(), [2]);
    }
}
