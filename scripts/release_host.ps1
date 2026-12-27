<#
Builds pc-remote-host.exe for use, and keeps it together with its PDB in
symbols\VERSION-COMMIT-ID, where ID is the start of the id the two share. Without the PDB of
exactly this build, a crash dump cannot be read.

  -AllowDirty        build even if there are changes that are not committed
  -InstallTo FOLDER  then replace the exe in FOLDER; the one there is kept beside the new symbols

The log of the PC host names the commit and the id, and so do crash dumps.
#>
[CmdletBinding()]
param([switch]$AllowDirty, [string]$InstallTo)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$exeName = 'pc-remote-host.exe'
$pdbName = 'pc_remote_host.pdb'
$root = Split-Path -Parent $PSScriptRoot

function Stop-Release([string]$why) {
    [Console]::Error.WriteLine("release_host: $why")
    exit 1
}

function Open-Reader([string]$path) {
    New-Object IO.BinaryReader ([IO.File]::Open($path, 'Open', 'Read', 'Read'))
}

function Read-U32($r, [long]$at) {
    $r.BaseStream.Position = $at
    $r.ReadUInt32()
}

function Read-Guid($r, [long]$at) {
    $r.BaseStream.Position = $at
    New-Object Guid (, $r.ReadBytes(16))
}

# The id in the exe's CodeView record, or nothing. It has two parts: the linker keeps the GUID of a
# PDB it finds in its place, and only adds one to the age.
function Get-ExeId([string]$path) {
    $r = Open-Reader $path
    try {
        $pe = Read-U32 $r 0x3C
        if ((Read-U32 $r $pe) -ne 0x4550) { return }
        $r.BaseStream.Position = $pe + 6
        $sections = $r.ReadUInt16()
        $r.BaseStream.Position = $pe + 20
        $optional = $r.ReadUInt16()
        # The data directories begin later in 64-bit programs. Number 6 is the debug directory.
        $r.BaseStream.Position = $pe + 24
        $directories = $pe + 24 + $(if ($r.ReadUInt16() -eq 0x20B) { 112 } else { 96 })
        $debug = Read-U32 $r ($directories + 48)
        $size = Read-U32 $r ($directories + 52)
        for ($i = 0; $i -lt $sections; $i++) {
            $s = $pe + 24 + $optional + 40 * $i
            $start = Read-U32 $r ($s + 12)
            $length = Read-U32 $r ($s + 16)
            if ($debug -lt $start -or $debug -ge $start + $length) { continue }
            $at = (Read-U32 $r ($s + 20)) + $debug - $start
            for ($e = $at; $e -lt $at + $size; $e += 28) {
                if ((Read-U32 $r ($e + 12)) -ne 2) { continue }
                $info = Read-U32 $r ($e + 24)
                if ((Read-U32 $r $info) -eq 0x53445352) { return "$(Read-Guid $r ($info + 4)) age $(Read-U32 $r ($info + 20))" }
            }
        }
    } finally { $r.Close() }
}

# The PDB's own id. A PDB is a small file system: the GUID is in stream 1, the age in stream 3.
function Get-PdbId([string]$path) {
    $r = Open-Reader $path
    try {
        if ([Text.Encoding]::ASCII.GetString($r.ReadBytes(24)) -ne 'Microsoft C/C++ MSF 7.00') { return }
        $block = [long](Read-U32 $r 32)
        $map = (Read-U32 $r 52) * $block
        # One number of the directory, which is spread over the blocks listed in the map.
        $word = {
            param([long]$i)
            $page = Read-U32 $r ($map + 4 * [Math]::Floor(4 * $i / $block))
            Read-U32 $r ($page * $block + 4 * $i % $block)
        }
        # It holds the number of streams, the size of each, then the blocks of each.
        $next = 1 + (& $word 0)
        $begin = foreach ($stream in 0..3) {
            (& $word $next) * $block
            $size = & $word (1 + $stream)
            if ($size -ne [uint32]::MaxValue) { $next += [Math]::Ceiling($size / $block) }
        }
        "$(Read-Guid $r ($begin[1] + 12)) age $(Read-U32 $r ($begin[3] + 8))"
    } finally { $r.Close() }
}

function Get-Short([string]$id) { $id.Substring(0, 8).ToUpper() }

function Test-Same([string]$a, [string]$b) {
    (Get-FileHash -LiteralPath $a).Hash -eq (Get-FileHash -LiteralPath $b).Hash
}

