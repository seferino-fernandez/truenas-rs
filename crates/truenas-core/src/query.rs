//! Server-side queries over typed records.

use std::marker::PhantomData;

use serde::{Serialize, de::DeserializeOwned};

use crate::{Client, Result};
use serde_json::{Value, json};
use thiserror::Error;

pub mod fields;

pub(crate) mod sealed {
    pub trait Sealed {}

    impl Sealed for crate::App {}
    impl Sealed for crate::Dataset {}
    impl Sealed for crate::Disk {}
    impl Sealed for crate::Job {}
    impl Sealed for crate::NfsShare {}
    impl Sealed for crate::Pool {}
    impl Sealed for crate::Service {}
    impl Sealed for crate::SmbShare {}
    impl Sealed for crate::Snapshot {}
}

/// A typed record whose list queries bind a `TrueNAS` method, field map and default query.
///
/// This trait is sealed and implemented only for the crate's typed list records.
///
/// ```compile_fail
/// use serde::Deserialize;
/// use truenas_core::{Client, query::{Query, Queryable, fields::FieldMap}};
///
/// #[derive(Deserialize)]
/// struct Custom;
///
/// impl Queryable for Custom {
///     const METHOD: &'static str = "custom.query";
///     const FIELDS: FieldMap = truenas_core::Pool::FIELDS;
///     fn query(client: &Client) -> Query<Self> { unreachable!() }
/// }
/// ```
pub trait Queryable: sealed::Sealed + DeserializeOwned + Sized {
    /// `TrueNAS` query method name, such as `"pool.query"`.
    const METHOD: &'static str;
    /// Printed fields and supported filter/sort operations for this record.
    const FIELDS: fields::FieldMap;

    /// Builds this record's default server-side query on `client`.
    fn query(client: &Client) -> Query<Self>;
}

/// Structured failure from validating a printed-name filter or sort key.
///
/// Converts into [`Error`](enum@crate::Error), so `?` works in a function that returns
/// the crate's [`Result`].
///
/// # Examples
///
/// ```
/// use truenas_core::{Client, Pool, Result};
///
/// async fn largest_id(client: &Client) -> Result<Option<Pool>> {
///     client.pools().query().try_sort("-id")?.first().await
/// }
/// ```
#[derive(Clone, Debug, Error, Eq, PartialEq)]
#[non_exhaustive]
pub enum QueryError {
    /// The field name is unknown or does not support filtering.
    #[error("Cannot filter by {field:?}. Filter by {}.", .allowed.join(", "))]
    UnsupportedFilterField {
        /// Printed field name supplied by the caller.
        field: String,
        /// Printed field names accepted in filters for this record.
        allowed: Vec<&'static str>,
    },
    /// The operator or operand is not valid for the named filter field.
    #[error("{reason}. Filter by {}.", .allowed.join(", "))]
    InvalidFilter {
        /// Printed field name supplied by the caller.
        field: String,
        /// Explanation of why the filter was rejected.
        reason: String,
        /// Printed field names accepted in filters for this record.
        allowed: Vec<&'static str>,
    },
    /// The field name is unknown or cannot be sorted.
    #[error("Cannot sort by {field:?} ({reason}). Sort by {}.", .allowed.join(", "))]
    InvalidSort {
        /// Printed field name supplied by the caller, without a leading `-`.
        field: String,
        /// Explanation of why the sort was rejected.
        reason: &'static str,
        /// Printed field names accepted as sort keys for this record.
        allowed: Vec<&'static str>,
    },
}

/// An unchecked `TrueNAS` filter term using wire field names.
///
/// Nothing is validated before sending. Use [`Query::try_filter`] to filter by
/// printed names with checked operators and values.
///
/// # Examples
///
/// ```
/// use serde_json::json;
/// use truenas_core::query::Filter;
///
/// # fn main() -> serde_json::Result<()> {
/// let term = Filter::any([
///     Filter::eq("pool", "tank"),
///     Filter::one_of("type", ["VOLUME", "FILESYSTEM"]),
/// ]);
/// assert_eq!(
///     serde_json::to_value(term)?,
///     json!(["OR", [
///         ["pool", "=", "tank"],
///         ["type", "in", ["VOLUME", "FILESYSTEM"]],
///     ]])
/// );
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
#[non_exhaustive]
pub struct Filter(Value);

impl Filter {
    /// Passes a wire path, operator and value through to `TrueNAS`.
    pub fn op(field: &str, operator: &str, value: impl Into<Value>) -> Self {
        Self(json!([field, operator, value.into()]))
    }
    /// Matches equality.
    pub fn eq(field: &str, value: impl Into<Value>) -> Self {
        Self::op(field, "=", value)
    }
    /// Matches inequality.
    pub fn ne(field: &str, value: impl Into<Value>) -> Self {
        Self::op(field, "!=", value)
    }
    /// Matches greater values.
    pub fn gt(field: &str, value: impl Into<Value>) -> Self {
        Self::op(field, ">", value)
    }
    /// Matches lesser values.
    pub fn lt(field: &str, value: impl Into<Value>) -> Self {
        Self::op(field, "<", value)
    }
    /// Matches a text prefix.
    pub fn starts_with(field: &str, prefix: &str) -> Self {
        Self::op(field, "^", prefix)
    }
    /// Matches any member of the supplied set.
    pub fn one_of<V: Into<Value>>(field: &str, values: impl IntoIterator<Item = V>) -> Self {
        Self::op(
            field,
            "in",
            Value::Array(values.into_iter().map(Into::into).collect()),
        )
    }
    /// Matches at least one of the supplied terms.
    pub fn any(terms: impl IntoIterator<Item = Self>) -> Self {
        Self(json!(["OR", terms.into_iter().collect::<Vec<_>>()]))
    }
}

