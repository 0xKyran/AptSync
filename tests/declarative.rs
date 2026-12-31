//! `@strict`, exclusions, `@autoremove`, `@debconf`, package options, the lockfile and `status`.
//! The apt tools are replaced by stubs that read a small fake package database.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// `packages` are lines of `<name> <version> <manual|auto> <priority>`.
    fn new(name: &str, packages: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("declarative_{name}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        let sandbox = Self { root };
        let dir = sandbox.root.display();
        sandbox.packages(packages);
        sandbox.stub("id", "echo 0");
        sandbox.stub("apt-config", &format!("echo \"DIR='{dir}/etc/'\""));
        sandbox.stub(
            "apt-mark",
            &format!("if [ $1 = showmanual ]; then awk '$3 == \"manual\" {{print $1}}' {dir}/db; else echo \"mark $@\" >> {dir}/log; fi"),
        );
        sandbox.stub(
            "dpkg-query",
            &format!(
                "case $2 in
                 *Priority*) awk '{{print $1 \"|no|no|\" $4 \"|admin\"}}' {dir}/db;;
                 *) awk -v name=$3 '$1 == name {{print \"installed \" $2}}' {dir}/db;;
                 esac"
            ),
        );
        // Good enough for the single-digit versions used here
        sandbox.stub("dpkg", "[ \"$2\" -lt \"$4\" ]");
        sandbox.stub("apt-cache", "if [ $1 = depends ]; then cat depends 2>/dev/null; exit 0; fi; echo \"$2 | 1 | http://x/y stable/main amd64 Packages\"; echo \"$2 | 2 | http://x/y backports/main amd64 Packages\"");
        sandbox.stub("debconf-set-selections", &format!("sed 's/^/debconf /' >> {dir}/log"));
        sandbox.stub(
            "apt-get",
            &format!("if [ $1 = -s ]; then case \"$*\" in *autoremove*) cat {dir}/unused 2>/dev/null; true;; esac; else echo \"$@\" >> {dir}/log; fi"),
        );
        assert!(sandbox.run(&["update"]).status.success());
        sandbox
    }

    fn packages(&self, packages: &str) {
        fs::write(self.root.join("db"), packages).unwrap();
    }

    fn stub(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn config(&self, content: &str) {
        fs::write(self.root.join("configuration.apt"), content).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.join(name)).unwrap_or_default()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_aptsync"))
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("PATH", format!("{}:/usr/bin:/bin", self.root.join("bin").display()))
            .env_remove("SUDO_USER")
            .output()
            .unwrap()
    }

    fn succeed(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Syncs, and returns the commands that changed something.
    fn sync(&self) -> String {
        self.succeed(&["-y", "update"]);
        self.read("log").trim_start_matches("update\n").to_string()
    }
}

#[test]
fn strict_removes_undeclared_baseline_packages_except_system_ones() {
    let sandbox = Sandbox::new("strict", "git 1 manual optional\nvim 1 manual optional\nudev 1 manual important\n");
    sandbox.config("git\n");

    let status = sandbox.succeed(&["status"]);
    assert!(status.contains("  ? udev\n  ? vim\n") && status.contains("No changes needed"), "{status}");

    sandbox.config("@strict\ngit\n");
    let status = sandbox.succeed(&["status"]);
    assert!(status.contains("  - vim\n") && status.contains("system needs them: udev\n"), "{status}");
    assert_eq!(sandbox.read("log"), "");
    assert_eq!(sandbox.sync(), "remove -y vim\n");
}

#[test]
fn dependencies_of_kept_packages_are_never_removed() {
    let sandbox = Sandbox::new("needed", "curl 1 manual optional\n");
    // Both were installed by hand later on, but curl needs one of them
    sandbox.packages("curl 1 manual optional\nlibcurl 1 manual optional\nvim 1 manual optional\n");
    fs::write(sandbox.root.join("depends"), "curl\n |Depends: libcurl\n  Depends: <virtual>\n    libz:i386\nlibcurl\n").unwrap();
    sandbox.config("curl\n");

    assert_eq!(sandbox.sync(), "mark auto libcurl\nremove -y vim\n");
}

#[test]
fn excluded_packages_are_removed_and_blocked() {
    let sandbox = Sandbox::new("excluded", "git 1 manual optional\nsnapd 1 auto optional\n");
    sandbox.config("git\n!snapd\n");

    assert_eq!(sandbox.sync(), "remove -y snapd\n");
    assert!(sandbox.read("etc/aptsync.pref").contains("Package: snapd\nPin: release *\nPin-Priority: -1\n"));

    sandbox.packages("git 1 manual optional\n");
    assert!(sandbox.succeed(&["status"]).contains("No changes needed"));
    sandbox.config("git\n");
    let output = sandbox.succeed(&["--dry-run", "update"]);
    assert!(output.contains("snapd will no longer be excluded"), "{output}");
}

