use std::assert_matches;
use std::{fs, path::Path, sync::LazyLock};

use schemars::{
    JsonSchema, Schema,
    generate::{Contract, SchemaSettings},
};
use serde_json::{Value, json};

struct FieldException {
    typed_path: &'static str,
    snapshot_name: &'static str,
    shape: Option<Value>,
}

// Both system.info recordings carry signed milliseconds in a $date object.
// Apply shape corrections only after looking up the field and checking optionality.
static EXCEPTIONS: LazyLock<Vec<FieldException>> = LazyLock::new(|| {
    let field = |typed_path, snapshot_name, shape| FieldException {
        typed_path,
        snapshot_name,
        shape,
    };
    vec![
        // Both releases send these dates as millisecond objects.
        field(
            "core.get_jobs.returns.result[].time_started",
            "time_started",
            Some(date_object()),
        ),
        field(
            "core.get_jobs.returns.result[].time_finished",
            "time_finished",
            Some(date_object()),
        ),
        // Both releases return alert times as signed milliseconds.
        field(
            "alert.list.returns.result[].datetime",
            "datetime",
            Some(date_object()),
        ),
        field(
            "alert.list.returns.result[].last_occurrence",
            "last_occurrence",
            Some(date_object()),
        ),
        // Snapshot property names index an open map. Its parsed member is
        // untyped in the schema, so check the exposed type against the recordings.
        field(
            "pool.snapshot.query.returns.result[].creation",
            "properties.*.parsed",
            Some(date_object()),
        ),
        field(
            "pool.snapshot.query.returns.result[].used",
            "properties.*.parsed",
            Some(json!({"type":"integer"})),
        ),
        // Dataset::kind is named "type" by serde and schemars. The snapshot
        // stops at user_properties. Recorded rows verify the nested comment.
        field("pool.dataset.query.returns.result[].type", "type", None),
        field(
            "pool.dataset.query.returns.result[].used",
            "used.parsed",
            Some(json!({"type":"integer"})),
        ),
        field(
            "pool.dataset.query.returns.result[].available",
            "available.parsed",
            Some(json!({"type":"integer"})),
        ),
        field(
            "pool.dataset.query.returns.result[].creation",
            "creation.parsed",
            Some(date_object()),
        ),
        field(
            "pool.dataset.query.returns.result[].quota.parsed",
            "parsed",
            Some(json!({"type":"integer"})),
        ),
        field(
            "pool.dataset.query.returns.result[].readonly.parsed",
            "parsed",
            Some(json!({"type":"boolean"})),
        ),
        field(
            "pool.dataset.query.returns.result[].compression.parsed",
            "parsed",
            Some(json!({"type":"string"})),
        ),
        field(
            "pool.dataset.query.returns.result[].comments",
            "user_properties",
            Some(json!({"type":"string"})),
        ),
        FieldException {
            typed_path: "update.status.returns.result.new_version",
            snapshot_name: "status.new_version.version",
            shape: None,
        },
        FieldException {
            typed_path: "system.info.returns.result.datetime",
            snapshot_name: "datetime",
            shape: Some(date_object()),
        },
        FieldException {
            // Both releases show the completed scan. The live recordings
            // also allow null members (25.10.8) and a null scan (27.0.0-RC.1).
            typed_path: "pool.query.returns.result[].scan",
            snapshot_name: "scan",
            shape: Some(json!({
                "type":"object",
                "properties":{
                    "function":{"type":"string"}, "state":{"type":"string"},
                    "percentage":{"type":"number"}, "errors":{"type":"integer"},
                    "start_time":date_object(), "end_time":date_object()
                },
                "required":[]
            })),
        },
    ]
});

fn date_object() -> Value {
    json!({"type":"object","properties":{"$date":{"type":"integer"}},"required":["$date"]})
}

fn schema<T: JsonSchema>(contract: Contract) -> Schema {
    SchemaSettings::default()
        .with(|settings| {
            settings.contract = contract;
            settings.inline_subschemas = true;
        })
        .into_generator()
        .into_root_schema_for::<T>()
}

pub(super) fn argument<T: JsonSchema>() -> Schema {
    schema::<T>(Contract::Serialize)
}

