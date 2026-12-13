# Install Kwil

## Downloads

Every GitHub Release (https://github.com/rennerdo30/kwil/releases) offers:

| Platform | For people | Bare binaries (used by CLI/bare updater) |
| --- | --- | --- |
| Windows x64 / ARM64 | `kwil-<version>-windows-<arch>-setup.exe`, `kwil-<version>-windows-<arch>.zip` | `kwil-<target>.exe`, `kwil-<target>.com` |
| macOS Apple silicon / Intel | `kwil-<version>-macos-<arch>.dmg`, `kwil-<version>-macos-<arch>.pkg`, `kwil-<version>-macos-<arch>.zip` (`Kwil.app`), `kwil-<version>-macos-<arch>.tar.gz` | `kwil-<target>` |
| Linux x64 / ARM64 | `kwil-<version>-linux-<arch>.tar.gz`, `kwil-<version>-linux-<arch>.zip` | `kwil-<target>` |

Each archive and the installer contain `LICENSE.txt` and
`THIRD-PARTY-NOTICES.txt` (the licenses of all bundled Rust crates and syntax
grammars; the same text is on the About page). `SHA256SUMS` covers every file.
Builds are not signed yet: Windows SmartScreen and macOS Gatekeeper warn on
first start. Checksums detect damaged downloads; they do not authenticate the
publisher.

## Windows setup

Run `kwil-<version>-windows-<arch>-setup.exe` as your normal user; it needs no
administrator rights. It installs `kwil.exe` and `kwil.com` to
`%LOCALAPPDATA%\Programs\Kwil`, adds a Start menu shortcut and an Installed
apps entry. The setup itself does not change your PATH or default apps. Kwil
offers two optional, per-user steps instead, on its first-run page and later in
Settings > Files and file types: "Open with" file-type registration, and "Use
Kwil from the command line and Win+R" (see [Command line](#command-line-windows)).
Nothing is written unless you choose it.

Kwil updates itself in place (see [Updates](UPDATES.md)) and keeps the version
in Installed apps current. Close Kwil before installing over an existing copy;
the setup asks if it is still running.

Uninstall through Settings > Apps > Installed apps. The uninstaller first
removes Kwil's "Open with" entries, its Win+R entry and its folder from your
user PATH (`kwil --unregister-file-types`; the file-type part is the same as
"Remove all" on the file-types page), then the installed files, shortcut and
entry. Settings and recovery data in `%APPDATA%\kwil` stay, including
`settings.toml` and `workspace/session.kws`. Unknown files you put in the
installation folder also stay. Silent use:
`setup.exe /S`, `uninstall.exe /S`; `/D=<folder>` (last argument) picks
another folder.

The installer script is `installer/kwil.nsi`; `scripts/package-windows.ps1`
builds the setup and zip using the shared renner.dev template (provenance and
Kwil compatibility hooks in `installer/shared/README.md`). Installer-check CI
installs the checksum-verified published beta.7 setup, writes settings and a
session, upgrades to the candidate, checks the version, then uninstalls. It
compares settings/session/recovery bytes after upgrade and uninstall and checks
that program files, the shortcut and Installed apps entry are removed. It also
retains a native welcome-page capture. Release CI runs the current-setup
install/uninstall smoke with the same data-preservation checks. These checks
run only on disposable GitHub-hosted Windows runners; they never run a setup
on the developer's PC. ARM64 lifecycle execution remains unverified.

## macOS app bundle (DMG, PKG, ZIP)

- **Disk image (recommended):** open `kwil-<version>-macos-arm64.dmg` (Apple silicon) or `kwil-<version>-macos-x64.dmg` (Intel) and drag `Kwil.app` to `Applications` (or `~/Applications`).
- **Installer package:** run `kwil-<version>-macos-<arch>.pkg` to install `Kwil.app` into `/Applications` or `~/Applications`.
- **App zip:** unpack `kwil-<version>-macos-<arch>.zip` (`ditto -x -k` or Finder) to obtain `Kwil.app`.
- **In-app updates:** a `Kwil.app` installed in `/Applications` or `~/Applications` updates itself from `kwil-<version>-macos-<arch>.zip` after checking `SHA256SUMS`, `CFBundleIdentifier` (`dev.renner.kwil`), and `codesign --verify --strict --deep`, then atomically swaps the bundle after Kwil exits (with rollback on error). Copies run from Downloads or a mounted DMG ask to be moved into `Applications`.
- **Uninstall:** move `Kwil.app` to the Trash. Your settings and recovery data stay.

## Portable (zip, tar.gz)

Extract into a writable folder. On Windows keep `kwil.exe` and `kwil.com`
together; run `kwil.exe` for the GUI or `kwil.com --tui` in a terminal. On
macOS and Linux run `kwil`. Portable copies update themselves too; put a
`kwil.no-update` file next to the executable to turn that off.

## Published-release download scripts

The download commands below become usable after these scripts reach `main` and the owner
publishes a stable GitHub Release containing the platform binaries and
`SHA256SUMS`. Draft releases are deliberately unavailable to the installer.

Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/rennerdo30/kwil/main/scripts/install.ps1 | iex
```

Linux/macOS (requires curl and Python 3.8+):

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/rennerdo30/kwil/main/scripts/install.sh | sh
```

For review before execution, download the script instead of piping it into a
shell. Both scripts accept `vX.Y.Z` as their first argument to pin a version.
They download only published stable releases, select the native CPU architecture,
and check exact SHA-256 entries before publishing any executable. Checksums from
the same HTTPS release detect damaged downloads; they are not an independent
publisher signature.

Windows installs the complete `kwil.exe`/`kwil.com` pair under
`%LOCALAPPDATA%/Programs/Kwil/vX.Y.Z`. It adds that directory to the current
PowerShell process's PATH only and prints the executable path for later use.
No persistent environment, shell profile, administrator settings or file
associations are changed. Run the printed path, or run `kwil.com
--register-command-line` from that folder to put it on your user PATH (see
[Command line](#command-line-windows)). The first-run UI separately offers
file-type registration and the command-line choice.

Linux/macOS install under `~/.local/share/kwil/vX.Y.Z` with a
`~/.local/bin/kwil` symlink. Add `~/.local/bin` manually if it is not already on
your PATH. Existing launchers/version directories are refused, never replaced.
These scripts perform fresh installations, not in-place updates. Windows can
retain multiple version directories; Unix existing launchers require explicit
user-managed removal or the existing installation's update mechanism.

To uninstall a script installation, remove its version directory and the Unix
symlink, if present. Keep your settings/recovery data. Unregister any file types
through Settings before removing the executable if you enabled them.

## Command line (Windows)

"Use Kwil from the command line and Win+R" makes `kwil` work in a new terminal
and in Win+R (Start > Run) without typing a path. It is per user, needs no
administrator rights and is off until you choose it:

- on the first-run page (next to "Open with"); the choice is not pre-ticked;
- in Settings > Files and file types, a switch that shows the real state;
- from the command palette: "Add Kwil to PATH" and "Remove Kwil from PATH";
- from a terminal: `kwil.com --register-command-line`.

It writes two things for the folder `kwil.exe` runs from: an App Paths entry
(`HKCU\Software\Microsoft\Windows\CurrentVersion\App Paths\kwil.exe`, which
Win+R uses) and that folder at the end of your user PATH
(`HKCU\Environment`, keeping its existing type and every other entry). Running
it again changes nothing. Open a new terminal afterwards: `kwil` then starts
`kwil.com`, because `.COM` comes before `.EXE` in `PATHEXT`.

Turn it off with the same switch, the "Remove Kwil from PATH" command, or
`kwil.com --unregister-file-types` (which the uninstaller runs). Removal takes
out only this install's App Paths entry (an entry that points at another Kwil is
left alone) and only this folder from PATH; other entries and their order are
unchanged. A portable copy registers the folder it runs from; temporary
folders, network paths and linked folders (junctions, symbolic links) are
refused, as for file types. Registering a second Kwil replaces the Win+R entry
of the first. If you registered a folder and then move or delete it, turn the
switch off from a Kwil that still exists, or remove the entries by hand.

**Use Kwil as Git's editor.** With Kwil on your PATH, Git, `crontab -e` and other
programs that start an editor can use it:

    git config --global core.editor "kwil.com --wait"      (or "kwil --wait")
    set EDITOR=kwil.com --wait                              (cmd; PowerShell: $env:EDITOR = "kwil.com --wait")

`--wait` opens the files and returns only when every one of them is closed, so
Git reads the file after you finished. Close the tab (or quit Kwil) and Git
continues. Kwil never saves for you: save, or choose Discard in the usual close
prompt, before you close the tab. Both `kwil.com --wait` and `kwil --wait` hold
the terminal (cmd, PowerShell, Git Bash) until then. If Kwil is already open it
takes the files into that window and the other tabs stay; otherwise it starts
Kwil, which stays open after the command returns. It exits with 0 when the files
closed (or you quit Kwil after they were shown), 1 if a file could not be opened
or Kwil quit before showing it, and 3 if Kwil crashed or was killed while
waiting, so Git never continues with a message you did not see. In the terminal
UI (`--tui`, or over SSH) Kwil is the editor itself and the command returns when
you quit it. `--wait` needs at least one file and cannot be combined with
`--new-window`. On macOS and Linux `kwil --wait` works the same way.

macOS and Linux need none of this: `scripts/install.sh` links
`~/.local/bin/kwil`, so the choice is not shown there. The script does not edit
shell profiles; add `~/.local/bin` to your PATH if your system does not.

## Linking

For stable/prerelease self-update settings and managed-install exclusions, see
[Updates](UPDATES.md). Frozen beta.1 copies still require manual replacement.

Windows release builds request Rust's `+crt-static` for both MSVC targets. The
release gate inspects both normal and delay-load PE imports and refuses dynamic
Visual C++/Universal CRT imports. Windows system DLLs remain normal OS
dependencies. This avoids a separate Visual C++ redistributable installation;
it does not embed Windows itself.

Linux GNU builds retain their platform/display-library dependencies. macOS
builds retain system-framework dependencies. Neither platform is described as
fully static. A musl/Linux distribution requires separate GUI/display-driver
qualification before changing the current GNU asset contract.
