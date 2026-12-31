// src/config.rs
use crate::error::{AptSyncError, Result};
use crate::debconf::{self, Answers};
use crate::package::{Package, Packages};
use crate::sources::{Source, Sources};
use crate::utils;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Everything declared in the configuration and its imports.
#[derive(Default)]
pub struct Config {
    pub packages: Packages,
    /// Packages that must not be installed, written as `!name`.
    pub excluded: BTreeSet<String>,
    /// Answers to installation questions, from `@debconf`.
    pub answers: Answers,
    /// `@strict`: also remove undeclared packages that were there before aptsync.
    pub strict: bool,
    /// `@autoremove`: remove dependencies that nothing needs any more.
    pub autoremove: bool,
    pub sources: Sources,
    /// Every machine named by a `host=` option, whether it is this one or not.
    pub hosts: BTreeSet<String>,
}

impl Config {
    /// Adds a line that is not an `@import` or `@source`.
    fn add_line(&mut self, line: &str) -> std::result::Result<(), String> {
        let (word, args) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        match word {
            "@strict" | "@autoremove" if !args.is_empty() => Err(format!("{} takes no options", word)),
            "@strict" => {
                self.strict = true;
                Ok(())
            }
            "@autoremove" => {
                self.autoremove = true;
                Ok(())
            }
            "@debconf" => {
                let (key, answer) = debconf::parse(args)?;
                self.add_answer(key, answer)
            }
            _ if word.starts_with('@') => Err(format!("Unknown directive '{}'", word)),
            _ => match line.strip_prefix('!') {
                Some(name) if name.is_empty() || name.contains(|c: char| c == '=' || c.is_whitespace()) => {
                    Err(format!("Invalid exclusion '{}', expected '!package'", line))
                }
                Some(name) => {
                    self.excluded.insert(name.to_string());
                    Ok(())
                }
                None => {
                    let (name, package) = Package::parse(line)?;
                    self.add_package(name, package)
                }
            },
        }
    }

    fn add_package(&mut self, name: String, package: Package) -> std::result::Result<(), String> {
        self.packages.entry(name.clone()).or_default().merge(&name, package)
    }

    fn add_answer(&mut self, key: (String, String), answer: (String, String)) -> std::result::Result<(), String> {
        match self.answers.get(&key) {
            Some(existing) if *existing != answer => {
                Err(format!("Conflicting @debconf answers for '{}'", key.1))
            }
            _ => {
                self.answers.insert(key, answer);
                Ok(())
            }
        }
    }

    /// Adds everything from an imported file.
    fn merge(&mut self, imported: Config) -> std::result::Result<(), String> {
        for (name, package) in imported.packages {
            self.add_package(name, package)?;
        }
        for (name, source) in imported.sources {
            add_source(&mut self.sources, name, source)?;
        }
        for (key, answer) in imported.answers {
            self.add_answer(key, answer)?;
        }
        self.excluded.extend(imported.excluded);
        self.hosts.extend(imported.hosts);
        self.strict |= imported.strict;
        self.autoremove |= imported.autoremove;
        Ok(())
    }
}

/// Parses the main config file, handling @import directives recursively.
/// Imports limited to machines other than `host` are skipped.
pub fn parse_config_file(path: &Path, host: &str) -> Result<Config> {
    // Initialize the visited set for cycle detection
    let config = parse_config_recursive(path, host, &mut HashSet::new())?;
    // Checked at the end, because the two can come from different files
    if let Some(name) = config.excluded.iter().find(|name| config.packages.contains_key(*name)) {
        return Err(AptSyncError::Custom(format!(
            "Package '{}' is both listed and excluded with '!{}'", name, name
        )));
    }
    Ok(config)
}

