//! Confirmation protocol for MCP tools: retry verification, policy dispatch,
//! MCP 2026-07-28 MRTR and legacy 2025-06-18 form elicitation, and per-instance state sealing.

use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolResponse, ElicitRequest, ElicitRequestParams, ElicitResult, ElicitationAction,
    ElicitationSchema, InputRequest, InputRequiredResult, JsonObject, ProtocolVersion,
    RequestStateCodec, SealOptions,
};
use rmcp::{ErrorData, RoleServer, service::RequestContext};
use serde::Serialize;
use serde_json::{Value, json};
use truenas_core::{
    Call, Preview,
    access::{Decision, Policy},
};
use uuid::Uuid;

use truenas_frontend::ConfirmDestructive;

use super::AppTools;
use super::diagnostic::Diagnostic;

const CONFIRM_KEY: &str = "confirm";
pub(super) const CONFIRMATION_TTL: Duration = Duration::from_secs(300);
pub(super) const MAX_PENDING: usize = 4096;

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Envelope<T> {
    Done { result: T, notes: Vec<String> },
    Preview { preview: Preview },
}

fn binding(tool: &str, path: &str) -> String {
    format!("{tool}/{path}")
}

/// The unpolled send operation owns the exact call and its result handling.
pub(super) struct PendingCall {
    pub(super) send: Pin<Box<dyn Future<Output = Result<CallToolResponse, ErrorData>> + Send>>,
    method: String,
    unclassified: bool,
}

impl PendingCall {
    fn new(
        send: impl Future<Output = Result<CallToolResponse, ErrorData>> + Send + 'static,
        method: &str,
        unclassified: bool,
    ) -> Self {
        Self {
            send: Box::pin(send),
            method: method.into(),
            unclassified,
        }
    }

    fn declined(&self) -> Refusal {
        Refusal::Declined {
            method: self.method.clone(),
            unclassified: self.unclassified,
        }
    }
}

struct Pending {
    id: String,
    created: Instant,
    args: Option<JsonObject>,
    call: PendingCall,
}

pub(super) struct PendingConfirmations {
    entries: Mutex<VecDeque<Pending>>,
    seal_key: [u8; 32],
    ttl: Duration,
    capacity: usize,
}

impl PendingConfirmations {
    pub(super) fn new(ttl: Duration, capacity: usize) -> Self {
        assert!(capacity > 0, "pending confirmations need at least one slot");
        let mut seal_key = [0; 32];
        let (left, right) = seal_key.split_at_mut(16);
        left.copy_from_slice(Uuid::new_v4().as_bytes());
        right.copy_from_slice(Uuid::new_v4().as_bytes());
        Self {
            entries: Mutex::default(),
            seal_key,
            ttl,
            capacity,
        }
    }

    fn codec(&self) -> Result<RequestStateCodec, ErrorData> {
        RequestStateCodec::try_new(self.seal_key.to_vec()).map_err(|_error| {
            ErrorData::internal_error("failed to initialize confirmation state", None)
        })
    }

    fn register(
        &self,
        binding: &[u8],
        args: Option<JsonObject>,
        call: PendingCall,
    ) -> Result<String, RegistrationError> {
        let mut pending = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        while let Some(oldest) = pending.front() {
            let wait = self.ttl.saturating_sub(now.duration_since(oldest.created));
            if !wait.is_zero() {
                if pending.len() >= self.capacity {
                    return Err(RegistrationError::Full(Box::new(
                        Diagnostic::pending_limit(wait, call.declined().diagnostic()),
                    )));
                }
                break;
            }
            pending.pop_front();
        }
        let id = Uuid::new_v4().to_string();
        let sealed = self
            .codec()?
            .seal_json_with(
                &id,
                &SealOptions::new().ttl(self.ttl).associated_data(binding),
            )
            .map_err(|_error| {
                ErrorData::internal_error("failed to seal confirmation state", None)
            })?;
        pending.push_back(Pending {
            id,
            args,
            call,
            created: Instant::now(),
        });
        Ok(sealed)
    }

