//! Verdicts: of a key from what the analysis found, of a path from its keys, of a function from
//! its paths.
//!
//! Per key, the first that holds:
//! 1. `Missing`: no GUID, no handler, or nothing for this call;
//! 2. `Ambiguous`: the GUID declared twice, a method `_WDG` without the live map, or the handler
//!    defined twice;
//! 3. `Unreadable`, or `Unparsed` with the reason;
//! 4. `KnownAvoid`: the path hash is a known version that is never called;
//! 5. `Recognised`: the path hash is a known getter and the property check passes (a key gets
//!    here only when nothing is missing from the analysis: else it is `Unparsed`). A known
//!    getter that fails the check is `Different` with `known_but_unsafe` (a bug of the known
//!    table's generator);
//! 6. `Similar`: an unknown hash whose code passes the check (report data only);
//! 7. `Different`.

use crate::model::Verdict;

use super::known::{Class, Key, Known};

/// What the analysis found of one key whose code it has whole (nothing unparsed, unresolved or
/// refused).
#[derive(Clone, Copy, Debug)]
pub struct Found<'a> {
    pub key: Key,
    pub path: &'a str,
    /// The property check passed.
    pub passes: bool,
}

/// The verdict of a key with code, whether a known getter failed the check, and the known row.
pub fn of_key<'k>(found: Found, known: &'k [Known]) -> (Verdict, bool, Option<&'k Known>) {
    let row = known
        .iter()
        .find(|row| row.key == found.key && row.path == found.path);
    match row.map(|row| row.class) {
        Some(Class::Avoid(_)) => (Verdict::KnownAvoid, false, row),
        Some(Class::Getter { .. }) if found.passes => (Verdict::Recognised, false, row),
        Some(Class::Getter { .. }) => (Verdict::Different, true, row),
        // `Setter` is reserved for later stages: it turns nothing on.
        Some(Class::Setter) | None if found.passes => (Verdict::Similar, false, None),
        Some(Class::Setter) | None => (Verdict::Different, false, None),
    }
}

/// The verdict of a path from the verdicts of its required keys:
/// * any key unreadable: `Unreadable`;
/// * every key recognised: `Recognised`;
/// * any key a known version never called: `KnownAvoid`;
/// * every key missing: `Missing`;
/// * any key ambiguous, else any unparsed: that (what is there cannot be told);
/// * any key different or missing (a path only partly there): `Different`;
/// * else (similar keys, some perhaps recognised): `Similar`.
pub fn of_path(keys: &[Verdict]) -> Verdict {
    let any = |verdict: Verdict| keys.contains(&verdict);
    let all = |verdict: Verdict| keys.iter().all(|v| *v == verdict);
    if keys.is_empty() {
        Verdict::NotApplicable
    } else if any(Verdict::Unreadable) {
        Verdict::Unreadable
    } else if all(Verdict::Recognised) {
        Verdict::Recognised
    } else if any(Verdict::KnownAvoid) {
        Verdict::KnownAvoid
    } else if all(Verdict::Missing) {
        Verdict::Missing
    } else if any(Verdict::Ambiguous) {
        Verdict::Ambiguous
    } else if any(Verdict::Unparsed) {
        Verdict::Unparsed
    } else if any(Verdict::Different) || any(Verdict::Missing) {
        Verdict::Different
    } else {
        Verdict::Similar
    }
}

/// How good a path's verdict is for its function, as the plan orders them: the best path is
/// shown, and a path that cannot be told only when no other is there.
fn rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::Recognised => 8,
        Verdict::KnownAvoid => 7,
        Verdict::Similar => 6,
        Verdict::Different => 5,
        Verdict::Missing => 4,
        Verdict::Unparsed => 3,
        Verdict::Ambiguous => 2,
        Verdict::Unreadable => 1,
        Verdict::NotApplicable | Verdict::Unknown => 0,
    }
}

