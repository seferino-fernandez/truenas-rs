//! Checked translations from printed field names to `TrueNAS` queries.

use std::fmt::Display;

use serde_json::{Value, json};

use super::{Filter, QueryError};

/// Representation of the printed field and its filter operand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FieldType {
    /// A string compared in byte order.
    Text,
    /// A JSON number.
    Number,
    /// An unsigned count of bytes.
    Size,
    /// A JSON boolean.
    Boolean,
    /// A list of strings, filtered by member.
    List,
    /// A time filtered using the specified wire representation.
    Time(TimeFormat),
    /// A structured field with no comparison operators.
    Object,
}

/// The time representations accepted by different `TrueNAS` methods.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TimeFormat {
    /// A JSON date object holding epoch milliseconds.
    Milliseconds,
    /// Epoch seconds as a string.
    SecondsText,
    /// ISO text without its UTC suffix.
    ZoneLess,
}

/// Policy for ordering a field.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Sort {
    /// Send the plain sort path.
    Plain,
    /// Place nulls after all other values.
    NullsLast,
    /// Refuse before sending and explain why.
    Refused(&'static str),
}

/// Translation and capabilities of one printed field.
pub(crate) struct Field {
    /// Printed name.
    pub(crate) name: &'static str,
    /// Filter path on the server.
    pub(crate) filter_path: &'static str,
    /// Sort path on the server.
    pub(crate) sort_path: &'static str,
    /// Type of the printed value.
    pub(crate) kind: FieldType,
    /// Whether filters are supported.
    pub(crate) filterable: bool,
    /// Whether and how this field sorts.
    pub(crate) sort: Sort,
    /// Whether comparisons need an explicit null guard.
    pub(crate) nullable: bool,
    /// Reason to refuse inequality on a field with missing properties.
    pub(crate) refuse_ne: Option<&'static str>,
}

impl Field {
    pub(crate) const fn plain(
        name: &'static str,
        kind: FieldType,
        filterable: bool,
        sort: Sort,
        nullable: bool,
    ) -> Self {
        Self {
            name,
            filter_path: name,
            sort_path: name,
            kind,
            filterable,
            sort,
            nullable,
            refuse_ne: None,
        }
    }
}

/// Printed fields for one typed record.
///
/// # Examples
///
/// ```
/// use truenas_core::{Dataset, query::Queryable};
///
/// # fn main() -> Result<(), truenas_core::query::QueryError> {
/// assert_eq!(Dataset::FIELDS.sort("-used")?, "-used.parsed");
/// assert!(Dataset::FIELDS.sort("quota").is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct FieldMap(pub(crate) &'static [Field]);