    fn consume(
        &self,
        binding: &[u8],
        sealed: &str,
        args: Option<&JsonObject>,
    ) -> Result<PendingCall, Refusal> {
        let id = self
            .codec()
            .ok()
            .and_then(|codec| codec.open_json_with::<String>(sealed, binding).ok())
            .ok_or(Refusal::Invalid)?;
        let mut pending = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let index = pending
            .iter()
            .position(|entry| {
                entry.id == id && entry.args.as_ref() == args && entry.created.elapsed() < self.ttl
            })
            .ok_or(Refusal::Invalid)?;
        pending
            .remove(index)
            .map(|entry| entry.call)
            .ok_or(Refusal::Invalid)
    }
}

#[derive(Debug)]
enum RegistrationError {
    Full(Box<Diagnostic>),
    Protocol(ErrorData),
}

impl From<ErrorData> for RegistrationError {
    fn from(error: ErrorData) -> Self {
        Self::Protocol(error)
    }
}

impl RegistrationError {
    fn response(self) -> Result<CallToolResponse, ErrorData> {
        match self {
            Self::Full(diagnostic) => Ok(diagnostic.result().into()),
            Self::Protocol(error) => Err(error),
        }
    }
}

#[derive(Debug)]
pub(super) enum Refusal {
    Invalid,
    Declined { method: String, unclassified: bool },
    ConfirmationRequired { method: String, unclassified: bool },
}

impl Refusal {
    pub(super) fn diagnostic(self) -> Diagnostic {
        match self {
            Self::Invalid => Diagnostic::confirmation_invalid(),
            Self::ConfirmationRequired {
                method,
                unclassified,
            } => Diagnostic::from(truenas_core::Error::ConfirmationRequired {
                method,
                unclassified,
            }),
            Self::Declined {
                method,
                unclassified,
            } => Diagnostic::from(truenas_core::Error::Declined {
                method,
                unclassified,
            }),
        }
    }
}

fn accepted(answer: &ElicitResult, call: &PendingCall) -> Result<(), Refusal> {
    if answer.action == ElicitationAction::Accept
        && answer
            .content
            .as_ref()
            .and_then(|v| v.get(CONFIRM_KEY))
            .and_then(Value::as_bool)
            == Some(true)
    {
        Ok(())
    } else {
        Err(call.declined())
    }
}

fn retry_answer(
    responses: Option<&BTreeMap<String, Value>>,
    call: &PendingCall,
) -> Result<(), Refusal> {
    let answer = responses
        .and_then(|r| r.get(CONFIRM_KEY))
        .ok_or(Refusal::Invalid)?;
    // A peer can return a JSON-RPC error for a question it could not finish.
    if answer.get("code").is_some_and(Value::is_number) {
        return Err(call.declined());
    }
    let form = serde_json::from_value(answer.clone()).map_err(|_error| Refusal::Invalid)?;
    accepted(&form, call)
}

fn supports_form(context: &RequestContext<RoleServer>) -> bool {
    context
        .client_capabilities()
        .and_then(|caps| caps.elicitation)
        .is_some_and(|cap| cap.form.is_some() || cap.url.is_none())
}

/// Rejects unexpected confirmation fields on non-confirmable tools and verifies/consumes
/// MRTR retries on confirmable tools before inspecting arguments or dispatching.
pub(super) fn check_retry(
    ctx: &mut ToolCallContext<'_, AppTools>,
    route: &super::Route,
) -> Result<Option<PendingCall>, Refusal> {
    if !route.rules.confirmable() {
        let has_confirmation = ctx.request_state.is_some() || ctx.input_responses.is_some();
        return if route.advertised && has_confirmation {
            Err(Refusal::Invalid)
        } else {
            Ok(None)
        };
    }
    verify_retry(ctx)
}

/// Validate the entire MRTR retry before inspecting its method or allowing a dry run.
fn verify_retry(ctx: &mut ToolCallContext<'_, AppTools>) -> Result<Option<PendingCall>, Refusal> {
    let Some(state) = &ctx.request_state else {
        return if ctx.input_responses.is_some() {
            Err(Refusal::Invalid)
        } else {
            Ok(None)
        };
    };
    let call = ctx.service.pending_confirmations.consume(
        binding(&ctx.name, "form").as_bytes(),
        state,
        ctx.arguments.as_ref(),
    )?;
    let context = &ctx.request_context;
    let form = supports_form(context);
    if !form && ctx.service.confirm_destructive == ConfirmDestructive::Require {
        return Err(Refusal::ConfirmationRequired {
            method: call.method,
            unclassified: call.unclassified,
        });
    }
    if context.ct.is_cancelled() || !form {
        return Err(call.declined());
    }
    if context
        .protocol_version()
        .is_none_or(|version| version < ProtocolVersion::V_2026_07_28)
    {
        return Err(Refusal::Invalid);
    }
    retry_answer(ctx.input_responses.as_ref(), &call)?;
    Ok(Some(call))
}

