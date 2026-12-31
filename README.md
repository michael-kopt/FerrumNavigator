# Ferrum Navigator

[![CI](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/ci.yml/badge.svg)](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/ci.yml) [![Security](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/security.yml/badge.svg)](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/security.yml)

A keyboard-driven file manager with two panels for Windows 11 (x64), written in Rust with native Windows controls.

![Two panels side by side, with the function keys below](docs/screenshot.png)

- Copy, move and rename with a preview of conflicts before anything is written
- ZIP, TAR and 7z archives as folders; packs ZIP, 7z, TAR, TGZ and GZ; RAR with the command-line programs `UnRAR.exe` (free, unpacks) and `Rar.exe` (trial, packs), which are not included, also for archives with a password
- Files on Android phones, tablets and cameras, connected by USB or linked with Phone Link
- Servers over SSH (SFTP), with the SSH client, the keys and the `~/.ssh/config` of Windows; browse, view, copy and move both ways, going on after a lost connection; copy within a server, which does it by itself, and from one server to another; rename, delete, owner, group and permissions, and editing there, also with your own editor; send commands; work as root through `sudo`
- Servers with WebDAV over HTTPS or HTTP: browse, view, edit, copy and move both ways, rename and delete
- S3 buckets, at Amazon and at services that work like it, signed in to with the profiles of the AWS CLI (which is needed and not included)
- Docker containers on this computer and on servers with SSH: their files in a panel, without anything installed in them
- Pictures in the viewer and the quick view, also HEIC, WebP, AVIF and RAW, as far as Windows has the decoders
- Multi-rename with undo, branch view, tabs, quick filter and file search
- Compare panels, and synchronize folders one way or both ways, also with servers and containers
- Quick with 100,000 files in a folder

## Install

Download the ZIP from the [latest release](https://github.com/michael-kopt/FerrumNavigator/releases/latest), unpack it and start `fn.exe`. There is nothing to install.

The program is not signed, so Windows may warn at the first start, and Smart App Control may block it. [docs/README.txt](docs/README.txt) explains how to check the download, and where the settings are.

From version 1.1.0 on, the [GitHub CLI](https://cli.github.com) can also show that a ZIP was built by this repository's pipeline:

```powershell
gh attestation verify fn-1.7.0-windows-x64.zip --repo michael-kopt/FerrumNavigator
```

## Main keys

| Key | Action |
|---|---|
| Tab, Enter, Backspace | Other panel, open, go up |
| Insert, Space, Ctrl+A | Mark; Space also adds up a folder; mark all |
| F3, F4, Alt+F3 | View, edit, edit in an external editor |
| F5, F6, F7, F8 | Copy, move, new folder, Recycle Bin |
| Alt+F5, Alt+F9 | Pack, unpack |
| Alt+F7 | Find files |
| Ctrl+M, Ctrl+B | Multi-rename, branch view |
| Ctrl+Shift+S | Synchronize folders |

All keys are in [docs/SHORTCUTS.txt](docs/SHORTCUTS.txt) and can be changed. [docs/RELEASE-NOTES.txt](docs/RELEASE-NOTES.txt) lists what is not supported.

## Build

You need Rust and the Visual Studio Build Tools (MSVC, Windows SDK).

```powershell
.\scripts\build.ps1 -Run     # builds the code as it is into dist\dev\fn.exe and starts it
.\scripts\build.ps1 -Test    # Clippy and the unit tests first
.\scripts\package.ps1      # makes dist\fn-<version>-windows-x64.zip
.\scripts\smoke-test.ps1   # starts the packaged fn.exe and closes it
```

The live suites in `scripts\live` start the program and drive it as a user would. They take the keyboard, the mouse and the screen for about 15 minutes, so a virtual machine is the better place for them. Everything they write stays in `local\`, which git ignores; only three write elsewhere: `device` to a memory stick named `STICK` if one is connected, and `server` and `docker`, which run in the virtual machine only and need the Windows feature "OpenSSH Server" there:

```powershell
.\scripts\live\make-fixtures.ps1             # once: the folders they browse
pwsh -STA -File scripts\live\run-all.ps1     # all on this computer, or -Names m2,copy
.\scripts\live\run-vm.ps1                    # all in a VMware machine, see vm.ps1
```

To make a release, set the version in `Cargo.toml` and `fn.exe.manifest`, update `docs/RELEASE-NOTES.txt`, and push a tag such as `v1.2.3`. GitHub then builds the package and prepares a draft release, which is published by hand.

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option.
