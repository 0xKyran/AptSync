//! Version pinning, with the apt tools replaced by stubs on PATH.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// A system with a baseline where git and nginx 1.26.0-1 are installed.
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        let sandbox = Self { root };
        let root = sandbox.root.display();
        sandbox.stub("id", "echo 0");
        sandbox.stub("apt-mark", "printf 'git\\nnginx\\n'");
        sandbox.stub("apt-config", &format!("echo \"DIR='{root}/prefs/'\""));
        sandbox.stub("dpkg-query", "echo 'installed 1.26.0-1'");
        sandbox.stub("apt-get", &format!("[ \"$1\" = -s ] || echo \"$@\" >> '{root}/apt.log'"));
        assert!(sandbox.run(&["update"]).status.success());
        sandbox
    }

    fn stub(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn config(&self, content: &str) {
        fs::write(self.root.join("configuration.apt"), content).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_aptsync"))
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("PATH", self.root.join("bin"))
            .env_remove("SUDO_USER")
            .output()
            .unwrap()
    }

    fn sync(&self) -> String {
        let output = self.run(&["-y", "update"]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn pins(&self) -> Option<String> {
        fs::read_to_string(self.root.join("prefs/aptsync.pref")).ok()
    }

    fn apt_log(&self) -> String {
        fs::read_to_string(self.root.join("apt.log")).unwrap_or_default()
    }
}

#[test]
fn pin_changes_version_and_is_idempotent() {
    let sandbox = Sandbox::new("pin_changes_version");
    sandbox.config("git\nnginx=1.24.*\n");

    let stdout = sandbox.sync();

    assert!(stdout.contains("~ nginx 1.26.0-1 -> 1.24.*"), "{stdout}");
    assert!(!stdout.contains("- nginx"), "{stdout}");
    assert_eq!(
        sandbox.apt_log(),
        "update\ninstall -y --allow-downgrades git nginx=1.24.*\n"
    );
    assert!(sandbox
        .pins()
        .unwrap()
        .contains("Package: nginx\nPin: version 1.24.*\nPin-Priority: 1001\n"));

    sandbox.stub("dpkg-query", "echo 'installed 1.24.0-2'");
    assert!(sandbox.sync().contains("No changes needed"));
}

#[test]
fn removing_the_version_removes_the_pin() {
    let sandbox = Sandbox::new("removing_the_version");
    sandbox.config("nginx=1.26.0-1\n");
    sandbox.sync();
    assert!(sandbox.pins().is_some());

    sandbox.config("nginx\n");
    let stdout = sandbox.sync();

    assert!(stdout.contains("nginx will no longer be pinned"), "{stdout}");
    assert_eq!(sandbox.pins(), None);
}

#[test]
fn dry_run_shows_but_does_not_apply_pins() {
    let sandbox = Sandbox::new("dry_run_pins");
    sandbox.config("nginx=1.24.*\n");

    let output = sandbox.run(&["--dry-run", "update"]);

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("~ nginx"));
    assert_eq!(sandbox.pins(), None);
    assert_eq!(sandbox.apt_log(), "");
}

#[test]
fn failed_install_restores_previous_pins() {
    let sandbox = Sandbox::new("failed_install");
    sandbox.config("nginx=1.26.0-1\n");
    sandbox.sync();
    let before = sandbox.pins();

    sandbox.stub("apt-get", "[ \"$1\" = update ]");
    sandbox.config("nginx=9.9\n");

    assert!(!sandbox.run(&["-y", "update"]).status.success());
    assert_eq!(sandbox.pins(), before);
}

#[test]
fn a_pin_wins_over_an_unpinned_import() {
    let sandbox = Sandbox::new("pin_wins");
    fs::write(sandbox.root.join("base.apt"), "nginx\n").unwrap();
    sandbox.config("nginx=1.24.*\n@import ./base.apt\n");
    sandbox.sync();
    assert!(sandbox.pins().unwrap().contains("version 1.24.*"));
}

#[test]
fn bad_or_conflicting_pins_are_rejected() {
    let sandbox = Sandbox::new("bad_pins");
    for (config, message) in [
        ("nginx=\n", "Invalid version pin"),
        ("=1.0\n", "Invalid version pin"),
        ("nginx=1.*.2\n", "Invalid version pin"),
        ("nginx=1.24.*\nnginx=1.26.*\n", "Conflicting versions"),
    ] {
        sandbox.config(config);
        let output = sandbox.run(&["-y", "update"]);
        assert!(!output.status.success(), "{config}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
    }
    assert_eq!(sandbox.apt_log(), "");
}
