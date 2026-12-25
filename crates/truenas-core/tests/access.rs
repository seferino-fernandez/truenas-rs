//! Exercise the policy through the public API an embedder uses.
use std::assert_matches;
use truenas_core::{
    Client, Error, MethodClass, Preview, UpdateDataset,
    access::{Confirmation, Decision, Policy},
};

#[derive(Clone, Copy)]
struct Case<'a> {
    method: &'a str,
    class: MethodClass,
    unclassified: bool,
    level: MethodClass,
    confirmation: Confirmation,
    dry_run: bool,
    can_prompt: bool,
}

impl Case<'_> {
    fn must_confirm(self) -> bool {
        self.class == MethodClass::Destructive
            && self.level == MethodClass::Destructive
            && self.confirmation != Confirmation::Off
            && !self.dry_run
    }

    fn matches_preview(self, preview: &Preview, unclassified: bool) -> bool {
        (preview.method.as_str(), preview.class, unclassified)
            == (self.method, self.class, self.unclassified)
    }

    fn verify<T, C: AsRef<truenas_core::Call<T>>>(
        self,
        decision: truenas_core::Result<Decision<C>>,
    ) {
        use Confirmation::{Auto, Require};
        let must_confirm = self.must_confirm();
        let sends_without_prompt = !must_confirm || (self.confirmation == Auto && !self.can_prompt);
        let correct = match decision {
            Err(Error::AccessRefused {
                method,
                class,
                level,
                unclassified,
            }) => {
                self.class > self.level
                    && (method.as_str(), class, level, unclassified)
                        == (self.method, self.class, self.level, self.unclassified)
            }
            Err(Error::ConfirmationRequired {
                method,
                unclassified,
            }) => {
                must_confirm
                    && self.confirmation == Require
                    && !self.can_prompt
                    && (method.as_str(), unclassified) == (self.method, self.unclassified)
            }
            Ok(decision) => {
                assert_eq!(decision.unclassified(), self.unclassified);
                match decision {
                    Decision::PreviewOnly {
                        preview,
                        unclassified,
                    } => {
                        self.class <= self.level
                            && self.dry_run
                            && self.matches_preview(&preview, unclassified)
                    }
                    Decision::Prompt {
                        call,
                        preview,
                        unclassified,
                    } => {
                        must_confirm
                            && self.can_prompt
                            && call.as_ref().method() == self.method
                            && self.matches_preview(&preview, unclassified)
                    }
                    Decision::Send { call, unclassified } => {
                        self.class <= self.level
                            && !self.dry_run
                            && sends_without_prompt
                            && call.as_ref().method() == self.method
                            && unclassified == self.unclassified
                    }
                    _ => false,
                }
            }
            Err(_) => false,
        };
        assert!(
            correct,
            "wrong decision for {}, {}, {:?}, dry={}, can_prompt={}",
            self.method, self.level, self.confirmation, self.dry_run, self.can_prompt
        );
    }
}

#[derive(Clone, Copy)]
struct MethodCase {
    method: &'static str,
    class: MethodClass,
    unclassified: bool,
}

async fn check_policy(
    client: &Client,
    target: MethodCase,
    level: MethodClass,
    confirmation: Confirmation,
) {
    let base = Policy::new(level, confirmation);
    assert_eq!(base, base.dry_run(false).can_prompt(false));
    for (dry_run, can_prompt) in [(false, false), (false, true), (true, false), (true, true)] {
        let policy = base.dry_run(dry_run).can_prompt(can_prompt);
        let case = Case {
            method: target.method,
            class: target.class,
            unclassified: target.unclassified,
            level,
            confirmation,
            dry_run,
            can_prompt,
        };
        case.verify(policy.decide(client.call(target.method, ())).await);
        case.verify(policy.decide(client.job(target.method, ())).await);
    }
}

#[tokio::test]
async fn access_matrix_for_calls_and_jobs() {
    use Confirmation::{Auto, Off, Require};
    use MethodClass::{Destructive, Read, Write};
    let client = Client::builder("https://localhost", "admin", "unused")
        .connect_lazy()
        .unwrap();
    for target in [
        MethodCase {
            method: "core.ping",
            class: Read,
            unclassified: false,
        },
        MethodCase {
            method: "service.start",
            class: Write,
            unclassified: false,
        },
        MethodCase {
            method: "core.job_abort",
            class: Destructive,
            unclassified: false,
        },
        MethodCase {
            method: "core.bulk",
            class: Destructive,
            unclassified: true,
        },
    ] {
        for level in [Read, Write, Destructive] {
            for confirmation in [Off, Auto, Require] {
                check_policy(&client, target, level, confirmation).await;
            }
        }
    }
}

#[tokio::test]
async fn policy_orders_access_before_no_changes_before_dry_run_and_confirmation() {
    let client = Client::builder("https://localhost", "admin", "unused")
        .connect_lazy()
        .unwrap();

    let access_refused = Policy::new(MethodClass::Write, Confirmation::Require)
        .decide(client.datasets().update(UpdateDataset::new("tank/media")))
        .await;
    assert_matches!(access_refused.map(drop), Err(Error::AccessRefused { .. }));

    for dry_run in [false, true] {
        let no_changes = Policy::new(MethodClass::Destructive, Confirmation::Require)
            .dry_run(dry_run)
            .decide(client.datasets().update(UpdateDataset::new("tank/media")))
            .await;
        assert_matches!(no_changes.map(drop), Err(Error::NoChanges { .. }));
    }
}
