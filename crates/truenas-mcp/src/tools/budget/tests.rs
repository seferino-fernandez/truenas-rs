use super::*;
use crate::tools::test_support::{error_hints, error_kind, error_text, first_text, ok_payload};
use serde_json::json;
use truenas_core::{Error, Resource};
use truenas_frontend::{MIN_RESPONSE_BYTES, changes::ChangeError};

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

fn long_error() -> Error {
    Error::NotFound {
        resource: Resource::Service,
        id: "読\"\n".repeat(MIN_RESPONSE_BYTES).into(),
    }
}

/// Renders `diagnostic` and applies the smallest budget to it.
fn shortened(diagnostic: &Diagnostic) -> String {
    let result = ResultBudget::Fixed
        .apply(diagnostic.result(), MIN_RESPONSE_BYTES)
        .unwrap();
    let text = error_text(&result).to_owned();
    assert!(text.len() <= MIN_RESPONSE_BYTES);
    assert!(text.contains(" [shortened]\n"), "{text}");
    assert_eq!(first_text(&result), text);
    text
}

#[test]
fn oversized_unknown_outcome_keeps_the_outcome_unknown_flag() {
    let text = shortened(&Diagnostic::from(Error::JobFollowFailed {
        job: truenas_core::JobId::from(854),
        source: Box::new(long_error()),
    }));
    assert!(text.starts_with("job_follow_failed:"), "{text}");
    assert!(
        text.ends_with("[shortened]\noutcome_unknown: true"),
        "{text}"
    );
}

#[test]
fn oversized_error_after_a_change_still_says_the_change_was_sent() {
    let context = "The change was sent and completed. Reading the record failed.";
    let text = shortened(&Diagnostic::from(ChangeError::AfterChange {
        cause: Box::new(long_error()),
        context,
    }));
    assert!(text.starts_with("not_found:"), "{text}");
    assert!(
        text.ends_with(&format!("[shortened]\nchange_sent: true\nhint: {context}")),
        "{text}"
    );
}
