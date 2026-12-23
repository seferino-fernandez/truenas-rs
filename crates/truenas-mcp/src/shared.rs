//! Command-line arguments for the MCP server.

use clap::{Parser, Subcommand};
use clap_verbosity_flag::Verbosity;
use std::path::PathBuf;

use truenas_frontend::ConfigOverrides;
use truenas_frontend::cli::{CompletionShell, ConnectionArgs};

/// CLI arguments for the MCP server.
#[derive(Parser)]
#[command(
    name = "truenas-mcp",
    about = "MCP server exposing the TrueNAS API",
    version
)]
pub(crate) struct Args {
    /// Optional subcommand. When omitted, the MCP server runs.
    #[command(subcommand)]
    pub command: Option<Command>,

    #[expect(
        clippy::doc_markdown,
        reason = "clap renders this doc comment verbatim as --help text, so backticks would show"
    )]
    /// Restrict the MCP server to read-only tools [env: TRUENAS_MCP_READ_ONLY].
    #[arg(long)]
    pub read_only: bool,

    #[expect(
        clippy::doc_markdown,
        reason = "clap renders this doc comment verbatim as --help text, so backticks would show"
    )]
    /// Path to config.toml [env: TRUENAS_CONFIG]. A path named here or by
    /// TRUENAS_CONFIG must exist.
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Logging verbosity: `-v` warn, `-vv` info, `-vvv` debug, `-vvvv` trace;
    /// `-q` silences output. When passed, overrides `TRUENAS_LOG_LEVEL` and
    /// `[log] level`; with none of them set, the default is info. `RUST_LOG`
    /// still overrides everything.
    #[command(flatten)]
    pub verbosity: Verbosity,

    #[command(flatten)]
    connection: ConnectionArgs<false>,
}

/// Subcommands for the MCP server binary.
#[derive(Subcommand)]
pub(crate) enum Command {
    /// Generate a shell completion script (bash, elvish, fish, nushell,
    /// powershell, zsh).
    Completions {
        /// Shell to generate the completion script for.
        shell: CompletionShell,
    },
    #[expect(
        clippy::doc_markdown,
        reason = "clap renders this doc comment verbatim as --help text, so backticks would show"
    )]
    /// Generate man pages for the server and all subcommands into <OUT_DIR>.
    Man {
        /// Directory to write the generated man pages into (created if missing).
        out_dir: PathBuf,
    },
}

impl Args {
    /// Returns the CLI flags as the loader's top layer.
    pub(crate) fn overrides(&self) -> ConfigOverrides {
        ConfigOverrides::from_flags(&self.connection)
            .with_read_only(self.read_only)
            .with_logging(
                self.verbosity
                    .is_present()
                    .then(|| self.verbosity.tracing_level_filter()),
                crate::DEFAULT_LOG_LEVEL,
            )
    }
}

#[cfg(test)]
#[path = "../../truenas-frontend/tests/support/connection.rs"]
mod connection_test;

#[cfg(test)]
mod tests {
    use super::{Args, connection_test};
    use clap::Parser;
    use std::fs;
    use truenas_core::ExposeSecret as _;
    use truenas_frontend::{Config, ConfigOverrides, MapEnv};

    fn env_with_toml(toml: &str) -> (tempfile::TempDir, MapEnv) {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config.toml");
        fs::write(&config, format!("api_key = \"test-key\"\n{toml}")).unwrap();
        let env = MapEnv::new()
            .with("TRUENAS_BASE_URL", "https://nas.example")
            .with("TRUENAS_USERNAME", "rs-admin")
            .with("TRUENAS_CONFIG", config.to_string_lossy());
        (directory, env)
    }

    fn cli_overrides(flags: &[&str]) -> ConfigOverrides {
        let argv = std::iter::once("truenas-mcp").chain(flags.iter().copied());
        Args::try_parse_from(argv).unwrap().overrides()
    }

    #[test]
    fn mcp_connection_flags_and_default_read_only_reach_config() {
        let (_directory, env) = env_with_toml("");
        let overrides = cli_overrides(&[
            "--username",
            "truenas_admin",
            "--api-version",
            "current",
            "--tls-ca-file",
            connection_test::CA_PATH,
            "--connect-timeout",
            "20",
            "--call-timeout",
            "90",
        ]);
        let config = Config::load_with_env(None, &overrides, &env).unwrap();
        connection_test::assert_flags(&config, "truenas_admin");
        assert!(!config.read_only);

        let ro_overrides = cli_overrides(&["--read-only"]);
        let ro_config = Config::load_with_env(None, &ro_overrides, &env).unwrap();
        assert!(ro_config.read_only);
    }

    #[test]
    fn cli_api_key_wins_without_reading_env_api_key_file() {
        let (directory, env) = env_with_toml("");
        let missing = directory.path().join("missing-secret");
        let env = env.with("TRUENAS_API_KEY_FILE", missing.to_string_lossy());
        let overrides = cli_overrides(&["--api-key", "cli-key"]);
        let config = Config::load_with_env(None, &overrides, &env).unwrap();
        assert_eq!(config.api_key.expose_secret(), "cli-key");
    }

    #[test]
    fn cli_base_url_beats_env_and_toml_base_url() {
        let (_directory, env) = env_with_toml("base_url = \"https://toml.example.test\"\n");
        let env = env.with("TRUENAS_BASE_URL", "https://env.example.test");
        let overrides = cli_overrides(&["--base-url", "https://cli.example.test"]);
        let config = Config::load_with_env(None, &overrides, &env).unwrap();
        assert_eq!(config.base_url.as_str(), "https://cli.example.test");
    }
}
