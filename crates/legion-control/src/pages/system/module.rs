//! Why one of our kernel modules is not loaded, as far as a user can see it without root: whether there
//! is a build of it for the running kernel (`modules.dep`), DKMS has its source, the kernel's
//! headers are there, Secure Boot is on and the key it is signed with is enrolled. The System page
//! says it under "Kernel module" ([`FULL`]), and under "Sensors module" ([`SENSORS`]), as does the
//! dialog "Test my laptop".
//!
//! Read only there, and only while the module is not loaded on a machine type that uses it (the
//! sensors module: where its user turned it on):
//! reading an EFI variable (Secure Boot, the enrolled keys) is a call of the firmware's runtime
//! services, like `mokutil --sb-state`. Nothing else here calls the firmware, and nothing needs
//! root: `modules.dep`, the headers, the DKMS key's certificate and those EFI variables are
//! world-readable.

use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

use legion_control_core::{
    ids::SENSORS_MODULE,
    read::{KERNEL_MODULE_NAME, Sysfs},
};

use super::strings as s;
use crate::i18n::verbatim;

/// One of our kernel modules, as DKMS builds it.
#[derive(Debug)]
pub struct Dkms {
    /// The name DKMS knows it by (its `dkms.conf`), the start of its folder in `/usr/src`.
    pub package: &'static str,
    module: &'static str,
    /// The start of the name of the log kept in [`KEPT_LOGS`] for each kernel DKMS failed to
    /// build it for.
    kept_log: &'static str,
    /// The command that loads it now.
    pub load: &'static str,
    /// What is said while its key waits to be enrolled: the password was chosen at another moment
    /// for each module.
    key_pending: fn() -> &'static str,
}

impl Dkms {
    pub fn key_pending(&self) -> &'static str {
        (self.key_pending)()
    }
}

/// The full kernel module (`kernel`). The system service finds it only when it starts, so the
/// command also restarts that.
pub const FULL: Dkms = Dkms {
    package: "legion-control-wmi",
    module: KERNEL_MODULE_NAME,
    kept_log: "dkms-",
    load: verbatim!("sudo modprobe legion_control_wmi && sudo systemctl restart legion-controld"),
    key_pending: s::MODULE_KEY_PENDING,
};
/// The read-only sensors module (`kernel/sensors`), which the app alone reads.
pub const SENSORS: Dkms = Dkms {
    package: "legion-control-sensors",
    module: SENSORS_MODULE,
    kept_log: "dkms-sensors-",
    load: verbatim!("sudo modprobe legion_control_sensors"),
    key_pending: s::SENSORS_KEY_PENDING,
};

/// Where the Debian package's postinst and the command `legion-control-sensors` keep the logs of
/// failed builds.
const KEPT_LOGS: &str = "/var/log/legion-control";
const EFIVARS: &str = "/sys/firmware/efi/efivars";
/// The global variable of UEFI that says whether Secure Boot is on.
const SECURE_BOOT: &str = "SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c";
/// shim's variables: the enrolled keys (`MokListRT`, continued in `MokListRT1`, … when long) and
/// the keys waiting for MokManager at the next start (`MokNew`).
const SHIM_GUID: &str = "-605dab50-e046-4300-abb6-3dd810dd8b23";

/// The certificates DKMS signs with, and the command that enrolls each: Ubuntu's (made by
/// `update-secureboot-policy`, which also asks for the password), then DKMS's own (Debian).
const KEYS: [(&str, &str); 2] = [
    (
        "/var/lib/shim-signed/mok/MOK.der",
        verbatim!("sudo update-secureboot-policy --enroll-key"),
    ),
    (
        "/var/lib/dkms/mok.pub",
        verbatim!("sudo mokutil --import /var/lib/dkms/mok.pub"),
    ),
];

/// What keeps the module from being loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotLoaded {
    /// Nothing of it on this system (a build from the source code without `install.sh`, say), or
    /// the running kernel is not known.
    NotInstalled,
    /// DKMS has its source, but there is no build for the running kernel, whose headers are
    /// missing: DKMS builds it once they are installed. `package` is the package that has them.
    NotBuilt { kernel: String, package: String },
    /// DKMS has its source (`version`), the running kernel has its headers, and there is no build
    /// for it all the same: DKMS failed (`log` says why), or did not try.
    BuildFailed {
        kernel: String,
        version: String,
        log: String,
    },
    /// Built for the running kernel, Secure Boot is on, and the key the module is signed with
    /// waits for MokManager at the next start.
    KeyPending,
    /// Built for the running kernel, Secure Boot is on, and the key the module is signed with is
    /// not enrolled: the command enrolls it (it asks for a password for the next start).
    KeyNotEnrolled { command: &'static str },
    /// Built for the running kernel, Secure Boot is on, and no key of DKMS was found.
    SecureBoot,
    /// Built for the running kernel and nothing in the way that we can see (Secure Boot off, or
    /// the key enrolled): it loads at the next start, or with `modprobe`.
    Installed,
}

