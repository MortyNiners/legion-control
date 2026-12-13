//! Engaging the lock, checking it and renewing its lists. No failure leaves anything locked: the
//! caller reports plain Hybrid.
//!
//! The check asks the kernel whether this process (root, never exempt) could open each device file
//! of the GPU: yes before the lock, and refused with EPERM after it. It runs on every look, so a
//! lock that a kernel or driver update broke, or that something removed, is noticed and reported.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use legion_control_core::GpuAutoReason;
use legion_control_core::read::Sysfs;
use rustix::io::Errno;
use tracing::{info, warn};

use super::facts::{self, Gpu, Node, Numbers, Role};
use super::filter::{self, Blocked, Insn};
use super::holders::{self, Holder};

/// What the lock asks of the kernel (replaced in the tests, which never load a filter).
pub trait Kernel {
    /// Detaches the filter when dropped.
    type Link;
    fn attach(&self, program: &[Insn]) -> io::Result<Self::Link>;
    fn may_open(&self, node: &Node) -> Result<(), Errno>;
}

/// The running kernel.
pub struct Live;

impl Kernel for Live {
    type Link = filter::Link;

    fn attach(&self, program: &[Insn]) -> io::Result<Self::Link> {
        filter::attach(program, Path::new(filter::CGROUP_ROOT))
    }

    fn may_open(&self, node: &Node) -> Result<(), Errno> {
        facts::may_open(&node.path)
    }
}

/// The directories the lock looks at.
#[derive(Clone, Debug)]
pub struct Places {
    pub sysfs: Sysfs,
    pub proc: PathBuf,
    pub dev: PathBuf,
}

impl Places {
    pub fn live() -> Self {
        Self {
            sysfs: Sysfs::default(),
            proc: "/proc".into(),
            dev: "/dev".into(),
        }
    }
}

pub struct Lock<K: Kernel> {
    kernel: K,
    places: Places,
    engaged: Option<Engaged<K::Link>>,
}

struct Engaged<L> {
    _link: L,
    blocked: Blocked,
    /// The processes that may go on opening the GPU, with their start times: a new process that
    /// gets the ID of one that exited is not one of them.
    exempt: BTreeMap<u32, u64>,
}

impl<K: Kernel> Lock<K> {
    pub fn new(kernel: K, places: Places) -> Self {
        Self {
            kernel,
            places,
            engaged: None,
        }
    }

    pub fn is_engaged(&self) -> bool {
        self.engaged.is_some()
    }

    /// Closes the link; the kernel detaches the filter with it.
    pub fn release(&mut self) {
        self.engaged = None;
    }

    /// The numbers of the GPU as of now, or why it cannot be locked.
    pub fn numbers(&self) -> Result<Numbers, GpuAutoReason> {
        let gpu = Gpu::find(&self.places.sysfs).ok_or(GpuAutoReason::NoDriver)?;
        gpu.numbers(&self.places.sysfs)
    }

    /// Who has the GPU open right now.
    pub fn holders(&self, numbers: &Numbers) -> Vec<Holder> {
        holders::scan(&self.places.proc, numbers)
    }

    /// The GPU, if the desktop certainly runs on another one.
    fn lockable(&self) -> Result<Gpu, GpuAutoReason> {
        let gpu = Gpu::find(&self.places.sysfs).ok_or(GpuAutoReason::NoDriver)?;
        match gpu.role(&self.places.sysfs) {
            Role::Secondary => Ok(gpu),
            Role::Panel | Role::Unclear => Err(GpuAutoReason::DisplayOnDgpu),
        }
    }

