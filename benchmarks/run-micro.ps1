[CmdletBinding()]
param(
    [int]$Runs = 3,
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
    if ([Environment]::Is64BitOperatingSystem) { return "x64" }
    return "x86"
}
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) { $OutputDirectory = Join-Path $PSScriptRoot 'results' }
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$exe = Join-Path $repoRoot 'target\release\rustcode.exe'
if (-not (Test-Path -LiteralPath $exe)) {
    throw "Missing $exe. Build first: cargo build --release -p rc-app --features gui"
}
New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null

function Get-Median([double[]]$values) {
    if ($values.Count -eq 0) { return $null }
    $sorted = $values | Sort-Object
    $mid = [int][math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2 -eq 1) { return [double]$sorted[$mid] }
    return ([double]$sorted[$mid - 1] + [double]$sorted[$mid]) / 2.0
}

$runReports = @()
for ($run = 1; $run -le $Runs; $run++) {
    $raw = & $exe bench --json
    if ($LASTEXITCODE -ne 0) { throw "rustcode bench --json failed with exit code $LASTEXITCODE" }
    $report = ($raw -join "`n") | ConvertFrom-Json
    $runReports += $report
    Write-Host "Run $run/$Runs"
    foreach ($item in $report.results) {
        Write-Host ("  {0,-28} mean={1,9:N2} us  p99={2,9:N2} us" -f $item.name, $item.meanUs, $item.p99Us)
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
        name                  = $name
        medianOfRunMeanUs     = Get-Median ([double[]]@($items | ForEach-Object { $_.meanUs }))
        medianOfRunP99Us      = Get-Median ([double[]]@($items | ForEach-Object { $_.p99Us }))
        medianOfRunOpsPerSec  = Get-Median ([double[]]@($items | ForEach-Object { $_.opsPerSecond }))
    }
}

$cpu = $null
try { $cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name) } catch {}
$rustc = $null
try { $rustc = ((Get-Command rustc -ErrorAction SilentlyContinue | Select-Object -First 1).Source | ForEach-Object { & $_ --version }) } catch {}

$suite = [ordered]@{
    schemaVersion = 1
    generatedAt   = (Get-Date).ToString('o')
    host          = [ordered]@{
        name    = (Get-HostLabel)
        os      = [System.Environment]::OSVersion.VersionString
        arch    = (Get-ArchLabel)
        cpu     = $cpu
        rustc   = $rustc
        pwsh    = $PSVersionTable.PSVersion.ToString()
    }
    runs    = $runReports
    summary = $summary
}
$timestamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$jsonPath = Join-Path $OutputDirectory "rustcode-micro-$timestamp.json"
$csvPath = Join-Path $OutputDirectory "rustcode-micro-$timestamp.csv"
$suite | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $jsonPath -Encoding UTF8
$summary | ForEach-Object { [pscustomobject]$_ } | Export-Csv -NoTypeInformation -LiteralPath $csvPath -Encoding UTF8
Write-Host "Saved $jsonPath"
Write-Host "Saved $csvPath"
