//! Values with a distinct representation on the wire.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::Error as _};

use crate::{Error, Result};

macro_rules! wire_names {
    ($(#[$doc:meta])* $name:ident { $($(#[$variant_doc:meta])* $variant:ident => $wire:literal),+ }) => {
        $(#[$doc])*
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(with = "String"))]
        #[non_exhaustive]
        pub enum $name {
            $($(#[$variant_doc])* #[serde(rename = $wire)] $variant,)+
            /// A value introduced by another release.
            #[serde(untagged)]
            Other(String),
        }
        impl $name {
            /// Returns the value exactly as the server spells it.
            pub fn as_str(&self) -> &str {
                match self { $(Self::$variant => $wire,)+ Self::Other(value) => value }
            }
        }
    };
}

pub(crate) use wire_names;

/// A dataset property's parsed value, raw spelling and origin.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Property<T> {
    /// Value as parsed by the system.
    #[serde(rename(deserialize = "parsed"))]
    pub value: Option<T>,
    /// Unformatted wire spelling.
    #[serde(rename(deserialize = "rawvalue"))]
    pub raw: Option<String>,
    /// Where the setting came from, for example LOCAL or INHERITED.
    pub source: Option<String>,
}

pub(crate) fn parsed<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    #[derive(Deserialize)]
    struct Parsed<T> {
        parsed: Option<T>,
    }
    Ok(Option::<Parsed<T>>::deserialize(d)?.and_then(|p| p.parsed))
}

/// Signed milliseconds from the Unix epoch, carried in a JSON `$date` object.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Timestamp {
    #[serde(rename = "$date")]
    milliseconds: i64,
}

impl Timestamp {
    pub(crate) fn from_seconds(seconds: i64) -> Option<Self> {
        Some(Self {
            milliseconds: seconds.checked_mul(1000)?,
        })
    }

    /// Converts to the platform clock, returning `None` outside its range.
    pub fn to_system_time(self) -> Option<SystemTime> {
        let duration = Duration::from_millis(self.milliseconds.unsigned_abs());
        if self.milliseconds < 0 {
            UNIX_EPOCH.checked_sub(duration)
        } else {
            UNIX_EPOCH.checked_add(duration)
        }
    }

    /// Converts from the platform clock, rounding down to a whole millisecond.
    ///
    /// Returns `None` when the time does not fit in signed 64-bit milliseconds.
    pub fn from_system_time(time: SystemTime) -> Option<Self> {
        let milliseconds = match time.duration_since(UNIX_EPOCH) {
            Ok(elapsed) => i128::try_from(elapsed.as_millis()).ok()?,
            Err(before) => i128::try_from(before.duration().as_nanos().div_ceil(1_000_000))
                .ok()?
                .checked_neg()?,
        };
        Some(Self {
            milliseconds: milliseconds.try_into().ok()?,
        })
    }

    /// Formats UTC for machine-readable output, preserving millisecond precision.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedResponse`] for dates outside the four-digit RFC 3339
    /// year range.
    ///
    /// # Examples
    ///
    /// ```
    /// use serde_json::json;
    /// use truenas_core::Timestamp;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let time: Timestamp = serde_json::from_value(json!({"$date": 1_700_000_000_123_i64}))?;
    /// assert_eq!(time.rfc3339()?, "2023-11-14T22:13:20.123Z");
    /// # Ok(())
    /// # }
    /// ```
    pub fn rfc3339(self) -> Result<String> {
        let timestamp = jiff::Timestamp::from_millisecond(self.milliseconds)
            .ok()
            .filter(|time| jiff::tz::Offset::UTC.to_datetime(*time).year() >= 0)
            .ok_or(Error::undecoded(None))?;
        Ok(timestamp.to_string())
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde serialize_with passes a shared field reference"
    )]
    pub(crate) fn serialize_utc<S: Serializer>(
        timestamp: &Timestamp,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&timestamp.rfc3339().map_err(S::Error::custom)?)
    }

    #[expect(
        clippy::ref_option,
        reason = "serde passes the optional timestamp field by shared reference"
    )]
    pub(crate) fn serialize_optional_utc<S: Serializer>(
        timestamp: &Option<Self>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        timestamp
            .map(Self::rfc3339)
            .transpose()
            .map_err(S::Error::custom)?
            .serialize(serializer)
    }

    #[cfg(feature = "schema")]
    pub(crate) fn optional_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        if generator.contract().is_serialize() {
            schemars::json_schema!({"type": ["string","null"], "format": "date-time"})
        } else {
            generator.subschema_for::<Option<Self>>()
        }
    }

    #[cfg(feature = "schema")]
    pub(crate) fn rendered_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        if generator.contract().is_serialize() {
            schemars::json_schema!({"type": "string", "format": "date-time"})
        } else {
            generator.subschema_for::<Self>()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timestamp_renders_known_utc_instants() {
        for (milliseconds, expected) in [
            (-14_182_940_000, "1969-07-20T20:17:40Z"),
            (1_709_210_096_789, "2024-02-29T12:34:56.789Z"),
        ] {
            assert_eq!(Timestamp { milliseconds }.rfc3339().unwrap(), expected);
        }
    }

    #[test]
    fn timestamp_round_trips_across_epoch() {
        for (ms, utc) in [
            (-1, "1969-12-31T23:59:59.999Z"),
            (0, "1970-01-01T00:00:00Z"),
            (951_782_400_123_i64, "2000-02-29T00:00:00.123Z"),
        ] {
            let wire = json!({"$date":ms});
            let timestamp: Timestamp = serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(serde_json::to_value(timestamp).unwrap(), wire);
            assert_eq!(timestamp.rfc3339().unwrap(), utc);
            assert_eq!(
                Timestamp::from_system_time(timestamp.to_system_time().unwrap()),
                Some(timestamp)
            );
        }
        // The Windows clock counts in steps of 100 ns, so a smaller step would be lost.
        assert_eq!(
            Timestamp::from_system_time(UNIX_EPOCH - Duration::from_nanos(100))
                .unwrap()
                .milliseconds,
            -1
        );
    }
}