impl NotLoaded {
    /// Looks at the system (or a fake tree) once. Call only while the module `dkms` is not loaded.
    pub fn read(sysfs: &Sysfs, dkms: &Dkms) -> Self {
        let Some(kernel) = sysfs.kernel_release() else {
            return Self::NotInstalled;
        };
        if !built_for(sysfs, &kernel, dkms) {
            return match dkms_version(sysfs, dkms) {
                None => Self::NotInstalled,
                Some(version) if has_headers(sysfs, &kernel) => Self::BuildFailed {
                    log: build_log(sysfs, &kernel, dkms, &version),
                    kernel,
                    version,
                },
                Some(_) => Self::NotBuilt {
                    package: headers_package(sysfs, &kernel),
                    kernel,
                },
            };
        }
        if !secure_boot(sysfs) {
            return Self::Installed;
        }
        if sysfs.path(&format!("{EFIVARS}/MokNew{SHIM_GUID}")).exists() {
            return Self::KeyPending;
        }
        let key = KEYS
            .iter()
            .find_map(|(path, command)| Some((fs::read(sysfs.path(path)).ok()?, *command)));
        match key {
            Some((certificate, _)) if enrolled(sysfs, &certificate) => Self::Installed,
            Some((_, command)) => Self::KeyNotEnrolled { command },
            None => Self::SecureBoot,
        }
    }
}

/// `modules.dep` of that kernel lists a build of the module (DKMS runs `depmod` when it installs
/// one, wherever it puts it).
fn built_for(sysfs: &Sysfs, kernel: &str, dkms: &Dkms) -> bool {
    let Ok(dep) = fs::read_to_string(sysfs.path(&format!("/lib/modules/{kernel}/modules.dep")))
    else {
        return false;
    };
    let file = format!("{}.ko", dkms.module);
    dep.lines().any(|line| {
        let module = line.split(':').next().unwrap_or_default();
        Path::new(module)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == file || name.starts_with(&format!("{file}.")))
    })
}

/// The version of the module's source where DKMS builds it from (the package, `install.sh`):
/// `/usr/src/legion-control-wmi-<version>`. The highest one, should there be several.
fn dkms_version(sysfs: &Sysfs, dkms: &Dkms) -> Option<String> {
    let entries = fs::read_dir(sysfs.path("/usr/src")).ok()?;
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("dkms.conf").is_file())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = name.strip_prefix(&format!("{}-", dkms.package))?;
            // A version as dkms.conf writes it, nothing that could make the command odd.
            (!version.is_empty()
                && version
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._+~-".contains(c)))
            .then(|| version.to_owned())
        })
        .max_by(|a, b| version_order(a, b))
}

/// Orders versions such as `0.1.0` and `0.10.0` by their numbers, the rest as text.
fn version_order(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |v: &str| -> Vec<Result<u64, String>> {
        v.split(['.', '-', '~', '+'])
            .map(|p| p.parse().map_err(|_| p.to_owned()))
            .collect()
    };
    parts(a).cmp(&parts(b))
}

/// The log to report a failed build with. DKMS keeps the log of a build that failed in its build
/// folder only until its next build of the module, for any kernel; the package's postinst keeps
/// a copy for each kernel it failed for. DKMS's while it is about this kernel (the last try),
/// else the copy, else DKMS's path all the same.
fn build_log(sysfs: &Sysfs, kernel: &str, dkms: &Dkms, version: &str) -> String {
    let kept = format!("{KEPT_LOGS}/{}{kernel}.log", dkms.kept_log);
    let dkms = format!("/var/lib/dkms/{}/{version}/build/make.log", dkms.package);
    // Its first line: "DKMS (dkms-3.2.2) make.log for NAME/VERSION for kernel KERNEL (ARCH)".
    let about_kernel = fs::File::open(sysfs.path(&dkms))
        .ok()
        .and_then(|file| BufReader::new(file).lines().next()?.ok())
        .is_some_and(|line| {
            let mut words = line.split_whitespace();
            words.any(|word| word == "kernel") && words.next() == Some(kernel)
        });
    if !about_kernel && sysfs.path(&kept).is_file() {
        kept
    } else {
        dkms
    }
}

