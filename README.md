# aptsync

A simple, declarative package manager for APT systems (Debian/Ubuntu and derivatives) written in Rust. Manage manually installed packages using a straightforward configuration file.

## Motivation

Keeping track of manually installed packages across different machines or after a reinstall can be tedious. `aptsync` aims to simplify this by allowing you to define your desired set of manually installed packages in a plain text file (`configuration.apt`). It then works to ensure your system's manually installed packages match this definition.

## Features

*   **Declarative:** Define your desired packages in `configuration.apt`.
*   **Simple Configuration:** Uses a plain text file with one package per line and support for comments (`#`).
*   **Version Pinning:** Pin a package with `package=version`. Pins also hold during a plain `apt upgrade`.
*   **External Sources:** Declare third-party APT repositories and their signing keys with `@source`.
*   **Strict Mode:** Make the configuration describe the whole machine with `@strict`, and see what is missing from it with `aptsync status`.
*   **Exclusions:** Keep a package off the system with `!package`.
*   **Lockfile:** Record exact versions with `aptsync lock`, for the same versions on other machines.
*   **Per-machine Configuration:** Share one configuration between machines with `@import ./laptop.apt host=laptop`.
*   **Modular Configuration:** Supports importing other configuration files using `@import ./path/to/file.apt`.
*   **Baseline Aware:** On the first run, it records your existing manually installed packages as a baseline. These baseline packages won't be removed unless you explicitly add them to your `configuration.apt` and later remove them.
*   **Syncing:**
    *   Installs packages listed in the configuration that aren't currently installed.
    *   Removes packages that were manually installed *after* the initial baseline was established and are *not* listed in the configuration.
*   **Tracking:** Uses a local SQLite database (`~/.config/aptsync/packages.db`) to distinguish baseline packages from those actively managed by the configuration.
*   **Commands:** `init`, `update`, `status`, `lock`, `list`.
*   **Safety:** Includes `--dry-run` to preview changes and prompts for confirmation before modifying the system (can be skipped with `-y`/`--yes`).

## Installation

### Prerequisites