fn snapshot(method: &str) -> Value {
    let (namespace, _) = method.rsplit_once('.').unwrap();
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema-snapshot")
        .join(format!("{namespace}.json"));
    let mut methods: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    methods.get_mut(method).unwrap().take()
}

pub(super) fn check_method<T: JsonSchema>(method: &str, args: &[(&str, Schema)]) {
    let entry = snapshot(method);
    let accepts = entry["accepts"].as_array().unwrap();
    let (sent, omitted) = accepts.split_at(args.len());
    // This client deliberately leaves the optional lifecycle options object off the wire.
    if matches!(
        method,
        "service.start"
            | "service.stop"
            | "service.restart"
            | "pool.snapshot.delete"
            | "pool.snapshot.rollback"
    ) {
        assert_matches!(omitted, [options] if options["_name_"] == "options" && options["_required_"] == false && options["type"] == "object");
    } else {
        assert!(omitted.is_empty(), "{method}.accepts arity");
    }
    for ((name, typed), named) in args.iter().zip(sent) {
        assert_eq!(named["_name_"], *name, "{method}.accepts positional name");
        compare_named(method, "accepts", typed, named).unwrap_or_else(|error| panic!("{error}"));
    }
    let [result] = entry["returns"].as_array().unwrap().as_slice() else {
        panic!("{method}.returns arity")
    };
    compare_named(
        method,
        "returns",
        &schema::<T>(Contract::Deserialize),
        result,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

fn compare_named(method: &str, side: &str, typed: &Schema, named: &Value) -> Result<(), String> {
    let name = named["_name_"].as_str().unwrap();
    let required = named["_required_"].as_bool().unwrap();
    compare(
        &format!("{method}.{side}.{name}"),
        typed.as_value(),
        named,
        !required,
        None,
    )
}

fn query_variant<'a>(path: &str, variants: &'a [Value]) -> Option<&'a Value> {
    // all() and first() ask for rows, count() asks for an integer.
    // get is never sent. Compare the typed row list to the actual array branch.
    if path.ends_with(".query.returns.result") || path == "core.get_jobs.returns.result" {
        return variants.iter().find(|variant| variant["type"] == "array");
    }
    // Typed projections send only top-level names, one of TrueNAS's select item forms.
    if path.ends_with(".accepts.options.select[]") {
        return variants
            .iter()
            .find(|branch| **branch == json!({"type":"string"}));
    }
    None
}

// TrueNAS writes a nullable type as anyOf with a separate null member.
fn snapshot_shape<'a>(path: &str, snapshot: &'a Value) -> Result<(&'a Value, bool), String> {
    let Some(variants) = snapshot["anyOf"].as_array() else {
        return Ok((snapshot, false));
    };
    if let Some(variant) = query_variant(path, variants) {
        return Ok((variant, false));
    }
    // SMB's EXTERNAL sentinel is already a member of the unrestricted string branch.
    if path.starts_with("sharing.smb.")
        && path.rsplit('.').next() == Some("path")
        && let [a, b] = variants.as_slice()
    {
        for (directory, sentinel) in [(a, b), (b, a)] {
            if directory == &json!({"type":"string"})
                && sentinel == &json!({"type":"string","const":"EXTERNAL","enum":["EXTERNAL"]})
            {
                return Ok((directory, false));
            }
        }
    }
    if path == "pool.snapshot.create.accepts.data"
        && let [a, b] = variants.as_slice()
    {
        for (named, scheduled) in [(a, b), (b, a)] {
            let required = |branch: &Value, member: &str| {
                branch["type"] == "object"
                    && branch["required"].as_array().is_some_and(|keys| {
                        keys.len() == 2
                            && keys.contains(&json!("dataset"))
                            && keys.contains(&json!(member))
                    })
            };
            if required(named, "name") && required(scheduled, "naming_schema") {
                return Ok((named, false));
            }
        }
    }
    if path == "pool.dataset.create.accepts.data"
        && let [a, b] = variants.as_slice()
    {
        for (filesystem, volume) in [(a, b), (b, a)] {
            let discriminator = "/properties/type/const";
            if filesystem.pointer(discriminator) == Some(&json!("FILESYSTEM"))
                && volume.pointer(discriminator) == Some(&json!("VOLUME"))
                && filesystem["type"] == "object"
                && volume["type"] == "object"
            {
                return Ok((filesystem, false));
            }
        }
    }
    if matches!(
        path,
        "pool.dataset.create.accepts.data.quota" | "pool.dataset.update.accepts.data.quota"
    ) && let [a, b] = variants.as_slice()
    {
        for (integer, sentinel) in [(a, b), (b, a)] {
            if integer["type"] == "integer" && sentinel["enum"] == json!([0, null]) {
                return Ok((integer, true));
            }
        }
    }
    if path == "service.update.accepts.id_or_name"
        && let [a, b] = variants.as_slice()
    {
        for (id, name) in [(a, b), (b, a)] {
            if id["type"] == "integer" && name["type"] == "string" {
                return Ok((name, false));
            }
        }
    }
    match variants.as_slice() {
        [left, right] if left["type"] == "null" => Ok((right, true)),
        [left, right] if right["type"] == "null" => Ok((left, true)),
        _ => Err(format!("{path}: unsupported snapshot union {variants:?}")),
    }
}

