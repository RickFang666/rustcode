[CmdletBinding()]
param(
    [string]$Name = 'rustcode',
    [Parameter(Mandatory = $true)][string]$Executable,
    [string[]]$Arguments = @(),
    [string]$WorkingDirectory = (Get-Location).Path,
    [int]$Samples = 5,
    [int]$WarmupSamples = 0,
    [int]$TimeoutSeconds = 20,
    [int]$ObservationSeconds = 0,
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
function Get-ProcessTree([int]$RootId) {
    $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId -ErrorAction SilentlyContinue)
    $ids = New-Object 'System.Collections.Generic.HashSet[int]'
    [void]$ids.Add($RootId)
    $changed = $true
    while ($changed) {
        $changed = $false
        foreach ($item in $all) {
            $parent = [int]$item.ParentProcessId
            $child = [int]$item.ProcessId
            if ($ids.Contains($parent) -and -not $ids.Contains($child)) {
                [void]$ids.Add($child)
                $changed = $true
            }
        }
    }
    $result = @()
    foreach ($id in $ids) {
        $process = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($process) { $result += $process }
    }
    return $result
}
function Get-TreeUsage([int]$RootId) {
    $processes = @(Get-ProcessTree $RootId)
    if ($processes.Count -eq 0) {
        return [pscustomobject]@{
            processCount = 0
            workingSetMb = $null
            privateMemoryMb = $null
        }
    }
    $workingSet = ($processes | Measure-Object -Property WorkingSet64 -Sum).Sum
    $privateBytes = ($processes | Measure-Object -Property PrivateMemorySize64 -Sum).Sum
    return [pscustomobject]@{
        processCount = $processes.Count
        workingSetMb = [math]::Round($workingSet / 1MB, 2)
        privateMemoryMb = [math]::Round($privateBytes / 1MB, 2)
    }
}
function Stop-ProcessTree([int]$RootId) {
    $processes = @(Get-ProcessTree $RootId)
    foreach ($process in $processes) {
        if ($process.Id -ne $RootId) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        }
    }
    Stop-Process -Id $RootId -Force -ErrorAction SilentlyContinue
    $remaining = @(Get-ProcessTree $RootId)
    foreach ($process in $remaining) {
        Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    }
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) { $OutputDirectory = Join-Path $PSScriptRoot 'results' }
$exe = (Resolve-Path -LiteralPath $Executable).Path
if (-not (Test-Path -LiteralPath $WorkingDirectory -PathType Container)) {
    throw "Working directory not found: $WorkingDirectory"
}
if ($Samples -lt 1) { throw 'Samples must be at least 1' }
if ($WarmupSamples -lt 0) { throw 'WarmupSamples must not be negative' }
if ($ObservationSeconds -lt 0) { throw 'ObservationSeconds must not be negative' }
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
$totalIterations = $WarmupSamples + $Samples
for ($iteration = 1; $iteration -le $totalIterations; $iteration++) {
    $isWarmup = $iteration -le $WarmupSamples
    $sample = if ($isWarmup) { 0 } else { $iteration - $WarmupSamples }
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
    $windowUsage = Get-TreeUsage $process.Id

    if (-not $isWarmup -and $ObservationSeconds -gt 0 -and -not $process.HasExited) {
        $deadline = [DateTime]::UtcNow.AddSeconds($ObservationSeconds)
        while (-not $process.HasExited -and [DateTime]::UtcNow -lt $deadline) {
            $remainingMs = [math]::Max(1, [int](($deadline - [DateTime]::UtcNow).TotalMilliseconds))
            Start-Sleep -Milliseconds ([math]::Min(200, $remainingMs))
            $process.Refresh()
        }
    }
    $process.Refresh()
    $idleUsage = Get-TreeUsage $process.Id
    $rssMb = if ($process.HasExited) { $null } else { [math]::Round($process.WorkingSet64 / 1MB, 2) }
    $privateMb = if ($process.HasExited) { $null } else { [math]::Round($process.PrivateMemorySize64 / 1MB, 2) }
    $ok = ($null -ne $interactiveMs) -and (-not $process.HasExited)
    $exitCode = $null
    if ($process.HasExited) { $exitCode = $process.ExitCode }
    if (-not $process.HasExited) {
        Stop-ProcessTree $process.Id
        $process.WaitForExit(3000) | Out-Null
    }

    if ($isWarmup) {
        $warmupInteractive = if ($null -eq $interactiveMs) { $null } else { [math]::Round($interactiveMs, 2) }
        Write-Host ("Warmup {0}/{1}: ok={2} interactive={3} ms" -f $iteration, $WarmupSamples, $ok, $warmupInteractive)
        if (-not $ok) { throw 'Warmup launch failed' }
    } else {
        $rows += [pscustomobject]@{
            sample                    = $sample
            ok                        = $ok
            interactiveMs             = if ($null -eq $interactiveMs) { $null } else { [math]::Round($interactiveMs, 2) }
            workingSetMb              = $rssMb
            privateMemoryMb           = $privateMb
            windowTreeWorkingSetMb    = $windowUsage.workingSetMb
            windowTreePrivateMb       = $windowUsage.privateMemoryMb
            windowProcessCount        = $windowUsage.processCount
            idleTreeWorkingSetMb      = $idleUsage.workingSetMb
            idleTreePrivateMb         = $idleUsage.privateMemoryMb
            idleProcessCount          = $idleUsage.processCount
            exitCode                  = $exitCode
        }
        Write-Host ("Sample {0}/{1}: ok={2} interactive={3} ms idleTreeRss={4} MB processes={5}" -f $sample, $Samples, $ok, $rows[-1].interactiveMs, $rows[-1].idleTreeWorkingSetMb, $rows[-1].idleProcessCount)
    }
    Start-Sleep -Milliseconds $SettleMilliseconds
}

