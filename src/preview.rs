// src/preview.rs
//! Asks apt what a sync would really do, using its simulation mode.
use crate::error::{AptSyncError, Result};
use crate::plan::Install;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{self, Command};

const MAX_PROBLEM_LINES: usize = 25;

/// One package apt would change. `old` is None for a new package, `new` is None for a removal.
#[derive(Debug, PartialEq)]
pub struct Change {
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// The changes apt would make, or its explanation of why it cannot.
pub type Outcome = std::result::Result<Vec<Change>, String>;

/// Preferences that a sync would write, laid out in a temporary directory.
/// Needed because apt has to resolve with the new pins while the old ones are still active.
pub struct StagedPins(PathBuf);

impl StagedPins {
    pub fn new(pins_path: &Path, new_pins: &str) -> Result<Self> {
        let dir = env::temp_dir().join(format!("aptsync-{}", process::id()));
        // Fails if the path exists, so a directory or link planted by someone else is never used
        fs::create_dir(&dir)?;
        let staged = Self(dir);

        let current = pins_path.parent().unwrap_or(Path::new("/"));
        match fs::read_dir(current) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path != pins_path && path.is_file() {
                        if let Some(name) = path.file_name() {
                            fs::copy(&path, staged.0.join(name))?;
                        }
                    }
                }
            }
        }
        fs::write(staged.0.join("aptsync.pref"), new_pins)?;
        Ok(staged)
    }
}

impl Drop for StagedPins {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs `apt-get` with the given arguments in simulation mode.
pub fn simulate(args: &[&str], pins: Option<&StagedPins>) -> Result<Outcome> {
    let mut command = Command::new("apt-get");
    command.arg("-s").env("LC_ALL", "C");
    if let Some(StagedPins(dir)) = pins {
        command.arg("-o").arg(format!("Dir::Etc::preferencesparts={}", dir.display()));
    }
    let output = command
        .args(args)
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-get -s': {}", e)))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    if output.status.success() {
        return Ok(Ok(stdout.lines().filter_map(parse_change).collect()));
    }
    // The error itself is on stderr, and apt can explain dependency problems at length on stdout
    let details = stdout
        .find("The following packages have unmet dependencies")
        .map_or("", |start| &stdout[start..]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = stderr.lines().chain(details.lines()).collect();
    let mut problem = lines[..lines.len().min(MAX_PROBLEM_LINES)].join("\n");
    if lines.len() > MAX_PROBLEM_LINES {
        problem.push_str(&format!("\n... ({} more lines)", lines.len() - MAX_PROBLEM_LINES));
    }
    Ok(Err(problem))
}

/// Parses `Inst name [old] (new origin [arch])` and `Remv name [old]`.
fn parse_change(line: &str) -> Option<Change> {
    let (action, rest) = line.split_once(' ')?;
    let mut words = rest.split_whitespace();
    let name = words.next()?.to_string();
    let next = words.next().unwrap_or("");
    let old = next
        .strip_prefix('[')
        .map(|version| version.trim_end_matches(']').to_string());
    let new = match action {
        "Remv" => None,
        "Inst" => {
            let word = if old.is_some() { words.next()? } else { next };
            Some(word.strip_prefix('(')?.trim_end_matches(')').to_string())
        }
        _ => return None,
    };
    Some(Change { name, old, new })
}

/// Arguments for an `apt-get install` of a sync, shared with its simulation.
pub fn install_args<'a>(packages: &[&'a Install], recommends: Option<bool>) -> Vec<&'a str> {
    let mut args = vec!["install", "-y"];
    if packages.iter().any(|package| package.installed.is_some()) {
        // With -y, apt refuses to downgrade unless told otherwise
        args.push("--allow-downgrades");
    }
    match recommends {
        Some(true) => args.push("--install-recommends"),
        Some(false) => args.push("--no-install-recommends"),
        None => {}
    }
    args.extend(packages.iter().map(|package| package.argument.as_str()));
    args
}

/// Arguments for the `apt-get` that removes packages, shared with its simulation.
/// With `autoremove`, unused dependencies are removed too, even if `packages` is empty.
pub fn remove_args(packages: &[String], autoremove: bool) -> Vec<&str> {
    let mut args = match (packages.is_empty(), autoremove) {
        (true, _) => vec!["autoremove", "-y"],
        (false, true) => vec!["remove", "-y", "--autoremove"],
        (false, false) => vec!["remove", "-y"],
    };
    args.extend(packages.iter().map(String::as_str));
    args
}

/// Dependencies that nothing needs once `removals` are gone.
/// Empty if apt cannot remove them, the simulation of the sync itself reports why.
pub fn unused_dependencies(removals: &[String], pins: Option<&StagedPins>) -> Result<Vec<String>> {
    let removed = |args: &[&str]| -> Result<Vec<String>> {
        let changes = simulate(args, pins)?.unwrap_or_default();
        Ok(changes.into_iter().filter(|c| c.new.is_none()).map(|c| c.name).collect())
    };
    let mut unused = removed(&remove_args(removals, true))?;
    if !removals.is_empty() {
        // These go because they depend on a removed package, not because they are unused
        let dependents = removed(&remove_args(removals, false))?;
        unused.retain(|name| !dependents.contains(name));
    }
    Ok(unused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(name: &str, old: Option<&str>, new: Option<&str>) -> Option<Change> {
        Some(Change {
            name: name.to_string(),
            old: old.map(str::to_string),
            new: new.map(str::to_string),
        })
    }

    #[test]
    fn parses_simulated_changes() {
        for (line, expected) in [
            ("Inst cowsay (3.03-8 Ubuntu:26.04/resolute [all])", change("cowsay", None, Some("3.03-8"))),
            (
                "Inst curl [8.18-1] (8.18-2 Ubuntu:26.04/resolute [amd64]) [libcurl4:amd64 ]",
                change("curl", Some("8.18-1"), Some("8.18-2")),
            ),
            ("Remv cmake [4.2.3-2]", change("cmake", Some("4.2.3-2"), None)),
            ("Remv cmake [4.2.3-2] [other:amd64 ]", change("cmake", Some("4.2.3-2"), None)),
            ("Conf cowsay (3.03-8 Ubuntu:26.04/resolute [all])", None),
            ("Reading package lists...", None),
        ] {
            assert_eq!(parse_change(line), expected, "{line}");
        }
    }
}
