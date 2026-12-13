# Security

Legion Control has a system service that runs as root and a kernel module, so a mistake in either can
matter more than a bug in an ordinary app. Thank you for looking.

## Reporting a problem privately

Please **do not open a public issue** for a security problem. Report it through GitHub's private
vulnerability reporting instead: on the repository page, **Security › Report a vulnerability**
(<https://github.com/MortyNiners/legion-control/security/advisories/new>). Only the maintainers see it.

Please include the version (`legion-control --version`, or Settings › About), how Legion Control was
installed (package or `scripts/install.sh`), and the steps that show the problem. Leave out serial
numbers and other personal data that are not needed.

This is a project of volunteers: there is no bounty, and no fixed time for an answer. We will confirm
that we received the report, keep you informed, and credit you in the release notes unless you prefer
not to be named.

## Supported versions

Only the latest release gets security fixes. During the beta that is the latest 0.2.0 beta.

## What is in scope

- **`legion-controld`**, the system service (D-Bus name `io.github.legioncontrol.Daemon`), and its two
  helpers run by systemd (`--gpu-boot`, `--gpu-auto`).
- **The kernel module** `legion_control_wmi` (`kernel/`).
- **The files they install**: systemd units, the D-Bus policy, the polkit action, the udev rule for
  macros, the Debian package's maintainer scripts and `legion-control-keyboard-access`.
- The desktop app, where it handles files or input from other users or programs.

Out of scope: what a user with administrator rights can do anyway, and the firmware itself (report
firmware problems to Lenovo).

## The rules the service keeps

These are the promises a report can hold us to; [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains
each in detail.

1. **Only the service writes**, and only an allowlist of kernel files: `platform_profile`, the battery's
   `charge_types`, ideapad's `fn_lock` and `usb_charging`, the keyboard backlight, the attributes of
   its own kernel module's WMI device, and, only on a model whose owner tested Custom mode with the
   standard drivers (none in this version), the `current_value` of four CPU limits of the kernel's
   `lenovo-wmi-other` driver (`ppt_pl1_spl`, `ppt_pl2_sppt`, `ppt_pl3_fppt`, `cpu_temp`). The same list
   is the systemd unit's `ReadWritePaths=`. GPU clock offsets go through NVIDIA's NVML library.
2. **No raw hardware access** from user space: no ACPI calls, no EC, I/O port or CMOS access, ever. The
   kernel module calls only the firmware methods of one constant table, with arguments parsed and
   range-checked in the kernel (out of range is refused, never clamped); no user buffer is passed to the
   firmware.
3. **Every change is authorized by polkit** (action `io.github.legioncontrol.change-settings`): the user
   of the active local session without a password, anyone else only as an administrator. Reading is open
   to everyone on the system bus; the state it shows has no secrets.
4. **Every value is validated** against the capabilities and ranges the firmware reports, and read back.
   What a laptop may use comes from one list of tested configurations; elsewhere only the standard
   drivers' functions are offered.
5. **The service is sandboxed** by systemd: `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateDevices`
   (only the NVIDIA control devices are let in), `PrivateNetwork=yes`, `NoNewPrivileges=yes`, one
   capability (`CAP_SYS_ADMIN`, which NVML's clock offsets need), a system call filter, and state only in
   `/var/lib/legion-controld` and `/run/legion-controld` (mode 0700). It never runs another program.
6. **The Hybrid-Auto lock service** has stronger capabilities (`CAP_BPF`, `CAP_NET_ADMIN`,
   `CAP_SYS_PTRACE`, `CAP_DAC_READ_SEARCH`) and therefore no D-Bus interface: it takes no input but
   kernel files and events, logind, and whether the user's choice is stored. It fails open (the GPU is
   unlocked) on any doubt.
7. **The GPU start-up helper** writes only two configuration files and its status under `/run`, never
   under `/etc`, `/usr` or `/boot`, and fails open to Hybrid.
8. **No network**: neither the service nor the app makes a network connection. The model report is
   shown to the user, never sent.
9. **Keyboard access for macros is opt-in**: the udev rule that lets the user's programs read the
   keyboards and use `/dev/uinput` is installed only when the user runs the command for it, and removed
   by its undo command and by uninstalling.

A way around any of these rules, for example a way for an unprivileged user or program to write a file,
to make the service write outside its list or a value outside the firmware's range, or to get a firmware
method called that is not in the module's table, is a security problem: please report it privately.
