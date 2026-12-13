# How the features work

How the kernel module, the service and the app work together on the firmware settings, the GPU
modes and overclock, the thermal mode and refresh rate that follow the charger, the charging mode,
macros and game tools: the module's attributes and firmware calls, the data model, the D-Bus methods,
what the service does and its sandbox, the app's side, and the engines that run in the user's
session. [ARCHITECTURE.md](ARCHITECTURE.md) has the safety rules these follow and refers to the
sections here.

The firmware facts used here (GUIDs, method IDs, encodings, values) serve interoperability only; no
vendor code, text or assets are included.

## 1. Kernel attributes (`kernel/legion_control_wmi.c`)

All on the WMI device of the module: `/sys/bus/wmi/devices/92549549-4BDE-4F06-AC04-CE8BF898DBAA/`
(`paths::LCW_WMI_DIR`), next to `win_key_lock` / `touchpad_lock`, as `dev_groups` of the driver.
Values are decimal ASCII; `show` ends with `\n`; `store` accepts a trailing newline.

| Attribute | Mode | Read | Write | Firmware | Visible when |
|---|---|---|---|---|---|
| `thermal_mode_selected` | 0444 | GZ 45 raw: `1`,`2`,`3`,`255` | – | GZ 45 | GameZone GUID present |
| `thermal_mode_effective` | 0444 | GZ 55 raw: `1`..`3` (custom reads 3) | – | GZ 55 | GameZone present |
| `ac_full_power` | 0444 | `1` if GZ 47 == 1, `0` if 2 | – | GZ 47 | GameZone present |
| `panel_overdrive` | 0644 | GZ 50 (`0`/`1`) | kstrtobool → GZ 51(1 / 0), read back GZ 50 | GZ 49/50/51 | GZ 49 == 1 (checked at probe) |
| `fan_fullspeed` | 0644 | FAN 1 (`0`/`1`) | kstrtobool → FAN 2(1 / 0) (u32 LE), read back FAN 1 | FAN 1/2 | always |
| `fan_curve` | 0644 | the last curve this module wrote since load, `M L1 … L10`; `-ENODATA` before the first write | `M L1 … L10` (11 numbers), see below | FAN 2, FAN 6, GZ 45/55 | DMFS read OK |
| `fan_curve_min` | 0444 | `m1 … m10`, m_i = min(i, DMFS) for i = 1..10 | – | WQA3 | as `fan_curve` |
| `custom_prepare` | 0200 | – | `1` → slot initialisation, see below | GZ 47, CPU 5, GPU 8, CPU 17, GPU 5/6, GPU 3/4 | GameZone, CPU and GPU GUIDs present |
| `ppt_pl1_spl` | 0644 | CPU 5 cur (W) | W → CPU 6 | CPU 5/6 | CPU GUID |
| `ppt_pl2_sppt` | 0644 | CPU 3 cur | W → CPU 4 | CPU 3/4 | CPU GUID |
| `ppt_pl3_fppt` | 0644 | CPU 8 cur | W → CPU 9 | CPU 8/9 | CPU GUID |
| `cpu_temp` | 0644 | CPU 10 cur (°C) | °C → CPU 11 | CPU 10/11 | CPU GUID |
| `gpu_ctgp` | 0644 | GPU 5 cur (W offset) | W → GPU 6 | GPU 5/6 | GPU GUID |
| `gpu_ppab` | 0644 | GPU 3 cur (W) | W → GPU 4 | GPU 3/4 | GPU GUID |
| `gpu_temp_limit` | 0644 | GPU 8 cur (°C) | °C → GPU 9 | GPU 8/9 | GPU GUID |
| `<limit>_range` (7) | 0444 | `min max step` from the getter | – | as the limit | as the limit |
| `gpu_mux` | 0644 | GZ 41: `0` hybrid / `1` dGPU only, **of the running boot** | `0` → GZ 65(0) (if `igpu_mode` exists) then GZ 42(0); `1` → GZ 42(1). No read-back (applies at next boot) | GZ 40/41/42/65 | GZ 40 > 0 |
| `igpu_mode` | 0644 | the last value this module wrote since load; `-ENODATA` before | `0` hybrid / `1` iGPU only / `2` auto → GZ 65(v); `-EBUSY` unless GZ 41 == 0. No read-back. **Not used by the daemon** (4.2) | GZ 63/65 | (GZ 63 & 3) == 3 |
| `dgpu_notify` | 0200 | – | `0`/`1` → GZ 66(v) (does the OS see the dGPU). **Not used by the daemon** (4.2) | GZ 66 | as `igpu_mode` |
| `gpu_oc_supported` | 0444 | `1` if GZ 4 == 5, else `0` | – | GZ 4 | GameZone present |

The read-only hwmon `fan_fullspeed` stays; a write of the WMI device's `fan_fullspeed` invalidates
its cache entry.

### Firmware calls (complete list, constant table, compile-time IDs)

* GameZone `887B54E3-DDDC-4B2C-8B88-68A26A8835D0` (bound by `lenovo_wmi_gamezone`): call by GUID
  with `wmi_evaluate_method`, instance 0, u32 LE input, like `lcw_gz_call`. IDs: 4, 22, 23, 25,
  26, 40, 41, 42, 45, 47, 49, 50, 51, 55, 63, 65, 66.
* CPU method `14AFD777-106F-4C9B-B334-D388DC7809BE` and GPU method
  `DA7547F1-824D-405F-BE79-D9903E29CED7` (unbound): by GUID, instance 0. Setters take u32 LE.
  Getter outputs (ACPI buffer, little-endian):
  CPU 3 / CPU 5 / GPU 3 / GPU 5: 16 B = u32 {cur, step, min, max};
  CPU 8: 20 B = u32 {cur, default, step, min, max};
  CPU 10 / GPU 8: 5 B = u8 {cur, default, step, min, max}.
  CPU IDs: 3, 4, 5, 6, 8, 9, 10, 11, 17. GPU IDs: 3, 4, 5, 6, 8, 9.
* Fan method `92549549-…` (bound by us): `lcw_call` / `wmidev_invoke_method`. IDs 1, 2, 6, 7, 8.
* Data block `LENOVO_FAN_TABLE_DATA` `87FB2A6D-D802-48E7-9208-4576C5F5C8D8` instance 0 via
  `wmi_query_block` (72 B; byte 0x3C = DMFS, valid 8..10) once at probe, under one lock.
* **Never:** CPU 16 (AML error on 82RG after a partial write), CPU 1/2/14, GZ 44 (thermal mode
  goes through `platform_profile`), GZ 54, GZ 57, GZ 64 (exits holding the EC mutex), GZ 68,
  OTHER 7, OTHER 9, FAN 3/4/5/9, FAN 7/8 with other IDs, any SMI port, raw EC / ACPI.

### Common rules

* Setters accept Integer 0 or no object as success. A getter slower than 2 s is `-EIO`
  (LFCM fall-through reads as implicit 0), and a getter returning the wrong type/size is `-EIO`.
* Every setter is followed by a read-back where a getter exists (up to 5 tries, 100 ms apart, like
  the locks); mismatch = `-EIO`. One module mutex serialises every set + read-back.
* Range check in the kernel, never silent clamping: limits must be within the getter's
  [min, max] and `(v - min) % step == 0`, else `-EINVAL`.
* Errors the daemon maps (`setter::io_to_control`): `-EINVAL` out of range / bad format,
  `-EBUSY` wrong mode (not in Custom, not Hybrid), `-EAGAIN` not on the full-power adapter,
  `-EIO` firmware failure, `-ENODATA` nothing to report.

### `custom_prepare` (write `1`)

The firmware's own preparation for Custom, without any SMU effect: GZ 47 must be 1 (else `-EAGAIN`); CPU 5 get
(initialises CPP2); GPU 8 get (GGTC ← 87 if 0); CPU 17(45) (CPP4; never CPU 16); GPU 5 get → cur
→ GPU 6(cur); GPU 3 get → cur → GPU 4(cur) (so NPCF sees the reported values; cur must lie in its
own range, else `-EIO`). Returns `count`. It does not switch the mode.

### Writing limits and the curve

`ppt_*`, `cpu_temp`, `gpu_*` writes and `fan_curve` writes require **Custom active**:
GZ 45 == 0xFF **and** GZ 55 == 3 (custom armed on battery reads 0xFF / 2), else `-EBUSY`.

A `fan_curve` write takes exactly 11 numbers: mode `M` in 1..3, every level L_i in [m_i, 10],
non-decreasing; else `-EINVAL`. Then the module calls FAN 2(0) with read-back FAN 1 == 0, then FAN 6
with a 64-byte buffer: `buf[0]=M, buf[1]=1, buf[2..6]=u32 LE 10, buf[6+2i]=u16 LE L_(i+1)`
(high byte 0), rest 0, and keeps the curve for `show`.

### Kernel README

`kernel/README.md` documents every attribute, the call list, the safety rules and the errno meanings.

## 2. Core model (`legion-control-core`)

In `model.rs` (all `#[serde(default)]`, enums lenient; JSON names = field names):

* `Feature`: `panel-overdrive`, `fan-full-speed`, `fan-curve`, `custom-limits`, `gpu-mode`,
  `gpu-overclock`.
* `CustomLimit` (kebab-case = profile slider keys): `cpu-long-term` (→ `ppt_pl1_spl`),
  `cpu-short-term` (`ppt_pl2_sppt`), `cpu-peak` (`ppt_pl3_fppt`), `cpu-temp-limit`
  (`cpu_temp`), `gpu-ctgp` (`gpu_ctgp`, W offset), `gpu-dynamic-boost` (`gpu_ppab`),
  `gpu-temp-limit` (`gpu_temp_limit`). `CustomLimit::ALL` is also the write order. The cross-load
  limit is not offered (its getter, CPU 16, is never called; the slider stays hidden).
  `CustomLimit::mainline_attribute()` is the setting of `lenovo-wmi-other` (4.1.1): the same names
  for the four CPU limits, `None` for the three GPU limits.
* `LimitRange {limit, min, max, step, default}` (`default`: the firmware's own value for Custom,
  from `lenovo-wmi-other`, left out of the JSON when `None`), `LimitValue {limit, value}`.
* `FanCurve {mode: u8, levels: [u8; 10]}`, `FanCurveLimits {min_levels: [u8; 10], max_level}`.
* `GpuMode`: `hybrid`, `igpu-only`, `auto`, `dgpu`. `auto` is Hybrid-Auto (4.2), but only in a
  service with `Capabilities.gpu_auto_lock`; an older one ejects the dGPU by it.
* `GpuAutoStatus {version, state, reason, holders, awake_ms}`, the status file of Hybrid-Auto's lock
  service (4.2), read through `Sysfs::gpu_auto_status` (`paths::GPU_AUTO_STATUS`).
  `GpuAutoState`: `plugged-in`, `waiting`, `settling`, `asleep`, `in-use`, `failed`
  (`is_locked()`: settling, asleep, in-use). `GpuAutoReason`: for `in-use` `external-screen`,
  `sleep-disabled`, `unknown`, or none (= the holders that are not `desktop`); for `failed`, always
  one of `no-driver`, `no-device-numbers`, `filter-refused`, `not-refused`, `unverifiable`,
  `display-on-dgpu`.
  `GpuAutoHolder {pid, name, desktop}`.