/// Applies the server's access and confirmation policy to a prepared call,
/// returning a preview, eliciting confirmation (MRTR or legacy form), or sending it.
pub(super) async fn dispatch<T, C: AsRef<Call<T>>, F>(
    ctx: ToolCallContext<'_, AppTools>,
    call: C,
    dry_run: bool,
    send: impl FnOnce(C) -> F,
) -> Result<CallToolResponse, ErrorData>
where
    F: Future<Output = Result<CallToolResponse, ErrorData>> + Send + 'static,
{
    let server = ctx.service;
    let policy = Policy::new(server.identity.access, server.confirm_destructive.into())
        .dry_run(dry_run)
        .can_prompt(supports_form(&ctx.request_context));
    let (call, preview, unclassified) = match policy.decide(call).await {
        Err(error) => return Ok(Diagnostic::from(error).result().into()),
        Ok(Decision::Send { call, .. }) => return send(call).await,
        Ok(Decision::PreviewOnly { preview, .. }) => {
            return Ok(super::ok_json(&Envelope::<Value>::Preview { preview }).into());
        }
        Ok(Decision::Prompt {
            call,
            preview,
            unclassified,
        }) => (call, preview, unclassified),
        Ok(_) => {
            return Err(ErrorData::internal_error(
                "Unsupported access decision.",
                None,
            ));
        }
    };
    if ctx.request_context.ct.is_cancelled() {
        return Ok(Refusal::Declined {
            method: preview.method,
            unclassified,
        }
        .diagnostic()
        .result()
        .into());
    }
    let pending = PendingCall::new(send(call), &preview.method, unclassified);
    ask(ctx, pending, &json!(preview)).await
}

fn unknown_class_note(unclassified: bool) -> impl std::fmt::Display {
    std::fmt::from_fn(move |f| {
        if unclassified {
            write!(f, " {}", truenas_frontend::UNKNOWN_CLASS)
        } else {
            Ok(())
        }
    })
}

