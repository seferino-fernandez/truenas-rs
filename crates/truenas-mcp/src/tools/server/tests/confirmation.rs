use super::*;

pub(super) fn clients() -> impl Iterator<Item = (ConfirmDestructive, bool)> {
    use ConfirmDestructive::{Auto, Off, Require};
    [Auto, Require, Off]
        .into_iter()
        .flat_map(|policy| [false, true].map(|form| (policy, form)))
}

pub(super) struct Confirmation<'a> {
    pub(super) tool: &'static str,
    pub(super) args: Value,
    pub(super) preview: &'a Value,
}

impl Confirmation<'_> {
    pub(super) async fn run(
        &self,
        h: &Harness,
        form: bool,
        check_pending: impl FnOnce(),
        before_send: impl FnOnce(),
    ) -> Option<Value> {
        let method = self.preview["method"].as_str().unwrap();
        let context = || h.caller(form);
        let request = |args| CallToolRequestParams::new(self.tool).with_arguments(arguments(args));
        let mut dry = self.args.clone();
        dry["dry_run"] = json!(true);
        check_dry_run(h, request(dry), context(), self.preview).await;
        let send = async || {
            h.tools
                .call_tool(request(self.args.clone()), context())
                .await
                .unwrap()
        };
        let policy = h.tools.confirm_destructive;
        let sends_directly =
            policy == ConfirmDestructive::Off || (policy == ConfirmDestructive::Auto && !form);
        let done = if sends_directly {
            before_send();
            complete(Ok(send().await))
        } else {
            let before = h.fake.received();
            let first = send().await;
            assert_eq!(h.requests(method), [] as [Value; 0]);
            if policy == ConfirmDestructive::Require && !form {
                assert_eq!(error_kind(&complete(Ok(first))), "confirmation_required");
                assert_eq!(h.fake.received(), before);
                return None;
            }
            check_pending();
            before_send();
            let retry = self.confirmed_request(first);
            complete(h.tools.call_tool(retry, context()).await)
        };
        Some(ok_payload(&done))
    }

    fn confirmed_request(&self, first: CallToolResponse) -> CallToolRequestParams {
        let (preview, state) = form_preview(first);
        assert_eq!(&preview, self.preview);
        CallToolRequestParams::new(self.tool)
            .with_arguments(arguments(self.args.clone()))
            .with_request_state(state)
            .with_input_responses(BTreeMap::from([(
                "confirm".into(),
                json!({"action":"accept","content":{"confirm":true}}),
            )]))
    }
}

async fn check_dry_run(
    h: &Harness,
    request: CallToolRequestParams,
    ctx: RequestContext<RoleServer>,
    expected: &Value,
) {
    let dry = complete(h.tools.call_tool(request, ctx).await);
    assert_eq!(
        ok_payload(&dry),
        json!({"status":"preview","preview":expected})
    );
    assert_eq!(
        h.requests(expected["method"].as_str().unwrap()),
        [] as [Value; 0]
    );
}

pub(super) async fn assert_gated(tools: [&str; 2], id: Value) {
    let h = Harness::new(true).await;
    for tool in tools {
        assert!(h.tools.get_tool(tool).is_none());
        for dry in [false, true] {
            let res = call_tool(&h.tools, tool, json!({"id":id,"dry_run":dry})).await;
            assert_eq!(error_kind(&res), "access_refused");
        }
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}
