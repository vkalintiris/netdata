# Functions used by the PowerShell scripts in this directory.

#Requires -Version 4.0

# Whether CMake is told to build the Rust agent, which needs nothing of MSYS2.
function Test-RustAgent {
    return "$env:EXTRA_CMAKE_OPTIONS" -match '-DENABLE_RUST_DAEMON(:BOOL)?=(ON|1|YES|TRUE)\b'
}

function Get-MSYS2Prefix {
    if (-Not ($msysprefix)) {
        if (Test-Path -Path C:\msys64\usr\bin\bash.exe) {
            return "C:\msys64"
        } elseif ($env:ChocolateyToolsLocation) {
            if (Test-Path -Path "$env:ChocolateyToolsLocation\msys64\usr\bin\bash.exe") {
                Write-Host "Found MSYS2 installed via Chocolatey"
                Write-Host "This will work for building Netdata, but not for packaging it"
                return "$env:ChocolateyToolsLocation\msys64"
            }
        }
    }

    return ""
}

function Get-MSYS2Bash {
    $msysprefix = $args[0]

    if (-Not ($msysprefix)) {
        $msysprefix = Get-MSYS2Prefix
    }

    Write-Host "Using MSYS2 from $msysprefix"

    return "$msysprefix\usr\bin\bash.exe"
}

function Get-RustBuildDir {
    if ($env:BUILD_DIR) {
        return $env:BUILD_DIR
    }

    return "$((Resolve-Path "$PSScriptRoot\..\..").Path)\build"
}

# Writes netdata-x64.msi beside this script from the netdata.wxs in the build directory. Returns whether that worked.
function Build-Msi($builddir) {
    Push-Location "$builddir"

    wix build -arch x64 -ext WixToolset.Util.wixext -ext WixToolset.UI.wixext -ext WixToolset.Firewall.wixext -out "$PSScriptRoot\netdata-x64.msi" netdata.wxs | Out-Host
    $built = $LastExitcode -eq 0

    Pop-Location

    return $built
}

# Puts the compiler, the tools of the Windows SDK, and the CMake and Ninja of Visual Studio into the environment.
function Enter-VisualStudio {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $vs = if (Test-Path $vswhere) {
        & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    }

    if (-Not ($vs)) {
        Write-Host "The Rust agent needs the C++ tools of Visual Studio or its Build Tools, and a Windows SDK"
        exit 1
    }

    cmd /c "call `"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul && set" | ForEach-Object {
        $name, $value = $_ -split '=', 2
        if ($name) {
            Set-Item -LiteralPath "env:$name" -Value $value
        }
    }
}
