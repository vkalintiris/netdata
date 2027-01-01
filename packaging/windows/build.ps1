# Run the build

#Requires -Version 4.0

$ErrorActionPreference = "Stop"

. "$PSScriptRoot\functions.ps1"

if (Test-RustAgent) {
    & "$PSScriptRoot\build-rust.ps1"
    exit $LastExitcode
}

$msysbash = Get-MSYS2Bash "$msysprefix"
$env:CHERE_INVOKING = 'yes'

& $msysbash -l "$PSScriptRoot\compile-on-windows.sh"

if ($LastExitcode -ne 0) {
    exit 1
}
