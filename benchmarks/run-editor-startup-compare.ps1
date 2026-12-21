[CmdletBinding()]
param(
    [string]$RustCodeExecutable = '',
    [string]$RscodeExecutable = '',
    [string]$VsCodeExecutable = '',
    [Parameter(Mandatory = $true)][string]$WorkspaceFile,
    [string]$OutputDirectory = '',
    [string]$ProfileRoot = '',
    [int]$Samples = 5,
    [int]$WarmupSamples = 1,
    [int]$ObservationSeconds = 10,
    [int]$Rounds = 1,
    [int]$TimeoutSeconds = 30
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($RustCodeExecutable)) {
    $RustCodeExecutable = Join-Path $repoRoot 'target\release\rustcode.exe'
}
if (-not (Test-Path -LiteralPath $WorkspaceFile -PathType Leaf)) {
    throw "Workspace file not found: $WorkspaceFile"
}
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) { $OutputDirectory = Join-Path $PSScriptRoot 'results' }
if ([string]::IsNullOrWhiteSpace($ProfileRoot)) { $ProfileRoot = Join-Path ([System.IO.Path]::GetTempPath()) 'rustcode-benchmark-profiles' }
if ($Samples -lt 1 -or $Rounds -lt 1) { throw 'Samples and Rounds must be at least 1' }

$workspaceFile = (Resolve-Path -LiteralPath $WorkspaceFile).Path
$workspaceDirectory = Split-Path -Parent $workspaceFile
$runner = Join-Path $PSScriptRoot 'run-gui-startup.ps1'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$roundOutput = Join-Path $OutputDirectory "desktop-compare-$stamp"
$profileBase = Join-Path $ProfileRoot "desktop-compare-$stamp"
New-Item -ItemType Directory -Force -Path $roundOutput | Out-Null
New-Item -ItemType Directory -Force -Path $profileBase | Out-Null

function Get-HostLabel {
    $value = $env:COMPUTERNAME
    if (-not $value) { try { $value = (& hostname.exe 2>$null | Select-Object -First 1) } catch {} }
    if (-not $value) { $value = 'unknown' }
    return "$value".Trim()
}
function Get-ArchLabel {
    if ($env:PROCESSOR_ARCHITECTURE) { return $env:PROCESSOR_ARCHITECTURE }
    if ([Environment]::Is64BitOperatingSystem) { return 'x64' }
    return 'x86'
}
function Get-VersionLabel([string]$Executable) {
    try {
        $info = (Get-Item -LiteralPath $Executable).VersionInfo
        if ($info.ProductVersion) { return $info.ProductVersion }
        if ($info.FileVersion) { return $info.FileVersion }
    } catch {}
    return 'unknown'
}
function Get-Median([double[]]$values) {
    if ($values.Count -eq 0) { return $null }
    $sorted = $values | Sort-Object
    $mid = [int][math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2 -eq 1) { return [double]$sorted[$mid] }
    return ([double]$sorted[$mid - 1] + [double]$sorted[$mid]) / 2.0
}
function Get-Percentile([double[]]$values, [double]$fraction) {
    if ($values.Count -eq 0) { return $null }
    $sorted = $values | Sort-Object
    $index = [int][math]::Round(($sorted.Count - 1) * $fraction)
    return [double]$sorted[$index]
}

$targets = [ordered]@{}
if (Test-Path -LiteralPath $RustCodeExecutable -PathType Leaf) {
    $exe = (Resolve-Path -LiteralPath $RustCodeExecutable).Path
    $gitRevision = $null
    try { $gitRevision = (& git -C $repoRoot rev-parse --short HEAD 2>$null | Select-Object -First 1) } catch {}
    $targets['rustcode'] = [pscustomobject]@{
        name = 'rustcode'
        executable = $exe
        version = if ($gitRevision) { "0.1.0+$gitRevision" } else { Get-VersionLabel $exe }
    }
}
if (-not [string]::IsNullOrWhiteSpace($RscodeExecutable) -and (Test-Path -LiteralPath $RscodeExecutable -PathType Leaf)) {
    $exe = (Resolve-Path -LiteralPath $RscodeExecutable).Path
    $targets['rscode'] = [pscustomobject]@{ name = 'rscode'; executable = $exe; version = Get-VersionLabel $exe }
}
if (-not [string]::IsNullOrWhiteSpace($VsCodeExecutable) -and (Test-Path -LiteralPath $VsCodeExecutable -PathType Leaf)) {
    $exe = (Resolve-Path -LiteralPath $VsCodeExecutable).Path
    $targets['vscode'] = [pscustomobject]@{ name = 'vscode'; executable = $exe; version = Get-VersionLabel $exe }
}
if ($targets.Count -eq 0) { throw 'No editor executables were found' }

