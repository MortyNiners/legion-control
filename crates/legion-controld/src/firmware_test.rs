//! GetFirmwareTest: the firmware test of the core ([`legion_control_core::fwtest`]), run by the
//! service because only root can read the DSDT and SSDTs.
//!
//! * It runs on the first call only, never at start-up, and once in the service's lifetime: every
//!   later call gets the same answer. Calls that arrive while it runs wait for it, so it never
//!   runs twice, and asking again and again costs nothing. A first call that is dropped while
//!   the test runs does not stop it: the test still ends and keeps its answer for the next call.
//! * It reads the tables, the kernel's WMI devices and the machine type, and nothing else. It calls
//!   no firmware function, writes nothing and never takes the hardware lock, so no setter or
//!   state read waits for it.
//! * It runs on the blocking pool. A panic of the analysis is caught there: the answer is then
//!   that every function is unreadable, and the service goes on. An analysis that runs out of its
//!   budget says the same by itself.
//! * The sandbox needs nothing new: the unit keeps all of /sys readable, and root reads the 0400
//!   tables through their owner bit, with no capability.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Instant;

use legion_control_core::fwtest;
use legion_control_core::read::Sysfs;
use legion_control_core::{FirmwareTest, Incomplete, Verdict};
use tracing::{info, warn};
use zruntime::lock::Mutex as AsyncMutex;

/// The analysis the cache runs: [`fwtest::run`], or a stand-in in the tests.
type Analysis = Arc<dyn Fn(&Sysfs) -> FirmwareTest + Send + Sync>;

/// The answer of GetFirmwareTest, made once.
pub struct FirmwareTestCache {
    /// The JSON once it is made. Held while it is made, so calls at the same time share one run.
    answer: Arc<AsyncMutex<Option<Arc<str>>>>,
    analysis: Analysis,
}

impl FirmwareTestCache {
    /// Runs nothing yet.
    pub fn new() -> Self {
        Self::with(Arc::new(fwtest::run))
    }

    fn with(analysis: Analysis) -> Self {
        Self {
            answer: Arc::new(AsyncMutex::new(None)),
            analysis,
        }
    }

    /// The JSON of the test of `sysfs`, made on the first call.
    pub async fn get(&self, sysfs: &Sysfs) -> Result<Arc<str>, serde_json::Error> {
        let mut answer = self.answer.lock_arc().await;
        if let Some(json) = answer.as_ref() {
            return Ok(json.clone());
        }
        let (sysfs, analysis) = (sysfs.clone(), self.analysis.clone());
        // The lock goes to the pool with the work. The pool runs work to its end even when this
        // call is dropped, so the lock is held until the answer is kept, and no later call can
        // start a second run meanwhile.
        zruntime::unblock(move || {
            let json: Arc<str> = serde_json::to_string(&test(&sysfs, &*analysis))?.into();
            *answer = Some(json.clone());
            Ok(json)
        })
        .await
    }
}

