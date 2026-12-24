use crate::env::{Env, env_non_empty};
use crate::{ConfigError, Result};
use std::fs::File;
use std::path::{Path, PathBuf};
use truenas_core::SecretString;
/// Identifies which layer named the configuration file path.
///
/// A file named by [`ConfigPathSource::Explicit`] or [`ConfigPathSource::Env`]
/// must exist. A [`ConfigPathSource::Default`] location means there is no
/// configuration file unless [`Path::exists`] confirms one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum ConfigPathSource {
    /// The caller passed the path, typically from a `--config` flag.
    Explicit,
    /// `TRUENAS_CONFIG` named the path.
    Env,
    /// The path is a default location: `truenas/config.toml` in the platform
    /// configuration directory or in `~/.config`.
    Default,
}

pub(crate) fn resolve_config_path(
    path: Option<&Path>,
    env: &impl Env,
) -> Option<(PathBuf, ConfigPathSource)> {
    if let Some(p) = path {
        return Some((p.to_path_buf(), ConfigPathSource::Explicit));
    }
    if let Some(p) = env_non_empty(env, "TRUENAS_CONFIG") {
        return Some((PathBuf::from(p), ConfigPathSource::Env));
    }
    let mut candidates = default_config_paths();
    let last = candidates.pop()?;
    let default_path = candidates.into_iter().find(|p| p.exists()).unwrap_or(last);
    Some((default_path, ConfigPathSource::Default))
}

/// Default locations in the order they are tried: the platform configuration directory,
/// then `~/.config`.
fn default_config_paths() -> Vec<PathBuf> {
    let home = dirs::home_dir().map(|dir| dir.join(".config"));
    [dirs::config_dir(), home]
        .into_iter()
        .flatten()
        .map(|dir| dir.join("truenas").join("config.toml"))
        .collect()
}

/// Names each other default location that holds a file, since only `used` is read.
fn ignored_config_files(used: &Path, candidates: &[PathBuf]) -> Vec<String> {
    let used_file = used.canonicalize().ok();
    candidates
        .iter()
        // Compare real files: both names lead to the same one on most Linux systems.
        .filter(|path| {
            path.canonicalize()
                .is_ok_and(|file| Some(file) != used_file)
        })
        .map(|path| {
            format!(
                "using config file {}; {} also exists and is not read",
                used.display(),
                path.display()
            )
        })
        .collect()
}

