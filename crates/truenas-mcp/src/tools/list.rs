//! Bounded list tools share window validation, field translation and lookahead.

use rmcp::{ErrorData, model::CallToolResponse};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use truenas_core::{
    Client,
    query::{Query, Queryable},
};

use super::{AppTools, ToolCallContext, diagnostic::Diagnostic, schema_for_type};

fn field_schema<R: Queryable>(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "enum": R::FIELDS.filter_names().collect::<Vec<_>>()
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(bound = "")]
#[schemars(rename = "Window", bound = "")]
pub(super) struct Window<R: Queryable> {
    /// Match all supplied filter terms.
    #[serde(default)]
    filter: Vec<FilterTerm<R>>,
    #[serde(default, deserialize_with = "truenas_frontend::deserialize_some")]
    #[schemars(
        with = "String",
        skip_serializing_if = "Option::is_none",
        description = format!(
            "Sort by {}, optionally prefixed with - for descending.",
            R::FIELDS.sort_list()
        )
    )]
    sort: Option<String>,
    /// Maximum records to return.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 1000))]
    limit: u32,
    /// Number of records to skip.
    #[serde(default)]
    offset: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[serde(bound = "")]
#[schemars(rename = "FilterTerm", bound = "")]
struct FilterTerm<R: Queryable> {
    #[serde(skip)]
    row: std::marker::PhantomData<fn() -> R>,
    #[schemars(schema_with = "field_schema::<R>")]
    field: String,
    #[schemars(extend("enum" = ["=", "!=", ">", "<", "^"]))]
    op: String,
    /// Text, a number, integer bytes or a boolean according to the field.
    value: Value,
}

fn default_limit() -> u32 {
    50
}

pub(super) fn route<R>(
    name: &'static str,
    title: &'static str,
    description: &'static str,
) -> super::Route
where
    R: Queryable + Serialize + JsonSchema + 'static,
{
    window_route(name, title, description, |client, window: Window<R>| {
        (R::query(client), window)
    })
}

pub(super) type Prepare<R, A> = fn(&Client, A) -> (Query<R>, Window<R>);

pub(super) fn window_route<R, A>(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    prepare: Prepare<R, A>,
) -> super::Route
where
    R: Queryable + Serialize + JsonSchema + 'static,
    A: DeserializeOwned + JsonSchema + 'static,
{
    super::Rules {
        list_hint: Some(super::budget::LIST_HINT),
        ..super::Rules::fixed(R::METHOD)
    }
    .route(
        name,
        (title, description),
        schema_for_type::<A>(),
        move |ctx| Box::pin(run(ctx, prepare)),
    )
}

async fn run<R, A>(
    ctx: ToolCallContext<'_, AppTools>,
    prepare: Prepare<R, A>,
) -> Result<CallToolResponse, ErrorData>
where
    R: Queryable + Serialize + 'static,
    A: DeserializeOwned,
{
    let Ok(args) = serde_json::from_value::<A>(Value::Object(ctx.arguments.unwrap_or_default()))
    else {
        let reason = format!(
            "Supply filter terms with field, op and value, one sort name ({}), and nonnegative integer limit and offset",
            R::FIELDS.sort_list()
        );
        return Ok(Diagnostic::usage(R::FIELDS.filter_error(&reason)).into());
    };
    let (mut query, window) = prepare(&ctx.service.identity.client, args);
    if !(1..=1000).contains(&window.limit) {
        return Ok(Diagnostic::usage("limit must be between 1 and 1000.".into()).into());
    }
    query = query.window(window.limit, window.offset);
    for term in window.filter {
        query = match query.try_filter(&term.field, &term.op, term.value) {
            Ok(query) => query,
            Err(error) => return Ok(Diagnostic::usage(error.to_string()).into()),
        };
    }
    if let Some(key) = window.sort {
        query = match query.try_sort(&key) {
            Ok(query) => query,
            Err(error) => return Ok(Diagnostic::usage(error.to_string()).into()),
        };
    }
    Ok(match query.page().await {
        Ok(page) => super::ok_json(&page),
        Err(error) => Diagnostic::from(error).result(),
    }
    .into())
}
