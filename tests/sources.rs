//! External sources, with the apt tools replaced by stubs.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const KEY: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n";
const DOCKER: &str =
    "@source docker https://example.com/linux noble stable key=https://example.com/gpg\n";

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// A system with a baseline where git is installed.
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["bin", "etc/sources", "lib/methods"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let sandbox = Self { root };
        let root = sandbox.root.display();
        sandbox.stub("bin/id", "echo 0");
        sandbox.stub("bin/apt-mark", "echo git");
        sandbox.stub(
            "bin/apt-config",
            &format!(
                "case $3 in *sourceparts/d) d=etc/sources;; *methods/d) d=lib/methods;; *) d=etc;; esac
                 echo \"DIR='{root}/$d/'\""
            ),
        );
        sandbox.stub("bin/apt-get", &format!("[ \"$1\" = -s ] || echo \"$@\" >> '{root}/apt.log'"));
        sandbox.stub("lib/apt-helper", &format!("echo '{}' > \"$3\"", KEY.trim_end()));
        assert!(sandbox.run(&["update"]).status.success());
        sandbox
    }

    fn stub(&self, path: &str, body: &str) {
        let path = self.root.join(path);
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

    fn sync_fails(&self) -> String {
        let output = self.run(&["-y", "update"]);
        assert!(!output.status.success(), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.join(path)).ok()
    }

    /// Names of all source and key files.
    fn files(&self) -> Vec<String> {
        let mut files: Vec<String> = ["etc/sources", "etc/keyrings"]
            .iter()
            .filter_map(|dir| fs::read_dir(self.root.join(dir)).ok())
            .flatten()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        files
    }
}

#[test]
fn adds_keeps_and_removes_a_source() {
    let sandbox = Sandbox::new("source_lifecycle");
    fs::write(sandbox.root.join("etc/sources/other.sources"), "mine").unwrap();
    sandbox.config(&format!("{DOCKER}git\n"));

    let stdout = sandbox.sync();
    assert!(stdout.contains("+ docker: https://example.com/linux noble stable"), "{stdout}");
    assert_eq!(sandbox.read("etc/keyrings/aptsync-docker.asc").unwrap(), KEY);
    let source = sandbox.read("etc/sources/aptsync-docker.sources").unwrap();
    assert!(source.contains("/etc/keyrings/aptsync-docker.asc\n"), "{source}");

    // The key is not downloaded again while nothing changes
    sandbox.stub("lib/apt-helper", "exit 1");
    assert!(sandbox.sync().contains("No changes needed"));

    sandbox.config("git\n");
    let stdout = sandbox.sync();
    assert!(stdout.contains("  - docker"), "{stdout}");
    assert_eq!(sandbox.files(), ["other.sources"]);
}

#[test]
fn dry_run_changes_nothing() {
    let sandbox = Sandbox::new("source_dry_run");
    sandbox.config(DOCKER);

    let output = sandbox.run(&["--dry-run", "update"]);

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("+ docker"));
    assert!(sandbox.files().is_empty());
    assert_eq!(sandbox.read("apt.log"), None);
}

#[test]
fn failed_apt_update_undoes_the_sources() {
    let sandbox = Sandbox::new("source_failed_update");
    sandbox.config(DOCKER);
    sandbox.sync();
    let before = sandbox.read("etc/sources/aptsync-docker.sources");

    sandbox.stub("bin/apt-get", "[ \"$1\" != update ]");
    sandbox.config(&format!(
        "{}@source new https://example.com ./ key=https://example.com/gpg\n",
        DOCKER.replace("noble", "nope")
    ));

    assert!(sandbox.sync_fails().contains("source changes were undone"));
    assert_eq!(sandbox.files(), ["aptsync-docker.asc", "aptsync-docker.sources"]);
    assert_eq!(sandbox.read("etc/sources/aptsync-docker.sources"), before);
}

#[test]
fn a_source_can_be_removed_while_apt_update_fails() {
    let sandbox = Sandbox::new("source_remove_broken");
    sandbox.config(&format!("{DOCKER}git\n"));
    sandbox.sync();
    let log = sandbox.read("apt.log").unwrap();
    assert!(log.starts_with("update -o APT::Update::Error-Mode=any\n"), "{log}");

    sandbox.stub("bin/apt-get", "[ \"$1\" != update ]");
    sandbox.config("git\n");
    sandbox.sync();
    assert!(sandbox.files().is_empty());
}

#[test]
fn bad_keys_leave_nothing_behind() {
    let sandbox = Sandbox::new("source_bad_key");
    sandbox.config(DOCKER);

    sandbox.stub("lib/apt-helper", "exit 100");
    assert!(sandbox.sync_fails().contains("Could not download the key"));

    sandbox.stub("lib/apt-helper", "echo '<html>' > \"$3\"");
    assert!(sandbox.sync_fails().contains("not an OpenPGP public key"));

    assert!(sandbox.files().is_empty());
}

#[test]
fn a_changed_local_key_is_installed() {
    let sandbox = Sandbox::new("source_local_key");
    fs::create_dir(sandbox.root.join("extra")).unwrap();
    fs::write(sandbox.root.join("extra/key.asc"), KEY).unwrap();
    fs::write(
        sandbox.root.join("extra/a.apt"),
        "@source a https://example.com ./ key=key.asc\n",
    )
    .unwrap();
    sandbox.config("@import ./extra/a.apt\n");
    sandbox.sync();
    assert!(sandbox.sync().contains("No changes needed"));

    // Replaced by a binary key, which needs another extension
    fs::write(sandbox.root.join("extra/key.asc"), [0x99, 1, 2]).unwrap();
    sandbox.sync();
    assert_eq!(sandbox.files(), ["aptsync-a.gpg", "aptsync-a.sources"]);
}

#[test]
fn a_name_cannot_be_reused_for_another_source() {
    let sandbox = Sandbox::new("source_conflict");
    sandbox.config(&format!("{DOCKER}{DOCKER}"));
    sandbox.sync();
    sandbox.config(&format!("{DOCKER}{}", DOCKER.replace("noble", "jammy")));
    assert!(sandbox.sync_fails().contains("already defined differently"));
}
