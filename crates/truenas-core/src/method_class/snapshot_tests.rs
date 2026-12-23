use std::{collections::BTreeMap, fs, path::Path};

use serde::Deserialize;

use super::{DERIVED_READS, MethodClass};

const EXCEPTIONS: &[&str] = &[
    "api_key.create",
    "api_key.delete",
    "api_key.update",
    "privilege.become_readonly",
    "support.attach_ticket",
    "support.new_ticket",
];

#[derive(Deserialize)]
struct Method {
    roles: Vec<String>,
}

#[test]
fn derived_reads_match_schema_snapshot() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema-snapshot");
    let mut expected = Vec::new();

    for entry in directory.read_dir().unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            let methods: BTreeMap<String, Method> =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            expected.extend(methods.into_iter().filter_map(|(name, method)| {
                (method.roles.iter().any(|role| role == "READONLY_ADMIN")
                    && !EXCEPTIONS.contains(&name.as_str()))
                .then_some(name)
            }));
        }
    }

    expected.sort_unstable();
    assert_ne!(expected, [] as [String; 0]);
    assert_eq!(DERIVED_READS, expected);
}

#[test]
fn derived_read_lookup_keeps_job_and_secret_reads() {
    for method in ["pool.import_find", "system.advanced.sed_global_password"] {
        assert_eq!(
            MethodClass::lookup(method),
            Some(MethodClass::Read),
            "{method}"
        );
    }

    for method in EXCEPTIONS.iter().copied().chain([
        "failover.disabled.reasons",
        "kmip.config",
        "pool.absent",
    ]) {
        assert_eq!(MethodClass::lookup(method), None, "{method}");
        assert_eq!(
            MethodClass::of(method),
            MethodClass::Destructive,
            "{method}"
        );
    }
}
