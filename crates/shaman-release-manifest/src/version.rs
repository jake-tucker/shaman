//! A stable release's version, `MAJOR.MINOR.PATCH`, and the tag `vMAJOR.MINOR.PATCH` that names its release.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A stable release's version. Stable releases carry no pre-release or build part, so none is taken: a manifest or
/// a tag naming one is refused rather than compared by rules no stable release needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// The version a release tag names, as `v1.2.3` names `1.2.3`, or `None` where the tag is not `v` and a stable
    /// version.
    pub fn from_tag(tag: &str) -> Option<Self> {
        tag.strip_prefix('v')?.parse().ok()
    }

    /// The tag that names this version's release: `v` and the version.
    pub fn tag(&self) -> String {
        format!("v{self}")
    }
}

/// Why a version was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidVersion(String);

impl fmt::Display for InvalidVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a stable version like 1.2.3", self.0)
    }
}

impl std::error::Error for InvalidVersion {}

impl FromStr for Version {
    type Err = InvalidVersion;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidVersion(text.to_owned());
        let mut parts = text.split('.');
        let mut next = || -> Result<u64, InvalidVersion> {
            let part = parts.next().ok_or_else(invalid)?;
            // Digits only, and no leading zero but in `0` itself, so one version has one spelling.
            if part.is_empty()
                || !part.bytes().all(|byte| byte.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return Err(invalid());
            }
            part.parse().map_err(|_| invalid())
        };
        let version = Self::new(next()?, next()?, next()?);
        if parts.next().is_some() {
            return Err(invalid());
        }
        Ok(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_spells_a_stable_version() {
        let version: Version = "0.5.3".parse().unwrap();
        assert_eq!(version, Version::new(0, 5, 3));
        assert_eq!(version.to_string(), "0.5.3");
        assert_eq!(version.tag(), "v0.5.3");
        assert_eq!(Version::from_tag("v0.5.3"), Some(version));
    }

    #[test]
    fn refuses_anything_but_three_plain_numbers() {
        for text in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.3-rc.1",
            "1.2.3+build",
            "01.2.3",
            "1.02.3",
            "1..3",
            "v1.2.3",
            " 1.2.3",
            "1.2.x",
        ] {
            assert!(text.parse::<Version>().is_err(), "{text:?} parsed");
        }
        assert_eq!(Version::from_tag("1.2.3"), None);
        assert_eq!(Version::from_tag("v1.2.3-rc.1"), None);
    }

    #[test]
    fn orders_numerically() {
        let parse = |text: &str| text.parse::<Version>().unwrap();
        assert!(parse("0.10.0") > parse("0.9.9"));
        assert!(parse("1.0.0") > parse("0.99.99"));
        assert!(parse("0.5.10") > parse("0.5.9"));
    }
}
