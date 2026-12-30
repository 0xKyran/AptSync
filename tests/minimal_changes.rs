//! A sync only touches packages that differ from the configuration.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

#[test]
fn packages_that_already_match_are_left_alone() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("minimal_changes");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("bin")).unwrap();
    let dir = root.display();
    // git and nginx were installed manually, libfoo came along as a dependency
    for (name, body) in [
        ("id", "echo 0".to_string()),
        (
            "apt-mark",
            format!("if [ $1 = showmanual ]; then printf 'git\\nnginx\\n'; else echo \"mark $@\" >> '{dir}/log'; fi"),
        ),
        ("apt-config", format!("echo \"DIR='{dir}/etc/'\"")),
        ("dpkg-query", "case $3 in curl) exit 1;; *) echo 'installed 1.0';; esac".to_string()),
        ("apt-get", format!("[ \"$1\" = -s ] || echo \"$@\" >> '{dir}/log'")),
    ] {
        let path = root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let sync = || {
        let output = Command::new(env!("CARGO_BIN_EXE_aptsync"))
            .args(["-y", "update"])
            .current_dir(&root)
            .env("HOME", &root)
            .env("PATH", root.join("bin"))
            .env_remove("SUDO_USER")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    sync(); // Records the baseline

    fs::write(root.join("configuration.apt"), "git\nnginx=1.*\nlibfoo\ncurl\n").unwrap();
    sync();

    assert_eq!(
        fs::read_to_string(root.join("log")).unwrap(),
        "update\ninstall -y curl\nmark manual libfoo\n"
    );
}
