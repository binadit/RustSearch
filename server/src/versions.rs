//! Validate version options once, then compare while holding the index write lock.
use super::{Result, conflict, invalid};
use rustsearch_core::Revision;

const MAX_VERSION: u64 = i64::MAX as u64;

#[derive(Clone, Copy)]
pub(super) enum Guard {
    None,
    Revision(Revision),
    /// The second flag permits an equal version only for external_gte.
    External(u64, bool),
}

pub(super) fn guard(
    rev: Option<Revision>,
    version: Option<u64>,
    kind: Option<&str>,
) -> Result<Guard> {
    match (rev, version, kind) {
        (None, None, None) => Ok(Guard::None),
        (Some(rev), None, None) => Ok(Guard::Revision(rev)),
        (Some(_), _, _) => Err(invalid("cannot combine revision and version conditions")),
        (None, Some(value), Some(mode @ ("external" | "external_gte"))) if value <= MAX_VERSION => {
            Ok(Guard::External(value, mode == "external_gte"))
        }
        _ => Err(invalid(
            "provide version in 0..=9223372036854775807 and version_type external or external_gte together",
        )),
    }
}

impl Guard {
    /// A retained deletion has a current version but no live revision.
    pub(super) fn next(self, live: Option<Revision>, current: Option<u64>) -> Result<u64> {
        match self {
            Self::External(version, allow_equal) => {
                if current.is_some_and(|old| version < old || (version == old && !allow_equal)) {
                    return Err(conflict());
                }
                Ok(version)
            }
            Self::Revision(expected) if live != Some(expected) => Err(conflict()),
            Self::None | Self::Revision(_) => current
                .unwrap_or(0)
                .checked_add(1)
                .filter(|value| *value <= MAX_VERSION)
                .ok_or_else(conflict),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    const LIVE: Revision = Revision {
        seq_no: 9,
        primary_term: 3,
    };

    fn conflict_status(result: Result<u64>) {
        assert!(matches!(result, Err(error) if error.0 == StatusCode::CONFLICT));
    }

    #[test]
    fn rejects_incomplete_mixed_and_out_of_range_conditions() {
        for (rev, version, kind) in [
            (None, Some(1), None),
            (None, None, Some("external")),
            (None, Some(1), Some("internal")),
            (None, Some(1), Some("EXTERNAL")),
            (None, Some(1), Some("")),
            (None, Some(i64::MAX as u64 + 1), Some("external")),
            (None, Some(u64::MAX), Some("external_gte")),
            (Some(LIVE), Some(1), Some("external")),
            (Some(LIVE), Some(1), Some("external_gte")),
        ] {
            assert!(
                matches!(guard(rev, version, kind), Err(error) if error.0 == StatusCode::BAD_REQUEST)
            );
        }
    }

    #[test]
    fn external_compares_live_and_deleted_versions_and_preserves_zero() {
        let strict = guard(None, Some(0), Some("external")).ok().unwrap();
        assert_eq!(strict.next(None, None).ok(), Some(0));
        conflict_status(strict.next(None, Some(0)));
        for live in [None, Some(LIVE)] {
            for kind in ["external", "external_gte"] {
                let external = guard(None, Some(8), Some(kind)).ok().unwrap();
                assert_eq!(external.next(live, Some(7)).ok(), Some(8));
                conflict_status(external.next(live, Some(9)));
                let equal = external.next(live, Some(8));
                if kind == "external_gte" {
                    assert_eq!(equal.ok(), Some(8));
                } else {
                    conflict_status(equal);
                }
            }
        }
        let max = i64::MAX as u64;
        let last = guard(None, Some(max), Some("external_gte")).ok().unwrap();
        assert_eq!(last.next(None, Some(max)).ok(), Some(max));
    }

    #[test]
    fn revision_requires_both_live_fields_and_never_resurrects_a_deletion() {
        let guarded = guard(Some(LIVE), None, None).ok().unwrap();
        assert_eq!(guarded.next(Some(LIVE), Some(17)).ok(), Some(18));
        for other in [
            None,
            Some(Revision { seq_no: 8, ..LIVE }),
            Some(Revision {
                primary_term: 2,
                ..LIVE
            }),
        ] {
            conflict_status(guarded.next(other, Some(17)));
        }
        conflict_status(guarded.next(None, None));
        conflict_status(guarded.next(Some(LIVE), Some(i64::MAX as u64)));
    }

    #[test]
    fn internal_versions_start_at_one_and_stop_at_signed_max() {
        let internal = guard(None, None, None).ok().unwrap();
        assert_eq!(internal.next(None, None).ok(), Some(1));
        assert_eq!(internal.next(None, Some(7)).ok(), Some(8));
        let max = i64::MAX as u64;
        assert_eq!(internal.next(Some(LIVE), Some(max - 1)).ok(), Some(max));
        conflict_status(internal.next(Some(LIVE), Some(max)));
        conflict_status(internal.next(None, Some(u64::MAX)));
    }
}
