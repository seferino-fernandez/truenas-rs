mod params;

use std::{
    fmt,
    panic::{RefUnwindSafe, UnwindSafe},
};

use futures_util::future::BoxFuture;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, value::RawValue};

use crate::{Client, Error, MethodClass, Result};

/// The method, exact arguments and potential effects of an unsent call.
#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Preview {
    /// The method name exactly as supplied.
    pub method: String,
    /// The positional JSON arguments that will be sent.
    pub params: Value,
    /// The class assigned to the method.
    pub class: MethodClass,
    /// Sentences describing what stands to be lost. Empty for raw calls and writes.
    pub at_stake: Vec<String>,
}

impl fmt::Display for Preview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})\n{}", self.method, self.class, self.params)?;
        if !self.at_stake.is_empty() {
            f.write_str("\nAt stake:")?;
            for sentence in &self.at_stake {
                write!(f, "\n{sentence}")?;
            }
        }
        Ok(())
    }
}

type Effects<'a> = BoxFuture<'a, Result<Vec<String>>>;
type ReadTarget<D> = for<'a> fn(&'a Client, &'a D) -> Effects<'a>;

trait AtStake: Send + Sync + UnwindSafe + RefUnwindSafe {
    fn read<'a>(&'a self, client: &'a Client) -> Effects<'a>;
}

struct Target<D> {
    data: D,
    read: ReadTarget<D>,
}

impl<D: Send + Sync + UnwindSafe + RefUnwindSafe> AtStake for Target<D> {
    fn read<'a>(&'a self, client: &'a Client) -> Effects<'a> {
        (self.read)(client, &self.data)
    }
}

pub(crate) type ErrorTranslator =
    Box<dyn FnOnce(Error) -> Error + Send + Sync + UnwindSafe + RefUnwindSafe>;
pub(crate) type ResultDecoder<T> = fn(MethodResult) -> Result<T>;

/// What a method returned, in the form it arrived in.
pub(crate) enum MethodResult {
    /// The reply to a call, left as JSON text so it is decoded once, into its final type.
    Reply(Box<RawValue>),
    /// The result of a job, from an event or a job lookup that is already decoded.
    Job(Value),
}

impl MethodResult {
    pub(crate) fn decode<T: DeserializeOwned>(self) -> Result<T> {
        match self {
            Self::Reply(json) => decode_json(&json),
            Self::Job(value) => {
                serde_json::from_value(value).map_err(|_decode_error| Error::UnexpectedResponse)
            }
        }
    }
}

pub(crate) fn decode_json<T: DeserializeOwned>(json: &RawValue) -> Result<T> {
    serde_json::from_str(json.get()).map_err(|_decode_error| Error::UnexpectedResponse)
}

pub(crate) fn translate_error(translate: Option<ErrorTranslator>, error: Error) -> Error {
    if matches!(error, Error::Api(_) | Error::InvalidArguments(_))
        && let Some(translate) = translate
    {
        translate(error)
    } else {
        error
    }
}

pub(crate) struct CallParts<T> {
    pub(crate) client: Client,
    pub(crate) method: String,
    pub(crate) params: Value,
    pub(crate) translate: Option<ErrorTranslator>,
    pub(crate) decode_result: ResultDecoder<T>,
}

/// An owned, unsent method call on one authenticated connection.
///
/// Building a call sends nothing, so its method, arguments and class can be
/// inspected offline. Only [`preview`](Self::preview) and [`send`](Self::send)
/// use the connection.
///
/// # Examples
///
/// ```
/// use serde_json::json;
/// use truenas_core::{Client, MethodClass, NewDataset};
///
/// # fn main() -> truenas_core::Result<()> {
/// let client = Client::builder("https://nas.example", "admin", "1-key").connect_lazy()?;
/// let create = client
///     .datasets()
///     .create(NewDataset::new("tank/media").quota(1_073_741_824));
///
/// assert_eq!(create.method(), "pool.dataset.create");
/// assert_eq!(create.class(), MethodClass::Write);
/// assert_eq!(
///     create.params()?,
///     &json!([{"name": "tank/media", "quota": 1_073_741_824_u64}])
/// );
/// # Ok(())
/// # }
/// ```
#[must_use = "a call does nothing until send()"]
#[non_exhaustive]
pub struct Call<T> {
    client: Client,
    method: String,
    params: Result<Value>,
    at_stake: Option<Box<dyn AtStake>>,
    translate: Option<ErrorTranslator>,
    decode_result: ResultDecoder<T>,
}

impl Call<Value> {
    pub(crate) fn new(client: Client, method: String, params: impl Serialize) -> Self {
        let params = params::positional(params).ok_or(Error::InvalidParams);
        Self {
            client,
            method,
            params,
            at_stake: None,
            translate: None,
            decode_result: MethodResult::decode,
        }
    }

    pub(crate) fn decode_deleted(self) -> Call<()> {
        self.decode_with(|result| {
            if result.decode()? {
                Ok(())
            } else {
                Err(Error::UnexpectedResponse)
            }
        })
    }

    /// Decodes the eventual response into the caller's type.
    ///
    /// A response that does not match `U` makes [`send`](Self::send) return
    /// [`Error::UnexpectedResponse`]. By then `TrueNAS` has already run the method.
    pub fn decode<U: DeserializeOwned>(self) -> Call<U> {
        self.decode_with(MethodResult::decode)
    }
}

impl<T> Call<T> {
    pub(crate) fn require_changes(mut self, has_changes: bool, fields: &'static str) -> Self {
        if !has_changes {
            self.params = Err(Error::NoChanges {
                method: self.method.clone(),
                fields,
            });
        }
        self
    }