* `GpuBootMode` (`hybrid`, `igpu-only`), `GpuBootReason` (`not-requested`, `display-on-dgpu`,
  `display-unconfirmed`, `driver-already-loaded`, `no-nvidia-gpu`, `no-boot-igpu`,
  `unknown-model`, `write-failed`) and `GpuBootStatus {version, requested, applied, reason}`: the
  start-up helper's status file (4.2), read through `Sysfs::gpu_boot_status`
  (`paths::GPU_BOOT_STATUS`, fakeable like every path; without a valid status, the helper's
  modprobe file `paths::GPU_BOOT_MODPROBE` alone reads as applied `igpu-only`).
* `GpuOverclock {enabled, core_mhz, memory_mhz}`, `GpuOcLimits {core_max_mhz, core_preset_mhz,
  memory_max_mhz, memory_preset_mhz}`.
* `ThermalWarning {sensor: "cpu"|"gpu"|"unknown", celsius, since_unix_s, action}`. `action`
  (`WatchdogAction`): `full-speed` (left out of the JSON, and what an older service's warning and an
  unknown word read as) or `left-custom` (4.1.1).
* `PowerSource`: `plugged-in`, `battery` (`allows(mode)`: every mode but Custom on battery), read by
  `Sysfs::power_source()`; `PowerSourceModes {enabled, plugged_in, on_battery}` (default: off,
  Performance, Quiet), see 4.4.
* `BatteryModeRestore {found, chosen, restored, at_unix_s}`: the service set the charging mode back
  at the start of this boot (4.5). `BatteryMode::{code, from_code}` are the wire names (`normal`,
  `conservation`, `rapid`). `Sysfs::boot_id()`: this boot's ID, 32 hex digits (`LEGION_CONTROL_BOOT_ID`
  on the live system, else `paths::BOOT_ID`; a fake tree's own file).

`Capabilities` fields for these features: `panel_overdrive: bool`, `fan_full_speed: bool`,
`fan_curve: Option<FanCurveLimits>`, `custom_limits: Vec<LimitRange>`,
`gpu_modes: Vec<GpuMode>` (display order Hybrid, Hybrid-Auto, iGPU only, dGPU),
`gpu_auto_lock: bool`, `gpu_overclock: Option<GpuOcLimits>`, `power_source_modes: bool` (4.4),
`battery_mode_restore: bool` (4.5), `mainline_custom: bool` (Custom and its limits go through
`lenovo-wmi-other`, 4.1.1; left out of the JSON when false).
`thermal_modes` contains `custom` once `custom_prepare` exists, or where Custom goes through
`lenovo-wmi-other`.

