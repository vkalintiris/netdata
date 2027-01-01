# Build the agent with the Rust daemon and plugins. build.ps1 runs it when EXTRA_CMAKE_OPTIONS asks for them.
#
# It needs Rust, Go, and Visual Studio or its Build Tools with the C++ tools, the Windows SDK and CMake. Not MSYS2.

#Requires -Version 4.0

$ErrorActionPreference = "Stop"

. "$PSScriptRoot\functions.ps1"

$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$builddir = Get-RustBuildDir

Enter-VisualStudio

# Cargo checks out a repository whose paths are too long without it.
if ((git config --get core.longpaths) -ne "true") {
    Write-Host "Git must be told to allow long paths: git config --global core.longpaths true"
    exit 1
}

if (Test-Path "$builddir") {
    Remove-Item -Recurse -Force "$builddir"
}

$buildtype = if ($env:CMAKE_BUILD_TYPE) { $env:CMAKE_BUILD_TYPE } else { "RelWithDebInfo" }

cmake -S "$repo" -B "$builddir" -G Ninja `
    "-DCMAKE_BUILD_TYPE=$buildtype" `
    -DCMAKE_INSTALL_PREFIX=/opt/netdata `
    -DNETDATA_PACKAGE_KIND=msi `
    -DENABLE_PLUGIN_GO=On `
    -DENABLE_PLUGIN_OTEL=Off `
    -DENABLE_PLUGIN_SYSTEMD_JOURNAL=Off `
    -DENABLE_EXPORTER_PROMETHEUS_REMOTE_WRITE=Off `
    (-split $env:EXTRA_CMAKE_OPTIONS)

if ($LastExitcode -ne 0) {
    exit 1
}

cmake --build "$builddir"

if ($LastExitcode -ne 0) {
    exit 1
}

& "$builddir\netdata.exe" -W buildinfo

exit 0
