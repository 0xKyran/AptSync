// src/utils.rs
use crate::error::{AptSyncError, Result};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;
use std::env;
use std::fs;

/// Checks if the current user has root privileges (UID 0).
pub fn check_sudo() -> Result<()> {
    let output = Command::new("id")
        .arg("-u")
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'id -u': {}", e)))?;

    if !output.status.success() {
         return Err(AptSyncError::Custom(format!("'id -u' command failed: {}", String::from_utf8_lossy(&output.stderr))));
    }

    let uid = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if uid != "0" {
        return Err(AptSyncError::Custom(
            "This command requires root privileges. Please run with sudo.".to_string(),
        ));
    }
    Ok(())
}

/// Determines the appropriate home directory, considering SUDO_USER.
pub fn get_user_home() -> Result<PathBuf> {
    if let Ok(sudo_user) = env::var("SUDO_USER") {
         if !sudo_user.is_empty() && sudo_user != "root" {
            let output = Command::new("getent")
                .args(["passwd", &sudo_user])
                .output()
                .map_err(|e| AptSyncError::Custom(format!("Failed to get user info for {}: {}", sudo_user, e)))?;

            if output.status.success() {
                let passwd_entry = String::from_utf8_lossy(&output.stdout);
                if let Some(home_dir) = passwd_entry.split(':').nth(5) {
                     if !home_dir.is_empty() {
                          return Ok(PathBuf::from(home_dir));
                     }
                }
            } else {
                 eprintln!("Warning: Could not get home directory for SUDO_USER '{}'. Falling back.", sudo_user);
            }
        }
    }
    dirs::home_dir()
        .ok_or_else(|| AptSyncError::Custom("Could not find home directory".to_string()))
}

/// Returns the first of these fields that is set in /etc/os-release.
pub fn get_os_release_value(keys: &[&str]) -> Option<String> {
    find_os_release_value(&fs::read_to_string("/etc/os-release").ok()?, keys)
}

fn find_os_release_value(content: &str, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        content
            .lines()
            .filter_map(|line| line.split_once('='))
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.trim_matches(['"', '\'']).to_string())
            .filter(|value| !value.is_empty())
    })
}

/// Codename of the release that third-party repositories should be picked for.
/// Ubuntu derivatives have their own codename, but use Ubuntu's repositories.
pub fn get_codename() -> Option<String> {
    get_os_release_value(&["UBUNTU_CODENAME", "VERSION_CODENAME"])
}

/// Returns the name of this machine, without its domain.
pub fn get_hostname() -> Result<String> {
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname")?;
    Ok(hostname.trim().split('.').next().unwrap_or("").to_string())
}

/// Asks apt for one of its configured directories, for example `Dir::Etc::sourceparts`.
pub fn get_apt_dir(key: &str) -> Result<PathBuf> {
    let output = Command::new("apt-config")
        .args(["shell", "DIR", &format!("{}/d", key)])
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-config': {}", e)))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .trim()
        .strip_prefix("DIR='")
        .and_then(|s| s.strip_suffix('\''))
        .filter(|s| output.status.success() && !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| AptSyncError::Custom(format!("Could not determine apt's directory '{}'", key)))
}

/// Returns the installed version of a package, or None if it is not installed.
pub fn get_installed_version(name: &str) -> Result<Option<String>> {
    let output = Command::new("dpkg-query")
        .args(["-W", "-f=${db:Status-Status} ${Version}\n", name])
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'dpkg-query': {}", e)))?;

    // dpkg-query exits with 1 for unknown packages, which leaves stdout empty.
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("installed "))
        .map(str::to_string))
}

/// Returns the versions that the sources offer for a package, each with its suite.
pub fn get_offers(name: &str) -> Result<Vec<(String, String)>> {
    let output = Command::new("apt-cache")
        .args(["madison", name])
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-cache madison': {}", e)))?;

    // Lines look like: name | version | http://host/path suite/component arch Packages
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('|').map(str::trim);
            let version = fields.nth(1)?;
            let suite = fields.next()?.split_whitespace().nth(1)?;
            let suite = suite.rsplit_once('/').map_or(suite, |(suite, _)| suite);
            Some((version.to_string(), suite.to_string()))
        })
        .collect())
}