fn compare(
    path: &str,
    typed: &Value,
    snapshot: &Value,
    optional: bool,
    correction: Option<&Value>,
) -> Result<(), String> {
    if path == "pool.dataset.delete.returns.result" {
        return if typed["type"] == "null" && snapshot["enum"] == json!([null, true]) {
            Ok(())
        } else {
            Err(format!("{path}: expected unit for a true or null response"))
        };
    }
    let (shape, nullable) = snapshot_shape(path, snapshot)?;
    if matches!(
        path,
        "pool.dataset.create.accepts.data.share_type"
            | "pool.dataset.update.accepts.data.readonly"
            | "pool.scrub.scrub.accepts.action"
    ) {
        return compare_optional_enum(path, typed, shape);
    }
    // An Option<Value> permits every JSON value, including null. Its property
    // must also be omittable; that is checked on the containing row below.
    if path == "core.get_jobs.returns.result[].result" {
        if shape.as_object().is_some_and(|s| {
            s.keys()
                .all(|key| matches!(key.as_str(), "_name_" | "_required_"))
        }) && optional
            && (typed == &json!(true)
                || typed
                    .as_object()
                    .is_some_and(|s| s.keys().all(|key| key == "description")))
        {
            return Ok(());
        }
        return Err(format!(
            "{path}: expected optional untyped JSON, found {typed} / {shape}"
        ));
    }
    let typed_kind = &typed["type"];
    let kinds = typed_kind
        .as_array()
        .map_or(std::slice::from_ref(typed_kind), Vec::as_slice);
    if (optional || nullable) && !kinds.iter().any(|kind| kind == "null") {
        return Err(format!("{path}: expected Option"));
    }
    let expected = correction.unwrap_or(shape);
    if expected.as_object().is_some_and(|schema| {
        schema
            .keys()
            .all(|key| matches!(key.as_str(), "_name_" | "_required_"))
    }) {
        return Ok(());
    }
    let kind = expected["type"]
        .as_str()
        .ok_or_else(|| format!("{path}: unsupported snapshot shape {expected}"))?;
    if !kinds.iter().any(|k| k == kind) || kinds.iter().any(|k| k != kind && k != "null") {
        return Err(format!("{path}: expected {kind}, found {typed_kind}"));
    }
    match kind {
        "object" => compare_fields(path, typed, expected),
        "array" => {
            let Some([item]) = expected["items"].as_array().map(Vec::as_slice) else {
                return Err(format!("{path}: expected one snapshot item schema"));
            };
            compare(&format!("{path}[]"), &typed["items"], item, false, None)
        }
        _ => Ok(()),
    }
}

// Schemars represents the optional preset as a nullable union of string constants.
fn compare_optional_enum(path: &str, typed: &Value, snapshot: &Value) -> Result<(), String> {
    let Some([a, b]) = typed["anyOf"].as_array().map(Vec::as_slice) else {
        return Err(format!("{path}: expected Option"));
    };
    for (choices, null) in [(a, b), (b, a)] {
        if null["type"] == "null"
            && snapshot["type"] == "string"
            && let Some(values) = choices["oneOf"].as_array()
            && let Some(allowed) = snapshot["enum"].as_array()
            && !values.is_empty()
            && values.iter().all(|v| {
                v["type"] == "string" && v["const"].is_string() && allowed.contains(&v["const"])
            })
        {
            return Ok(());
        }
    }
    Err(format!("{path}: expected nullable snapshot string presets"))
}