# Both files of a build in this folder, or a refusal.
function Confirm-Pair([string]$folder) {
    $exe = Get-ExeId (Join-Path $folder $exeName)
    $pdb = Get-PdbId (Join-Path $folder $pdbName)
    if (-not $exe -or -not $pdb -or $exe -ne $pdb) {
        Stop-Release "the exe and the PDB in $folder do not belong together (exe: $exe, PDB: $pdb)"
    }
    $exe
}

# Windows lets nobody write to a program that is running.
function Confirm-NotRunning([string]$exe) {
    if (-not (Test-Path -LiteralPath $exe)) { return }
    try { [IO.File]::Open($exe, 'Open', 'ReadWrite', 'None').Close() }
    catch [UnauthorizedAccessException] { Stop-Release "no permission to replace $exe" }
    catch [IO.IOException] { Stop-Release "$exe is running or in use. Close Stripes first; nothing was replaced." }
}

# What would be built: the commit, and whether anything differs from it.
function Get-Commit {
    $commit = git -C $root rev-parse --short=7 HEAD
    if ($LASTEXITCODE) { Stop-Release 'this is not a git repository' }
    $changes = git -C $root status --porcelain
    if ($LASTEXITCODE) { Stop-Release 'git status failed' }
    if ($changes) { "$commit-dirty" } else { $commit }
}

$commit = Get-Commit
if ($commit -like '*-dirty' -and -not $AllowDirty) {
    Stop-Release 'there are changes that are not committed. Commit them first, or use -AllowDirty.'
}
if ($InstallTo) {
    if (-not (Test-Path -LiteralPath $InstallTo -PathType Container)) { Stop-Release "$InstallTo is not a folder" }
    $installed = Join-Path (Resolve-Path -LiteralPath $InstallTo).ProviderPath $exeName
    Confirm-NotRunning $installed
}

$before = $env:RUSTFLAGS, $env:PC_REMOTE_COMMIT
Push-Location $root
try {
    # One exe that needs no Visual C++ runtime on the PC.
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    $env:PC_REMOTE_COMMIT = $commit
    $about = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
    if (-not $about) { Stop-Release 'cargo metadata failed' }
    # From scratch, or this build would have the same GUID as the one before.
    cargo clean --locked --release -p pc-remote-host
    if ($LASTEXITCODE) { Stop-Release 'cargo clean failed' }
    cargo build --locked --release -p pc-remote-host --bin pc-remote-host
    if ($LASTEXITCODE) { Stop-Release 'the build failed' }
} finally {
    Pop-Location
    $env:RUSTFLAGS, $env:PC_REMOTE_COMMIT = $before
}
if ((Get-Commit) -ne $commit) { Stop-Release 'the source changed during the build' }

$version = ($about.packages | Where-Object name -eq 'pc-remote-host').version
$built = Join-Path $about.target_directory 'release'
$id = Confirm-Pair $built
$symbols = Join-Path $root 'symbols'
$folder = Join-Path $symbols "$version-$commit-$(Get-Short $id)"

if (Test-Path -LiteralPath $folder) { Stop-Release "$folder exists already and is left alone" }
# Under another name until it is complete.
$part = "$folder.part"
if (Test-Path -LiteralPath $part) { Stop-Release "$part is left from an earlier try. Delete it first." }
New-Item -ItemType Directory $part | Out-Null
foreach ($f in $exeName, $pdbName) { Copy-Item -LiteralPath (Join-Path $built $f) $part }
if ((Confirm-Pair $part) -ne $id) { Stop-Release "the copy in $part is not the build" }
[IO.Directory]::Move($part, $folder)
Write-Output "Saved in $folder"

if ($InstallTo) {
    $new = Join-Path $folder $exeName
    Confirm-NotRunning $installed
    if (-not (Test-Path -LiteralPath $installed)) {
        Copy-Item -LiteralPath $new $installed
    } else {
        $old = Get-ExeId $installed
        $keep = Join-Path $folder "replaced-$(if ($old) { Get-Short $old } else { 'unknown' }).exe"
        Copy-Item -LiteralPath $installed $keep
        if (-not (Test-Same $installed $keep)) { Stop-Release "could not keep $installed; nothing was replaced" }
        # In one step, so that there is always a complete exe.
        $next = "$installed.new"
        Copy-Item -LiteralPath $new $next
        [IO.File]::Replace($next, $installed, [NullString]::Value)
        Write-Output "Kept the previous one as $keep"
    }
    if (-not (Test-Same $installed $new)) { Stop-Release "$installed is not the new build" }
    Write-Output "Installed $installed"
}
