//! Shared CLI execution primitives: access/confirmation gating, job waiting, and typed changes.
use std::io;

use serde::de::DeserializeOwned;
use truenas_core::{
    Error, JobHandle, JobId, MethodClass,
    access::{Confirmation, Decision, Policy},
    query::Queryable,
};
use truenas_frontend::changes::{ChangeNote, ChangeOutcome, TypedChange};

use crate::{
    CommandClient, Ui,
    ui::Notes,
    utils::error::{job_error, job_start_error},
};

use super::list;

#[derive(clap::Args)]
pub(crate) struct WriteFlags {
    /// Print the preview without sending the call.
    #[arg(short = 'n', long)]
    pub(super) dry_run: bool,
    /// Send without asking (writes already do so).
    #[arg(short = 'y', long)]
    pub(super) yes: bool,
}

#[derive(Clone, Copy, clap::Args)]
pub(crate) struct JobWaitFlags {
    /// Print the job id and exit immediately.
    #[arg(long, conflicts_with = "wait_timeout")]
    pub(super) no_wait: bool,
    /// Stop waiting after this many seconds. The job carries on.
    #[arg(long, value_name = "SECS")]
    pub(super) wait_timeout: Option<u64>,
}

pub(super) fn wait_deadline(seconds: Option<u64>) -> impl Future<Output = ()> {
    let timer = seconds.map(|secs| tokio::time::sleep(std::time::Duration::from_secs(secs)));
    async move {
        match timer {
            Some(timer) => timer.await,
            None => std::future::pending().await,
        }
    }
}

pub(super) fn interrupted(id: JobId) -> crate::Failure {
    crate::Failure::Interrupted { job: Some(id) }
}

pub(super) fn wait_expired(job: JobId, message: String) -> crate::Failure {
    crate::Failure::StillRunning { job, message }
}

pub(super) fn render_preview(preview: &truenas_core::Preview, ui: &Ui) -> crate::Result<()> {
    if ui.json() {
        ui.print_json(preview)
    } else {
        ui.stdout(|out| writeln!(out, "{preview}"))
    }
}

impl WriteFlags {
    pub(super) async fn preview_or_confirm<T, C: AsRef<truenas_core::Call<T>>>(
        &self,
        pending: C,
        ui: &Ui,
        notes: Notes,
    ) -> crate::Result<Option<C>> {
        let terminal = ui.interactive();
        let confirmation = if self.yes {
            Confirmation::Off
        } else {
            Confirmation::Require
        };
        let decision = Policy::new(MethodClass::Destructive, confirmation)
            .dry_run(self.dry_run)
            .can_prompt(terminal)
            .decide(pending)
            .await?;
        if decision.unclassified() {
            ui.unclassified_note(notes)?;
        }
        match decision {
            Decision::PreviewOnly { preview, .. } => {
                render_preview(&preview, ui)?;
                Ok(None)
            }
            Decision::Prompt {
                call,
                preview,
                unclassified,
            } => {
                if !ui.confirm(&preview)? {
                    return Err(Error::Declined {
                        method: preview.method,
                        unclassified,
                    }
                    .into());
                }
                Ok(Some(call))
            }
            Decision::Send { call, .. } => {
                if terminal && self.yes && call.as_ref().class() == MethodClass::Destructive {
                    let preview = call.as_ref().preview().await?;
                    ui.note(preview)?;
                }
                Ok(Some(call))
            }
            _ => Err(io::Error::other("Unsupported access decision.").into()),
        }
    }
}

pub(super) async fn start_job<T: DeserializeOwned>(
    call: truenas_core::JobCall<T>,
    flags: JobWaitFlags,
    ui: &Ui,
) -> crate::Result<Option<T>> {
    let method = call.method().to_owned();
    if flags.no_wait {
        let id = call.start_only().await?;
        ui.started(id, &method)?;
        ui.print_json(&id)?;
        return Ok(None);
    }
    // Listen before announcing the id so Ctrl-C in response to the note is delivered.
    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    let handle = tokio::select! {
        biased;
        received = &mut signal => { received?; return Err(crate::Failure::Interrupted { job: None }); }
        result = call.start() => result.map_err(job_start_error)?,
    };
    let deadline = wait_deadline(flags.wait_timeout);
    ui.started(handle.id(), &method)?;
    wait(handle, deadline, ui, signal).await.map(Some)
}

pub(super) async fn wait<T: DeserializeOwned>(
    mut handle: JobHandle<T>,
    deadline: impl Future<Output = ()>,
    ui: &Ui,
    signal: impl Future<Output = io::Result<()>>,
) -> crate::Result<T> {
    let id = handle.id();
    let mut drew_progress = false;
    let result = tokio::select! {
        biased;
        received = signal => { received?; Err(interrupted(id)) }
        result = async {
            if ui.show_progress() {
                while let Some(report) = handle.progress().await {
                    let report = report.map_err(|error| job_error(error, id))?;
                    ui.progress(&report)?;
                    drew_progress = true;
                }
            }
            handle.wait().await.map_err(|error| job_error(error, id))
        } => result,
        () = deadline => Err(wait_expired(id,
            format!("Job {id} is still running. The wait deadline passed."))),
    };
    if drew_progress {
        ui.note("")?;
    }
    result
}

pub(super) struct ChangeCall<'a, C> {
    pub(super) data: C,
    pub(super) flags: &'a WriteFlags,
    pub(super) notes: Notes,
}