    /// Engages the lock. Every process that has the GPU open keeps it, and so does `broker`
    /// (logind, which opens the card for the compositor; it can open nothing else of the GPU for
    /// anyone, and only for the session's one display server). Returns the holders.
    pub fn engage(&mut self, broker: Option<u32>) -> Result<Vec<Holder>, GpuAutoReason> {
        self.release();
        let gpu = self.lockable()?;
        let numbers = gpu.numbers(&self.places.sysfs)?;
        // Without the lock everything must be possible, or "refused" would prove nothing.
        for node in gpu.nodes(&self.places.dev, &numbers.blocked)? {
            match self.kernel.may_open(&node) {
                Ok(()) | Err(Errno::NOENT) => {}
                Err(err) => {
                    let path = node.path.display();
                    warn!("{path} cannot be opened even without the lock ({err}); not locking");
                    return Err(GpuAutoReason::Unverifiable);
                }
            }
        }
        // Twice: a program that opened the GPU between the first scan and the first filter would
        // otherwise be refused its next open in the middle of starting. Under the first filter
        // nobody new can get in, so the second scan is complete.
        let first = self.exemptions(&self.holders(&numbers), broker);
        let first_link = self.attach(&numbers.blocked, &first)?;
        let holders = self.holders(&numbers);
        let exempt = self.exemptions(&holders, broker);
        let link = self.attach(&numbers.blocked, &exempt)?;
        drop(first_link);
        self.engaged = Some(Engaged {
            _link: link,
            blocked: numbers.blocked,
            exempt,
        });
        self.verify(&gpu)?;
        info!(
            holders = ?holders.iter().map(|h| (h.pid, h.name.as_str())).collect::<Vec<_>>(),
            "the NVIDIA GPU is locked for new programs"
        );
        Ok(holders)
    }

    /// Checks the engaged lock. First brings it up to date: device numbers that appeared or moved,
    /// a screen that needs the GPU's sound or no longer does, processes that exited, another
    /// `broker`. The new filter is attached before the old one goes, so there is no gap. Returns
    /// the holders.
    pub fn check(&mut self, broker: Option<u32>) -> Result<Vec<Holder>, GpuAutoReason> {
        let result = self.renew_and_verify(broker);
        if result.is_err() {
            self.release();
        }
        result
    }

    fn renew_and_verify(&mut self, broker: Option<u32>) -> Result<Vec<Holder>, GpuAutoReason> {
        let gpu = Gpu::find(&self.places.sysfs).ok_or(GpuAutoReason::NoDriver)?;
        // The MUX stays put until a restart, so a built-in screen that merely reads disconnected
        // (a closed lid) changes nothing.
        if gpu.role(&self.places.sysfs) == Role::Panel {
            return Err(GpuAutoReason::DisplayOnDgpu);
        }
        let numbers = gpu.numbers(&self.places.sysfs)?;
        let engaged = self.engaged.as_ref().ok_or(GpuAutoReason::NotRefused)?;
        let proc = &self.places.proc;
        // Nobody joins but the broker: what appeared since is a new program.
        let mut exempt: BTreeMap<u32, u64> = engaged
            .exempt
            .iter()
            .map(|(&pid, &start)| (pid, start))
            .filter(|&(pid, start)| holders::start_of(proc, pid) == Some(start))
            .collect();
        exempt.extend(self.broker(broker));
        if exempt != engaged.exempt || numbers.blocked != engaged.blocked {
            let link = self.attach(&numbers.blocked, &exempt)?;
            // Replacing the old link drops it, after the new one is attached.
            self.engaged = Some(Engaged {
                _link: link,
                blocked: numbers.blocked.clone(),
                exempt,
            });
        }
        self.verify(&gpu)?;
        Ok(self.holders(&numbers))
    }

