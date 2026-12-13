//! Playback (docs/DESIGN.md §6): before every step wait the recorded pause, or [`FIXED_DELAY_MS`]
//! when pauses are ignored; run the sequence `repeat` times. Keys the macro left pressed are
//! released at the end, and on cancellation, so playback never leaves a key held.

use std::{collections::BTreeSet, io, sync::mpsc, time::Duration};

use super::model::{FIXED_DELAY_MS, Macro, playable};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub wait_ms: u32,
    pub key: u16,
    pub down: bool,
}

/// Where played keys go (the second virtual keyboard; a recorder in tests).
pub trait KeySink {
    fn key(&self, code: u16, down: bool) -> io::Result<()>;
}

pub fn plan(m: &Macro) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut held = BTreeSet::new();
    for _ in 0..m.repeat.max(1) {
        for a in m.actions.iter().filter(|a| playable(a.key)) {
            steps.push(Step {
                wait_ms: if m.keep_pauses {
                    a.delay_ms
                } else {
                    FIXED_DELAY_MS
                },
                key: a.key,
                down: a.down,
            });
            if a.down {
                held.insert(a.key);
            } else {
                held.remove(&a.key);
            }
        }
    }
    for key in held {
        steps.push(Step {
            wait_ms: 0,
            key,
            down: false,
        });
    }
    steps
}

/// Plays `steps`; returns early when `cancel` receives a message or its sender is dropped.
/// Whatever is still held is released before returning, also after an error.
pub fn run(steps: &[Step], sink: &dyn KeySink, cancel: &mpsc::Receiver<()>) -> io::Result<()> {
    let mut held = BTreeSet::new();
    let mut result = Ok(());
    for step in steps {
        if step.wait_ms > 0 {
            match cancel.recv_timeout(Duration::from_millis(u64::from(step.wait_ms))) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                _ => break,
            }
        } else if !matches!(cancel.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            break;
        }
        if let Err(e) = sink.key(step.key, step.down) {
            result = Err(e);
            break;
        }
        if step.down {
            held.insert(step.key);
        } else {
            held.remove(&step.key);
        }
    }
    for key in held {
        let _ = sink.key(key, false);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::macros::model::Action;

    fn act(key: u16, down: bool, delay_ms: u32) -> Action {
        Action {
            key,
            down,
            delay_ms,
        }
    }

    #[derive(Default)]
    struct Sink(RefCell<Vec<(u16, bool)>>, Option<usize>);

    impl KeySink for Sink {
        fn key(&self, code: u16, down: bool) -> io::Result<()> {
            if self.1 == Some(self.0.borrow().len()) {
                return Err(io::Error::other("gone"));
            }
            self.0.borrow_mut().push((code, down));
            Ok(())
        }
    }

    #[test]
    fn recorded_pauses_and_repeats() {
        let m = Macro {
            actions: vec![act(30, true, 0), act(30, false, 40)],
            keep_pauses: true,
            repeat: 2,
        };
        let waits: Vec<u32> = plan(&m).iter().map(|s| s.wait_ms).collect();
        assert_eq!(waits, [0, 40, 0, 40]);
    }

    #[test]
    fn ignored_pauses_wait_fixed_before_every_step() {
        let m = Macro {
            actions: vec![act(30, true, 0), act(30, false, 400)],
            keep_pauses: false,
            repeat: 1,
        };
        assert!(plan(&m).iter().all(|s| s.wait_ms == FIXED_DELAY_MS));
    }

    #[test]
    fn keys_left_down_are_released_at_the_end() {
        let m = Macro {
            actions: vec![act(29, true, 0), act(30, true, 5), act(30, false, 5)],
            keep_pauses: true,
            repeat: 3,
        };
        let p = plan(&m);
        assert_eq!(p.len(), 10);
        assert_eq!(
            p.last(),
            Some(&Step {
                wait_ms: 0,
                key: 29,
                down: false
            })
        );
    }

    #[test]
    fn run_plays_everything() {
        let (_tx, rx) = mpsc::channel();
        let sink = Sink::default();
        let steps = plan(&Macro {
            actions: vec![act(30, true, 0), act(30, false, 1)],
            keep_pauses: true,
            repeat: 2,
        });
        run(&steps, &sink, &rx).unwrap();
        assert_eq!(
            *sink.0.borrow(),
            [(30, true), (30, false), (30, true), (30, false)]
        );
    }

    #[test]
    fn cancel_releases_held_keys() {
        let (tx, rx) = mpsc::channel();
        let sink = Sink::default();
        let steps = [
            Step {
                wait_ms: 0,
                key: 29,
                down: true,
            },
            Step {
                wait_ms: 60_000,
                key: 29,
                down: false,
            },
        ];
        tx.send(()).unwrap();
        // The pending message cancels before the first step; nothing is held.
        run(&steps, &sink, &rx).unwrap();
        assert!(sink.0.borrow().is_empty());

        // Cancel during the long wait: Ctrl was pressed and must come up again.
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let sink = Sink::default();
            run(&steps, &sink, &rx).unwrap();
            sink.0.into_inner()
        });
        std::thread::sleep(Duration::from_millis(50));
        drop(tx);
        assert_eq!(handle.join().unwrap(), [(29, true), (29, false)]);
    }

    #[test]
    fn errors_still_release_what_was_pressed() {
        let (_tx, rx) = mpsc::channel();
        let sink = Sink(RefCell::default(), Some(1));
        let steps = [
            Step {
                wait_ms: 0,
                key: 29,
                down: true,
            },
            Step {
                wait_ms: 0,
                key: 30,
                down: true,
            },
        ];
        assert!(run(&steps, &sink, &rx).is_err());
        // The failing sink rejects the release too; nothing more was recorded.
        assert_eq!(*sink.0.borrow(), [(29, true)]);
    }
}
