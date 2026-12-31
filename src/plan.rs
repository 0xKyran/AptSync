// src/plan.rs
//! Works out how the installed packages differ from the configuration. Changes nothing.
use crate::config::Config;
use crate::error::Result;
use crate::lock::Lock;
use crate::package::Package;
use crate::pins;
use crate::utils;
use std::collections::{HashMap, HashSet};

/// A package to pass to `apt-get install`.
#[derive(Debug, Clone)]
pub struct Install {
    pub name: String,
    /// The argument for apt: `name`, `name=version` or `name/release`.
    pub argument: String,
    /// The version currently installed, or None if the package is missing.
    pub installed: Option<String>,
    /// The wanted version or release, if the configuration or lockfile asks for one.
    pub target: Option<String>,
    pub recommends: Option<bool>,
}

#[derive(Debug, Default, Clone)]
pub struct Plan {
    /// Missing packages, and packages with the wrong version.
    pub installs: Vec<Install>,
    /// Configured packages that are only installed as a dependency.
    pub mark: Vec<String>,
    /// Installed packages excluded with `!`.
    pub excluded: Vec<String>,
    /// Manually installed packages to remove because they are not in the configuration.
    pub undeclared: Vec<String>,
    /// Undeclared packages that stay because a package that is kept depends on them.
    /// They are marked as automatically installed.
    pub needed: Vec<String>,
    /// Undeclared baseline packages, which stay because `@strict` is off.
    pub baseline: Vec<String>,
    /// Undeclared packages that `@strict` leaves alone because the system needs them.
    pub protected: Vec<String>,
    /// Packages that are newer than their locked version: (name, installed, locked).
    pub newer_than_lock: Vec<(String, String, String)>,
    /// Configured packages missing from the lockfile.
    pub not_locked: Vec<String>,
}

impl Plan {
    /// `tracked` tells for each known package whether aptsync manages it, or it is baseline.
    pub fn new(
        config: &Config,
        manual: &HashSet<String>,
        tracked: &HashMap<String, bool>,
        lock: Option<&Lock>,
    ) -> Result<Self> {
        let mut plan = Plan::default();
        for (name, package) in &config.packages {
            let locked = lock.and_then(|lock| lock.versions.get(name));
            // A lock entry that contradicts the pin is outdated
            let locked = locked.filter(|locked| {
                package.version.as_ref().is_none_or(|pin| pins::matches(pin, locked))
            });
            if lock.is_some() && locked.is_none() {
                plan.not_locked.push(name.clone());
            }
            plan.add_package(name, package, manual.contains(name), locked)?;
        }

        for name in &config.excluded {
            if utils::get_installed_version(name)?.is_some() {
                plan.excluded.push(name.clone());
            }
        }

        let mut undeclared: Vec<&String> = manual
            .iter()
            .filter(|name| !config.packages.contains_key(*name) && !config.excluded.contains(*name))
            .collect();
        undeclared.sort();
        for name in undeclared {
            match tracked.get(name) {
                Some(false) => plan.baseline.push(name.clone()),
                Some(true) | None => plan.undeclared.push(name.clone()),
            }
        }
        if config.strict {
            let needed = utils::get_system_packages(&plan.baseline)?;
            let (protected, removable) =
                std::mem::take(&mut plan.baseline).into_iter().partition(|name| needed.contains(name));
            plan.protected = protected;
            plan.undeclared.extend::<Vec<String>>(removable);
            plan.undeclared.sort();
        }
        plan.spare_needed(config)?;
        Ok(plan)
    }

    /// Moves undeclared packages that a kept package depends on to `needed`, because removing
    /// them would take that package along. Call this again after installing something.
    pub fn spare_needed(&mut self, config: &Config) -> Result<()> {
        if self.undeclared.is_empty() {
            return Ok(());
        }
        let mut kept: Vec<&str> = Vec::new();
        for name in config.packages.keys() {
            if utils::get_installed_version(name)?.is_some() {
                kept.push(name);
            }
        }
        kept.extend(self.baseline.iter().chain(&self.protected).map(String::as_str));
        let dependencies = utils::get_dependencies(&kept)?;
        let (needed, undeclared): (Vec<String>, Vec<String>) =
            std::mem::take(&mut self.undeclared).into_iter().partition(|name| dependencies.contains(name));
        self.needed.extend(needed);
        self.undeclared = undeclared;
        Ok(())
    }

