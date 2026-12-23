//! Typed lists: window flags whose help comes from the field map, and one read-and-print path.

use std::marker::PhantomData;

use serde::Serialize;
use truenas_core::{
    Client,
    query::{Filter, List, Query, Queryable, fields::FieldMap},
};
use truenas_frontend::changes::parse_size;

use crate::Ui;

#[derive(Clone)]
pub(crate) struct ParsedFilter(Vec<Filter>);

impl ParsedFilter {
    fn parse(map: FieldMap, input: &str) -> Result<Self, String> {
        let syntax = || map.filter_error("Use FIELD<op>VALUE with =, !=, >, < or ^");
        let split = input.find(['!', '=', '>', '<', '^']).ok_or_else(syntax)?;
        let (name, rest) = input.split_at(split);
        let (op, raw) = ["!=", "=", ">", "<", "^"]
            .into_iter()
            .find_map(|op| rest.strip_prefix(op).map(|value| (op, value)))
            .ok_or_else(syntax)?;
        map.filter_text(name, op, raw, parse_size)
            .map(Self)
            .map_err(|error| error.to_string())
    }
}

/// The window flags of one list, with filter and sort help from its field map.
#[derive(clap::Args)]
pub(crate) struct Window<R: Queryable + 'static> {
    #[arg(
        long,
        value_name = "FIELD<op>VALUE",
        help = filter_help(R::FIELDS),
        value_parser = |s: &str| ParsedFilter::parse(R::FIELDS, s),
    )]
    filter: Vec<ParsedFilter>,
    #[arg(
        long,
        value_name = "FIELD",
        allow_hyphen_values = true,
        help = sort_help(R::FIELDS),
        value_parser = |s: &str| R::FIELDS.sort(s).map_err(|error| error.to_string()),
    )]
    sort: Option<String>,
    /// Maximum records to show (0 for all).
    #[arg(long, default_value_t = 100)]
    limit: u32,
    /// Number of records to skip.
    #[arg(long, default_value_t = 0)]
    offset: u64,
    #[arg(skip)]
    record: PhantomData<fn() -> R>,
}

fn filter_help(map: FieldMap) -> String {
    format!(
        "Filter by {} (repeatable). Operators depend on the field: =, !=, >, < and ^ (starts with)",
        map.filter_list()
    )
}

fn sort_help(map: FieldMap) -> String {
    format!(
        "Sort by {}. Prefix with - for descending order",
        map.sort_list()
    )
}

impl<R: Queryable + 'static> Window<R> {
    /// Reads this window of a query: its filters, sort, limit and offset, plus one record of lookahead.
    pub(crate) async fn read(&self, query: Query<R>) -> truenas_core::Result<List<R>> {
        let mut query = query.window(self.limit, self.offset);
        for term in self.filter.iter().flat_map(|f| &f.0) {
            query = query.filter(term.clone());
        }
        if let Some(key) = &self.sort {
            query = query.order_by(key);
        }
        query.page().await
    }
}

// Clap validates the window before dispatch. Apply it after building the lazy
// client and before dialing. Format the rows before main initiates close.
pub(crate) async fn run<R: Queryable + Serialize + 'static, const N: usize>(
    client: &Client,
    window: &Window<R>,
    ui: &Ui,
    (noun, headers): (&str, [&str; N]),
    row: impl Fn(&R) -> crate::Result<[String; N]>,
) -> crate::Result<()> {
    let page = window.read(R::query(client)).await?;
    ui.print(&page, noun, headers, row)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use truenas_core::query::{Queryable, fields::FieldMap};

    // Splits an English list such as "a, b or c" into its names.
    fn names(list: &str) -> BTreeSet<&str> {
        list.split(", ")
            .flat_map(|part| part.split(" or "))
            .collect()
    }

    fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
        let rest = text
            .strip_prefix(start)
            .unwrap_or_else(|| panic!("{text:?} does not start with {start:?}"));
        rest.split_once(end)
            .unwrap_or_else(|| panic!("{text:?} has no {end:?}"))
            .0
    }

    #[test]
    fn every_list_help_names_the_fields_its_map_accepts() {
        let maps: [(&str, FieldMap); 9] = [
            ("app", truenas_core::App::FIELDS),
            ("dataset", truenas_core::Dataset::FIELDS),
            ("disk", truenas_core::Disk::FIELDS),
            ("job", truenas_core::Job::FIELDS),
            ("nfs-share", truenas_core::NfsShare::FIELDS),
            ("pool", truenas_core::Pool::FIELDS),
            ("service", truenas_core::Service::FIELDS),
            ("smb-share", truenas_core::SmbShare::FIELDS),
            ("snapshot", truenas_core::Snapshot::FIELDS),
        ];
        let root = crate::Cli::tagged_command();
        let mut checked = BTreeSet::new();
        for area in root.get_subcommands() {
            for command in area.get_subcommands() {
                let help = |id: &str| {
                    command
                        .get_arguments()
                        .find(|a| a.get_id() == id)
                        .and_then(|a| a.get_help())
                        .map(ToString::to_string)
                };
                let (Some(filter), Some(sort)) = (help("filter"), help("sort")) else {
                    continue;
                };
                let name = area.get_name();
                let (_, map) = maps
                    .iter()
                    .find(|(listed, _)| *listed == name)
                    .unwrap_or_else(|| {
                        panic!(
                            "{name} {} has no field map in this test",
                            command.get_name()
                        )
                    });
                let filterable: BTreeSet<_> = map.filter_names().collect();
                let sortable: BTreeSet<_> = map.sort_names().collect();
                assert_eq!(
                    names(between(&filter, "Filter by ", " (repeatable)")),
                    filterable,
                    "{name}"
                );
                assert_eq!(
                    names(between(&sort, "Sort by ", ". Prefix")),
                    sortable,
                    "{name}"
                );
                checked.insert(name);
            }
        }
        assert_eq!(checked.len(), maps.len());
    }
}