fn compare_fields(path: &str, typed: &Value, snapshot: &Value) -> Result<(), String> {
    if matches!(
        path,
        "pool.snapshot.create.accepts.data"
            | "sharing.smb.create.accepts.data"
            | "sharing.nfs.create.accepts.data"
    ) {
        for required in snapshot["required"].as_array().unwrap() {
            let name = required.as_str().unwrap();
            if typed["properties"].get(name).is_none() {
                return Err(format!("{path}: missing required create parameter {name}"));
            }
        }
    }
    for (name, field) in typed["properties"].as_object().into_iter().flatten() {
        let field_path = format!("{path}.{name}");
        // The created row uses the same property decoders as each listed row.
        let query_row = field_path
            .strip_prefix("pool.dataset.create.returns.result.")
            .or_else(|| field_path.strip_prefix("pool.dataset.update.returns.result."))
            .map(|suffix| format!("pool.dataset.query.returns.result[].{suffix}"))
            .or_else(|| {
                field_path
                    .strip_prefix("pool.snapshot.create.returns.result.")
                    .map(|suffix| format!("pool.snapshot.query.returns.result[].{suffix}"))
            });
        let exception = EXCEPTIONS
            .iter()
            .find(|entry| entry.typed_path == query_row.as_deref().unwrap_or(&field_path));
        let wire_name = exception.map_or(name.as_str(), |entry| entry.snapshot_name);
        let mut expected = snapshot;
        let mut optional = false;
        for segment in wire_name.split('.') {
            let (parent, nullable) = snapshot_shape(&field_path, expected)?;
            expected = if segment == "*" {
                parent.get("additionalProperties")
            } else {
                parent["properties"].get(segment)
            }
            .ok_or_else(|| format!("{field_path}: missing snapshot field {wire_name}"))?;
            let required = expected["_required_"].as_bool().unwrap_or_else(|| {
                parent["required"]
                    .as_array()
                    .is_some_and(|names| names.iter().any(|n| n == segment))
            });
            optional |= nullable || !required;
        }
        if (path == "core.get_jobs.returns.result[]" && name == "result")
            || matches!(
                path,
                "pool.dataset.create.accepts.data"
                    | "pool.dataset.update.accepts.data"
                    | "sharing.smb.create.accepts.data"
                    | "sharing.smb.update.accepts.data"
                    | "sharing.nfs.update.accepts.data"
                    | "sharing.nfs.create.accepts.data"
                    | "pool.dataset.delete.accepts.options"
                    | "pool.snapshot.create.accepts.data"
            )
        {
            let typed_required = typed["required"]
                .as_array()
                .is_some_and(|keys| keys.contains(&json!(name)));
            if typed_required == optional {
                return Err(format!("{field_path}: required field mismatch"));
            }
        }
        compare(
            &field_path,
            field,
            expected,
            optional,
            exception.and_then(|entry| entry.shape.as_ref()),
        )?;
    }
    Ok(())
}

fn system_result<T: JsonSchema>() -> Result<(), String> {
    compare_named(
        "system.info",
        "returns",
        &schema::<T>(Contract::Deserialize),
        &snapshot("system.info")["returns"][0],
    )
}

#[test]
fn dataset_exceptions_require_their_snapshot_members() {
    let method = "pool.dataset.query";
    let result = &snapshot(method)["returns"][0];
    let (array, _) = snapshot_shape("pool.dataset.query.returns.result", result).unwrap();
    let typed = schema::<crate::Dataset>(Contract::Deserialize);
    let path = "pool.dataset.query.returns.result[]";
    for (parent, member, expected) in [
        (
            "/properties/used/properties",
            "parsed",
            "used: missing snapshot field used.parsed",
        ),
        (
            "/properties/quota/properties",
            "parsed",
            "quota.parsed: missing snapshot field parsed",
        ),
        (
            "/properties",
            "user_properties",
            "comments: missing snapshot field user_properties",
        ),
        ("/properties", "type", "type: missing snapshot field type"),
    ] {
        let mut row = array["items"][0].clone();
        row.pointer_mut(parent)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(member)
            .unwrap();
        assert_eq!(
            compare_fields(path, typed.as_value(), &row).unwrap_err(),
            format!("{path}.{expected}")
        );
    }
}