impl FieldMap {
    /// Lists the printed names accepted in a filter.
    pub fn filter_names(self) -> impl Iterator<Item = &'static str> {
        self.0.iter().filter(|f| f.filterable).map(|f| f.name)
    }

    /// Lists the printed names accepted as a sort key.
    pub fn sort_names(self) -> impl Iterator<Item = &'static str> {
        self.0
            .iter()
            .filter(|f| !matches!(f.sort, Sort::Refused(_)))
            .map(|f| f.name)
    }

    /// Joins the names accepted in a filter as an English list, such as `id, name or path`.
    pub fn filter_list(self) -> String {
        or_list(self.filter_names())
    }

    /// Joins the names accepted as a sort key as an English list, such as `id, name or path`.
    pub fn sort_list(self) -> String {
        or_list(self.sort_names())
    }

    /// Describes a refused filter and names the fields that accept filters.
    pub fn filter_error(self, reason: &str) -> String {
        format!(
            "{reason}. Filter by {}.",
            self.filter_names().collect::<Vec<_>>().join(", ")
        )
    }

    fn filter_field(self, name: &str) -> Result<&'static Field, QueryError> {
        self.0
            .iter()
            .find(|f| f.name == name && f.filterable)
            .ok_or_else(|| QueryError::UnsupportedFilterField {
                field: name.to_owned(),
                allowed: self.filter_names().collect(),
            })
    }

    fn invalid_filter(self, name: &str, reason: impl Into<String>) -> QueryError {
        QueryError::InvalidFilter {
            field: name.to_owned(),
            reason: reason.into(),
            allowed: self.filter_names().collect(),
        }
    }

    fn apply_filter(
        self,
        field: &'static Field,
        op: &str,
        value: Value,
    ) -> Result<Vec<Filter>, QueryError> {
        if op == "!="
            && let Some(reason) = field.refuse_ne
        {
            return Err(self.invalid_filter(field.name, reason));
        }
        let (operator, operand) = field.kind.operand(op, value).map_err(|reason| {
            self.invalid_filter(field.name, format!("{} {reason}", field.name))
        })?;
        let mut terms = Vec::new();
        if field.nullable && matches!(op, "<" | ">") {
            terms.push(Filter::ne(field.filter_path, Value::Null));
        }
        terms.push(Filter::op(field.filter_path, operator, operand));
        Ok(terms)
    }

    /// Checks a typed operand and emits the ordered wire terms.
    ///
    /// # Errors
    /// Returns [`QueryError::UnsupportedFilterField`] for a name that cannot be filtered,
    /// or [`QueryError::InvalidFilter`] for a refused operator or value.
    pub fn filter(self, name: &str, op: &str, value: Value) -> Result<Vec<Filter>, QueryError> {
        let field = self.filter_field(name)?;
        self.apply_filter(field, op, value)
    }

    /// Parses a text operand according to the field's type and emits the ordered wire terms.
    ///
    /// # Errors
    /// Returns [`QueryError::UnsupportedFilterField`] for a name that cannot be filtered,
    /// or [`QueryError::InvalidFilter`] for a refused operator or an operand that does not
    /// parse, including any error from `parse_size`.
    pub fn filter_text<E: Display>(
        self,
        name: &str,
        op: &str,
        raw: &str,
        parse_size: impl FnOnce(&str) -> Result<u64, E>,
    ) -> Result<Vec<Filter>, QueryError> {
        let field = self.filter_field(name)?;
        let value = match field.kind {
            FieldType::Number => {
                Value::Number(raw.parse::<serde_json::Number>().map_err(|_invalid| {
                    self.invalid_filter(name, format!("{name} requires a number"))
                })?)
            }
            FieldType::Boolean => Value::Bool(raw.parse::<bool>().map_err(|_invalid| {
                self.invalid_filter(name, format!("{name} requires true or false"))
            })?),
            FieldType::Size => Value::from(
                parse_size(raw).map_err(|reason| self.invalid_filter(name, reason.to_string()))?,
            ),
            FieldType::Text | FieldType::List | FieldType::Time(_) | FieldType::Object => {
                Value::from(raw)
            }
        };
        self.apply_filter(field, op, value)
    }

    /// Returns the wire sort key for a printed name, optionally prefixed with `-`.
    ///
    /// # Errors
    /// Returns [`QueryError::InvalidSort`], listing the supported names, for an unknown or
    /// unsortable field.
    pub fn sort(self, key: &str) -> Result<String, QueryError> {
        let (direction, name) = key.strip_prefix('-').map_or(("", key), |name| ("-", name));
        let reason = match self.0.iter().find(|f| f.name == name) {
            Some(field) => match field.sort {
                Sort::Plain => return Ok(format!("{direction}{}", field.sort_path)),
                Sort::NullsLast => return Ok(format!("nulls_last:{direction}{}", field.sort_path)),
                Sort::Refused(reason) => reason,
            },
            None => "unknown field",
        };
        Err(QueryError::InvalidSort {
            field: name.to_owned(),
            reason,
            allowed: self.sort_names().collect(),
        })
    }
}

