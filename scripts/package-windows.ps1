[CmdletBinding()]
param(
    [string]$Version = 'v0.1.0-preview.1',
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$dist = Join-Path $repo 'dist'
$stageName = "RustCode-$Version-windows-x64"
$stage = Join-Path $dist $stageName

if (-not $SkipBuild) {
    Push-Location $repo
    try {
        cargo build --release -p rc-app --features gui
        if ($LASTEXITCODE -ne 0) {
            throw 'cargo build failed'
        }
    }
    finally {
        Pop-Location
    }
}

$exe = Join-Path $repo 'target\release\rustcode.exe'
if (-not (Test-Path -LiteralPath $exe)) {
    throw "release executable not found: $exe"
}

New-Item -ItemType Directory -Path $dist -Force | Out-Null
if (Test-Path -LiteralPath $stage) {
    $resolvedStage = (Resolve-Path -LiteralPath $stage).Path
    $resolvedDist = (Resolve-Path -LiteralPath $dist).Path
    if (-not $resolvedStage.StartsWith($resolvedDist + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        throw "refusing to remove staging directory outside dist: $resolvedStage"
    }
    Remove-Item -LiteralPath $resolvedStage -Recurse -Force
}

New-Item -ItemType Directory -Path $stage -Force | Out-Null
Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'rustcode.exe')
foreach ($name in @('README.md', 'README.zh-CN.md', 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD_PARTY_NOTICES.md')) {
    $source = Join-Path $repo $name
    if (Test-Path -LiteralPath $source) {
        Copy-Item -LiteralPath $source -Destination (Join-Path $stage $name)
    }
}
Copy-Item -LiteralPath (Join-Path $repo 'docs') -Destination (Join-Path $stage 'docs') -Recurse
New-Item -ItemType Directory -Path (Join-Path $stage 'examples') -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $repo 'examples\demo-workspace') -Destination (Join-Path $stage 'examples\demo-workspace') -Recurse

$zip = Join-Path $dist "$stageName.zip"
if (Test-Path -LiteralPath $zip) {
    Remove-Item -LiteralPath $zip -Force
}
Compress-Archive -LiteralPath $stage -DestinationPath $zip -CompressionLevel Optimal

$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
$checksum = Join-Path $dist "$stageName.zip.sha256"
Set-Content -LiteralPath $checksum -Value "$hash  $stageName.zip" -Encoding Ascii

$sizeMb = [Math]::Round((Get-Item -LiteralPath $zip).Length / 1MB, 2)
Write-Output "Package: $zip"
Write-Output "SHA256:  $checksum"
Write-Output "Size:    ${sizeMb} MB"
