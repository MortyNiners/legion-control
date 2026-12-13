# Roadmap

Legion Control 0.2.0-beta.1 is the first public beta. This page says what works now, what it does not
do, and what comes next.

## What works now

- On every Lenovo Legion and LOQ laptop, as far as the kernel's standard drivers support it: thermal
  modes, charging modes, Fn lock, USB charging, the keyboard backlight, the Dashboard, macros, game
  tools, the thermal mode that follows the charger (on GNOME also the refresh rate), and the model
  report.
- On the tested laptop, the Legion 5 Pro 16ARH7H (82RG) with RTX 3070 Ti and BIOS JUCN68WW, also: the
  kernel module's sensors and switches, Custom mode with power limits and a fan curve, the GPU modes
  and GPU overclocking.
- On a model whose owner tested them with the standard drivers (none yet): the fan speeds of
  `lenovo-wmi-other`, Hybrid, Hybrid-Auto and iGPU only, and Custom mode with CPU power limits
  through `lenovo-wmi-other`. GPU limits and a fan curve are not offered there.

[Supported models](../README.md#supported-models) has the full table, and
[CHANGELOG.md](../CHANGELOG.md) the list of features.

## Known limits

- USB charging on battery ("Also when on battery"): the firmware has the setting, but the
  `ideapad-laptop` driver does not expose it, and Legion Control makes no direct ACPI calls. The row
  is left out.
- Power on when the lid opens: the row only says where BIOS setup has the option (Flip to Boot).
- GNOME on Wayland gives apps no on-screen overlay, so a notification takes the place of the OSD.
- Firmware updates are only listed; a button opens the system's own updater, which installs them.
- The firmware's own automatic GPU mode is not used: it removes the NVIDIA GPU on battery while the
  desktop runs, and GNOME, Xwayland and others keep the GPU open, so it risks the session. Hybrid-Auto
  lets the GPU sleep on battery instead.
- After a crash, a kill or a logout during a game, nothing that the game switched on is undone. The
  service keeps the GPU overclock on until the app runs again and turns it off; the thermal mode and
  Do Not Disturb stay until they are changed by hand.

## Planned

- More functions on more models, one model at a time, and only after a report and a test on that
  model. The model reports show where to start. No model and no date is promised.

## Not planned

- Network priority. Linux already shares Wi-Fi and Ethernet fairly between connections, a launcher
  and its game can share one cgroup, and the queue that slows a download is in the router. On the
  82RG, the Wi-Fi voice class did not shorten the stalls.

## How to help

- Send your model's data: System › Compatibility › **Send my model's data…** (also in the notice on
  the Dashboard of an untested laptop) shows what Legion Control read about your laptop. It changes
  nothing and calls no firmware. Paste the report into the
  [model report form](https://github.com/MortyNiners/legion-control/issues/new?template=model-report.yml),
  with what worked and what did not ([more](../README.md#sending-your-models-data)).
- Report a bug with the
  [bug report form](https://github.com/MortyNiners/legion-control/issues/new?template=bug-report.yml).
- Correct a translation or add a language: [po/README.md](../po/README.md).
- Code: [CONTRIBUTING.md](../CONTRIBUTING.md).