#[test]
fn autoremove_only_runs_when_asked_and_spares_configured_packages() {
    let sandbox = Sandbox::new("autoremove", "git 1 manual optional\nlibused 1 auto optional\nlibold 1 auto optional\n");
    fs::write(sandbox.root.join("unused"), "Remv libold [1]\nRemv libused [1]\n").unwrap();
    sandbox.config("git\nlibused\n");
    assert_eq!(sandbox.sync(), "mark manual libused\n");

    fs::remove_file(sandbox.root.join("log")).unwrap();
    sandbox.config("git\nlibused\n@autoremove\n");
    let output = sandbox.succeed(&["--dry-run", "update"]);
    assert!(output.contains("(@autoremove):\n  - libold\n") && !output.contains("- libused"), "{output}");
    assert_eq!(sandbox.sync(), "mark manual libused\nautoremove -y\n");
}

#[test]
fn answers_are_set_before_the_package_is_installed() {
    let sandbox = Sandbox::new("debconf", "git 1 manual optional\n");
    sandbox.config("git\nfonts\n@debconf fonts fonts/eula select true\n@debconf git git/x boolean true\n");
    assert_eq!(sandbox.sync(), "debconf fonts fonts/eula select true\ninstall -y fonts\n");
}

#[test]
fn package_options_are_passed_to_apt() {
    let sandbox = Sandbox::new("options", "git 1 manual optional\nnginx 2 manual optional\n");
    sandbox.config("git from=backports\nnginx from=backports\ntexlive recommends=no\ncurl\n");
    assert_eq!(
        sandbox.sync(),
        "install -y --allow-downgrades curl git/backports\ninstall -y --no-install-recommends texlive\n"
    );
    assert!(sandbox.read("etc/aptsync.pref").contains("Package: git\nPin: release a=backports\nPin-Priority: 990\n"));
}

#[test]
fn the_lockfile_sets_versions_but_never_downgrades() {
    let sandbox = Sandbox::new("lock", "git 2 manual optional\nvim 2 manual optional\n");
    sandbox.config("git\nvim\ncurl\n");
    let output = sandbox.succeed(&["lock"]);
    assert!(output.contains("'curl' is not installed"), "{output}");
    let lock = sandbox.read("configuration.lock");
    assert!(lock.ends_with("\ngit=2\nvim=2\n"), "{lock}");

    // Another machine: git is behind, vim is ahead, curl is not there yet
    sandbox.packages("git 1 manual optional\nvim 3 manual optional\n");
    fs::write(sandbox.root.join("configuration.lock"), lock.clone() + "curl=5\n").unwrap();
    let output = sandbox.succeed(&["status"]);
    assert!(output.contains("  vim 3 (locked: 2)\n"), "{output}");
    assert_eq!(sandbox.sync(), "install -y --allow-downgrades curl=5 git=2\n");

    fs::write(sandbox.root.join("configuration.lock"), "@release other\ngit=9\n").unwrap();
    let output = sandbox.succeed(&["status"]);
    assert!(output.contains("it is for release 'other'") && !output.contains("~ git"), "{output}");
}

#[test]
fn locking_keeps_versions_of_other_machines() {
    let sandbox = Sandbox::new("lock_hosts", "git 1 manual optional\n");
    fs::write(sandbox.root.join("laptop.apt"), "tlp\n").unwrap();
    sandbox.config("git\n@import ./laptop.apt host=laptop\n");
    sandbox.succeed(&["--host", "server", "lock"]);
    let lock = sandbox.read("configuration.lock");
    fs::write(sandbox.root.join("configuration.lock"), lock + "tlp=4\n").unwrap();

    sandbox.succeed(&["--host", "server", "lock"]);
    assert!(sandbox.read("configuration.lock").ends_with("\ngit=1\ntlp=4\n"));
}

#[test]
fn contradictions_and_typos_are_rejected() {
    let sandbox = Sandbox::new("invalid", "git 1 manual optional\n");
    for (config, message) in [
        ("git\n!git\n", "both listed and excluded"),
        ("!git=1\n", "Invalid exclusion"),
        ("@stric\n", "Unknown directive"),
        ("@strict yes\n", "takes no options"),
        ("git=1.* from=backports\n", "both a version and 'from'"),
        ("git recommend=no\n", "Invalid option"),
        ("@debconf a a/b password x\n", "Passwords do not belong"),
        ("@debconf a a/b string x\n@debconf a a/b string y\n", "Conflicting @debconf"),
    ] {
        sandbox.config(config);
        let output = sandbox.run(&["status"]);
        assert!(!output.status.success(), "{config}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
    }
}