$okRows = @($rows | Where-Object { $_.ok })
$times = [double[]]@($okRows | ForEach-Object { $_.interactiveMs })
$rssValues = [double[]]@($okRows | ForEach-Object { $_.workingSetMb })
$privateValues = [double[]]@($okRows | ForEach-Object { $_.privateMemoryMb })
$windowTreeRssValues = [double[]]@($okRows | ForEach-Object { $_.windowTreeWorkingSetMb })
$idleTreeRssValues = [double[]]@($okRows | ForEach-Object { $_.idleTreeWorkingSetMb })
$idleTreePrivateValues = [double[]]@($okRows | ForEach-Object { $_.idleTreePrivateMb })
$idleProcessCounts = [double[]]@($okRows | ForEach-Object { $_.idleProcessCount })
$summary = [ordered]@{
    successfulSamples             = $okRows.Count
    totalSamples                  = $Samples
    medianInteractiveMs           = Get-Percentile $times 0.5
    p95InteractiveMs              = Get-Percentile $times 0.95
    medianWorkingSetMb            = Get-Percentile $rssValues 0.5
    medianPrivateMemoryMb         = Get-Percentile $privateValues 0.5
    medianWindowTreeWorkingSetMb  = Get-Percentile $windowTreeRssValues 0.5
    medianIdleTreeWorkingSetMb    = Get-Percentile $idleTreeRssValues 0.5
    medianIdleTreePrivateMb       = Get-Percentile $idleTreePrivateValues 0.5
    medianIdleProcessCount        = Get-Percentile $idleProcessCounts 0.5
}
$fileVersion = $null
try { $fileVersion = (Get-Item -LiteralPath $exe).VersionInfo.FileVersion } catch {}
$report = [ordered]@{
    schemaVersion = 2
    generatedAt   = (Get-Date).ToString('o')
    target        = [ordered]@{
        name             = $Name
        executable       = $exe
        fileVersion      = $fileVersion
        arguments        = $argumentTokens
        workingDirectory = (Resolve-Path -LiteralPath $WorkingDirectory).Path
        timeoutSeconds   = $TimeoutSeconds
        warmupSamples    = $WarmupSamples
        observationSeconds = $ObservationSeconds
    }
    host          = [ordered]@{
        name = (Get-HostLabel)
        os   = [System.Environment]::OSVersion.VersionString
        arch = (Get-ArchLabel)
    }
    measurement   = 'elapsed from Start-Process to first non-zero MainWindowHandle; process-tree working set/private bytes at window creation and after ObservationSeconds'
    summary       = $summary
    samples       = $rows
}
$timestamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$jsonPath = Join-Path $OutputDirectory "gui-startup-$Name-$timestamp.json"
$csvPath = Join-Path $OutputDirectory "gui-startup-$Name-$timestamp.csv"
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $jsonPath -Encoding UTF8
$rows | Export-Csv -NoTypeInformation -LiteralPath $csvPath -Encoding UTF8
Write-Host "Saved $jsonPath"
Write-Host "Saved $csvPath"
