[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$skill = Get-Item -LiteralPath (Split-Path -Parent $PSScriptRoot)
$directory = $skill.FullName
if ($skill.LinkType -in @('Junction','SymbolicLink')) {
    $directory = @($skill.Target)[0]
    if (-not [IO.Path]::IsPathRooted($directory)) { $directory = Join-Path $skill.Parent.FullName $directory }
}
$root = (Resolve-Path -LiteralPath (Join-Path $directory '../../..')).Path
$candidates = [System.Collections.Generic.List[string]]::new()
if ($env:SNET_BIN) { $candidates.Add($env:SNET_BIN) }
$candidates.Add((Join-Path $root 'target/debug/snet.exe'))
$candidates.Add((Join-Path $root 'target/release/snet.exe'))
foreach ($command in @(Get-Command snet -CommandType Application -All -ErrorAction SilentlyContinue)) { $candidates.Add($command.Source) }
$required = @('trace', 'project.audit', 'pic.find', 'history.quality', 'pid.analyze', 'motor.diagnose', 'capture.summary', 'history.plot', 'project.snapshot', 'project.diff', 'project.batch')
$seen = @{}
$compatible = @()
foreach ($candidate in $candidates) {
    try {
        $path = (Resolve-Path -LiteralPath $candidate -ErrorAction Stop).Path
        if ($seen.ContainsKey($path)) { continue }
        $seen[$path] = $true
        $output = & $path version --json 2>$null
        if ($LASTEXITCODE -ne 0) { continue }
        $data = ($output -join "`n") | ConvertFrom-Json -ErrorAction Stop
        if ($data.schema_version -ne 1 -or $data.capabilities -isnot [array]) { continue }
        if (@($required | Where-Object { $_ -notin $data.capabilities }).Count -ne 0) { continue }
        $version = [string]$data.version
        if ($version -notmatch '^(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$') { continue }
        $compatible += [pscustomobject]@{ Path = $path; Major = [int64]$Matches[1]; Minor = [int64]$Matches[2]; Patch = [int64]$Matches[3]; Stable = [int]($version -notmatch '-'); Built = [datetimeoffset]$data.built_at }
    } catch { continue }
}
if ($compatible.Count -eq 0) { throw 'No compatible snet executable found (schema 1 and required capabilities). Build the current repository or set SNET_BIN.' }
$chosen = $compatible | Sort-Object -Property @{Expression='Major';Descending=$true}, @{Expression='Minor';Descending=$true}, @{Expression='Patch';Descending=$true}, @{Expression='Stable';Descending=$true}, @{Expression='Built';Descending=$true} | Select-Object -First 1
$chosen.Path
