use super::{json, recorded};
use crate::{Alert, App, AppState};
use serde_json::Value;

fn check_rows(captures: &[&str], check: impl Fn(Value, &Value)) {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        for capture in captures {
            let raw = recorded::result(release, capture).unwrap();
            for original in raw.as_array().unwrap() {
                check(original.clone(), original);
                let mut extended = original.clone();
                extended["future_field"] = json!(42);
                check(extended, original);
            }
        }
    }
}

#[test]
fn all_alert_and_app_recordings_decode_with_extra_fields() {
    check_rows(
        &["alert.list", "alert.list.scrub-running"],
        |row, original| {
            let alert: Alert = serde_json::from_value(row).unwrap();
            assert_eq!(alert.args, original["args"]);
            assert_eq!(json!(alert.last_occurrence), original["last_occurrence"]);
            assert_eq!(json!(alert.datetime), original["datetime"]);
            assert_eq!(json!(alert.uuid), original["uuid"]);
        },
    );
    check_rows(
        &[
            "app.query",
            "app.query.deploying",
            "app.query.running",
            "app.query.stopped",
        ],
        |row, original| {
            let app: App = serde_json::from_value(row).unwrap();
            assert_eq!(json!(app.metadata), original["metadata"]);
            assert_eq!(json!(app.active_workloads), original["active_workloads"]);
            assert_eq!(json!(app.portals), original["portals"]);
            assert_eq!(json!(app.state), original["state"]);
        },
    );
}

/// Sources under `crates/truenas-fake/fixtures/25.10.8/`: `DEPLOYING` in
/// `app.query.deploying.json:177`, `RUNNING` in `app.query.running.json:87`,
/// and `STOPPED` in `app.query.stopped.json:181`.
/// Test fault: an app row carries the invented state `FUTURE`.
/// The state text is preserved so callers can read the row and see the unfamiliar value.
#[test]
fn app_states_and_optional_fields_decode() {
    for (wire, state) in [
        ("DEPLOYING", AppState::Deploying),
        ("RUNNING", AppState::Running),
        ("STOPPED", AppState::Stopped),
        ("CRASHED", AppState::Crashed),
        ("STOPPING", AppState::Stopping),
        ("FUTURE", AppState::Other("FUTURE".into())),
    ] {
        let app: App =
            serde_json::from_value(json!({"state":wire,"upgrade_available":true})).unwrap();
        assert_eq!(app.state, Some(state));
        assert_eq!(app.upgrade_available, Some(true));
        assert!(app.metadata.is_none());
    }
    let missing: App = serde_json::from_value(json!({})).unwrap();
    assert_eq!(
        json!(missing),
        json!({"name":null,"version":null,"state":null,"upgrade_available":null})
    );
    let mut raw = recorded::result("25.10.8", "alert.list.scrub-running").unwrap();
    raw[0]["formatted"] = Value::Null;
    let alert: Alert = serde_json::from_value(raw[0].take()).unwrap();
    assert_eq!(alert.formatted, None);
}
