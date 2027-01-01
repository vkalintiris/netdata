# Build the Rust programs of the agent, if CMake was told to use them.
#
# It runs after CMake and outside of MSYS2, whose link.exe is not that of Microsoft. NetdataRustWindows.cmake wrote
# what to build. The programs go where CMake would put those in C, so signing and packaging need to know nothing.

#Requires -Version 4.0

$ErrorActionPreference = "Stop"

. "$PSScriptRoot\functions.ps1"

$builddir = $env:BUILD_DIR
if (-Not ($builddir)) {
    $env:CHERE_INVOKING = 'yes'
    $builddir = & (Get-MSYS2Bash "$msysprefix") -l "$PSScriptRoot\get-win-build-path.sh"
}

if (-Not (Test-Path "$builddir\rust-programs.ps1")) {
    exit 0
}

. "$builddir\rust-programs.ps1"

$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$target = "x86_64-pc-windows-msvc"

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath

if (-Not ($vs)) {
    Write-Host "The Rust agent needs the C++ tools of Visual Studio or its Build Tools, and a Windows SDK"
    exit 1
}

# The messages and the manifest of the event log as a DLL without code, and the icons and manifests of the programs.
Copy-Item "$repo\src\crates\agent\log\event-log\wevt_netdata*" "$builddir"
Set-Content -Encoding Ascii "$builddir\rust-resources.bat" @"
@echo off
call "$vs\VC\Auxiliary\Build\vcvars64.bat" || exit /b 1
call "$repo\src\libnetdata\log\wevt_netdata_compile.bat" "$repo\src\crates\agent\log\event-log" "$builddir" || exit /b 1
cd /d "$repo\packaging\windows\resources"
for %%n in (netdata netdatacli netdata_claim) do rc /nologo /fo "$builddir\%%n.res" %%n.rc || exit /b 1
"@

& "$builddir\rust-resources.bat"

if ($LastExitcode -ne 0) {
    exit 1
}

# The C runtime is linked in: a bare Windows has no DLL of it. Assembler parts of aws-lc come finished, without NASM.
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = "-Ctarget-feature=+crt-static"
$env:AWS_LC_SYS_PREBUILT_NASM = "1"
$env:PCRE2_SYS_STATIC = "1"
$env:NETDATA_BUILD_RESOURCES = "$builddir"

# Pull-request CI sets it to save time, see NetdataRust.cmake.
if ($env:NETDATA_RUST_LTO -match '^(off|0|no|false)$') {
    $env:CARGO_PROFILE_RELEASE_LTO = "off"
    $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16"
}

$arguments = $programs | ForEach-Object { '--package', $_.Package, '--bin', $_.Binary }

# Not below the build directory: everything there gets signed, and cargo leaves many programs behind.
Push-Location "$repo\src\crates"
cargo build --locked --profile $cargoProfile --target $target --target-dir "$repo\src\crates\target" $arguments
$result = $LastExitcode
Pop-Location

if ($result -ne 0) {
    exit 1
}

# The debug data of Rust programs is not in them but in PDB files. package.ps1 puts these beside the installer.
$out = "$repo\src\crates\target\$target\$(if ($cargoProfile -eq 'dev') { 'debug' } else { $cargoProfile })"
New-Item -ItemType Directory -Force "$builddir\pdb" | Out-Null

foreach ($program in $programs) {
    Copy-Item "$out\$($program.Binary).exe" "$builddir\$($program.Name).exe"
    Copy-Item "$out\$($program.Binary.Replace('-', '_')).pdb" "$builddir\pdb"
}

& "$builddir\netdata.exe" -W buildinfo

exit 0