async fn ask(
    ctx: ToolCallContext<'_, AppTools>,
    proposed: PendingCall,
    preview: &Value,
) -> Result<CallToolResponse, ErrorData> {
    let context = &ctx.request_context;
    let requested_schema = ElicitationSchema::builder()
        .required_bool_with(CONFIRM_KEY, |builder| builder.title("Send this call?"))
        .build()
        .map_err(|message| ErrorData::internal_error(message, None))?;
    let unknown_note = unknown_class_note(proposed.unclassified);
    let form = ElicitRequestParams::FormElicitationParams {
        meta: None,
        message: format!(
            "Check this preview against what was asked. Send this call?{unknown_note}\n{preview}"
        ),
        requested_schema,
    };
    let pending = &ctx.service.pending_confirmations;
    let binding = binding(&ctx.name, "form");
    let state = match pending.register(binding.as_bytes(), ctx.arguments.clone(), proposed) {
        Ok(state) => state,
        Err(error) => return error.response(),
    };
    if context
        .protocol_version()
        .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
    {
        let requests = BTreeMap::from([(
            CONFIRM_KEY.into(),
            InputRequest::Elicitation(ElicitRequest::new(form)),
        )]);
        return Ok(InputRequiredResult::new(Some(requests), Some(state)).into());
    }

    let answer = tokio::select! {
        biased;
        () = context.ct.cancelled() => None,
        answer = context.peer.create_elicitation(form) => answer.ok(),
    };
    let confirmed = pending
        .consume(binding.as_bytes(), &state, ctx.arguments.as_ref())
        .and_then(|call| {
            let answer = answer.ok_or_else(|| call.declined())?;
            accepted(&answer, &call)?;
            Ok(call)
        });
    match confirmed {
        Ok(call) => call.send.await,
        Err(error) => Ok(error.diagnostic().result().into()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    const FORM_BINDING: &[u8] = b"truenas_call/form";

    fn planned_call() -> PendingCall {
        static CLIENT: OnceLock<truenas_core::Client> = OnceLock::new();
        let client = CLIENT
            .get_or_init(|| {
                crate::tools::test_support::tools_at("https://localhost".into(), 1024)
                    .identity
                    .client
                    .clone()
            })
            .clone();
        let call = client.call("core.job_abort", [7]);
        PendingCall::new(super::super::call::send(call), "core.job_abort", false)
    }

    #[test]
    fn pending_states_expire_in_five_minutes_and_hide_the_arguments() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now_ms = || {
            u64::try_from(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis(),
            )
            .unwrap()
        };
        let pending = PendingConfirmations::new(CONFIRMATION_TTL, MAX_PENDING);
        let before = now_ms();
        let state = pending
            .register(
                FORM_BINDING,
                Some(JsonObject::from_iter([(
                    "secret".into(),
                    Value::from("hidden argument"),
                )])),
                planned_call(),
            )
            .unwrap();
        let after = now_ms();
        let body = URL_SAFE_NO_PAD
            .decode(state.split('.').nth(1).unwrap())
            .unwrap();
        let expiry = u64::from_be_bytes(body[..8].try_into().unwrap());
        assert!((before + 300_000..=after + 300_000).contains(&expiry));
        assert!(!String::from_utf8_lossy(&body).contains("hidden argument"));
        let id = pending
            .codec()
            .unwrap()
            .open_json_with::<String>(&state, FORM_BINDING)
            .unwrap();
        let expired = pending
            .codec()
            .unwrap()
            .seal_json_with(
                &id,
                &SealOptions::new()
                    .ttl(Duration::from_millis(1))
                    .associated_data(FORM_BINDING),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let args = JsonObject::from_iter([("secret".into(), Value::from("hidden argument"))]);
        assert!(
            pending
                .consume(FORM_BINDING, &expired, Some(&args))
                .is_err()
        );
        let _spent = pending.consume(FORM_BINDING, &state, Some(&args)).unwrap();
    }

    #[test]
    fn pending_state_sealed_by_one_instance_is_rejected_by_another() {
        let first = PendingConfirmations::new(CONFIRMATION_TTL, MAX_PENDING);
        let second = PendingConfirmations::new(CONFIRMATION_TTL, MAX_PENDING);
        let state = first.register(FORM_BINDING, None, planned_call()).unwrap();
        let _error = second
            .codec()
            .unwrap()
            .open_json_with::<String>(&state, FORM_BINDING)
            .unwrap_err();
        assert!(matches!(
            second.consume(FORM_BINDING, &state, None),
            Err(Refusal::Invalid)
        ));
        let _spent = first.consume(FORM_BINDING, &state, None).unwrap();
    }

    #[test]
    fn bounded_pending_states_cannot_revive_a_spent_confirmation() {
        let pending = PendingConfirmations::new(CONFIRMATION_TTL, MAX_PENDING);
        let register = || pending.register(FORM_BINDING, None, planned_call());
        let spent = register().unwrap();
        let _spent_call = pending.consume(FORM_BINDING, &spent, None).unwrap();

        let oldest = register().unwrap();
        for _ in 1..MAX_PENDING {
            register().unwrap();
        }
        assert_eq!(pending.entries.lock().unwrap().len(), MAX_PENDING);
        assert!(matches!(register(), Err(RegistrationError::Full(_))));
        assert!(pending.consume(FORM_BINDING, &spent, None).is_err());
        let _oldest_call = pending.consume(FORM_BINDING, &oldest, None).unwrap();
        assert!(pending.consume(FORM_BINDING, &oldest, None).is_err());
    }

    #[test]
    fn poisoned_pending_store_preserves_single_use() {
        let pending = PendingConfirmations::new(CONFIRMATION_TTL, MAX_PENDING);
        let state = pending
            .register(FORM_BINDING, None, planned_call())
            .unwrap();
        std::thread::scope(|scope| {
            let poisoner = scope.spawn(|| {
                let _guard = pending.entries.lock().unwrap();
                panic!("poison the lock");
            });
            assert!(poisoner.join().is_err());
        });
        let _spent = pending.consume(FORM_BINDING, &state, None).unwrap();
        assert!(pending.consume(FORM_BINDING, &state, None).is_err());
    }
}
