//! Recording state machine (docs/DESIGN.md §6): key events in, `{key, down, delay_ms}` actions out.
//! Auto-repeat and repeated states are ignored, the first delay is 0, recording is full at
//! [`MAX_ACTIONS`] and times out after [`RECORD_IDLE_TIMEOUT_MS`] without input. Time is passed
//! in (milliseconds on any monotonic clock), so the logic is tested without devices.

use std::collections::BTreeSet;

use super::model::{Action, MAX_ACTIONS, MAX_DELAY_MS, RECORD_IDLE_TIMEOUT_MS, playable};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Keep recording; the number of actions so far.
    Recording(usize),
    /// The last action filled the macro: stop.
    Full,
}

#[derive(Debug)]
pub struct Recorder {
    actions: Vec<Action>,
    /// Keys whose press was recorded and not yet released.
    down: BTreeSet<u16>,
    last_action_ms: Option<u64>,
    last_input_ms: u64,
}

impl Recorder {
    pub fn new(now_ms: u64) -> Self {
        Self {
            actions: Vec::new(),
            down: BTreeSet::new(),
            last_action_ms: None,
            last_input_ms: now_ms,
        }
    }

    /// One `EV_KEY` event: `value` 1 = press, 0 = release, 2 = auto-repeat.
    pub fn on_key(&mut self, code: u16, value: i32, now_ms: u64) -> Progress {
        self.last_input_ms = now_ms;
        if self.actions.len() >= MAX_ACTIONS {
            return Progress::Full;
        }
        let down = match value {
            1 if self.down.insert(code) => true,
            0 if self.down.remove(&code) => false,
            // Auto-repeat, a second press of a held key, or the release of a key pressed before
            // recording started.
            _ => return Progress::Recording(self.actions.len()),
        };
        if !playable(code) {
            return Progress::Recording(self.actions.len());
        }
        let delay_ms = self.last_action_ms.map_or(0, |t| {
            now_ms.saturating_sub(t).min(u64::from(MAX_DELAY_MS)) as u32
        });
        self.last_action_ms = Some(now_ms);
        self.actions.push(Action {
            key: code,
            down,
            delay_ms,
        });
        if self.actions.len() >= MAX_ACTIONS {
            Progress::Full
        } else {
            Progress::Recording(self.actions.len())
        }
    }

    pub fn timed_out(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.last_input_ms) >= RECORD_IDLE_TIMEOUT_MS
    }

    /// Milliseconds until the idle timeout (for the engine's poll timeout).
    pub fn ms_until_timeout(&self, now_ms: u64) -> u64 {
        (self.last_input_ms + RECORD_IDLE_TIMEOUT_MS).saturating_sub(now_ms)
    }

    pub fn len(&self) -> usize {
        self.actions.len()
    }

    pub fn actions(&self) -> &[Action] {
        &self.actions
    }

    pub fn finish(self) -> Vec<Action> {
        self.actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: u16 = 29;
    const E: u16 = 18;

    #[test]
    fn records_presses_and_releases_with_relative_delays() {
        let mut r = Recorder::new(1000);
        assert_eq!(r.on_key(CTRL, 1, 1500), Progress::Recording(1));
        assert_eq!(r.on_key(E, 1, 1542), Progress::Recording(2));
        assert_eq!(r.on_key(E, 0, 1630), Progress::Recording(3));
        assert_eq!(r.on_key(CTRL, 0, 1639), Progress::Recording(4));
        let a = r.finish();
        let delays: Vec<u32> = a.iter().map(|a| a.delay_ms).collect();
        assert_eq!(delays, [0, 42, 88, 9]);
        assert_eq!(
            a.iter().map(|a| (a.key, a.down)).collect::<Vec<_>>(),
            [(CTRL, true), (E, true), (E, false), (CTRL, false)]
        );
    }

    #[test]
    fn ignores_auto_repeat_and_unmatched_releases() {
        let mut r = Recorder::new(0);
        // Released before it was pressed (held when recording began).
        r.on_key(E, 0, 10);
        r.on_key(CTRL, 1, 20);
        r.on_key(CTRL, 2, 300);
        r.on_key(CTRL, 2, 330);
        r.on_key(CTRL, 1, 340);
        r.on_key(CTRL, 0, 400);
        let a = r.finish();
        assert_eq!(a.len(), 2);
        assert_eq!(a[1].delay_ms, 380);
    }

    #[test]
    fn stops_when_full() {
        let mut r = Recorder::new(0);
        let mut last = Progress::Recording(0);
        for i in 0..MAX_ACTIONS as u64 {
            last = r.on_key(30, if i % 2 == 0 { 1 } else { 0 }, i * 10);
        }
        assert_eq!(last, Progress::Full);
        assert_eq!(r.on_key(31, 1, 1000), Progress::Full);
        assert_eq!(r.finish().len(), MAX_ACTIONS);
    }

    #[test]
    fn times_out_after_idle_input() {
        let mut r = Recorder::new(0);
        assert!(!r.timed_out(RECORD_IDLE_TIMEOUT_MS - 1));
        assert!(r.timed_out(RECORD_IDLE_TIMEOUT_MS));
        // Any key event, even auto-repeat, counts as input.
        r.on_key(CTRL, 1, 10_000);
        r.on_key(CTRL, 2, 14_000);
        assert!(!r.timed_out(28_000));
        assert_eq!(r.ms_until_timeout(28_000), 1_000);
        assert!(r.timed_out(29_000));
    }

    #[test]
    fn mouse_buttons_are_not_recorded() {
        let mut r = Recorder::new(0);
        r.on_key(0x110, 1, 5);
        r.on_key(0x110, 0, 6);
        assert_eq!(r.len(), 0);
    }
}
