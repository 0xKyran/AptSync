//! `@host` blocks, with the apt tools replaced by stubs on PATH.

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
        fs::create_dir_all(root.join("bin")).unwrap();
        for (name, body) in [
            ("id", "echo 0".to_string()),
            ("apt-mark", "echo git".to_string()),
            ("apt-config", format!("echo \"DIR='{}/etc/'\"", root.display())),
            ("dpkg-query", "exit 1".to_string()),
            ("apt-get", "exit 0".to_string()),
        ] {
            let path = root.join("bin").join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let sandbox = Self { root };
        assert!(sandbox.run(&["update"]).status.success());
        sandbox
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

    fn preview(&self, host: &str) -> String {
        let output = self.run(&["--dry-run", "--host", host, "update"]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

#[test]
fn only_blocks_for_this_host_apply() {
    let sandbox = Sandbox::new("hosts_apply");
    fs::write(sandbox.root.join("games.apt"), "@host desktop\nsteam\n@end\nlutris\n").unwrap();
    sandbox.config(
        "git\n@host laptop\ntlp\n@import ./missing.apt\n@end\n\
         @host Desktop workstation\n@import ./games.apt\n@end\ncurl\n",
    );

    let desktop = sandbox.preview("desktop");
    for package in ["steam", "lutris", "curl"] {
        assert!(desktop.contains(&format!("  + {package}\n")), "{desktop}");
    }
    assert!(!desktop.contains("tlp") && !desktop.contains("Warning"), "{desktop}");

    let workstation = sandbox.preview("WORKSTATION");
    assert!(workstation.contains("  + lutris\n") && !workstation.contains("steam"), "{workstation}");

    let server = sandbox.preview("server");
    assert!(server.contains("no @host block applies to this machine ('server')"), "{server}");
    assert!(server.contains("  + curl\n") && !server.contains("lutris"), "{server}");
}

#[test]
fn uses_the_name_of_this_machine_by_default() {
    let sandbox = Sandbox::new("hosts_default");
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    let hostname = hostname.trim().split('.').next().unwrap();
    sandbox.config(&format!("git\n@host {hostname}\ntlp\n@end\n"));

    let output = sandbox.run(&["--dry-run", "update"]);

    assert!(String::from_utf8_lossy(&output.stdout).contains("  + tlp\n"), "{output:?}");
}

#[test]
fn malformed_blocks_are_rejected() {
    let sandbox = Sandbox::new("hosts_malformed");
    for (config, message) in [
        ("@host\ngit\n@end\n", "Invalid @host"),
        ("@host a\ngit\n", "@host block without @end in configuration.apt:1"),
        ("git\n@end\n", "Unexpected @end"),
        ("@host a\n@host b\n@end\n@end\n", "cannot be nested"),
    ] {
        sandbox.config(config);
        let output = sandbox.run(&["--dry-run", "--host", "x", "update"]);
        assert!(!output.status.success(), "{config}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
    }
}
