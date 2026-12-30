# Legion Control

An unofficial alternative to the gaming features of Lenovo Vantage, for Lenovo Legion and LOQ laptops on
Linux. A native GTK 4 / libadwaita app with a small system service.

> **Unofficial project, not affiliated with, endorsed or sponsored by Lenovo.** Lenovo, Legion, LOQ
> and Vantage are trademarks of Lenovo; NVIDIA, GeForce and RTX are trademarks of NVIDIA
> Corporation. They are used here only to say which hardware and software this works with.

> **Beta.** Tested on the Legion 5 Pro 16ARH7H (82RG) with RTX 3070 Ti and BIOS JUCN68WW. Other
> Legion and LOQ laptops get the basic functions of the standard Linux drivers.

**[Find your model](#find-your-model)**: what Legion Control does on your laptop today.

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
- **Test my laptop**: compares your firmware with the versions Legion Control knows, without changing
  anything.
- **Fan speeds**, read only, on [some models](#find-your-model).
- **Adaptive refresh rate** on GNOME, a warning when the NVIDIA GPU stays awake on battery, a menu in
  the top bar, notifications, keyboard shortcuts and ten languages. Notices of new versions, only if you
  allow them.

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
| Every other Legion and LOQ | yes | read only, on [some models](#find-your-model) | no | no |

- Fan speeds, read only: through the kernel's lenovo-wmi-other driver (Linux 7.0 and newer) on two models,
  and with the GPU temperature on 20 models while the LenovoLegionLinux kernel module is in use.
- Experimental fan speeds, read only and off by default, on some other models: offered after **Test my
  laptop** where it recognises the firmware's code and the kernel driver shows the fans (Linux 7.0 or
  newer). On 13 more models, from 2020 to 2026, Legion Control's own
  [sensors module](#the-sensors-module) can show them.
- Models other than the 82RG are not tested with Legion Control yet. The System page says what works on yours and
  why.

You can help support your model; the app sends nothing by itself:

- **System › Test my laptop** compares your firmware with the versions Legion Control knows. It only
  reads the firmware's code: it calls none of its functions and changes nothing. Post the result in the
  [firmware test form](https://github.com/MortyNiners/legion-control/issues/new?template=firmware-test.yml).
- **System › Compatibility › Send my model's data** makes a report without serial numbers or personal
  names, for the
  [model report form](https://github.com/MortyNiners/legion-control/issues/new?template=model-report.yml).

We don't recommend installing the LenovoLegionLinux kernel module alongside Legion Control: while it is in
use, Custom mode, the fan curve and the GPU modes stay off, and so do the thermal modes where it takes the
firmware's GameZone interface. If you already use it, Legion Control shows its readings on the models they
were confirmed for.

## Requirements

- Linux 6.17 or newer (6.19 or newer recommended), GTK 4.16, libadwaita 1.6 and systemd 257.
- Tested on Ubuntu 26.04. Ubuntu 24.04 is too old. Debian 13 needs a newer kernel from its backports
  for the thermal and charging modes. The Arch Linux packages build, install and start; they are not
  tested on a laptop yet.
- On the tested laptop also kernel headers and DKMS for its kernel module, which needs Linux 7.0 or
  newer.

## Installation

**Ubuntu 26.04** (amd64), from the project's PPA; new versions then come with the system's updates:

```sh
sudo add-apt-repository ppa:mariussirbu/legion-control
sudo apt install legion-control
```

**Debian 13**, or Ubuntu 26.04 without the PPA: download the `.deb` file of the latest release from the
[releases page](https://github.com/MortyNiners/legion-control/releases) (amd64), then, in the folder you
saved it to:

```sh
sudo apt install ./legion-control_*.deb
```

On the tested laptop the package also builds the kernel module with DKMS. With Secure Boot on, Linux
loads it only once its key is enrolled: if there is no key yet, the installation asks for a password,
and at the next start the blue MOK screen asks for it again ("Enroll MOK"). The System page says what is missing, if
anything.

**Arch Linux**: not in the AUR yet. Download `legion-control-0…-x86_64.pkg.tar.zst` of the latest release
from the [releases page](https://github.com/MortyNiners/legion-control/releases), then, in the folder you
saved it to (without the file of an older version there: pacman refuses two at once):

```sh
sudo pacman -Syu
sudo pacman -U ./legion-control-0*.pkg.tar.zst
```

Or build the packages from this repository, with `base-devel` and `git` installed:

```sh
git clone https://github.com/MortyNiners/legion-control
cd legion-control/packaging/arch
makepkg -s
sudo pacman -U legion-control-0*.pkg.tar.zst
```

On the tested laptop, with the headers of your kernel (such as `linux-headers`), also install
`legion-control-dkms-*.pkg.tar.zst`, turn on the services of the GPU modes, then restart:
`sudo systemctl enable legion-control-gpu-boot.service legion-control-gpu-auto.service`.

**Macros** need access to the keyboards, which also lets other programs you run read what you type, so
it is off by default: `sudo legion-control-keyboard-access enable`, then log out and back in
(`disable` removes it).

**From the source code**: install `cargo build-essential pkg-config libgtk-4-dev libadwaita-1-dev`
(and `dkms linux-headers-$(uname -r)` on the tested laptop), then run `./scripts/install.sh`
(`--macros` for the keyboard access). `cargo run -p legion-control -- --demo` shows the app with
sample data, without installing it.

## Uninstall

Before you uninstall, set the thermal mode, charging mode and GPU mode you want: the laptop may keep them.
iGPU only and Hybrid-Auto end with the app: the next start is in Hybrid.

`sudo apt remove legion-control`; `sudo apt purge legion-control` also removes the stored settings.
The PPA: `sudo add-apt-repository --remove ppa:mariussirbu/legion-control`.
Arch Linux: `sudo pacman -R legion-control`, together with `legion-control-dkms` and
`legion-control-sensors-dkms` if you installed them, then `sudo rm -r /var/lib/legion-controld` for the
stored settings.
From the source code: `./scripts/uninstall.sh`.

## Find your model

Search this page for your machine type, the four characters that `cat /sys/class/dmi/id/product_name`
prints (the System page shows it too). **Basics** are the thermal and charging modes
and keyboard functions that the standard Linux drivers have for it, the Dashboard, the game tools and
"Test my laptop". Fan curves, power limits, GPU modes and overclocking work only on the 82RG; they can come
to other models only after tests on them.

| Machine type | Laptop | Year | What works today |
|---|---|---|---|
| 83TN\*, 84AH\* | LOQ 15AHP11 | 2026 | Basics |
| 83SL\* | LOQ 15IPH11 | 2026 | Basics |
| 83Y8\*, 84B6\* | LOQ 15IPH11E / LOQ Essential 15IPH11 | 2026 | Basics |
| 83VA | LOQ Essential 15ARP11 | 2026 | Basics |
| 83SC, 83UX\* | LOQ Essential 15IRX11 | 2026 | Basics |
| 83Q6 | Legion 5 15AGP11 | 2026 | Basics + experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 83Q7 | Legion 5 15AHP11 | 2026 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83VK\* | Legion 5 15IAX11 | 2026 | Basics |
| 83RW\* | Legion 5 15IPH11 | 2026 | Basics |
| 83V9 | Legion 7 15ASH11 | 2026 | Basics |
| 83Q8 | Legion 7 16AGP11 | 2026 | Basics |
| 83JG | LOQ 15AHP10 | 2025 | Basics |
| 83S0 | LOQ 15ARP10E / LOQ Essential 15ARP10 | 2025 | Basics + one fan's speed and GPU temperature if you already use the LenovoLegionLinux module |
| 83WF\* | LOQ 15ARP10E / LOQ Essential 15ARP10 | 2025 | Basics |
| 83JE, 83Q1\* | LOQ 15IRX10 | 2025 | Basics |
| 83JH\* | LOQ 17IRX10 | 2025 | Basics |
| 83M0 | Legion 5 15AHP10 | 2025 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83F1 | Legion 5 15AKP10 | 2025 | Basics + experimental fan speeds |
| 83F0 | Legion 5 15IAX10 | 2025 | Basics |
| 83N2 | Legion 5 15IAX10 | 2025 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83LY | Legion 5 15IRX10 | 2025 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83NX | Legion 5 16IAX10 | 2025 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83KY | Legion 7 16IAX10 | 2025 | Basics + fan speeds (Linux 7.0 or newer) |
| 83EY | Legion 9 18IAX10 | 2025 | Basics |
| 83LT | Legion Pro 5 16ADR10 | 2025 | Basics + experimental fan speeds |
| 83F2 | Legion Pro 5 16AFR10 | 2025 | Basics |
| 83F3 | Legion Pro 5 16IAX10 | 2025 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83LU | Legion Pro 5 16IAX10H | 2025 | Basics |
| 83NN | Legion Pro 5 16IRX10 (China: Legion Y7000P IRX10) | 2025 | Basics + fan speeds (Linux 7.0 or newer) |
| 83RU | Legion Pro 7 16AFR10H | 2025 | Basics |
| 83F5 | Legion Pro 7 16IAX10H | 2025 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83LV | Legion R9000P ADR10 | 2025 | Basics |
| 83F6 | Legion R9000P AFR10 | 2025 | Basics |
| 83F4 | Legion Y9000P IAX10 | 2025 | Basics |
| 83DX | LOQ 15AHP9 | 2024 | Basics |
| 83JC | LOQ 15ARP9 | 2024 | Basics |
| 83GS | LOQ 15IAX9 | 2024 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83LK, 83ME | LOQ 15IAX9E | 2024 | Basics |
| 83FQ | LOQ 15IAX9I | 2024 | Basics |
| 83DV, 83KH | LOQ 15IRX9 | 2024 | Basics |
| 83EG | Legion 5 15APH9 | 2024 | Basics |
| 83JJ | Legion 5 15IRX9 | 2024 | Basics |
| 83DG | Legion 5 16IRX9 (China: Legion Y7000P IRX9) | 2024 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module; experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 83FD | Legion 7 16IRX9 | 2024 | Basics |
| 83G0 | Legion 9 16IRX9 | 2024 | Basics |
| 83DF | Legion Pro 5 16IRX9 (China: Legion Y9000P IRX9) | 2024 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 83DE | Legion Pro 7 16IRX9H | 2024 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 83LQ\* | Legion R7000 AHP9 | 2024 | Basics |
| 83DH | Legion Slim 5 16AHP9 | 2024 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module; experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 83EX | Legion Slim 5 16ARP9 | 2024 | Basics + experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 82XT | LOQ 15APH8 | 2023 | Basics + experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 82XV, 83EU | LOQ 15IRH8 | 2023 | Basics |
| 82XU | LOQ 16APH8 | 2023 | Basics |
| 82XW | LOQ 16IRH8 | 2023 | Basics + experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 83EF | Legion 5 15ARP8 | 2023 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 83AG | Legion 9 16IRX8 | 2023 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82WM | Legion Pro 5 16ARX8 (China: Legion R9000P ARX8) | 2023 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 82WK | Legion Pro 5 16IRX8 (China: Legion Y9000P IRX8) | 2023 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 82WS | Legion Pro 7 16ARX8H | 2023 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82WR | Legion Pro 7 16IRX8 | 2023 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82WQ | Legion Pro 7 16IRX8H | 2023 | Basics |
| 82Y5 | Legion Slim 5 14APH8 | 2023 | Basics |
| 82Y9 | Legion Slim 5 16APH8 | 2023 | Basics + experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 82YA | Legion Slim 5 16IRH8 | 2023 | Basics + experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 83D6 | Legion Slim 5 16IRH8 | 2023 | Basics |
| 82Y4 | Legion Slim 7 16APH8 | 2023 | Basics |
| 82Y3 | Legion Slim 7 16IRH8 | 2023 | Basics + experimental fan speeds with the [sensors module](#the-sensors-module), on some BIOS versions |
| 82RE | Legion 5 15ARH7 | 2022 | Basics + experimental fan speeds and temperatures with the [sensors module](#the-sensors-module), on some BIOS versions |
| 82RD | Legion 5 15ARH7H | 2022 | Basics |
| 82RC | Legion 5 15IAH7 (China: Legion Y7000P IAH7) | 2022 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82RB | Legion 5 15IAH7H | 2022 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82TB | Legion 5 15IAH7H | 2022 | Basics |
| 82RY | Legion 5 Pro 16ARH7 | 2022 | Basics |
| 82RG | Legion 5 Pro 16ARH7H (China: Legion R9000P ARH7H) | 2022 | **Everything** (fans, temperatures, Custom mode, GPU modes, overclocking) with RTX 3070 Ti and BIOS JUCN68WW; with another graphics card or BIOS version [a part of it](#supported-models) |
| 82S0 | Legion 5 Pro 16IAH7 | 2022 | Basics |
| 82RF | Legion 5 Pro 16IAH7H (China: Legion Y9000P IAH7H) | 2022 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82UH | Legion 7 16ARHA7 | 2022 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module; experimental fan speeds and temperatures with the [sensors module](#the-sensors-module), on some BIOS versions |
| 82TD | Legion 7 16IAX7 | 2022 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 82UG | Legion S7 16ARHA7 | 2022 | Basics + experimental fan speeds and temperatures with the [sensors module](#the-sensors-module), on some BIOS versions |
| 82TF | Legion S7 16IAH7 | 2022 | Basics |
| 82JW, 82QJ | Legion 5 15ACH6 | 2021 | Basics |
| 82NW | Legion 5 15ACH6A | 2021 | Basics |
| 82JU | Legion 5 15ACH6H (China: Legion R7000P 2021H) | 2021 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 82NL | Legion 5 15IMH6 | 2021 | Basics |
| 82JK | Legion 5 15ITH6 (China: Legion Y7000 2021 / Y7000P 2021) | 2021 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 82JH | Legion 5 15ITH6H | 2021 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 82MH | Legion 5 15ITH6H | 2021 | Basics |
| 82K0 | Legion 5 17ACH6 | 2021 | Basics |
| 82JY | Legion 5 17ACH6H | 2021 | Basics |
| 82JM | Legion 5 17ITH6H | 2021 | Basics |
| 82JS | Legion 5 Pro 16ACH6 | 2021 | Basics |
| 82JQ | Legion 5 Pro 16ACH6H (China: Legion R9000P 2021H) | 2021 | Basics + fan speeds and GPU temperature if you already use the LenovoLegionLinux module |
| 82JF | Legion 5 Pro 16ITH6 | 2021 | Basics |
| 82JD | Legion 5 Pro 16ITH6H (China: Legion Y9000P 2021H) | 2021 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82N6 | Legion 7 16ACHg6 (China: Legion R9000K 2021H) | 2021 | Basics |
| 82K6 | Legion 7 16ITHg6 | 2021 | Basics |
| 82HN | Legion R9000X 2021 | 2021 | Basics |
| 82K8 | Legion S7 15ACH6 (China: Legion R9000X 2021R) | 2021 | Basics; no fan speeds: this firmware's reading is not safe or not reliable |
| 82B5 | Legion 5 15ARH05 | 2020 | Basics |
| 82B1 | Legion 5 15ARH05H | 2020 | Basics |
| 82AU | Legion 5 15IMH05 | 2020 | Basics |
| 81Y6, 82CF | Legion 5 15IMH05H | 2020 | Basics |
| 82GN | Legion 5 17ARH05H | 2020 | Basics |
| 82B3 | Legion 5 17IMH05 | 2020 | Basics |
| 81Y8 | Legion 5 17IMH05H | 2020 | Basics |
| 82GU | Legion 5P 15ARH05H | 2020 | Basics |
| 82AY | Legion 5P 15IMH05 | 2020 | Basics |
| 82AW | Legion 5P 15IMH05H | 2020 | Basics |
| 81YT | Legion 7 15IMH05 | 2020 | Basics + experimental fan speeds and CPU temperature with the [sensors module](#the-sensors-module), on some BIOS versions |
| 81YU | Legion 7 15IMHg05 | 2020 | Basics |
| 82EH | Legion C7 15IMH05 | 2020 | Basics |
| 82B6 | Legion R7000 2020 | 2020 | Basics |
| 82GR | Legion R7000P 2020H | 2020 | Basics |
| 82HM | Legion S7 15ARH5 | 2020 | Basics |
| 82BC | Legion S7 15IMH5 | 2020 | Basics |
| 82AV, 81Y7 | Legion Y7000 2020 / Y7000 2020H | 2020 | Basics |
| 82AX | Legion Y7000P 2020H | 2020 | Basics |
| 81YY | Legion Y9000X 2020 | 2020 | Basics |

- **Experimental fan speeds** are off until you turn them on after "Test my laptop"; they need Linux 7.0 or
  newer, a kernel driver that shows them, and a BIOS version that the test recognises.
- **With the sensors module**: the Linux driver does not show the fan speeds of these laptops, as far as we
  know; Legion Control's own read-only module can, on the BIOS versions
  [listed below](#the-sensors-module). Not tested on these laptops yet.
- **The LenovoLegionLinux module** is another project's kernel module. If you already use it, Legion Control
  shows its readings (version 0.0.32 or newer, on the BIOS families it was confirmed for). Don't install it
  for this: it can turn the thermal modes off in Legion Control.
- \* The machine type is not confirmed.

Your model has only the basics, or is missing? Send
[a firmware test](https://github.com/MortyNiners/legion-control/issues/new?template=firmware-test.yml): it
shows what can be added.

## The sensors module

A small kernel module of its own, `legion_control_sensors`, off until you turn it on. It shows the fan
speeds, and on four models temperatures of the embedded controller, where the kernel's own driver does not.
It is experimental: checked against copies of these laptops' firmware, not yet on the laptops themselves.

It knows the firmware of these BIOS versions, and any other with exactly the same code. **System › Test my
laptop** says whether it knows yours, and gives the command only then.

| Shows | Machine type and BIOS version |
|---|---|
| Fan speeds, CPU and GPU temperature | 82RE (JUCN63WW), 82UG (KFCN32WW), 82UH (K9CN46WW) |
| Fan speeds, CPU temperature | 81YT (E9CN66WW) |
| Fan speeds | 82XT (run the test), 82XW (LZCN30WW), 82Y3 (M0CN41WW), 82Y9 (M3CN44WW), 82YA (M2CN26WW), 83DG (NMCN22WW), 83DH (NRCN25WW), 83EX (NUCN12WW), 83Q6 (T3CN37WW) |

```sh
sudo legion-control-sensors enable     # builds it with DKMS, loads it now and at each start
legion-control-sensors status          # what it finds in the firmware
sudo legion-control-sensors disable    # turns it off
```

- It needs Linux 7.0 or newer, DKMS and the headers of your kernel. On Arch Linux, also install
  `legion-control-sensors-dkms-*.pkg.tar.zst`; `sudo pacman -R legion-control-sensors-dkms` removes it.
- With **Secure Boot** on, the key DKMS signs it with has to be enrolled once: the command says what to run,
  and after the restart the module loads by itself.
- **It only reads.** It has no way to change a setting, and asks the firmware nothing on a laptop whose
  tables differ from the ones it knows.
- A fan that the laptop does not have may appear as 0 or with a false value.
- It is not used on the 82RG, whose own module has these sensors, nor while the LenovoLegionLinux module is
  loaded.

If you turn it on, please tell in the
[firmware test form](https://github.com/MortyNiners/legion-control/issues/new?template=firmware-test.yml)
whether the readings rise under load and fall at rest.

## Safety

- Only the system service changes settings, through a fixed list of kernel interfaces, and every value
  is checked against the range the firmware reports. It never accesses the embedded controller or I/O
  ports directly and never calls ACPI functions itself: "Test my laptop" only reads the copy of the
  firmware tables and the list of WMI devices that Linux provides.
- The [sensors module](#the-sensors-module), if you turn it on, asks the firmware only for fan speeds and
  temperatures, with a fixed list of read-only calls.
- Fan control, power limits, GPU modes and overclocking are offered only on the tested configuration.
  Changing power limits or overclocking can overheat or damage a laptop; you use them at your own risk.
- If the screen stays black after a GPU mode change, set the GPU working mode back to Hybrid in BIOS
  setup (F2 while the laptop starts).
- The service never connects to the network. The app connects only to check GitHub for new versions,
  at most once a day and only if you allow it when it asks; it sends nothing about the laptop.

Bugs: [bug report form](https://github.com/MortyNiners/legion-control/issues/new?template=bug-report.yml).
Security problems: privately, through "Report a vulnerability" on the
[Security tab](https://github.com/MortyNiners/legion-control/security).

## Licence

User-space code: [GPL-3.0-or-later](LICENSE). Kernel modules: [GPL-2.0-only](kernel/LICENSE). The line
icons are [Lucide](https://lucide.dev)'s, some changed, under the ISC licence (parts from Feather
under the MIT licence; [the notice](crates/legion-control/resources/icons/LICENSE.lucide)). No Lenovo
code, text or assets are included.
