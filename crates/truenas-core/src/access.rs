//! Optional access and confirmation policy for an unsent call.
use crate::{Call, Error, JobCall, MethodClass, Preview, Result};

/// How the caller can confirm a destructive change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Confirmation {
    /// Send without confirmation.
    Off,
    /// Prompt when interactive or elicitation-capable; send directly otherwise.
    Auto,
    /// Require an interactive or elicitation confirmation; refuse if unavailable.
    Require,
}

/// Access level, confirmation setting and call-time options evaluated against an unsent call.
///
/// # Examples
///
/// ```
/// use truenas_core::{
///     Client, MethodClass,
///     access::{Confirmation, Decision, Policy},
/// };
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> truenas_core::Result<()> {
/// let client = Client::builder("https://nas.example", "admin", "1-key").connect_lazy()?;
/// let policy = Policy::new(MethodClass::Write, Confirmation::Auto);
///
/// // A dry run yields only the preview, and the call is dropped.
/// let ping = client.call("core.ping", ());
/// let decision = policy.dry_run(true).decide(ping).await?;
/// assert!(matches!(decision, Decision::PreviewOnly { .. }));
///
/// // A destructive method exceeds the write level.
/// let delete = client.datasets().delete("tank/scratch");
/// assert!(policy.decide(delete).await.is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    level: MethodClass,
    confirmation: Confirmation,
    dry_run: bool,
    can_prompt: bool,
}

impl Policy {
    /// Builds a policy at the given access level and confirmation setting,
    /// with `dry_run` and `can_prompt` off.
    #[must_use]
    pub fn new(level: MethodClass, confirmation: Confirmation) -> Self {
        Self {
            level,
            confirmation,
            dry_run: false,
            can_prompt: false,
        }
    }

    /// Sets whether the call should only produce a preview without being sent.
    #[must_use]
    pub fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    /// Sets whether the caller can present an interactive confirmation prompt.
    #[must_use]
    pub fn can_prompt(mut self, can_prompt: bool) -> Self {
        self.can_prompt = can_prompt;
        self
    }

    /// Decides whether a call may be sent, previewed or must be confirmed first.
    ///
    /// Accepts a [`Call`], a [`JobCall`] or a wrapper implementing [`AsRef<Call<T>>`].
    /// The call is consumed, so one that yields [`Decision::PreviewOnly`] cannot be sent.
    /// The call itself is never sent here. Building a preview can read its target.
    ///
    /// # Errors
    /// Refuses before any preview with:
    ///
    /// - [`Error::AccessRefused`]: the method's class exceeds the access level.
    /// - [`Error::NoChanges`]: a typed update changes nothing.
    /// - [`Error::ConfirmationRequired`]: a destructive call needs a prompt under
    ///   [`Confirmation::Require`] and the caller cannot show one.
    ///
    /// Otherwise returns the errors of [`Call::preview`].
    pub async fn decide<T, C: AsRef<Call<T>>>(self, call: C) -> Result<Decision<C>> {
        let (class, unclassified) = {
            let inner = call.as_ref();
            check(inner, self.level)?;
            if let Err(error @ Error::NoChanges { .. }) = inner.params() {
                return Err(error);
            }
            (inner.class(), MethodClass::lookup(inner.method()).is_none())
        };
        if self.dry_run {
            let preview = call.as_ref().preview().await?;
            return Ok(Decision::PreviewOnly {
                preview,
                unclassified,
            });
        }
        if class == MethodClass::Destructive {
            match (self.confirmation, self.can_prompt) {
                (Confirmation::Off, _) | (Confirmation::Auto, false) => {}
                (Confirmation::Require, false) => {
                    return Err(Error::ConfirmationRequired {
                        method: call.as_ref().method().into(),
                        unclassified,
                    });
                }
                (Confirmation::Auto | Confirmation::Require, true) => {
                    let preview = call.as_ref().preview().await?;
                    return Ok(Decision::Prompt {
                        call,
                        preview,
                        unclassified,
                    });
                }
            }
        }
        Ok(Decision::Send { call, unclassified })
    }
}

/// The next action on a consumed call. A refusal is returned as an [`Error`].
#[must_use = "nothing is sent until the call inside the decision is sent"]
#[non_exhaustive]
pub enum Decision<C> {
    /// Display the dry-run preview and finish. The call has been dropped.
    PreviewOnly {
        /// The exact call and its current effects.
        preview: Preview,
        /// The method has no assigned class and is treated as destructive.
        unclassified: bool,
    },
    /// Show the preview and prompt for confirmation before sending the call.
    Prompt {
        /// The original call to send once confirmed.
        call: C,
        /// The exact call and its current effects.
        preview: Preview,
        /// The method has no assigned class and is treated as destructive.
        unclassified: bool,
    },
    /// Send the original call directly.
    Send {
        /// The original call to send.
        call: C,
        /// The method has no assigned class and is treated as destructive.
        unclassified: bool,
    },
}

impl<C> Decision<C> {
    /// Whether the method has no assigned class and is treated as destructive.
    #[must_use]
    pub fn unclassified(&self) -> bool {
        match self {
            Self::PreviewOnly { unclassified, .. }
            | Self::Prompt { unclassified, .. }
            | Self::Send { unclassified, .. } => *unclassified,
        }
    }
}

/// Whether a method of this class is permitted at the access level.
#[must_use]
pub fn allowed(class: MethodClass, level: MethodClass) -> bool {
    class <= level
}

impl<T> AsRef<Call<T>> for Call<T> {
    fn as_ref(&self) -> &Call<T> {
        self
    }
}

impl<T> AsRef<Call<T>> for JobCall<T> {
    fn as_ref(&self) -> &Call<T> {
        &self.0
    }
}

/// Checks the access level before an adapter reports an argument error.
///
/// # Errors
/// Returns [`Error::AccessRefused`] when the method exceeds the level.
pub fn check<T>(call: &Call<T>, level: MethodClass) -> Result<()> {
    let class = call.class();
    if !allowed(class, level) {
        return Err(Error::AccessRefused {
            method: call.method().into(),
            class,
            level,
            unclassified: MethodClass::lookup(call.method()).is_none(),
        });
    }
    Ok(())
}
