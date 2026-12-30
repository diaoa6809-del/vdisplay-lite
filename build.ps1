<#
.SYNOPSIS
  Build helper for vdisplay-lite. Uses the portable Rust toolchain in D:\rust-toolchain
  without touching the system PATH / environment.
.EXAMPLE
  ./build.ps1                # release build
  ./build.ps1 -Debug         # debug build
  ./build.ps1 -CleanDebug    # remove target/debug cache
  ./build.ps1 -Cargo test    # run arbitrary cargo subcommand
#>
param(
    [switch]$Debug,
    [switch]$CleanDebug,
    [string]$Cargo,
    [string]$ToolchainRoot = 'D:\rust-toolchain'
)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

if (Test-Path "$ToolchainRoot\cargo\bin\cargo.exe") {
    $env:CARGO_HOME  = "$ToolchainRoot\cargo"
    $env:RUSTUP_HOME = "$ToolchainRoot\rustup"
    $env:Path = "$ToolchainRoot\cargo\bin;$ToolchainRoot\mingw64\mingw64\bin;$env:Path"
}

if ($CleanDebug) {
    if (Test-Path target\debug) { Remove-Item -Recurse -Force target\debug; 'removed target\debug' }
    return
}
if ($Cargo) { cargo $Cargo.Split(' '); exit $LASTEXITCODE }

if ($Debug) { cargo build } else { cargo build --release }
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = if ($Debug) { 'target\debug\vdisplay-lite.exe' } else { 'target\release\vdisplay-lite.exe' }
$size = (Get-Item $exe).Length
'{0}  {1:N0} bytes ({2:N1} KB)' -f $exe, $size, ($size / 1KB)