/// Runs the analysis, and logs one line of what it found.
fn test(sysfs: &Sysfs, analysis: &(dyn Fn(&Sysfs) -> FirmwareTest + Send + Sync)) -> FirmwareTest {
    let started = Instant::now();
    let Ok(test) = catch_unwind(AssertUnwindSafe(|| analysis(sysfs))) else {
        warn!("the firmware test stopped on a bug of its own: every function is unreadable");
        return fwtest::failed();
    };
    let ms = started.elapsed().as_millis();
    let count = |verdict: Verdict| {
        test.functions
            .iter()
            .filter(|f| f.verdict == verdict)
            .count()
    };
    let too_complex = test.keys.iter().any(|key| {
        key.verdict == Verdict::Unreadable && key.reason == Some(Incomplete::TooComplex)
    });
    if too_complex {
        warn!(
            tables = test.tables.count,
            ms, "the firmware test reached a limit of its analysis: every function is unreadable"
        );
    } else {
        info!(
            tables = test.tables.count,
            unreadable_tables = test.tables.unreadable,
            recognised = count(Verdict::Recognised),
            avoided = count(Verdict::KnownAvoid),
            similar = count(Verdict::Similar),
            different = count(Verdict::Different),
            missing = count(Verdict::Missing),
            unparsed = count(Verdict::Unparsed),
            ambiguous = count(Verdict::Ambiguous),
            unreadable = count(Verdict::Unreadable),
            ms,
            "firmware test done (functions by verdict)"
        );
    }
    test
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setter::written;
    use legion_control_core::aml::Limits;
    use legion_control_core::fake::{FakeLaptop, Model, Shape, SyntheticFirmware};
    use legion_control_core::fwtest::sources;
    use legion_control_core::fwtest::wmi_map::LiveMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime};

    fn answer(cache: &FirmwareTestCache, sysfs: &Sysfs) -> Arc<str> {
        zruntime::block_on(cache.get(sysfs)).unwrap()
    }

    fn parsed(json: &str) -> FirmwareTest {
        serde_json::from_str(json).unwrap()
    }

    fn with_firmware(model: &str, shape: Shape) -> FakeLaptop {
        let laptop = FakeLaptop::new(model);
        SyntheticFirmware::new(shape).install(&laptop);
        laptop
    }

    /// Every entry below `dir`, links not followed: its kind, size, time and content.
    fn tree(dir: &Path) -> Vec<(PathBuf, String, Option<SystemTime>, Vec<u8>)> {
        let mut found = Vec::new();
        let Ok(entries) = fs::read_dir(dir) else {
            return found;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let kind = meta.file_type();
            let content = if kind.is_file() {
                fs::read(&path).unwrap_or_default()
            } else if kind.is_symlink() {
                fs::read_link(&path)
                    .unwrap()
                    .into_os_string()
                    .into_encoded_bytes()
            } else {
                Vec::new()
            };
            let what = format!("{kind:?} {:o} {}", meta_mode(&meta), meta.len());
            found.push((path.clone(), what, meta.modified().ok(), content));
            if kind.is_dir() {
                found.extend(tree(&path));
            }
        }
        found.sort();
        found
    }

    fn meta_mode(meta: &fs::Metadata) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode()
    }

    /// The analysis, which also keeps every path it opened and every write its thread tried.
    fn recording(
        opened: Arc<Mutex<Vec<PathBuf>>>,
        writes: Arc<Mutex<Vec<(PathBuf, String)>>>,
        calls: Arc<AtomicUsize>,
    ) -> Analysis {
        Arc::new(move |sysfs: &Sysfs| {
            // A thread of the pool may have run other work before.
            written::take();
            calls.fetch_add(1, Ordering::SeqCst);
            let (test, paths) = fwtest::run_recorded(sysfs);
            opened.lock().unwrap().extend(paths);
            writes.lock().unwrap().extend(written::take());
            test
        })
    }

    /// A path the firmware test may open: `DSDT`, `SSDTn` or a lone `SSDT` in the tables' folder,
    /// `SSDTn` or a lone `SSDT` in `dynamic/`. Written out here, apart from the code it checks:
    /// n is 1 to 3 digits with no leading zero.
    fn allowed(sysfs: &Sysfs, path: &Path) -> bool {
        let tables = sysfs.path("/sys/firmware/acpi/tables");
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let ssdt = match name.strip_prefix("SSDT") {
            // The kernel gives no number to an SSDT that is the only one.
            Some("") => true,
            Some(n) => {
                (1..=3).contains(&n.len())
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && !n.starts_with('0')
            }
            None => false,
        };
        match path.parent() {
            Some(parent) if parent == tables => name == "DSDT" || ssdt,
            Some(parent) if parent == tables.join("dynamic") => ssdt,
            _ => false,
        }
    }

    /// Runs the test of `laptop` once through a fresh cache, and checks that it wrote nothing:
    /// no attribute, and no file of the tree changed in content, size, mode or time. Gives the
    /// answer and the paths of the tables it opened, each of them checked against [`allowed`].
    fn run_checked(laptop: &FakeLaptop, what: &str) -> (FirmwareTest, Vec<PathBuf>) {
        let before = tree(laptop.root());
        let opened = Arc::new(Mutex::new(Vec::new()));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let cache =
            FirmwareTestCache::with(recording(opened.clone(), writes.clone(), calls.clone()));
        written::take();
        let json = answer(&cache, laptop.sysfs());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{what}");
        assert_eq!(written::take(), [], "{what}");
        assert_eq!(*writes.lock().unwrap(), [], "{what}");
        assert!(tree(laptop.root()) == before, "{what}: the tree changed");
        let opened = opened.lock().unwrap().clone();
        for path in &opened {
            assert!(allowed(laptop.sysfs(), path), "{what}: {path:?}");
        }
        (parsed(&json), opened)
    }

    /// On every fake laptop, as it is and with each synthetic firmware: the test writes nothing
    /// (no attribute, and no file of the tree changes in content, size, mode or time), and the
    /// only tables it opens are the DSDT and the SSDTs. Besides the tables, the WMI map reads the
    /// kernel's WMI device attributes, which anyone may read; those reads are not recorded here.
    #[test]
    fn firmware_test_writes_nothing() {
        let mut runs = 0;
        let mut with_tables = 0;
        for model in Model::names() {
            for shape in [None, Some(Shape::G0), Some(Shape::G1), Some(Shape::G2)] {
                let laptop = FakeLaptop::new(&model);
                if let Some(shape) = shape {
                    SyntheticFirmware::new(shape).install(&laptop);
                }
                let what = format!("{model} {shape:?}");
                let (test, opened) = run_checked(&laptop, &what);
                if shape.is_some() {
                    assert!(!opened.is_empty(), "{what}");
                    assert!(test.tables.count >= 1, "{what}");
                    with_tables += 1;
                } else {
                    // No tables in the model: nothing to read, and nothing to say.
                    assert!(
                        test.keys.iter().all(|k| k.verdict == Verdict::Unreadable),
                        "{what}"
                    );
                }
                runs += 1;
            }
        }
        assert!(runs >= 88 && with_tables >= 66, "{runs} {with_tables}");
    }

    /// Next to the tables it reads, files it must never open: other tables (some of them holding
    /// a valid DSDT), names close to an SSDT's, a link named like one, and the same in `dynamic/`.
    /// None of them is opened, and the tree stays as it was.
    #[test]
    fn firmware_test_never_opens_other_tables() {
        let laptop = with_firmware("83f5-linux-7.2", Shape::G1);
        let tables = laptop.sysfs().path("/sys/firmware/acpi/tables");
        let dsdt = fs::read(tables.join("DSDT")).unwrap();
        let decoys = [
            "MSDM",
            "SLIC",
            "$H2O",
            "FACP",
            "DSDT.bak",
            "SSDT01",
            "SSDT1000",
            "SSDTx",
            "data/BERT",
            "dynamic/MSDM",
            "dynamic/DSDT",
            "dynamic/SSDT01",
        ];
        for name in decoys {
            laptop.put_bytes(&format!("/sys/firmware/acpi/tables/{name}"), &dsdt);
        }
        std::os::unix::fs::symlink("MSDM", tables.join("SSDT9")).unwrap();
        std::os::unix::fs::symlink("../MSDM", tables.join("dynamic/SSDT3")).unwrap();
        let (test, opened) = run_checked(&laptop, "decoys");
        assert!(!opened.is_empty());
        assert!(test.tables.count >= 1);
        for name in decoys.iter().chain(&["SSDT9", "dynamic/SSDT3"]) {
            assert!(!opened.contains(&tables.join(name)), "{name}: {opened:?}");
        }
    }

    /// The second call reads nothing: not a table, not a WMI device. Its answer is the first one,
    /// even when the tables changed in between.
    #[test]
    fn a_second_call_reads_nothing() {
        let laptop = with_firmware("83f5-linux-7.2", Shape::G2);
        let opened = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = FirmwareTestCache::with(recording(
            opened.clone(),
            Arc::new(Mutex::new(Vec::new())),
            calls.clone(),
        ));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "nothing runs before a call"
        );
        let first = answer(&cache, laptop.sysfs());
        let read = opened.lock().unwrap().len();
        assert!(read >= 1);
        // Other tables now: a run would give another answer.
        SyntheticFirmware::new(Shape::G1).install(&laptop);
        assert_ne!(
            *first,
            *serde_json::to_string(&fwtest::run(laptop.sysfs())).unwrap()
        );
        let second = answer(&cache, laptop.sysfs());
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(opened.lock().unwrap().len(), read);
    }

    /// Calls that arrive while the first one runs wait for it, and get its answer.
    #[test]
    fn concurrent_first_calls_compute_once() {
        let laptop = with_firmware("82rg", Shape::G1);
        let calls = Arc::new(AtomicUsize::new(0));
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let analysis: Analysis = {
            let (calls, running, most) = (calls.clone(), running.clone(), most.clone());
            Arc::new(move |sysfs: &Sysfs| {
                calls.fetch_add(1, Ordering::SeqCst);
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                // Long enough for every other call to arrive meanwhile.
                std::thread::sleep(Duration::from_millis(200));
                let test = fwtest::run(sysfs);
                running.fetch_sub(1, Ordering::SeqCst);
                test
            })
        };
        let cache = Arc::new(FirmwareTestCache::with(analysis));
        let answers: Vec<Arc<str>> = zruntime::block_on(async {
            let tasks: Vec<_> = (0..8)
                .map(|_| {
                    let (cache, sysfs) = (cache.clone(), laptop.sysfs().clone());
                    zruntime::spawn(async move { cache.get(&sysfs).await.unwrap() })
                })
                .collect();
            let mut answers = Vec::new();
            for task in tasks {
                answers.push(task.await.unwrap());
            }
            answers
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(most.load(Ordering::SeqCst), 1);
        assert!(answers.iter().all(|a| Arc::ptr_eq(a, &answers[0])));
        assert_eq!(parsed(&answers[0]), fwtest::run(laptop.sysfs()));
    }

    /// A first call dropped while the test runs (its client gone, say) does not make the next call
    /// run it again: the next call waits for that run and gets its answer.
    #[test]
    fn a_dropped_first_call_still_computes_once() {
        let laptop = with_firmware("82rg", Shape::G1);
        let calls = Arc::new(AtomicUsize::new(0));
        let analysis: Analysis = {
            let calls = calls.clone();
            Arc::new(move |sysfs: &Sysfs| {
                calls.fetch_add(1, Ordering::SeqCst);
                // Long enough for the first call to be dropped and the second to arrive.
                std::thread::sleep(Duration::from_millis(300));
                fwtest::run(sysfs)
            })
        };
        let cache = FirmwareTestCache::with(analysis);
        {
            let mut first = std::pin::pin!(cache.get(laptop.sysfs()));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(first.as_mut().poll(&mut cx).is_pending());
            let started = std::time::Instant::now();
            while calls.load(Ordering::SeqCst) == 0 {
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "the run never started"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let second = answer(&cache, laptop.sysfs());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(parsed(&second), fwtest::run(laptop.sysfs()));
        let third = answer(&cache, laptop.sysfs());
        assert!(Arc::ptr_eq(&second, &third));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    fn assert_all_unreadable(test: &FirmwareTest, reason: Option<Incomplete>) {
        assert!(!test.keys.is_empty() && !test.functions.is_empty());
        for key in &test.keys {
            assert_eq!(key.verdict, Verdict::Unreadable, "{}", key.key);
            assert_eq!(key.reason, reason, "{}", key.key);
            assert_eq!(key.path, None, "{}", key.key);
        }
        for function in &test.functions {
            assert!(
                matches!(
                    function.verdict,
                    Verdict::Unreadable | Verdict::NotApplicable
                ),
                "{function:?}"
            );
        }
        assert!(test.interfaces.is_empty());
    }

    /// A bug of the analysis that panics: every function is unreadable, the answer stays made,
    /// and the service goes on (the call returns, and the next one too).
    #[test]
    fn a_panicking_analysis_answers_unreadable() {
        let laptop = with_firmware("83f5-linux-7.2", Shape::G2);
        let calls = Arc::new(AtomicUsize::new(0));
        let analysis: Analysis = {
            let calls = calls.clone();
            Arc::new(move |_: &Sysfs| {
                calls.fetch_add(1, Ordering::SeqCst);
                panic!("a bug of the analysis (the test makes it)")
            })
        };
        let cache = FirmwareTestCache::with(analysis);
        let first = answer(&cache, laptop.sysfs());
        let test = parsed(&first);
        assert_all_unreadable(&test, None);
        assert_eq!(test, fwtest::failed());
        assert_eq!(test.engine, fwtest::ENGINE);
        let second = answer(&cache, laptop.sysfs());
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The blocking pool still works.
        assert_eq!(zruntime::block_on(zruntime::unblock(|| 42)), 42);
    }

    /// An analysis that runs out of its budget: every function is unreadable, too complex.
    #[test]
    fn an_analysis_out_of_fuel_answers_unreadable() {
        let laptop = with_firmware("83f5-linux-7.2", Shape::G2);
        let analysis: Analysis = Arc::new(|sysfs: &Sysfs| {
            let sources = sources::read(sysfs);
            let live = LiveMap::read(sysfs);
            let limits = Limits {
                fuel: 10,
                ..Limits::DEFAULT
            };
            fwtest::analyse_with(&sources, &live, fwtest::known::KNOWN, limits).result
        });
        let cache = FirmwareTestCache::with(analysis);
        let test = parsed(&answer(&cache, laptop.sysfs()));
        assert_all_unreadable(&test, Some(Incomplete::TooComplex));
        assert!(test.tables.count >= 1);
    }

    /// The answer is compact JSON of [`FirmwareTest`], the one the core's test gives, and reads
    /// back into it.
    #[test]
    fn the_answer_parses_into_the_firmware_test() {
        for shape in [Shape::G0, Shape::G1, Shape::G2] {
            let laptop = with_firmware("83f5-linux-7.2", shape);
            let json = answer(&FirmwareTestCache::new(), laptop.sysfs());
            let expected = fwtest::run(laptop.sysfs());
            assert_eq!(
                *json,
                *serde_json::to_string(&expected).unwrap(),
                "{shape:?}"
            );
            let test = parsed(&json);
            assert_eq!(test, expected, "{shape:?}");
            assert_eq!(test.engine, fwtest::ENGINE);
            assert!(!test.keys.is_empty() && !test.functions.is_empty());
            assert!(!json.contains('\n'));
        }
    }
}