fn or_list(names: impl Iterator<Item = &'static str>) -> String {
    let names = names.collect::<Vec<_>>();
    match names.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

impl FieldType {
    fn operand(self, op: &str, value: Value) -> Result<(&str, Value), &'static str> {
        let equality = matches!(op, "=" | "!=");
        let ordered = matches!(op, ">" | "<");
        match self {
            Self::Text if (equality || ordered || op == "^") && value.is_string() => {}
            Self::Text => return Err("takes =, !=, >, < or ^ with text"),
            Self::Number if (equality || ordered) && value.is_number() => {}
            Self::Number => return Err("takes =, !=, > or < with a number"),
            Self::Size if (equality || ordered) && value.is_u64() => {}
            Self::Size => return Err("takes =, !=, > or < with nonnegative integer bytes"),
            Self::Boolean if equality && value.is_boolean() => {}
            Self::Boolean => return Err("takes = or != with true or false"),
            Self::List if equality && value.is_string() => {
                return Ok((if op == "=" { "rin" } else { "rnin" }, value));
            }
            Self::List => return Err("takes = or != with one text member"),
            Self::Time(format) if ordered => {
                let date = value
                    .as_str()
                    .and_then(|s| format.translate(s, op))
                    .ok_or("takes an RFC 3339 UTC timestamp")?;
                return Ok((op, date));
            }
            Self::Time(_) => return Err("takes > or < with an RFC 3339 UTC timestamp"),
            Self::Object => return Err("cannot be filtered"),
        }
        Ok((op, value))
    }
}

impl TimeFormat {
    fn translate(self, text: &str, op: &str) -> Option<Value> {
        let truncated = truncate_subnanosecond(text);
        let parsed = truncated.as_deref().unwrap_or(text);
        let pieces = jiff::fmt::temporal::DateTimeParser::new()
            .parse_pieces(parsed)
            .ok()?;
        let is_utc = match pieces.offset()? {
            jiff::fmt::temporal::PiecesOffset::Zulu => true,
            jiff::fmt::temporal::PiecesOffset::Numeric(numeric) => {
                numeric.offset() == jiff::tz::Offset::UTC
            }
            _ => false,
        };
        if !is_utc || pieces.time_zone_annotation().is_some() {
            return None;
        }
        let date: jiff::Timestamp = parsed.parse().ok()?;
        match self {
            Self::Milliseconds => {
                let bound = strict_time_bound(date, 1_000_000, op, text);
                Some(json!({"$date": i64::try_from(bound).ok()?}))
            }
            Self::SecondsText => Some(json!(
                strict_time_bound(date, 1_000_000_000, op, text).to_string()
            )),
            Self::ZoneLess => Some(json!(date.to_string().strip_suffix('Z')?)),
        }
    }
}

/// Truncates fractional seconds past 9 digits so `jiff`'s nanosecond parser accepts
/// arbitrary-precision RFC 3339 strings while `has_subnanosecond_fraction` inspects the original.
fn truncate_subnanosecond(text: &str) -> Option<String> {
    let dot = text.rfind('.')?;
    let after_dot = text.get(dot.checked_add(1)?..)?;
    let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
    if digits <= 9 {
        return None;
    }
    let keep_end = dot.checked_add(1)?.checked_add(9)?;
    let suffix_start = dot.checked_add(1)?.checked_add(digits)?;
    Some(format!(
        "{}{}",
        text.get(..keep_end)?,
        text.get(suffix_start..)?
    ))
}

fn strict_time_bound(date: jiff::Timestamp, nanos_per_unit: i128, op: &str, text: &str) -> i128 {
    let nanos = date.as_nanosecond();
    let floor = nanos.div_euclid(nanos_per_unit);
    // For whole-unit rows, strict less-than needs the ceiling of a fractional bound.
    if op == "<" && (nanos.rem_euclid(nanos_per_unit) != 0 || has_subnanosecond_fraction(text)) {
        return floor.saturating_add(1);
    }
    floor
}

