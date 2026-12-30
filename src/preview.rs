// src/preview.rs
//! Asks apt what a sync would really do, using its simulation mode.
use crate::error::{AptSyncError, Result};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{self, Command};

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
    // apt explains dependency problems on stdout and the error itself on stderr
    let details = stdout
        .find("The following packages have unmet dependencies")
        .map_or("", |start| &stdout[start..]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(Err(format!("{}{}", details, stderr).trim_end().to_string()))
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

/// Arguments for the `apt-get install` of a sync, shared with its simulation.
pub fn install_args(packages: &[String], allow_downgrades: bool) -> Vec<&str> {
    let mut args = vec!["install", "-y"];
    if allow_downgrades {
        // With -y, apt refuses to downgrade unless told otherwise
        args.push("--allow-downgrades");
    }
    args.extend(packages.iter().map(String::as_str));
    args
}

/// Arguments for the `apt-get remove` of a sync, shared with its simulation.
pub fn remove_args(packages: &[String]) -> Vec<&str> {
    let mut args = vec!["remove", "-y"];
    args.extend(packages.iter().map(String::as_str));
    args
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