// Helper function to handle recursion and prevent cycles
fn parse_config_recursive(path: &Path, host: &str, visited_paths: &mut HashSet<PathBuf>) -> Result<Config> {
    // Attempt to get the canonical path early to handle relative paths consistently
    let absolute_path = match path.canonicalize() {
         Ok(p) => p,
         Err(e) => return Err(AptSyncError::Custom(format!("Failed to canonicalize path '{}': {}", path.display(), e))),
    };


    // Check for import cycles
    if !visited_paths.insert(absolute_path.clone()) {
        return Err(AptSyncError::Custom(format!(
            "Circular @import detected involving file: {}",
            path.display() // Display original path in error for clarity
        )));
    }

    if !path.exists() {
        visited_paths.remove(&absolute_path); 
        return Err(AptSyncError::Custom(format!(
            "Configuration file not found: {}",
            path.display()
        )));
    }

    let content = fs::read_to_string(path)?;
    let mut config = Config::default();
    let base_dir = path.parent().unwrap_or_else(|| Path::new(".")); // Use current dir if path has no parent

    for (line_num, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with("@import") {
            let (import_path_str, hosts) = parse_import(line)
                .map_err(|e| at_line(e, path, line_num))?;
            if !hosts.is_empty() {
                let applies = hosts.iter().any(|name| name.eq_ignore_ascii_case(host));
                config.hosts.extend(hosts.iter().map(|name| name.to_lowercase()));
                if !applies {
                    continue;
                }
            }
            // Resolve the import path relative to the current file's directory
            let import_path = base_dir.join(import_path_str);

            // Recursively parse the imported file
            match parse_config_recursive(&import_path, host, visited_paths) {
                Ok(imported) => config.merge(imported).map_err(|e| at_line(e, path, line_num))?,
                Err(e) => {
                    visited_paths.remove(&absolute_path); // Clean up before propagating error
                    // Add context to the error message
                    return Err(AptSyncError::Custom(format!(
                        "Error importing file '{}' (from {}): {}",
                        import_path.display(),
                        path.display(),
                        e
                    )));
                }
            }
        } else if line.split_whitespace().next() == Some("@source") {
            fill_codename(&line["@source".len()..], utils::get_codename)
                .and_then(|args| Source::parse(&args, base_dir))
                .and_then(|(name, source)| add_source(&mut config.sources, name, source))
                .map_err(|e| at_line(e, path, line_num))?;
        } else {
            config.add_line(line).map_err(|e| at_line(e, path, line_num))?;
        }
    }

    visited_paths.remove(&absolute_path); // Remove after successful parse of this file
    Ok(config)
}

fn at_line(message: String, path: &Path, line_num: usize) -> AptSyncError {
    AptSyncError::Custom(format!("{} in {}:{}", message, path.display(), line_num + 1))
}

/// Parses `@import <path> [host=<name,...>]`.
/// Returns the path and the machines it is limited to, which is empty for all machines.
fn parse_import(line: &str) -> std::result::Result<(&str, Vec<&str>), String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let (path, hosts) = match words[..] {
        ["@import", path] => (path, Some(Vec::new())),
        ["@import", path, option] => {
            (path, option.strip_prefix("host=").map(|names| names.split(',').collect()))
        }
        _ => ("", None),
    };
    hosts
        .filter(|hosts| !hosts.contains(&""))
        .map(|hosts| (path, hosts))
        .ok_or_else(|| "Invalid @import, expected '@import <path> [host=<name,...>]'".to_string())
}

/// Replaces `{codename}` with the release codename of this system.
fn fill_codename(
    args: &str,
    codename: impl Fn() -> Option<String>,
) -> std::result::Result<String, String> {
    let mut args = args.to_string();
    if args.contains("{codename}") {
        let codename = codename()
            .ok_or("Cannot fill in {codename}, /etc/os-release does not contain one")?;
        args = args.replace("{codename}", &codename);
    }
    if args.contains(['{', '}']) {
        return Err("Unknown placeholder in @source, only {codename} is supported".to_string());
    }
    Ok(args)
}

/// Adds a source. Repeating the same source is fine, reusing its name for another one is not.
fn add_source(sources: &mut Sources, name: String, source: Source) -> std::result::Result<(), String> {
    match sources.get(&name) {
        Some(existing) if *existing != source => {
            Err(format!("Source '{}' is already defined differently", name))
        }
        _ => {
            sources.insert(name, source);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_imports() {
        assert_eq!(parse_import("@import ./a.apt"), Ok(("./a.apt", vec![])));
        assert_eq!(parse_import("@import ./a.apt host=x,y"), Ok(("./a.apt", vec!["x", "y"])));
        for bad in ["", " a b", " a host=", " a host=x,", " a host=x, y", " a host=x host=y", "x a"] {
            assert!(parse_import(&format!("@import{bad}")).is_err(), "{bad}");
        }
    }

    #[test]
    fn fills_in_the_codename() {
        let noble = || Some("noble".to_string());
        assert_eq!(fill_codename("a {codename} b", noble).unwrap(), "a noble b");
        assert_eq!(fill_codename("a b", || None).unwrap(), "a b");
        assert!(fill_codename("a {codename}", || None).is_err());
        assert!(fill_codename("a {release}", noble).is_err());
    }
}
