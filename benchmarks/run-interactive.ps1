[CmdletBinding()]
param(
    [int]$Runs = 3,
    [int]$Iterations = 120,
    [ValidateSet('incremental', 'full')]
    [string]$SyntaxMode = 'incremental',
    [string]$OutputDirectory = ''
)

$ErrorActionPreference = 'Stop'
function Get-HostLabel {
    $value = $env:COMPUTERNAME
    if (-not $value) { try { $value = (& hostname.exe 2>$null | Select-Object -First 1) } catch {} }
    if (-not $value) { $value = "unknown" }
    return "$value".Trim()
}
function Get-ArchLabel {
    if ($env:PROCESSOR_ARCHITECTURE) { return $env:PROCESSOR_ARCHITECTURE }
    if ([Environment]::Is64BitOperatingSystem) { return 'x64' }
    return 'x86'
}
function Get-Median([double[]]$values) {
    if ($values.Count -eq 0) { return $null }
    $sorted = $values | Sort-Object
    $mid = [int][math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2 -eq 1) { return [double]$sorted[$mid] }
    return ([double]$sorted[$mid - 1] + [double]$sorted[$mid]) / 2.0
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $PSScriptRoot 'results'
}
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$exe = Join-Path $repoRoot 'target\release\examples\interactive_perf.exe'
Push-Location $repoRoot
try {
    & cargo build --release -p rc-ui-egui --features gui --example interactive_perf --offline
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}
if (-not (Test-Path -LiteralPath $exe)) { throw "Missing $exe" }
New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null

$runReports = @()
for ($run = 1; $run -le $Runs; $run++) {
    $perfArgs = @($Iterations)
    if ($SyntaxMode -eq 'full') { $perfArgs += '--full-reparse' }
    $raw = & $exe @perfArgs
    if ($LASTEXITCODE -ne 0) { throw "interactive_perf failed with exit code $LASTEXITCODE" }
    $report = ($raw -join "`n") | ConvertFrom-Json
    if ($report.syntaxEngine -ne 'tree-sitter') {
        throw "interactive_perf did not use tree-sitter (got $($report.syntaxEngine))"
    }
    $expectedReparses = if ($SyntaxMode -eq 'full') { 0 } else { $Iterations + 4 }
    if ([int]$report.scenarios.rustTypingIncrementalReparses -ne $expectedReparses) {
        throw "rust typing benchmark applied $($report.scenarios.rustTypingIncrementalReparses) incremental reparses; expected $expectedReparses for $SyntaxMode mode"
    }
    $runReports += $report
    Write-Host "Run $run/$Runs"
    foreach ($item in $report.results) {
        Write-Host ("  {0,-36} mean={1,7:N3} ms  p50={2,7:N3} ms  p99={3,7:N3} ms" -f $item.name, $item.meanMs, $item.p50Ms, $item.p99Ms)
    }
}

$names = @($runReports[0].results | ForEach-Object { $_.name })
$summary = @()
foreach ($name in $names) {
    $items = @()
    foreach ($report in $runReports) {
        $items += $report.results | Where-Object { $_.name -eq $name }
    }
    $summary += [ordered]@{
        name                   = $name
        medianOfRunMeanMs      = Get-Median ([double[]]@($items | ForEach-Object { $_.meanMs }))
        medianOfRunP50Ms       = Get-Median ([double[]]@($items | ForEach-Object { $_.p50Ms }))
        medianOfRunP95Ms       = Get-Median ([double[]]@($items | ForEach-Object { $_.p95Ms }))
        medianOfRunP99Ms       = Get-Median ([double[]]@($items | ForEach-Object { $_.p99Ms }))
        medianOfRunOpsPerSec   = Get-Median ([double[]]@($items | ForEach-Object { $_.opsPerSecond }))
    }
}

$cpu = $null
try { $cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name) } catch {}
$rustc = $null
try { $rustc = ((Get-Command rustc -ErrorAction SilentlyContinue | Select-Object -First 1).Source | ForEach-Object { & $_ --version }) } catch {}

$suite = [ordered]@{
    schemaVersion = 1
    generatedAt   = (Get-Date).ToString('o')
    iterations    = $Iterations
    host          = [ordered]@{
        name   = (Get-HostLabel)
        os     = [System.Environment]::OSVersion.VersionString
        arch   = (Get-ArchLabel)
        cpu    = $cpu
        rustc  = $rustc
        pwsh   = $PSVersionTable.PSVersion.ToString()
    }
    syntaxEngine  = $runReports[0].syntaxEngine
    syntaxMode    = $runReports[0].syntaxMode
    measurement   = $runReports[0].measurement
    viewport      = $runReports[0].viewport
    scenarios     = $runReports[0].scenarios
    runs          = $runReports
    summary       = $summary
}
$timestamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$prefix = if ($SyntaxMode -eq 'full') { 'rustcode-interactive-full-reparse' } else { 'rustcode-interactive' }
$jsonPath = Join-Path $OutputDirectory "$prefix-$timestamp.json"
$csvPath = Join-Path $OutputDirectory "$prefix-$timestamp.csv"
$suite | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $jsonPath -Encoding UTF8
$summary | ForEach-Object { [pscustomobject]$_ } | Export-Csv -NoTypeInformation -LiteralPath $csvPath -Encoding UTF8
Write-Host "Saved $jsonPath"
Write-Host "Saved $csvPath"
