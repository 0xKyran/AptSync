//! The apt simulation shown before a sync, with the apt tools replaced by stubs.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// A system with a baseline of git, where vim was installed later. `simulation` is the
    /// shell code run for `apt-get -s`; any other apt-get call is logged.
    fn new(name: &str, simulation: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("tmp")).unwrap();
        let sandbox = Self { root };
        let root = sandbox.root.display();
        sandbox.stub("id", "echo 0");
        sandbox.stub("apt-mark", "echo git");
        sandbox.stub("apt-config", &format!("echo \"DIR='{root}/etc/'\""));
        sandbox.stub("dpkg-query", "case $3 in git|vim) echo 'installed 1.0';; *) exit 1;; esac");
        sandbox.stub("apt-cache", "echo git");
        sandbox.stub(
            "apt-get",
            &format!("if [ \"$1\" = -s ]; then\n{simulation}\nelse echo \"$@\" >> '{root}/apt.log'; fi"),
        );
        assert!(sandbox.run(&["update"]).status.success());
        sandbox.stub("apt-mark", "printf 'git\\nvim\\n'");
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
            .env("TMPDIR", self.root.join("tmp"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.root.join("bin").display()))
            .env_remove("SUDO_USER")
            .output()
            .unwrap()
    }
}

#[test]
fn shows_only_changes_that_were_not_listed_yet() {
    let sandbox = Sandbox::new(
        "preview_extra",
        "case \"$*\" in
         *install*) echo 'Inst libnginx (2.0 X [all])'; echo 'Inst nginx (1.0 X [all])'; echo 'Inst libc6 [2.1] (2.2 X [amd64])';;
         *remove*) echo 'Remv git [1.0]'; echo 'Remv vim [1.0]';;
         esac",
    );
    sandbox.config("git\nnginx\n");

    let output = sandbox.run(&["--dry-run", "update"]);

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let extra = stdout.split_once("Apt would also").unwrap().1;
    assert!(extra.contains("  + libnginx 2.0\n"), "{extra}");
    assert!(extra.contains("  ~ libc6 2.1 -> 2.2\n"), "{extra}");
    assert!(extra.contains("  - git (WARNING"), "{extra}");
    assert!(!extra.contains(" nginx") && !extra.contains("vim"), "{extra}");
    assert!(!sandbox.root.join("apt.log").exists());
}

#[test]
fn impossible_changes_fail_the_dry_run() {
    let sandbox = Sandbox::new("preview_impossible", "echo 'E: Unable to locate package nope' >&2; exit 100");
    sandbox.config("git\nvim\nnope\n");

    let output = sandbox.run(&["--dry-run", "update"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("  E: Unable to locate package nope"));

    // A new source may well provide the package, so that is not an error
    sandbox.config("git\nvim\nnope\n@source a https://example.com ./ key=a.asc\n");
    let output = sandbox.run(&["--dry-run", "update"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Packages from new sources are unknown"));
}

#[test]
fn simulates_with_the_new_pins_next_to_existing_preferences() {
    let sandbox = Sandbox::new(
        "preview_pins",
        "dir=${3#*=}; echo \"Inst seen-$(cat \"$dir\"/* | tr -c 'a-z0-9.' '-') (1 X)\"",
    );
    fs::create_dir(sandbox.root.join("etc")).unwrap();
    fs::write(sandbox.root.join("etc/mine.pref"), "mine").unwrap();
    fs::write(sandbox.root.join("etc/aptsync.pref"), "outdated").unwrap();
    sandbox.config("git=9.9\nvim\n");

    let output = sandbox.run(&["--dry-run", "update"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("9.9") && stdout.contains("mine"), "{stdout}");
    assert!(!stdout.contains("outdated"), "{stdout}");
    assert_eq!(fs::read_dir(sandbox.root.join("tmp")).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(sandbox.root.join("etc/aptsync.pref")).unwrap(), "outdated");
}
