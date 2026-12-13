# legion_control_wmi

Out-of-tree kernel module for Legion Control. It binds the fan WMI interface of
Lenovo Legion laptops (GUID `92549549-4BDE-4F06-AC04-CE8BF898DBAA`, left unbound
by the mainline `lenovo-wmi-*` drivers) and exports:

- fan speeds and EC temperatures as a standard hwmon device (read-only);
- firmware settings the mainline drivers do not cover, as attributes of the WMI
  device itself: keyboard locks, panel overdrive, full fan speed, the custom
  fan curve, the custom-mode CPU/GPU limits and the GPU MUX / iGPU mode.

Unofficial and not affiliated with Lenovo. Written from interoperability facts
only (GUIDs, method IDs, argument and result encodings); no Lenovo code or text
is included.

The thermal mode itself (Quiet / Balanced / Performance / Custom) is **not**
set by this module: it belongs to `platform_profile` of the mainline
`lenovo-wmi-gamezone` driver. This module only reports it and refuses custom
settings unless custom mode is in effect.

## Supported machines

| DMI `sys_vendor` | DMI `product_name` | Model |
|---|---|---|
| `LENOVO` | `82RG` (exact) | Legion 5 Pro 16ARH7H |

udev loads the module on any machine whose firmware exposes the fan GUID
(most Legion models), but on a machine missing from this table the driver does
not bind: no hwmon device or setting appears, no firmware call is made, and the
kernel log gets one line, `machine not in allowlist, not binding`. Nothing
else is needed there: Legion Control uses the standard Linux drivers on such a
model, and it does not use this module's files on a machine type it has not
tested, even when the module is bound.

## Sensors (hwmon)

One hwmon device whose `name` is `legion_control`, under
`/sys/class/hwmon/hwmonN/` (N varies; look it up by name):

```sh
for d in /sys/class/hwmon/hwmon*; do
    [ "$(cat "$d/name")" = legion_control ] && echo "$d"
done
```

| File | Value | Source (fan WMI method, argument) |
|---|---|---|
| `fan1_input` | fan 1 speed, RPM | method 7, fan ID 0 |
| `fan1_label` | `Fan 1` | |
| `fan2_input` | fan 2 speed, RPM | method 7, fan ID 1 |
| `fan2_label` | `Fan 2` | |
| `temp1_input` | EC CPU temperature, m°C | method 8, sensor ID 3 |
| `temp1_label` | `EC CPU` | |
| `temp2_input` | EC GPU temperature, m°C; **read fails with `ENODATA` while the dGPU is powered off** | method 8, sensor ID 4 |
| `temp2_label` | `EC GPU` | |
| `fan_fullspeed` | `1` while the firmware forces maximum fan speed, else `0` | method 1 |
| `update_interval` | `1000` (ms): minimum time between firmware queries per value | |

All files are mode 0444. The firmware already reports fan speed in RPM (in steps
of 100), so no scaling is applied. The EC reports the GPU sensor as 0 while the
discrete GPU is in D3cold; the driver turns that into `ENODATA` (shown as `N/A`
by `sensors`) instead of a 0 °C reading.

Behaviour of reads:

- Each value is cached for at least 1 s. A read within that window returns the
  cached value without calling the firmware; the first read after it expires
  queries the firmware once. Failures are cached the same way. Writing the
  full-speed setting (below) drops the cached `fan_fullspeed`.
- Each value has its own lock, so a cached value is returned without waiting
  for a firmware call on another value.
- Reading `fan_fullspeed` can block for about a second while a thermal-mode
  switch (Fn+Q or `platform_profile`) holds the firmware's EC mutex. The
  firmware handles one fan-interface call at a time, so refreshing another
  value during that window waits for it too.
- A read fails with `EIO` if the firmware call fails, takes longer than 2 s,
  returns no object, or returns something other than a single integer, and
  `temp2_input` fails with `ENODATA` while the EC has no GPU reading.

## Settings (WMI device)

The settings live on the fan WMI device, so their path is fixed:

```
/sys/bus/wmi/devices/92549549-4BDE-4F06-AC04-CE8BF898DBAA/
```

Values are decimal ASCII; reads end with a newline; writes may end with one.
Writable files are root-only (0644 / 0200); Legion Control's daemon is the only
intended writer. A file is absent when its "exists when" condition is false,
which is decided once, when the driver binds.

