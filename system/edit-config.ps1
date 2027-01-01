# SPDX-License-Identifier: GPL-3.0-or-later
# edit-config for Windows: the same arguments and behaviour as the shell script of the other systems, without --container.

$ErrorActionPreference = 'Stop'

$userDir = $PSScriptRoot
$stockDir = [IO.Path]::GetFullPath("$userDir\..\..\usr\lib\netdata\conf.d")

function Fail($text) {
    [Console]::Error.WriteLine("ERROR: $text")
    exit 1
}

function Show-Usage {
    @"
USAGE:
  $PSCommandPath [options] FILENAME

  Copy and edit the stock config file named: FILENAME
  if FILENAME is already copied, it will be edited as-is.

  Run it in an elevated prompt: the files are for administrators only.

  Stock config files at: '$stockDir'
  User  config files at: '$userDir'

  The editor to use can be specified either by setting the EDITOR
  environment variable, or by using the --editor option. Without one
  it is Notepad.

  The file to edit can also be specified using the --file option.

  For a list of known config files, run '$PSCommandPath --list'
"@
    exit 0
}

function Show-Files {
    if (-not (Test-Path -LiteralPath $stockDir -PathType Container)) { Fail 'Unable to find stock config directory.' }
    $files = Get-ChildItem -LiteralPath $stockDir -Recurse -File |
        ForEach-Object { $_.FullName.Substring($stockDir.Length + 1).Replace('\', '/') } | Sort-Object
    if (-not $files) { Fail 'Failed to find any configuration files.' }
    "The following configuration files are known to this script:`n"
    $files
    exit 0
}

$file = $null
$line = $null
$editor = $null
for ($i = 0; $i -lt $args.Count; $i++) {
    $next = if ($i + 1 -lt $args.Count) { $args[$i + 1] }
    switch ($args[$i]) {
        '--help' { Show-Usage }
        '--list' { Show-Files }
        '--file' {
            if (-not $next) { Fail 'No file specified to edit.' }
            $file = $next
            $i++
        }
        '--editor' {
            if (-not $next) { Fail 'No editor specified with the --editor option.' }
            $editor = $next
            $i++
        }
        default {
            if ($next -or $_.StartsWith('--')) { Fail "Unrecognized option $_." }
            $file = $_
        }
    }
}
if (-not $file) { Show-Usage }

# An alert names its file as FILE=LINE=HOST.
if ($file -match '^(.+?)=(\d+)(=.*)?$' -and -not (Test-Path -LiteralPath "$userDir\$file")) {
    $file = $Matches[1]
    $line = $Matches[2]
}

# .. and \ are resolved first. A second colon would name a stream of a file, which no list of files shows.
$path = $null
try { $path = [IO.Path]::GetFullPath([IO.Path]::Combine($userDir, $file)) } catch { }
if (-not $path -or $path.IndexOf(':', 2) -ge 0 -or
    -not $path.StartsWith("$userDir\", [StringComparison]::OrdinalIgnoreCase)) {
    Fail "$file is not located under $userDir"
}
$name = $path.Substring($userDir.Length + 1)
if (-not $name -or (Test-Path -LiteralPath $path -PathType Container)) { Fail "$file is a directory" }

function Test-Program($name) {
    $null -ne (Get-Command -Name $name -CommandType Application -ErrorAction SilentlyContinue)
}
if ($editor) {
    if (-not (Test-Program $editor)) { Fail "Unable to locate user specified editor $editor, is it in your PATH?" }
} elseif ($env:EDITOR -and (Test-Program $env:EDITOR)) {
    $editor = $env:EDITOR
} else {
    $editor = "$env:SystemRoot\System32\notepad.exe"
}

if (-not (Test-Path -LiteralPath $path)) {
    $stock = "$stockDir\$name"
    try {
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path) | Out-Null
        if (Test-Path -LiteralPath $stock -PathType Leaf) {
            [Console]::Error.WriteLine("Copying '$stock' to '$path' ...")
            # only the contents: the new file takes the access list of the directory
            [IO.File]::WriteAllBytes($path, [IO.File]::ReadAllBytes($stock))
        } else {
            [Console]::Error.WriteLine("Creating empty '$path' ...")
            [IO.File]::WriteAllBytes($path, @())
        }
    } catch {
        Fail "Cannot write to ${userDir}: $($_.Exception.Message) Run this in an elevated prompt."
    }
}

[Console]::Error.WriteLine("Editing '$path'$(if ($line) { ", the alert is at line $line" }) ...")
try {
    [IO.File]::Open($path, 'Open', 'ReadWrite', 'ReadWrite').Dispose()
} catch {
    Fail "Cannot write to ${path}: $($_.Exception.Message) Run this in an elevated prompt."
}
$process = Start-Process -FilePath $editor -ArgumentList "`"$path`"" -NoNewWindow -Wait -PassThru
exit $process.ExitCode
