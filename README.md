# Legion Control

An unofficial alternative to the gaming features of Lenovo Vantage, for Lenovo Legion and LOQ laptops on
Linux. A native GTK 4 / libadwaita app with a small system service.

> **Unofficial project, not affiliated with, endorsed or sponsored by Lenovo.** Lenovo, Legion, LOQ
> and Vantage are trademarks of Lenovo; NVIDIA, GeForce and RTX are trademarks of NVIDIA
> Corporation. They are used here only to say which hardware and software this works with.

> **Beta.** Fully tested on the Legion 5 Pro 16ARH7H (82RG) with RTX 3070 Ti and BIOS JUCN68WW. Other
> Legion and LOQ laptops get the basic functions of the standard Linux drivers.

![Legion Control: Dashboard, Performance & cooling, Graphics & display, Battery & power, Game tools and System](docs/screenshots/tour.gif)

| | |
|---|---|
| ![Performance & cooling: thermal modes, power limits and the fan curve](docs/screenshots/performance.png) | ![Graphics & display: GPU modes and the apps on the NVIDIA GPU](docs/screenshots/graphics.png) |
| ![Battery & power: charging modes and battery health](docs/screenshots/battery.png) | ![Game tools: detected games, GPU overclock and what happens when a game starts](docs/screenshots/game-tools.png) |
| ![System: the laptop, its firmware and what it supports](docs/screenshots/system.png) | |

The screenshots show the app's sample data (`legion-control --demo`).

## Features

On every Lenovo Legion and LOQ laptop, as far as the kernel supports it:

- **Thermal modes** Quiet, Balanced and Performance, in step with Fn+Q and GNOME's power mode;
  optionally one mode on the charger and another on battery.
- **Battery charging**: Normal, Conservation and Rapid charge, with the charging power and the time on
  battery.
- **Keyboard**: Fn lock, keyboard backlight, always-on USB charging.
- **Dashboard**: temperatures, loads, CPU power, memory, storage and battery; a click on a tile shows
  more.
- **Games**: numpad macros and actions when a game starts (Performance, Do Not Disturb, apps closed),
  undone when it ends.
- **Adaptive refresh rate** on GNOME, a warning when the NVIDIA GPU stays awake on battery, a menu in
  the top bar, notifications, keyboard shortcuts and ten languages.

On the tested laptop also:

- Fan speeds and EC temperatures, fans at full speed, display overdrive, Super-key and touchpad lock.
- **Custom mode** with your own CPU and GPU power limits and fan curve, a temperature watchdog and Undo.
- **GPU modes** Hybrid, Hybrid-Auto (on battery, new programs can't wake the NVIDIA GPU; no restart),
  iGPU only and dGPU only.
- **NVIDIA GPU overclocking** within the firmware's ranges: off, only in games, or always.

## Supported models

| Your laptop | Thermal and charging modes, keyboard | Fans and EC sensors | GPU modes and overclocking | Custom mode |
|---|---|---|---|---|
| 82RG with RTX 3070 Ti and BIOS JUCN68WW | yes | yes | yes | yes |
| 82RG with another BIOS version | yes | yes | yes | no |
| 82RG with another graphics card | yes | yes | no | no |
| Every other Legion and LOQ | yes | read only, on the models below | no | no |

- Fan speeds, read only, through the kernel's lenovo-wmi-other driver (Linux 7.0 and newer): Legion
  Y7000P IRX10 (83NN) and Legion 7 16IAX10 (83KY).
- Fan speeds and GPU temperature, read only, while the LenovoLegionLinux kernel module is in use: 82JH,
  82JK, 82JQ, 82JU, 82TD, 82UH, 82WK, 82WM, 83DF, 83DG, 83DH, 83F3, 83F5, 83GS, 83LY, 83M0, 83N2, 83NX,
  83Q7 and 83S0.
- These models are not tested with Legion Control yet. The System page says what works on yours and
  why; **System › Compatibility › Send my model's data** makes a report without serial numbers or
  personal names, for the
  [model report form](https://github.com/MortyNiners/legion-control/issues/new?template=model-report.yml).
- Do not use Legion Control together with the LenovoLegionLinux kernel module: while it is in use,
  Custom mode, the fan curve and the GPU modes stay off, and so do the thermal modes where it takes the
  firmware's GameZone interface.

## Requirements

- Linux 6.17 or newer (6.19 or newer recommended), GTK 4.16, libadwaita 1.6 and systemd 257.
- Tested on Ubuntu 26.04. Ubuntu 24.04 is too old. Debian 13 needs a newer kernel from its backports
  for the thermal and charging modes. The Arch Linux packages build, install and start; they are not
  tested on a laptop yet.
- On the tested laptop also kernel headers and DKMS for its kernel module, which needs Linux 7.0 or
  newer.

## Installation

Download the `.deb` file of the latest release from the
[releases page](https://github.com/MortyNiners/legion-control/releases) (Ubuntu 26.04 and Debian 13,
amd64), then, in the folder you saved it to:

```sh
sudo apt install ./legion-control_*.deb
```

On the tested laptop the package also builds the kernel module with DKMS. With Secure Boot on, Linux
loads it only once its key is enrolled: if there is no key yet, the installation asks for a password,
and at the next start the blue MOK screen asks for it again ("Enroll MOK"). The System page says what is missing, if
anything.

**Arch Linux**: the AUR packages `legion-control` and, on the tested laptop, `legion-control-dkms`
(with the headers of your kernel, such as `linux-headers`), for example `yay -S legion-control
legion-control-dkms`. On the tested laptop also turn on the services of the GPU modes, then restart:
`sudo systemctl enable legion-control-gpu-boot.service legion-control-gpu-auto.service`.

**Macros** need access to the keyboards, which also lets other programs you run read what you type, so
it is off by default: `sudo legion-control-keyboard-access enable`, then log out and back in
(`disable` removes it).

**From the source code**: install `cargo build-essential pkg-config libgtk-4-dev libadwaita-1-dev`
(and `dkms linux-headers-$(uname -r)` on the tested laptop), then run `./scripts/install.sh`
(`--macros` for the keyboard access). `cargo run -p legion-control -- --demo` shows the app with
sample data, without installing it.

## Uninstall

`sudo apt remove legion-control`; `sudo apt purge legion-control` also removes the stored settings.
Arch Linux: `sudo pacman -R legion-control-dkms legion-control`, then `sudo rm -r
/var/lib/legion-controld` for the stored settings.
From the source code: `./scripts/uninstall.sh`. Set the thermal mode, charging mode and GPU mode you
want to keep before you uninstall: the laptop keeps the last ones.

## Safety

- Only the system service changes settings, through a fixed list of kernel interfaces, and every value
  is checked against the range the firmware reports. It never accesses the embedded controller, ACPI
  or I/O ports directly.
- Fan control, power limits, GPU modes and overclocking are offered only on the tested configuration.
  Changing power limits or overclocking can overheat or damage a laptop; you use them at your own risk.
- If the screen stays black after a GPU mode change, set the GPU working mode back to Hybrid in BIOS
  setup (F2 while the laptop starts).
- The app and the service make no network connections.

Bugs: [bug report form](https://github.com/MortyNiners/legion-control/issues/new?template=bug-report.yml).
Security problems: privately, through "Report a vulnerability" on the
[Security tab](https://github.com/MortyNiners/legion-control/security).

## Licence

User-space code: [GPL-3.0-or-later](LICENSE). Kernel module: [GPL-2.0-only](kernel/LICENSE). The line
icons are [Lucide](https://lucide.dev)'s, some changed, under the ISC licence (parts from Feather
under the MIT licence; [the notice](crates/legion-control/resources/icons/LICENSE.lucide)). No Lenovo
code, text or assets are included.
