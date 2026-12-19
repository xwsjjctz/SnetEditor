[CmdletBinding()]
param(
    [string[]]$RequireCapabilities = @()
)
$ErrorActionPreference = 'Stop'

$baseRequired = @('trace', 'project.audit', 'pic.find', 'history.quality', 'pid.analyze', 'motor.diagnose', 'capture.summary', 'history.plot', 'project.snapshot', 'project.diff', 'project.batch')
$required = @($baseRequired)
if ($PSBoundParameters.ContainsKey('RequireCapabilities')) {
    # Accept both PowerShell arrays and a comma-separated argument from -File.
    foreach ($entry in (($RequireCapabilities -join ',') -split ',')) {
        if ([string]::IsNullOrWhiteSpace($entry)) {
            throw 'RequireCapabilities contains an empty entry.'
        }
        $capability = $entry.Trim()
        if ($capability -notin $required) { $required += $capability }
    }
}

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
$seen = @{}
$compatible = @()
$missingReasons = [System.Collections.Generic.List[string]]::new()
foreach ($candidate in $candidates) {
    try {
        $path = (Resolve-Path -LiteralPath $candidate -ErrorAction Stop).Path
        if ($seen.ContainsKey($path)) { continue }
        $seen[$path] = $true
        $output = & $path version --json 2>$null
        if ($LASTEXITCODE -ne 0) { continue }
        $data = ($output -join "`n") | ConvertFrom-Json -ErrorAction Stop
        if ($data.schema_version -ne 1 -or $data.capabilities -isnot [array]) { continue }
        $version = [string]$data.version
        if ($version -notmatch '^(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$') { continue }
        $major = [int64]$Matches[1]
        $minor = [int64]$Matches[2]
        $patch = [int64]$Matches[3]
        $built = [datetimeoffset]$data.built_at
        $missing = @($required | Where-Object { $_ -notin $data.capabilities })
        if ($missing.Count -ne 0) {
            $missingReasons.Add("$path is missing capabilities: $($missing -join ', ')")
            continue
        }
        $stable = [int]($version -notmatch '-')
        $compatible += [pscustomobject]@{ Path = $path; Major = $major; Minor = $minor; Patch = $patch; Stable = $stable; Built = $built }
    } catch { continue }
}
if ($compatible.Count -eq 0) {
    $message = "No compatible snet executable found (schema 1 and required capabilities: $($required -join ', ')). Build the current repository or set SNET_BIN."
    if ($missingReasons.Count -gt 0) {
        $message += ' Missing capability details: ' + ($missingReasons -join '; ')
    }
    throw $message
}
$chosen = $compatible | Sort-Object -Property @{Expression='Major';Descending=$true}, @{Expression='Minor';Descending=$true}, @{Expression='Patch';Descending=$true}, @{Expression='Stable';Descending=$true}, @{Expression='Built';Descending=$true} | Select-Object -First 1
$chosen.Path
