// src/generate.rs
//! Generates a configuration from the packages installed on the current system.
use crate::error::{AptSyncError, Result};
use crate::utils;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::process::Command;

const TARGET_FORMAT: &str = "$(ORIGIN)|$(REPO_URI)|$(RELEASE)|$(COMPONENT)|$(SIGNED_BY)";

/// Returns the content of a configuration listing every manually installed package.
/// Nothing in it changes the current system. Third-party sources are only added as comments,
/// because apt already has them here under another name.
pub fn from_system() -> Result<String> {
    let packages: BTreeSet<String> = utils::get_manual_packages()?.into_iter().collect();
    let available = available_packages(&packages)?;
    let targets = run(
        "apt-get",
        &["indextargets", "--format", TARGET_FORMAT, "Created-By: Packages"],
    )?;
    let os_id = utils::get_os_release_value(&["ID"]).unwrap_or_default();
    Ok(render(&packages, &available, &third_party_sources(&targets, &os_id)))
}

/// The packages that at least one source offers.
fn available_packages(packages: &BTreeSet<String>) -> Result<HashSet<String>> {
    if packages.is_empty() {
        return Ok(HashSet::new());
    }
    let mut args = vec!["madison"];
    args.extend(packages.iter().map(String::as_str));
    Ok(run("apt-cache", &args)?
        .lines()
        .filter_map(|line| line.split_once('|'))
        .map(|(name, _)| name.trim().to_string())
        .collect())
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute '{}': {}", program, e)))?;
    if !output.status.success() {
        return Err(AptSyncError::Custom(format!(
            "'{} {}' failed: {}",
            program,
            args[0],
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Turns index targets into `@source` lines, leaving out the distribution's own archives.
fn third_party_sources(targets: &str, os_id: &str) -> Vec<String> {
    // Components by (url, suite, key)
    let mut sources: BTreeMap<(&str, &str, &str), BTreeSet<&str>> = BTreeMap::new();
    for line in targets.lines() {
        let fields: Vec<&str> = line.split('|').collect();
        let [origin, url, suite, component, key] = fields[..] else {
            continue;
        };
        let origin = origin.to_lowercase();
        let official = ["ubuntu", "debian", os_id]
            .iter()
            .any(|id| !id.is_empty() && origin.split_whitespace().next() == Some(*id));
        if official || url.is_empty() {
            continue;
        }
        let components = sources.entry((url, suite, key)).or_default();
        if !component.is_empty() {
            components.insert(component);
        }
    }

    let mut names = HashSet::new();
    let mut lines = Vec::new();
    for ((url, suite, key), components) in sources {
        let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("");
        let base: String = host
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let mut name = base.clone();
        let mut number = 2;
        while !names.insert(name.clone()) {
            name = format!("{base}-{number}");
            number += 1;
        }
        // A key can also be embedded or missing, there is no path to show then
        let key = if key.starts_with('/') { key } else { "<https URL or path>" };

        let mut words = vec!["@source", &name, url, suite];
        words.extend(components);
        lines.push(format!("{} key={}", words.join(" "), key));
    }
    lines
}

fn render(packages: &BTreeSet<String>, available: &HashSet<String>, sources: &[String]) -> String {
    let mut content = String::from(
        "# AptSync Configuration File (configuration.apt)\n\
         # Generated from the manually installed packages of this system.\n",
    );
    if !sources.is_empty() {
        content.push_str(
            "\n# Third-party sources found on this system. They already work here, so they are\n\
             # commented out. Other machines need them: uncomment the line there, and use a key\n\
             # URL or copy the key file next to this configuration.\n",
        );
        for source in sources {
            content.push_str(&format!("# {source}\n"));
        }
    }

    // Without any package lists nothing is known to be available, which says nothing
    let (listed, local): (Vec<&String>, Vec<&String>) = packages
        .iter()
        .partition(|name| available.is_empty() || available.contains(*name));
    content.push_str("\n# Packages\n");
    for name in listed {
        content.push_str(&format!("{name}\n"));
    }
    if !local.is_empty() {
        content.push_str(
            "\n# Not offered by any source, for example installed from a downloaded .deb file.\n\
             # Remove these from the configuration of other machines, apt cannot install them.\n",
        );
        for name in local {
            content.push_str(&format!("{name}\n"));
        }
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_third_party_sources() {
        let targets = "\
Ubuntu|http://archive.ubuntu.com/ubuntu/|noble|main|/usr/share/keyrings/ubuntu.gpg
Debian Backports|http://deb.debian.org/debian/|x|main|
linuxmint|http://packages.linuxmint.com/|x|main|
Docker|https://download.docker.com/linux/ubuntu/|noble|stable|/etc/apt/keyrings/docker.asc
Docker|https://download.docker.com/linux/ubuntu/|noble|test|/etc/apt/keyrings/docker.asc
Docker|https://download.docker.com/linux/debian/|./||
";
        assert_eq!(
            third_party_sources(targets, "linuxmint"),
            [
                "@source download-docker-com https://download.docker.com/linux/debian/ ./ key=<https URL or path>",
                "@source download-docker-com-2 https://download.docker.com/linux/ubuntu/ noble stable test key=/etc/apt/keyrings/docker.asc",
            ]
        );
    }

    #[test]
    fn separates_packages_without_a_source() {
        let packages = ["git", "local"].map(str::to_string).into();
        let available = ["git"].map(str::to_string).into();
        let content = render(&packages, &available, &[]);
        assert!(content.contains("# Packages\ngit\n\n# Not offered"), "{content}");
        assert!(content.ends_with("\nlocal\n"), "{content}");

        assert!(!render(&packages, &HashSet::new(), &[]).contains("Not offered"));
    }
}
