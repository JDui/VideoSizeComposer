$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$nodeBin = Join-Path $env:USERPROFILE ".cache\codex-runtimes\codex-primary-runtime\dependencies\node\bin"
if (Test-Path $nodeBin) {
  $env:PATH = "$nodeBin;$env:PATH"
}
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

$pnpm = "pnpm"
$codexPnpmCandidates = @(
  (Join-Path $env:USERPROFILE ".cache\codex-runtimes\codex-primary-runtime\dependencies\bin\pnpm.cmd"),
  (Join-Path $env:USERPROFILE ".cache\codex-runtimes\codex-primary-runtime\dependencies\bin\fallback\pnpm.cmd")
)
$codexPnpm = $codexPnpmCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if ($codexPnpm) {
  $pnpm = $codexPnpm
  # Tauri's beforeBuildCommand runs `pnpm build` in a child process.
  # Put the pnpm directory on PATH so that child process can resolve pnpm.
  $pnpmDir = Split-Path $codexPnpm
  $env:PATH = "$pnpmDir;$env:PATH"
}

$previousTargetDir = $env:CARGO_TARGET_DIR
Push-Location $root
try {
  if (!$env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = Join-Path ([IO.Path]::GetPathRoot($root)) "temp\VideoSizeComposer\cargo"
  } else {
    $env:CARGO_TARGET_DIR = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR)
  }
  & $pnpm install
  if ($LASTEXITCODE -ne 0) { throw "Dependency installation failed." }
  & $pnpm build:app
  if ($LASTEXITCODE -ne 0) { throw "Application build failed." }
  & cargo build --manifest-path "src-tauri\Cargo.toml" --release --features custom-protocol --bin vsc
  if ($LASTEXITCODE -ne 0) { throw "CLI build failed." }

  $portableRoot = Join-Path $root "dist"
  $portableDir = Join-Path $portableRoot "VideoSizeComposer"
  # Keep portable config, user LUTs and an already deployed Insta360 SDK.
  New-Item -ItemType Directory -Force -Path $portableDir | Out-Null

  $releaseDir = Join-Path $env:CARGO_TARGET_DIR "release"
  Copy-Item -LiteralPath (Join-Path $releaseDir "videosize-composer.exe") -Destination (Join-Path $portableDir "VideoSizeComposer.exe") -Force
  Copy-Item -LiteralPath (Join-Path $releaseDir "vsc.exe") -Destination (Join-Path $portableDir "vsc.exe") -Force
  $skillsDir = Join-Path $portableDir "skills"
  New-Item -ItemType Directory -Force -Path $skillsDir | Out-Null
  Copy-Item -LiteralPath "skills\video-size-composer" -Destination $skillsDir -Recurse -Force

  foreach ($tool in @("ffmpeg.exe", "ffprobe.exe")) {
    $destination = Join-Path $portableDir $tool
    $found = Get-Command $tool -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($found -and $found.Source -ne $destination) {
      Copy-Item -LiteralPath $found.Source -Destination $destination -Force
    } elseif (!(Test-Path -LiteralPath $destination -PathType Leaf)) {
      throw "$tool was not found on PATH or in the portable folder. Cannot inspect or encode video."
    }
  }

  $sdkSource = Join-Path $root "vendor\insta360"
  if (Test-Path -LiteralPath (Join-Path $sdkSource "MediaSDKTest.exe")) {
    $sdkDestination = Join-Path $portableDir "insta360"
    New-Item -ItemType Directory -Force -Path $sdkDestination | Out-Null
    Get-ChildItem -LiteralPath $sdkSource -Force | Copy-Item -Destination $sdkDestination -Recurse -Force
  }

  @"
VideoSize Composer Portable

Run VideoSizeComposer.exe directly.
For console or agent use, run vsc.exe --help. The matching skill is in skills/video-size-composer/.

This folder is portable. ffmpeg.exe and ffprobe.exe are bundled and required.
INSV export additionally requires the official Insta360 Desktop Media SDK.
Place its complete bin contents (MediaSDKTest.exe, DLLs, models/) in insta360/,
or select the SDK directory in application settings.
Windows requires Microsoft Edge WebView2 Runtime, which is normally already installed on Windows 10/11.
"@ | Set-Content -LiteralPath (Join-Path $portableDir "README-PORTABLE.txt") -Encoding UTF8

  Write-Host ""
  Write-Host "Portable build:"
  Write-Host $portableDir
} finally {
  $env:CARGO_TARGET_DIR = $previousTargetDir
  Pop-Location
}
