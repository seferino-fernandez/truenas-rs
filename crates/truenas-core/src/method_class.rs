use std::fmt;

use serde::Serialize;

mod derived_reads;
mod reviewed_reads;
#[cfg(test)]
mod snapshot_tests;

use derived_reads::DERIVED_READS;
use reviewed_reads::REVIEWED_READS;

/// How much a method can change on a `TrueNAS` system, ordered by impact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum MethodClass {
    /// Looks something up. Changes none of the user's data or settings and sends none of
    /// the caller's data to a third party.
    ///
    /// `TrueNAS` may still do work of its own while it answers, such as refreshing a
    /// cache, adding an audit entry, starting a service it needs or saving a value that
    /// was never set.
    #[default]
    Read,
    /// Makes a reversible change without losing data or interrupting access.
    Write,
    /// Can cause unrecoverable data loss or interrupt access.
    Destructive,
}

// Hand-assigned classes, sorted by method for binary search.
pub(crate) const METHOD_CLASSES: &[(&str, MethodClass)] = {
    use MethodClass::{Destructive, Read, Write};

    &[
        ("alert.list", Read),
        ("app.query", Read),
        ("auth.me", Read),
        ("core.get_jobs", Read),
        ("core.get_methods", Read),
        ("core.job_abort", Destructive),
        ("core.ping", Read),
        ("core.subscribe", Read),
        ("core.unsubscribe", Read),
        ("disk.query", Read),
        ("pool.dataset.create", Write),
        ("pool.dataset.delete", Destructive),
        ("pool.dataset.query", Read),
        ("pool.dataset.update", Destructive),
        ("pool.query", Read),
        ("pool.scrub.scrub", Write),
        ("pool.snapshot.create", Write),
        ("pool.snapshot.delete", Destructive),
        ("pool.snapshot.query", Read),
        ("pool.snapshot.rollback", Destructive),
        ("service.query", Read),
        ("service.restart", Destructive),
        ("service.start", Write),
        ("service.stop", Destructive),
        ("service.update", Write),
        ("sharing.nfs.create", Write),
        ("sharing.nfs.delete", Destructive),
        ("sharing.nfs.query", Read),
        ("sharing.nfs.update", Destructive),
        ("sharing.smb.create", Write),
        ("sharing.smb.delete", Destructive),
        ("sharing.smb.query", Read),
        ("sharing.smb.update", Destructive),
        ("system.info", Read),
        ("system.version", Read),
        ("update.status", Read),
    ]
};

#[cfg(feature = "test-class-override")]
tokio::task_local! {
    static CLASS_OVERRIDE: (&'static str, MethodClass);
}

impl MethodClass {
    /// Raises a known method's class while polling this future. For adapter tests.
    #[cfg(feature = "test-class-override")]
    #[doc(hidden)]
    pub async fn with_test_class<F: Future>(
        method: &'static str,
        class: Self,
        future: F,
    ) -> F::Output {
        CLASS_OVERRIDE.scope((method, class), future).await
    }

    /// Returns the assigned class for a known method.
    pub fn lookup(method: &str) -> Option<Self> {
        let assigned = METHOD_CLASSES
            .binary_search_by_key(&method, |&(name, _)| name)
            .ok()
            .and_then(|index| METHOD_CLASSES.get(index))
            .map(|&(_, class)| class)
            .or_else(|| {
                [DERIVED_READS, REVIEWED_READS]
                    .iter()
                    .any(|reads| reads.binary_search(&method).is_ok())
                    .then_some(Self::Read)
            });
        #[cfg(feature = "test-class-override")]
        let assigned = assigned.map(|class| {
            CLASS_OVERRIDE
                .try_with(|&(name, raised)| {
                    if name == method {
                        class.max(raised)
                    } else {
                        class
                    }
                })
                .unwrap_or(class)
        });
        assigned
    }

    /// Returns the method's class, treating an unknown method as destructive.
    ///
    /// # Examples
    ///
    /// ```
    /// use truenas_core::MethodClass;
    ///
    /// assert_eq!(MethodClass::of("pool.query"), MethodClass::Read);
    /// assert_eq!(MethodClass::of("no.such_method"), MethodClass::Destructive);
    /// assert!(MethodClass::Read < MethodClass::Destructive);
    /// ```
    pub fn of(method: &str) -> Self {
        Self::lookup(method).unwrap_or(Self::Destructive)
    }
}

impl fmt::Display for MethodClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{METHOD_CLASSES, MethodClass};
    use MethodClass::{Destructive, Read, Write};

    #[cfg(feature = "test-class-override")]
    #[tokio::test]
    async fn class_override_cannot_lower_a_method() {
        for requested in [Read, Write, Destructive] {
            MethodClass::with_test_class("core.job_abort", requested, async {
                assert_eq!(MethodClass::of("core.job_abort"), Destructive);
            })
            .await;
        }
    }

    #[test]
    fn method_classes_are_strictly_sorted_by_method() {
        assert!(
            METHOD_CLASSES.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "METHOD_CLASSES must be strictly sorted by method"
        );
    }

    #[test]
    fn method_class_lookup_finds_every_hand_assigned_entry() {
        for &(method, class) in METHOD_CLASSES {
            assert_eq!(MethodClass::lookup(method), Some(class), "{method}");
        }
    }

    #[test]
    fn typed_method_classes_match_spec_section_10() {
        let reads: [_; 11] = [
            "system.info",
            "alert.list",
            "disk.query",
            "app.query",
            "update.status",
            "pool.query",
            "service.query",
            "pool.dataset.query",
            "pool.snapshot.query",
            "sharing.smb.query",
            "sharing.nfs.query",
        ];
        let writes: [_; 7] = [
            "pool.scrub.scrub",
            "service.start",
            "service.update",
            "pool.dataset.create",
            "pool.snapshot.create",
            "sharing.smb.create",
            "sharing.nfs.create",
        ];
        let destructive: [_; 10] = [
            "service.stop",
            "service.restart",
            "pool.dataset.update",
            "pool.dataset.delete",
            "pool.snapshot.delete",
            "pool.snapshot.rollback",
            "sharing.smb.update",
            "sharing.smb.delete",
            "sharing.nfs.update",
            "sharing.nfs.delete",
        ];

        for (methods, class) in [
            (reads.as_slice(), Read),
            (writes.as_slice(), Write),
            (destructive.as_slice(), Destructive),
        ] {
            for method in methods {
                assert_eq!(MethodClass::lookup(method), Some(class), "{method}");
                assert_eq!(MethodClass::of(method), class, "{method}");
            }
        }
    }

    #[test]
    fn foundation_classes_and_unknown_fallback() {
        for method in [
            "auth.me",
            "core.get_jobs",
            "core.get_methods",
            "core.ping",
            "system.version",
            "core.subscribe",
            "core.unsubscribe",
        ] {
            assert_eq!(MethodClass::lookup(method), Some(Read), "{method}");
        }
        assert_eq!(MethodClass::lookup("core.job_abort"), Some(Destructive));
        assert_eq!(MethodClass::lookup("core.bulk"), None);
        assert_eq!(MethodClass::of("core.bulk"), Destructive);
        assert!(Read < Write && Write < Destructive);
    }
}
