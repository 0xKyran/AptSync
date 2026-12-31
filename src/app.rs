// src/app.rs
use crate::config::{self, Config};
use crate::db::{self, PackageInfo, get_all_tracked_packages, mark_package_installed, remove_package_tracking, is_db_empty, first_run_populate};
use crate::debconf;
use crate::error::{AptSyncError, Result};
use crate::generate;
use crate::lock::Lock;
use crate::pins;
use crate::plan::Plan;
use crate::preview::{self, Change, StagedPins};
use crate::sources;
use crate::utils;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const CONFIG_FILE: &str = "configuration.apt";
const LOCK_FILE: &str = "configuration.lock";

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
# Never install a package, not even as a dependency:
# !snapd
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

    /// Reads the configuration for this machine.
    fn load_config(&self) -> Result<Config> {
        let config_path = Path::new(CONFIG_FILE);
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
        println!("Found {} packages listed in configuration.", config.packages.len());
        Ok(config)
    }

    /// Reads the lockfile, if there is one for this release.
    fn load_lock(&self) -> Result<Option<Lock>> {
        let lock = Lock::read(Path::new(LOCK_FILE))?;
        let release = current_release();
        Ok(lock.filter(|lock| {
            let applies = lock.release == release;
            if !applies {
                println!("Warning: ignoring '{}', it is for release '{}' and this is '{}'.", LOCK_FILE, lock.release, release);
            }
            applies
        }))
    }

    /// Records the installed versions of the configured packages.
    pub fn lock(&self) -> Result<()> {
        let config = self.load_config()?;
        let mut lock = Lock { release: current_release(), ..Lock::default() };
        for name in config.packages.keys() {
            match utils::get_installed_version(name)? {
                Some(version) => {
                    lock.versions.insert(name.clone(), version);
                }
                None => println!("Warning: '{}' is not installed, so it is not locked. Run 'sudo aptsync update' first.", name),
            }
        }
        // Another machine may use packages that are not configured for this one
        if !config.hosts.is_empty() {
            if let Some(old) = Lock::read(Path::new(LOCK_FILE))?.filter(|old| old.release == lock.release) {
                for (name, version) in old.versions {
                    lock.versions.entry(name).or_insert(version);
                }
            }
        }
        if self.dry_run {
            println!("\n-- Dry run enabled. '{}' would contain: --\n{}", LOCK_FILE, lock.render());
        } else {
            fs::write(LOCK_FILE, lock.render())?;
            println!("Locked {} packages in '{}'.", lock.versions.len(), LOCK_FILE);
        }
        Ok(())
    }

    /// Reports how the system differs from the configuration.
    pub fn status(&self) -> Result<()> {
        let config = self.load_config()?;
        let lock = self.load_lock()?;
        let manual = utils::get_manual_packages()?;
        let tracked = if self.db_path.exists() && !is_db_empty(&self.db_path)? {
            get_all_tracked_packages(&self.db_path)?
        } else {
            println!("No baseline has been established yet, the first 'sudo aptsync update' does that.");
            manual.iter().map(|name| (name.clone(), false)).collect()
        };
        let plan = Plan::new(&config, &manual, &tracked, lock.as_ref())?;
        let unused = unused_dependencies(&config, &plan, None)?;
        let source_plan = sources::Plan::new(&config.sources)?;
        let pins_changed = pins::read(&pins::preferences_path()?)? != pins::render(&config.packages, &config.excluded);

        show_sources(&source_plan);
        show_plan(&config, &plan, &unused);
        if !plan.baseline.is_empty() {
            println!("\nInstalled but not in the configuration (kept, they were there before aptsync):");
            for name in &plan.baseline {
                println!("  ? {}", name);
            }
            println!("  Add these to the configuration, or use @strict to remove them.");
        }
        if plan.is_empty() && unused.is_empty() && source_plan.is_empty() && !pins_changed {
            println!("\nSystem state matches configuration. No changes needed.");
        } else {
            println!("\nRun 'sudo aptsync update' to apply the configuration.");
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

        // --- Compare the system with the configuration ---
        let config = self.load_config()?;
        let lock = self.load_lock()?;
        println!("Checking installed packages...");
        let manual = utils::get_manual_packages()?;
        let tracked = get_all_tracked_packages(&self.db_path)?;
        let plan = Plan::new(&config, &manual, &tracked, lock.as_ref())?;
        let source_plan = sources::Plan::new(&config.sources)?;

        let pins_path = pins::preferences_path()?;
        let pins = PinChange {
            old: pins::read(&pins_path)?,
            new: pins::render(&config.packages, &config.excluded),
            path: pins_path,
        };
        let staged_pins = if pins.is_needed() {
            Some(StagedPins::new(&pins.path, &pins.new)?)
        } else {
            None
        };
        let unused = unused_dependencies(&config, &plan, staged_pins.as_ref())?;
        let no_changes = plan.is_empty() && unused.is_empty() && !pins.is_needed() && source_plan.is_empty();

        // --- Display proposed changes ---
        if no_changes {
            println!("\nSystem state matches configuration. No changes needed.");
            // Still run apt update below, but skip prompts/actions
        } else {
            println!("\nThe following changes will be made to align with '{}':", CONFIG_FILE);
        }
        show_sources(&source_plan);
        show_plan(&config, &plan, &unused);
        pins.show();
        let answers = self.pending_answers(&config, &plan)?;
        if !answers.is_empty() {
            println!("\nAnswers to installation questions:");
            for answer in &answers {
                println!("  {}", answer);
            }
        }
        let possible = no_changes
            || show_simulation(&config, &plan, &unused, staged_pins.as_ref(), !source_plan.changed.is_empty())?;
        drop(staged_pins);

        // --- Handle dry run ---
        if self.dry_run {
            println!("\n-- Dry run enabled. No changes will be applied to the system or database. --");
            if !possible {
                return Err(AptSyncError::Custom(
                    "The configuration cannot be applied. If the package lists are old, run 'sudo apt-get update' first.".to_string(),
                ));
            }
            return Ok(());
        }

        // --- Confirmation prompt ---
        if no_changes {
            // If no changes, skip apt actions but still run apt update
            println!("\nNo package changes required. Running package list update only.");
        } else {
            if !source_plan.changed.is_empty() {
                println!("\nWARNING: Packages from added sources run as root when installed. Only add sources you trust.");
            }
            if !plan.removals().is_empty() || !unused.is_empty() {
                println!("\nWARNING: This will install and/or REMOVE packages from your system!");
            } else {
                println!("\nWARNING: This will install packages or change their versions on your system.");
            }
            if !self.skip_prompt && !confirm()? {
                println!("Operation cancelled by user.");
                return Ok(());
            }
        }

        // --- Apply Changes ---
        self.update_sources(&source_plan)?;
        if !no_changes && !self.apply(&config, &plan, &pins, &answers, !unused.is_empty(), &tracked)? {
            println!("\nUpdate process completed with one or more errors.");
            return Err(AptSyncError::Custom("Update completed with errors.".to_string()));
        }
        println!("\nUpdate process completed successfully.");
        Ok(())
    }

    /// The `@debconf` answers for packages that are not installed yet, in debconf's own format.
    /// Installed packages have already asked their questions.
    fn pending_answers(&self, config: &Config, plan: &Plan) -> Result<Vec<String>> {
        let mut answers = Vec::new();
        if plan.installs.is_empty() {
            return Ok(answers);
        }
        for ((package, question), (kind, value)) in &config.answers {
            if utils::get_installed_version(package)?.is_none() {
                answers.push(format!("{} {} {} {}", package, question, kind, value));
            }
        }
        Ok(answers)
    }

    /// Changes the sources, then updates the package lists.
    fn update_sources(&self, source_plan: &sources::Plan) -> Result<()> {
        let source_backup = source_plan.apply()?;
        println!("\nUpdating package lists ('apt-get update')...");
        let sources_added = !source_plan.changed.is_empty();
        let mut args = vec!["update"];
        if sources_added {
            // By default apt only warns about a bad signature or an unreachable repository
            args.extend(["-o", "APT::Update::Error-Mode=any"]);
        }
        if !run("apt-get", &args)? {
            if sources_added {
                // A bad source makes every later apt command fail, so do not keep it
                source_backup.restore()?;
                return Err(AptSyncError::Custom(
                    "'apt-get update' failed, so the source changes were undone. No packages were changed.".to_string(),
                ));
            }
            eprintln!("Warning: 'apt-get update' failed. Proceeding, but package information may be outdated.");
        }
        Ok(())
    }

    /// Applies the package changes. Returns whether everything succeeded.
    fn apply(
        &self,
        config: &Config,
        plan: &Plan,
        pins: &PinChange,
        answers: &[String],
        autoremove: bool,
        tracked: &HashMap<String, bool>,
    ) -> Result<bool> {
        let mut success = true;

        // 1. Write the pins first, so apt resolves dependencies with the new set
        pins.apply()?;

        // 2. Install missing packages and change versions
        if let Err(e) = self.install(plan, answers) {
            // Do not leave pins behind for versions that were not installed
            pins.undo()?;
            eprintln!("Error: {}", e);
            eprintln!("Nothing was removed, and the previous version pins were restored.");
            return Ok(false);
        }

        // 3. Before removing anything, so these do not count as unused dependencies
        if !plan.mark.is_empty() {
            println!("Marking packages as manually installed: {}...", plan.mark.join(" "));
            let mut args = vec!["manual"];
            args.extend(plan.mark.iter().map(String::as_str));
            if !run("apt-mark", &args)? {
                eprintln!("Error: 'apt-mark manual' command failed for one or more packages.");
                // Removing unused dependencies could now remove these
                return Ok(false);
            }
        }

        // 4. Perform removals, except for what the new packages turn out to need
        let mut plan = plan.clone();
        plan.spare_needed(config)?;
        if !plan.needed.is_empty() {
            println!("Marking packages as automatically installed: {}...", plan.needed.join(" "));
            let mut args = vec!["auto"];
            args.extend(plan.needed.iter().map(String::as_str));
            if !run("apt-mark", &args)? {
                eprintln!("Error: 'apt-mark auto' command failed for one or more packages.");
                success = false;
            }
        }
        let removals = plan.removals();
        let mut removed = true;
        if !removals.is_empty() || autoremove {
            println!("Removing packages: {}...", if removals.is_empty() { "unused dependencies".to_string() } else { removals.join(" ") });
            removed = run("apt-get", &preview::remove_args(&removals, autoremove))?;
            if !removed {
                eprintln!("Error: 'apt-get' could not remove one or more packages.");
                success = false;
            }
        }

        // 5. Update the database
        println!("\nUpdating database state...");
        for name in config.packages.keys() {
            if let Err(e) = mark_package_installed(&self.db_path, name) {
                eprintln!("Error marking package '{}' as managed in database: {}", name, e);
                success = false;
            }
        }
        if removed {
            for name in removals.iter().filter(|name| tracked.contains_key(*name)) {
                if let Err(e) = remove_package_tracking(&self.db_path, name) {
                    eprintln!("Error removing tracking for package '{}' from database: {}", name, e);
                    success = false;
                }
            }
        } else {
            println!("Skipping database update for removed packages due to apt remove errors.");
        }
        Ok(success)
    }

    fn install(&self, plan: &Plan, answers: &[String]) -> Result<()> {
        if !answers.is_empty() {
            debconf::apply(answers)?;
        }
        for (recommends, group) in plan.install_groups() {
            let args = preview::install_args(&group, recommends);
            println!("Running 'apt-get {}'...", args.join(" "));
            if !run("apt-get", &args)? {
                return Err(AptSyncError::Custom("'apt-get install' command failed for one or more packages.".to_string()));
            }
        }
        Ok(())
    }
}

