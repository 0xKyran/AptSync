//! `init --from-system`, with the apt tools replaced by stubs on PATH.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn sandbox(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("bin")).unwrap();
    for (name, body) in [
        ("apt-mark", "printf 'vim\\ngit\\nlocal-deb\\n'"),
        ("apt-cache", "printf ' git | 1.0 | http://x y Packages\\n vim | 2.0 | http://x y Packages\\n'"),
        ("apt-get", "echo 'Docker|https://download.docker.com/linux|noble|stable|/etc/k.asc'"),
    ] {
        let path = root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    root
}

fn run(root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aptsync"))
        .args(["init", "--from-system"])
        .current_dir(root)
        .env("HOME", root)
        .env("PATH", root.join("bin"))
        .env_remove("SUDO_USER")
        .output()
        .unwrap()
}

#[test]
fn writes_the_installed_packages() {
    let root = sandbox("from_system");

    let output = run(&root);

    assert!(output.status.success(), "{output:?}");
    let config = fs::read_to_string(root.join("configuration.apt")).unwrap();
    assert!(config.contains("\ngit\nvim\n"), "{config}");
    assert!(config.contains("apt cannot install them.\nlocal-deb\n"), "{config}");
    assert!(
        config.contains("\n# @source download-docker-com https://download.docker.com/linux noble stable key=/etc/k.asc\n"),
        "{config}"
    );
}

#[test]
fn never_overwrites_a_configuration() {
    let root = sandbox("from_system_existing");
    fs::write(root.join("configuration.apt"), "mine\n").unwrap();

    assert!(!run(&root).status.success());

    assert_eq!(fs::read_to_string(root.join("configuration.apt")).unwrap(), "mine\n");
}