/// Reads a resolved configuration file. A missing file is an error unless the
/// path is a default location.
pub(crate) fn read_resolved_config(
    resolved: Option<(PathBuf, ConfigPathSource)>,
    warnings: &mut FileWarnings,
) -> Result<Option<(PathBuf, String)>> {
    let Some((path, source)) = resolved else {
        return Ok(None);
    };
    if matches!(source, ConfigPathSource::Default) {
        if !path.exists() {
            return Ok(None);
        }
        let ignored = ignored_config_files(&path, &default_config_paths());
        warnings.messages.extend(ignored);
    }
    match read_text_file(&path, "config file", warnings) {
        Ok(text) => Ok(Some((path, text))),
        // A path under a regular file (ENOTDIR) does not exist either.
        Err(e)
            if !matches!(source, ConfigPathSource::Default)
                && matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
        {
            let set_by_env = matches!(source, ConfigPathSource::Env);
            Err(ConfigError::FileNotFound { path, set_by_env }.into())
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Default)]
pub(crate) struct FileWarnings {
    pub(crate) messages: Vec<String>,
    #[cfg(unix)]
    seen: Vec<(u64, u64)>,
}

fn read_text_file(path: &Path, kind: &str, warnings: &mut FileWarnings) -> std::io::Result<String> {
    let file = File::open(path)?;
    let text = std::io::read_to_string(&file)?;
    #[cfg(unix)]
    // Metadata is best-effort and comes from the same file handle as the text.
    if let Ok(metadata) = file.metadata() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let mode = metadata.permissions().mode() & 0o7777;
        let identity = (metadata.dev(), metadata.ino());
        if mode & 0o077 != 0 && !warnings.seen.contains(&identity) {
            warnings.seen.push(identity);
            warnings.messages.push(format!(
                "{kind} {} has group or other permissions (mode {mode:04o}); chmod 600 it",
                path.display()
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (kind, warnings);
    Ok(text)
}

/// Names the setting behind a failed read. The path is left out, because a key pasted
/// where its path belongs would be printed.
pub(crate) fn cannot_read(what: &str, error: &std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("cannot read {what}: {error}"))
}

pub(crate) fn read_secret_file(path: &Path, warnings: &mut FileWarnings) -> Result<SecretString> {
    let raw = read_text_file(path, "API key file", warnings)
        .map_err(|error| cannot_read("the API key file (api_key_file)", &error))?;
    Ok(SecretString::from(raw.trim().to_string()))
}

use crate::settings::{Kind, ROWS, Row};
use std::collections::BTreeMap;
use toml::de::{DeTable, DeValue};

/// Parsed data and source coordinates from a single TOML document.
pub(crate) struct Document<'a> {
    path: &'a Path,
    text: &'a str,
    fields: BTreeMap<&'static str, (String, usize)>,
}

impl Default for Document<'_> {
    fn default() -> Self {
        Self {
            path: Path::new(""),
            text: "",
            fields: BTreeMap::new(),
        }
    }
}
impl<'a> Document<'a> {
    pub(crate) fn parse(path: &'a Path, text: &'a str) -> Result<Self> {
        let mut document = Self {
            path,
            text,
            fields: BTreeMap::new(),
        };
        let (root, errors) = DeTable::parse_recoverable(text);
        if let Some(error) = errors.first() {
            let offset = error.span().map(|span| span.start);
            let description = match error.message() {
                msg if msg.contains("key") => "invalid TOML key",
                msg if msg.contains("string") => "invalid TOML string",
                msg if msg.contains("newline") => "expected end of line",
                _ => "invalid TOML syntax",
            };
            let field = offset.and_then(|offset| syntax_field(root.get_ref(), "", offset, text));
            let message = field.map_or_else(
                || description.to_owned(),
                |row| format!("{}: {description}; expected {}", row.key, row.expected),
            );
            return Err(document.error(offset, message).into());
        }
        document.collect("", root.get_ref())?;
        Ok(document)
    }

    fn collect(&mut self, table: &str, values: &DeTable<'_>) -> Result<()> {
        for (key, value) in values {
            let name = key.get_ref().as_ref();
            let qualified = if table.is_empty() {
                name.to_string()
            } else {
                format!("{table}.{name}")
            };
            if let Some(row) = ROWS.iter().find(|row| row.parts() == (table, name)) {
                let raw = match (row.kind, value.get_ref()) {
                    (Kind::String, DeValue::String(raw)) => Some(raw.to_string()),
                    (Kind::Bool, DeValue::Boolean(flag)) => Some(flag.to_string()),
                    (Kind::Integer, DeValue::Integer(number)) => {
                        i128::from_str_radix(number.as_str(), number.radix())
                            .ok()
                            .map(|n| n.to_string())
                    }
                    _ => None,
                };
                let raw = raw.ok_or_else(|| {
                    self.error(
                        Some(value.span().start),
                        format!("{qualified}: expected {}", row.expected),
                    )
                })?;
                self.fields.insert(row.key, (raw, value.span().start));
            } else if table.is_empty()
                && ROWS.iter().any(|row| row.parts().0 == name)
                && !name.is_empty()
            {
                let nested = value.get_ref().as_table().ok_or_else(|| {
                    self.error(
                        Some(value.span().start),
                        format!("{name}: expected a table"),
                    )
                })?;
                self.collect(name, nested)?;
            } else {
                let valid = valid_keys(table);
                return Err(self
                    .error(
                        Some(key.span().start),
                        format!("unknown key {qualified}; valid keys: {valid}"),
                    )
                    .into());
            }
        }
        Ok(())
    }

    fn error(&self, offset: Option<usize>, message: String) -> ConfigError {
        let (line, column) = offset.map_or((0, 0), |offset| {
            let before = self.text.get(..offset).unwrap_or(self.text);
            (
                before.split('\n').count(),
                before
                    .rsplit('\n')
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .count()
                    .saturating_add(1),
            )
        });
        ConfigError::Parse {
            path: self.path.into(),
            line,
            column,
            message,
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(|(value, _)| value.as_str())
    }

    pub(crate) fn invalid(&self, key: &str, reason: &str) -> ConfigError {
        self.error(
            self.fields.get(key).map(|(_, offset)| *offset),
            format!("{key}: {reason}"),
        )
    }
}

fn syntax_field(
    table: &DeTable<'_>,
    parent: &str,
    offset: usize,
    text: &str,
) -> Option<&'static Row> {
    table.iter().find_map(|(key, value)| {
        let name = key.get_ref().as_ref();
        if let Some(nested) = value.get_ref().as_table() {
            return syntax_field(nested, name, offset, text);
        }
        let between = text.get(key.span().start..offset)?;
        if value.span().contains(&offset) || !between.contains('\n') {
            ROWS.iter().find(|row| row.parts() == (parent, name))
        } else {
            None
        }
    })
}

fn valid_keys(table: &str) -> String {
    ROWS.iter()
        .filter_map(|row| {
            let (parent, field) = row.parts();
            if parent == table {
                Some(field)
            } else if table.is_empty() {
                Some(parent)
            } else {
                None
            }
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::ignored_config_files;

    #[test]
    fn a_second_default_config_file_is_named_as_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let [used, other, missing] = ["used", "other", "missing"].map(|n| directory.path().join(n));
        std::fs::write(&used, "").unwrap();
        std::fs::write(&other, "").unwrap();
        assert_eq!(
            ignored_config_files(&used, &[used.clone(), other.clone(), missing]),
            [format!(
                "using config file {}; {} also exists and is not read",
                used.display(),
                other.display()
            )]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_config_file_in_use_is_not_reported() {
        let directory = tempfile::tempdir().unwrap();
        let used = directory.path().join("used");
        let link = directory.path().join("link");
        std::fs::write(&used, "").unwrap();
        std::os::unix::fs::symlink(&used, &link).unwrap();
        assert_eq!(ignored_config_files(&used, &[link]), [] as [String; 0]);
    }
}