/// The kernel's headers are installed: DKMS has what it needs to build for it (what DKMS itself
/// and the package's postinst look at).
fn has_headers(sysfs: &Sysfs, kernel: &str) -> bool {
    sysfs
        .path(&format!("/lib/modules/{kernel}/build/include"))
        .is_dir()
}

/// The package with the headers of that kernel. Arch Linux's kernels name their package in
/// `/lib/modules/<kernel>/pkgbase` (`linux`, `linux-lts`, …), whose headers are `<pkgbase>-headers`;
/// elsewhere (Ubuntu, Debian) the package is named after the kernel. Arch Linux removes the folder
/// of a kernel it upgrades: until the restart, the running kernel has none, and the kernels that
/// are installed name the package, when they all name the same one.
fn headers_package(sysfs: &Sysfs, kernel: &str) -> String {
    let pkgbase = if sysfs.path(&format!("/lib/modules/{kernel}")).is_dir() {
        pkgbase(sysfs, kernel)
    } else {
        let mut names: Vec<String> = fs::read_dir(sysfs.path("/lib/modules"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| pkgbase(sysfs, entry.file_name().to_str()?))
            .collect();
        names.sort_unstable();
        names.dedup();
        match <[String; 1]>::try_from(names) {
            Ok([name]) => Some(name),
            Err(_) => None,
        }
    };
    match pkgbase {
        Some(name) => format!("{name}-headers"),
        None => format!("linux-headers-{kernel}"),
    }
}

/// The package of that kernel, as Arch Linux writes it in `/lib/modules/<kernel>/pkgbase`; only
/// a plain package name, nothing that could make the command odd.
fn pkgbase(sysfs: &Sysfs, kernel: &str) -> Option<String> {
    fs::read_to_string(sysfs.path(&format!("/lib/modules/{kernel}/pkgbase")))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
        })
}

/// The firmware runs Secure Boot: the variable's data (after its 4 bytes of attributes) is 1.
fn secure_boot(sysfs: &Sysfs) -> bool {
    fs::read(sysfs.path(&format!("{EFIVARS}/{SECURE_BOOT}")))
        .is_ok_and(|bytes| bytes.len() == 5 && bytes[4] == 1)
}

/// shim has the certificate among the keys it enrolled: its list holds each one as it is (in an
/// EFI signature list, after a header and the owner's GUID).
fn enrolled(sysfs: &Sysfs, certificate: &[u8]) -> bool {
    if certificate.is_empty() {
        return false;
    }
    let Ok(entries) = fs::read_dir(sysfs.path(EFIVARS)) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        let is_list = name
            .to_str()
            .and_then(|n| n.strip_suffix(SHIM_GUID))
            .and_then(|n| n.strip_prefix("MokListRT"))
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
        is_list
            && fs::read(entry.path()).is_ok_and(|list| {
                list.windows(certificate.len())
                    .any(|part| part == certificate)
            })
    })
}

#[cfg(test)]
mod tests {
    use legion_control_core::fake::FakeLaptop;

    use super::*;

    const KERNEL: &str = "7.0.0-48-generic";

