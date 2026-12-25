//! Terminal I/O and presentation settings for one CLI run.
use crate::{Result, output::safe_cell, utils::error::follow_hint};
use serde::Serialize;
use std::{
    fmt::Display,
    io::{self, BufRead as _, ErrorKind, IsTerminal as _, Read as _, Write},
    process::ExitCode,
};
use truenas_frontend::{UNKNOWN_CLASS, logging::LevelFilter};

/// Terminal port abstracting stdio streams, TTY/ANSI detection, and subscriber setup.
pub(crate) trait Terminal: Send + Sync {
    fn write_stdout(
        &self,
        write: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<()>;
    fn flush_stdout(&self) -> io::Result<()>;
    fn write_stderr(
        &self,
        write: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<()>;
    fn read_stdin_line(&self, buf: &mut Vec<u8>) -> io::Result<usize>;
    fn read_stdin_to_end(&self, buf: &mut Vec<u8>) -> io::Result<usize>;
    fn is_interactive(&self) -> bool;
    fn stderr_ansi(&self) -> bool;
    /// Returns a warning when `RUST_LOG` is invalid and was ignored.
    fn install_logging(
        &self,
        level: LevelFilter,
        ansi: bool,
    ) -> truenas_frontend::Result<Option<String>>;
}

/// Production [`Terminal`] backed by process stdio, environment, and global tracing.
pub(crate) struct StdioTerminal;

impl Terminal for StdioTerminal {
    fn write_stdout(
        &self,
        write: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<()> {
        write(&mut io::stdout().lock())
    }

    fn flush_stdout(&self) -> io::Result<()> {
        io::stdout().lock().flush()
    }

    fn write_stderr(
        &self,
        write: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<()> {
        write(&mut io::stderr().lock())
    }

    fn read_stdin_line(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
        io::stdin().lock().read_until(b'\n', buf)
    }

    fn read_stdin_to_end(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
        io::stdin().lock().read_to_end(buf)
    }

    fn is_interactive(&self) -> bool {
        io::stdin().is_terminal() && io::stderr().is_terminal()
    }

    fn stderr_ansi(&self) -> bool {
        anstream::AutoStream::choice(&io::stderr()) != anstream::ColorChoice::Never
    }

    fn install_logging(
        &self,
        level: LevelFilter,
        ansi: bool,
    ) -> truenas_frontend::Result<Option<String>> {
        Ok(truenas_frontend::logging::init(
            level,
            &["truenas_core"],
            ansi,
        )?)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum OutputFormat {
    /// Aligned table.
    #[default]
    Table,
    /// Pretty-printed JSON.
    Json,
    /// Comma-separated values.
    Csv,
}

#[derive(Clone, Copy)]
pub(crate) struct Presentation {
    pub(crate) format: OutputFormat,
    pub(crate) quiet: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Notes {
    Always,
    UnlessQuiet,
}

pub(crate) struct Ui {
    terminal: Box<dyn Terminal>,
    format: OutputFormat,
    quiet: bool,
    ansi: bool,
}

impl Ui {
    pub(crate) fn new(settings: Presentation, terminal: Box<dyn Terminal>) -> Self {
        let ansi = terminal.stderr_ansi();
        Self {
            terminal,
            format: settings.format,
            quiet: settings.quiet,
            ansi,
        }
    }

    pub(crate) fn unparsed(terminal: Box<dyn Terminal>) -> Self {
        let ansi = terminal.stderr_ansi();
        Self {
            terminal,
            format: OutputFormat::Table,
            quiet: false,
            ansi,
        }
    }

    pub(crate) fn json(&self) -> bool {
        self.format == OutputFormat::Json
    }

    pub(crate) fn interactive(&self) -> bool {
        self.terminal.is_interactive()
    }

    pub(crate) fn finish(&self, result: Result<()>) -> ExitCode {
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let mut code = None;
                let _write = self.stderr(|err| {
                    code = Some(error.report(err));
                    Ok(())
                });
                code.unwrap_or_else(|| ExitCode::from(error.exit_code()))
            }
        }
    }

    pub(crate) fn note(&self, message: impl Display) -> io::Result<()> {
        self.stderr(|err| writeln!(err, "{message}"))
    }

    pub(crate) fn unclassified_note(&self, notes: Notes) -> io::Result<()> {
        if !self.quiet || matches!(notes, Notes::Always) {
            self.note(UNKNOWN_CLASS)?;
        }
        Ok(())
    }

    pub(crate) fn started(&self, id: truenas_core::JobId, method: &str) -> Result<()> {
        if !self.quiet {
            let display_name = safe_cell(method);
            self.note(format_args!("job {id} started: {display_name}"))?;
            self.note(follow_hint(id))?;
        }
        Ok(())
    }

    pub(crate) fn confirm(&self, preview: &truenas_core::Preview) -> Result<bool> {
        // Release the stderr lock before reading stdin so single-mutex test
        // terminals cannot deadlock.
        self.stderr(|err| {
            writeln!(err, "{preview}")?;
            writeln!(err, "Send this call? [y/N]")?;
            err.flush()
        })?;
        let mut answer = Vec::new();
        self.terminal
            .read_stdin_line(&mut answer)
            .map_err(crate::Failure::Stdin)?;
        Ok(is_yes_answer(&answer))
    }

    pub(crate) fn read_stdin(&self) -> Result<Vec<u8>> {
        let mut input = Vec::new();
        self.terminal
            .read_stdin_to_end(&mut input)
            .map_err(crate::Failure::Stdin)?;
        Ok(input)
    }

    pub(crate) fn progress(&self, report: &truenas_core::JobProgress) -> io::Result<()> {
        let percent = report
            .percent
            .map_or_else(|| "-".into(), |n| format!("{n}%"));
        let description = safe_cell(report.description.as_deref().unwrap_or_default());
        self.stderr(|err| {
            write!(err, "\r\x1b[2K{percent} {description}")?;
            err.flush()
        })
    }

    pub(crate) fn init_logging(&self, config: &truenas_frontend::Config) -> Result<()> {
        let ignored = self
            .terminal
            .install_logging(config.log_level(), self.ansi)?;
        self.warn(config.warnings().chain(ignored.as_deref()))
    }

    /// Prints startup warnings unless `--quiet` is set.
    pub(crate) fn warn<'a>(&self, warnings: impl IntoIterator<Item = &'a str>) -> Result<()> {
        if !self.quiet {
            for warning in warnings {
                self.note(format_args!("truenas: warning: {warning}"))?;
            }
        }
        Ok(())
    }

    /// Flush while errors can still determine the exit code. Only a broken pipe
    /// from stdout means the downstream reader has finished.
    pub(crate) fn stdout(
        &self,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> Result<()> {
        let mut write = Some(write);
        let result = self.terminal.write_stdout(&mut |out| {
            if let Some(write) = write.take() {
                write(out)
            } else {
                Ok(())
            }
        });
        self.stdout_result(result)
    }

    pub(crate) fn stdout_result(&self, result: io::Result<()>) -> Result<()> {
        match result.and_then(|()| self.terminal.flush_stdout()) {
            Err(error) if error.kind() == ErrorKind::BrokenPipe => {
                Err(crate::Failure::StdoutClosed)
            }
            result => result.map_err(|error| {
                io::Error::other(format!("could not write stdout: {error}")).into()
            }),
        }
    }

    fn stderr(&self, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        let mut write = Some(write);
        self.terminal.write_stderr(&mut |err| {
            if let Some(write) = write.take() {
                write(err)
            } else {
                Ok(())
            }
        })
    }

    /// Renders `data` as pretty JSON and writes it to stdout.
    pub(crate) fn print_json<T: Serialize>(&self, data: &T) -> Result<()> {
        let json = serde_json::to_string_pretty(data)?;
        self.stdout(|out| writeln!(out, "{json}"))
    }

    /// Prints one row below its column headers.
    pub(crate) fn print_record<const N: usize>(
        &self,
        headers: [&str; N],
        values: [&str; N],
    ) -> Result<()> {
        self.print_table(headers, vec![values.map(str::to_owned)])
    }

    pub(crate) fn show_progress(&self) -> bool {
        !self.quiet && self.ansi
    }

    pub(crate) fn changed<T: Serialize, const N: usize>(
        &self,
        record: &T,
        note: &str,
        headers: [&str; N],
        row: impl FnOnce(&T) -> Result<[String; N]>,
    ) -> Result<()> {
        if !self.quiet {
            self.note(note)?;
        }
        if self.json() {
            self.print_json(record)
        } else {
            self.print_table(headers, vec![row(record)?])
        }
    }

    /// Prints the shared list envelope or a table and its truncation note.
    pub(crate) fn print<T: Serialize, const N: usize>(
        &self,
        list: &truenas_core::query::List<T>,
        noun: &str,
        headers: [&str; N],
        row: impl Fn(&T) -> Result<[String; N]>,
    ) -> Result<()> {
        if self.json() {
            return self.print_json(list);
        }
        self.print_table(headers, list.items.iter().map(row).collect::<Result<_>>()?)?;
        if list.more && !self.quiet {
            self.note(format_args!(
                "showing the first {} {noun}; more exist. Use --limit and --offset to select a window.",
                list.items.len()
            ))?;
        }
        Ok(())
    }

    /// Renders a list or record in the selected tabular format (`table` or `csv`).
    fn print_table<const N: usize>(
        &self,
        headers: [&str; N],
        rows: Vec<[String; N]>,
    ) -> Result<()> {
        match self.format {
            OutputFormat::Csv => self.stdout(|out| crate::output::write_csv(out, headers, rows)),
            OutputFormat::Table | OutputFormat::Json => {
                self.stdout(|out| crate::output::write_table(out, headers, rows))
            }
        }
    }
}

fn is_yes_answer(answer: &[u8]) -> bool {
    matches!(answer, b"y" | b"y\n" | b"y\r\n")
}

#[cfg(test)]
pub(crate) use memory::MemoryTerminal;

#[cfg(test)]
mod memory {
    use super::{ErrorKind, LevelFilter, Terminal};
    use std::{
        io::{self, BufRead as _, Cursor, Read as _, Write},
        sync::{Arc, Mutex, PoisonError},
    };

    struct MemoryState {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        stdin: Cursor<Vec<u8>>,
        stdin_error: Option<ErrorKind>,
        interactive: bool,
        ansi: bool,
        stdout_write_error: Option<ErrorKind>,
        stdout_flush_error: Option<ErrorKind>,
    }

    /// In-memory [`Terminal`] for in-process CLI tests.
    pub(crate) struct MemoryTerminal {
        state: Arc<Mutex<MemoryState>>,
    }

    impl Clone for MemoryTerminal {
        fn clone(&self) -> Self {
            Self {
                state: Arc::clone(&self.state),
            }
        }
    }

    impl MemoryTerminal {
        pub(crate) fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(MemoryState {
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    stdin: Cursor::new(Vec::new()),
                    stdin_error: None,
                    interactive: false,
                    ansi: false,
                    stdout_write_error: None,
                    stdout_flush_error: None,
                })),
            }
        }

        pub(crate) fn with_stdin(self, bytes: impl Into<Vec<u8>>) -> Self {
            self.lock().stdin = Cursor::new(bytes.into());
            self
        }

        pub(crate) fn with_stdin_error(self, kind: ErrorKind) -> Self {
            self.lock().stdin_error = Some(kind);
            self
        }

        pub(crate) fn with_interactive(self, interactive: bool) -> Self {
            self.lock().interactive = interactive;
            self
        }

        pub(crate) fn with_ansi(self, ansi: bool) -> Self {
            self.lock().ansi = ansi;
            self
        }

        pub(crate) fn with_stdout_write_error(self, kind: ErrorKind) -> Self {
            self.lock().stdout_write_error = Some(kind);
            self
        }

        pub(crate) fn with_stdout_flush_error(self, kind: ErrorKind) -> Self {
            self.lock().stdout_flush_error = Some(kind);
            self
        }

        pub(crate) fn stdout(&self) -> Vec<u8> {
            self.lock().stdout.clone()
        }

        pub(crate) fn stderr(&self) -> Vec<u8> {
            self.lock().stderr.clone()
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, MemoryState> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    impl Terminal for MemoryTerminal {
        fn write_stdout(
            &self,
            write: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
        ) -> io::Result<()> {
            let mut state = self.lock();
            if let Some(kind) = state.stdout_write_error {
                return Err(io::Error::new(kind, "injected stdout write error"));
            }
            write(&mut state.stdout)
        }

        fn flush_stdout(&self) -> io::Result<()> {
            let state = self.lock();
            if let Some(kind) = state.stdout_flush_error {
                return Err(io::Error::new(kind, "injected stdout flush error"));
            }
            Ok(())
        }

        fn write_stderr(
            &self,
            write: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
        ) -> io::Result<()> {
            let mut state = self.lock();
            write(&mut state.stderr)
        }

        fn read_stdin_line(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
            let mut state = self.lock();
            if let Some(kind) = state.stdin_error {
                return Err(kind.into());
            }
            state.stdin.read_until(b'\n', buf)
        }

        fn read_stdin_to_end(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
            let mut state = self.lock();
            if let Some(kind) = state.stdin_error {
                return Err(kind.into());
            }
            state.stdin.read_to_end(buf)
        }

        fn is_interactive(&self) -> bool {
            self.lock().interactive
        }

        fn stderr_ansi(&self) -> bool {
            self.lock().ansi
        }

        fn install_logging(
            &self,
            _level: LevelFilter,
            _ansi: bool,
        ) -> truenas_frontend::Result<Option<String>> {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MemoryTerminal, OutputFormat, Presentation, Ui};
    use std::assert_matches;
    use std::io::ErrorKind;

    #[tokio::test]
    async fn prompt_accepts_only_a_lowercase_y() {
        let client = truenas_core::Client::builder("https://localhost", "admin", "unused")
            .connect_lazy()
            .unwrap();
        let preview = client.call("core.job_abort", [42]).preview().await.unwrap();
        let expected_stderr = format!("{preview}\nSend this call? [y/N]\n");
        for (answer, send) in [
            (&b"y\n"[..], true),
            (b"y\r\n", true),
            (b"y", true),
            (b"", false),
            (b"\n", false),
            (b"n\ny\n", false),
            (b"Y\n", false),
            (b"yes\n", false),
            (b" y\n", false),
            (b"\xff\n", false),
        ] {
            let terminal = MemoryTerminal::new()
                .with_interactive(true)
                .with_stdin(answer);
            let ui = Ui::new(
                Presentation {
                    format: OutputFormat::Table,
                    quiet: false,
                },
                Box::new(terminal.clone()),
            );
            assert_eq!(ui.confirm(&preview).unwrap(), send, "{answer:?}");
            assert_eq!(terminal.stderr(), expected_stderr.as_bytes());
        }
    }

    #[test]
    fn broken_pipe_maps_to_stdout_closed_on_write_and_flush() {
        for terminal in [
            MemoryTerminal::new().with_stdout_write_error(ErrorKind::BrokenPipe),
            MemoryTerminal::new().with_stdout_flush_error(ErrorKind::BrokenPipe),
        ] {
            let ui = Ui::unparsed(Box::new(terminal.clone()));
            let result = ui.stdout(|out| writeln!(out, "hello"));
            assert_matches!(result, Err(crate::Failure::StdoutClosed));
            let code = ui.finish(result);
            assert_eq!(
                format!("{code:?}"),
                format!("{:?}", std::process::ExitCode::SUCCESS)
            );
            assert_eq!(terminal.stderr(), [] as [u8; 0]);
        }
    }

    #[test]
    fn failed_stdin_read_names_standard_input_and_not_the_output() {
        let terminal = MemoryTerminal::new().with_stdin_error(ErrorKind::PermissionDenied);
        let ui = Ui::unparsed(Box::new(terminal.clone()));
        let code = ui.finish(ui.read_stdin().map(|_input| ()));
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", std::process::ExitCode::from(1))
        );
        assert_eq!(
            String::from_utf8(terminal.stderr()).unwrap(),
            "truenas: could not read standard input: permission denied\n"
        );
    }

    #[test]
    fn other_stdout_errors_map_to_local_failure() {
        let terminal = MemoryTerminal::new().with_stdout_write_error(ErrorKind::WriteZero);
        let ui = Ui::unparsed(Box::new(terminal.clone()));
        let result = ui.stdout(|out| writeln!(out, "hello"));
        assert_matches!(result, Err(crate::Failure::Local(_)));
        let code = ui.finish(result);
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", std::process::ExitCode::from(1))
        );
        let err = String::from_utf8(terminal.stderr()).unwrap();
        assert!(err.starts_with("truenas: "), "{err}");
        assert!(err.contains("stdout"), "{err}");
    }
}
