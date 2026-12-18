//! When to ask GitHub for the list of releases, and asking: only once the user said yes, at most
//! once in [`EVERY`] (the time of the last request is stored), and only while the app runs. The
//! fetcher is a parameter, so that the tests count requests without a network.

use std::{future::Future, pin::Pin, time::Duration};

use super::{
    releases::{self, Release},
    version::Version,
};

/// At most one request in this time.
pub const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// Gets the body of an address; `None` if it can't (no network, no GVfs, an error).
pub trait Fetch {
    fn get(&self, url: &str) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>>;
}

/// What the store holds for the check.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Schedule {
    /// The user's answer; `None` while not asked, or the question was closed without one.
    pub allowed: Option<bool>,
    /// When the last request was made, in seconds since 1970.
    pub checked_at: Option<u64>,
}

impl Schedule {
    /// How long until the next request may be made; `None` while it must not be made at all. A
    /// time stamp less than [`EVERY`] in the future counts as now: the clock was set back, as after
    /// another system that keeps the local time in it. One further ahead counts as none, or a clock
    /// that was wrong once would stop the checks for long.
    pub fn due_in(&self, now: u64) -> Option<Duration> {
        if self.allowed != Some(true) {
            return None;
        }
        let every = EVERY.as_secs();
        Some(match self.checked_at {
            Some(at) if at.abs_diff(now) < every => {
                Duration::from_secs(every - now.saturating_sub(at))
            }
            _ => Duration::ZERO,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not allowed, or too soon: nothing was asked.
    Skipped,
    /// Asked; the newest release if it is newer than this build, `None` if the list holds nothing
    /// newer.
    Asked(Option<Release>),
    /// Asked, without an answer that could be read.
    Failed,
}

/// Asks for the list if `schedule` allows it at `now`. The time is remembered in it, and given to
/// `started` to be stored, before the request is made: a request counts even if it fails, or the
/// app quits before the answer.
pub async fn run(
    schedule: &mut Schedule,
    now: u64,
    fetch: &dyn Fetch,
    running: &Version,
    repository: &str,
    started: impl FnOnce(u64),
) -> Outcome {
    if schedule.due_in(now) != Some(Duration::ZERO) {
        return Outcome::Skipped;
    }
    let Some(url) = releases::list_url(repository) else {
        return Outcome::Skipped;
    };
    schedule.checked_at = Some(now);
    started(now);
    match fetch.get(&url).await {
        Some(body) => match releases::newer(&body, running, repository) {
            Ok(found) => Outcome::Asked(found),
            Err(releases::Unreadable) => Outcome::Failed,
        },
        None => Outcome::Failed,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const REPO: &str = "https://github.com/MortyNiners/legion-control";
    const DAY: u64 = 24 * 60 * 60;
    const NOW: u64 = 1_797_000_000;

    /// Answers with `body` and counts the requests, without a network.
    struct Fake {
        body: Option<&'static [u8]>,
        asked: RefCell<Vec<String>>,
    }

    impl Fake {
        fn new(body: Option<&'static [u8]>) -> Self {
            Self {
                body,
                asked: RefCell::default(),
            }
        }

        /// The requests made.
        fn count(&self) -> usize {
            self.asked
                .borrow()
                .iter()
                .filter(|a| a.starts_with("https://"))
                .count()
        }
    }

    impl Fetch for Fake {
        fn get(&self, url: &str) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
            self.asked.borrow_mut().push(url.to_owned());
            let body = self.body.map(<[u8]>::to_vec);
            Box::pin(async move { body })
        }
    }

    const LIST: &[u8] = br#"[{"tag_name": "v0.2.0-beta.4", "draft": false, "prerelease": true,
        "body": "- **New**", "html_url": "https://github.com/MortyNiners/legion-control/releases/tag/v0.2.0-beta.4"}]"#;

    /// Runs a check; each time stored is logged in `fake.asked` as `stored <time>`, before the
    /// request.
    fn check(schedule: &mut Schedule, now: u64, fake: &Fake) -> Outcome {
        let running = Version::parse("0.2.0-beta.3").unwrap();
        let started = |at: u64| fake.asked.borrow_mut().push(format!("stored {at}"));
        gtk::glib::MainContext::new().block_on(run(schedule, now, fake, &running, REPO, started))
    }

    #[test]
    fn nothing_is_asked_while_off_or_not_answered() {
        let fake = Fake::new(Some(LIST));
        for allowed in [None, Some(false)] {
            let mut schedule = Schedule {
                allowed,
                checked_at: None,
            };
            assert_eq!(schedule.due_in(NOW), None);
            assert_eq!(check(&mut schedule, NOW, &fake), Outcome::Skipped);
            assert_eq!(
                check(&mut schedule, NOW + 10 * DAY, &fake),
                Outcome::Skipped
            );
            assert_eq!(schedule.checked_at, None);
        }
        assert!(fake.asked.borrow().is_empty(), "nothing asked or stored");
    }

    #[test]
    fn at_most_once_a_day() {
        let fake = Fake::new(Some(LIST));
        let mut schedule = Schedule {
            allowed: Some(true),
            checked_at: None,
        };
        assert_eq!(schedule.due_in(NOW), Some(Duration::ZERO));
        let Outcome::Asked(Some(found)) = check(&mut schedule, NOW, &fake) else {
            panic!("a release");
        };
        assert_eq!(found.version.to_string(), "0.2.0-beta.4");
        assert_eq!(found.notes, "• New");
        assert_eq!(schedule.checked_at, Some(NOW));
        // The time is stored before the request is made.
        assert_eq!(
            fake.asked.borrow().as_slice(),
            [
                format!("stored {NOW}").as_str(),
                "https://api.github.com/repos/MortyNiners/legion-control/releases?per_page=10"
            ]
        );
        // Again at once, an hour later, a second before the day is over: nothing.
        for later in [0, 3600, DAY - 1] {
            assert_eq!(
                schedule.due_in(NOW + later),
                Some(Duration::from_secs(DAY - later))
            );
            assert_eq!(check(&mut schedule, NOW + later, &fake), Outcome::Skipped);
        }
        assert_eq!(fake.count(), 1);
        // A day later: once more.
        assert!(matches!(
            check(&mut schedule, NOW + DAY, &fake),
            Outcome::Asked(Some(_))
        ));
        assert_eq!(fake.count(), 2);
        assert_eq!(schedule.checked_at, Some(NOW + DAY));
        // Turned off: nothing more.
        schedule.allowed = Some(false);
        assert_eq!(check(&mut schedule, NOW + 5 * DAY, &fake), Outcome::Skipped);
        assert_eq!(fake.count(), 2);
    }

    #[test]
    fn a_failed_request_counts_too() {
        let fake = Fake::new(None);
        let mut schedule = Schedule {
            allowed: Some(true),
            checked_at: Some(NOW - 2 * DAY),
        };
        assert_eq!(check(&mut schedule, NOW, &fake), Outcome::Failed);
        assert_eq!(check(&mut schedule, NOW + 60, &fake), Outcome::Skipped);
        assert_eq!(fake.count(), 1);
        assert_eq!(fake.asked.borrow()[0], format!("stored {NOW}"));
        // Garbage: failed, and the time is kept.
        let garbage = Fake::new(Some(b"<html>rate limited</html>"));
        assert_eq!(check(&mut schedule, NOW + DAY, &garbage), Outcome::Failed);
        assert_eq!(schedule.checked_at, Some(NOW + DAY));
        // A list without anything newer is an answer.
        let old = Fake::new(Some(br#"[{"tag_name": "v0.2.0-beta.3", "draft": false}]"#));
        assert_eq!(
            check(&mut schedule, NOW + 2 * DAY, &old),
            Outcome::Asked(None)
        );
    }

    #[test]
    fn a_time_stamp_in_the_future_does_not_stop_the_checks() {
        let schedule = Schedule {
            allowed: Some(true),
            checked_at: Some(NOW + 100 * DAY),
        };
        assert_eq!(schedule.due_in(NOW), Some(Duration::ZERO));
    }

    /// The clock set back by a few hours after a request: no second one that day.
    #[test]
    fn a_clock_set_back_does_not_ask_again() {
        let fake = Fake::new(Some(LIST));
        let ahead = NOW + 3 * 3600;
        let mut schedule = Schedule {
            allowed: Some(true),
            checked_at: None,
        };
        check(&mut schedule, ahead, &fake);
        assert_eq!(schedule.checked_at, Some(ahead));
        assert_eq!(schedule.due_in(NOW), Some(EVERY));
        assert_eq!(check(&mut schedule, NOW, &fake), Outcome::Skipped);
        assert_eq!(fake.count(), 1);
        // Past the time stored, the day counts from it.
        assert_eq!(
            schedule.due_in(ahead + 3600),
            Some(Duration::from_secs(DAY - 3600))
        );
        assert_eq!(schedule.due_in(ahead + DAY), Some(Duration::ZERO));
    }
}