#[test]
fn rejects_misnamed_field() {
    #[derive(JsonSchema, serde::Serialize)]
    struct Misnamed {
        host_name: String,
    }
    assert_eq!(
        system_result::<Misnamed>().unwrap_err(),
        "system.info.returns.result.host_name: missing snapshot field host_name"
    );
}

#[test]
fn rejects_non_option_for_nullable_field() {
    #[derive(JsonSchema, serde::Serialize)]
    struct NonNullable {
        system_serial: String,
    }
    assert_eq!(
        system_result::<NonNullable>().unwrap_err(),
        "system.info.returns.result.system_serial: expected Option"
    );
}

#[test]
fn checks_array_type_before_skipping_empty_item_schema() {
    #[derive(JsonSchema, serde::Serialize)]
    struct WrongLoad {
        loadavg: f64,
    }
    assert_eq!(
        system_result::<WrongLoad>().unwrap_err(),
        r#"system.info.returns.result.loadavg: expected array, found "number""#
    );
}

#[test]
fn checks_option_on_optional_argument_fields() {
    #[derive(JsonSchema, serde::Serialize)]
    struct Required {
        allow_duplicate_serials: bool,
    }
    #[derive(JsonSchema, serde::Serialize)]
    struct Optional {
        allow_duplicate_serials: Option<bool>,
    }
    let entry = snapshot("pool.create");
    let arg = &entry["accepts"][0];
    let check = |typed: Schema| compare_named("pool.create", "accepts", &typed, arg);
    assert_eq!(
        check(argument::<Required>()).unwrap_err(),
        "pool.create.accepts.data.allow_duplicate_serials: expected Option"
    );
    check(argument::<Optional>()).unwrap();
}

#[test]
fn filesystem_create_contract_rejects_changed_fields_and_union_members() {
    let method = "pool.dataset.create";
    let data = &snapshot(method)["accepts"][0];
    let typed = argument::<crate::NewDataset>();
    let check = |schema: &Value| compare_named(method, "accepts", &typed, schema);
    let mut reversed = data.clone();
    reversed["anyOf"].as_array_mut().unwrap().reverse();
    check(&reversed).unwrap();
    for (path, bad, expected) in [
        (
            "/properties/quota/anyOf/0/type",
            json!("string"),
            "data.quota: unsupported snapshot union",
        ),
        (
            "/properties/name/_required_",
            json!(false),
            "data.name: required field mismatch",
        ),
        (
            "/properties/share_type/enum",
            json!(["SMB", "NFS"]),
            "data.share_type: expected nullable snapshot string presets",
        ),
        (
            "/properties/type/const",
            json!("VOLUME"),
            "data: unsupported snapshot union",
        ),
    ] {
        let mut changed = data.clone();
        let filesystem = changed["anyOf"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|b| b["properties"]["type"]["const"] == "FILESYSTEM")
            .unwrap();
        *filesystem.pointer_mut(path).unwrap() = bad;
        assert!(
            check(&changed)
                .unwrap_err()
                .starts_with(&format!("{method}.accepts.{expected}"))
        );
    }
}

#[test]
fn snapshot_create_contract_requires_dataset_and_name() {
    let method = "pool.snapshot.create";
    let mut data = snapshot(method)["accepts"][0].clone();
    data["anyOf"].as_array_mut().unwrap().reverse();
    let typed = argument::<crate::NewSnapshot>();
    compare_named(method, "accepts", &typed, &data).unwrap();
    let mut missing = typed.clone();
    missing
        .as_object_mut()
        .unwrap()
        .get_mut("properties")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("name");
    assert!(
        compare_named(method, "accepts", &missing, &data)
            .unwrap_err()
            .contains("required create parameter name")
    );
    data["anyOf"][1]["properties"]["dataset"]["type"] = json!("integer");
    assert!(
        compare_named(method, "accepts", &typed, &data)
            .unwrap_err()
            .contains("expected integer")
    );
}
