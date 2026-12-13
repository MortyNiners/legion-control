//! The lock of Hybrid-Auto: a cgroup-v2 device filter on the root cgroup, the kernel interface
//! behind systemd's `DevicePolicy=`. The kernel runs it for every open of a device file, for root
//! and containers too, and a filter of a child cgroup cannot allow what it refuses.
//!
//! The program is generated from three lists: whole device majors, single device numbers, and the
//! processes that may go on opening them. It refuses to open a listed character device for reading
//! or writing, and allows everything else (creating device nodes included). Two bpf(2) calls load
//! and attach it; no map, BTF, compiler or library is involved.
//!
//! It is attached through a link that is never pinned: the lock lives exactly as long as the
//! [`Link`], so a process that exits for whatever reason leaves nothing locked.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::path::Path;

use tracing::warn;

/// Root of the unified cgroup hierarchy, where the filter is attached.
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// A jump reaches this many instructions at most (a signed 16-bit offset). No real list comes
/// close; a longer one is refused rather than cut.
const MAX_JUMP: usize = i16::MAX as usize;

// `struct bpf_cgroup_dev_ctx` (linux/bpf.h): three u32.
const CTX_ACCESS: i16 = 0;
const CTX_MAJOR: i16 = 4;
const CTX_MINOR: i16 = 8;
/// The low half of the first one is the device type, the high half the access bits.
const TYPE_MASK: i32 = 0xffff;
const DEV_CHAR: i32 = 2;
const ACC_READ: i32 = 2 << 16;
const ACC_WRITE: i32 = 4 << 16;

// Instruction codes (linux/bpf_common.h, linux/bpf.h).
const LDX_W: u8 = 0x61;
const MOV_REG: u8 = 0xbf;
const MOV_IMM: u8 = 0xb7;
const AND_IMM: u8 = 0x57;
const RSH_IMM: u8 = 0x77;
const JA: u8 = 0x05;
const JEQ_IMM: u8 = 0x15;
const JNE_IMM: u8 = 0x55;
const JSET_IMM: u8 = 0x45;
const CALL: u8 = 0x85;
const EXIT: u8 = 0x95;
/// Helper `bpf_get_current_pid_tgid`: the process ID is in the high half of its result.
const GET_CURRENT_PID_TGID: i32 = 14;

const R0: u8 = 0;
const R1: u8 = 1;
const R2: u8 = 2;
const R3: u8 = 3;
const R7: u8 = 7;
const R8: u8 = 8;

/// The device numbers the filter refuses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blocked {
    /// Every device of these majors.
    pub majors: BTreeSet<u32>,
    /// Single devices (major, minor) of other majors.
    pub devices: BTreeSet<(u32, u32)>,
}

impl Blocked {
    pub fn contains(&self, (major, minor): (u32, u32)) -> bool {
        self.majors.contains(&major) || self.devices.contains(&(major, minor))
    }

    pub fn is_empty(&self) -> bool {
        self.majors.is_empty() && self.devices.is_empty()
    }
}

/// `struct bpf_insn`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub code: u8,
    /// Source register in the high half, destination in the low one.
    pub regs: u8,
    pub off: i16,
    pub imm: i32,
}

impl Insn {
    const fn new(code: u8, dst: u8, src: u8, off: i16, imm: i32) -> Self {
        Self {
            code,
            regs: src << 4 | dst,
            off,
            imm,
        }
    }
}

/// Where a jump goes; filled in once every part has its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Label {
    /// The device number is on the list: is the process exempt?
    Listed,
    Allow,
}

#[derive(Default)]
struct Assembler {
    code: Vec<Insn>,
    jumps: Vec<(usize, Label)>,
    labels: Vec<(Label, usize)>,
}

impl Assembler {
    fn push(&mut self, insn: Insn) {
        self.code.push(insn);
    }

    /// A jump to `to` if `reg` compares to `value` as `code` says (`JA`: always).
    fn jump(&mut self, code: u8, reg: u8, value: i32, to: Label) {
        self.jumps.push((self.code.len(), to));
        self.push(Insn::new(code, reg, 0, 0, value));
    }

    fn place(&mut self, label: Label) {
        self.labels.push((label, self.code.len()));
    }

