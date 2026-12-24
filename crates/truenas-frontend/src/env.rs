#[cfg(any(test, feature = "test-env"))]
use std::collections::HashMap;
use std::ffi::OsString;

/// Source of configuration environment variables.
///
/// The production impl ([`SystemEnv`]) reads from the real process
/// environment. Test fakes (`MapEnv`) hold an in-memory map.
pub(crate) trait Env {
    /// Returns the raw value for `key`, or `None` if unset.
    ///
    /// Mirrors `std::env::var_os(key)`: a value that is not UTF-8 is returned as it is,
    /// so a caller can report it instead of taking it for unset. Empty strings
    /// round-trip as `Some("")`. Call sites that want to treat empty as missing should
    /// layer [`env_non_empty`] on top.
    fn get(&self, key: &str) -> Option<OsString>;
}

/// Production [`Env`] backed by `std::env::var_os`. Zero state.
#[derive(Debug, Default, Clone, Copy)]
#[non_exhaustive]
pub(crate) struct SystemEnv;

impl Env for SystemEnv {
    fn get(&self, key: &str) -> Option<OsString> {
        std::env::var_os(key)
    }
}

/// In-memory environment for tests. Keys absent from the map return `None`;
/// empty-string values round-trip as `Some("")` to match the process environment.
///
/// Construct with [`MapEnv::new`] (empty) or [`MapEnv::default`], then
/// chain [`MapEnv::with`] to insert keys.
#[derive(Debug, Default, Clone)]
#[non_exhaustive]
#[cfg(any(test, feature = "test-env"))]
pub struct MapEnv {
    vars: HashMap<String, OsString>,
}

#[cfg(any(test, feature = "test-env"))]
impl MapEnv {
    /// Returns a new empty `MapEnv`. Equivalent to [`MapEnv::default`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts `key` with `value`, returning `self` so calls chain.
    #[must_use]
    pub fn with<K, V>(mut self, key: K, value: V) -> Self
    where
        K: Into<String>,
        V: Into<OsString>,
    {
        self.vars.insert(key.into(), value.into());
        self
    }
}

#[cfg(any(test, feature = "test-env"))]
impl Env for MapEnv {
    fn get(&self, key: &str) -> Option<OsString> {
        self.vars.get(key).cloned()
    }
}

/// Returns the value of `key` from `env` if it is set and non-empty.
///
/// Treats empty strings as "unset" so a `FOO=` line in a `.env` file or a
/// cleared-but-not-unset shell variable does not clobber a value coming from
/// TOML or defaults.
pub(crate) fn env_non_empty(env: &impl Env, key: &str) -> Option<OsString> {
    env.get(key).filter(|value| !value.is_empty())
}
