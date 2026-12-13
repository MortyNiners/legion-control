# Changelog

All notable changes to Legion Control. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). The Debian package writes a pre-release with `~`
(`0.2.0-beta.1` is `0.2.0~beta1`), so that it sorts before the release.

## [Unreleased]

## [0.2.0-beta.1] - 2026-12-13

The first public beta. Tested on one laptop, the Legion 5 Pro 16ARH7H (82RG) with RTX 3070 Ti and BIOS
JUCN68WW, on Ubuntu 26.04. Other Lenovo Legion and LOQ laptops get the functions of the standard Linux
drivers, untested until somebody reports their model.

### On every Legion and LOQ laptop (as far as the kernel supports it)

- Thermal modes Quiet, Balanced and Performance, also from Fn+Q and in step with GNOME's power mode.
  Extreme is never selected; the kernel's names for the modes are read from the driver, so Linux 6.17
  and 6.18 are handled too.
- Charging modes Normal, Conservation and Rapid charge on a battery named BAT0 or BAT1; the mode you
  chose is set back once after the firmware or BIOS setup changed it while the laptop was off.
- Fn lock, always-on USB charging and the keyboard backlight.
- A thermal mode that follows the charger, and on GNOME an adaptive refresh rate (both off by default).
- Dashboard with temperatures, loads, memory, storage and battery; a click on a tile shows more,
  without waking the NVIDIA GPU.
- Macros on the numpad, game detection (Steam, Lutris, Heroic, GameMode) and actions when a game
  starts, undone when it ends. Keyboard access for macros is opt-in.
- A menu in the top bar, notifications when the mode changes, start at login.
- System page: the laptop, its firmware (fwupd), sensors, and what this laptop supports and why;
  fan speeds of the kernel's own driver where Linux 7.0 or newer reports them.
- "Send my model's data": a report of what the kernel shows about the laptop, without serial numbers or
  personal names, to paste into the model report form. The app sends nothing.
- Ten languages: English, German, Spanish, French, Italian, Polish, Portuguese (Brazil), Romanian,
  Russian and simplified Chinese.

### On the tested laptop also

- The kernel module `legion_control_wmi` (DKMS): fan speeds and EC temperatures, Super-key and
  touchpad lock, display overdrive, fans at full speed.
- Custom mode with CPU and GPU power and temperature limits and a fan curve, on the full-power adapter
  only, with a temperature watchdog.
- GPU modes Hybrid, Hybrid-Auto (the NVIDIA GPU sleeps on battery, no restart), iGPU only and dGPU only
  (after a restart).
- NVIDIA GPU overclocking within the firmware's ranges: off, only in games, or always.

### Ready for newer models, off until their owners test them

The support list can name models whose owner tested functions with the standard Linux drivers alone,
without the kernel module. None is named yet; each function below is turned on for a model only after
its owner tested it there, starting with a [model report](CONTRIBUTING.md#reports).

- Fan speeds of the kernel's lenovo-wmi-other driver on the Dashboard and the Performance page; the
  whole app reads each of its files at most every 5 seconds.
- GPU modes Hybrid, Hybrid-Auto and iGPU only without the kernel module, with the graphics card its
  owner tested, wherever it sits on the PCI bus. dGPU only stays off there, and so does every mode
  while the display starts on the NVIDIA GPU.
- Custom mode with the CPU power limits of the kernel's lenovo-wmi-other driver, with the graphics
  card and BIOS its owner tested. The defaults are the firmware's own; on battery, or when the CPU
  stays 5 °C above its temperature limit for 5 seconds, the app switches to Balanced.

### Installation

- A Debian package for Ubuntu 26.04 and Debian 13 (amd64): DKMS builds the kernel module on the tested
  laptop only, Secure Boot is explained during the installation and in the app, and a module that
  cannot be built or loaded never fails the installation.
- `scripts/install.sh` and `scripts/uninstall.sh` for an installation from the source code.
- AppStream metadata for software centres.

[Unreleased]: https://github.com/MortyNiners/legion-control/compare/v0.2.0-beta.1...HEAD
[0.2.0-beta.1]: https://github.com/MortyNiners/legion-control/releases/tag/v0.2.0-beta.1