*   **Rust Toolchain:** Install via [rustup](https://rustup.rs/).
*   **APT Tools:** `apt-get` and `apt-mark` (standard on Debian/Ubuntu).
*   **Build Essentials:** You might need `build-essential` or equivalent C compiler tools for `rusqlite`.
    ```bash
    sudo apt install build-essential
    ```

### Building from Source

1.  **Clone the repository:**
    ```bash
    git clone https://github.com/0xKyran/AptSync.git
    cd AptSync
    ```
2.  **Build the release binary:**
    ```bash
    cargo build --release
    ```
3.  **Copy the binary to your PATH:**
    ```bash
    sudo cp target/release/aptsync /usr/local/bin/
    ```

## Usage

### 1. Initialize

Run this in the directory where you want to keep your main `configuration.apt` file.

```bash
aptsync init
```

This will:
*   Create a sample `configuration.apt` file in the current directory if it doesn't exist.
*   Ensure the database structure exists at `~/.config/aptsync/packages.db`.

#### Starting from an existing system

To fill `configuration.apt` with everything you installed manually, instead of starting with an empty one:

```bash
aptsync init --from-system
```

*   An existing `configuration.apt` is never overwritten.
*   Third-party sources are added as commented-out `@source` lines. They already work on this machine, but other machines need them.
*   Packages that no source offers, such as a downloaded `.deb`, are listed separately. Other machines cannot install those.
*   Listed packages are no longer protected as baseline packages after the first sync: if you remove one from the configuration later, `update` removes it from the system.

### 2. Configure

Edit the `configuration.apt` file and add the packages you want `aptsync` to manage, one per line.

```
# Any version
git

# Exact version, as shown by `apt-cache policy <package>` (including the epoch, if any)
curl=8.5.0-2ubuntu10

# Any version starting with 1.24.
nginx=1.24.*

@import ./desktop.apt
```

#### Version pinning

*   The wildcard `*` is only allowed at the end of a version.
*   If the installed version does not satisfy the pin, `update` upgrades **or downgrades** the package. The change is listed before the confirmation prompt.
*   Pins are written to `/etc/apt/preferences.d/aptsync.pref`, so `apt upgrade` respects them too. The file is regenerated from your configuration, so do not edit it by hand.
*   To unpin, remove the `=version` part and run `update`. The package stays at its version until your next `apt upgrade`.
*   The version must be available from your configured APT repositories. If it is not, `apt-get install` fails and the previous pins are kept.
*   Dependencies are not pinned automatically. If a package needs an exact version of another one (for example `curl` and `libcurl4t64`), pin both, otherwise `apt-get` may report unmet dependencies.
*   If a package is listed both with and without a version (for example through an `@import`), the pin wins. Two different versions for the same package are an error.


#### Package options

```
# Do not install the recommended packages along with it
texlive recommends=no

# Take it from another release that is in your sources
nginx from=noble-backports
```

*   `recommends=yes|no` overrides apt's default. It only matters when the package is installed or changes version.
*   `from=<release>` uses the release name as it appears in your sources. A release includes its updates, so `noble` also covers `noble-updates` and `noble-security`. It cannot be combined with a version.
*   Removing `from=` leaves the package at its current version.

#### Exclusions

```
!snapd
```

An excluded package is removed if it is installed, even as a dependency, and apt is told never to install it. Packages that depend on it go too, which `update` shows before you confirm. A package cannot be both listed and excluded, also not through an `@import`.

#### Strict mode and cleanup

```
@strict
@autoremove
```

*   By default, packages that were there before `aptsync` stay, even if they are not in the configuration. `aptsync status` lists them.
*   `@strict` removes those as well, so the configuration describes everything you installed. Start from `aptsync init --from-system`, and check `sudo aptsync --dry-run update` before the first sync.
*   `@strict` never removes undeclared packages the system needs: essential and important packages, the kernel and the bootloader. It lists them instead.
*   Undeclared packages that a kept package depends on are never removed. `update` marks them as automatically installed instead.
*   `@autoremove` also removes dependencies that nothing needs any more. Be careful when you remove a metapackage such as `ubuntu-desktop`: everything it pulled in may then count as unused.

#### Answers to installation questions

```
@debconf ttf-mscorefonts-installer msttcorefonts/accepted-mscorefonts-eula select true
ttf-mscorefonts-installer
```

*   The format is `@debconf <package> <question> <boolean|select|multiselect|string> <value>`. After installing a package once, `sudo debconf-show <package>` lists its questions.
*   Answers are only used while the package is not installed yet. Use `sudo dpkg-reconfigure <package>` to change them later.
*   Passwords are not supported, because the configuration is a plain text file.

#### External sources

```
@source <name> <url> <suite> [component...] key=<https URL or path> [arch=<arch,...>]
```

For example, to install Docker from its own repository:

```
@source docker https://download.docker.com/linux/ubuntu {codename} stable key=https://download.docker.com/linux/ubuntu/gpg arch=amd64
docker-ce
```

*   Packages from a source run as root when they are installed. Only add sources you trust.
*   A signing key is required. It can be an `https://` URL or a local file, relative to the configuration file. It is only trusted for its own source.
*   A key from a URL is downloaded once, when the source is added or its line changes. If the repository changes its key, delete `/etc/apt/keyrings/aptsync-<name>.*` and run `update` to download it again.
*   `{codename}` is replaced by the codename of the current release, such as `noble`. On Ubuntu derivatives it is the Ubuntu codename.
*   For a repository without components, use a suite ending in `/`, such as `./`.
*   Sources are written to `/etc/apt/sources.list.d/aptsync-<name>.sources`. Files starting with `aptsync-` there are managed by `aptsync`, so do not edit them by hand.
*   If `apt-get update` reports any error after a source is added or changed, such as a wrong key or suite, the source changes are undone and no packages are touched.
*   Removing the `@source` line removes the source and its key. Packages installed from it stay, unless you remove those from the configuration too.
*   If you already added the same repository by hand, remove that entry first. APT refuses the same repository with two different keys.

#### Per-machine configuration

Add `host=` to an `@import` to use that file only on the named machines. Everything else is shared.

```
git
@import ./laptop.apt host=laptop
@import ./gaming.apt host=desktop,workstation
```

*   The name is the host name without its domain (`hostname -s`), and upper or lower case does not matter.
*   Imports for other machines count as not configured, so renaming a machine can remove packages. `update` warns if there are `host=` imports but none for this machine.
*   Use `--host <name>` to use the imports of another machine, for example `sudo aptsync --dry-run --host laptop update`.

### 3. First Update (Establish Baseline)

Run the update command with `sudo`. The *very first time* you run this, it will populate the database with your system's current manually installed packages as the baseline.

```bash
sudo aptsync update
```

It will print a message indicating the baseline has been established and ask you to run the command again to perform the actual sync against your configuration file.

### 4. Subsequent Updates (Sync)

Run `update` with `sudo` anytime you want to synchronize your system with your `configuration.apt`.

```bash
sudo aptsync update
```

This will:
*   Read `configuration.apt`.
*   Check current manually installed packages (`apt-mark showmanual`).
*   Check the database (`~/.config/aptsync/packages.db`).
*   Propose installing packages from the config that are missing.
*   Propose removing packages that are manually installed, *not* in the config, and *not* part of the initial baseline.
*   Simulate the changes with `apt-get -s`, and show what apt would do beyond your configuration: extra dependencies, upgrades, and removals of packages that depend on a removed one. The simulation uses the package lists from the last `apt-get update`, and does not know packages from sources that are still being added.
*   Prompt for confirmation (unless `-y` is used).
*   Add, change or remove the sources declared with `@source`.
*   Write version pins to `/etc/apt/preferences.d/aptsync.pref`.
*   Execute `apt-get install` and `apt-get remove` for the packages that differ. Installed packages that already match your configuration are not upgraded, use `apt upgrade` for that.
*   Update the database to mark configured packages as managed.

### 5. Check the Status

```bash
aptsync status
```

This shows how the system differs from the configuration, including undeclared packages, without changing anything. It does not need `sudo`.

### 6. Lock Versions

```bash
aptsync lock
```

This writes the installed version of every configured package to `configuration.lock`. Keep it next to `configuration.apt`, for example in the same Git repository. On other machines, `update` then installs those versions and upgrades older ones to them.

*   To move to newer versions, run `sudo apt upgrade` and then `aptsync lock`.
*   A package that is newer than its locked version is reported, but never downgraded, because that could undo a security update.
*   Only the configured packages are locked, not their dependencies.
*   A lockfile only applies to the release it was made on.
*   Repositories drop old versions, and Ubuntu's update pockets do so quickly. If a locked version is gone, installing it fails. Lock again on an up-to-date machine, or remove that line.

### 7. List Managed Packages

To see which packages `aptsync` considers actively managed (i.e., were present in the config during the last successful sync):

```bash
aptsync list
```

For more details, including the date they were added/marked as managed:

```bash
aptsync list --detailed
```

### Options

*   `--help`: Show help information.
*   `--dry-run`: Show the changes that *would* be made, including what `apt-get` would do according to its own simulation, without changing the system or the database. Exits with an error if apt cannot make the changes. Before a baseline exists, it only reports how many packages would be recorded.
*   `--host <name>`: Use the `host=` imports of this machine instead of the current one.
*   `-y`, `--yes`: Skip the confirmation prompt before installing/removing packages. Use with caution!

## How it Works (Simplified)

1.  **`init`**: Creates `configuration.apt` and the database schema.
2.  **First `update`**: Runs `apt-mark showmanual`, stores these packages in the DB marked as "baseline" (`installed_by_aptsync=false`), then exits.
3.  **Subsequent `update`**:
    *   Gets desired packages from `configuration.apt`.
    *   Gets current manual packages from `apt-mark showmanual`.
    *   Gets package status (baseline/managed) from the DB.
    *   **Installs**: Any package in the config that is not installed, or whose version does not match its pin. Packages that are only installed as a dependency are marked as manually installed.
    *   **Removes**: Any package found by `apt-mark showmanual` that is **NOT** in the config **AND** is **NOT** marked as "baseline" in the DB.
    *   **Updates DB**: Marks all packages from the config as "managed" (`installed_by_aptsync=true`) and removes entries for packages that were removed from the system.
