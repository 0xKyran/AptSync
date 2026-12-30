// src/app.rs
use crate::config;
use crate::db::{self, PackageInfo, get_all_tracked_packages, mark_package_installed, remove_package_tracking, is_db_empty, first_run_populate};
use crate::error::{AptSyncError, Result};
use crate::generate;
use crate::pins;
use crate::preview::{self, Change, StagedPins};
use crate::sources;
use crate::utils;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Main application structure holding state and logic.
pub struct AptSync {
    db_path: PathBuf,
    dry_run: bool,
    skip_prompt: bool,
    /// Overrides the host name used for `host=` imports
    host: Option<String>,
}

impl AptSync {
    pub fn new(dry_run: bool, skip_prompt: bool, host: Option<String>) -> Result<Self> {
        let home = utils::get_user_home()?;
        let db_path = home.join(".config").join("aptsync").join("packages.db");
        Ok(Self {
            db_path,
            dry_run,
            skip_prompt,
            host,
        })
    }

    fn ensure_db_initialized(&self) -> Result<()> {
        if !self.db_path.exists() {
            println!("Database file not found at '{}'. Initializing...", self.db_path.display());
            if let Some(dir) = self.db_path.parent() {
                fs::create_dir_all(dir)?;
            }
            db::init_db(&self.db_path)?;
            println!("Database structure initialized.");
        }
        Ok(())
    }

    pub fn init(&self, from_system: bool) -> Result<()> {
        let config_path = Path::new("configuration.apt");
        if from_system {
            if config_path.exists() {
                return Err(AptSyncError::Custom(format!(
                    "'{}' already exists. Move it away first, --from-system does not overwrite it.", config_path.display()
                )));
            }
            fs::write(config_path, generate::from_system()?)?;
            println!("Created '{}' from the packages installed on this system.", config_path.display());
        } else if config_path.exists() {
            println!("'{}' already exists in the current directory.", config_path.display());
        } else {
            let config_content = r#"# AptSync Configuration File (configuration.apt)
# Add packages you want managed by aptsync, one per line.
# Lines starting with # are comments. Example:
# git
# vim
# Pin a version with '=', optionally ending in a wildcard:
# nginx=1.24.*
# Add a third-party repository with its signing key:
# @source docker https://download.docker.com/linux/ubuntu {codename} stable key=https://download.docker.com/linux/ubuntu/gpg
# Use @import ./path/to/another.apt to include other files.
# Limit an import to certain machines, by host name:
# @import ./laptop.apt host=laptop
"#;
            fs::write(&config_path, config_content)?;
            println!("Created '{}' in the current directory.", config_path.display());
        }
        self.ensure_db_initialized()?;
        println!("\nInitialization complete.");
        if from_system {
            println!("1. Review 'configuration.apt'. After a sync, removing a line removes that package.");
        } else {
            println!("1. Add desired packages to 'configuration.apt'.");
        }
        println!("2. Run 'sudo aptsync update' to establish baseline (first time) and sync.");
        Ok(())
    }

    pub fn list_packages(&self, detailed: bool) -> Result<()> {
        self.ensure_db_initialized()?;

        let conn = rusqlite::Connection::open(&self.db_path)?;
        let mut stmt = if detailed {
            conn.prepare("SELECT name, install_date FROM packages WHERE installed_by_aptsync = 1 ORDER BY install_date DESC")?
        } else {
            conn.prepare("SELECT name FROM packages WHERE installed_by_aptsync = 1 ORDER BY name ASC")?
        };

        let mut count = 0;
        println!("Packages managed by aptsync (according to last sync):");
        println!("-------------------------------------------------------");

        if detailed {
            let packages_iter = stmt.query_map([], |row| {
                Ok(PackageInfo {
                    name: row.get(0)?,
                    install_date: row.get(1)?,
                })
            })?;
            for package_result in packages_iter {
                match package_result {
                    Ok(pkg) => {
                        println!("{} (installed on {})", pkg.name, pkg.install_date);
                        count += 1;
                    },
                    Err(e) => eprintln!("Error reading package details: {}", e),
                }
            }
        } else {
            let packages_iter = stmt.query_map([], |row| {
                row.get::<_, String>(0)
            })?;
            for package_result in packages_iter {
                 match package_result {
                    Ok(pkg_name) => {
                         println!("{}", pkg_name);
                         count += 1;
                    },
                    Err(e) => eprintln!("Error reading package name: {}", e),
                 }
            }
        }

        if count == 0 {
             println!("(No packages currently marked as managed by aptsync in the database)");
        }
        Ok(())
    }