    fn write(laptop: &FakeLaptop, path: &str, bytes: &[u8]) {
        let path = laptop.sysfs().path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn efivar(laptop: &FakeLaptop, name: &str, data: &[u8]) {
        let mut bytes = vec![6, 0, 0, 0];
        bytes.extend_from_slice(data);
        write(laptop, &format!("{EFIVARS}/{name}"), &bytes);
    }

    /// The 82RG with the module's source in `/usr/src` and no build for its kernel.
    fn laptop() -> FakeLaptop {
        let laptop = FakeLaptop::new("82rg");
        assert_eq!(laptop.get("/proc/sys/kernel/osrelease").trim(), KERNEL);
        laptop.put(
            "/usr/src/legion-control-wmi-0.1.0/dkms.conf",
            "PACKAGE_NAME=x\n",
        );
        laptop.put(
            &format!("/lib/modules/{KERNEL}/modules.dep"),
            "kernel/drivers/platform/x86/wmi.ko.zst:\n",
        );
        laptop
    }

    fn build(laptop: &FakeLaptop) {
        laptop.put(
            &format!("/lib/modules/{KERNEL}/modules.dep"),
            "kernel/drivers/platform/x86/wmi.ko.zst:\n\
             updates/dkms/legion_control_wmi.ko.zst: kernel/drivers/platform/x86/wmi.ko.zst\n",
        );
    }

    #[test]
    fn says_what_keeps_the_module_away() {
        let laptop = laptop();
        let sysfs = laptop.sysfs();
        assert_eq!(
            NotLoaded::read(sysfs, &FULL),
            NotLoaded::NotBuilt {
                kernel: KERNEL.into(),
                package: format!("linux-headers-{KERNEL}"),
            }
        );
        // Arch Linux's kernel names its package.
        laptop.put(&format!("/lib/modules/{KERNEL}/pkgbase"), "linux-zen\n");
        assert_eq!(
            NotLoaded::read(sysfs, &FULL),
            NotLoaded::NotBuilt {
                kernel: KERNEL.into(),
                package: "linux-zen-headers".into(),
            }
        );
        // Nothing odd goes into the command.
        laptop.put(
            &format!("/lib/modules/{KERNEL}/pkgbase"),
            "linux; rm -rf /\n",
        );
        assert_eq!(
            NotLoaded::read(sysfs, &FULL),
            NotLoaded::NotBuilt {
                kernel: KERNEL.into(),
                package: format!("linux-headers-{KERNEL}"),
            }
        );
        laptop.remove(&format!("/lib/modules/{KERNEL}/pkgbase"));
        // Arch Linux upgraded the kernel and removed the running one's folder: the installed
        // kernel names the package, while they all name the same one.
        let saved = laptop.get(&format!("/lib/modules/{KERNEL}/modules.dep"));
        laptop.remove(&format!("/lib/modules/{KERNEL}"));
        laptop.put("/lib/modules/7.1.2-arch1-1/pkgbase", "linux\n");
        let not_built = |package: &str| NotLoaded::NotBuilt {
            kernel: KERNEL.into(),
            package: package.into(),
        };
        assert_eq!(NotLoaded::read(sysfs, &FULL), not_built("linux-headers"));
        laptop.put("/lib/modules/7.1.2-arch1-1.1/pkgbase", "linux\n");
        assert_eq!(NotLoaded::read(sysfs, &FULL), not_built("linux-headers"));
        laptop.put("/lib/modules/6.18.9-1-lts/pkgbase", "linux-lts\n");
        assert_eq!(
            NotLoaded::read(sysfs, &FULL),
            not_built(&format!("linux-headers-{KERNEL}"))
        );
        laptop.remove("/lib/modules/7.1.2-arch1-1");
        laptop.remove("/lib/modules/7.1.2-arch1-1.1");
        laptop.remove("/lib/modules/6.18.9-1-lts");
        laptop.put(&format!("/lib/modules/{KERNEL}/modules.dep"), &saved);
        // With the headers DKMS had what it needed: it failed.
        laptop.put(
            &format!("/lib/modules/{KERNEL}/build/include/linux/version.h"),
            "",
        );
        let dkms_log = "/var/lib/dkms/legion-control-wmi/0.1.0/build/make.log";
        let failed = |log: &str| NotLoaded::BuildFailed {
            kernel: KERNEL.into(),
            version: "0.1.0".into(),
            log: log.into(),
        };
        assert_eq!(NotLoaded::read(sysfs, &FULL), failed(dkms_log));
        // A later build for another kernel removed DKMS's log; the postinst kept a copy.
        let kept = format!("/var/log/legion-control/dkms-{KERNEL}.log");
        laptop.put(&kept, "DKMS make.log\n");
        assert_eq!(NotLoaded::read(sysfs, &FULL), failed(&kept));
        laptop.put(
            dkms_log,
            "DKMS (dkms-3.2.2) make.log for legion-control-wmi/0.1.0 for kernel 6.17.0-5-generic \
             (x86_64)\n",
        );
        assert_eq!(NotLoaded::read(sysfs, &FULL), failed(&kept));
        // DKMS's own is about this kernel: a try after the postinst's.
        laptop.put(
            dkms_log,
            &format!(
                "DKMS (dkms-3.2.2) make.log for legion-control-wmi/0.1.0 for kernel {KERNEL} \
                 (x86_64)\n"
            ),
        );
        assert_eq!(NotLoaded::read(sysfs, &FULL), failed(dkms_log));
        laptop.remove("/var/lib/dkms");
        laptop.remove("/var/log/legion-control");
        laptop.remove(&format!("/lib/modules/{KERNEL}/build"));
        laptop.remove("/usr/src/legion-control-wmi-0.1.0");
        assert_eq!(NotLoaded::read(sysfs, &FULL), NotLoaded::NotInstalled);

        build(&laptop);
        // Without Secure Boot (no EFI at all, or off) nothing else is in the way.
        assert_eq!(NotLoaded::read(sysfs, &FULL), NotLoaded::Installed);
        efivar(&laptop, SECURE_BOOT, &[0]);
        assert_eq!(NotLoaded::read(sysfs, &FULL), NotLoaded::Installed);

        efivar(&laptop, SECURE_BOOT, &[1]);
        assert_eq!(NotLoaded::read(sysfs, &FULL), NotLoaded::SecureBoot);
        let certificate = b"\x30\x82\x03\x9b DER of the DKMS key";
        write(&laptop, KEYS[1].0, certificate);
        assert_eq!(
            NotLoaded::read(sysfs, &FULL),
            NotLoaded::KeyNotEnrolled { command: KEYS[1].1 }
        );
        // Ubuntu's key comes first.
        write(&laptop, KEYS[0].0, certificate);
        assert_eq!(
            NotLoaded::read(sysfs, &FULL),
            NotLoaded::KeyNotEnrolled { command: KEYS[0].1 }
        );
        // Other keys enrolled, then ours in the list's continuation.
        efivar(
            &laptop,
            &format!("MokListRT{SHIM_GUID}"),
            b"\xa1\x59 another key",
        );
        efivar(&laptop, &format!("MokListXRT{SHIM_GUID}"), certificate);
        assert_eq!(
            NotLoaded::read(sysfs, &FULL),
            NotLoaded::KeyNotEnrolled { command: KEYS[0].1 }
        );
        efivar(&laptop, &format!("MokNew{SHIM_GUID}"), certificate);
        assert_eq!(NotLoaded::read(sysfs, &FULL), NotLoaded::KeyPending);
        laptop.remove(&format!("{EFIVARS}/MokNew{SHIM_GUID}"));
        let mut list = b"\xa1\x59 header and owner ".to_vec();
        list.extend_from_slice(certificate);
        efivar(&laptop, &format!("MokListRT1{SHIM_GUID}"), &list);
        assert_eq!(NotLoaded::read(sysfs, &FULL), NotLoaded::Installed);
    }

    #[test]
    fn names_the_version_of_the_source_dkms_has() {
        let laptop = laptop();
        laptop.put(
            &format!("/lib/modules/{KERNEL}/build/include/linux/version.h"),
            "",
        );
        let version = |laptop: &FakeLaptop| match NotLoaded::read(laptop.sysfs(), &FULL) {
            NotLoaded::BuildFailed { version, .. } => Some(version),
            _ => None,
        };
        assert_eq!(version(&laptop).as_deref(), Some("0.1.0"));
        // The highest of several; a folder without dkms.conf or with an odd name does not count.
        laptop.put("/usr/src/legion-control-wmi-0.10.0/dkms.conf", "");
        laptop.put("/usr/src/legion-control-wmi-0.9.1/dkms.conf", "");
        laptop.put("/usr/src/legion-control-wmi-1.0.0/README", "");
        laptop.put("/usr/src/legion-control-wmi-2 x;y/dkms.conf", "");
        laptop.put("/usr/src/legion-control-wmi-/dkms.conf", "");
        assert_eq!(version(&laptop).as_deref(), Some("0.10.0"));
    }

    #[test]
    fn finds_the_build_wherever_dkms_put_it() {
        for line in [
            "updates/dkms/legion_control_wmi.ko:",
            "updates/dkms/legion_control_wmi.ko.xz: kernel/wmi.ko.xz",
            "kernel/drivers/platform/x86/legion_control_wmi.ko.zst:",
        ] {
            let laptop = laptop();
            laptop.put(&format!("/lib/modules/{KERNEL}/modules.dep"), line);
            assert_eq!(
                NotLoaded::read(laptop.sysfs(), &FULL),
                NotLoaded::Installed,
                "{line}"
            );
        }
        // Another module whose name starts like ours, or ours for another kernel.
        let laptop = laptop();
        laptop.put(
            &format!("/lib/modules/{KERNEL}/modules.dep"),
            "updates/legion_control_wmi_extra.ko:\n",
        );
        laptop.put(
            "/lib/modules/6.19.0-1-generic/modules.dep",
            "updates/dkms/legion_control_wmi.ko:\n",
        );
        assert!(matches!(
            NotLoaded::read(laptop.sysfs(), &FULL),
            NotLoaded::NotBuilt { .. }
        ));
    }

    /// The sensors module is looked for by its own names: DKMS's package, the built file, the log
    /// the command `legion-control-sensors` keeps, and the command that loads it now, which has no
    /// service to start again. A build of one module is not taken for the other's.
    #[test]
    fn says_what_keeps_the_sensors_module_away() {
        let laptop = laptop();
        let sysfs = laptop.sysfs();
        let read = || NotLoaded::read(sysfs, &SENSORS);
        assert_eq!(read(), NotLoaded::NotInstalled);
        laptop.put(
            "/usr/src/legion-control-sensors-0.1.0/dkms.conf",
            "PACKAGE_NAME=x\n",
        );
        assert!(matches!(read(), NotLoaded::NotBuilt { .. }));
        fs::create_dir_all(sysfs.path(&format!("/lib/modules/{KERNEL}/build/include"))).unwrap();
        let kept = format!("/var/log/legion-control/dkms-sensors-{KERNEL}.log");
        for log in [
            "/var/lib/dkms/legion-control-sensors/0.1.0/build/make.log",
            kept.as_str(),
        ] {
            let failed = read();
            assert_eq!(
                failed,
                NotLoaded::BuildFailed {
                    kernel: KERNEL.into(),
                    version: "0.1.0".into(),
                    log: log.into(),
                }
            );
            let said = super::super::strings::module_not_loaded(Some(&failed), &SENSORS);
            assert!(
                said.contains(&format!(
                    "sudo dkms install legion-control-sensors/0.1.0 -k {KERNEL}"
                )),
                "{said}"
            );
            laptop.put(&kept, "failed\n");
        }
        // The full module's build is another file.
        build(&laptop);
        assert_eq!(NotLoaded::read(sysfs, &FULL), NotLoaded::Installed);
        assert!(matches!(read(), NotLoaded::BuildFailed { .. }));
        laptop.put(
            &format!("/lib/modules/{KERNEL}/modules.dep"),
            "updates/dkms/legion_control_sensors.ko.zst:\n",
        );
        assert_eq!(read(), NotLoaded::Installed);
        assert_eq!(
            super::super::strings::module_not_loaded(Some(&read()), &SENSORS),
            "Not loaded · it loads at the next start, or now with sudo modprobe \
             legion_control_sensors"
        );
        // Secure Boot, with a key that is not enrolled, then one that waits.
        efivar(&laptop, SECURE_BOOT, &[1]);
        write(&laptop, KEYS[0].0, b"certificate");
        assert_eq!(read(), NotLoaded::KeyNotEnrolled { command: KEYS[0].1 });
        efivar(&laptop, &format!("MokNew{SHIM_GUID}"), b"certificate");
        assert_eq!(read(), NotLoaded::KeyPending);
    }

    /// The command that turns the sensors module on looks for the same keys, in the same order, and
    /// says the same command for each.
    #[test]
    fn the_sensors_command_knows_the_same_keys() {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/sensors-module.sh");
        let script = fs::read_to_string(script).unwrap();
        let list = script
            .split_once("\nSENSORS_KEYS=(\n")
            .and_then(|(_, rest)| rest.split_once("\n)\n"))
            .unwrap()
            .0;
        let keys: Vec<(&str, &str)> = list
            .lines()
            .map(|line| {
                let line = line.trim().trim_matches('"');
                line.split_once('|').unwrap()
            })
            .collect();
        assert_eq!(keys, KEYS);
        assert!(script.contains(&format!("\nSENSORS_EFIVARS={EFIVARS}\n")));
        assert!(script.contains(SECURE_BOOT));
        assert!(script.contains(&format!(
            "\nSENSORS_SHIM={}\n",
            SHIM_GUID.trim_start_matches('-')
        )));
        // Where it keeps the log of a failed build.
        assert!(script.contains(&format!("\nSENSORS_LOG_DIR={KEPT_LOGS}\n")));
        assert!(script.contains(&format!("$SENSORS_LOG_DIR/{}$kernel.log", SENSORS.kept_log)));
        // What it calls the module.
        assert!(script.contains(&format!("\nSENSORS_DKMS={}\n", SENSORS.package)));
        assert!(script.contains(&format!("\nSENSORS_MODULE={}\n", SENSORS.module)));
    }
}