/// The change to our apt preferences file.
struct PinChange {
    path: PathBuf,
    old: String,
    new: String,
}

impl PinChange {
    fn is_needed(&self) -> bool {
        self.old != self.new
    }

    fn apply(&self) -> Result<()> {
        if self.is_needed() { pins::write(&self.path, &self.new) } else { Ok(()) }
    }

    fn undo(&self) -> Result<()> {
        if self.is_needed() { pins::write(&self.path, &self.old) } else { Ok(()) }
    }

    fn show(&self) {
        if !self.is_needed() {
            return;
        }
        println!("\nVersion pins and exclusions in '{}' will be updated.", self.path.display());
        for (name, excluded) in pins::entries(&self.old).difference(&pins::entries(&self.new)) {
            println!("  {} will no longer be {}", name, if *excluded { "excluded" } else { "pinned" });
        }
    }
}

/// Runs a command with its output on the terminal. Returns whether it succeeded.
fn run(program: &str, args: &[&str]) -> Result<bool> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| AptSyncError::Custom(format!("Failed to execute '{} {}': {}", program, args[0], e)))?;
    Ok(status.success())
}

fn confirm() -> Result<bool> {
    print!("Do you want to continue? [y/N] ");
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(input.trim().to_lowercase() == "y")
}

fn current_release() -> String {
    utils::get_codename().unwrap_or_else(|| "unknown".to_string())
}