    fn finish(mut self) -> io::Result<Vec<Insn>> {
        for (at, to) in self.jumps {
            let target = self.labels.iter().find(|(label, _)| *label == to);
            // Every jump is forward, so the kernel sees no loop.
            let distance = target
                .and_then(|(_, target)| target.checked_sub(at + 1))
                .filter(|&distance| distance <= MAX_JUMP)
                .ok_or_else(|| io::Error::other("the device filter would be too long"))?;
            self.code[at].off = distance as i16;
        }
        Ok(self.code)
    }
}

/// The filter that refuses `blocked` to every process but `exempt` (thread group IDs, as /proc
/// names them). An error for an empty list, which would be a lock in name only, or one too long.
pub fn program(blocked: &Blocked, exempt: &BTreeSet<u32>) -> io::Result<Vec<Insn>> {
    if blocked.is_empty() {
        return Err(io::Error::other("no device to refuse"));
    }
    let imm = |value: u32| {
        // A larger one would be compared sign-extended; the kernel has no such number.
        i32::try_from(value).map_err(|_| io::Error::other("a number out of range"))
    };
    let mut asm = Assembler::default();
    asm.push(Insn::new(LDX_W, R2, R1, CTX_ACCESS, 0));
    asm.push(Insn::new(LDX_W, R7, R1, CTX_MAJOR, 0));
    asm.push(Insn::new(LDX_W, R8, R1, CTX_MINOR, 0));
    asm.push(Insn::new(MOV_REG, R3, R2, 0, 0));
    asm.push(Insn::new(AND_IMM, R3, 0, 0, TYPE_MASK));
    asm.jump(JNE_IMM, R3, DEV_CHAR, Label::Allow);
    // Reading or writing is asked for: skip the jump away.
    asm.push(Insn::new(JSET_IMM, R2, 0, 1, ACC_READ | ACC_WRITE));
    asm.jump(JA, 0, 0, Label::Allow);

    for &major in &blocked.majors {
        asm.jump(JEQ_IMM, R7, imm(major)?, Label::Listed);
    }
    for &(major, minor) in &blocked.devices {
        asm.push(Insn::new(JNE_IMM, R7, 0, 1, imm(major)?));
        asm.jump(JEQ_IMM, R8, imm(minor)?, Label::Listed);
    }
    asm.jump(JA, 0, 0, Label::Allow);

    asm.place(Label::Listed);
    asm.push(Insn::new(CALL, 0, 0, 0, GET_CURRENT_PID_TGID));
    asm.push(Insn::new(RSH_IMM, R0, 0, 0, 32));
    for &pid in exempt {
        asm.jump(JEQ_IMM, R0, imm(pid)?, Label::Allow);
    }
    asm.push(Insn::new(MOV_IMM, R0, 0, 0, 0));
    asm.push(Insn::new(EXIT, 0, 0, 0, 0));

    asm.place(Label::Allow);
    asm.push(Insn::new(MOV_IMM, R0, 0, 0, 1));
    asm.push(Insn::new(EXIT, 0, 0, 0, 0));
    asm.finish()
}

/// An attached filter. Dropping it detaches the filter: the kernel removes an unpinned link with
/// its last descriptor, also when the process dies.
#[derive(Debug)]
pub struct Link {
    _fd: OwnedFd,
}

const BPF_PROG_LOAD: libc::c_int = 5;
const BPF_LINK_CREATE: libc::c_int = 28;
const BPF_PROG_TYPE_CGROUP_DEVICE: u32 = 15;
const BPF_CGROUP_DEVICE: u32 = 6;
/// Shown by `bpftool prog` and `bpftool cgroup`.
const PROGRAM_NAME: [u8; 16] = *b"legion_gpu_auto\0";
const LICENSE: &std::ffi::CStr = c"GPL";
/// Enough for the last lines of the verifier, which say what it refused.
const LOG_BYTES: usize = 64 * 1024;

/// The part of `union bpf_attr` for `BPF_PROG_LOAD` that is used; the kernel takes the rest as 0.
#[repr(C)]
struct ProgLoad {
    prog_type: u32,
    insn_cnt: u32,
    insns: u64,
    license: u64,
    log_level: u32,
    log_size: u32,
    log_buf: u64,
    kern_version: u32,
    prog_flags: u32,
    prog_name: [u8; 16],
}

