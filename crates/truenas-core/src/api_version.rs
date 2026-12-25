use crate::{Error, Result};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ApiVersionKind {
    #[default]
    Pinned,
    Current,
    Exact(String),
}

/// Selects the `TrueNAS` API version requested when connecting.
///
/// Parsing accepts `current` or an exact version.
///
/// # Examples
///
/// ```
/// use truenas_core::ApiVersion;
///
/// # fn main() -> truenas_core::Result<()> {
/// assert_eq!(ApiVersion::default(), ApiVersion::pinned());
/// assert_eq!(ApiVersion::exact("v27.0.0")?.as_str(), "v27.0.0");
/// assert_eq!("current".parse::<ApiVersion>()?, ApiVersion::current());
/// assert!(ApiVersion::exact("27.0").is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ApiVersion(ApiVersionKind);

impl ApiVersion {
    /// The pinned API version.
    pub const PINNED: &'static str = "v25.10.5";
    /// First `TrueNAS` release that serves [`Self::PINNED`]. Change both together.
    pub(crate) const PINNED_SINCE: &'static str = "25.10.6";

    /// Uses the version supported by the project's release floor.
    pub fn pinned() -> Self {
        Self(ApiVersionKind::Pinned)
    }

    /// Uses the server's current API.
    pub fn current() -> Self {
        Self(ApiVersionKind::Current)
    }

    /// Requests an exact version such as `v27.0.0`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidConnection`] if `version` is not a three-part `vX.Y.Z` version.
    pub fn exact(version: &str) -> Result<Self> {
        if crate::versions::version_parts(version).is_some() {
            Ok(Self(ApiVersionKind::Exact(version.to_owned())))
        } else {
            Err(Error::InvalidConnection(
                "expected an exact API version such as v25.10.5",
            ))
        }
    }

    /// API version path segment, with the release-floor version filled in.
    pub fn as_str(&self) -> &str {
        match &self.0 {
            ApiVersionKind::Pinned => Self::PINNED,
            ApiVersionKind::Current => "current",
            ApiVersionKind::Exact(version) => version,
        }
    }
}

impl std::str::FromStr for ApiVersion {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        if value == "current" {
            return Ok(Self::current());
        }
        Self::exact(value)
    }
}

#[cfg(test)]
mod tests {
    use super::ApiVersion;
    use crate::Error;

    #[test]
    fn exact_version_requires_three_numeric_parts() {
        for version in [
            "v27",
            "v1.2",
            "v1.2.3.4",
            "1.2.3",
            "v1..2",
            "../api/current",
            "current",
            "pinned",
            "",
        ] {
            assert!(
                matches!(
                    ApiVersion::exact(version),
                    Err(Error::InvalidConnection(
                        "expected an exact API version such as v25.10.5"
                    ))
                ),
                "{version}"
            );
        }

        for version in ["v25.10.5", "v27.0.0"] {
            assert_eq!(ApiVersion::exact(version).unwrap().as_str(), version);
        }
    }

    #[test]
    fn pinned_and_current_versions_are_unchanged() {
        assert_eq!(ApiVersion::default(), ApiVersion::pinned());
        assert_eq!(ApiVersion::pinned().as_str(), ApiVersion::PINNED);
        assert_eq!(ApiVersion::current().as_str(), "current");
    }

    #[test]
    fn pinned_is_distinct_from_exact_pinned() {
        let exact = ApiVersion::exact(ApiVersion::PINNED).unwrap();
        assert_ne!(ApiVersion::pinned(), exact);
        assert_eq!(ApiVersion::pinned().as_str(), exact.as_str());
    }

    #[test]
    fn from_str_parses_current_and_exact_but_rejects_pinned_and_malformed() {
        assert_eq!(
            "current".parse::<ApiVersion>().unwrap(),
            ApiVersion::current()
        );
        let parsed: ApiVersion = "v27.0.0".parse().unwrap();
        assert_eq!(parsed, ApiVersion::exact("v27.0.0").unwrap());
        let parsed_pinned: ApiVersion = ApiVersion::PINNED.parse().unwrap();
        assert_eq!(
            parsed_pinned,
            ApiVersion::exact(ApiVersion::PINNED).unwrap()
        );
        assert_ne!(parsed_pinned, ApiVersion::pinned());

        for invalid in ["pinned", "latest", "v27", "../api/current", ""] {
            assert!(
                matches!(
                    invalid.parse::<ApiVersion>(),
                    Err(Error::InvalidConnection(
                        "expected an exact API version such as v25.10.5"
                    ))
                ),
                "{invalid}"
            );
        }
    }
}
