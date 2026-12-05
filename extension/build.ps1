#requires -Version 5.1
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$src = Join-Path $root "src"
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$targets = @(
  @{ Dir = "dist-chrome"; Manifest = "manifest.chrome.json"; Package = "lanlink-chrome.zip" },
  @{ Dir = "dist-zen"; Manifest = "manifest.zen.json"; Package = "lanlink-zen.xpi" }
)

foreach ($target in $targets) {
  $out = Join-Path $root $target.Dir
  if (Test-Path $out) {
    Remove-Item $out -Recurse -Force
  }
  New-Item -ItemType Directory -Path $out | Out-Null
  Copy-Item (Join-Path $src "*") $out -Recurse -Force

  $manifest = Join-Path $root ("manifests\" + $target.Manifest)
  Get-Content -Raw $manifest | ConvertFrom-Json | Out-Null
  Copy-Item $manifest (Join-Path $out "manifest.json")

  $package = Join-Path $root $target.Package
  if (Test-Path $package) {
    Remove-Item $package -Force
  }
  $stream = [System.IO.File]::Open($package, [System.IO.FileMode]::Create)
  try {
    $archive = New-Object System.IO.Compression.ZipArchive($stream, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
      Get-ChildItem -Path $out -Recurse -File | ForEach-Object {
        $relative = $_.FullName.Substring($out.Length + 1).Replace('\', '/')
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
          $archive,
          $_.FullName,
          $relative,
          [System.IO.Compression.CompressionLevel]::Optimal
        ) | Out-Null
      }
    } finally {
      $archive.Dispose()
    }
  } finally {
    $stream.Dispose()
  }
  Write-Host "built $($target.Dir) -> $($target.Package)"
}

$chromeManifest = Get-Content -Raw (Join-Path $root "manifests\manifest.chrome.json") | ConvertFrom-Json
$der = [Convert]::FromBase64String([string]$chromeManifest.key)
$sha = [System.Security.Cryptography.SHA256]::Create().ComputeHash($der)
$id = -join ($sha[0..15] | ForEach-Object {
  [char](97 + ($_ -shr 4))
  [char](97 + ($_ -band 15))
})
if ($id -ne "lkkinnknbimnkdlimlglkpclhlpbmdfi") {
  throw "Chrome key/ID mismatch: $id"
}
Write-Host "Chrome ID: $id"