/// The same for `BPF_LINK_CREATE`.
#[repr(C)]
struct LinkCreate {
    prog_fd: u32,
    target_fd: u32,
    attach_type: u32,
    flags: u32,
}

/// Loads `program` and attaches it to the cgroup directory `cgroup`.
pub fn attach(program: &[Insn], cgroup: &Path) -> io::Result<Link> {
    let loaded = match load(program, None) {
        Ok(fd) => fd,
        Err(err) => {
            // Once more only for the reason: with a log a load can fail for the log's own sake.
            let mut log = vec![0u8; LOG_BYTES];
            if load(program, Some(&mut log)).is_err() {
                let text = String::from_utf8_lossy(&log);
                let text = text.trim_end_matches('\0').trim_end();
                let tail: Vec<&str> = text.lines().rev().take(5).collect();
                for line in tail.iter().rev() {
                    warn!("kernel verifier: {line}");
                }
            }
            return Err(err);
        }
    };
    let cgroup = File::open(cgroup)?;
    let mut attr = LinkCreate {
        prog_fd: loaded.as_raw_fd() as u32,
        target_fd: cgroup.as_raw_fd() as u32,
        attach_type: BPF_CGROUP_DEVICE,
        flags: 0,
    };
    // The link keeps the program loaded; its own descriptor can go.
    Ok(Link {
        _fd: bpf(BPF_LINK_CREATE, &mut attr)?,
    })
}

fn load(program: &[Insn], log: Option<&mut Vec<u8>>) -> io::Result<OwnedFd> {
    let (log_level, log_size, log_buf) = match log {
        Some(log) => (1, log.len() as u32, log.as_mut_ptr() as u64),
        None => (0, 0, 0),
    };
    let mut attr = ProgLoad {
        prog_type: BPF_PROG_TYPE_CGROUP_DEVICE,
        insn_cnt: u32::try_from(program.len()).map_err(io::Error::other)?,
        insns: program.as_ptr() as u64,
        license: LICENSE.as_ptr() as u64,
        log_level,
        log_size,
        log_buf,
        kern_version: 0,
        prog_flags: 0,
        prog_name: PROGRAM_NAME,
    };
    bpf(BPF_PROG_LOAD, &mut attr)
}