GZ = GameZone interface (`887B54E3-DDDC-4B2C-8B88-68A26A8835D0`), CPU = CPU
method interface (`14AFD777-106F-4C9B-B334-D388DC7809BE`), GPU = GPU method
interface (`DA7547F1-824D-405F-BE79-D9903E29CED7`), FAN = fan method interface
(the bound device). The numbers are method IDs.

### Status

| File | Mode | Read | Firmware | Exists when |
|---|---|---|---|---|
| `thermal_mode_selected` | 0444 | selected mode: `1` quiet, `2` balanced, `3` performance, `255` custom (also custom requested but not in effect, e.g. on battery) | GZ 45 | GZ present |
| `thermal_mode_effective` | 0444 | mode in effect: `1`..`3` (custom reads `3`, performance on battery `2`) | GZ 55 | GZ present |
| `ac_full_power` | 0444 | `1` on the full-power adapter, `0` on battery or a weaker adapter | GZ 47 | GZ present |
| `gpu_oc_supported` | 0444 | `1` if the firmware declares GPU overclocking support (GZ 4 = 5), else `0` | GZ 4 | GZ present |

Custom mode is **in effect** when `thermal_mode_selected` = 255 **and**
`thermal_mode_effective` = 3. Neither value alone is conclusive.

### Keyboard, panel, fans

| File | Mode | Read | Write | Firmware | Exists when |
|---|---|---|---|---|---|
| `win_key_lock` | 0644 | `1` locked, `0` unlocked | `0`/`1` (any `kstrtobool` spelling), read back | GZ 22 / 23 | GZ present |
| `touchpad_lock` | 0644 | as above | as above | GZ 25 / 26 | GZ present |
| `panel_overdrive` | 0644 | `1` on, `0` off | `0`/`1`, read back. Applies at once; the firmware does not restore it after resume | GZ 51 / 50 | GZ 49 = 1 |
| `fan_fullspeed` | 0644 | `1` while both fans are forced to maximum | `0`/`1`, read back | FAN 2 / 1 | always |
| `fan_curve` | 0644 | the last curve this driver wrote since it bound, `M L1 … L10`; `ENODATA` before the first write or after a failed one (the firmware cannot report its curve) | `M L1 … L10`, see below | GZ 45/55, FAN 2/1, FAN 6 | DMFS read at bind, 8..10 |
| `fan_curve_min` | 0444 | lowest level per point, `m1 … m10`, m_i = min(i, DMFS) | – | fan table block | as `fan_curve` |

