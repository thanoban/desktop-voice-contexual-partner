$ErrorActionPreference = "Stop"

$repositoryRoot = Split-Path -Parent $PSScriptRoot
$jsonFiles = Get-ChildItem -Path (Join-Path $repositoryRoot "contracts") -Recurse -File -Filter *.json

if ($jsonFiles.Count -eq 0) {
    throw "No contract JSON files were found."
}

foreach ($jsonFile in $jsonFiles) {
    $null = Get-Content -Raw -LiteralPath $jsonFile.FullName | ConvertFrom-Json
}

$event = Get-Content -Raw -LiteralPath (Join-Path $repositoryRoot "contracts/fixtures/event.turn_started.json") | ConvertFrom-Json
if ($event.schema_version -ne 1 -or $event.kind -ne "turn.started") {
    throw "The turn-started event fixture does not match contract version 1."
}

$request = Get-Content -Raw -LiteralPath (Join-Path $repositoryRoot "contracts/fixtures/execution.request.json") | ConvertFrom-Json
if (-not $request.id -or -not $request.capability_id -or $request.ancestry.Count -gt 3) {
    throw "The execution request fixture violates required contract invariants."
}

# Download manifest invariants (S0.4): the contract fixture and the manifest
# embedded by src-tauri/src/commands/setup.rs. Rust unit tests apply the same rules.
function Assert-DownloadManifest([string]$Path) {
    $manifest = Get-Content -Raw -LiteralPath $Path | ConvertFrom-Json
    if ($manifest.schema_version -ne 1 -or $manifest.artifacts.Count -eq 0) {
        throw "$Path is not a version 1 download manifest with artifacts."
    }
    $ids = @{}
    foreach ($artifact in $manifest.artifacts) {
        $label = "$Path artifact '$($artifact.id)'"
        if ($ids.ContainsKey($artifact.id)) { throw "$label is duplicated." }
        $ids[$artifact.id] = $true
        if ($artifact.url -notmatch '^https://' -or $artifact.url -match '/latest/|/resolve/main/') {
            throw "$label must use a pinned https URL."
        }
        if ($artifact.size_bytes -le 0) { throw "$label needs a positive size_bytes." }
        if ($null -eq $artifact.sha256) {
            if ([string]::IsNullOrWhiteSpace($artifact.sha256_note)) { throw "$label has no sha256 and no reason." }
        } elseif ($artifact.sha256 -cnotmatch '^[0-9a-f]{64}$' -or -not $artifact.sha256_source) {
            throw "$label has an invalid sha256 or no sha256_source."
        }
        if ([string]::IsNullOrWhiteSpace($artifact.license)) { throw "$label has no license." }
        if ($artifact.acquisition -eq "download") {
            if ([string]::IsNullOrWhiteSpace($artifact.install_path) -or $artifact.install_path -match '^[/\\]|\.\.|:') {
                throw "$label needs a safe relative install_path."
            }
            if (($artifact.kind -eq "archive") -ne ($null -ne $artifact.archive)) {
                throw "$label archive limits must be present exactly for archives."
            }
        }
    }
    return $manifest.artifacts.Count
}

$fixtureCount = Assert-DownloadManifest (Join-Path $repositoryRoot "contracts/fixtures/download-manifest.sample.json")
$embeddedCount = Assert-DownloadManifest (Join-Path $repositoryRoot "src-tauri/resources/download-manifest.json")

Write-Output "Validated download manifests ($fixtureCount fixture, $embeddedCount embedded artifacts)."

Write-Output "Validated $($jsonFiles.Count) contract JSON files."