/// A query that runs when one of its result methods is awaited.
#[must_use]
#[non_exhaustive]
pub struct Query<T> {
    client: Client,
    method: &'static str,
    filters: Vec<Filter>,
    options: Options,
    row: PhantomData<fn() -> T>,
}

#[derive(Default, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub(crate) struct Options {
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<serde_json::Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order_by: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    select: Option<&'static [&'static str]>,
}

/// A window of records and whether another record follows it.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct List<T> {
    /// The records in this window.
    pub items: Vec<T>,
    /// At least one further record exists.
    pub more: bool,
}

impl<T> From<Vec<T>> for List<T> {
    fn from(items: Vec<T>) -> Self {
        Self { items, more: false }
    }
}

impl<T: DeserializeOwned> Query<T> {
    pub(crate) fn new(client: &Client, method: &'static str) -> Self {
        Self {
            client: client.clone(),
            method,
            options: Options::default(),
            filters: Vec::new(),
            row: PhantomData,
        }
    }

    pub(crate) fn with_extra(mut self, extra: serde_json::Map<String, Value>) -> Self {
        self.options.extra = Some(extra);
        self
    }

    pub(crate) fn select(mut self, keys: &'static [&'static str]) -> Self {
        self.options.select = Some(keys);
        self
    }

    /// Adds a term to the conjunction in insertion order.
    pub fn filter(mut self, term: Filter) -> Self {
        self.filters.push(term);
        self
    }

    /// Appends a wire sort key.
    ///
    /// `TrueNAS` uses the last key as primary.
    pub fn order_by(mut self, field: impl Into<String>) -> Self {
        self.options
            .order_by
            .get_or_insert_default()
            .push(field.into());
        self
    }

    /// Appends a descending wire sort key.
    pub fn order_by_desc(self, field: &str) -> Self {
        self.order_by(format!("-{field}"))
    }

    /// Caps the number of returned records.
    ///
    /// Zero removes the cap.
    pub fn limit(mut self, limit: u32) -> Self {
        self.options.limit = (limit != 0).then(|| u64::from(limit));
        self
    }

    /// Skips records at the server before applying the limit.
    pub fn offset(mut self, offset: u64) -> Self {
        self.options.offset = Some(offset);
        self
    }

    /// Applies both a record cap and a starting offset.
    ///
    /// A zero `limit` removes the cap.
    pub fn window(self, limit: u32, offset: u64) -> Self {
        self.limit(limit).offset(offset)
    }

    async fn fetch<R: DeserializeOwned>(&self, options: &Options) -> Result<R> {
        let narrowed = options != &Options::default();
        let filters = (narrowed || !self.filters.is_empty()).then_some(&self.filters);
        self.client
            .call(self.method, (filters, narrowed.then_some(options)))
            .decode()
            .send()
            .await
    }

    /// Reads all records within the selected window.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`](crate::Call::send).
    pub async fn all(self) -> Result<Vec<T>> {
        self.fetch(&self.options).await
    }

    /// Reads the first record at this offset, if one exists.
    ///
    /// Replaces any limit with 1.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`](crate::Call::send).
    pub async fn first(self) -> Result<Option<T>> {
        Ok(self.limit(1).all().await?.into_iter().next())
    }

    /// Counts all matches at the server, independently of the selected window.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`](crate::Call::send).
    pub async fn count(self) -> Result<u64> {
        self.fetch(&Options {
            count: Some(true),
            extra: self.options.extra.clone(),
            ..Options::default()
        })
        .await
    }

    /// Reads the selected window and reports whether more records exist.
    ///
    /// Requests one record beyond the limit to find out, and leaves it out of the list.
    /// Without a limit, reads every record.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`](crate::Call::send).
    pub async fn page(mut self) -> Result<List<T>> {
        let limit = self.options.limit;
        self.options.limit = limit.map(|n| n.saturating_add(1));
        let mut items = self.all().await?;
        let shown = limit
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(usize::MAX);
        let more = items.len() > shown;
        items.truncate(shown);
        Ok(List { items, more })
    }
}

impl<T: Queryable> Query<T> {
    pub(crate) fn selected(client: &Client, keys: &'static [&'static str]) -> Self {
        Self::new(client, T::METHOD).select(keys)
    }

    /// Translates a printed field filter and adds its wire terms to the query.
    ///
    /// # Errors
    /// Returns [`QueryError::UnsupportedFilterField`] for an unknown or unfilterable field,
    /// or [`QueryError::InvalidFilter`] for a refused operator or invalid value.
    pub fn try_filter(
        mut self,
        name: &str,
        op: &str,
        value: Value,
    ) -> std::result::Result<Self, QueryError> {
        for term in T::FIELDS.filter(name, op, value)? {
            self = self.filter(term);
        }
        Ok(self)
    }

    /// Translates a printed sort key and appends it to the query.
    ///
    /// # Errors
    /// Returns [`QueryError::InvalidSort`] for an unknown or unsortable field.
    pub fn try_sort(self, key: &str) -> std::result::Result<Self, QueryError> {
        let wire = T::FIELDS.sort(key)?;
        Ok(self.order_by(wire))
    }
}
