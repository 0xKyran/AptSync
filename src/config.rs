// src/config.rs
use crate::error::{AptSyncError, Result};
use crate::pins::{self, Packages};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Parses the main config file, handling @import directives recursively.
/// Returns the packages with their pinned version, if they have one.
pub fn parse_config_file(path: &Path) -> Result<Packages> {
    // Initialize the visited set for cycle detection
    parse_config_recursive(path, &mut HashSet::new())
}

// Helper function to handle recursion and prevent cycles
fn parse_config_recursive(path: &Path, visited_paths: &mut HashSet<PathBuf>) -> Result<Packages> {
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
    let mut packages = Packages::new();
    let base_dir = path.parent().unwrap_or_else(|| Path::new(".")); // Use current dir if path has no parent

    for (line_num, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with("@import") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() != 2 {
                visited_paths.remove(&absolute_path); // Clean up before returning error
                return Err(AptSyncError::Custom(format!(
                    "Invalid @import syntax in {}:{} - Expected '@import <path>'",
                    path.display(),
                    line_num + 1
                )));
            }
            let import_path_str = parts[1];
            // Resolve the import path relative to the current file's directory
            let import_path = base_dir.join(import_path_str);

            // Recursively parse the imported file
            match parse_config_recursive(&import_path, visited_paths) {
                Ok(imported_packages) => {
                    for (name, version) in imported_packages {
                        add_package(&mut packages, name, version)
                            .map_err(|e| at_line(e, path, line_num))?;
                    }
                }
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
        } else {
            // Basic validation: ensure package name doesn't contain whitespace
            if line.contains(char::is_whitespace) {
                visited_paths.remove(&absolute_path); // Clean up before returning error
                return Err(AptSyncError::Custom(format!(
                    "Invalid package name '{}' (contains whitespace) in {}:{}",
                    line,
                    path.display(),
                    line_num + 1
                )));
            }
            let (name, version) = match line.split_once('=') {
                Some((name, version)) => (name, Some(version)),
                None => (line, None),
            };
            if name.is_empty() || version.is_some_and(|v| !pins::is_valid_version(v)) {
                return Err(at_line(
                    format!("Invalid version pin '{}', expected 'package=1.2.3-1' or 'package=1.2.*'", line),
                    path,
                    line_num,
                ));
            }
            add_package(&mut packages, name.to_string(), version.map(str::to_string))
                .map_err(|e| at_line(e, path, line_num))?;
        }
    }

    visited_paths.remove(&absolute_path); // Remove after successful parse of this file
    Ok(packages)
}

fn at_line(message: String, path: &Path, line_num: usize) -> AptSyncError {
    AptSyncError::Custom(format!("{} in {}:{}", message, path.display(), line_num + 1))
}

/// Adds a package. A pin wins over an unpinned entry, two different pins are an error.
fn add_package(
    packages: &mut Packages,
    name: String,
    version: Option<String>,
) -> std::result::Result<(), String> {
    let current = packages.entry(name.clone()).or_default();
    match (current.as_deref(), version) {
        (Some(old), Some(new)) if old != new => {
            Err(format!("Conflicting versions for '{}': '{}' and '{}'", name, old, new))
        }
        (_, Some(new)) => {
            *current = Some(new);
            Ok(())
        }
        (_, None) => Ok(()),
    }
}
