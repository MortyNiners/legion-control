# Legion Control

An unofficial alternative to the gaming features of Lenovo Vantage, for Lenovo Legion and LOQ laptops on
Linux: thermal modes, battery charging and keyboard settings, and on the tested laptop also fans, power
limits, GPU modes and overclocking. A native GTK 4 / libadwaita app with a small system service.

> **Unofficial project, not affiliated with, endorsed or sponsored by Lenovo.** Lenovo, Legion, LOQ
> and Vantage are trademarks of Lenovo; NVIDIA, GeForce and RTX are trademarks of NVIDIA
> Corporation. They are used here only to say which hardware and software this works with.

> **Beta.** Legion Control is tested on one laptop: Legion 5 Pro 16ARH7H (82RG) with RTX 3070 Ti and
> BIOS JUCN68WW.
> On other Lenovo Legion and LOQ laptops it offers basic functions through the standard Linux drivers:
> Quiet, Balanced and Performance, charging modes, Fn lock, USB charging and keyboard backlight, as far
> as your kernel supports them. These are not tested on your model until somebody reports it.
> Fan control, power limits, GPU modes and overclocking stay off on untested models.

![The Dashboard: temperatures, fans, memory, storage, battery and quick settings](docs/screenshots/dashboard.png)

| | |
|---|---|
| ![Performance & cooling: thermal modes, power limits and the fan curve](docs/screenshots/performance.png) | ![Graphics & display: GPU modes and the apps on the NVIDIA GPU](docs/screenshots/graphics.png) |
| ![Battery & power: charging modes and battery health](docs/screenshots/battery.png) | ![Game tools: detected games, GPU overclock and what happens when a game starts](docs/screenshots/game-tools.png) |
| ![System: the laptop, its firmware and what it supports](docs/screenshots/system.png) | |

The screenshots show the app's sample data (`legion-control --demo`).

## What it does

- **Thermal modes** Quiet, Balanced and Performance, the same as Fn+Q and GNOME's power mode; if you
  like, one mode on the charger and another on battery.
- **Battery charging**: Normal, Conservation (stops below full) and Rapid charge, kept across starts.
- **Keyboard**: Fn lock, keyboard backlight, always-on USB charging.
- **Status**: temperatures, loads, memory, storage and battery health on one page; a click on a tile
  shows more.
- **Games**: macros on the numpad, and what happens when a game starts (Performance, Do Not Disturb,
  apps closed; on the tested laptop also the GPU overclock and the Super key blocked), undone when it
  ends.
- **Adaptive refresh rate** on GNOME: the highest rate on the charger, about 60 Hz on battery.
- **On the tested laptop also**: fan speeds and EC temperatures, a Custom mode with your own power
  limits and fan curve, GPU modes (Hybrid, Hybrid-Auto, iGPU only, dGPU only), NVIDIA GPU
  overclocking, display overdrive, fans at full speed, Super-key and touchpad lock.
- A menu in the top bar, notifications when the mode changes, ten languages.

<details>
<summary>Every feature on the tested laptop, and how it works</summary>

