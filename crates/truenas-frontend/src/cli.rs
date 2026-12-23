//! Static shell completions and man pages for the workspace binaries.
//!
//! Both binaries offer `completions` and `man` subcommands; this module holds
//! the one implementation they share. Neither needs config or an API client,
//! so callers can run them before loading any configuration.

use std::io;
use std::path::Path;

pub use crate::settings::ConnectionArgs;
use clap::{Command, ValueEnum};
use clap_complete::{Generator as _, Shell};
use clap_complete_nushell::Nushell;

/// Shells a static completion script can be generated for.
///
/// Extends `clap_complete`'s built-in [`Shell`] set with Nushell (via
/// `clap_complete_nushell`), which `clap_complete` does not ship.
#[derive(Clone, Copy, Debug, ValueEnum)]
#[non_exhaustive]
pub enum CompletionShell {
    /// Bash.
    Bash,
    /// Elvish.
    Elvish,
    /// Fish.
    Fish,
    /// Nushell.
    Nushell,
    /// `PowerShell`.
    #[value(name = "powershell")]
    PowerShell,
    /// Zsh.
    Zsh,
}

/// Writes a static shell completion script for `cmd` to the supplied writer.
///
/// # Errors
///
/// Returns the writer's error if the script cannot be written.
pub fn write_completions(
    shell: CompletionShell,
    mut cmd: Command,
    out: &mut dyn io::Write,
) -> io::Result<()> {
    cmd.set_bin_name(cmd.get_name().to_owned());
    cmd.build();
    match shell {
        CompletionShell::Bash => Shell::Bash.try_generate(&cmd, out),
        CompletionShell::Elvish => Shell::Elvish.try_generate(&cmd, out),
        CompletionShell::Fish => Shell::Fish.try_generate(&cmd, out),
        CompletionShell::PowerShell => Shell::PowerShell.try_generate(&cmd, out),
        CompletionShell::Zsh => Shell::Zsh.try_generate(&cmd, out),
        CompletionShell::Nushell => Nushell.try_generate(&cmd, out),
    }
}

/// Generates man pages for `cmd` and all subcommands into `out_dir`, creating
/// the directory if it does not exist.
///
/// # Errors
///
/// Returns an I/O error if `out_dir` cannot be created or a page cannot be
/// written.
pub fn write_man_pages(cmd: Command, out_dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(out_dir)?;
    clap_mangen::generate_to(cmd, out_dir)
}

#[cfg(test)]
mod tests {
    use super::{CompletionShell, write_completions};
    use clap::Command;
    use std::io;

    struct FailingWriter;

    impl io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_completions_generates_nonempty_output_for_every_shell() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Elvish,
            CompletionShell::Fish,
            CompletionShell::Nushell,
            CompletionShell::PowerShell,
            CompletionShell::Zsh,
        ] {
            let mut out = Vec::new();
            write_completions(shell, Command::new("truenas"), &mut out).unwrap();
            let script = String::from_utf8(out).unwrap();
            assert!(
                script.contains("truenas"),
                "expected command name in {shell:?} script: {script}"
            );
        }
    }

    #[test]
    fn write_completions_propagates_writer_errors() {
        let error = write_completions(
            CompletionShell::Bash,
            Command::new("truenas"),
            &mut FailingWriter,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
}