    pub fn update(&self) -> Result<()> {
        utils::check_sudo()?;

        // --- Dry run before a baseline exists: report it without touching the disk ---
        if self.dry_run && (!self.db_path.exists() || is_db_empty(&self.db_path)?) {
            let baseline = utils::get_manual_packages()?;
            println!("No baseline has been established yet.");
            println!("The first real run would record {} manually installed packages as the baseline.", baseline.len());
            println!("\n-- Dry run enabled. No changes will be applied to the system or database. --");
            return Ok(());
        }

        self.ensure_db_initialized()?;

        // --- Handle first run: Populate database with baseline and exit ---
        if is_db_empty(&self.db_path)? {
            println!("Database is empty. Populating baseline packages...");
            first_run_populate(&self.db_path)?;
            println!("Baseline established. Run 'sudo aptsync update' again to sync with configuration.");
            return Ok(());
        }

        // --- Get current system state, desired state, and DB state ---
        println!("Checking current manually installed packages ('apt-mark showmanual')...");
        let current_manual_packages = utils::get_manual_packages()?;
        println!("Found {} manually installed packages.", current_manual_packages.len());

        let config_path = Path::new("configuration.apt");
        if !config_path.exists() {
            return Err(AptSyncError::Custom(format!(
                "Configuration file '{}' not found.", config_path.display()
            )));
        }
        println!("Parsing configuration file '{}'...", config_path.display());
        let host = match &self.host {
            Some(host) => host.clone(),
            None => utils::get_hostname()?,
        };
        let config = config::parse_config_file(config_path, &host)?;
        if config.hosts.contains(&host.to_lowercase()) {
            println!("Including the imports for host '{}'.", host);
        } else if !config.hosts.is_empty() {
            let hosts: Vec<&str> = config.hosts.iter().map(String::as_str).collect();
            println!("Warning: no host= import applies to this machine ('{}'). Known hosts: {}", host, hosts.join(", "));
        }
        let desired = config.packages;
        let desired_packages: HashSet<String> = desired.keys().cloned().collect();
        println!("Found {} packages listed in configuration.", desired_packages.len());

        println!("Loading package status from database...");
        let db_package_status = get_all_tracked_packages(&self.db_path)?;
        println!("Loaded status for {} packages from database.", db_package_status.len());

        // --- Calculate changes ---
        let to_install_vec: Vec<String> = desired
            .iter()
            .map(|(name, version)| match version {
                Some(version) => format!("{}={}", name, version),
                None => name.clone(),
            })
            .collect();
        let mut to_remove_vec: Vec<String> = Vec::new();
        for pkg_name in &current_manual_packages {
            if !desired_packages.contains(pkg_name) {
                match db_package_status.get(pkg_name) {
                    Some(true) | None => { // Managed (true) or Unknown (None) -> remove
                        to_remove_vec.push(pkg_name.clone());
                    }
                    Some(false) => { // Baseline (false) -> ignore
                    }
                }
            }
        }

        // Installed packages whose version does not satisfy their pin: (name, installed, pin)
        let mut version_changes: Vec<(&str, String, &str)> = Vec::new();
        for (name, version) in &desired {
            if let Some(pin) = version {
                if let Some(installed) = utils::get_installed_version(name)? {
                    if !pins::matches(pin, &installed) {
                        version_changes.push((name, installed, pin));
                    }
                }
            }
        }

        let pins_path = pins::preferences_path()?;
        let old_pins = pins::read(&pins_path)?;
        let new_pins = pins::render(&desired);
        let pins_changed = old_pins != new_pins;

        let source_plan = sources::Plan::new(&config.sources)?;

        // --- Display proposed changes ---
        let install_candidates: Vec<_> = desired_packages.difference(&current_manual_packages).collect();
        let no_real_installs = install_candidates.is_empty() && desired_packages.iter().all(|p| current_manual_packages.contains(p));
        let no_changes = no_real_installs && to_remove_vec.is_empty() && version_changes.is_empty() && !pins_changed && source_plan.is_empty();

        if no_changes {
             println!("\nSystem state matches configuration. No changes needed.");
             // Still run apt update below, but skip prompts/actions
        } else {
            println!("\nThe following changes will be made to align with '{}':", config_path.display());
        }

        // Display source changes
        if !source_plan.is_empty() {
            println!("\nPackage sources to change:");
            for (name, source) in &source_plan.changed {
                println!("  + {}: {}", name, source.describe());
            }
            for name in &source_plan.removed {
                println!("  - {}", name);
            }
        }

        // Display installs
        if !to_install_vec.is_empty() {
            println!("\nPackages to ensure are installed (from config):");
            if !install_candidates.is_empty() {
                 for package in &install_candidates {
                     match &desired[*package] {
                         Some(version) => println!("  + {} (version {})", package, version),
                         None => println!("  + {}", package),
                     }
                 }
            }
            let already_installed_in_config: Vec<_> = desired_packages.intersection(&current_manual_packages).collect();
            if !already_installed_in_config.is_empty() && !install_candidates.is_empty() {
                 println!("  (Plus ensuring {} other configured packages are present)", already_installed_in_config.len());
            } else if !already_installed_in_config.is_empty() && install_candidates.is_empty() {
                 println!("  (All configured packages seem to be marked as manually installed already, will ensure state)");
            } else if already_installed_in_config.is_empty() && install_candidates.is_empty() {
                 println!("  (Configuration list is empty)");
            }
        } else {
             if to_remove_vec.is_empty() { // Only print if no removals either
                 println!("\nConfiguration is empty and no manually installed packages to remove.");
             } else {
                 println!("\nConfiguration is empty.");
             }
        }

        // Display version changes
        if !version_changes.is_empty() {
            println!("\nPackages to upgrade or downgrade to their pinned version:");
            for (name, installed, pin) in &version_changes {
                println!("  ~ {} {} -> {}", name, installed, pin);
            }
        }
        if pins_changed {
            println!("\nVersion pins in '{}' will be updated.", pins_path.display());
            for name in pins::pinned_names(&old_pins) {
                if desired.get(name).is_none_or(|version| version.is_none()) {
                    println!("  {} will no longer be pinned", name);
                }
            }
        }

        // Display removals
        if !to_remove_vec.is_empty() {
            println!("\nPackages to remove (manually installed, not in config, not baseline):");
            for package in &to_remove_vec {
                println!("  - {}", package);
            }
        }

        // --- Ask apt what this would really do ---
        let mut simulation_failed = false;
        if !no_changes {
            let staged_pins = if pins_changed {
                Some(StagedPins::new(&pins_path, &new_pins)?)
            } else {
                None
            };
            let mut extra_changes: Vec<Change> = Vec::new();
            let mut problems: Vec<String> = Vec::new();
            let mut simulate = |args: &[&str]| -> Result<()> {
                match preview::simulate(args, staged_pins.as_ref())? {
                    Ok(changes) => extra_changes.extend(changes),
                    Err(problem) => problems.push(problem),
                }
                Ok(())
            };
            if !to_install_vec.is_empty() {
                simulate(&preview::install_args(&to_install_vec, !version_changes.is_empty()))?;
            }
            if !to_remove_vec.is_empty() {
                simulate(&preview::remove_args(&to_remove_vec))?;
            }

            // Leave out what was already listed above
            extra_changes.retain(|change| match (&change.old, &change.new) {
                (_, None) => !to_remove_vec.contains(&change.name),
                (None, _) => !install_candidates.contains(&&change.name),
                _ => !version_changes.iter().any(|(name, _, _)| *name == change.name),
            });
            if !extra_changes.is_empty() {
                println!("\nApt would also make these changes (simulated):");
                for change in &extra_changes {
                    match (&change.old, &change.new) {
                        (None, Some(new)) => println!("  + {} {}", change.name, new),
                        (Some(old), Some(new)) => println!("  ~ {} {} -> {}", change.name, old, new),
                        _ if desired.contains_key(&change.name) => {
                            println!("  - {} (WARNING: this package is in your configuration)", change.name)
                        }
                        _ => println!("  - {}", change.name),
                    }
                }
            } else if problems.is_empty() {
                println!("\nApt would make no other changes (simulated).");
            }

            if !problems.is_empty() {
                if source_plan.changed.is_empty() {
                    simulation_failed = true;
                    println!("\nApt cannot make these changes (simulated):");
                } else {
                    println!("\nApt could not simulate this. Packages from new sources are unknown until those are set up:");
                }
                for line in problems.iter().flat_map(|problem| problem.lines()) {
                    println!("  {}", line);
                }
            }
        }

        // --- Handle dry run ---
        if self.dry_run {
            println!("\n-- Dry run enabled. No changes will be applied to the system or database. --");
            if simulation_failed {
                return Err(AptSyncError::Custom(
                    "The configuration cannot be applied. If the package lists are old, run 'sudo apt-get update' first.".to_string(),
                ));
            }
            return Ok(());
        }

        // --- Confirmation prompt ---
        let removals_planned = !to_remove_vec.is_empty();

        // Only prompt if there are actual changes to be made
        if !no_changes {
            if !source_plan.changed.is_empty() {
                println!("\nWARNING: Packages from added sources run as root when installed. Only add sources you trust.");
            }
            // Adjust warning message based on actions
            if removals_planned {
                println!("\nWARNING: This will install and/or REMOVE packages from your system!");
            } else {
                println!("\nWARNING: This will install packages or change their versions on your system.");
            }

            if !self.skip_prompt {
                print!("Do you want to continue? [y/N] "); // Simplified prompt
                io::stdout().flush()?;
                let mut input = String::new();
                io::stdin().read_line(&mut input)?;
                if input.trim().to_lowercase() != "y" {
                    println!("Operation cancelled by user.");
                    return Ok(());
                }
            }
        } else {
             // If no changes, skip apt actions but still run apt update
             println!("\nNo package changes required. Running package list update only.");
        }


        // --- Apply Changes ---
        let mut errors_occurred = false;

        // 1. Change the sources, then update the apt package list (always run this)
        let source_backup = source_plan.apply()?;
        println!("\nUpdating package lists ('apt-get update')...");
        let sources_added = !source_plan.changed.is_empty();
        let mut update = Command::new("apt-get");
        update.arg("update");
        if sources_added {
            // By default apt only warns about a bad signature or an unreachable repository
            update.args(["-o", "APT::Update::Error-Mode=any"]);
        }
        let update_status = update
            .status()
            .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-get update': {}", e)))?;

        if !update_status.success() {
            if sources_added {
                // A bad source makes every later apt command fail, so do not keep it
                source_backup.restore()?;
                return Err(AptSyncError::Custom(
                    "'apt-get update' failed, so the source changes were undone. No packages were changed.".to_string(),
                ));
            }
            eprintln!("Warning: 'apt-get update' failed. Proceeding, but package information may be outdated.");
        }

        // Only proceed with install/remove if changes were planned
        if !no_changes {

            // 2. Write the pins first, so apt resolves dependencies with the new set
            if pins_changed {
                pins::write(&pins_path, &new_pins)?;
            }

            // 3. Perform installations (ensure desired state)
            let mut install_succeeded = true;
            if !to_install_vec.is_empty() { // Run install even if only ensuring existing packages
                let pkgs_to_install_str: Vec<&str> = to_install_vec.iter().map(|s| s.as_str()).collect();
                println!("Ensuring packages are installed: {}...", pkgs_to_install_str.join(" "));
                let install_result = Command::new("apt-get")
                    .args(preview::install_args(&to_install_vec, !version_changes.is_empty()))
                    .status();

                // Nothing was installed, so do not leave the new pins behind
                if pins_changed && !matches!(&install_result, Ok(status) if status.success()) {
                    pins::write(&pins_path, &old_pins)?;
                }
                let install_status = install_result
                    .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-get install': {}", e)))?;

                if !install_status.success() {
                    eprintln!("Error: 'apt-get install' command failed for one or more packages.");
                    errors_occurred = true;
                    install_succeeded = false;
                }
            } else {
                // The configuration is empty, so only removals or unpinning can be planned.
                if !removals_planned {
                     println!("\nNo packages specified in configuration to install.");
                }
            }

            // 4. Perform removals (only if install step didn't have critical errors AND removals are planned)
            let mut remove_succeeded = true;
            if install_succeeded && removals_planned { // Check removals_planned explicitly
                let pkgs_to_remove_str: Vec<&str> = to_remove_vec.iter().map(|s| s.as_str()).collect();
                println!("Removing packages not in configuration: {}...", pkgs_to_remove_str.join(" "));
                let remove_status = Command::new("apt-get")
                    .args(preview::remove_args(&to_remove_vec))
                    .status()
                    .map_err(|e| AptSyncError::Custom(format!("Failed to execute 'apt-get remove': {}", e)))?;

                if !remove_status.success() {
                    eprintln!("Error: 'apt-get remove' command failed for one or more packages.");
                    errors_occurred = true;
                    remove_succeeded = false;
                }
            }

            // 5. Update Database State (only if corresponding apt command succeeded)
            println!("\nUpdating database state...");
            if install_succeeded {
                for pkg_name in &desired_packages {
                    if let Err(e) = mark_package_installed(&self.db_path, pkg_name) {
                         eprintln!("Error marking package '{}' as managed in database: {}", pkg_name, e);
                         errors_occurred = true;
                    }
                }
            } else {
                 println!("Skipping database update for installed packages due to apt install errors.");
            }

            if remove_succeeded && removals_planned { // Check removals_planned again
                 for pkg_name in &to_remove_vec {
                     if let Err(e) = remove_package_tracking(&self.db_path, pkg_name) {
                         eprintln!("Error removing tracking for package '{}' from database: {}", pkg_name, e);
                         errors_occurred = true;
                     }
                 }
            } else if !remove_succeeded && removals_planned { // Only print skip message if removals were attempted and failed
                 println!("Skipping database update for removed packages due to apt remove errors.");
            }
        }


        // --- Final Status ---
        if errors_occurred {
             println!("\nUpdate process completed with one or more errors.");
             return Err(AptSyncError::Custom("Update completed with errors.".to_string()));
        } else {
             println!("\nUpdate process completed successfully.");
        }

        Ok(())
    }
}
