Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot

if (-not (Get-Command wsl -ErrorAction SilentlyContinue)) {
    throw 'WSL is required to run the end-to-end script on Windows.'
}

$linuxRoot = (& wsl wslpath -a $repoRoot).Trim()

wsl bash -lc "cd $linuxRoot && bash scripts/e2e.sh"