| Feature | State |
|---|---|
| Dashboard: CPU, GPU, memory, storage, battery, fans, EC temperatures | ✅ |
| A click on a Dashboard tile shows more: load and clock of each core, both GPUs, memory modules, drives, fan control, battery capacity, the apps using the most CPU and memory | ✅ read without root, and only while it is open. It never wakes the NVIDIA GPU; that GPU's own readings are still to be checked while it works |
| Thermal mode Quiet / Balanced / Performance (Fn+Q aware) | ✅ via `platform_profile` |
| Battery charging Normal / Conservation / Rapid | ✅ via `charge_types` |
| Charging mode kept across starts: if the firmware or BIOS setup changes it while the laptop is off, the mode you chose is set back at the next start, once, with a notification | ✅ done by the service (started at boot once you chose a mode); a change while the system runs, in the app, GNOME or another tool, becomes your choice and is never undone. GNOME's "Preserve battery health" sets Conservation again at every start while it is on, and that wins. The mode is read at shutdown and before the laptop sleeps; after a crash or a power cut a change made since the last read is set back |
| Fn lock, always-on USB charging, keyboard backlight | ✅ via `ideapad-laptop`; whether USB also charges on battery is a firmware setting Linux can't change yet |
| Battery health, cycles, voltage; GPU state and apps on the dGPU; system info, fwupd devices, sensor export | ✅ read-only |
| Top-bar (tray) icon with mode menu, notification on mode change, start at login | ✅ |
| Super-key lock, touchpad lock (firmware) | ✅ read + set; unlocked when the service starts; touchpad lock only with another mouse connected |
| Display overdrive, fans at full speed (firmware) | ✅ |
| Custom mode: CPU/GPU power and temperature limits, fan curve (with a temperature watchdog) | ✅ full-power adapter only |
| GPU modes: Hybrid / dGPU only (MUX, after a restart) | ✅ |
| GPU mode: iGPU only (after a restart) | ✅ a start-up helper keeps the NVIDIA driver from loading so the dGPU powers down; nothing persists beyond `/run` |
| GPU mode: Hybrid-Auto (no restart from or to Hybrid) | ✅ plugged in it is Hybrid; on battery no new program can open the NVIDIA GPU, so it sleeps once the programs that already had it open are idle or closed. Those programs, the driver itself and tools like `lspci` can still wake it |
| GPU overclock (NVIDIA, through NVML, within the firmware's ranges) | ✅ off, only in games (the app has to run) or always; full-power adapter only. The video memory clock rises by half of its offset |
| Thermal mode that follows the charger: one mode plugged in, another on battery (off by default) | ✅ done by the service, also with the app closed |
| Adaptive refresh rate: highest plugged in, about 60 Hz on battery (off by default) | ✅ GNOME only, done by a small user service from login. It also keeps the highest rate in GNOME's saved display layout (`~/.config/monitors.xml`, nothing else in it), so a login on the charger does not blank the screen to switch |
| Thermal mode and GNOME power mode in sync | ✅ by power-profiles-daemon, both ways; the app shows whether it runs |
| Macros on the numpad (uinput), game detection and game-start actions | ✅ also with a real game under Proton; run in the user's session, not in the service. Macros need keyboard access, which you set up yourself ([Macros](#macros-and-keyboard-access)) |

</details>

## Requirements

- **Linux 6.17 or newer** for thermal and charging modes; **6.19 or newer is recommended**
  ([Known problems](#known-problems)). With an older kernel only the keyboard and USB settings work.
- **GTK 4.16, libadwaita 1.6 and systemd 257** or newer.
- On the tested laptop also kernel headers and DKMS for its kernel module (with an enrolled key when
  Secure Boot is on, see [Secure Boot](#secure-boot)). Other models do not use the module.
- Tested on **Ubuntu 26.04**.
  - Ubuntu 24.04 is too old (GTK 4.14, libadwaita 1.5, systemd 255), also with its HWE kernel, which
    changes only the kernel.
  - Debian 13 has the libraries but Linux 6.12, so only the keyboard and USB settings. With the kernel
    from its backports the rest should work too; that is not tested.
  - The driver for thermal modes (`LENOVO_WMI_GAMEZONE`) is part of the kernels of Ubuntu 26.04,
    Fedora, Arch and Debian. Other kernels may lack it.

## Installation

### The package

For Ubuntu 26.04 and Debian 13 on amd64. Legion Control is tested on Ubuntu 26.04; on Debian 13 the
package installs, but nothing was tested there. Download the `.deb` file of the latest release from the
[releases page](https://github.com/MortyNiners/legion-control/releases), then, in the folder you
saved it to:

```sh
sudo apt install ./legion-control_*.deb
```

It installs the app, the system service, its units and, on the tested laptop, the kernel module, which
DKMS builds for every kernel with headers and again for each new kernel. On other models it says
"Kernel module legion_control_wmi: not needed on this model" and builds nothing. A module that cannot
be built or loaded does not stop the installation: it says why, and so does the app (System › Kernel
module). Then start "Legion Control" from the app menu.

The package does not install next to an installation from the source code: remove that one with
`./scripts/uninstall.sh` first.

### Secure Boot

With Secure Boot on, Linux loads the kernel module only once the key it is signed with is enrolled
(MOK, Machine Owner Key). This concerns only the tested laptop, the one that uses the module. DKMS signs
it with Ubuntu's key, `/var/lib/shim-signed/mok/MOK.der`:

- If there is no key yet, the installation makes one and asks you to choose a password (8 to 16
  characters). At the next start a blue screen, MOK management, appears before Ubuntu: choose
  "Enroll MOK", "Continue", "Yes", type that password, then "Reboot".
- If the key exists but is not enrolled (for example, it was made while Secure Boot was off, or the blue
  MOK screen was skipped), run `sudo update-secureboot-policy --enroll-key`, choose a password and
  restart; then the same blue screen.
- On Debian the key is `/var/lib/dkms/mok.pub`: `sudo mokutil --import /var/lib/dkms/mok.pub`, then
  restart.

Until then fan speeds, EC temperatures and the firmware settings are unavailable; the rest of the app
works. The System page says under "Kernel module" what keeps the module away and what to do: the key,
the next start, the kernel headers (`sudo apt install linux-headers-$(uname -r)`), or a build that
failed (with its log, for a bug report).

### From the source code

You need Rust 1.92 or newer (Ubuntu 26.04's `cargo` is new enough) and the development files of GTK
and libadwaita:

```sh
sudo apt install cargo build-essential pkg-config libgtk-4-dev libadwaita-1-dev
# on the tested laptop also the kernel module's tools:
sudo apt install dkms linux-headers-$(uname -r)
```

Then, from the repository's folder, as your normal user:

```sh
./scripts/install.sh            # builds and installs the service and the app (asks for sudo)
./scripts/install.sh --macros   # the same, and sets up keyboard access for macros
```

The app goes to `/usr/local`, the service and its units to `/usr`. On the tested laptop `install.sh`
also builds and loads the kernel module through DKMS; elsewhere it says "Kernel module not needed on
this model". `--no-kernel` skips the module, `--rebuild-kernel` builds it again even when it did not
change. It stops while the package is installed, and while it is removed but not purged (`sudo apt
purge legion-control` first). To try the app without installing it:
`cargo run -p legion-control -- --demo` (sample data, changes nothing).

### Macros and keyboard access

Macros read the keyboards and type through a virtual keyboard (`/dev/uinput`). The udev rule
`data/70-legion-control.rules` gives the logged-in user that access. It also lets every other program
running as that user read what you type, so it is **not installed by default**. The Macros page shows
the command for your installation until the access is there.

- From the package: `sudo legion-control-keyboard-access enable`, then log out and back in.
  `sudo legion-control-keyboard-access disable` removes it, and so does removing the package.
- From the source code: `./scripts/install.sh --macros`, then log out and back in.
  `./scripts/install.sh --no-macros` removes it, and so does `./scripts/uninstall.sh`. Running
  `./scripts/install.sh` without either option keeps the rule where it is installed.
- Removing it has udev look at the keyboards again, so nobody who logs in later gets the access. The
  access already given stays until the next restart, so restart afterwards.

## Uninstall

- The package: `sudo apt remove legion-control` removes the app, the service, the kernel module and
  the keyboard access of macros; `sudo apt purge legion-control` also the service's stored settings.
- From the source code: `./scripts/uninstall.sh` removes the app, the service, the kernel module, the
  keyboard access of macros and the service's stored settings.
- The laptop may keep the last thermal mode, charging mode, Fn lock and GPU mode after the app is
  gone: set them back in the app before you uninstall it. The GPU mode can also be changed in BIOS
  setup (F2 while the laptop starts).

## Supported models

The System page says under "Machine type" which line is yours.

| Your laptop | Thermal modes, charging modes, Fn lock, USB charging, keyboard backlight | Fan speeds and EC temperatures, Super-key and touchpad lock, display overdrive, fans at full speed | GPU modes and overclocking | Custom mode, power limits and fan curve |
|---|---|---|---|---|
| **Verified:** the 82RG with RTX 3070 Ti and BIOS JUCN68WW | yes | yes | yes | yes |
| The same laptop with another BIOS version | yes | yes | yes | no |
| An 82RG with another graphics card | yes | yes | no | no |
| An 82RG whose NVIDIA graphics can't be found right now | yes | yes | only Hybrid | no |
| **Tested by users:** a model that users reported as working (none yet) | yes | no | no | no |
| **Tested by its owner with the standard drivers:** a model whose owner tested functions without the kernel module (none yet) | yes | fan speeds, where its owner tested them | Hybrid, Hybrid-Auto and iGPU only, where its owner tested them; no dGPU only, no overclocking | Custom mode with CPU power limits, where its owner tested it, with its graphics card and BIOS; no GPU limits, no fan curve |
| **Basic functions:** every other Lenovo laptop | yes | no | no | no |

- The first column needs a kernel with the drivers for it (see [Requirements](#requirements)).
- "Tested by users" changes only the words in the app, never what it does. More functions on a model
  need a change of the code and a test on that model. A model tested by its owner with the standard
  drivers shows as "Tested by users" too, with only the functions its owner tested.
- Where the kernel itself reports fan speeds (Linux 7.0 and newer, on models whose firmware describes
  its fans), the System page lists them under Sensors, read at most every 5 seconds. On a model whose
  owner tested them (none yet), the Dashboard and the Performance page show them too, as Fan 1 and
  Fan 2, read only while one of those pages is open.
- Custom mode stays off on the tested laptop, too, while the LenovoLegionLinux kernel module is
  loaded ([Other tools](#other-tools)).
- On a model tested by its owner with the standard drivers (none yet), Custom mode goes through the
  kernel's lenovo-wmi-other driver: only on the charger at the laptop's own power input, and the app
  switches to Balanced on battery or when the CPU stays 5 °C above its temperature limit for 5
  seconds.

### Sending your model's data

System › Compatibility › **Send my model's data…** (also in the notice on the Dashboard of an
untested laptop) shows what Legion Control read about your laptop: the model, BIOS, processor,
graphics, kernel and which interfaces the kernel offers. It reads only what the kernel already shows,
changes nothing and calls no firmware. The report has no serial numbers, network addresses or personal
names; read it before you post it.

Nothing is sent by the app. Copy the report and paste it into the
[model report form](https://github.com/MortyNiners/legion-control/issues/new?template=model-report.yml)
("Open GitHub" in the dialog opens it), with what worked and what did not. The issue is public and
shows your GitHub name. A report does not turn on new functions, and it is no promise that your model
will get them.

## Known problems

- On Linux 6.17 and 6.18, the Performance setting of your desktop, and GameMode, may select Extreme
  on some models. Legion Control itself never selects Extreme. Use Linux 6.19 or newer.
- Bugs go to the [bug report form](https://github.com/MortyNiners/legion-control/issues/new?template=bug-report.yml).

## Languages

Legion Control is in English, Deutsch, Español, Français, Italiano, Polski, Português (Brasil),
Română, Русский and 简体中文. It follows the language of your desktop; Settings › Language chooses
another one for the window, the menu in the top bar and the notifications. Where your desktop's
language has no translation for your region, the app takes the one of another region (Deutsch in
Austria, Português (Brasil) in Portugal), else English; traditional Chinese gets English, not the
simplified one. The app menu of the desktop, the software centre's description and the system's
password dialog are translated too.

Each translation was reviewed once. If a text reads wrong in your language, or yours is missing, see
[po/README.md](po/README.md): each language is one file in `po/`, for Poedit, Gtranslator, Lokalize,
Weblate or a text editor, and Rust is all you need to see your texts in the app.

## Other tools

- [LenovoLegionLinux](https://github.com/johnfanv2/LenovoLegionLinux) is a separate, older project with
  its own kernel module (`legion_laptop`) and support for many more models. Do not use Legion Control
  together with that kernel module: both change the same settings. Legion Control turns Custom mode off
  while it is loaded.

## Safety

- The system service is the only part that changes anything, and only through the kernel's interfaces:
  a fixed list of files of the standard drivers and of its own kernel module. It never talks to the
  embedded controller, ACPI or I/O ports directly. Every value is checked against the range the
  firmware reports, and read back.
- Fan control, power limits, GPU modes and overclocking are offered only on the configuration they were
  tested on. Custom mode works only on the full-power adapter; while your own curve or limits are
  active, a watchdog runs the fans at full speed when the EC reports 95 °C or more for 5 seconds.
- Changing power limits or overclocking can overheat or damage a laptop; you use them at your own
  risk (GPL-3.0-or-later, no warranty). If the screen stays black after a GPU mode change, set GPU
  working mode back to Hybrid in BIOS setup (F2 while the laptop starts).
- The app and the service make no network connection. The model report is only shown, copied or saved;
  "Open GitHub" and "Open on GitHub" open the page in your browser.
- The rules the service follows are in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md); how to report a
  security problem privately is in [SECURITY.md](SECURITY.md).

## Contributing

Build, tests, the fake laptops and the rules for code are in [CONTRIBUTING.md](CONTRIBUTING.md);
translations in [po/README.md](po/README.md); what changed in [CHANGELOG.md](CHANGELOG.md).

## Components

- `kernel/` — `legion_control_wmi`: hwmon sensors (fan RPM, EC temperatures) and firmware settings on
  the fan WMI device of the tested laptop (see [kernel/README.md](kernel/README.md)). GPL-2.0-only.
- `crates/legion-controld` — privileged system service (D-Bus + polkit), the only component that writes.
- `crates/legion-control` — the desktop app.
- `crates/legion-control-core` — shared model and D-Bus contract.
- `crates/legion-control-l10n` — brings the translations up to date with the code and puts them into
  the app.
- `po/` — translations; [how to add your language](po/README.md).
- `data/` — systemd units, D-Bus and polkit files, the desktop entry, AppStream metainfo, icons, the
  udev rule of macros.
- `packaging/deb/` — the Debian package: `build.sh`, its maintainer scripts and the command for the
  keyboard access of macros.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the design and the safety rules.

## Licence

User-space code: [GPL-3.0-or-later](LICENSE). Kernel module: [GPL-2.0-only](kernel/LICENSE).
The app's line icons are [Lucide](https://lucide.dev)'s, some changed, under the ISC licence (parts
from Feather under the MIT licence; [the notice](crates/legion-control/resources/icons/LICENSE.lucide)).
No Lenovo code, text or assets are included; only interoperability facts (GUIDs, method IDs,
argument and result encodings) are used.
