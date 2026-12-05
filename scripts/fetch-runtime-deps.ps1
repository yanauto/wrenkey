<#
.SYNOPSIS
    Fetches prebuilt Windows x64 runtime dependencies for WrenKey:
    - transcribe.cpp v0.5.2 (transcribe.dll + ggml DLLs) into vendor\transcribe\lib\
    - Optional llama-server.exe from ggml-org/llama.cpp into vendor\llama\

.PARAMETER Backend
    Compute backend for prebuilt libraries: "vulkan" (default, works across AMD/Intel/NVIDIA/CPU), "cuda", or "cpu".

.PARAMETER WithLlama
    Also download llama-server.exe and its companion DLLs into vendor\llama\.
#>
[CmdletBinding()]
param(
    [ValidateSet("vulkan", "cuda", "cpu")]
    [string]$Backend = "vulkan",
    [string]$TranscribeDir = "",
    [string]$LlamaDir = "",
    [switch]$WithLlama
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$TranscribeVersion = "0.5.2"
$ExpectedHeaderHash = "d550d6960224e260"

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
if ([string]::IsNullOrWhiteSpace($TranscribeDir)) {
    $TranscribeDir = Join-Path $RepoRoot "vendor\transcribe\lib"
}
if ([string]::IsNullOrWhiteSpace($LlamaDir)) {
    $LlamaDir = Join-Path $RepoRoot "vendor\llama"
}

$TranscribeSlug = if ($Backend -eq "cuda") {
    "windows-x86_64-cuda"
} else {
    "windows-x86_64-cpu-vulkan"
}
$TranscribeUrl = "https://github.com/handy-computer/transcribe.cpp/releases/download/v$TranscribeVersion/transcribe-native-$TranscribeVersion-$TranscribeSlug.tar.gz"

function Test-TranscribeValid {
    param([string]$Dir)
    $contract = Join-Path $Dir "contract.json"
    $dll = Join-Path $Dir "transcribe.dll"
    if (-not (Test-Path $contract) -or -not (Test-Path $dll)) {
        return $false
    }
    $raw = Get-Content -Raw -Path $contract
    return ($raw -match "`"version`":\s*`"$TranscribeVersion`"") -and ($raw -match "`"header_hash`":\s*`"$ExpectedHeaderHash`"")
}

New-Item -ItemType Directory -Force -Path $TranscribeDir | Out-Null

if (Test-TranscribeValid -Dir $TranscribeDir) {
    Write-Host "[fetch-runtime-deps] transcribe.cpp v$TranscribeVersion already verified at $TranscribeDir"
} else {
    $TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("wrenkey-transcribe-" + [System.Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null
    try {
        $Archive = Join-Path $TmpDir "transcribe.tar.gz"
        Write-Host "[fetch-runtime-deps] Downloading transcribe.cpp v$TranscribeVersion ($TranscribeSlug)..."
        Invoke-WebRequest -Uri $TranscribeUrl -OutFile $Archive -UseBasicParsing
        tar.exe -xzf $Archive -C $TmpDir

        $Extracted = Join-Path $TmpDir "transcribe-native-$TranscribeSlug"
        if (-not (Test-TranscribeValid -Dir $Extracted)) {
            throw "Extracted transcribe.cpp archive failed contract validation at $Extracted"
        }

        Copy-Item -Path (Join-Path $Extracted "*.dll") -Destination $TranscribeDir -Force
        Copy-Item -Path (Join-Path $Extracted "contract.json") -Destination $TranscribeDir -Force
        $LicensesDir = Join-Path $Extracted "licenses"
        if (Test-Path $LicensesDir) {
            Copy-Item -Path $LicensesDir -Destination (Join-Path $TranscribeDir "licenses") -Recurse -Force
        }
        Write-Host "[fetch-runtime-deps] Installed transcribe.cpp v$TranscribeVersion into $TranscribeDir"
    } finally {
        Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($WithLlama) {
    New-Item -ItemType Directory -Force -Path $LlamaDir | Out-Null
    $LlamaExe = Join-Path $LlamaDir "llama-server.exe"
    if (Test-Path $LlamaExe) {
        Write-Host "[fetch-runtime-deps] llama-server.exe already present at $LlamaExe"
    } else {
        $Headers = @{ "User-Agent" = "WrenKey-Build" }
        if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_TOKEN)) {
            $Headers["Authorization"] = "Bearer $($env:GITHUB_TOKEN)"
        }

        $Pattern = switch ($Backend) {
            "cuda"   { "bin-win-cuda-.*-x64\.zip$" }
            "cpu"    { "bin-win-cpu-x64\.zip$" }
            default  { "bin-win-vulkan-x64\.zip$" }
        }

        Write-Host "[fetch-runtime-deps] Resolving latest ggml-org/llama.cpp Windows release ($Backend)..."
        $Releases = Invoke-RestMethod -Uri "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10" -Headers $Headers
        $Asset = $null
        foreach ($Rel in $Releases) {
            if (-not $Rel.assets) { continue }
            $Asset = $Rel.assets | Where-Object { $_.name -match $Pattern } | Select-Object -First 1
            if ($Asset) { break }
        }
        if (-not $Asset) {
            # Fallback to CPU x64 build if GPU variant name changed
            foreach ($Rel in $Releases) {
                if (-not $Rel.assets) { continue }
                $Asset = $Rel.assets | Where-Object { $_.name -match "bin-win-cpu-x64\.zip$" } | Select-Object -First 1
                if ($Asset) { break }
            }
        }
        if (-not $Asset) {
            throw "Could not locate a matching Windows x64 llama.cpp release asset."
        }

        $TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("wrenkey-llama-" + [System.Guid]::NewGuid().ToString("N"))
        New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null
        try {
            $ZipPath = Join-Path $TmpDir $Asset.name
            Write-Host "[fetch-runtime-deps] Downloading $($Asset.browser_download_url)..."
            Invoke-WebRequest -Uri $Asset.browser_download_url -OutFile $ZipPath -UseBasicParsing
            Expand-Archive -Path $ZipPath -DestinationPath (Join-Path $TmpDir "out") -Force

            $ServerFile = Get-ChildItem -Path (Join-Path $TmpDir "out") -Filter "llama-server.exe" -Recurse | Select-Object -First 1
            if (-not $ServerFile) {
                throw "llama-server.exe was not found inside $($Asset.name)"
            }
            $BinDir = $ServerFile.DirectoryName
            Copy-Item -Path $ServerFile.FullName -Destination $LlamaExe -Force
            Get-ChildItem -Path $BinDir -Filter "*.dll" | ForEach-Object {
                Copy-Item -Path $_.FullName -Destination $LlamaDir -Force
            }
            Write-Host "[fetch-runtime-deps] Installed llama-server.exe into $LlamaDir"
        } finally {
            Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
