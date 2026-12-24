use std::{collections::BTreeMap, fs, path::Path};

use serde::Deserialize;

use super::{DERIVED_READS, MethodClass, REVIEWED_READS};

/// Methods a `READONLY_ADMIN` key may call that are not reads.
const EXCEPTIONS: &[&str] = &[
    "api_key.create",
    "api_key.delete",
    "api_key.update",
    // Writes a report archive to the system.
    "audit.export",
    "support.attach_ticket",
    "support.new_ticket",
    // Sends the caller's text to the vendor's support server.
    "support.similar_issues",
    // Both log in to a host named by the caller, with the caller's password.
    "vmware.get_datastores",
    "vmware.match_datastores_with_datasets",
];

#[derive(Deserialize)]
struct Method {
    roles: Vec<String>,
}

/// Methods in the schema snapshot that a `READONLY_ADMIN` key may call, split into plain
/// lookups and the rest.
fn readonly_admin_methods() -> (Vec<String>, Vec<String>) {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema-snapshot");
    let mut names = Vec::new();

    for entry in directory.read_dir().unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            let methods: BTreeMap<String, Method> =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            names.extend(methods.into_iter().filter_map(|(name, method)| {
                method
                    .roles
                    .iter()
                    .any(|role| role == "READONLY_ADMIN")
                    .then_some(name)
            }));
        }
    }

    names.sort_unstable();
    names.into_iter().partition(|name| is_plain_lookup(name))
}

fn is_plain_lookup(method: &str) -> bool {
    let (_, action) = method.rsplit_once('.').unwrap();
    matches!(action, "query" | "get_instance")
}

#[test]
fn derived_reads_are_the_plain_lookups_in_the_schema_snapshot() {
    let (lookups, _) = readonly_admin_methods();
    assert_ne!(lookups, [] as [String; 0]);
    assert_eq!(DERIVED_READS, lookups);
}

#[test]
fn every_other_readonly_admin_method_is_reviewed() {
    let (_, others) = readonly_admin_methods();
    let mut reviewed = [REVIEWED_READS, EXCEPTIONS].concat();
    reviewed.sort_unstable();
    assert_eq!(
        reviewed, others,
        "read the method's TrueNAS source, then add it to REVIEWED_READS or EXCEPTIONS"
    );
}

#[test]
fn reviewed_reads_are_strictly_sorted_by_method() {
    assert!(REVIEWED_READS.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn read_lookup_keeps_job_and_secret_reads() {
    for method in ["pool.import_find", "system.advanced.sed_global_password"] {
        assert_eq!(
            MethodClass::lookup(method),
            Some(MethodClass::Read),
            "{method}"
        );
    }
}

#[test]
fn exceptions_and_unlisted_methods_have_no_class() {
    for method in EXCEPTIONS.iter().copied().chain([
        "failover.disabled.reasons",
        "kmip.config",
        "pool.absent",
        "privilege.become_readonly",
    ]) {
        assert_eq!(MethodClass::lookup(method), None, "{method}");
        assert_eq!(
            MethodClass::of(method),
            MethodClass::Destructive,
            "{method}"
        );
    }
}
