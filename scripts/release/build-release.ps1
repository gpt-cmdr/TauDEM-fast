# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.4
[CmdletBinding()]
param(
    [string]$OutputDir = (Join-Path $PSScriptRoot '../../dist'),
    [switch]$ChecksumsOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$manifest = Join-Path $root 'rust/Cargo.toml'
$target = 'x86_64-pc-windows-msvc'
$toolchain = '+1.99.1'
$revision = git -C $root rev-parse --verify HEAD
$epoch = git -C $root show -s --format=%ct $revision
if (git -C $root status --porcelain --untracked-files=normal) {
    throw 'Build release assets from a clean checkout.'
}

$metadata = cargo $toolchain metadata --manifest-path $manifest --no-deps --locked --format-version 1 |
    ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -eq 'taudem-fast').version
$targetDir = $metadata.target_directory
$output = (New-Item -ItemType Directory -Path $OutputDir -Force).FullName
$name = "taudem-fast-v$version"
if ($ChecksumsOnly) {
    $assetNames = @(
        "$name-$target.zip"
        "$name-x86_64-unknown-linux-musl.tar.gz"
        "$name-source.tar.gz"
    )
    $lines = foreach ($asset in $assetNames) {
        $digest = Get-FileHash -LiteralPath (Join-Path $output $asset) -Algorithm SHA256
        "$($digest.Hash.ToLowerInvariant())  $asset"
    }
    $checksums = Join-Path $output "SHA256SUMS"
    [IO.File]::WriteAllText($checksums, ($lines -join "`n") + "`n", [Text.Encoding]::ASCII)
    Get-Content -LiteralPath $checksums
    return
}
$archive = Join-Path $output "$name-$target.zip"

$previousFlags = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
$previousRevision = $env:TAUDEM_FAST_GIT_SHA
try {
    $env:TAUDEM_FAST_GIT_SHA = $revision
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = "$previousFlags -C target-feature=+crt-static".Trim()
    cargo $toolchain build --manifest-path $manifest --release --locked --target $target
    cargo $toolchain test --manifest-path $manifest --release --locked --target $target
} finally {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = $previousFlags
    $env:TAUDEM_FAST_GIT_SHA = $previousRevision
}
$exe = Join-Path $targetDir "$target/release/taudem-fast.exe"
if ((& $exe --version) -ne "taudem-fast $version") {
    throw 'Unexpected version reported by the built executable.'
}

Add-Type -AssemblyName System.IO.Compression
$timestamp = [DateTimeOffset]::FromUnixTimeSeconds([long]$epoch)
$tempArchive = "$archive.$([Guid]::NewGuid().ToString('N')).tmp"
$files = [ordered]@{
    'LICENSE' = Join-Path $root 'LICENSE'
    'UPSTREAM-LICENSE.txt' = Join-Path $root 'license.txt'
    'license.txt' = Join-Path $root 'license.txt'
    'THIRD_PARTY_NOTICES.md' = Join-Path $root 'THIRD_PARTY_NOTICES.md'
    'licenses/taudem-fast-terrio/LICENSE' = Join-Path $root 'licenses/taudem-fast-terrio/LICENSE'
    'licenses/taudem-fast-terrio/NOTICE' = Join-Path $root 'licenses/taudem-fast-terrio/NOTICE'
    'licenses/lz4_flex-0.14.2/LICENSE' = Join-Path $root 'licenses/lz4_flex-0.14.2/LICENSE'
    'licenses/snap-1.1.2/COPYING' = Join-Path $root 'licenses/snap-1.1.2/COPYING'
    'licenses/arrow-59.3.3/NOTICE.txt' = Join-Path $root 'licenses/arrow-59.3.3/NOTICE.txt'
    'licenses/arrow-array-59.3.3/LICENSE-MIT' = Join-Path $root 'licenses/arrow-array-59.3.3/LICENSE-MIT'
    'licenses/brotli-8.0.4/LICENSE.BSD-3-Clause' = Join-Path $root 'licenses/brotli-8.0.4/LICENSE.BSD-3-Clause'
    'licenses/brotli-8.0.4/LICENSE.MIT' = Join-Path $root 'licenses/brotli-8.0.4/LICENSE.MIT'
    'licenses/encoding_rs-0.8.44/COPYRIGHT' = Join-Path $root 'licenses/encoding_rs-0.8.44/COPYRIGHT'
    'licenses/encoding_rs-0.8.44/LICENSE-WHATWG' = Join-Path $root 'licenses/encoding_rs-0.8.44/LICENSE-WHATWG'
    'licenses/jpeg-encoder-0.7.1/LICENSE-IJG' = Join-Path $root 'licenses/jpeg-encoder-0.7.1/LICENSE-IJG'
    'taudem-fast.exe' = $exe
}
try {
    $zip = [IO.Compression.ZipFile]::Open($tempArchive, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($file in $files.GetEnumerator()) {
            $entry = $zip.CreateEntry($file.Key, [IO.Compression.CompressionLevel]::Optimal)
            $entry.LastWriteTime = $timestamp
            $source = [IO.File]::OpenRead($file.Value)
            try {
                $destination = $entry.Open()
                try {
                    $source.CopyTo($destination)
                } finally {
                    $destination.Dispose()
                }
            } finally {
                $source.Dispose()
            }
        }
        $entry = $zip.CreateEntry('SOURCE.txt')
        $entry.LastWriteTime = $timestamp
        $writer = [IO.StreamWriter]::new($entry.Open())
        try {
            $writer.Write("TauDEM-fast $version ($target)`n")
            $writer.Write("Revision $revision`n")
            $writer.Write("Corresponding source and third-party notices`n")
            $writer.Write("https://github.com/gpt-cmdr/TauDEM-fast/releases/download/v$version/taudem-fast-v$version-source.tar.gz`n")
        } finally {
            $writer.Dispose()
        }
    } finally {
        $zip.Dispose()
    }
    Move-Item -LiteralPath $tempArchive -Destination $archive -Force
} finally {
    if (Test-Path -LiteralPath $tempArchive) {
        Remove-Item -LiteralPath $tempArchive
    }
}

Get-Item -LiteralPath $archive | Select-Object Name, Length
Get-FileHash -LiteralPath $archive -Algorithm SHA256