`State` fields for these features: `effective_thermal_mode`, `custom_active`, `ac_full_power`,
`panel_overdrive`, `fan_full_speed`, `fan_curve`, `custom_limits`, `thermal_warning`, `gpu_mode`,
`gpu_mode_pending`, `gpu_mode_unconfirmed` (bool, 4.2), `gpu_auto: Option<GpuAutoStatus>` (4.2),
`gpu_overclock`, `gpu_overclock_applied`, `power_source: Option<PowerSource>` (any charger; `None` =
unknown; `ac_online` is the laptop's own adapter input alone), `power_source_modes:
Option<PowerSourceModes>` (from the daemon), `battery_mode_restore: Option<BatteryModeRestore>`
(from the daemon, 4.5).

`read.rs`: `Sysfs::lcw_path`, readers for every attribute above, Capabilities
(ranges from `<limit>_range`, curve minimums from `fan_curve_min`, GPU modes Hybrid and dGPU from
`gpu_mux` only, or Hybrid alone where the support list allows the modes without the MUX (2.1; the
daemon adds Hybrid-Auto and iGPU only), OC ranges from the 82RG profile when
`gpu_oc_supported` = 1), `dgpu_power` (`off` also for a driverless dGPU in D3cold, both cached
attributes), State (limits are read
only while `custom_active`; `gpu_mode` from `gpu_mux` and the start-up helper's status, so the app
shows an iGPU-only boot without the daemon too, and `auto` while the lock service runs; `gpu_auto`
from its status file), helpers `parse_fan_curve`, `format_fan_curve`, `parse_levels`,
`parse_range`, `stock_mode`, `read_u32`, `read_bool`. Daemon-only fields stay `None` here and are
filled by the daemon modules (`fill_state`). For Custom through `lenovo-wmi-other` (4.1.1):
`ac_online` (the laptop's own adapter input), `wmi_other_dir`, `wmi_other_file`,
`mainline_limit_range`, `cpu_package_sensor` and `cpu_package_celsius`; none of them reads a
`current_value`, and neither do the capabilities and the state.

### 2.1 Owner-tested models (`support::MAINLINE_TESTED`)

A machine type whose owner tested functions through the mainline drivers alone, without our kernel
module, gets an entry of `support::MAINLINE_TESTED` (ARCHITECTURE.md, rule 6). The list is empty in
this version.

```rust
pub struct MainlineModel {
    machine_type: &'static str, // DMI product_name; never one of TESTED
    fan_speeds: bool,           // lenovo-wmi-other's fan speeds, for the app
    dgpu: (u16, u16),           // PCI vendor and device id of the GPU its owner tested with
    gpu_modes: bool,            // Hybrid, Hybrid-Auto and iGPU only without the MUX (4.2)
    custom: Option<MainlineCustom>, // Custom through lenovo-wmi-other (4.1.1); None: off
}
pub struct MainlineCustom {
    bios: &'static [&'static str],   // the BIOS versions Custom was tested with (not empty)
    limits: &'static [CustomLimit],  // the CPU limits whose effect its owner confirmed
}
```

Every function is off unless its field turns it on. `support::of` looks the list up only for a
Lenovo (DMI `sys_vendor` exactly `LENOVO`) whose `product_name` is not in `TESTED`, so
`Support.mainline` is `None` on every tested machine type; `module_known` stays true for `TESTED`
alone, so none of our module's files is read on a listed model. A listed model has the status
`UserTested` and the case `user-tested` (the badge "Tested by users", no Basic notice), and a test
keeps every shipped entry in `USER_TESTED` too. `Support::mainline_tested()` says it is listed.

| Function | Needs | Otherwise |
|---|---|---|
| Fan speeds (`fan_speeds`, `Support::firmware_fans()`) | the switch; any GPU, any BIOS, also with `legion_laptop` loaded | as on an untested model |
| GPU modes (`gpu_modes`, `GpuControl::WithoutMux`, `Support::gpu_modes_refusal()`) | the switch (else `not-tested`); no `legion_laptop` (else `conflicting-module`); the discrete GPU that `Sysfs::dgpu_device` finds has the entry's PCI ids (none: `gpu-not-found`; another or unreadable: `tested-with-other-gpu`). Then the start-up helper's display checks, by the helper at each start-up and by the service at its start (4.2) | no GPU mode, with that reason |
| Custom (`custom`, `Capabilities::mainline_custom`, `Support::custom_mode_refusal()`, `Support::mainline_custom_limits()`) | in this order: the switch (else `not-tested`); no `legion_laptop` (else `conflicting-module`); the GPU as for the GPU modes; DMI `bios_version` one of the entry's (else `tested-with-other-bios`, "tested with BIOS … only", `Support.tested_bios`; the badge stays "Tested by users"). Then the kernel (else `no-kernel-interface`, `read::MAINLINE_CUSTOM_REASON`): GameZone lists `custom`, exactly one `lenovo-wmi-other-<N>` with N 0 or 1, at least one of the entry's limits with a range that makes sense, and a CPU package sensor. Asked again at every entry, every limit write and every read while Custom is chosen | no Custom and no limits, with that reason; the fan curve stays `not-tested` |

The PCI bus is looked at only for a listed machine type, through `support::of`, which the service
and its start-up helper ask at their start. Apart from the GPU modes and Custom the service answers a
listed model as it answers the same laptop under an untested machine type: the test
`the_list_changes_no_answer_of_the_service` (an entry with the fan speeds alone), and the answers
kept in `crates/legion-controld/testdata/dbus/` for `83f5-linux-7.2`, for `mainline-tested` in
three boots (the start-up helper not run yet, run, and the display on the NVIDIA GPU) and for
`mainline-tested-6.17`. It logs that the machine type was tested by its owner, with
`firmware_fans`, its GPU control and whether Custom is allowed.
`support::gpu_unit_machine_types()` (the tested machine types and the shipped entries with
`gpu_modes`) is what `scripts/install.sh` and the postinst enable the GPU services on
(`GPU_MACHINE_TYPES`); a test keeps the three equal.

The fake laptops have test-only entries (`fake::MAINLINE_TESTED`, the fake laptop
`mainline-tested`). Four locks keep them out of a shipped program and off a real laptop:

1. They are compiled only with `cfg(any(test, feature = "fake-laptops"))`. The feature is only in
   the `[dev-dependencies]` of the service and the app; with resolver 3 dev features do not reach
   `cargo build --release -p …`.
2. `mainline_model` consults them only when `!Sysfs::is_live()`.
3. Their machine types are lower case and start with `fake-`, which no Lenovo `product_name` is
   (test `the_mainline_list_keeps_its_rules`).
4. `packaging/deb/build.sh` and `scripts/install.sh` search the built programs for `fake-mainline`,
   which a program holds whenever the entries are compiled in, and refuse them.

What an entry needs:

* the model report (DMI, BIOS, PCI ids and addresses, firmware-attribute ranges) and the reports of
  two GitHub accounts for thermal and charging modes (the machine type is in `USER_TESTED` first);
* a development build with the entry, tested by the owner; then the entry goes in with a comment
  that links the report;
* for `fan_speeds`: the readings change with load and Fn+Q (compared with Vantage where possible)
  and come near `fanN_max` under load; with the NVIDIA GPU's `power/runtime_status` suspended,
  System › Sensors kept open for 60 s (the app already reads the chip there) leaves it suspended,
  and its `runtime_active_time` does not grow;
* for `gpu_modes` (4.2): `class`, `vendor`, `device` and `boot_vga` of every display controller in
  Hybrid and in dGPU-only firmware mode, where the NVIDIA GPU must read `boot_vga` `1` (the one
  defence against a MUX switched outside the app); with iGPU only stored and the MUX switched in BIOS
  setup, the helper reports `display-on-dgpu` and the desktop starts; in an iGPU-only boot the GPU
  and its root port in D3cold, and the battery drain compared with Hybrid; Hybrid-Auto with the
  charger unplugged (the GPU sleeps), plugged in again, after a resume and with an external monitor;
  no `nvidia` in the initramfs;
* for `custom` (4.1.1): after a cold boot, Custom entered through the app, and every `current_value`
  of `lenovo-wmi-other` read by the owner with their own root commands: none may be 0, the GPU's
  included (the 82RG's firmware has empty slots after a boot, which would give the GPU a 0 °C
  target, and nothing initialises them here); Custom really runs (package power under a sustained
  load against Performance; on some models Custom does not take effect); each listed limit changes
  power or temperature as its unit says; what the firmware does on battery and on a USB-C charger;
  whether the setting calls wake the NVIDIA GPU; whether the device is created again on a charger
  change; on 6.17 to 7.1, what `current_value` reads after a mode change.

## 3. D-Bus (`io.github.legioncontrol.Daemon1`, polkit `change-settings` for every setter)

| Method | Args | Errors (besides NotAuthorized) |
|---|---|---|
| `SetThermalMode` | `s` incl. `"custom"` | NotSupported (no kernel support / not on the full-power adapter; through `lenovo-wmi-other` also while its watchdog holds), Io (entry failed, reverted to Balanced; through `lenovo-wmi-other` also no CPU temperature or a limit gone, before anything is written) |
| `SetPanelOverdrive` | `b enabled` | NotSupported, Io |
| `SetFanFullSpeed` | `b enabled` | NotSupported (switching off while the watchdog holds it), Io |
| `SetFanCurve` | `y mode, ay levels` (10) | InvalidValue (shape before polkit; values), NotSupported (watchdog tripped), Io |
| `SetCustomLimit` | `s limit, u value` | InvalidValue (unknown name, range/step; through `lenovo-wmi-other` also the driver's range now), NotSupported, Io (through `lenovo-wmi-other`: a written value that does not stick, reverted to Balanced) |
| `SetGpuMode` | `s mode` | InvalidValue, NotSupported (not offered; `dgpu` while the NVIDIA GPU is missing from the bus or prime-select blocks its driver), Io (the MUX could not be written or the choice not stored, see the write order in 4.2; `auto`: the lock service cannot be started, and the mode is then `hybrid`). Without the MUX interface no mode is offered, but `hybrid` leaves `auto` (4.2) |
| `SetGpuOverclock` | `b enabled, u core_mhz, u memory_mhz` | InvalidValue (range), NotSupported, Io |
| `SetPowerSourceModes` | `b enabled, s plugged_in, s on_battery` (names as in `SetThermalMode`) | InvalidValue (unknown name, `custom` on battery), NotSupported (no thermal modes; a newly chosen mode that is not in `thermal_modes`), Io (turned on, but the mode could not be applied: it stays off; or not stored). Only on a service with `Capabilities.power_source_modes` (4.4) |

Shape checks (`Request::custom_limit`, `Request::gpu_mode`, `Request::fan_curve`,
`Request::power_source_modes`) run before
polkit and never echo the argument. `StateChanged` is announced when any of these setting fields
changes (the watchdog warning by presence/sensor, not by reading; `gpu_auto` without `awake_ms`;
`battery_mode_restore`). `SetBatteryMode` also keeps the mode as the user's choice (4.5) when it
succeeds.

## 4. Daemon structure (`legion-controld`)

* `setter::execute(&Hw, &Request)` is the single entry. Single-write settings: `plan` + `apply`.
  The multi-step features delegate: `Firmware::{enter_custom, set_panel_overdrive, set_fan_full_speed, set_fan_curve,
  set_custom_limit}`, `Gpu::{set_gpu_mode, set_overclock}`. After a stock thermal-mode write it
  calls `Firmware::after_thermal_mode` and `Gpu::after_thermal_mode`.
* `Hw {sysfs, caps, firmware, gpu, power_modes, charging}`: cheap clone, used on the blocking pool with the hardware lock
  held. Modules write **only** via `setter::write_value` (no read-back: write-only targets,
  `gpu_mux`), `setter::write_checked` (skip-if-equal + read-back),
  `setter::read_value`, and `setter::enter_custom_profile` (the only path that writes `custom`:
  Performance, via Balanced from Quiet, then `custom`, each read back). `Target` has a variant per
  attribute; `Target::MainlineLimit(l)` is the `current_value` of a CPU limit of
  `lenovo-wmi-other` (4.1.1), an empty path (no file) for a GPU limit or without the device, and is
  written only through `setter::write_verified`. Leaving Custom always passes through Balanced
  (`profile_steps`).
* Hooks (`hooks.rs`): after every state read `Ctx` calls `Firmware::on_refresh(&hw, &Change)`,
  `Gpu::on_refresh(..)` and `Charging::on_refresh(..)` (4.5); `Change {cause:
  Start|Poll|Resume|OwnWrite, before, after}` with helpers
  `thermal_mode_changed`, `ac_changed`, `dgpu_woke`. Return true if anything
  was written (the state is read again). `OwnWrite` follows the daemon's own setters (react only
  if needed).
* `fill_state` adds daemon knowledge to each snapshot (`Firmware::fill_state` takes the
  capabilities too, for 4.1.1); `extend_capabilities` adjusts the start-up capabilities;
  `poll_interval()` asks the monitor to read without clients (`None` = idle).
* Monitor: polls at the smallest of (2 s with clients, module intervals); `platform_profile`
  POLLPRI wakes it; logind `PrepareForSleep(false)` + 3 s → next read has `Cause::Resume`;
  `PrepareForSleep(true)` → `Ctx::before_sleep` (the charging mode, 4.5). Without
  our kernel module a poll keeps the last thermal mode unless that signal, a charger change or 30 s
  call for a read (ARCHITECTURE.md, rule 12);
  `Cause::Start` once after the bus name is claimed. The thermal mode per power source has a loop of
  its own (4.4). AC changes, Fn+Q / E7 and dGPU runtime-PM
  changes are seen as State diffs.
* Test fixtures: `setter::testing::{fake_82rg, fake_laptop, hw, hw_started, put}` build a fake laptop of
  `crates/legion-control-core/tests/models/` and an `Hw` (`hw_started` with the capabilities as `main`
  makes them, `setter::start_capabilities`); `setter::written` lists what a test wrote. What
  GetCapabilities and GetState answer at the start on every fake laptop is kept in
  `crates/legion-controld/testdata/dbus/` (`LEGION_CONTROL_BLESS=1` writes it again).

### 4.1 Firmware settings

* **Overdrive**: `write_checked(PanelOverdrive)`, and the explicit choice is stored. After `Resume`
  only: if a choice is stored and `panel_overdrive` differs, it is written again. Nothing is written
  at start.
* **Full speed**: `write_checked(FanFullSpeed)`; the user's choice is kept in memory (to restore it
  after the watchdog). Switching off is refused while the watchdog holds it.
* **Fan curve**: validated (mode 1..3, 10 levels within `caps.fan_curve`, non-decreasing) and stored
  in `firmware.json`; if Custom is active `fan_curve` is written (`format_fan_curve`), else it is
  only stored. Refused while the watchdog is tripped. `fill_state` reports the stored curve.
* **Custom limits**: validated against `caps.custom_limits` (range + step) and stored; if Custom is
  active `write_checked(CustomLimit(l))`, else they are only stored. `fill_state` reports stored
  values outside Custom (sysfs reports the firmware's inside).
* **Enter Custom** (`enter_custom`): needs `ac_full_power == Some(true)` (NotSupported
  otherwise); `write_value(CustomPrepare, "1")`; `enter_custom_profile`; checks
  `custom_active`; writes all 7 limits in `CustomLimit::ALL` order (stored value, else the profile
  slider's `custom_default`, which must be inside the kernel range); then the stored curve if
  any; sets `custom_selected = true` and persists it. Any failure after the profile switch writes
  Balanced through `plan`/`apply` (`Request::ThermalMode("balanced")`), clears `custom_selected`
  and returns the error.
* **Leave Custom**: `after_thermal_mode(stock)` clears `custom_selected`.
* **Re-apply** (only while `custom_selected`), from `on_refresh`:
  `Start` — if the firmware is still in Custom (`custom_active`), limits + curve are written again;
  if not, `custom_selected` is cleared (a reboot or another tool left Custom). `Poll` with
  `thermal_mode_changed` (E7, Fn+Q, `_Q74`): still `custom_active` → rewrite all; firmware left
  Custom (GZ 45 != 0xFF) → the user left it (Fn+Q): `custom_selected` is cleared. `ac_changed`: back
  on the full-power adapter and not `custom_active` → the full entry runs again; `custom_active` →
  rewrite all; on battery → nothing (the firmware arms it). `Resume`: not active → full entry
  (if on full AC), active → rewrite all. Rewrites happen after the event (the firmware's table is
  already applied).
* **Watchdog** (always on with Custom): armed while
  `custom_selected` or `custom_active`; `poll_interval` = 1 s while armed. Sensors: hwmon
  `temp1_input` (EC CPU) and `temp2_input` (EC GPU, ENODATA = no reading). It trips when either is
  ≥ 95 °C for 5 consecutive seconds, or when the CPU reading is missing for 5 s (sensor
  `"unknown"`, celsius 0): `write_checked(FanFullSpeed, "1")`, and `thermal_warning` is set (highest
  reading, start time). It releases when both readings are < 85 °C: the warning is cleared and the
  user's full-speed choice restored. Every trip and release is logged.
* **Persistence** `firmware.json` (state store):
  `{"version":1,"panel_overdrive":null|bool,"custom_selected":bool,
  "custom_limits":[{"limit":"cpu-long-term","value":85},…],"fan_curve":null|{"mode":2,"levels":[…]}}`.
  Unknown/corrupt → defaults (Store::load does that).

### 4.1.1 Custom through the standard drivers (`firmware::mainline`)

On a machine type of `MAINLINE_TESTED` whose entry has `custom` (2.1), Custom is GameZone's
`custom` profile and its CPU limits are the `current_value` files of `lenovo-wmi-other`
(`/sys/class/firmware-attributes/lenovo-wmi-other-<N>/attributes/<name>/`). The service takes this
way when `Capabilities.mainline_custom` is true, which is never so on the 82RG: `enter_custom`,
`set_custom_limit`, `on_refresh` and `fill_state` each go to `firmware::mainline` in their first line.

* **Discovery** (`Sysfs::capabilities`, start-up only): the entry's limits, in `CustomLimit::ALL`
  order, each where its setting is of `type` `integer`, `min_value` < `max_value`, `default_value`
  inside and on a step of `scalar_increment` (0 counts as 1), all of them numbers, and
  `current_value` is a file; anything else leaves that limit out. Then `custom` is offered when
  GameZone lists it, at least one limit is left and `cpu_package_sensor` finds `k10temp`'s `Tctl` or
  `coretemp`'s `Package id 0`. The device must be the only `lenovo-wmi-other-<N>`, with N 0 or 1
  (the unit opens only those).
* **Never**: a `current_value` in the capabilities or the state, or by a poll; any other setting of
  the driver (the GPU's, `gpu_mode`, `dgpu_enable`, …); a GPU limit; the fan curve or full speed.
* **Enter** (`mainline_enter`, also every re-entry): the support list again (`custom_mode_refused`);
  refused while the watchdog holds; NotSupported unless the laptop's own adapter input is online
  (`Sysfs::ac_online`, the `Mains` supply: without our module the full-power adapter cannot be told
  from a weaker one on it); Io, before any write, without a CPU temperature or with a limit's
  `current_value` gone. Then `enter_custom_profile` (Performance, `custom`), every limit through
  `write_verified` (the stored value if both the start-up range and the driver's range now take it,
  else the driver's `default_value`), every written `current_value` read once more and the mode read
  once: a difference is an error. Any error from the profile switch on: Balanced (`leave_custom`),
  the choice forgotten, `Io("entering Custom failed (…); reverted to Balanced")`. On success the choice is
  stored and the written values are what `fill_state` reports while Custom runs.
* **Limit** (`mainline_set_limit`): the start-up range, the support list, the driver's range now
  (InvalidValue). Written only while the watchdog does not hold, the adapter input is online and one
  read of the mode says Custom; then stored. InvalidValue or NotSupported from the kernel is returned
  and nothing is stored; a value that does not stick leaves Custom for Balanced.
* **Re-apply** (`mainline_decision`, only while Custom is chosen; Custom = GameZone reports it,
  plugged = the adapter input online):

  | Cause | Custom, plugged | Custom, not plugged | not Custom, plugged | not Custom, not plugged |
  |---|---|---|---|---|
  | `Start` | Enter | Leave | Forget | Forget |
  | `Resume` | Enter | Leave | Enter | Forget |
  | `Poll` | Rewrite if the charger or the mode changed, else Nothing | Leave | Forget | Forget |
  | `OwnWrite` | Nothing | Nothing | Nothing | Nothing |

  A poll goes by what runs, not only by what changed since the last read: the read right after one
  of the service's own writes (a limit stored on battery, the keyboard light) acts on nothing and
  may be the first to see the charger go or Fn+Q, so the next poll, within a second while Custom
  is chosen, does it. Our limits are written again only on the adapter. A mode that cannot be read
  (and is not Extreme) may still be Custom: on battery Leave, plugged in Nothing, so the choice and
  the watchdog stay until a read of the mode decides.

  Enter: the whole entry; on an error the choice is forgotten, and one more read of the mode
  leaves Custom for Balanced if it still runs. Rewrite: the limits and the check again (the whole
  entry once after a resume); on an error Balanced. Leave: Balanced, and the choice forgotten (on
  battery Custom is not kept waiting: rule 3). Forget: no write. A choice the support list no longer
  allows (another BIOS, `legion_laptop` loaded, the GPU gone) is forgotten through `forget_custom`,
  which leaves for Balanced if the firmware still runs Custom.
* **Watchdog** (`watchdog::Points`): armed while Custom is chosen or runs, 1 s polls. It reads only
  `cpu_package_celsius()` and trips at the CPU temperature limit written (else 100 °C) plus 5 °C, or
  without a reading, for 5 s: Balanced, the choice forgotten, `thermal_warning` with `action`
  `left-custom`. A trip on a read where the firmware runs another mode (Fn+Q at that moment)
  writes nothing and only forgets the choice, with the same warning and hold; one where the mode
  cannot be read leaves for Balanced. While it holds,
  entry is refused (the app's Performance page, Dashboard and tray do not offer Custom) and Custom
  chosen elsewhere is left again. It releases below 85 °C without a write.
* Starting the service: a chosen Custom that the firmware still runs is entered again on the adapter
  and left for Balanced on battery; one it no longer runs is forgotten. With a mode that cannot be
  read the choice is kept on the adapter and left for Balanced on battery. `firmware.json` is the same
  file as on the 82RG.

### 4.2 GPU modes and overclock

Every GPU mode change but Hybrid ↔ Hybrid-Auto applies at the next boot; the daemon never reboots.
Any mode can be chosen from any running mode (one restart, no stop in Hybrid).

* **MUX** (`GpuMux`: `1` dGPU only, `0` Hybrid; the kernel sets GZ 65(0) before `0`, harmless):
  applies at the next boot, while `gpu_mux` keeps reading the running one. A written change is
  recorded as `mux_requested` in the runtime store; writing the running boot's MUX mode clears it
  (Undo). A reboot empties `/run`, so the record clears itself. A write of another mode than the
  recorded one that fails with `-EIO` may have reached the firmware (the kernel module reports a
  call slower than 2 s as failed, although it ran): the record stays, marked `mux_unconfirmed`
  (`State.gpu_mode_unconfirmed`), and the next `SetGpuMode` writes the MUX whatever its target,
  also for the running mode. A write that succeeds clears the mark.
* **iGPU only** is a driver block applied at start-up, never a runtime eject: the
  firmware's own switching (`igpu_mode` / `dgpu_notify`, GZ 65/66) detaches the dGPU while the
  NVIDIA driver and its clients (compositor, Xwayland) hold it, which is not safe. The daemon only
  stores the request and reports what the start-up helper did:
  * Request: `gpu-boot.json` in the state store, `{"version":1,"mode":"hybrid"|"igpu-only"}`;
    missing, corrupt or of another version = Hybrid.
  * Start-up helper: `legion-control-gpu-boot.service` (`legion-controld --gpu-boot`,
    `gpu::boot`), enabled into sysinit.target, `DefaultDependencies=no`, before
    `systemd-udevd`, `systemd-udev-trigger` and `systemd-modules-load`; always the live root
    (`LEGION_CONTROL_SYSFS_ROOT` ignored). If `/run/legion-control-gpu-boot/status.json` exists
    the boot is decided and nothing changes. Otherwise, for a request `igpu-only`, guards in
    order: the support list allows the GPU modes (`legion_control_core::support`: a tested machine
    type with its tested GPU by PCI id, any BIOS, or one of `MAINLINE_TESTED` with its GPU, 2.1;
    else `unknown-model`), the dGPU (`0000:01:00.0` on the tested machine types, found by its PCI
    ids on `MAINLINE_TESTED` ones) is an NVIDIA display controller, it is a
    VGA-class function (`class` `0x0300xx`) whose `boot_vga` reads exactly `0` (MUX dGPU-only
    guard, also for a MUX switched in BIOS setup or elsewhere: `1` → `display-on-dgpu`; a 3D
    controller, or a missing or unreadable `boot_vga` → `display-unconfirmed`, since the kernel
    and the VGA arbiter only consider VGA-class functions), an AMD/Intel display controller has
    `boot_vga` `1`, neither `/sys/module/nvidia` nor `/sys/module/nouveau` exists. All pass → write (temporary file + rename, in this order)
    `/run/udev/rules.d/70-legion-control-igpu-only.rules` (runtime PM `auto` for every NVIDIA PCI
    function on add), `/run/modprobe.d/legion-control-igpu-only.conf` (`blacklist` and
    `install <m> /bin/false` for `nvidia`, `nvidia_drm`, `nvidia_modeset`, `nvidia_uvm`,
    `nvidia_peermem`, `nouveau`, `nova_core`, `nova_drm`), then the status. It always writes the
    status (world-readable): `{"version":1,"requested":…,"applied":"hybrid"|"igpu-only",
    "reason":null|"not-requested"|"display-on-dgpu"|"display-unconfirmed"|
    "driver-already-loaded"|"no-nvidia-gpu"|"no-boot-igpu"|"unknown-model"|"write-failed"}`.
    Fails open (any doubt → Hybrid with the reason). A crash or failed write after the modprobe
    file leaves the driver blocked without a status; `Sysfs::gpu_boot_status` reports that boot
    as `igpu-only` from the modprobe file. The gate never deletes a file, never writes `/sys` itself,
    never removes the PCI device and makes no firmware call. udev, applying the generated rule at
    coldplug, sets `driver_override` (a name no driver has) and runtime PM `auto` on every NVIDIA
    function: the modprobe block alone let Ubuntu load and bind nvidia.ko at display-manager time
    (seen on the 82RG). Drop-ins skip `gpu-manager.service` and `nvidia-powerd.service` in such a
    boot (`ConditionPathExists=!` the modprobe file). With no driver bound, runtime PM suspends the root port and its power resource cuts the
    GPU's rails.
  * Capabilities: `igpu-only` is offered after `auto` only with the MUX (or without it, below),
    where `support::Support::gpu_modes_refusal` allows (else the support list's reason), and when the status exists with reason `not-requested`, `null` or
    `display-on-dgpu` (the helper works; choosing iGPU only moves the MUX as well), so also in a
    dGPU-only boot. After `display-on-dgpu` with the MUX on Hybrid (e.g. started on a monitor wired
    to the NVIDIA GPU) it is offered and the request kept, but the next start-up may skip it again:
    `Unavailable{gpu-mode, "igpu-only", display-on-dgpu}` comes with the offer, as the reason to
    show. Not offered:
    `Unavailable{gpu-mode, "igpu-only"}` with code `gpu-boot-not-run` (no status while
    `igpu-only` is stored), `gpu-boot-after-restart` (no status while Hybrid is stored, e.g. right
    after installing: nothing failed), the status reason (another guard failed), or
    `not-on-this-model`. `gpu_auto_lock` (or, in the version before it, an `auto` entry with code
    `unsafe-not-implemented`) also tells the app that iGPU only is applied at start-up: an app facing
    an older service (which offers `auto` and ejects the dGPU at once for either) offers neither. In
    an iGPU-only boot
    `gpu_overclock` is withdrawn (`driver-not-loaded`).
  * `fill_state`: wherever the result is `hybrid`, running or next, it is `auto` while the flag of
    Hybrid-Auto is set. Running = `dgpu` if `gpu_mux` = 1, else `igpu-only` if the status says applied
    `igpu-only`, else `hybrid`. Next MUX = `mux_requested`, else the running MUX; next = `dgpu` if
    the next MUX is dGPU only, else the request. `gpu_mode` = running; `gpu_mode_pending` = next if
    it differs; `gpu_mode_unconfirmed` = `mux_unconfirmed`.
  * **Invariant**: the next boot never has the MUX on dGPU only together with a stored `igpu-only`
    request (the panel would be wired to a GPU without a driver: a black screen). `SetGpuMode`
    keeps it by write order (`mux::plan`); it stops at the first failed write, and every partial
    result is safe:

    | Target | 1st write | 2nd write |
    |---|---|---|
    | `dgpu` | store Hybrid, before every `GpuMux` `1`, or if `igpu-only` is stored | `GpuMux` `1`, unless the next MUX is dGPU only already |
    | `igpu-only` | `GpuMux` `0`, if the running or the pending MUX is dGPU only, or `igpu-only` is not stored yet | store `igpu-only`, if not stored |
    | `hybrid`, `auto` | `GpuMux` `0`, if the running or the pending MUX is dGPU only | store Hybrid, if `igpu-only` is stored |

    `auto` and `hybrid` end with a third write, setting or removing the flag of Hybrid-Auto if it
    differs. It has no part in the invariant, and `igpu-only` and `dgpu` leave it alone.

    While `mux_unconfirmed`, the `GpuMux` write is never skipped.

    No write needed = Unchanged. The running mode takes a pending change back (the banner's
    Undo). The first write is made even when it should have been made already, because the daemon
    can be wrong about it: for `igpu-only`, the runtime record of a dGPU-only request can be lost;
    for `dgpu`, the file can still hold `igpu-only` (not readable at start, or a rename whose
    directory sync failed, which a power cut undoes). Both writes are idempotent. The store syncs
    the file and its directory before the next write; if it can't, `dgpu` fails and the MUX stays.
    A failed save reads the request back from disk (a best guess, for `fill_state`).
    `dgpu` is refused before any write while a Hybrid-MUX boot has no NVIDIA device on the bus
    (absent, not driverless) or `/etc/prime-discrete` reads `off`. No dGPU-idle check.
  * Start hook (`Cause::Start`): a stored `igpu-only` request is cleared (Hybrid stored, logged)
    when the next MUX is dGPU only, i.e. in a dGPU-only boot unless a Hybrid MUX change is pending
    (`mux_requested` = hybrid: the user chose iGPU only from that boot); when the status shows it
    requested but not applied because a guard other than `display-on-dgpu` failed (no restart would
    bring it); or when the kernel module's MUX interface is missing (the helper does not need the
    module, so a module that failed to build or load would otherwise block the driver in every boot
    with no way back in the app). A boot the helper did not run in (masked) keeps the request. Also
    at start: if `igpu_mode` reads `1` or `2` (GZ 65 was written since the module loaded) in a
    Hybrid boot with no dGPU-only request pending, it is reset by a `GpuMux` `0` write (GZ 65(0)
    first), so no firmware eject stays armed.
  * The helper's own check (the NVIDIA GPU must say it is not the boot display) is the backup for a
    MUX switched outside the app; its `boot_vga` reading in a dGPU-only boot has not been
    confirmed on the 82RG, so nothing above relies on it. On a `MAINLINE_TESTED` machine type,
    where no MUX is moved, it is relied on; its owner confirmed it (2.1).
* **Hybrid-Auto** (`auto`) is Hybrid plus a lock service. Plugged in it is exactly
  Hybrid. On battery no program that did not have the NVIDIA GPU open when the lock engaged can open
  it, not even as root, so the GPU sleeps once the programs that did are idle or closed. Those
  programs, the driver itself (cable change, suspend, a screen on its outputs) and tools that read
  PCI config space or link attributes (`lspci`) can still wake it. Nothing is ejected, unbound,
  killed or re-permissioned, and no NVIDIA, desktop or firmware interface is used.
  * Choice: the file `gpu-auto.json` in the state store, `{"version":1}`; only its existence counts.
    Offered after Hybrid with the MUX (or without it, below) where
    `support::Support::gpu_modes_refusal` allows, in any boot, else
    `Unavailable{gpu-mode, "auto", <the support list's code>}`. `gpu_auto_lock` is true in every service that
    means this mode by `auto`. Offer and send `auto` only if it is true and `gpu_modes` has it.
  * Service: `legion-control-gpu-auto.service` (`legion-controld --gpu-auto`, `gpu::auto`), enabled
    into graphical.target, skipped without the file and in an iGPU-only boot (two conditions). It
    runs from boot without the app, the daemon or our kernel module. It ends with success when the
    file is gone, or at once when the built-in screen is on the NVIDIA GPU (dGPU only); anything else
    in the way of a lock is reported in the status. After a `SetGpuMode` in a Hybrid boot the daemon starts (`auto`) or stops (`hybrid`) it
    through systemd and waits for the result, also when the mode was set already. If it cannot be
    started, the file is removed and the call fails with Io. Not in `--session-bus` mode.
  * Without our kernel module there is no MUX interface and no mode is offered, but the lock service
    runs on. `hybrid` is accepted all the same while the file is there: it removes the file, stops
    the service and writes no MUX. Not while another change is pending or the built-in screen is on
    the NVIDIA GPU. The app offers that one change when `gpu_modes` is empty and `gpu_auto` is set.
  * Never the GPU the desktop runs on. That is the one with the built-in screen (eDP, LVDS or DSI
    connector `connected`), not the one the firmware started on: with a monitor on an output of the
    NVIDIA GPU that can be the NVIDIA GPU in Hybrid too. Another GPU has it and the NVIDIA GPU does
    not = it can be locked. No GPU has it = only with `boot_vga` `0`. Otherwise nothing is locked:
    `failed` with `display-on-dgpu`, decided again on every look. An engaged lock goes only when the
    NVIDIA GPU certainly has the screen (a closed lid changes nothing).
  * Lock: a cgroup-v2 device filter (`BPF_PROG_TYPE_CGROUP_DEVICE`), generated for the numbers of the
    moment and attached to the root cgroup through a link that is **not pinned**, so it lives as long
    as the process. It refuses (EPERM) to open a listed char device for reading or writing to every
    process but the exempt ones; mknod stays allowed. Listed, found again on every look: the char
    majors named `nvidia*` in `/proc/devices` and 195, and every `dev` number in sysfs below the
    functions of the GPU's slot (DRM, I2C, HDMI audio), without `input`, `block` and a USB
    controller. While a screen is connected to the GPU its sound devices are not refused: PipeWire
    opens them only when something plays, and the screen has the GPU powered anyway. Who has them
    open is a holder like the others. Exempt until they exit (PID and start time): the processes that have a listed number
    open when the lock engages, and logind, which opens the card node for the compositor (GNOME
    closes it while no screen is on it).
  * Engaging: every listed device file must pass `faccessat(R|W)` (else `unverifiable`); scan and
    attach, scan again and attach the final list, drop the first link; then every one must be refused
    with EPERM (else `not-refused`). `faccessat` runs the kernel's open check without calling the
    driver, so it cannot wake the GPU. The last check runs again on every look, after renewing the
    lists (the new filter is attached before the old link goes). Any failure unlocks, reports
    `failed` and means plain Hybrid until the next unplugging or service start; without a driver or
    device numbers, or with `display-on-dgpu`, it is tried again on every look.
  * When: on battery for 3 s without interruption; released at once when power returns. On battery =
    at least one supply of type Mains or USB* (without `scope` Device), and all of them read
    `online` 0. Anything unknown or unreadable counts as plugged in. The active session of seat0
    (logind) decides about logins, since a compositor that starts under the lock loses the GPU's
    outputs: class `greeter` = unlocked; a user's graphical session = locked once a process of that
    user has a DRM node of the GPU open and the session is 10 s old, or after 60 s; no session or a
    text console = an engaged lock stays, else locked after 60 s.
  * Verdict: none for 30 s after locking or resuming (the driver wakes the GPU for the cable change,
    ~22 s on the 82RG). Asleep = `runtime_status` suspended, GPU and root port in D3cold, the port's
    ACPI power resource off. In use = awake for 30 s without a break, by `runtime_active_time`, which
    also shows the wakes between two looks.
  * Looks: kernel uevents (`power_supply`, `drm`, `sound`, `module`), logind (sessions, suspend), and
    a timer: 60 s plugged in, asleep or failed, 15 s in use or at the login screen, 5 s settling, 1 s
    waiting for a desktop, 3 s without one; while locked, every 0.5 s for 5 s after a `drm` event,
    because a connector's `status` changes only once the compositor has probed it.
  * Status: `/run/legion-control-gpu-auto/status.json` (0644, replaced atomically), removed by systemd
    with the service. `gpu_mode` `auto` without `gpu_auto` in a Hybrid boot = the service does not
    run, so nothing is locked. `holders` are filled while locked, those with GPU memory mapped first;
    `desktop` marks processes never to be offered for closing: those with a DRM primary node of any
    GPU open (compositor, Xwayland, logind), those that only use the sound or I2C devices, and
    NVIDIA's own daemons. `awake_ms` counts from the moment the lock engaged.
  * switcheroo-control: GNOME starts "discrete GPU" apps with NVIDIA-only variables while that service
    is on the bus, and they would fail under the lock. The lock service stops it while locked, if it
    is active, and starts it again afterwards (marker `switcheroo-paused` in its runtime directory;
    `ExecStopPost=` does it after a crash). The lock does not depend on it.
  * nvidia-powerd (Dynamic Boost) has the GPU open and keeps it. If it ends while locked, the filter
    refuses its new process, and its unit gives up for the rest of the boot. So the lock service
    notes whether it was active when the lock engaged (marker `powerd-was-active`), and starts it
    again after the lock (failures reset) if it no longer is and has not been disabled.
* **Without the MUX interface** (`MAINLINE_TESTED`, 2.1): where the support list allows the GPU
  modes without our kernel module (`GpuControl::WithoutMux`), `gpu::Interface::WithoutMux` takes
  the place of the MUX; everything else of this section holds. `Interface` is decided once per
  daemon run: `Mux` where our module is used (every 82RG tree, whatever its GPU: the old code),
  `WithoutMux` there, `None` elsewhere. None of our module's files is read or written by the last
  two: no `gpu_mux` (also not for the lock service's verbs), no `igpu_mode`.
  * Offer: the core gives Hybrid (`Unavailable{gpu-mode, "dgpu", not-tested}`, no clock offsets);
    the service adds Hybrid-Auto and iGPU only as above. Display check per boot: at its start the
    service runs the start-up helper's display checks (`boot::display_guards`) on the GPU the
    support list compared. A boot that fails them (`display-on-dgpu`, `display-unconfirmed`,
    `no-boot-igpu`) has no mode at all: `gpu_modes` is empty, with
    `Unavailable{gpu-mode, null, <that code>}`; the app shows the start-up reason in its own words.
  * `fill_state`: running = `igpu-only` if the status says applied `igpu-only`, else none while the
    display check failed (never reported as `dgpu`), else `hybrid` (`auto` with the flag); next =
    the request (`auto` with the flag); `gpu_mode_pending` = next if it differs from a running
    mode; never `gpu_mode_unconfirmed`.
  * `SetGpuMode`: `mux::plan` from a Hybrid boot without a MUX change, less every `GpuMux` write:
    only the request and the flag, in that order. `dgpu` is refused. Leaving Hybrid-Auto in a boot
    without modes goes through `mux::leave_auto` as without our module.
  * Start hook: a stored `igpu-only` request is cleared when the display check failed, or when the
    helper was asked for it and left the boot in Hybrid for any reason, `display-on-dgpu` included
    (no MUX can be moved back). A boot the helper did not run in keeps it. The firmware iGPU mode
    is never reset (there is none to reset).
  * Lock service: after `hybrid` it is stopped, after `auto` started unless the display check
    failed; nothing in an iGPU-only boot.
  * Owner protocol (2.1): `boot_vga` of the NVIDIA GPU reads `1` in a dGPU-only firmware boot, and
    the rest of the list there.
* **Overclock** (NVML, `dlopen("libnvidia-ml.so.1")`): `extend_capabilities` keeps
  `gpu_overclock` only if the library and its symbols load (no `nvmlInit` at start). Values are
  validated (0..=max) and `{enabled, core_mhz, memory_mhz}` is kept in `gpu.json`. Applies when enabled AND
  `ac_full_power` AND thermal mode ≠ Quiet AND the dGPU is present: `nvmlInit_v2` →
  handle by PCI bus id `00000000:01:00.0` → `nvmlDeviceSetClockOffsets` (graphics and memory,
  P0) or fallback `nvmlDeviceSetGpcClkVfOffset` / `nvmlDeviceSetMemClkVfOffset` → read back →
  `nvmlShutdown` (no handle stays open: it would keep the dGPU awake). Disabled, Quiet or
  battery → set 0, but only if the dGPU is `active` (offsets are lost in D3cold anyway). The dGPU is
  never woken just to poll; a user's own change may wake it. While Hybrid-Auto has the GPU locked
  there is no NVML call at all (it would be refused): the choice is only stored, and what was applied
  is remembered. Applied again on `Resume`, on `dgpu_woke`, on `gpu_unlocked`, on `ac_changed` (to full power) and in `after_thermal_mode`. `gpu_overclock_applied`
  = last apply succeeded and conditions still hold. Read-back: equal, or at most 2 MHz off and inside
  0..=max (the driver rounds memory offsets to even numbers: +223 → +222); an offset of 0 must read 0.
  Anything else is a failure: both go back to 0. The stored and reported values stay the user's. Memory:
  the user's MHz go to NVML as they are; the memory clock moves by half of it (measured on the 82RG: +200 →
  7101, +300 → 7151, base 7001 MHz), and the GPU overclock card of Game tools says so. `SetGpuOverclock`
  with `enabled` false stores the offsets too, so they can be set at any time.
* **Persistence**: `gpu.json` (state): `{"version":1,"overclock":{"enabled":false,
  "core_mhz":100,"memory_mhz":200}}`; `gpu-boot.json` (state): `{"version":1,"mode":"hybrid"|
  "igpu-only"}`; `gpu-auto.json` (state): exists while Hybrid-Auto is chosen; `gpu-pending.json` (runtime): `{"version":1,"mux_requested":null|"hybrid"|"dgpu",
  "mux_unconfirmed":bool}` (other fields are ignored).

### 4.3 Sandbox (`data/legion-controld.service`)

`ReadWritePaths=-…` for every writable attribute above except `igpu_mode` and `dgpu_notify`, which
the daemon never writes, among them the `current_value` of the four CPU limits of
`lenovo-wmi-other-0` and `-1` (4.1.1): eight lines written out, since systemd takes no globs there,
and a test keeps them equal to what `Target::MainlineLimit` can name. A device that is created again
while the daemon runs (its driver reloaded) leaves the bind mount on the old one: writes fail, and
Custom is left for Balanced, until the service restarts; `StateDirectory=legion-controld` (also holds `gpu-boot.json`),
`RuntimeDirectory=legion-controld` + `RuntimeDirectoryPreserve=yes`; `BindPaths=` +
`DeviceAllow=` for `/dev/nvidiactl`, `/dev/nvidia0` (not `/dev/nvidia-uvm`: NVML does not use it);
`CapabilityBoundingSet=CAP_SYS_ADMIN` (NVML needs it to set clock offsets). `ProcSubset=pid` and
`ProtectProc=invisible` stay: the daemon cannot see other processes, so "GPU in use" comes from
runtime PM, not from `/proc`. The daemon only reads
`/run/legion-control-gpu-boot/status.json` and `/etc/prime-discrete` (readable under
`ProtectSystem=strict`); the unit needs nothing more for iGPU only.

`RestrictAddressFamilies=AF_UNIX AF_NETLINK`: the second one only for the kernel's events (4.4).
The unit has no `Condition…=` or `Assert…=`: either would break the D-Bus activation.
`Environment=LEGION_CONTROL_BOOT_ID=%b`: this boot's ID for 4.5, which `ProcSubset=pid` hides in
`/proc/sys/kernel/random/boot_id` (systemd fills in `%b` when it loads the unit).

`data/legion-control-gpu-boot.service` (the start-up helper): `Type=oneshot`,
`RemainAfterExit=yes`, `TimeoutStartSec=10s`, `RuntimeDirectory=legion-control-gpu-boot` (0755,
preserved), `UMask=0022`, `ProtectSystem=strict` with `ReadWritePaths=/run` only,
`ProtectKernelTunables=yes`, `ProtectKernelModules=yes`, `PrivateDevices=yes`,
`PrivateNetwork=yes`, an empty `CapabilityBoundingSet=`, `@system-service` minus
`@privileged @resources`. No `PrivateTmp=` and no `StateDirectory=`: both add mount dependencies
on `/tmp` or `/var` that order the unit after udev (a cycle). `scripts/install.sh` enables it;
`scripts/uninstall.sh` disables it first.

`data/legion-control-gpu-auto.service` (the lock service of Hybrid-Auto): `Type=notify`,
`Restart=on-failure` (5 starts in 10 min), `WatchdogSec=3min`, `RuntimeDirectory=` (not preserved),
`CapabilityBoundingSet=CAP_BPF CAP_NET_ADMIN CAP_SYS_PTRACE CAP_DAC_READ_SEARCH` (the filter needs the
first two together, looking at other users' `/proc/PID/fd` the others), `ProtectSystem=strict`,
`ProtectHome=`, `PrivateTmp=`, `ProtectKernelTunables=`, `ProtectKernelModules=`,
`ProtectControlGroups=`, `PrivateNetwork=yes` with `AF_UNIX AF_NETLINK`, `@system-service` minus
`@privileged @resources` plus `bpf`. It has no `PrivateDevices=`, `DevicePolicy=`, `DeviceAllow=` or
`ProtectClock=` (systemd's own device filter would fake the check), nor `ProcSubset=`,
`ProtectProc=` or `PrivatePIDs=` (it needs the real process IDs); a unit test guards this. The
daemon's unit needs nothing for it: the daemon only reads the status file, and starting the service
goes through systemd. `scripts/install.sh` enables it and restarts it if it runs; `scripts/uninstall.sh` stops and
disables it first.

### 4.4 Thermal mode per power source (`crate::power_modes`)

Switches the thermal mode when the charger is connected or removed, without any client. Off by
default.

* **Power source** (`Sysfs::power_source`, shared with Hybrid-Auto): plugged in = a supply of type
  Mains or USB* (without `scope` Device) reads `online` other than 0, so any charger; battery = there
  is at least one and all read 0; anything else is unknown, and then nothing is done.
* **When**: only on a change, i.e. when the source differs from the one last acted on for 3 s without
  interruption. That one is stored, so a start of the service (boot, update) and a resume follow the
  same rule: they act on another source and do nothing on the same one. Never on polls. One try per
  change: a failure is logged and not repeated.
* **The user's own pick** (app, Fn+Q, GNOME) stays until the next change. `SetThermalMode` during the
  3 s also cancels the switch that is due. A pick past the service in those 3 s does not: GNOME
  itself sets the profile at that moment (it ends its low-battery power saving when the charger is
  connected), and the two look the same.
* **Low battery**: GNOME switches to its power saver once, when the battery becomes low (20 % by
  UPower's default), also because the charger was just removed, and does not ask again after another
  write (gnome-settings-daemon 50.0, power-profiles-daemon 0.30). So a change to battery at 20 % or less
  leaves the mode alone when it is Quiet already. Turning the switch on does not: that is a request.
* **Turning it on** applies the mode for the current source before the reply, whatever the mode was;
  if that fails it stays off. With an unknown source it is on and waits for the first known one.
  Other modes given while it is on are only stored, for the next change.
* **How**: `setter::execute(Request::ThermalMode)`, the path of `SetThermalMode`: detours through
  Balanced, leaving and entering Custom, GPU offsets. `plugged_in` Custom uses the entry of 4.1; when
  that is refused (not the full-power adapter, no kernel module) or fails, Performance is applied and
  the log says why; a charger that turns out stronger later is no change. Never Custom on battery.
* **Wake-ups**: kernel uevents of `power_supply` (`core::uevents`), a resume (4, Monitor), the
  setter, and the end of the 3 s. Each look reads only the power source. Without the event socket it
  looks every 5 s.
* **At boot**: `legion-control-power-modes.service`, a oneshot enabled into graphical.target with
  `ConditionPathExists=|` the second file below (and `|` the file of 4.5: either one starts it),
  starts `legion-controld.service`. By `ExecStart=`, not
  `Wants=`: systemd starts the dependencies of a unit whose condition fails. After multi-user.target,
  the display manager, power-profiles-daemon and UPower, because the daemon looks for features once,
  when it starts, its sandbox binds the NVIDIA nodes that exist then, power-profiles-daemon restores
  its own last profile when it starts, and UPower GNOME's "Preserve battery health" (4.5).
* **Persistence** (state store): `power-modes.json` `{"version":1,"plugged_in":"performance",
  "on_battery":"quiet"}`, kept while off; `power-modes-on.json` `{"version":1,"acted_on":null|
  "plugged-in"|"battery"}`, which exists while it is on (only that counts). Unknown or corrupt = the
  default modes; no source acted on.
* **Rules for a client**: offer it and call the setter only with `Capabilities.power_source_modes`.
  Modes to offer: `thermal_modes`, filtered by `PowerSource::allows`, plus the stored one. A stored
  Custom is kept and accepted while it is not offered. Always send all three arguments.

### 4.5 Charging mode after a start (`crate::charging`)

The charging mode lives in the EC, so the firmware or BIOS setup can change it while Linux is off
(seen on the 82RG: a restart with time spent in BIOS setup turned Conservation into Rapid charge,
without any request to the service).

* **Remembered** (`charging-mode.json`, state store, from the first choice on): the user's choice
  (`chosen`), the mode the service read last (`seen`) and the boot it read it in (`boot`, from
  `Sysfs::boot_id`; `null` when unknown), and the last restore with its boot:
  `{"version":1,"chosen":"conservation","seen":"conservation","boot":"<32 hex>"|null,
  "restore":null|{"boot":"<32 hex>","found":"rapid","chosen":"conservation","restored":true,
  "at_unix_s":…}}`. Missing, corrupt, of another version or with a mode this version does not know =
  never chosen. A successful `SetBatteryMode` stores its mode as `chosen` and `seen`, in this boot.
* **Looks**: after every read of the state (`Charging::on_refresh`, with the mode of that read; never
  a read of its own), and `Charging::before_off` when the service stops (`Ctx::stop`, SIGTERM, also at
  shutdown) and before every sleep (`Ctx::before_sleep`, logind's `PrepareForSleep(true)`, also before
  a hibernation): one read of `charge_types` while a choice is stored, never a write. For that read
  the service holds logind's delay lock for sleep (`Inhibit("sleep", "Legion Control", …, "delay")`)
  while `Capabilities.battery_mode_restore` and a choice is stored: taken at start, when the first
  choice is stored and after every resume, released right after the read (logind waits for it at
  most `InhibitDelayMaxSec=`, 5 s by default). Without logind, or when the lock cannot be taken, the
  read before a sleep is done if there is time.
* **Decision** (`decide`), when the mode read differs from `seen`:

  | When | Boots | Then |
  |---|---|---|
  | a later look of this run | any | the new mode becomes `chosen` (changed while the system ran) |
  | the first look of this run | the same boot as `boot` | becomes `chosen` (a restart within the boot) |
  | the first look | another boot | write `chosen` back, unless the mode read is `chosen` already or `chosen` is no longer in `battery_modes` (then only remembered), or it is Conservation while UPower's `/var/lib/upower/charging-threshold-status` reads exactly `1` (then it becomes `chosen`, below) |
  | the first look | unknown now or then | becomes `chosen` (it may have been somebody's) |

  The same mode as `seen` writes nothing (another boot only updates `boot`). Nothing at all without
  a stored choice, or with a mode that is unknown or cannot be read; the first look of a run is the
  first one whatever it found.
* **GNOME's "Preserve battery health"** (`Sysfs::upower_charge_limit_on`, `paths::UPOWER_CHARGE_LIMIT`,
  read at the first look of a run): UPower 1.91 and newer, on a battery whose only limit is
  `charge_types`, writes `Long_Life` at each of its starts while its file reads exactly `1`
  (`up_device_battery_recover_battery_charging_threshold`, on the battery's first appearance, during
  its coldplug and so before it takes its bus name). That is a change in this boot: Conservation found
  then is taken as `chosen` and logged, never set back nor reported. Another mode found with the file
  at `1` was not UPower's doing (its write failed, an older UPower, a file left over) and is set back as
  usual. The file is root's, mode 0640: the service reads it, the app cannot.
* **The write**: `setter::execute(Request::BatteryMode(chosen))`, the path of `SetBatteryMode` (caps,
  skip-if-equal, read-back); no polkit. Logged either way, `restore` stored with `restored`, and the
  state read again. A failure is not tried again: `seen` becomes what the battery reads, so the next
  look and the next boot find nothing new. A later `SetBatteryMode` or another change taken as the
  choice drops a failed `restore`.
* **Reported**: `State.battery_mode_restore` = the stored `restore` while its boot is this one.
  `Capabilities.battery_mode_restore` = `battery_modes` not empty and the boot known.
* **At boot**: while the file exists, `legion-control-power-modes.service` starts the service (4.4),
  after `upower.service` (whose start ends after its write above), so the first look comes before a
  session can change the mode, and the look at the stop ends every boot. Without it (not installed),
  the first start through D-Bus in a boot decides.
* **Rules for a client**: tell a report once per `at_unix_s` (keep what was told), and say that the
  choice is kept only with `Capabilities.battery_mode_restore`.

## 5. UI (`legion-control`)

* `Command` (all `Copy`): `SetPanelOverdrive(bool)`, `SetFanFullSpeed(bool)`,
  `SetFanCurve(FanCurve)`, `SetCustomLimit(CustomLimit, u32)`, `SetGpuMode(GpuMode)`,
  `SetGpuOverclock(GpuOverclock)`, `SetPowerSourceModes(PowerSourceModes)` (dropped in
  `Controller::send` without the capability); `SetThermalMode(Custom)` is allowed when offered. Send with
  `ctrl.send(cmd)`; failures become toasts automatically.
* `UiModel` accessors (pending-aware): `panel_overdrive()`, `fan_full_speed()`, `fan_curve()`,
  `custom_limit(l)`, `custom_limit_range(l)`, `gpu_mode_selected()`, `gpu_mode_pending()`,
  `gpu_overclock()`, `custom_preparing()`, `power_source_modes()`, `custom_limit_default(l)` (the
  firmware's own default, 4.1.1), `custom_adapter_ok()` (Custom may be entered as far as the charger
  goes: `ac_full_power` where the service reports it, else, with `mainline_custom`, the daemon's
  `ac_online`; the Performance page, the Dashboard and the tray all ask it). Raw values in
  `m.settings`: `effective_thermal_mode`, `custom_active`, `ac_full_power`, `ac_online` (the laptop's
  own adapter input; `m.power.ac_online` is any charger), `thermal_warning`, `gpu_mode_active`, `gpu_mode_pending`,
  `gpu_mode_unconfirmed`, `gpu_auto` (read it through `graphics::auto_now`), `gpu_overclock_applied`,
  `display_overdrive` (= panel overdrive). Ranges: `m.caps`
  (`custom_limits`, `fan_curve`, `gpu_modes`, `gpu_overclock`); fall back to the static profile
  only when the daemon does not run. The daemon's capabilities decide what is offered.
  No "Experimental" labels: the page offers only what the support list allows
  (`legion_control_core::support`).
* `--demo`: every capability is offered (all four GPU modes), Performance on the full-power adapter,
  Hybrid, overdrive on, full speed off, curve = minimum levels, limits = profile defaults, OC "Only in games"
  and on (+100/+200) for the game that runs; `demo::apply` handles every command above (Hybrid ↔ Hybrid-Auto at once, every other GPU
  mode change becomes pending, the running mode cancels).
  "Restart now" plays the restart: the pending mode runs. `LEGION_CONTROL_DEMO_GPU=<running>[:<next>]`
  (`hybrid`, `auto`, `igpu-only`, `dgpu`) starts in any pair (`:unconfirmed`, `:not-applied`,
  `:old-service` or `:no-module` at the end: a failed change, iGPU only left out of this start, the
  service before Hybrid-Auto, or no kernel module). `auto:<state>`, with the wire name of a `GpuAutoState` or `GpuAutoReason` or with
  `not-running`, shows Hybrid-Auto in that state (on battery unless `plugged-in`).
  `LEGION_CONTROL_DEMO_DIALOG=<target>` draws the dialog for it.
* Window: there is no title bar. Only the pinned strip (wide), the narrow top bar and the sidebar's
  brand header are `GtkWindowHandle`s. Never wrap a page in one: a drag on its widgets moves the window.
* There is no Overclock page: it is a card of Game tools (6). `--page overclock` and `--screenshot
  overclock` (`pages::Place`) open Game tools scrolled to it.
* Pages `macros` and `game-tools` route to `pages::macros::build` / `pages::game_tools::build`.
  User-session engines: `crate::macros::{start, shortcut_caption}` and
  `crate::games::{start, shortcut_caption}`, started from `main.rs` for live runs only, captions
  used by the Dashboard shortcuts.
* GPU mode dialog (every change that needs a restart, so all but Hybrid ↔ Hybrid-Auto, which is sent
  right away): states that a reboot is needed and the way back: for the MUX, BIOS setup (F2 at boot) → GPU working mode → Hybrid if the screen
  stays black; for iGPU only, one start in Hybrid from the boot menu
  (`systemd.mask=legion-control-gpu-boot.service`). "Restart now" may call logind `Reboot(true)`
  from the app (user's own polkit); the daemon never reboots; "Later" leaves the change pending
  (the banner). Any offered mode can be picked whatever runs or is pending: another mode opens the
  dialog (its text follows the pair), the running one takes the pending change back without it. The
  iGPU-only card shows the service's per-value reason ("Not applied at this start-up: …"), as a lock
  when it is not offered, as a note when it is. While
  `gpu_mode_unconfirmed` the banner says so ("GPU mode not confirmed", "Keep <running mode>"), every
  card can be picked, also the selected one, and the dialog asks the service again before a
  restart.
* Hybrid-Auto. Version skew: the card is hidden and `SetGpuMode(Auto)` dropped in `Controller::send`
  unless the service has `gpu_auto_lock` and offers `auto` (`UiModel::gpu_auto_offered`); while the
  service does not run, the card shows read-only like the others. `graphics::auto_now` turns the
  mode and `gpu_auto` into one `AutoLine`, which the Graphics page (status line under the cards), the
  Dashboard row, the tray menu and the notifications share:
  * `plugged-in`, `waiting`, `settling`, `asleep`; `in-use` as programs, external screen, power saving
    off or unknown; `failed` with its reason; `auto` without a report = the lock service does not
    run ("Try again" sends `auto` again, which starts it). The last two say "Running as plain Hybrid".
  * The programs are the `holders` without `desktop` and without the app itself, grouped by app name
    (looked up from the PID on a worker thread, else the kernel name). While locked they replace the
    app's own `/proc` scan in "Apps using the dedicated GPU". The app never closes one.
  * Notifications (`tray::gpu_auto`, ID `gpu-auto`, only while the app runs): the programs that keep
    the GPU awake, and a lock that does not work (`failed`, or no report for 15 s on battery). Each at
    most once until the cable is back, withdrawn when it no longer holds.
* Charging mode after a start (4.5): a notification (`tray::charging`, ID `charging-mode`, not
  withdrawn) when `battery_mode_restore` has an `at_unix_s` that was not told yet: "Charging mode set
  back to <chosen>" / "It had been changed to <found> while the laptop was off.", or "Couldn’t set the
  charging mode back to <chosen>" / "… Choose a mode on the Battery & power page." What was told is
  `charging_restore_told` in `settings.json`, so a restart of the app in the same boot tells nothing.
  Not bound to "Notify when the thermal mode changes" (another subject; at most once per boot). The
  Battery page's charging modes have a caption saying so, with `Capabilities.battery_mode_restore`.
* Custom through `lenovo-wmi-other` (4.1.1, `caps.mainline_custom`): the Custom panel shows the
  limits the service offers, with the firmware's default where there is no profile; the first-entry
  note of the lock banner is hidden (no slots to set up) and the footer says that the defaults are
  the firmware's own. The adapter's tooltip says that the app switches to Balanced on battery. When
  the watchdog left Custom (`action` `left-custom`), the banner at the top says so ("Custom mode left
  for Balanced · CPU at …", or that the CPU temperature can't be read) with a text for each, Custom's
  card gives that as its reason until it releases, and full speed is not shown as held. The System
  page's Compatibility row says "CPU power limits · only on the full-power adapter".
* Thermal mode per power source (4.4): the row on Performance (`view::power_modes`). Texts: off, on,
  waiting (power source unknown), Custom's fallback to Performance, an older service, no thermal modes.
  While it is on, another mode in a list waits for the next change (the list's tooltip says so).
* Sync with the system power profile: a fact, not a switch. In sync = a service owns
  `org.freedesktop.UPower.PowerProfiles` (or `net.hadess.PowerProfiles`) and one of its `Profiles` has
  `PlatformDriver` (older versions: `Driver`) `platform_profile`. The app never starts it. Only Quiet,
  Balanced and Performance are named: Custom has no GNOME counterpart.
* `LEGION_CONTROL_DEMO_CHARGER=<state>[:<state>…]` shows both, and 5.1, in every state (`--help`).
* Fan speeds of the firmware (`data::firmware_fans`, 2.1). Where the machine type's entry has
  `fan_speeds` (`Support::firmware_fans()`, decided once when the metrics thread starts;
  `UiModel::firmware_fans_offered()` for the pages), the Dashboard's Fans tile and panel and the first
  two fan cards of the Performance page show the fans of `lenovo_wmi_other` instead of our module's:
  the first two by the kernel's number, as "Fan 1 · RPM" / "Fan 2 · RPM" on the tile and "Fan 1" /
  "Fan 2" on the cards and in the panel, since the kernel does not say which fan cools what.
  * Reads: the metrics thread reads `fanN_input` and `fanN_max` (never `fanN_target`, `fanN_div` or
    `fanN_min`) only while the Dashboard or the Performance page can be seen (`FanViews`, set through
    `Controller::show_fans` from `pages::on_screen`; the Dashboard's `show_details` sets it too). The
    first reading comes with the next sample. Every file of the chip goes through one cache for the
    whole app (`Throttle`, `read_shared`: each file at most once per 5 s, a failure too), which the
    System page's sensors share. Out of sight `Sample.firmware_fans` is `None` and the lines start
    again; without the chip it is empty.
  * Shown: the speed (tile, card) and, in the panel, the speed with its share of `fanN_max` as a bar,
    with the line "Updates every 5 seconds" (also the tile's and the cards' tooltip). The sparkline
    goes from 0 to the higher `fanN_max`, or the peak if that is higher; without one as for our
    module's fans. A failed reading is "—" on the tile and "can't be read" on the card and in the
    panel; without the chip, "no kernel interface on this laptop" with a tooltip that names the
    driver. The second column and card show only with a second fan.
  * Not shown: a top speed of both, what controls the fans and the EC temperatures (our module's).
    The tray keeps our module's fans ("Fans —" on such a model), and so do the fan curve and full
    speed. On every other machine type, the 82RG included, each view takes its old path unchanged.

### 5.1 Adaptive refresh rate (`crate::refresh`, `data::desktop`)

The built-in panel at its highest rate when plugged in and at the lowest one from 59 Hz up on battery.
Off by default, in the user's session, without legion-controld or a password.

* **Service**: `legion-control --refresh-rate-service`, no window, run by the systemd user unit
  `legion-control-refresh-rate.service` (installed under `/usr/lib/systemd/user`, part of
  graphical-session.target). Enabled = on: the switch enables and starts it through the user's systemd
  (D-Bus), waits for its status, and takes it back if none comes; off disables and stops it.
* **When**: the rule of 4.4 (`core::follow`, `Sysfs::power_source`, kernel events): once per change of
  power source that lasts 3 s. A new session starts at Mutter's saved rate, so login counts as a
  change, and so does switching on. A rate picked in between (GNOME Settings) stays until the next one.
* **Saved layout**: Mutter forgets the session's rate and goes back to its saved layout when the lid
  moves, a screen comes or goes, or the session returns to the front (another user, a text console). So
  the first `MonitorsChanged` within 5 s after a change of the lid, a kernel `drm` event, a suspend or
  resume, or a change of the seat's active session is Mutter's answer, and so is a mode that changed
  together with the set of connected monitors or while the panel was out of reach: the rate is set
  again, unless one had been picked by hand before. Every other `MonitorsChanged` but that of its own
  change is somebody's. A pick within those 5 s that is the first change is taken for Mutter's.
* **New display settings** are left alone for 25 s after the last change that was somebody's, because
  `ApplyMonitorsConfig` would end the 20 s after which GNOME takes unconfirmed settings back. What is
  due waits (`just-changed`) and is then done on a fresh `GetCurrentState`. If GNOME takes them back,
  that is a change too, and the wait starts over. A rate picked when the power source had changed
  already, but was still being waited out, stays until the next change.
* **What**: `org.gnome.Mutter.DisplayConfig`. `GetCurrentState` right before every
  `ApplyMonitorsConfig`; on AccessDenied (old serial number) both once more, then no other try before
  the next change. Method 1, "temporary". The new mode has the panel's resolution and its variable
  refresh rate on or off as it is; position, scale, transform, primary, layout mode, leased monitors
  and every other monitor go back as reported, and so does every monitor property that is not mere
  information (`color-mode`, `rgb-range`, `is-underscanning` as `underscanning`, later ones).
* **Checked in the sources of Mutter 50.1** (`src/backends/meta-monitor-manager.c`): only method 2 calls
  `request_persistent_confirmation`, which emits `confirm-display-change` (the dialog), and only
  `meta_monitor_manager_confirm_configuration` after it saves the layout. Method 1 ends with
  `meta_monitor_config_manager_set_current`, in memory.
  Method 1 also clears `persistent_timeout_id`: GNOME's own "Keep changes?" dialog would stay open, but
  neither its buttons nor its countdown (`DEFAULT_DISPLAY_CONFIGURATION_TIMEOUT`, 20 s) would do
  anything, so a mode the screen cannot show would stay and a good one would not be saved. Hence the
  25 s above. Ubuntu's patches to Mutter were not checked.
* **Saved layout** (`refresh::saved`): Mutter starts every session from `~/.config/monitors.xml`
  (`$XDG_CONFIG_HOME`), the login screen without it at the panel's preferred mode. A file saved at 60 Hz
  made every login on the charger blank the screen twice (greeter 165 Hz, session 60, service 165). So once
  per session, when the panel runs at its rate for the charger (set by the service, or found so at its
  first act or, after a restart within the session, at its first look), the panel's `<mode>` in the
  `<configuration>` whose monitors (connector, vendor, product, serial; enabled and `<disabled>`) are those
  connected now, and whose `<layoutmode>` is the current one if it says, gets that rate: the text of
  `<rate>` (as in the mode's ID, `%.3f`) and nothing else. `<ratemode>` stays as saved (the service keeps
  the setting the panel runs with, so a login starts with the saved one either way, and one that was not
  kept must not become saved): the rate must be one of the panel's modes, by its exact ID, at the
  resolution and with the variable refresh rate setting saved there. The file must be version 2, the
  user's own plain file, writable by them (a read-only one was made so on purpose; GLib, which Mutter saves
  through, leaves it so too), understood throughout, with exactly one such configuration, the panel
  enabled there and not mirrored. Else nothing is written and the log says why. No write when nothing
  changes (within 0.001 Hz is the same rate to Mutter); a change is a new file in the same folder
  (`.monitors.xml.legion-control`, one name, so that what a stopped service left is cleared by the next
  write) with the old one's permissions, renamed over it unless the old one changed meanwhile. Never on
  battery, never for another configuration or monitor, never scale, position or the `<disabled>` list. Mutter does not watch the file: it counts from the next login.
  When somebody keeps new display settings, Mutter writes the file from what it read at the start; the
  next session puts the rate right again. Turning the feature off leaves the file as it is.
* **Left alone**: waiting, and done as soon as it is over: the power source is unknown, nobody offers
  the interface, the panel is off, blanked or behind a closed lid, or mirrored, or the display settings
  were just changed. Not before the next change: one rate at this resolution, no built-in panel,
  display settings locked by policy, a layout with something that cannot be sent back, Mutter refused.
* **Status and memory**: `$XDG_RUNTIME_DIR/legion-control-refresh-rate/status.json`
  `{"version":1,"reason":null|"power-unknown"|"no-desktop"|"not-allowed"|"no-panel"|"panel-off"|
  "mirrored"|"just-changed"|"one-rate"|"layout"|"refused","acted_on":null|"plugged-in"|"battery",
  "mode":null|"<mode ID>","picked":bool,"saved_layout":bool}` (`saved_layout`: the saved layout was seen
  to in this session; missing = false). Kept over a restart of the service, removed with the session.
* **App**: one worker thread asks the desktop when a page that shows it opens and reads the status every
  2 s. `AdaptiveRefresh::view` makes the row of Graphics and the Dashboard; a switch that is on can
  always be turned off.

## 6. User-session engines (macros, game tools)

Macros: slots 1..10 = KP0..KP9 (`KEY_KP0`=82, `KP1`=79, `KP2`=80, `KP3`=81,
`KP4`=75, `KP5`=76, `KP6`=77, `KP7`=71, `KP8`=72, `KP9`=73), only with NumLock on. A recording holds
up to 20 actions `{key, down, delay_ms}`, without auto-repeat, first delay 0, and stops after a
timeout. Playback starts on key-down of a slot (the trigger is swallowed), with the recorded delay
per step or a fixed 50 ms, loop 1..10, one macro at a time; injected events never re-trigger. Only
the keyboards that emit `KEY_KP*` are grabbed (EVIOCGRAB); everything else is forwarded through a
uinput device, and the grab is released on any error or exit (the keyboard is never left dead). `/dev/uinput`
access: `data/70-legion-control.rules` (uaccess; installed only by `scripts/install.sh --macros`,
removed by `--no-macros`, ARCHITECTURE.md rule 14). Reading
`/dev/input/event*` needs the same; the same rule file grants it (uaccess, keyboards only). Macros
are stored under `$XDG_CONFIG_HOME/legion-control/`. Modes on / off / only while gaming.
Game tools: detection from Feral GameMode (D-Bus, session bus) or a process list; actions on game
start (close the apps the user picked, switch thermal mode through `ctrl.send`), undone on exit. The
thermal mode is not undone once it was another one during the game, nor when the power source is not
the one of the start and 4.4 is on: then the mode of now is the service's. A switch of "When a game
starts" (Performance, Super key, Do Not Disturb) that is changed while a game runs is carried out or
undone at once. Macros have no switch there: the row shows their mode and leads to the Macros page.
Quitting the app (Ctrl+Q, the tray's and the dock's Quit) in a game is the end of that game for all of
this, the overclock included: the window hides and the app ends when the service has answered, after 5 s
at most. Started again before that, it stays and does it all again. An app that ends in another way (a
crash, a kill, a logout) undoes nothing; only the overclock is made up for later.

GPU overclock (`games::overclock`): one choice out of two settings, the service's `enabled` (4.2) and
`actions.overclock` in `games.json`.

| Choice | `enabled` | `actions.overclock` | Who does it |
|---|---|---|---|
| Off | false | false | – |
| Only in games | true while a game runs | true | the app, so it has to run |
| Always | true | false (cleared when chosen) | the service, once something has started it |

* How the two settings read as a choice: `enabled` true is Always, whatever the action says; else the
  action on is Only in games.
* A pick holds at once, also during a game, and decides what the end of that game does: after Always
  nothing, after Only in games `enabled` goes off.
* `overclock_held` in `games.json`: `enabled` is on because of a game. It is set with the request that
  turns it on and cleared when the service reports it off without a game. So a game that ends while the
  app is closed or the service is away is made up for when they are back, and is never taken for
  Always. The app asks once per game, and once per connection to turn it off; somebody else's change
  during a game is left alone. A game that comes before the last one's switch-off is confirmed is asked
  for too, after it.
* Only `enabled` is changed, never the offsets. They are set in steps of 5 MHz (core) and 10 MHz
  (memory); another stored value is shown as it is until it is moved.
* `games.json`: `{"version":1,"actions":{"performance","overclock","super_key","dnd"},
  "overclock_held","close_apps":[{"app_id","name","note"}],"manual_games":[…]}`; what is missing is off.
