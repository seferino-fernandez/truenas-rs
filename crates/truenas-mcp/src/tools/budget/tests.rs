use super::*;
use crate::tools::diagnostic::UNKNOWN_OUTCOME_WARNING;
use crate::tools::test_support::{error_hints, error_kind, error_text, first_text, ok_payload};
use rmcp::model::ContentBlock;
use serde_json::json;
use truenas_core::Error;
use truenas_frontend::MIN_RESPONSE_BYTES;

fn budget_list(list: &Value, limit: usize) -> CallToolResult {
    ResultBudget::for_request(
        super::super::pool::list_route().rules,
        &CallToolRequestParams::new("truenas_list_pools"),
    )
    .apply(crate::tools::ok_json(list), limit)
    .unwrap()
}

#[test]
fn minimum_holds_every_oversize_diagnostic_and_empty_list() {
    let max = usize::MAX;
    for budget in [
        ResultBudget::List(LIST_HINT),
        ResultBudget::Raw(MethodClass::Read),
        ResultBudget::Raw(MethodClass::Write),
        ResultBudget::Fixed,
    ] {
        let result = budget.oversized(max, max, || true);
        let text = error_text(&result);
        assert!(text.len() <= MIN_RESPONSE_BYTES);
        assert_eq!(error_kind(&result), "response_too_large");
        assert!(
            error_hints(text)
                .iter()
                .any(|hint| hint.contains("max_response_bytes"))
        );
    }
    let empty = json!({"items": [], "more": true});
    let result = budget_list(&empty, MIN_RESPONSE_BYTES);
    assert_eq!(ok_payload(&result), empty);
}

#[test]
fn oversized_list_fails_with_narrowing_hint_instead_of_truncating() {
    let records = [
        json!({"name": "tank"}),
        json!({"name": "pool-二"}),
        json!({"name": "pool-\"three\""}),
        json!({"name": "pool-four"}),
    ];
    let list = json!({"items": records, "more": false});
    let full = list.to_string().len();
    assert_eq!(ok_payload(&budget_list(&list, full)), list);

    let over = budget_list(&list, full - 1);
    assert_eq!(error_kind(&over), "response_too_large");
    let text = error_text(&over);
    assert!(text.contains(&format!("{full}-byte result")));
    assert!(text.contains(&(full - 1).to_string()));
    let hints = error_hints(text);
    for word in ["filter", "limit", "max_response_bytes"] {
        assert!(hints.iter().any(|hint| hint.contains(word)), "{text}");
    }
}

#[test]
fn oversized_unknown_outcome_keeps_the_outcome_unknown_flag() {
    let diagnostic = Diagnostic::from(Error::SessionEnded);
    let mut text = diagnostic.render_text();
    let long = format!(
        "session_ended: {}{}\noutcome_unknown: true",
        "読\"\n".repeat(MIN_RESPONSE_BYTES),
        UNKNOWN_OUTCOME_WARNING
    );
    text.push_str(&long);
    let result = ResultBudget::Fixed
        .apply(
            CallToolResult::error(vec![ContentBlock::text(long)]),
            MIN_RESPONSE_BYTES,
        )
        .unwrap();
    let shortened = error_text(&result);
    assert!(shortened.len() <= MIN_RESPONSE_BYTES);
    assert!(shortened.contains("[shortened]"));
    assert!(shortened.contains("outcome_unknown: true"));
    assert_eq!(first_text(&result), shortened);
}
