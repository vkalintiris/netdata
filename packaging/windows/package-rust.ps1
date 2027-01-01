# Package what build-rust.ps1 has built. package.ps1 runs it when EXTRA_CMAKE_OPTIONS asks for the Rust agent.

#Requires -Version 4.0

$ErrorActionPreference = "Stop"

. "$PSScriptRoot\functions.ps1"

$builddir = Get-RustBuildDir
$wixarch = "x64"

Enter-VisualStudio

if (Test-Path "$builddir\stage") {
    Remove-Item -Recurse -Force "$builddir\stage"
}

cmake --install "$builddir" --prefix "$builddir/stage"

if ($LastExitcode -ne 0) {
    exit 1
}

Push-Location "$builddir"

wix build -arch $wixarch -ext WixToolset.Util.wixext -ext WixToolset.UI.wixext -ext WixToolset.Firewall.wixext -out "$PSScriptRoot\netdata-$wixarch.msi" netdata.wxs
$result = $LastExitcode

Pop-Location

if ($result -ne 0) {
    exit 1
}

# Without them nobody can name the functions in a crash of a Rust program, so they must be kept with each release.
Compress-Archive -Force -Path "$builddir\pdb\*" -DestinationPath "$PSScriptRoot\netdata-$wixarch-pdb.zip"

exit 0
