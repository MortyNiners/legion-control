# Fake laptops

One file per model. `legion_control_core::fake` (feature `fake-laptops`) builds a file into a tree
of plain files that stands in for `/sys`, so the tests of the core, the service and the app, and the
service and the app run against a fake laptop, all use the same laptops. To build one by hand:

```sh
cargo run -p legion-control-core --features fake-laptops --example fake-laptop -- 82rg /path/to/empty/dir
```

**A passing test on a fake laptop does not prove that the model works.** Only single facts come
from real laptops, logs or source code; the header of each file names them, with a link, and says
what is made up.

| File | What it is for |
|---|---|
| `82rg` | The reference laptop: everything as on it |
| `82rg-rtx3060` | The 82RG with its other graphics card (`10de:2520`) |
| `82rg-other-bios` | The 82RG with a BIOS the project has not tested |
| `82rg-gpu-missing` | The 82RG while its NVIDIA GPU is not on the PCI bus |
| `83ky-linux-6.17` | Performance is `balanced-performance`, `performance` is Extreme |
| `two-handlers-6.18` | A second handler hides `balanced-performance` from the legacy list |
| `lll-0.0.20-6.18` | Both handlers list `balanced-performance`; for the second one it is Custom; that module is loaded |
| `82wm-linux-7.3` | Extreme is `max-power`; limit ranges of `lenovo-wmi-other` |
| `loq-bat1` | The battery is BAT1 |
| `83f5` | The NVIDIA GPU is at 02:00.0 |
| `83f5-linux-7.2` | The 83F5 with every interface of `lenovo-wmi-other` on Linux 7.2: firmware attributes and two fans; untested |
| `mainline-tested` | The same tree under a machine type of the support list's test-only entries: fan speeds, GPU modes without the MUX, and Custom with four CPU limits through `lenovo-wmi-other` |
| `mainline-tested-6.17` | The 83KY of `83ky-linux-6.17` under that machine type: Custom with the three CPU power limits of Linux 6.17 to 7.1, no fan speeds |
| `no-dgpu` | No discrete GPU |
| `linux-6.12` | A kernel without the GameZone driver and without `charge_types` |

## Test-only entries of the support list

`mainline-tested` stands for a model its owner tested with the mainline drivers alone
(`support::MAINLINE_TESTED`, which is empty in this version): its fan speeds, Hybrid,
Hybrid-Auto and iGPU only without the MUX with its NVIDIA GPU (`10de:2c02` at 02:00.0), and Custom
mode with the four CPU limits of `lenovo-wmi-other` with BIOS `Q7CN30WW`. `mainline-tested-6.17` is
another laptop under the same machine type, with the three limits of an older kernel and the GPU at
01:00.0. Their machine type `fake-mainline` is in `legion_control_core::fake::MAINLINE_TESTED`, next
to `fake-mainline-fans`, an entry with the fan speeds alone that tests put in its place. Both exist
only with the feature `fake-laptops` and count only on a fake tree, never on `/`. Lower case, it is no Lenovo's `product_name`. A shipped
program sees `mainline-tested` as an untested Lenovo, and `packaging/deb/build.sh` and
`scripts/install.sh` refuse a program that contains `fake-mainline`. `83f5-linux-7.2` is the same tree
under an untested machine type, so the two differ only by the list. To see the listed model in the
service and the app, build them with the feature:

```sh
cargo run -p legion-control-core --features fake-laptops --example fake-laptop -- mainline-tested /tmp/fake
LEGION_CONTROL_SYSFS_ROOT=/tmp/fake cargo run -p legion-controld --features legion-control-core/fake-laptops -- --session-bus
LEGION_CONTROL_SYSFS_ROOT=/tmp/fake LEGION_CONTROL_BUS=session cargo run -p legion-control --features legion-control-core/fake-laptops
```

## Format

One entry per line; a later line for the same path replaces the earlier one.

```text
# A comment.
/sys/path = value          a file holding the value and a newline (no value: an empty file)
/sys/path == /sys/other    the same file as /sys/other (a hard link)
/sys/path -> target        a symbolic link
/sys/path/                 an empty directory
include 82rg               everything of another model first
remove /sys/path           drop the path and everything below it
chmod 0444 /sys/path       the file's permissions
```

Paths are absolute and stay inside the tree. A tree is not a kernel: a file holds what was last
written to it. Where the kernel keeps two files in step, the model makes them one file: the legacy
`platform_profile` is the same file as the profile of the GameZone handler, because a legacy write
reaches every handler. A second handler's profile is a file of its own, so a tree cannot show that
the legacy file reads `custom` while two handlers disagree; tests that need it replace the file.