/// The verdict of a function and the index of the path it comes from (`None` without paths).
pub fn of_function(paths: &[Verdict]) -> (Verdict, Option<usize>) {
    let best = paths
        .iter()
        .enumerate()
        // The first of equally good paths.
        .max_by_key(|(index, verdict)| (rank(**verdict), usize::MAX - index));
    match best {
        Some((index, verdict)) => (*verdict, Some(index)),
        None => (Verdict::NotApplicable, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fwtest::known::{AvoidReason, Evidence, Unit};
    use Verdict::*;

    const PATH: &str = "0123456789abcdef0123456789abcdef";

    fn row(class: Class) -> Known {
        Known {
            key: Key::Fan(7, Some(0)),
            path: PATH,
            implementation: "g1-fan-a",
            class,
        }
    }

    const GETTER: Class = Class::Getter {
        unit: Unit::Rpm,
        mul: 100,
        div: 1,
        evidence: Evidence::Static,
    };

    fn found(passes: bool) -> Found<'static> {
        Found {
            key: Key::Fan(7, Some(0)),
            path: PATH,
            passes,
        }
    }

    #[test]
    fn a_key_is_recognised_only_when_known_and_safe() {
        let known = [row(GETTER)];
        assert_eq!(of_key(found(true), &known).0, Recognised);
        assert_eq!(of_key(found(true), &known).2, Some(&known[0]));
        assert!(!of_key(found(true), &known).1);
        assert_eq!(of_key(found(false), &known).0, Different);
        assert!(of_key(found(false), &known).1, "known but unsafe");
        let avoid = [row(Class::Avoid(AvoidReason::HoldsMutex))];
        assert_eq!(of_key(found(true), &avoid).0, KnownAvoid);
        assert_eq!(
            of_key(found(false), &avoid),
            (KnownAvoid, false, Some(&avoid[0]))
        );
        assert_eq!(of_key(found(true), &[]).0, Similar);
        assert_eq!(of_key(found(false), &[]), (Different, false, None));
        assert_eq!(of_key(found(true), &[row(Class::Setter)]).0, Similar);
        // Another key with the same hash is not this key.
        let other = [Known {
            key: Key::Fan(7, Some(1)),
            ..row(GETTER)
        }];
        assert_eq!(of_key(found(true), &other).0, Similar);
    }

    #[test]
    fn a_path_needs_every_key() {
        assert_eq!(of_path(&[Recognised, Recognised]), Recognised);
        assert_eq!(of_path(&[Recognised, Similar]), Similar);
        assert_eq!(of_path(&[Recognised, Missing]), Different);
        assert_eq!(of_path(&[Recognised, KnownAvoid]), KnownAvoid);
        assert_eq!(of_path(&[Missing, Missing]), Missing);
        assert_eq!(of_path(&[Similar, Unparsed]), Unparsed);
        assert_eq!(of_path(&[Unparsed, Ambiguous]), Ambiguous);
        assert_eq!(of_path(&[Recognised, Unreadable]), Unreadable);
        assert_eq!(of_path(&[]), NotApplicable);
    }

    #[test]
    fn a_function_shows_its_best_path() {
        assert_eq!(
            of_function(&[Missing, Recognised, Similar]),
            (Recognised, Some(1))
        );
        assert_eq!(of_function(&[Different, KnownAvoid]), (KnownAvoid, Some(1)));
        // Missing before what cannot be told, as the plan orders them.
        assert_eq!(
            of_function(&[Unparsed, Missing, Ambiguous]),
            (Missing, Some(1))
        );
        assert_eq!(
            of_function(&[Ambiguous, Unparsed, Unreadable]),
            (Unparsed, Some(1))
        );
        assert_eq!(of_function(&[Ambiguous, Unreadable]), (Ambiguous, Some(0)));
        assert_eq!(of_function(&[Missing, Missing]), (Missing, Some(0)));
        assert_eq!(of_function(&[Similar, Similar]), (Similar, Some(0)));
        assert_eq!(of_function(&[]), (NotApplicable, None));
    }
}
