# Ferrum Navigator

[![CI](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/ci.yml/badge.svg)](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/ci.yml) [![Security](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/security.yml/badge.svg)](https://github.com/michael-kopt/FerrumNavigator/actions/workflows/security.yml)

A keyboard-driven file manager with two panels for Windows 11 (x64), written in Rust with native Windows controls.

![Two panels side by side, with the function keys below](docs/screenshot.png)

- Copy, move and rename with a preview of conflicts before anything is written
- ZIP, TAR and 7z archives as folders; packs ZIP, 7z, TAR, TGZ and GZ; RAR with an installed WinRAR
- Multi-rename with undo, branch view, tabs, quick filter and file search
- Compare panels, and synchronize folders one way or both ways
- Quick with 100,000 files in a folder

## Install

Download the ZIP from the [latest release](https://github.com/michael-kopt/FerrumNavigator/releases/latest), unpack it and start `fn.exe`. There is nothing to install.

The program is not signed, so Windows may warn at the first start, and Smart App Control may block it. [docs/README.txt](docs/README.txt) explains how to check the download, and where the settings are.

From version 1.1.0 on, the [GitHub CLI](https://cli.github.com) can also show that a ZIP was built by this repository's pipeline:

```powershell
gh attestation verify fn-1.1.0-windows-x64.zip --repo michael-kopt/FerrumNavigator
```

## Main keys

| Key | Action |
|---|---|
| Tab, Enter, Backspace | Other panel, open, go up |
| Insert, Space, Ctrl+A | Mark; Space also adds up a folder; mark all |
| F3, F4 | View, edit |
| F5, F6, F7, F8 | Copy, move, new folder, Recycle Bin |
| Alt+F5, Alt+F9 | Pack, unpack |
| Alt+F7 | Find files |
| Ctrl+M, Ctrl+B | Multi-rename, branch view |
| Ctrl+Shift+S | Synchronize folders |

All keys are in [docs/SHORTCUTS.txt](docs/SHORTCUTS.txt) and can be changed. [docs/RELEASE-NOTES.txt](docs/RELEASE-NOTES.txt) lists what is not supported.

## Build

You need Rust and the Visual Studio Build Tools (MSVC, Windows SDK).

```powershell
cargo test --workspace --locked
.\scripts\package.ps1      # makes dist\fn-<version>-windows-x64.zip
.\scripts\smoke-test.ps1   # starts the packaged fn.exe and closes it
```

To make a release, set the version in `Cargo.toml` and `fn.exe.manifest`, update `docs/RELEASE-NOTES.txt`, and push a tag such as `v1.2.3`. GitHub then builds the package and prepares a draft release, which is published by hand.

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option.