`fan_curve` write: exactly 11 numbers separated by spaces or tabs. `M` is the
table mode `1`..`3`; `L1`..`L10` are fan levels (1-based indices into the fan
table's speed list, the same list for both fans), each within
[`m_i`, 10] and non-decreasing. Anything else is `EINVAL`. Only while custom
mode is in effect (else `EBUSY`). The driver then clears full speed and checks
it (`FAN 2(0)`, read back `FAN 1` = 0), and sends `FAN 6` a 64-byte buffer:
byte 0 = `M`, byte 1 = 1, bytes 2..5 = u32 LE 10, bytes 6 + 2i = u16 LE
`L(i+1)`, rest 0. The table cannot be read back.

DMFS is byte 0x3C of the 72-byte fan table data block
(`87FB2A6D-D802-48E7-9208-4576C5F5C8D8`, instance 0), read once when the
driver binds. It is 9 on the 82RG, so `fan_curve_min` reads
`1 2 3 4 5 6 7 8 9 9`.

### Custom-mode limits

| File | Mode | Value | Getter / setter | Exists when |
|---|---|---|---|---|
| `ppt_pl1_spl` | 0644 | CPU long-term power limit, W | CPU 5 / 6 | CPU present |
| `ppt_pl2_sppt` | 0644 | CPU short-term power limit, W | CPU 3 / 4 | CPU present |
| `ppt_pl3_fppt` | 0644 | CPU peak power limit, W | CPU 8 / 9 | CPU present |
| `cpu_temp` | 0644 | CPU temperature limit, °C | CPU 10 / 11 | CPU present |
| `gpu_ctgp` | 0644 | GPU configurable TGP, W **above the base TGP** | GPU 5 / 6 | GPU present |
| `gpu_ppab` | 0644 | GPU dynamic boost, W | GPU 3 / 4 | GPU present |
| `gpu_temp_limit` | 0644 | GPU temperature limit, °C | GPU 8 / 9 | GPU present |
| `<limit>_range` | 0444 | `min max step`, as the getter reports them | getter | as the limit |
| `custom_prepare` | 0200 | write `1`, see below | GZ 47, CPU 5, GPU 8, CPU 17, GPU 5/6, GPU 3/4 | GZ, CPU and GPU present |

Reading a limit returns the getter's current value. Writing one: the value
must lie in the getter's [min, max] with `(value - min) % step == 0`, else
`EINVAL` (never clamped); custom mode must be in effect, else `EBUSY`; then the
setter runs and the getter must report the new value (`EIO` otherwise). On
the 82RG the ranges are 15..90, 30..95, 35..95, 85..100, 0..10 step 5, 0..15
step 5 and 76..87.

The firmware's getters fill an empty (0) slot with a default before reporting
it. For `gpu_ctgp` and `gpu_ppab` this means 0 W reads back as the maximum;
the driver accepts that as the read-back of a 0 and keeps reporting 0 until
another value is written (the GPU driver uses the value the setter wrote).

`custom_prepare`: initialises the firmware slots custom mode reads, without
any SMU effect and without changing the mode. After boot they are 0 on the
82RG, and entering custom mode would hand the SMU a 0 W limit and the GPU a
0 °C target. Sequence: `GZ 47` must be 1 (full-power adapter; else `EAGAIN`);
`CPU 5` (fills long-term power); `GPU 8` (fills the GPU temperature target);
`CPU 17(45)` (cross-load slot; its getter `CPU 16` faults on this firmware, so
the stock 45 W is written blind); `GPU 5` → `GPU 6(cur)` and `GPU 3` →
`GPU 4(cur)`, each read back (the GPU driver reads the bytes only these
setters write). A reported value outside its own range is `EIO`. The daemon
writes it before switching `platform_profile` to custom.

### GPU mode

| File | Mode | Read | Write | Firmware | Exists when |
|---|---|---|---|---|---|
| `gpu_mux` | 0644 | MUX position **of the running boot**: `0` hybrid, `1` dGPU only | `0` → `GZ 65(0)` (if `igpu_mode` exists) then `GZ 42(0)`; `1` → `GZ 42(1)`, `-EBUSY` while an iGPU mode written by this module is iGPU only / Auto. Takes effect at the next boot; no read-back | GZ 41 / 42, 65 | GZ 40 > 0 |
| `igpu_mode` | 0644 | the last value this driver wrote since it bound; `ENODATA` before | `0` hybrid, `1` iGPU only, `2` auto → `GZ 65`. `EBUSY` unless the running boot is hybrid (`GZ 41` = 0). No read-back | GZ 41, 65 | (GZ 63 & 3) = 3 |
| `dgpu_notify` | 0200 | – | `1`/`0`: tell the firmware whether the OS sees the dGPU | GZ 66 | as `igpu_mode` |

The MUX change needs a reboot, which this module never triggers. If the
screen stays black after switching, the recovery path is the firmware setup:
F2 at boot → GPU working mode → Hybrid.

The iGPU mode is **experimental**: the firmware ejects or re-attaches the dGPU
only once it is powered off (runtime D3cold), so the effect can come later,
and its getter (`GZ 64`) is never called (it returns holding the EC mutex).
The module never removes a PCI device.

`igpu_mode` and `dgpu_notify` are **not used by the daemon**: an eject while
the NVIDIA driver and its clients hold the GPU is not safe, so the app's
"iGPU only" keeps the NVIDIA driver from loading at start-up instead
(`legion-control-gpu-boot.service`, docs/DESIGN.md 4.2) and never calls
GZ 65/66 through them. The attributes stay in the module; `gpu_mux` writes
`GZ 65(0)` before `GZ 42(0)`, which is harmless, and the daemon reads
`igpu_mode` once at start to reset (through `gpu_mux` `0`) an iGPU mode left
set in the same boot.

### Errors

| errno | Meaning |
|---|---|
| `EINVAL` | Bad format, or a value out of range / off-step (also a wrong number of curve points, a decreasing curve, a level under its minimum). Nothing was sent to the firmware. |
| `EBUSY` | Wrong mode: a limit or curve write outside custom mode, or `igpu_mode` while the running boot is dGPU-only. Nothing was written. |
| `EAGAIN` | `custom_prepare` while not on the full-power adapter. Nothing was written. |
| `EIO` | Firmware failure: the call failed, took longer than 2 s, returned an unexpected object, type or size, a reported range was unusable, or a read-back did not show the written value within 5 reads 100 ms apart. A write may have been partly applied. |
| `ENODATA` | Nothing to report: `fan_curve` / `igpu_mode` before this driver wrote one, `temp2_input` while the dGPU is off. |
| `ENOMEM` | Allocation failure in the WMI core. |

## Firmware calls

The complete list. All on instance 0; GameZone, CPU and GPU calls by GUID
(`wmi_evaluate_method`, u32 little-endian argument, getters always get 0),
fan calls through the bound device.

| Interface | Getters | Setters |
|---|---|---|
| GameZone | 4, 23, 26, 40, 41, 45, 47, 49, 50, 55, 63 | 22, 25, 42, 51, 65, 66 |
| CPU | 3, 5, 8, 10 | 4, 6, 9, 11, 17 |
| GPU | 3, 5, 8 | 4, 6, 9 |
| Fan | 1, 7 (fan ID 0/1), 8 (sensor ID 3/4) | 2 (u32 0/1), 6 (64-byte table) |
| Fan table data block | instance 0, once at bind | – |

**Never called:** CPU 1, 2, 14, 16 (16 faults in the AML on the 82RG after a
partial write; 1 returns holding the EC mutex); GameZone 44 (thermal mode:
`platform_profile` does that), 54, 57, 64 (returns holding the EC mutex), 68;
other-method 7 and 9; fan 3, 4, 5, 9, and fan 7 / 8 with other IDs; no SMI
port, raw EC, I/O port, CMOS or ACPI method access.

## Build

Needs the headers for the target kernel (`linux-headers-$(uname -r)` on Ubuntu)
and `make`/`gcc`.

```sh
make                 # build legion_control_wmi.ko for the running kernel
make KVER=<release>  # build against /lib/modules/<release>/build
make W=1             # extra warnings (the module builds W=1 clean)
make clean
```

The Makefile picks the compiler binary named in the kernel's `.config`
(`x86_64-linux-gnu-gcc` on Ubuntu) unless `CC` or `LLVM` is given, so kbuild
does not warn about a compiler mismatch. A `pahole version differs` notice only
means `pahole` (package `dwarves`) is not installed; BTF for the module is then
skipped, which does not affect the module. kbuild rejects a source path that
contains a space: build from a copy elsewhere if needed.

## Tests

`tests/run.sh` compiles the module source against fake kernel APIs and a
simulated 82RG firmware (ASan + UBSan) and checks bind-time visibility, the
exact firmware call order of every write, all error paths and that no
forbidden call is made. `tests/mutate.py` breaks each
safety check in turn and expects the test to catch it.

## Trying it without installing

Loading needs root. With Secure Boot enabled, the module must first be signed
with a key enrolled in MOK, for example the DKMS key on Ubuntu:

```sh
sudo kmodsign sha512 /var/lib/shim-signed/mok/MOK.priv \
    /var/lib/shim-signed/mok/MOK.der legion_control_wmi.ko
sudo insmod legion_control_wmi.ko
d=$(dirname "$(grep -lx legion_control /sys/class/hwmon/hwmon*/name)")
grep . "$d"/{fan,temp}[12]_{input,label} "$d"/fan_fullspeed
w=/sys/bus/wmi/devices/92549549-4BDE-4F06-AC04-CE8BF898DBAA
grep . "$w"/thermal_mode_* "$w"/ac_full_power "$w"/*_range "$w"/fan_curve_min
sudo rmmod legion_control_wmi
```

Reading a limit or its range runs the firmware getter, which fills an empty
slot with its default (no SMU call). The `grep` above writes nothing else.

`insmod` does not resolve dependencies; the `wmi` module is already loaded on
any machine with WMI devices.

## Install with DKMS

DKMS rebuilds the module for every new kernel (`AUTOINSTALL=yes`) and, on
Ubuntu, signs it with its MOK key (`/var/lib/shim-signed/mok/`). That key must
be enrolled once (`sudo update-secureboot-policy --enroll-key`, then confirm in
MokManager on the next boot) unless it already is.

`scripts/install.sh` and the Debian package (`packaging/deb`, which installs
this source as `/usr/src/legion-control-wmi-<version>`) do the steps below
themselves, on the machine types of the allowlist only.

```sh
sudo install -D -m 0644 -t /usr/src/legion-control-wmi-0.1.0 \
    legion_control_wmi.c Makefile dkms.conf
sudo dkms install legion-control-wmi/0.1.0
```

After installation the module loads automatically at boot: its WMI modalias
matches the fan GUID, and the DMI check keeps it from binding on other models.
Load it right away with `sudo modprobe legion_control_wmi`, then restart the
service if it runs (`sudo systemctl restart legion-controld`): it finds the
module's files only when it starts.

Remove:

```sh
sudo modprobe -r legion_control_wmi
sudo dkms remove legion-control-wmi/0.1.0 --all
sudo rm -r /usr/src/legion-control-wmi-0.1.0
```

`PACKAGE_VERSION` in `dkms.conf` must match the directory name under `/usr/src`.

## Module parameters

| Parameter | Default | Meaning |
|---|---|---|
| `force` | `0` | For developers who are adding a model with its ACPI tables in hand ([Adding a model](#adding-a-model)), never for users: it binds on a machine missing from the DMI allowlist and enables every setting above on firmware nobody checked. Setting it taints the kernel (`TAINT_USER`). Legion Control itself does not use the module on such a machine. |

## Safety

The firmware handlers validate nothing: the CPU and GPU setters pass any value
straight to the SMU or the GPU driver, in any mode; `FAN 6` sends its EC
command even for an invalid mode; a bad fan curve can overheat the machine.
The module is the check.

- **Constant call tables, checked at compile time.** Every call is an entry of
  `lcw_queries` (fan getters), `lcw_fw_calls` (GameZone / CPU / GPU) or one of
  the two `lcw_fan_set()` calls. Their constructor macros accept only the IDs
  listed above (getters and setters separately), so a forbidden ID does not
  compile. Getters always get a zero argument.
- **No pass-through.** User input is parsed into numbers, checked, and only
  then put into a fixed-size argument: ranges come from the firmware's own
  getters (custom limits), from the fan table (curve minimums) or from the
  protocol (modes, 0/1 switches). Out of range is refused, never clamped.
- **Read-back.** Every setter that has a getter is read back (5 reads, 100 ms
  apart); a mismatch is `EIO`. Writes without a getter: `FAN 6` (the curve is
  remembered instead), `CPU 17`, `GZ 42` (applies at next boot), `GZ 65`
  (its getter is forbidden), `GZ 66`.
- **Slow means failed.** A firmware handler that waits out the EC mutex (up to
  ~41 s) skips its work, and a getter then reports an implicit 0. Any call
  that takes over 2 s is `EIO`, never a value.
- **Custom only.** Limits and the curve are written only while custom mode is
  in effect, so the next stock mode switch is the firmware's own revert path.
  Leaving custom (`platform_profile` balanced) restores the stock tables.
  The daemon re-applies its values after mode events, AC changes and resume,
  and runs the temperature watchdog while custom values are active (the
  curve's units are not confirmed).
- **One lock.** A module mutex serialises every GameZone / CPU / GPU call,
  each set with its read-back, the fan setters and the fan table block read
  (whose AML fills a shared buffer).
- **DMI allowlist.** Other Legion models expose the same GUIDs, but their AML
  has not been checked. The driver checks the allowlist before its first
  firmware call and stays unbound otherwise. `force=1` skips the check; it is
  only for a developer who checked the machine's AML (see below), and Legion
  Control does not use the module's files on a machine type it has not tested
  (`crates/legion-control-core/src/support.rs`, which a test keeps equal to
  this allowlist).
- **Cached sensors.** At most one firmware call per sensor value per second,
  so polling clients cannot keep the EC busy.

### Adding a model

1. Dump and decompile the machine's ACPI tables and find the handlers of the
   fan (`WMB2` on the 82RG), GameZone (`WMAA`), CPU (`WMB3`) and GPU (`WMB4`)
   method GUIDs, and of the fan table data block (`WQA3`).
2. Confirm, for every call in [Firmware calls](#firmware-calls): the same
   meaning, arguments and result type; the getter buffer layouts (16 / 20 /
   5 bytes as above); the fan table block size and the DMFS offset; that no
   listed ID returns holding the EC mutex; that `CPU 17` only stores its slot
   outside cross-load; that the custom-mode reads behave as above
   (`GZ 45` = 255 and `GZ 55` = 3 only in custom on AC).
3. Add a `DMI_MATCH(DMI_SYS_VENDOR, "LENOVO")` +
   `DMI_EXACT_MATCH(DMI_PRODUCT_NAME, "<machine type>")` entry to
   `lcw_allowlist`.

A function that needs no kernel code, such as the fan speeds of the mainline
driver `lenovo-wmi-other`, iGPU only and Hybrid-Auto (without the MUX, so
without dGPU only), or Custom mode with the CPU limits of `lenovo-wmi-other`,
goes into `support::MAINLINE_TESTED` instead
([docs/DESIGN.md](../docs/DESIGN.md) 2.1).

## License

GPL-2.0-only (`SPDX-License-Identifier` in each file). The user-space parts of
Legion Control are GPL-3.0-or-later.