/// bpf(2) for a command that returns a descriptor (close-on-exec, the kernel's default for bpf).
fn bpf<T>(command: libc::c_int, attr: &mut T) -> io::Result<OwnedFd> {
    // SAFETY: `attr` is a live, fully initialised prefix of `union bpf_attr` of the given size.
    // The buffers it points to (instructions, license, log) outlive the call, and the kernel
    // writes only the log, within the size given.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            command,
            std::ptr::from_mut(attr),
            size_of::<T>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = i32::try_from(fd).map_err(io::Error::other)?;
    // SAFETY: the kernel just returned this new descriptor and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Runs a generated program without the kernel.
#[cfg(test)]
pub mod interpreter {
    use super::*;

    pub const DEV_BLOCK: u32 = 1;
    pub const DEV_CHAR: u32 = super::DEV_CHAR as u32;
    pub const MKNOD: u32 = 1;
    pub const READ: u32 = 2;
    pub const WRITE: u32 = 4;

    /// One open, as the kernel describes it to the filter.
    #[derive(Clone, Copy, Debug)]
    pub struct Open {
        pub kind: u32,
        pub access: u32,
        pub device: (u32, u32),
        pub pid: u32,
    }

    /// True if the program allows `open`. `visited` collects the instructions that ran. Panics on
    /// what the kernel's verifier refuses: an unknown instruction, a register read before it is
    /// set (or after a call clobbered it), a jump backwards or out of the program, an exit without
    /// a result.
    pub fn allows(program: &[Insn], open: Open, visited: &mut BTreeSet<usize>) -> bool {
        const CONTEXT: u64 = 0x1000;
        let context = [open.access << 16 | open.kind, open.device.0, open.device.1];
        let mut regs: [Option<u64>; 11] = [None; 11];
        regs[1] = Some(CONTEXT);
        let mut at = 0;
        loop {
            let insn = program[at];
            visited.insert(at);
            let (dst, src) = (usize::from(insn.regs & 0xf), usize::from(insn.regs >> 4));
            let imm = i64::from(insn.imm) as u64;
            at += 1;
            let mut jump = |taken: bool| {
                if taken {
                    assert!(insn.off >= 0, "a jump backwards");
                    at += insn.off as usize;
                }
            };
            match insn.code {
                LDX_W => {
                    assert_eq!(regs[src], Some(CONTEXT), "only the context can be read");
                    assert!(insn.off % 4 == 0);
                    regs[dst] = Some(context[insn.off as usize / 4].into());
                }
                MOV_REG => regs[dst] = Some(regs[src].expect("an unset register")),
                MOV_IMM => regs[dst] = Some(imm),
                AND_IMM => regs[dst] = Some(regs[dst].expect("an unset register") & imm),
                RSH_IMM => regs[dst] = Some(regs[dst].expect("an unset register") >> imm),
                JA => jump(true),
                JEQ_IMM => jump(regs[dst].expect("an unset register") == imm),
                JNE_IMM => jump(regs[dst].expect("an unset register") != imm),
                JSET_IMM => jump(regs[dst].expect("an unset register") & imm != 0),
                CALL => {
                    assert_eq!(insn.imm, GET_CURRENT_PID_TGID);
                    regs[1..=5].fill(None);
                    // The thread ID in the low half differs from the process ID.
                    regs[0] = Some(u64::from(open.pid) << 32 | u64::from(open.pid + 7));
                }
                EXIT => {
                    return match regs[0].expect("exit without a result") {
                        0 => false,
                        1 => true,
                        other => panic!("the kernel takes only 0 and 1, not {other}"),
                    };
                }
                other => panic!("unknown instruction {other:#x}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::interpreter::{DEV_BLOCK, DEV_CHAR, MKNOD, Open, READ, WRITE, allows};
    use super::*;

    /// The rule the generated code must follow, stated plainly.
    fn rule(blocked: &Blocked, exempt: &BTreeSet<u32>, open: Open) -> bool {
        let wanted = open.kind == DEV_CHAR && open.access & (READ | WRITE) != 0;
        !(wanted && blocked.contains(open.device) && !exempt.contains(&open.pid))
    }

    /// A small repeatable generator (xorshift), so a failure can be reproduced.
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as u32 % n
        }

        fn set(&mut self, at_most: u32, below: u32) -> BTreeSet<u32> {
            (0..self.below(at_most + 1))
                .map(|_| self.below(below))
                .collect()
        }
    }

    /// Compares the program with the rule for every kind of open near the lists, and checks that
    /// every instruction can run.
    fn compare(blocked: &Blocked, exempt: &BTreeSet<u32>) -> usize {
        let code = program(blocked, exempt).unwrap();
        let mut visited = BTreeSet::new();
        // Every listed number, its neighbours, and numbers that must stay free.
        let mut devices = BTreeSet::from([(226, 1), (226, 128), (1, 3), (0, 0), (4095, 0xf_ffff)]);
        for &major in &blocked.majors {
            devices.extend([(major, 0), (major, 255), (major + 1, 0)]);
        }
        for &(major, minor) in &blocked.devices {
            devices.extend([
                (major, minor),
                (major, minor + 1),
                (major + 1, minor),
                // Crosswise: a pair is not two independent lists.
                (minor, major),
            ]);
        }
        let mut pids = BTreeSet::from([1, 4_194_303]);
        pids.extend(exempt.iter().flat_map(|&pid| [pid, pid + 1]));
        let mut cases = 0;
        for &device in &devices {
            for &pid in &pids {
                for kind in [DEV_BLOCK, DEV_CHAR] {
                    for access in 0..8 {
                        assert_eq!(MKNOD | READ | WRITE, 7);
                        let open = Open {
                            kind,
                            access,
                            device,
                            pid,
                        };
                        let allowed = allows(&code, open, &mut visited);
                        assert_eq!(
                            allowed,
                            rule(blocked, exempt, open),
                            "{open:?} {blocked:?} {exempt:?}"
                        );
                        cases += 1;
                    }
                }
            }
        }
        assert_eq!(
            visited.len(),
            code.len(),
            "an instruction that never runs: {blocked:?} {exempt:?}"
        );
        cases
    }

    #[test]
    fn the_filter_of_the_reference_laptop() {
        // The numbers of one Hybrid boot of the 82RG; the AMD GPU is 226:1 and 226:128.
        let blocked = Blocked {
            majors: BTreeSet::from([195, 506, 508, 509, 510, 511]),
            devices: [(226, 2), (226, 129)]
                .into_iter()
                .chain((4..=8).map(|minor| (89, minor)))
                .chain((5..=10).map(|minor| (116, minor)))
                .collect(),
        };
        let exempt = BTreeSet::from([1740, 1795, 5992, 6488, 6957]);
        assert!(compare(&blocked, &exempt) > 1000);

        let code = program(&blocked, &exempt).unwrap();
        let allowed = |device, pid| {
            let open = Open {
                kind: DEV_CHAR,
                access: READ | WRITE,
                device,
                pid,
            };
            allows(&code, open, &mut BTreeSet::new())
        };
        for node in [(195, 0), (195, 255), (506, 0), (226, 2), (226, 129)] {
            assert!(!allowed(node, 4242), "{node:?}");
            assert!(allowed(node, 6488), "the compositor had it open: {node:?}");
        }
        for node in [(226, 1), (226, 128), (1, 3), (116, 11), (89, 3)] {
            assert!(allowed(node, 4242), "{node:?}");
        }
    }

    #[test]
    fn the_filter_follows_the_rule_for_any_lists() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let mut cases = 0;
        for _ in 0..80 {
            let majors = random.set(8, 512);
            let devices = (0..random.below(16))
                .map(|_| (random.below(512), random.below(256)))
                // As discovery does: a number of a listed major would be unreachable code.
                .filter(|(major, _)| !majors.contains(major))
                .collect();
            let blocked = Blocked { majors, devices };
            let exempt = random.set(12, 4_194_303);
            if blocked.is_empty() {
                assert!(program(&blocked, &exempt).is_err());
                continue;
            }
            cases += compare(&blocked, &exempt);
        }
        assert!(cases > 100_000, "{cases}");
    }

    #[test]
    fn lists_that_cannot_be_a_lock_are_refused() {
        let one = Blocked {
            majors: BTreeSet::from([195]),
            devices: BTreeSet::new(),
        };
        assert!(program(&Blocked::default(), &BTreeSet::new()).is_err());
        assert!(program(&one, &BTreeSet::new()).is_ok());
        // As many processes as a jump can pass, then one more.
        let many = |n: u32| (1..=n).collect::<BTreeSet<u32>>();
        let most = MAX_JUMP as u32 - 2;
        assert!(program(&one, &many(1000)).is_ok());
        let code = program(&one, &many(most - 8));
        assert!(code.is_ok(), "{code:?}");
        assert!(program(&one, &many(most + 8)).is_err());
        assert!(program(&one, &BTreeSet::from([u32::MAX])).is_err());
    }

    /// The kernel reads these by offset.
    #[test]
    fn kernel_structures_have_the_kernel_layout() {
        use std::mem::offset_of;
        assert_eq!(size_of::<Insn>(), 8);
        assert_eq!(size_of::<LinkCreate>(), 16);
        assert_eq!(size_of::<ProgLoad>(), 64);
        for (offset, expected) in [
            (offset_of!(ProgLoad, insns), 8),
            (offset_of!(ProgLoad, license), 16),
            (offset_of!(ProgLoad, log_level), 24),
            (offset_of!(ProgLoad, log_size), 28),
            (offset_of!(ProgLoad, log_buf), 32),
            (offset_of!(ProgLoad, prog_name), 48),
        ] {
            assert_eq!(offset, expected);
        }
        let insn = Insn::new(LDX_W, R7, R1, CTX_MAJOR, 0);
        assert_eq!(insn.regs, 0x17, "source high, destination low");
        assert!(PROGRAM_NAME.ends_with(b"\0"));
    }
}