    /// Every device file of the GPU must be refused, by the filter (EPERM; a file mode would say
    /// EACCES).
    fn verify(&mut self, gpu: &Gpu) -> Result<(), GpuAutoReason> {
        let Some(engaged) = &self.engaged else {
            return Err(GpuAutoReason::NotRefused);
        };
        let checked = gpu
            .nodes(&self.places.dev, &engaged.blocked)
            .and_then(|nodes| {
                let open = nodes
                    .iter()
                    .map(|node| (node, self.kernel.may_open(node)))
                    .find(|(_, result)| !matches!(result, Err(Errno::PERM | Errno::NOENT)));
                match open {
                    None => Ok(()),
                    Some((node, result)) => {
                        warn!(
                            node = %node.path.display(),
                            ?result,
                            "a device file of the NVIDIA GPU is not refused"
                        );
                        Err(GpuAutoReason::NotRefused)
                    }
                }
            });
        if checked.is_err() {
            self.release();
        }
        checked
    }

    fn attach(
        &self,
        blocked: &Blocked,
        exempt: &BTreeMap<u32, u64>,
    ) -> Result<K::Link, GpuAutoReason> {
        let pids: BTreeSet<u32> = exempt.keys().copied().collect();
        filter::program(blocked, &pids)
            .and_then(|program| self.kernel.attach(&program))
            .map_err(|err| {
                warn!("the kernel does not take the device filter: {err}");
                GpuAutoReason::FilterRefused
            })
    }

    fn exemptions(&self, holders: &[Holder], broker: Option<u32>) -> BTreeMap<u32, u64> {
        holders
            .iter()
            .map(|holder| (holder.pid, holder.start))
            .chain(self.broker(broker))
            .collect()
    }

    fn broker(&self, pid: Option<u32>) -> Option<(u32, u64)> {
        let pid = pid.filter(|&pid| pid != std::process::id())?;
        Some((pid, holders::start_of(&self.places.proc, pid)?))
    }
}

#[cfg(test)]
pub mod testing {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::super::facts::testing::{DEVICES, GPU, Tree};
    use super::super::filter::interpreter::{DEV_CHAR, Open, READ, WRITE, allows};
    use super::super::holders::testing::Proc;
    use super::*;

    /// A kernel that keeps the attached filters and runs them, like the real one, for every check.
    #[derive(Clone, Default)]
    pub struct FakeKernel(Rc<RefCell<Inner>>);

    #[derive(Default)]
    struct Inner {
        attached: BTreeMap<usize, Vec<Insn>>,
        next: usize,
        /// `+n` and `-n` in the order it happened.
        log: Vec<String>,
        refuse_load: bool,
        /// Filters are taken but never run.
        ignore: bool,
        before: Option<Errno>,
    }

    pub struct FakeLink(usize, FakeKernel);

    impl Drop for FakeLink {
        fn drop(&mut self) {
            let mut inner = self.1.0.borrow_mut();
            inner.attached.remove(&self.0);
            inner.log.push(format!("-{}", self.0));
        }
    }

    impl FakeKernel {
        /// Attached (`+n`) and detached (`-n`) filters since the last call.
        pub fn log(&self) -> String {
            std::mem::take(&mut self.0.borrow_mut().log).join(" ")
        }

        pub fn attached(&self) -> usize {
            self.0.borrow().attached.len()
        }

        pub fn refuse_load(&self, refuse: bool) {
            self.0.borrow_mut().refuse_load = refuse;
        }

        /// As if the filters were detached behind the service's back.
        pub fn ignore_filters(&self, ignore: bool) {
            self.0.borrow_mut().ignore = ignore;
        }

        /// Something else already refuses every device.
        pub fn refuse_before(&self, errno: Option<Errno>) {
            self.0.borrow_mut().before = errno;
        }

        /// Whether `pid` could open the device now.
        pub fn lets(&self, pid: u32, device: (u32, u32)) -> bool {
            let inner = self.0.borrow();
            let open = Open {
                kind: DEV_CHAR,
                access: READ | WRITE,
                device,
                pid,
            };
            inner.ignore
                || inner
                    .attached
                    .values()
                    .all(|program| allows(program, open, &mut BTreeSet::new()))
        }
    }

    impl Kernel for FakeKernel {
        type Link = FakeLink;

