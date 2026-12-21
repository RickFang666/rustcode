[CmdletBinding()]
param(
    [string]$Name = 'rustcode',
    [Parameter(Mandatory = $true)][string]$Executable,
    [string[]]$Arguments = @(),
    [string]$WorkingDirectory = (Get-Location).Path,
    [int]$Samples = 5,
    [int]$TimeoutSeconds = 20,
    [int]$SettleMilliseconds = 200,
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
$exe = (Resolve-Path -LiteralPath $Executable).Path
if (-not (Test-Path -LiteralPath $WorkingDirectory -PathType Container)) {
    throw "Working directory not found: $WorkingDirectory"
}
New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null
$argumentTokens = @()
foreach ($argument in $Arguments) {
    if ($argument -match ',') { $argumentTokens += @($argument -split ',') } else { $argumentTokens += $argument }
}

function Get-Percentile([double[]]$values, [double]$fraction) {
    if ($values.Count -eq 0) { return $null }
    $sorted = $values | Sort-Object
    $index = [int][math]::Round(($sorted.Count - 1) * $fraction)
    return [double]$sorted[$index]
}

$rows = @()
for ($sample = 1; $sample -le $Samples; $sample++) {
    $stopwatch = [System.Diagnostics.Stopwatch]::StartNew()
    $process = Start-Process -FilePath $exe -ArgumentList $argumentTokens -WorkingDirectory $WorkingDirectory -PassThru
    $interactiveMs = $null
    while (-not $process.HasExited -and $stopwatch.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        $process.Refresh()
        if ($process.MainWindowHandle -ne 0) {
            $interactiveMs = $stopwatch.Elapsed.TotalMilliseconds
            break
        }
        Start-Sleep -Milliseconds 10
    }
    $stopwatch.Stop()
    $process.Refresh()
    $rssMb = if ($process.HasExited) { $null } else { [math]::Round($process.WorkingSet64 / 1MB, 2) }
    $privateMb = if ($process.HasExited) { $null } else { [math]::Round($process.PrivateMemorySize64 / 1MB, 2) }
    $ok = ($null -ne $interactiveMs) -and (-not $process.HasExited)
    if (-not $process.HasExited) {
        Stop-Process -Id $process.Id -Force
        $process.WaitForExit(3000) | Out-Null
    }
    $rows += [pscustomobject]@{
        sample           = $sample
        ok               = $ok
        interactiveMs    = if ($null -eq $interactiveMs) { $null } else { [math]::Round($interactiveMs, 2) }
        workingSetMb     = $rssMb
        privateMemoryMb  = $privateMb
        exitCode         = if ($process.HasExited) { $process.ExitCode } else { $null }
    }
    Write-Host ("Sample {0}/{1}: ok={2} interactive={3} ms rss={4} MB" -f $sample, $Samples, $ok, $rows[-1].interactiveMs, $rows[-1].workingSetMb)
    Start-Sleep -Milliseconds $SettleMilliseconds
}

$okRows = @($rows | Where-Object { $_.ok })
$times = [double[]]@($okRows | ForEach-Object { $_.interactiveMs })
$rssValues = [double[]]@($okRows | ForEach-Object { $_.workingSetMb })
$summary = [ordered]@{
    successfulSamples = $okRows.Count
    totalSamples      = $Samples
    medianInteractiveMs = Get-Percentile $times 0.5
    p95InteractiveMs    = Get-Percentile $times 0.95
    medianWorkingSetMb  = Get-Percentile $rssValues 0.5
}
$report = [ordered]@{
    schemaVersion = 1
    generatedAt   = (Get-Date).ToString('o')
    target        = [ordered]@{
        name             = $Name
        executable       = $exe
        arguments        = $argumentTokens
        workingDirectory = (Resolve-Path -LiteralPath $WorkingDirectory).Path
        timeoutSeconds   = $TimeoutSeconds
    }
    host          = [ordered]@{
        name = (Get-HostLabel)
        os   = [System.Environment]::OSVersion.VersionString
        arch = (Get-ArchLabel)
    }
    measurement   = 'time to first non-zero MainWindowHandle; working set of the launched process only'
    summary       = $summary
    samples       = $rows
}
$timestamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$jsonPath = Join-Path $OutputDirectory "gui-startup-$Name-$timestamp.json"
$csvPath = Join-Path $OutputDirectory "gui-startup-$Name-$timestamp.csv"
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $jsonPath -Encoding UTF8
$rows | Export-Csv -NoTypeInformation -LiteralPath $csvPath -Encoding UTF8
Write-Host "Saved $jsonPath"
Write-Host "Saved $csvPath"