    fn add_package(
        &mut self,
        name: &str,
        package: &Package,
        is_manual: bool,
        locked: Option<&String>,
    ) -> Result<()> {
        // Nothing to compare, so skip looking up the version
        if is_manual && package.version.is_none() && package.from.is_none() && locked.is_none() {
            return Ok(());
        }

        let installed = utils::get_installed_version(name)?;
        let mut wanted = None;
        match &installed {
            None => {
                // An exact version from the lockfile beats a wildcard pin
                wanted = Some(match (locked.or(package.version.as_ref()), &package.from) {
                    (Some(version), _) => (format!("{name}={version}"), Some(version.clone())),
                    (None, Some(from)) => (format!("{name}/{from}"), Some(from.clone())),
                    (None, None) => (name.to_string(), None),
                });
            }
            Some(installed) => {
                let elsewhere = match &package.from {
                    Some(from) => comes_from_elsewhere(&utils::get_offers(name)?, installed, from),
                    None => false,
                };
                if let Some(pin) = package.version.as_ref().filter(|pin| !pins::matches(pin, installed)) {
                    let version = locked.unwrap_or(pin);
                    wanted = Some((format!("{name}={version}"), Some(version.clone())));
                } else if let Some(from) = package.from.as_ref().filter(|_| elsewhere) {
                    wanted = Some((format!("{name}/{from}"), Some(from.clone())));
                } else if let Some(locked) = locked.filter(|locked| *locked != installed) {
                    if utils::is_older(installed, locked)? {
                        wanted = Some((format!("{name}={locked}"), Some(locked.clone())));
                    } else {
                        // Going back could undo a security update, so only report it
                        self.newer_than_lock.push((name.to_string(), installed.clone(), locked.clone()));
                    }
                }
            }
        }

        match wanted {
            Some((argument, target)) => self.installs.push(Install {
                name: name.to_string(),
                argument,
                installed,
                target,
                recommends: package.recommends,
            }),
            None if !is_manual => self.mark.push(name.to_string()),
            None => {}
        }
        Ok(())
    }

    /// Every package that will be removed.
    pub fn removals(&self) -> Vec<String> {
        self.excluded.iter().chain(&self.undeclared).cloned().collect()
    }

    /// Whether the installed packages already match the configuration.
    pub fn is_empty(&self) -> bool {
        self.installs.is_empty()
            && self.mark.is_empty()
            && self.excluded.is_empty()
            && self.undeclared.is_empty()
            && self.needed.is_empty()
    }

    /// The installs grouped by their `recommends` option, which apt only accepts per command.
    pub fn install_groups(&self) -> Vec<(Option<bool>, Vec<&Install>)> {
        [None, Some(true), Some(false)]
            .into_iter()
            .map(|recommends| {
                let group = self.installs.iter().filter(|i| i.recommends == recommends).collect();
                (recommends, group)
            })
            .filter(|(_, group): &(_, Vec<&Install>)| !group.is_empty())
            .collect()
    }
}

/// Whether the installed version is known to come from another release than `from`.
/// A version that no source offers any more could have come from anywhere, so it is left alone.
fn comes_from_elsewhere(offers: &[(String, String)], installed: &str, from: &str) -> bool {
    let mut suites = offers
        .iter()
        .filter(|(version, _)| version == installed)
        .map(|(_, suite)| suite.as_str())
        .peekable();
    // To apt, a release includes its updates
    suites.peek().is_some()
        && !suites.any(|suite| {
            suite
                .strip_prefix(from)
                .is_some_and(|pocket| ["", "-updates", "-security"].contains(&pocket))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_release_a_version_comes_from() {
        let offers = [("2", "noble-backports"), ("1.1", "noble-updates"), ("1", "noble")]
            .map(|(version, suite)| (version.to_string(), suite.to_string()));
        assert!(comes_from_elsewhere(&offers, "1.1", "noble-backports"));
        assert!(!comes_from_elsewhere(&offers, "2", "noble-backports"));
        assert!(!comes_from_elsewhere(&offers, "1.1", "noble"));
        assert!(comes_from_elsewhere(&offers, "2", "noble"));
        assert!(!comes_from_elsewhere(&offers, "0.9", "noble-backports"));
    }
}