        fn attach(&self, program: &[Insn]) -> io::Result<FakeLink> {
            let mut inner = self.0.borrow_mut();
            if inner.refuse_load {
                return Err(Errno::PERM.into());
            }
            inner.next += 1;
            let id = inner.next;
            inner.attached.insert(id, program.to_vec());
            inner.log.push(format!("+{id}"));
            Ok(FakeLink(id, self.clone()))
        }

        fn may_open(&self, node: &Node) -> Result<(), Errno> {
            if let Some(errno) = self.0.borrow().before {
                return Err(errno);
            }
            if self.lets(std::process::id(), node.device) {
                Ok(())
            } else {
                Err(Errno::PERM)
            }
        }
    }

    /// The fake laptop. The GPU's card node is 1:3 and its driver also has major 5 (/dev/tty and
    /// friends), so that the real /dev has device files to check. They are only listed.
    pub struct World {
        pub tree: Tree,
        pub proc: Proc,
        pub kernel: FakeKernel,
    }

    pub const CARD: (u32, u32) = (1, 3);
    pub const CARD_NODE: &str = "/dev/null";
    pub const SOUND: (u32, u32) = (1, 5);
    pub const SOUND_NODE: &str = "/dev/zero";
    pub const SHELL: u32 = 900;
    pub const LOGIND: u32 = 800;

    impl World {
        pub fn new() -> Self {
            let tree = Tree::new();
            tree.put("/proc/devices", &DEVICES.replace("  4 tty", "  5 nvidia-x"));
            tree.device(&format!("{GPU}/drm/card2"), "drm", "1:3");
            tree.device(
                &format!(
                    "{}/sound/card0/controlC0",
                    super::super::facts::testing::AUDIO
                ),
                "sound",
                "1:5",
            );
            let proc = Proc(tree.dir.path().join("proc"));
            proc.process(LOGIND, "systemd-logind", 0, &[]);
            proc.process(SHELL, "gnome-shell", 1000, &[CARD_NODE]);
            Self {
                tree,
                proc,
                kernel: FakeKernel::default(),
            }
        }

        pub fn places(&self) -> Places {
            Places {
                sysfs: self.tree.sysfs.clone(),
                proc: self.proc.0.clone(),
                dev: "/dev".into(),
            }
        }

