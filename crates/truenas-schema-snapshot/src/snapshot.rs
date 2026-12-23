use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::Result;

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
    fs::create_dir_all(directory)?;

    for (name, namespace_methods) in &namespaces {
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(&mut file, namespace_methods)?;
        file.write_all(b"\n")?;
        file.persist(directory.join(format!("{name}.json")))?;
    }

    for entry in directory.read_dir()? {
        let entry = entry?;
        let filename = entry.file_name();
        if let Some(namespace) = filename
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            && !namespaces.contains_key(namespace)
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
