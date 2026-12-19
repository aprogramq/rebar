<p align="center">
  <img src="assets/rebar.png" width="88" height="88" alt="Rebar logo">
</p>

<h1 align="center">Rebar</h1>

<p align="center">
  A workspace indicator for <a href="https://github.com/glzr-io/glazewm">GlazeWM</a> on the Windows taskbar
</p>

<p align="center">
  <img src="assets/screenshot.png" alt="Rebar workspace indicators on the Windows taskbar">
</p>

## GlazeWM

Add the following startup command to the `general` section of your GlazeWM configuration (`%USERPROFILE%\.glzr\glazewm\config.yaml`).

```yaml
general:
  startup_commands: ['shell-exec "C:\Program Files\Rebar\rebar.exe"']
```

## Install

### GitHub Releases

Download the MSI installer or portable executable for x64 or ARM64 from [GitHub Releases](https://github.com/aprogramq/rebar/releases).

### Build from source

Use the Rust MSVC toolchain, Visual Studio C++ Build Tools, and a Windows SDK.

```powershell
cargo build --release
```

### Build the installer

Install the .NET runtime (6 or newer) and the Rust target for your chosen architecture.

From the repository root in PowerShell, use `-Architecture` to choose between `x64` and `arm64`.

```powershell
.\installer\build.ps1 -Architecture x64
```

The script builds `rebar-<version>-<architecture>-installer.msi` in `target\installer`. Both the MSI and portable executable are copied to `target\dist\<version>`.


## Issues

If you encounter a problem, please open an issue.