        pub fn lock(&self) -> Lock<FakeKernel> {
            Lock::new(self.kernel.clone(), self.places())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::facts::testing::{DEVICES, GPU, HDMI, PANEL_DGPU, PANEL_IGPU};
    use super::testing::*;
    use super::*;

    const NEW: u32 = 5000;

    fn names(holders: &[Holder]) -> Vec<&str> {
        holders.iter().map(|h| h.name.as_str()).collect()
    }

    #[test]
    fn new_programs_are_refused_and_running_ones_are_not() {
        let w = World::new();
        w.proc.process(42, "blender", 1000, &[CARD_NODE]);
        let mut lock = w.lock();
        assert!(w.kernel.lets(NEW, CARD));
        let holders = lock.engage(Some(LOGIND)).unwrap();
        assert_eq!(names(&holders), ["blender", "gnome-shell"]);
        // Two filters, the first one gone once the second is there.
        assert_eq!(w.kernel.log(), "+1 +2 -1");
        for device in [CARD, SOUND, (195, 0), (5, 1)] {
            assert!(!w.kernel.lets(NEW, device), "{device:?}");
            for pid in [42, SHELL, LOGIND] {
                assert!(w.kernel.lets(pid, device), "{pid} {device:?}");
            }
        }
        for free in [(226, 1), (1, 9), (13, 78)] {
            assert!(w.kernel.lets(NEW, free), "{free:?}");
        }
        // Nothing changed: checked, not attached again.
        assert_eq!(lock.check(Some(LOGIND)).map(|h| h.len()), Ok(2));
        assert_eq!(w.kernel.log(), "");
        lock.release();
        assert_eq!(w.kernel.attached(), 0);
        assert!(w.kernel.lets(NEW, CARD));
    }

    #[test]
    fn dropping_the_lock_unlocks() {
        let w = World::new();
        let mut lock = w.lock();
        lock.engage(None).unwrap();
        assert_eq!(w.kernel.attached(), 1);
        drop(lock);
        assert_eq!(w.kernel.attached(), 0);
    }

    #[test]
    fn a_process_that_exits_loses_its_place_for_good() {
        let w = World::new();
        w.proc.process(42, "blender", 1000, &[CARD_NODE]);
        let mut lock = w.lock();
        lock.engage(Some(LOGIND)).unwrap();
        w.kernel.log();
        w.proc.exits(42);
        assert_eq!(names(&lock.check(Some(LOGIND)).unwrap()), ["gnome-shell"]);
        assert_eq!(
            w.kernel.log(),
            "+3 -2",
            "the new filter before the old one goes"
        );
        assert!(!w.kernel.lets(42, CARD));
        // Another program gets the compositor's ID: not the same process.
        w.proc.started(SHELL, "other", 99_999);
        lock.check(Some(LOGIND)).unwrap();
        assert!(!w.kernel.lets(SHELL, CARD));
        // A program that inherited an open descriptor shows up, but gets no exemption.
        w.proc.process(43, "child", 1000, &[CARD_NODE]);
        assert!(names(&lock.check(Some(LOGIND)).unwrap()).contains(&"child"));
        assert!(!w.kernel.lets(43, CARD));
        // logind restarted: the new one opens the card for the compositor.
        w.proc.exits(LOGIND);
        w.proc.process(801, "systemd-logind", 0, &[]);
        lock.check(Some(801)).unwrap();
        assert!(w.kernel.lets(801, CARD) && !w.kernel.lets(LOGIND, CARD));
        assert_eq!(w.kernel.attached(), 1);
    }

    #[test]
    fn a_new_device_number_is_covered_without_a_gap() {
        let w = World::new();
        let mut lock = w.lock();
        lock.engage(None).unwrap();
        w.kernel.log();
        assert!(w.kernel.lets(NEW, (1, 7)) && w.kernel.lets(NEW, (507, 0)));
        // A module of the driver was loaded, and a device appeared below the GPU.
        let devices = DEVICES.replace("  4 tty", "  5 nvidia-x\n507 nvidia-fs");
        w.tree.put("/proc/devices", &devices);
        w.tree
            .device(&format!("{GPU}/i2c-5/i2c-dev/i2c-5"), "i2c-dev", "1:7");
        lock.check(None).unwrap();
        assert_eq!(w.kernel.log(), "+3 -2");
        assert!(!w.kernel.lets(NEW, (1, 7)) && !w.kernel.lets(NEW, (507, 0)));
    }

    #[test]
    fn a_screen_on_the_gpu_keeps_its_sound() {
        let w = World::new();
        const SERVER: u32 = 700;
        // WirePlumber has the control device open all the time.
        w.proc.process(SERVER, "wireplumber", 1000, &[SOUND_NODE]);
        let refused = |pid| [CARD, (195, 0), (5, 1)].map(|d| !w.kernel.lets(pid, d));
        let mut lock = w.lock();
        lock.engage(None).unwrap();
        w.kernel.log();
        assert!(!w.kernel.lets(NEW, SOUND));
        // Connected while locked: new opens of the sound devices, and of nothing else.
        w.tree.connect(HDMI, true);
        assert_eq!(
            names(&lock.check(None).unwrap()),
            ["wireplumber", "gnome-shell"]
        );
        assert_eq!(w.kernel.log(), "+3 -2");
        assert!(w.kernel.lets(NEW, SOUND));
        assert_eq!(refused(NEW), [true; 3]);
        // Removed again.
        w.tree.connect(HDMI, false);
        lock.check(None).unwrap();
        assert_eq!(w.kernel.log(), "+4 -3");
        assert!(!w.kernel.lets(NEW, SOUND) && w.kernel.lets(SERVER, SOUND));

        // Connected before the lock: the sound server keeps its place for later all the same.
        w.tree.connect(HDMI, true);
        lock.engage(None).unwrap();
        assert!(w.kernel.lets(NEW, SOUND));
        assert_eq!(refused(NEW), [true; 3]);
        w.tree.connect(HDMI, false);
        lock.check(None).unwrap();
        assert!(!w.kernel.lets(NEW, SOUND) && w.kernel.lets(SERVER, SOUND));
    }

    #[test]
    fn the_gpu_the_desktop_runs_on_is_never_locked() {
        let w = World::new();
        let boot_vga = format!("{GPU}/boot_vga");
        // The firmware started on a monitor of the NVIDIA GPU: still Hybrid.
        w.tree.put(&boot_vga, "1");
        let mut lock = w.lock();
        lock.engage(None).unwrap();
        // The lid is closed, and the built-in screen reads disconnected.
        w.tree.connect(PANEL_IGPU, false);
        lock.check(None).unwrap();
        // It is on the NVIDIA GPU after all.
        w.tree.connect(PANEL_DGPU, true);
        let on_dgpu = Err(GpuAutoReason::DisplayOnDgpu);
        assert_eq!(lock.check(None).map(|_| ()), on_dgpu);
        assert_eq!(w.kernel.attached(), 0);
        assert_eq!(lock.engage(None).map(|_| ()), on_dgpu);
        // Nor without certainty.
        w.tree.connect(PANEL_DGPU, false);
        assert_eq!(lock.engage(None).map(|_| ()), on_dgpu);
        assert!(!lock.is_engaged());
        w.tree.connect(PANEL_IGPU, true);
        assert!(lock.engage(None).is_ok());
    }

    #[test]
    fn every_failure_leaves_nothing_locked() {
        let engage = |setup: &dyn Fn(&World)| {
            let w = World::new();
            setup(&w);
            let mut lock = w.lock();
            let result = lock.engage(None).map(|_| ());
            assert!(!lock.is_engaged());
            assert_eq!(w.kernel.attached(), 0);
            result.unwrap_err()
        };
        assert_eq!(
            engage(&|w| w.kernel.refuse_load(true)),
            GpuAutoReason::FilterRefused
        );
        assert_eq!(
            engage(&|w| w.kernel.ignore_filters(true)),
            GpuAutoReason::NotRefused
        );
        // systemd's own device filter on this unit would fake the check.
        for errno in [Errno::PERM, Errno::ACCESS] {
            assert_eq!(
                engage(&|w| w.kernel.refuse_before(Some(errno))),
                GpuAutoReason::Unverifiable
            );
        }
        assert_eq!(engage(&|w| w.tree.driver(None)), GpuAutoReason::NoDriver);
        assert_eq!(
            engage(&|w| w.tree.put("/proc/devices", "Character devices:")),
            GpuAutoReason::NoDeviceNumbers
        );

        let check = |setup: &dyn Fn(&World)| {
            let w = World::new();
            let mut lock = w.lock();
            lock.engage(None).unwrap();
            setup(&w);
            let result = lock.check(None).map(|_| ());
            assert!(!lock.is_engaged());
            assert_eq!(w.kernel.attached(), 0);
            result.unwrap_err()
        };
        assert_eq!(
            check(&|w| w.kernel.ignore_filters(true)),
            GpuAutoReason::NotRefused
        );
        // Refused for another reason than the filter: it may not be there.
        assert_eq!(
            check(&|w| w.kernel.refuse_before(Some(Errno::ACCESS))),
            GpuAutoReason::NotRefused
        );
        assert_eq!(
            check(&|w| {
                w.kernel.refuse_load(true);
                w.proc.exits(SHELL);
            }),
            GpuAutoReason::FilterRefused
        );
        assert_eq!(check(&|w| w.tree.driver(None)), GpuAutoReason::NoDriver);
    }
}