/// Dependencies that `@autoremove` will remove, or nothing without that directive.
fn unused_dependencies(config: &Config, plan: &Plan, pins: Option<&StagedPins>) -> Result<Vec<String>> {
    if !config.autoremove {
        return Ok(Vec::new());
    }
    let mut unused = preview::unused_dependencies(&plan.removals(), pins)?;
    // Configured packages are marked as manually installed before anything is removed
    unused.retain(|name| !config.packages.contains_key(name));
    Ok(unused)
}

fn show_sources(source_plan: &sources::Plan) {
    if source_plan.is_empty() {
        return;
    }
    println!("\nPackage sources to change:");
    for (name, source) in &source_plan.changed {
        println!("  + {}: {}", name, source.describe());
    }
    for name in &source_plan.removed {
        println!("  - {}", name);
    }
}

fn show_plan(config: &Config, plan: &Plan, unused: &[String]) {
    let show_list = |title: &str, names: &[String]| {
        if !names.is_empty() {
            println!("\n{}:", title);
            for name in names {
                println!("  - {}", name);
            }
        }
    };

    let (changes, missing): (Vec<_>, Vec<_>) = plan.installs.iter().partition(|i| i.installed.is_some());
    if !missing.is_empty() || !plan.mark.is_empty() {
        println!("\nPackages to install (from config):");
        for install in missing {
            match &install.target {
                Some(target) if config.packages[&install.name].from.as_ref() == Some(target) => {
                    println!("  + {} (from {})", install.name, target)
                }
                Some(target) => println!("  + {} (version {})", install.name, target),
                None => println!("  + {}", install.name),
            }
        }
        for name in &plan.mark {
            println!("  + {} (already installed, will be marked as manually installed)", name);
        }
    }
    if !changes.is_empty() {
        println!("\nPackages to change to their configured or locked version:");
        for install in changes {
            println!(
                "  ~ {} {} -> {}",
                install.name,
                install.installed.as_deref().unwrap_or("?"),
                install.target.as_deref().unwrap_or("?")
            );
        }
    }
    show_list("Packages to remove (excluded with '!' in the configuration)", &plan.excluded);
    show_list("Packages to remove (manually installed, not in config)", &plan.undeclared);
    show_list("Unused dependencies to remove (@autoremove)", unused);

    if !plan.needed.is_empty() {
        println!("\nNot in the configuration, but needed by other packages. These will be marked as automatically installed:");
        println!("  {}", plan.needed.join(" "));
    }
    if !plan.protected.is_empty() {
        println!("\nNot in the configuration, but kept because the system needs them: {}", plan.protected.join(" "));
    }
    if !plan.newer_than_lock.is_empty() {
        println!("\nNewer than in '{}' (kept, run 'aptsync lock' to record them):", LOCK_FILE);
        for (name, installed, locked) in &plan.newer_than_lock {
            println!("  {} {} (locked: {})", name, installed, locked);
        }
    }
    if !plan.not_locked.is_empty() {
        println!("\nNot in '{}' yet, run 'aptsync lock' after updating: {}", LOCK_FILE, plan.not_locked.join(" "));
    }
}

