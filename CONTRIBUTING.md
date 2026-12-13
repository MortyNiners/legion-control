# Contributing to Legion Control

Thank you for helping. Bug reports, model reports, translations and code are all welcome. Please read
the one rule that is not negotiable first.

## The facts-only rule

Legion Control is not affiliated with Lenovo, and it must stay free of Lenovo's property:

- **No Lenovo code, text or assets**: nothing copied, translated or adapted from Lenovo Vantage, Legion
  Zone, drivers, BIOS images, decompiled or disassembled code, manuals, icons or pictures, also not "just
  a few lines" or the wording of a message.
- Only **interoperability facts** may be used: GUIDs, method IDs, argument and result encodings, value
  ranges, and what the hardware does, measured or read from public sources (the Linux kernel, public
  ACPI dumps). Say where a fact comes from in the code or the fake laptop's file.
- The same goes for other projects: respect their licences, and name them where a fact comes from them.

A pull request that breaks this rule is closed, however good it is otherwise.

## Building

On Ubuntu 26.04 (Rust 1.92 or newer, GTK 4.16 and libadwaita 1.6 or newer):

```sh
sudo apt install cargo build-essential pkg-config libgtk-4-dev libadwaita-1-dev
cargo build --workspace
cargo run -p legion-control -- --demo          # the app with sample data; changes nothing
cargo run -p legion-control -- --help          # pages, screenshots, demo states
```

`--demo` needs neither the service nor a Legion laptop. `--screenshot <page>` draws a page to a PNG
without showing a window (through `gtk4-broadwayd` when it is installed), for example:

```sh
cargo run -p legion-control -- --demo --screenshot dashboard --theme dark --chrome \
  --width 1280 --height 800 --out dashboard.png
```

The pictures in `docs/screenshots/` were made this way, then reduced to 256 colours.

To install what you built on your own laptop, see [Installation](README.md#installation)
(`./scripts/install.sh`); `packaging/deb/build.sh` builds the Debian package.

## Tests

Everything below must pass before a pull request is merged; the CI runs the same
(`.github/workflows/ci.yml`).

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
kernel/tests/run.sh                 # the kernel module against a simulated firmware (gcc, ASan, UBSan)
```

Run them as your normal user, not as root: some tests make a write fail through a file's permissions,
which root ignores.

If you change the Debian package's scripts, also run
`packaging/deb/tests/maintainer-scripts.sh target/deb/legion-control_*.deb` (needs `bwrap` and `dkms`):
it runs the install, upgrade and removal scripts in a sandbox with DKMS, systemd and udev pretended.

### Fake laptops

The tests never touch your hardware. `crates/legion-control-core/tests/models/` holds one text file per
laptop ([its README](crates/legion-control-core/tests/models/README.md)): the tested 82RG, its variants
and laptops with other kernels and drivers. The tests of the core, the service and the app all use them.
To run the real service and app against one:

```sh
cargo run -p legion-control-core --features fake-laptops --example fake-laptop -- 82rg /tmp/fake
LEGION_CONTROL_SYSFS_ROOT=/tmp/fake cargo run -p legion-controld -- --session-bus
LEGION_CONTROL_BUS=session cargo run -p legion-control
```

`--session-bus` serves on your session bus without polkit and refuses to run as root; with
`LEGION_CONTROL_SYSFS_ROOT` it reads and writes only the fake tree.

`83f5-linux-7.2` has every interface of the mainline driver `lenovo-wmi-other` and is untested;
`mainline-tested` is the same tree under the machine type `fake-mainline`, which the support list
names only in builds with the feature `fake-laptops` and only on a fake tree (a model its owner
tested with the mainline drivers, `support::MAINLINE_TESTED`, with Custom through
`lenovo-wmi-other`); `mainline-tested-6.17` is another laptop under it, with the three limits of
Linux 6.17. To see the listed model, build the service and the app with the feature:

```sh
cargo run -p legion-control-core --features fake-laptops --example fake-laptop -- mainline-tested /tmp/fake
LEGION_CONTROL_SYSFS_ROOT=/tmp/fake cargo run -p legion-controld --features legion-control-core/fake-laptops -- --session-bus
LEGION_CONTROL_SYSFS_ROOT=/tmp/fake LEGION_CONTROL_BUS=session cargo run -p legion-control --features legion-control-core/fake-laptops
```

Without the feature it is an untested Lenovo. Never install programs built with it:
`packaging/deb/build.sh` and `scripts/install.sh` refuse them. **A passing test on a fake laptop
does not prove that a model works.** Only facts from a real laptop, log or public source belong in
those files, with a link, and the rest is marked as made up.

## Rules for code

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has the design and the **safety rules**. The most
  important: no raw ACPI, EC, I/O-port or CMOS access from user space; the service writes only its
  allowlist, checks every value against the firmware's range and reads it back; new functions on a
  model need a test on that model (the support list, `legion_control_core::support`), never just a
  matching BIOS family or GUID.
- [docs/DESIGN.md](docs/DESIGN.md) explains how the features work: the kernel module's attributes,
  the D-Bus methods, what the service stores and how it reacts.
- The service runs as root: keep it small, keep its systemd sandbox, and never let it run a program or
  write a file outside its allowlist. See [SECURITY.md](SECURITY.md).
- Kernel module changes follow [kernel/README.md](kernel/README.md): every firmware call in the one
  constant table, arguments parsed and range-checked, no user buffer passed through. `make W=1` in
  `kernel/` must build it without warnings (kbuild cannot build in a path with a space: copy the
  folder elsewhere first).

## Texts and translations

Every text the user sees is marked for translation (`tr!`, `trn!`, `texts!`; see
[docs/ARCHITECTURE.md › Languages](docs/ARCHITECTURE.md#languages)). After changing one, run

```sh
cargo run -p legion-control-l10n
```

which updates `po/` and the translated lines in `data/` (desktop entry, polkit action, AppStream
metainfo). A test fails if you forget. To translate, see [po/README.md](po/README.md);
`LEGION_CONTROL_LANG=pseudo cargo run -p legion-control -- --demo` shows texts that cannot be translated
or are cut off.

## Reports

- **Model report**: System › Compatibility › Send my model's data, then the
  [model report form](https://github.com/MortyNiners/legion-control/issues/new?template=model-report.yml).
- **Bugs**: the [bug report form](https://github.com/MortyNiners/legion-control/issues/new?template=bug-report.yml).
  Please don't post full logs, ACPI dumps or serial numbers.
- **Security problems**: privately, see [SECURITY.md](SECURITY.md).

## Licence

By contributing you agree that your contribution is licensed like the part it goes into: the user-space
code under GPL-3.0-or-later, the kernel module (`kernel/`) under GPL-2.0-only, the line icons
(`crates/legion-control/resources/icons/`) under the ISC licence of Lucide, whose icons they are or
follow (`LICENSE.lucide` there). A new icon from another set needs a licence that allows it, named there
and in `packaging/deb/copyright`. Texts that also go into the AppStream metainfo
(`data/*.metainfo.xml`), their translations in `po/` included, are in addition licensed CC0-1.0, as
AppStream metadata must be.