// The timestamp parser truncates fractional digits after the ninth.
fn has_subnanosecond_fraction(text: &str) -> bool {
    text.rsplit_once('.').is_some_and(|(_, fraction)| {
        fraction
            .bytes()
            .take_while(u8::is_ascii_digit)
            .skip(9)
            .any(|digit| digit != b'0')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUOTA: Field = Field {
        name: "quota",
        filter_path: "quota.parsed",
        sort_path: "quota.parsed",
        kind: FieldType::Size,
        filterable: true,
        sort: Sort::Refused("nullable"),
        nullable: true,
        refuse_ne: None,
    };
    const DATASETS: FieldMap = FieldMap(&[
        QUOTA,
        Field {
            name: "mountpoint",
            filter_path: "mountpoint",
            sort_path: "mountpoint",
            kind: FieldType::Text,
            sort: Sort::NullsLast,
            ..QUOTA
        },
        Field {
            name: "comments",
            filter_path: "user_properties.comments.parsed",
            kind: FieldType::Text,
            refuse_ne: Some("TrueNAS skips datasets with no comment"),
            ..QUOTA
        },
        Field {
            name: "networks",
            filter_path: "networks",
            kind: FieldType::List,
            ..QUOTA
        },
    ]);

    #[test]
    fn structured_query_errors_preserve_exact_messages() {
        assert_eq!(
            DATASETS.filter("bogus", "=", json!("a")).unwrap_err(),
            QueryError::UnsupportedFilterField {
                field: "bogus".into(),
                allowed: vec!["quota", "mountpoint", "comments", "networks"],
            }
        );
        assert_eq!(
            DATASETS
                .filter("bogus", "=", json!("a"))
                .unwrap_err()
                .to_string(),
            "Cannot filter by \"bogus\". Filter by quota, mountpoint, comments, networks."
        );
        assert_eq!(
            DATASETS.filter("comments", "!=", json!("a")).unwrap_err(),
            QueryError::InvalidFilter {
                field: "comments".into(),
                reason: "TrueNAS skips datasets with no comment".into(),
                allowed: vec!["quota", "mountpoint", "comments", "networks"],
            }
        );
        assert_eq!(
            DATASETS
                .filter("comments", "!=", json!("a"))
                .unwrap_err()
                .to_string(),
            "TrueNAS skips datasets with no comment. Filter by quota, mountpoint, comments, networks."
        );
        assert_eq!(
            DATASETS.filter("networks", "=", json!(["a"])).unwrap_err(),
            QueryError::InvalidFilter {
                field: "networks".into(),
                reason: "networks takes = or != with one text member".into(),
                allowed: vec!["quota", "mountpoint", "comments", "networks"],
            }
        );
        assert_eq!(
            DATASETS
                .filter("networks", "=", json!(["a"]))
                .unwrap_err()
                .to_string(),
            "networks takes = or != with one text member. Filter by quota, mountpoint, comments, networks."
        );
        assert_eq!(
            DATASETS.sort("-quota").unwrap_err(),
            QueryError::InvalidSort {
                field: "quota".into(),
                reason: "nullable",
                allowed: vec!["mountpoint"],
            }
        );
        assert_eq!(
            DATASETS.sort("-quota").unwrap_err().to_string(),
            "Cannot sort by \"quota\" (nullable). Sort by mountpoint."
        );
        assert_eq!(
            DATASETS.sort("missing").unwrap_err(),
            QueryError::InvalidSort {
                field: "missing".into(),
                reason: "unknown field",
                allowed: vec!["mountpoint"],
            }
        );
        assert_eq!(
            DATASETS.sort("missing").unwrap_err().to_string(),
            "Cannot sort by \"missing\" (unknown field). Sort by mountpoint."
        );
    }

    #[test]
    fn filter_text_parses_typed_operands_and_reports_exact_errors() {
        const FIELDS: FieldMap = FieldMap(&[
            Field::plain("id", FieldType::Number, true, Sort::Plain, false),
            Field::plain("enabled", FieldType::Boolean, true, Sort::Plain, false),
            QUOTA,
            Field::plain("name", FieldType::Text, true, Sort::Plain, false),
            Field::plain("networks", FieldType::List, true, Sort::Plain, false),
            Field {
                name: "creation",
                filter_path: "creation.parsed",
                sort_path: "creation.parsed",
                kind: FieldType::Time(TimeFormat::Milliseconds),
                sort: Sort::Plain,
                nullable: false,
                ..QUOTA
            },
        ]);
        let parse_size = |raw: &str| {
            raw.strip_suffix("KiB")
                .and_then(|n| n.parse::<u64>().ok())
                .map(|n| n * 1024)
                .ok_or("bad size")
        };

        for (name, op, raw, expected) in [
            ("id", ">", "42", json!([["id", ">", 42]])),
            ("enabled", "=", "true", json!([["enabled", "=", true]])),
            (
                "quota",
                "<",
                "2KiB",
                json!([["quota.parsed", "!=", null], ["quota.parsed", "<", 2048]]),
            ),
            ("name", "^", "tank", json!([["name", "^", "tank"]])),
            (
                "networks",
                "=",
                "10.0.0.0/8",
                json!([["networks", "rin", "10.0.0.0/8"]]),
            ),
            (
                "creation",
                ">",
                "1970-01-01T00:00:01.5Z",
                json!([["creation.parsed", ">", {"$date": 1500}]]),
            ),
        ] {
            assert_eq!(
                json!(FIELDS.filter_text(name, op, raw, parse_size).unwrap()),
                expected,
                "{name} {op} {raw}"
            );
        }

        let allowed = "Filter by id, enabled, quota, name, networks, creation.";
        for (name, raw, expected_prefix) in [
            ("id", "abc", "id requires a number."),
            ("enabled", "yes", "enabled requires true or false."),
            ("quota", "nope", "bad size."),
            ("missing", "x", "Cannot filter by \"missing\"."),
        ] {
            assert_eq!(
                FIELDS
                    .filter_text(name, "=", raw, parse_size)
                    .unwrap_err()
                    .to_string(),
                format!("{expected_prefix} {allowed}"),
                "{name}={raw}"
            );
        }
    }

    #[test]
    fn properties_null_guards_and_membership_translate_to_wire_terms() {
        for (name, op, value, terms) in [
            (
                "quota",
                "<",
                json!(1024),
                json!([["quota.parsed", "!=", null], ["quota.parsed", "<", 1024]]),
            ),
            (
                "mountpoint",
                ">",
                json!("/mnt"),
                json!([["mountpoint", "!=", null], ["mountpoint", ">", "/mnt"]]),
            ),
            (
                "comments",
                "^",
                json!("a"),
                json!([["user_properties.comments.parsed", "^", "a"]]),
            ),
            (
                "networks",
                "=",
                json!("10.1.0.0/16"),
                json!([["networks", "rin", "10.1.0.0/16"]]),
            ),
            (
                "networks",
                "!=",
                json!("10.1.0.0/16"),
                json!([["networks", "rnin", "10.1.0.0/16"]]),
            ),
        ] {
            assert_eq!(json!(DATASETS.filter(name, op, value).unwrap()), terms);
        }
        assert!(
            DATASETS
                .filter("networks", "=", json!(["a"]))
                .unwrap_err()
                .to_string()
                .contains("one text member")
        );
        assert!(
            DATASETS
                .filter("comments", "!=", json!("a"))
                .unwrap_err()
                .to_string()
                .contains("skips datasets")
        );
        assert!(
            DATASETS
                .sort("quota")
                .unwrap_err()
                .to_string()
                .contains("nullable")
        );
        assert_eq!(
            DATASETS.sort("mountpoint").unwrap(),
            "nulls_last:mountpoint"
        );
        assert_eq!(
            DATASETS.sort("-mountpoint").unwrap(),
            "nulls_last:-mountpoint"
        );
    }

    #[test]
    fn times_use_operation_specific_paths_and_wire_encodings() {
        const CREATION: Field = Field {
            name: "creation",
            filter_path: "creation.parsed",
            sort_path: "creation.parsed",
            kind: FieldType::Time(TimeFormat::Milliseconds),
            sort: Sort::Plain,
            nullable: false,
            ..QUOTA
        };
        let snapshots = FieldMap(&[Field {
            filter_path: "properties.creation.rawvalue",
            sort_path: "properties.creation.parsed",
            kind: FieldType::Time(TimeFormat::SecondsText),
            ..CREATION
        }]);
        let jobs = FieldMap(&[Field {
            name: "time_started",
            filter_path: "time_started.$date",
            sort_path: "time_started",
            kind: FieldType::Time(TimeFormat::ZoneLess),
            ..CREATION
        }]);
        for (map, name, terms) in [
            (
                FieldMap(&[CREATION]),
                "creation",
                json!([["creation.parsed",">",{"$date":1500}]]),
            ),
            (
                snapshots,
                "creation",
                json!([["properties.creation.rawvalue", ">", "1"]]),
            ),
            (
                jobs,
                "time_started",
                json!([["time_started.$date", ">", "1970-01-01T00:00:01.5"]]),
            ),
        ] {
            assert_eq!(
                json!(
                    map.filter(name, ">", json!("1970-01-01T00:00:01.5Z"))
                        .unwrap()
                ),
                terms
            );
            for (op, date) in [
                ("=", "1970-01-01T00:00:00Z"),
                ("<", "2025-02-29T00:00:00Z"),
                (">", "2025-01-01T01:00:00+01:00"),
            ] {
                assert!(
                    map.filter(name, op, json!(date))
                        .unwrap_err()
                        .to_string()
                        .contains("RFC 3339 UTC")
                );
            }
        }
        assert_eq!(
            snapshots.sort("-creation").unwrap(),
            "-properties.creation.parsed"
        );
    }

    #[test]
    fn strict_time_filters_preserve_seconds_boundaries() {
        const TIMES: FieldMap = FieldMap(&[Field {
            name: "creation",
            filter_path: "creation.rawvalue",
            kind: FieldType::Time(TimeFormat::SecondsText),
            nullable: false,
            ..QUOTA
        }]);
        for (op, date, terms) in [
            (
                "<",
                "1970-01-01T00:00:01.5Z",
                json!([["creation.rawvalue", "<", "2"]]),
            ),
            (
                ">",
                "1970-01-01T00:00:01.5Z",
                json!([["creation.rawvalue", ">", "1"]]),
            ),
            (
                "<",
                "1970-01-01T00:00:01Z",
                json!([["creation.rawvalue", "<", "1"]]),
            ),
            (
                ">",
                "1970-01-01T00:00:01Z",
                json!([["creation.rawvalue", ">", "1"]]),
            ),
            (
                "<",
                "1970-01-01T00:00:01.0000000001Z",
                json!([["creation.rawvalue", "<", "2"]]),
            ),
            (
                "<",
                "1969-12-31T23:59:59.5Z",
                json!([["creation.rawvalue", "<", "0"]]),
            ),
            (
                ">",
                "1969-12-31T23:59:59.5Z",
                json!([["creation.rawvalue", ">", "-1"]]),
            ),
        ] {
            assert_eq!(
                json!(TIMES.filter("creation", op, json!(date)).unwrap()),
                terms,
                "{op} {date}"
            );
        }
    }

    #[test]
    fn strict_time_filters_preserve_milliseconds_boundaries() {
        const TIMES: FieldMap = FieldMap(&[Field {
            name: "creation",
            filter_path: "creation.parsed",
            kind: FieldType::Time(TimeFormat::Milliseconds),
            nullable: false,
            ..QUOTA
        }]);
        for (op, date, terms) in [
            (
                "<",
                "1970-01-01T00:00:00.0015Z",
                json!([["creation.parsed", "<", {"$date": 2}]]),
            ),
            (
                ">",
                "1970-01-01T00:00:00.0015Z",
                json!([["creation.parsed", ">", {"$date": 1}]]),
            ),
            (
                "<",
                "1970-01-01T00:00:00.001Z",
                json!([["creation.parsed", "<", {"$date": 1}]]),
            ),
            (
                ">",
                "1970-01-01T00:00:00.001Z",
                json!([["creation.parsed", ">", {"$date": 1}]]),
            ),
            (
                "<",
                "1970-01-01T00:00:00.0010000001Z",
                json!([["creation.parsed", "<", {"$date": 2}]]),
            ),
            (
                "<",
                "1969-12-31T23:59:59.9995Z",
                json!([["creation.parsed", "<", {"$date": 0}]]),
            ),
            (
                ">",
                "1969-12-31T23:59:59.9995Z",
                json!([["creation.parsed", ">", {"$date": -1}]]),
            ),
        ] {
            assert_eq!(
                json!(TIMES.filter("creation", op, json!(date)).unwrap()),
                terms,
                "{op} {date}"
            );
        }
    }
}