/// Shows what apt would do beyond the plan. Returns false if apt cannot make the changes.
fn show_simulation(
    config: &Config,
    plan: &Plan,
    unused: &[String],
    pins: Option<&StagedPins>,
    sources_added: bool,
) -> Result<bool> {
    let removals = plan.removals();
    let mut extra_changes: Vec<Change> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    let mut simulate = |args: &[&str]| -> Result<()> {
        match preview::simulate(args, pins)? {
            Ok(changes) => {
                for change in changes {
                    if !extra_changes.contains(&change) {
                        extra_changes.push(change);
                    }
                }
            }
            Err(problem) => problems.push(problem),
        }
        Ok(())
    };
    for (recommends, group) in plan.install_groups() {
        simulate(&preview::install_args(&group, recommends))?;
    }
    if !removals.is_empty() {
        simulate(&preview::remove_args(&removals, false))?;
    }

    // Leave out what was already listed
    extra_changes.retain(|change| match change.new {
        None => !removals.contains(&change.name) && !unused.contains(&change.name),
        Some(_) => !plan.installs.iter().any(|install| install.name == change.name),
    });
    if !extra_changes.is_empty() {
        println!("\nApt would also make these changes (simulated):");
        for change in &extra_changes {
            match (&change.old, &change.new) {
                (None, Some(new)) => println!("  + {} {}", change.name, new),
                (Some(old), Some(new)) => println!("  ~ {} {} -> {}", change.name, old, new),
                _ if config.packages.contains_key(&change.name) => {
                    println!("  - {} (WARNING: this package is in your configuration)", change.name)
                }
                _ => println!("  - {}", change.name),
            }
        }
    } else if problems.is_empty() {
        println!("\nApt would make no other changes (simulated).");
    }

    if problems.is_empty() {
        return Ok(true);
    }
    if sources_added {
        println!("\nApt could not simulate this. Packages from new sources are unknown until those are set up:");
    } else {
        println!("\nApt cannot make these changes (simulated):");
    }
    for line in problems.iter().flat_map(|problem| problem.lines()) {
        println!("  {}", line);
    }
    Ok(sources_added)
}