/// Returns the installed packages that these installed packages need, directly or indirectly.
/// Includes every alternative that is installed, so it rather contains too much than too little.
pub fn get_dependencies(names: &[&str]) -> Result<HashSet<String>> {
    if names.is_empty() {
        return Ok(HashSet::new());
    }
    let output = Command::new("apt-cache")
        .args(["depends", "--recurse", "--installed", "--no-recommends", "--no-suggests"])
        .args(["--no-conflicts", "--no-breaks", "--no-replaces", "--no-enhances"])
        .args(names)
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-cache depends': {}", e)))?;
    if !output.status.success() {
        return Err(AptSyncError::Custom(format!(
            "'apt-cache depends' failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    // Lines are a package, ' |Depends: package' or a package that provides the one above
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.rsplit(' ').next())
        .map(|name| name.split(':').next().unwrap_or(name).to_string())
        .collect())
}

/// Whether version `a` is older than version `b`, by Debian's rules.
pub fn is_older(a: &str, b: &str) -> Result<bool> {
    let status = Command::new("dpkg")
        .args(["--compare-versions", a, "lt", b])
        .status()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'dpkg': {}", e)))?;
    Ok(status.success())
}

/// Returns which of these packages the system needs to work or boot.
pub fn get_system_packages(names: &[String]) -> Result<HashSet<String>> {
    if names.is_empty() {
        return Ok(HashSet::new());
    }
    let output = Command::new("dpkg-query")
        .args(["-W", "-f=${Package}|${Essential}|${Protected}|${Priority}|${Section}\n"])
        .args(names)
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'dpkg-query': {}", e)))?;
    if !output.status.success() {
        return Err(AptSyncError::Custom(format!(
            "'dpkg-query' failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| is_system_package(line))
        .filter_map(|line| line.split('|').next())
        .map(str::to_string)
        .collect())
}

fn is_system_package(line: &str) -> bool {
    let fields: Vec<&str> = line.split('|').collect();
    let [name, essential, protected, priority, section] = fields[..] else {
        return true; // Unexpected output, so rather keep the package
    };
    // dpkg does not know that the kernel and bootloader are essential
    let boots = section.rsplit('/').next() == Some("kernel")
        || ["linux-image", "grub", "shim", "systemd-boot"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
    essential == "yes" || protected == "yes" || ["required", "important"].contains(&priority) || boots
}

/// Retrieves the set of packages currently marked as manually installed. Requires sudo context.
pub fn get_manual_packages() -> Result<HashSet<String>> {
    // Sudo check should happen in the calling function (app::update)
    let output = Command::new("apt-mark")
        .args(["showmanual"])
        .output()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-mark showmanual': {}", e)))?;

    if !output.status.success() {
         return Err(AptSyncError::Custom(format!("'apt-mark showmanual' failed: {}", String::from_utf8_lossy(&output.stderr))));
    }

    let packages_stdout = String::from_utf8_lossy(&output.stdout);
    let mut manual_packages = HashSet::new();

    for package_name in packages_stdout.lines() {
        let package_name = package_name.trim();
        if !package_name.is_empty() {
            // Basic check: Avoid inserting things that look like warnings/errors
            if !package_name.contains(':') && !package_name.contains(' ') {
                manual_packages.insert(package_name.to_string());
            } else {
                eprintln!("Warning: Skipping potential non-package line from apt-mark: '{}'", package_name);
            }
        }
    }
    Ok(manual_packages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_system_packages() {
        for needed in [
            "bash|yes|no|required|shells",
            "init|no|yes|optional|metapackages",
            "udev|no|no|important|admin",
            "linux-generic|no|no|optional|kernel",
            "x|no|no|optional|universe/kernel",
            "grub-pc|no|no|optional|admin",
        ] {
            assert!(is_system_package(needed), "{needed}");
        }
        assert!(!is_system_package("vim||no|optional|editors"));
    }

    #[test]
    fn finds_the_first_os_release_field_that_is_set() {
        let content = "ID=linuxmint\nVERSION_CODENAME=\"zena\"\nUBUNTU_CODENAME=noble\nEMPTY=\n";
        let find = |keys: &[&str]| find_os_release_value(content, keys);
        assert_eq!(find(&["UBUNTU_CODENAME", "VERSION_CODENAME"]).as_deref(), Some("noble"));
        assert_eq!(find(&["EMPTY", "VERSION_CODENAME"]).as_deref(), Some("zena"));
        assert_eq!(find(&["CODENAME"]), None);
    }
}
