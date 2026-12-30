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
    fn finds_the_first_os_release_field_that_is_set() {
        let content = "ID=linuxmint\nVERSION_CODENAME=\"zena\"\nUBUNTU_CODENAME=noble\nEMPTY=\n";
        let find = |keys: &[&str]| find_os_release_value(content, keys);
        assert_eq!(find(&["UBUNTU_CODENAME", "VERSION_CODENAME"]).as_deref(), Some("noble"));
        assert_eq!(find(&["EMPTY", "VERSION_CODENAME"]).as_deref(), Some("zena"));
        assert_eq!(find(&["CODENAME"]), None);
    }
}