async fn send_change<C: TypedChange>(
    connection: &mut CommandClient<'_>,
    ui: &Ui,
    call: ChangeCall<'_, C>,
) -> crate::Result<Option<ChangeOutcome<C::Output>>> {
    let prepared = call.data.prepare(connection.lazy()?);
    let Some(prepared) = call
        .flags
        .preview_or_confirm(prepared, ui, call.notes)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(prepared.send().await?))
}

pub(super) async fn run_void<C: TypedChange>(
    connection: &mut CommandClient<'_>,
    ui: &Ui,
    call: ChangeCall<'_, C>,
    line: impl FnOnce(&C::Output) -> String,
) -> crate::Result<()> {
    if let Some(outcome) = send_change(connection, ui, call).await? {
        if ui.json() {
            ui.print_json(&outcome.output)?;
        } else {
            let message = line(&outcome.output);
            ui.stdout(|out| writeln!(out, "{message}"))?;
        }
    }
    Ok(())
}

pub(super) async fn run_delete<C, Id>(
    connection: &mut CommandClient<'_>,
    ui: &Ui,
    call: ChangeCall<'_, C>,
    noun: &str,
) -> crate::Result<()>
where
    Id: std::fmt::Display,
    C: TypedChange<Output = truenas_frontend::changes::Deleted<Id>>,
{
    run_void(connection, ui, call, |out| {
        format!("Deleted {noun} {}.", out.id)
    })
    .await
}

pub(super) struct Noun {
    pub(super) singular: &'static str,
    pub(super) plural: &'static str,
}

pub(super) enum Crud<'a, T: Queryable + 'static, C, U, D> {
    List(&'a list::Window<T>),
    Create(&'a C, &'a WriteFlags),
    Update(&'a U, &'a WriteFlags),
    Delete(&'a D, &'a WriteFlags),
}

pub(super) struct TableView<'a, 'b, T, const N: usize> {
    connection: &'a mut CommandClient<'b>,
    ui: &'a Ui,
    headers: [&'static str; N],
    row: fn(&T) -> crate::Result<[String; N]>,
}

impl<T, const N: usize> TableView<'_, '_, T, N> {
    pub(super) async fn list(&mut self, args: &list::Window<T>, plural: &str) -> crate::Result<()>
    where
        T: Queryable + serde::Serialize + 'static,
    {
        list::run(
            self.connection.lazy()?,
            args,
            self.ui,
            (plural, self.headers),
            self.row,
        )
        .await
    }

    pub(super) async fn change<C: TypedChange<Output = T>>(
        &mut self,
        data: C,
        flags: &WriteFlags,
        notes: Notes,
    ) -> crate::Result<()>
    where
        T: serde::Serialize,
    {
        let call = ChangeCall { data, flags, notes };
        if let Some(outcome) = send_change(self.connection, self.ui, call).await? {
            self.ui.changed(
                &outcome.output,
                &format_notes(&outcome.notes),
                self.headers,
                self.row,
            )?;
        }
        Ok(())
    }

    pub(super) async fn crud<C, U, D, Id>(
        &mut self,
        action: Crud<'_, T, C, U, D>,
        noun: Noun,
    ) -> crate::Result<()>
    where
        T: Queryable + serde::Serialize + 'static,
        C: TypedChange<Output = T> + Clone,
        U: TypedChange<Output = T> + Clone,
        D: TypedChange<Output = truenas_frontend::changes::Deleted<Id>> + Clone,
        Id: std::fmt::Display,
    {
        match action {
            Crud::List(window) => self.list(window, noun.plural).await,
            Crud::Create(data, flags) => self.change(data.clone(), flags, Notes::UnlessQuiet).await,
            Crud::Update(data, flags) => self.change(data.clone(), flags, Notes::Always).await,
            Crud::Delete(data, flags) => {
                let call = ChangeCall {
                    data: data.clone(),
                    flags,
                    notes: Notes::Always,
                };
                run_delete(self.connection, self.ui, call, noun.singular).await
            }
        }
    }
}

pub(super) fn table<'a, 'b, T, const N: usize>(
    connection: &'a mut CommandClient<'b>,
    ui: &'a Ui,
    headers: [&'static str; N],
    row: fn(&T) -> crate::Result<[String; N]>,
) -> TableView<'a, 'b, T, N> {
    TableView {
        connection,
        ui,
        headers,
        row,
    }
}

macro_rules! crud_run {
    ($singular:literal, $plural:literal) => {
        pub(crate) async fn run(
            connection: &mut CommandClient<'_>,
            command: &Command,
            ui: &Ui,
        ) -> crate::Result<()> {
            let action = match command {
                Command::List(window) => super::exec::Crud::List(window),
                Command::Create { data, flags } => super::exec::Crud::Create(data, flags),
                Command::Update { data, flags } => super::exec::Crud::Update(data, flags),
                Command::Delete { data, flags } => super::exec::Crud::Delete(data, flags),
            };
            super::exec::table(connection, ui, HEADERS, |r| Ok(row(r)))
                .crud(
                    action,
                    super::exec::Noun {
                        singular: $singular,
                        plural: $plural,
                    },
                )
                .await
        }
    };
}
pub(super) use crud_run;

fn format_notes(notes: &[ChangeNote]) -> String {
    notes
        .iter()
        .map(|note| note.render(|service| format!("truenas service start {service}")))
        .collect::<Vec<_>>()
        .join("\n")
}
