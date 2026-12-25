//! External crate paths exposed by the reviewed, schema-enabled library API.

const ALLOWED: &[&str] = &[
    "std",
    "core",
    "alloc",
    "serde",
    "serde_core",
    "serde_json",
    "futures_core",
    "schemars",
    "secrecy",
    "zeroize",
];

fn external_crates(line: &str) -> impl Iterator<Item = &str> {
    // Punctuation such as '<' starts a fresh path inside generic arguments.
    line.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .filter_map(|word| word.trim_start_matches(':').split_once("::"))
        .map(|(root, _path)| root)
        // `u64` is a primitive with an associated function, as in `u64::from`.
        .filter(|root| !matches!(*root, "truenas_core" | "Self" | "u64"))
}

#[test]
fn public_api_uses_only_allowed_crates() {
    for (index, line) in include_str!("../public-api.txt").lines().enumerate() {
        for name in external_crates(line) {
            assert!(
                ALLOWED.contains(&name),
                "public-api.txt:{} exposes {name}: {line}",
                index + 1
            );
        }
    }
}

#[test]
fn finds_external_paths_inside_local_signatures_and_nested_types() {
    let signature = "pub fn truenas_core::config::LogConfig::resolve_level(&self, core::option::Option<tracing_core::metadata::LevelFilter>, tracing_core::metadata::LevelFilter) -> (tracing_core::metadata::LevelFilter, core::option::Option<alloc::string::String>)";
    assert_eq!(
        external_crates(signature).collect::<Vec<_>>(),
        [
            "core",
            "tracing_core",
            "tracing_core",
            "tracing_core",
            "core",
            "alloc"
        ]
    );
}