$order = @($targets.Keys)
$runs = @()
for ($round = 1; $round -le $Rounds; $round++) {
    $offset = ($round - 1) % $order.Count
    for ($position = 0; $position -lt $order.Count; $position++) {
        $name = $order[($position + $offset) % $order.Count]
        $target = $targets[$name]
        $profile = Join-Path $profileBase ("round-{0}-{1}" -f $round, $name)
        New-Item -ItemType Directory -Force -Path $profile | Out-Null
        if ($name -eq 'rustcode') {
            $configDir = Join-Path $profile 'config'
            New-Item -ItemType Directory -Force -Path $configDir | Out-Null
            $arguments = @('gui', $workspaceFile)
        } else {
            $userData = Join-Path $profile 'user-data'
            $extensions = Join-Path $profile 'extensions'
            New-Item -ItemType Directory -Force -Path $userData, $extensions | Out-Null
            $arguments = @(
                "--user-data-dir=$userData",
                "--extensions-dir=$extensions",
                '--disable-extensions',
                '--skip-welcome',
                '--skip-release-notes',
                '--disable-workspace-trust',
                $workspaceFile
            )
        }
        $argumentString = $arguments -join ','
        $before = @(Get-ChildItem -LiteralPath $roundOutput -Filter "gui-startup-$name-*.json" -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName })
        Write-Host ("Round {0}/{1} {2} ({3})" -f $round, $Rounds, $name, $target.version)
        $previousConfig = $env:RUSTCODE_CONFIG_DIR
        try {
            if ($name -eq 'rustcode') { $env:RUSTCODE_CONFIG_DIR = $configDir }
            & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $runner `
                -Name $name `
                -Executable $target.executable `
                -Arguments $argumentString `
                -WorkingDirectory $workspaceDirectory `
                -Samples $Samples `
                -WarmupSamples $WarmupSamples `
                -TimeoutSeconds $TimeoutSeconds `
                -ObservationSeconds $ObservationSeconds `
                -OutputDirectory $roundOutput | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "Benchmark runner failed for $name (exit $LASTEXITCODE)" }
        } finally {
            $env:RUSTCODE_CONFIG_DIR = $previousConfig
        }
        $newReport = Get-ChildItem -LiteralPath $roundOutput -Filter "gui-startup-$name-*.json" |
            Where-Object { $before -notcontains $_.FullName } |
            Sort-Object LastWriteTime |
            Select-Object -Last 1
        if (-not $newReport) { throw "No JSON report produced for $name" }
        $report = Get-Content -LiteralPath $newReport.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
        $runs += [pscustomobject]@{
            round = $round
            name = $name
            version = $target.version
            executable = $target.executable
            report = $newReport.FullName
            summary = $report.summary
        }
    }
}

$summaries = @()
foreach ($name in $order) {
    $targetRuns = @($runs | Where-Object { $_.name -eq $name })
    $okSamples = @()
    foreach ($run in $targetRuns) {
        $raw = Get-Content -LiteralPath $run.report -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($sample in @($raw.samples | Where-Object { $_.ok })) {
            $okSamples += [pscustomobject]@{
                interactiveMs = [double]$sample.interactiveMs
                windowTreeWorkingSetMb = [double]$sample.windowTreeWorkingSetMb
                idleTreeWorkingSetMb = [double]$sample.idleTreeWorkingSetMb
                idleTreePrivateMb = [double]$sample.idleTreePrivateMb
                idleProcessCount = [double]$sample.idleProcessCount
            }
        }
    }
    $interactive = [double[]]@($okSamples | ForEach-Object { $_.interactiveMs })
    $windowTree = [double[]]@($okSamples | ForEach-Object { $_.windowTreeWorkingSetMb })
    $idleTree = [double[]]@($okSamples | ForEach-Object { $_.idleTreeWorkingSetMb })
    $idlePrivate = [double[]]@($okSamples | ForEach-Object { $_.idleTreePrivateMb })
    $processCounts = [double[]]@($okSamples | ForEach-Object { $_.idleProcessCount })
    $totalSamples = $targetRuns.Count * $Samples
    $summaries += [ordered]@{
        name = $name
        version = $targets[$name].version
        executable = $targets[$name].executable
        successfulSamples = $okSamples.Count
        totalSamples = $totalSamples
        medianInteractiveMs = Get-Median $interactive
        p95InteractiveMs = Get-Percentile $interactive 0.95
        medianWindowTreeWorkingSetMb = Get-Median $windowTree
        medianIdleTreeWorkingSetMb = Get-Median $idleTree
        medianIdleTreePrivateMb = Get-Median $idlePrivate
        medianIdleProcessCount = Get-Median $processCounts
    }
}

$cpu = $null
try { $cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name) } catch {}
$aggregate = [ordered]@{
    schemaVersion = 1
    generatedAt = (Get-Date).ToString('o')
    host = [ordered]@{
        name = (Get-HostLabel)
        os = [System.Environment]::OSVersion.VersionString
        arch = (Get-ArchLabel)
        cpu = $cpu
    }
    methodology = [ordered]@{
        workspaceFile = $workspaceFile
        workspaceDirectory = $workspaceDirectory
        samplesPerRound = $Samples
        warmupSamplesPerRound = $WarmupSamples
        observationSeconds = $ObservationSeconds
        rounds = $Rounds
        rotation = 'editor order rotates each round'
        editor_flags = @('--disable-extensions', '--skip-welcome', '--skip-release-notes', '--disable-workspace-trust')
        metrics = @('time to first non-zero MainWindowHandle', 'process-tree working set at window creation', 'process-tree working set/private bytes and process count after observation window')
        caveat = 'These are warm-cache startup and idle-memory measurements, not typing latency, editing throughput, LSP latency or long-session memory.'
    }
    summaries = $summaries
    runs = $runs
}
$jsonPath = Join-Path $roundOutput "comparison.json"
$csvPath = Join-Path $roundOutput "comparison-summary.csv"
$aggregate | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $jsonPath -Encoding UTF8
$summaries | ForEach-Object { [pscustomobject]$_ } | Export-Csv -NoTypeInformation -LiteralPath $csvPath -Encoding UTF8
Write-Host "Saved $jsonPath"
Write-Host "Saved $csvPath"
