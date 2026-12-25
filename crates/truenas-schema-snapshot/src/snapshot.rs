use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::{Result, with_path};

type Namespace = BTreeMap<String, Method>;

#[derive(Deserialize, Serialize)]
struct Method {
    accepts: Vec<NamedSchema>,
    returns: Vec<NamedSchema>,
    roles: BTreeSet<String>,
}

#[derive(Deserialize, Serialize)]
struct NamedSchema {
    #[serde(rename = "_name_")]
    name: String,
    #[serde(rename = "_required_")]
    required: bool,
    #[serde(flatten)]
    schema: Schema,
}

// The wire schema contains defaults and prose. Serialize only these structural keywords,
// keeping property maps separate so a field named "description" or "title" still survives.
#[derive(Deserialize, Serialize)]
struct Schema {
    #[serde(rename = "_name_", skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(rename = "_required_", skip_serializing_if = "Option::is_none")]
    is_required: Option<bool>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    values: Option<Vec<Literal>>,
    #[serde(rename = "const", skip_serializing_if = "Option::is_none")]
    constant: Option<Literal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<BTreeMap<String, Schema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required: Option<BTreeSet<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Vec<Schema>>,
    #[serde(rename = "prefixItems", skip_serializing_if = "Option::is_none")]
    prefix_items: Option<Vec<Schema>>,
    #[serde(rename = "anyOf", skip_serializing_if = "Option::is_none")]
    any_of: Option<Vec<Schema>>,
    #[serde(rename = "oneOf", skip_serializing_if = "Option::is_none")]
    one_of: Option<Vec<Schema>>,
    #[serde(
        rename = "additionalProperties",
        skip_serializing_if = "Option::is_none"
    )]
    additional_properties: Option<AdditionalProperties>,
    #[serde(rename = "patternProperties", skip_serializing_if = "Option::is_none")]
    pattern_properties: Option<BTreeMap<String, Schema>>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Literal {
    Boolean(bool),
    Number(Number),
    String(String),
    Null,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum AdditionalProperties {
    Allowed(bool),
    Schema(Box<Schema>),
}

fn enterprise_method(method: &str) -> bool {
    // Reviewed at the upstream TS-25.10.8 tag. The headed enclosure2 service is private.
    // The public enclosure.label service is defined separately.
    ["enclosure2.", "failover.", "kmip."]
        .iter()
        .any(|prefix| method.starts_with(prefix))
        || matches!(
            method,
            "system.feature_enabled"
                | "system.license_update"
                | "system.product_type"
                | "system.release_notes_url"
                | "system.version"
                | "system.version_short"
        )
}

fn partition(methods: Value) -> Result<BTreeMap<String, Namespace>> {
    let methods = serde_json::from_value::<BTreeMap<String, Value>>(methods)?;
    let mut namespaces = BTreeMap::<String, Namespace>::new();
    for (method, data) in methods {
        if enterprise_method(&method) {
            continue;
        }
        let (namespace, _) = method.rsplit_once('.').ok_or("method has no namespace")?;
        if !method.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        }) {
            return Err("invalid method name in TrueNAS schema".into());
        }
        let entry = serde_json::from_value(data)
            .map_err(|error| format!("invalid schema for {method}: {error}"))?;
        namespaces
            .entry(namespace.to_owned())
            .or_default()
            .insert(method, entry);
    }
    if namespaces.is_empty() {
        return Err("the TrueNAS schema contains no capturable methods".into());
    }
    Ok(namespaces)
}

pub(super) fn write(directory: &Path, methods: Value) -> Result<()> {
    let namespaces = partition(methods)?;
    with_path(directory, fs::create_dir_all(directory))?;

    for (name, namespace_methods) in &namespaces {
        let path = directory.join(format!("{name}.json"));
        let mut file = with_path(directory, tempfile::NamedTempFile::new_in(directory))?;
        with_path(
            &path,
            serde_json::to_writer_pretty(&mut file, namespace_methods),
        )?;
        with_path(&path, file.write_all(b"\n"))?;
        with_path(&path, file.persist(&path))?;
    }

    for entry in with_path(directory, directory.read_dir())? {
        let entry = with_path(directory, entry)?;
        let filename = entry.file_name();
        if let Some(namespace) = filename
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            && !namespaces.contains_key(namespace)
        {
            with_path(&entry.path(), fs::remove_file(entry.path()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn method(description: &str) -> Value {
        json!({
            "description": description,
            "accepts": [{"_name_": "id", "_required_": true, "type": "integer", "default": 1}],
            "returns": [],
            "roles": ["READONLY_ADMIN"],
        })
    }

    #[test]
    fn partition_groups_by_namespace_and_leaves_out_enterprise_methods() {
        let namespaces = partition(json!({
            "pool.query": method("a"),
            "pool.dataset.query": method("b"),
            "pool.dataset.create": method("c"),
            "failover.status": method("d"),
            "system.version": method("e"),
        }))
        .unwrap();
        let methods: Vec<_> = namespaces
            .iter()
            .map(|(name, methods)| (name.as_str(), methods.keys().cloned().collect::<Vec<_>>()))
            .collect();
        assert_eq!(
            methods,
            [
                ("pool", vec!["pool.query".to_owned()]),
                (
                    "pool.dataset",
                    vec!["pool.dataset.create".into(), "pool.dataset.query".into()]
                ),
            ]
        );
    }

    #[test]
    fn partition_refuses_names_that_are_unsafe_as_files_and_empty_schemas() {
        for (methods, expected) in [
            (json!({"ping": method("a")}), "method has no namespace"),
            (json!({"../pool.query": method("a")}), "invalid method name"),
            (json!({"pool/x.query": method("a")}), "invalid method name"),
            (
                json!({"pool.query": {"accepts": 1}}),
                "invalid schema for pool.query",
            ),
            (json!({"kmip.config": method("a")}), "no capturable methods"),
        ] {
            let error = partition(methods).err().unwrap().to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn write_replaces_the_snapshot_and_keeps_only_structural_keywords() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("removed.json"), "{}").unwrap();
        fs::write(directory.path().join("README.md"), "kept").unwrap();

        write(directory.path(), json!({"pool.query": method("prose")})).unwrap();

        let mut files: Vec<_> = directory
            .path()
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(files, ["README.md", "pool.json"]);
        let written = fs::read_to_string(directory.path().join("pool.json")).unwrap();
        assert!(written.ends_with("}\n"));
        assert_eq!(
            serde_json::from_str::<Value>(&written).unwrap(),
            json!({"pool.query": {
                "accepts": [{"_name_": "id", "_required_": true, "type": "integer"}],
                "returns": [],
                "roles": ["READONLY_ADMIN"],
            }})
        );
    }

    #[test]
    fn a_failed_write_names_the_path() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let directory = file.path().join("schema-snapshot");
        let error = write(&directory, json!({"pool.query": method("a")})).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with(&directory.display().to_string()),
            "{error}"
        );
    }
}
