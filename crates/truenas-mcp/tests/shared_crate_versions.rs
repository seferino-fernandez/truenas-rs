//! Guard the exact shared-crate requirements of both binaries.

use std::env;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    req: String,
}

#[test]
fn binaries_require_exact_shared_crate_versions() -> Result<()> {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(workspace_root)
        .output()
        .context("run cargo metadata")?;
    ensure!(
        output.status.success(),
        "cargo metadata failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Metadata =
        serde_json::from_slice(&output.stdout).context("parse cargo metadata")?;

    for binary in ["truenas-cli", "truenas-mcp"] {
        let package = metadata
            .packages
            .iter()
            .find(|package| package.name == binary)
            .with_context(|| format!("cargo metadata has no package named {binary}"))?;
        let expected = format!("={}", package.version);

        for shared_crate in ["truenas-core", "truenas-frontend"] {
            let mut dependencies = package
                .dependencies
                .iter()
                .filter(|dependency| dependency.name == shared_crate)
                .peekable();
            ensure!(
                dependencies.peek().is_some(),
                "{binary} has no requirement for {shared_crate}; expected {expected}"
            );
            for dependency in dependencies {
                ensure!(
                    dependency.req == expected,
                    "{binary} requires {shared_crate} at {}; expected {expected}",
                    dependency.req
                );
            }
        }
    }

    Ok(())
}