    pub(crate) fn with_error_translation(
        mut self,
        translate: impl FnOnce(Error) -> Error + Send + Sync + UnwindSafe + RefUnwindSafe + 'static,
    ) -> Self {
        self.translate = Some(Box::new(translate));
        self
    }

    pub(crate) fn with_at_stake<D>(mut self, data: D, read: ReadTarget<D>) -> Self
    where
        D: Send + Sync + UnwindSafe + RefUnwindSafe + 'static,
    {
        self.at_stake = Some(Box::new(Target { data, read }));
        self
    }

    /// The method name exactly as supplied.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// The positional arguments that will be sent.
    ///
    /// # Errors
    /// Returns [`Error::NoChanges`] for an empty typed update or [`Error::InvalidParams`]
    /// if the input cannot be serialized as arguments.
    pub fn params(&self) -> Result<&Value> {
        self.params.as_ref().map_err(Clone::clone)
    }

    /// The class of the method, regardless of the call's arguments.
    pub fn class(&self) -> MethodClass {
        MethodClass::of(self.method())
    }

    /// Shows the exact call that would be sent, without sending it.
    ///
    /// Previewing a typed destructive call reads its target to describe what is at
    /// stake. Any other preview is built locally and needs no connection.
    ///
    /// # Errors
    /// Returns [`Error::NoChanges`] for an empty typed update or [`Error::InvalidParams`]
    /// if the input cannot be serialized as arguments.
    /// When a typed destructive call's target does not exist, returns [`Error::NotFound`].
    /// Other failures reading the target are those of [`send`](Self::send).
    pub async fn preview(&self) -> Result<Preview> {
        let params = self.params()?;
        Ok(Preview {
            method: self.method.clone(),
            params: params.clone(),
            class: self.class(),
            at_stake: match &self.at_stake {
                Some(target) => target.read(&self.client).await?,
                None => Vec::new(),
            },
        })
    }

    pub(crate) fn into_parts(self) -> Result<CallParts<T>> {
        Ok(CallParts {
            client: self.client,
            method: self.method,
            params: self.params?,
            translate: self.translate,
            decode_result: self.decode_result,
        })
    }

    /// Returns the same call with its response left as JSON.
    pub fn raw(self) -> Call<Value> {
        self.decode_with(MethodResult::decode)
    }

    pub(crate) fn decode_with<U>(self, decode_result: ResultDecoder<U>) -> Call<U> {
        Call {
            client: self.client,
            method: self.method,
            params: self.params,
            at_stake: self.at_stake,
            translate: self.translate,
            decode_result,
        }
    }
}

impl<T: DeserializeOwned> Call<T> {
    /// Sends the request once and decodes the matching reply.
    ///
    /// Connects first if the client has no open connection. The client's call timeout
    /// covers that connection, the wait for a slot and the reply.
    ///
    /// # Errors
    /// Nothing was sent when this returns:
    ///
    /// - [`Error::NoChanges`], [`Error::InvalidParams`] or [`Error::RequestTooLarge`]:
    ///   the arguments cannot be sent.
    /// - Any error of [`ClientBuilder::connect`](crate::ClientBuilder::connect): no
    ///   connection was available and opening one failed.
    /// - [`Error::ClientClosed`]: [`Client::close`](crate::Client::close) ran before
    ///   the call was sent.
    ///
    /// `TrueNAS` answered when this returns:
    ///
    /// - [`Error::MethodUnavailable`]: this API version has no such method.
    /// - [`Error::NotAuthorized`]: the key may not call the method.
    /// - [`Error::InvalidArguments`]: `TrueNAS` rejected the arguments.
    /// - [`Error::Api`]: the method failed.
    /// - [`Error::UnexpectedResponse`]: the reply does not match `T`. A change may
    ///   have taken effect.
    ///
    /// The call may or may not have taken effect after [`Error::CallTimedOut`],
    /// [`Error::ConnectionLost`], [`Error::SessionEnded`] or
    /// [`Error::CallInterrupted`]. For these, [`Error::outcome_unknown`] returns
    /// `true`. The client never resends a call.
    ///
    /// # Cancel safety
    /// Dropping the future withdraws a call that is still waiting for a slot. A call
    /// already sent runs to completion on `TrueNAS` and its reply is discarded.
    pub async fn send(self) -> Result<T> {
        let parts = self.into_parts()?;
        let reply = parts
            .client
            .request(parts.method, parts.params)
            .await
            .map_err(|error| translate_error(parts.translate, error))?;
        (parts.decode_result)(MethodResult::Reply(reply))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn reply(json: &str) -> MethodResult {
        MethodResult::Reply(serde_json::from_str(json).unwrap())
    }

    /// Test fault: `TrueNAS` builds its replies from mappings, so it should never repeat a key.
    #[test]
    fn a_typed_reply_refuses_a_repeated_key() {
        #[derive(Debug, serde::Deserialize)]
        struct Row {
            id: u64,
        }

        assert_eq!(reply(r#"{"id":1}"#).decode::<Row>().unwrap().id, 1);
        let repeated = r#"{"id":1,"id":2}"#;
        assert!(matches!(
            reply(repeated).decode::<Row>(),
            Err(Error::UnexpectedResponse)
        ));
        assert_eq!(reply(repeated).decode::<Value>().unwrap(), json!({"id": 2}));
    }

    #[test]
    fn preview_display_lists_each_at_stake_sentence() {
        let preview = Preview {
            method: "core.job_abort".to_owned(),
            params: json!([1]),
            class: MethodClass::Destructive,
            at_stake: vec![
                "The job may carry on.".to_owned(),
                "The job may be left partly done.".to_owned(),
            ],
        };
        assert_eq!(
            preview.to_string(),
            "core.job_abort (destructive)\n[1]\nAt stake:\nThe job may carry on.\nThe job may be left partly done."
        );
    }
}
