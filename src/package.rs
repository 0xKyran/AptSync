// src/package.rs
//! A package entry in the configuration: `<name>[=<version>] [from=<release>] [recommends=yes|no]`.
use crate::pins;
use std::collections::BTreeMap;

/// Desired packages by name.
pub type Packages = BTreeMap<String, Package>;

/// What the configuration says about a package. Everything is optional.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Package {
    /// Pinned version, exact or ending in `*`.
    pub version: Option<String>,
    /// Release the package should come from, such as `noble-backports`.
    pub from: Option<String>,
    /// Whether to install recommended packages along with it.
    pub recommends: Option<bool>,
}

impl Package {
    pub fn parse(line: &str) -> Result<(String, Package), String> {
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or("");
        let mut package = Package::default();

        let name = match first.split_once('=') {
            None => first,
            Some((name, version)) if !name.is_empty() && pins::is_valid_version(version) => {
                package.version = Some(version.to_string());
                name
            }
            Some(_) => {
                return Err(format!(
                    "Invalid version pin '{}', expected 'package=1.2.3-1' or 'package=1.2.*'",
                    first
                ));
            }
        };
        for word in words {
            match word.split_once('=') {
                Some(("recommends", "yes")) => package.recommends = Some(true),
                Some(("recommends", "no")) => package.recommends = Some(false),
                Some(("from", release)) if is_valid_release(release) => {
                    package.from = Some(release.to_string());
                }
                _ => {
                    return Err(format!(
                        "Invalid option '{}' for package '{}', expected 'recommends=yes|no' or 'from=<release>'",
                        word, name
                    ));
                }
            }
        }
        package.check(name)?;
        Ok((name.to_string(), package))
    }

    /// Combines two entries for the same package. An option that is set wins over one that is
    /// not, two different values are an error.
    pub fn merge(&mut self, name: &str, other: Package) -> Result<(), String> {
        merge_option(&mut self.version, other.version, name, "versions")?;
        merge_option(&mut self.from, other.from, name, "values of 'from'")?;
        merge_option(&mut self.recommends, other.recommends, name, "values of 'recommends'")?;
        self.check(name)
    }

    fn check(&self, name: &str) -> Result<(), String> {
        if self.version.is_some() && self.from.is_some() {
            return Err(format!("Package '{}' has both a version and 'from', use one of them", name));
        }
        Ok(())
    }
}

fn merge_option<T: PartialEq + std::fmt::Debug>(
    current: &mut Option<T>,
    other: Option<T>,
    name: &str,
    what: &str,
) -> Result<(), String> {
    match (&current, other) {
        (Some(old), Some(new)) if *old != new => {
            Err(format!("Conflicting {} for '{}': {:?} and {:?}", what, name, old, new))
        }
        (_, Some(new)) => {
            *current = Some(new);
            Ok(())
        }
        (_, None) => Ok(()),
    }
}

fn is_valid_release(release: &str) -> bool {
    !release.is_empty()
        && release
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_options() {
        let (name, package) = Package::parse("nginx from=noble-backports recommends=no").unwrap();
        assert_eq!(name, "nginx");
        assert_eq!(package.from.as_deref(), Some("noble-backports"));
        assert_eq!(package.recommends, Some(false));
        for bad in ["a b", "a recommends=maybe", "a from=", "a from=x/y", "a=1 from=x", "a=", "=1"] {
            assert!(Package::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn merges_entries() {
        let parse = |line: &str| Package::parse(line).unwrap().1;
        let mut package = parse("a=1.*");
        package.merge("a", parse("a recommends=no")).unwrap();
        assert_eq!(package, parse("a=1.* recommends=no"));
        assert!(package.merge("a", parse("a=2.*")).is_err());
        assert!(package.merge("a", parse("a from=x")).is_err());
    }
}
