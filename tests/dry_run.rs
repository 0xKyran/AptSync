//! `--dry-run update` must never write to disk, including on the first run.
//!
//! `id`, `apt-mark` and `apt-get` are replaced with stubs on PATH, so this needs
//! neither root nor a Debian system.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&root);
        let sandbox = Self { root };
        fs::create_dir_all(sandbox.home()).unwrap();
        fs::create_dir_all(sandbox.root.join("bin")).unwrap();
        sandbox.stub("id", "echo 0");
        sandbox.stub("apt-mark", "printf 'git\\nvim\\n'");
        sandbox.stub("apt-get", "echo 'apt-get must not run' >&2; exit 1");
        sandbox
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn data_dir(&self) -> PathBuf {
        self.home().join(".config/aptsync")
    }

    fn stub(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_aptsync"))
            .args(args)
            .current_dir(self.home())
            .env("HOME", self.home())
            .env("PATH", self.root.join("bin"))
            .env_remove("SUDO_USER")
            .output()
            .unwrap()
    }
}

#[test]
fn first_dry_run_creates_nothing() {
    let sandbox = Sandbox::new("first_dry_run_creates_nothing");

    let output = sandbox.run(&["--dry-run", "update"]);

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("2 manually installed packages"), "{stdout}");
    assert!(!sandbox.data_dir().exists());
}

#[test]
fn dry_run_leaves_an_empty_database_empty() {
    let sandbox = Sandbox::new("dry_run_leaves_an_empty_database_empty");
    assert!(sandbox.run(&["init"]).status.success());
    let db = sandbox.data_dir().join("packages.db");
    let before = fs::read(&db).unwrap();

    let output = sandbox.run(&["--dry-run", "update"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(before, fs::read(&db).unwrap());
}

#[test]
fn a_real_first_run_still_records_the_baseline() {
    let sandbox = Sandbox::new("a_real_first_run_still_records_the_baseline");

    let output = sandbox.run(&["update"]);

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Added 2 baseline packages"), "{stdout}");
    assert!(sandbox.data_dir().join("packages.db").exists());
}
