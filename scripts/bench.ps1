# Runs the ignored `bench_*` tests in release and prints their BENCH lines.
# Usage: scripts\bench.ps1 [filter]   (e.g. scripts\bench.ps1 bench_hashing)
# FOLDERFOX_BENCH_DIR: where the data is generated (needs about 3 GB).
# $env:CARGO_PROFILE_RELEASE_LTO = "off" builds faster: note it in the results.
param([string]$Filter = "bench_")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not $env:FOLDERFOX_BENCH_DIR) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
    $env:FOLDERFOX_BENCH_DIR = Join-Path $target "bench-data"
}
New-Item -ItemType Directory -Force $env:FOLDERFOX_BENCH_DIR | Out-Null
# Nothing of the user's own profile is read or written.
$config = Join-Path ([IO.Path]::GetTempPath()) "folderfox-bench-config-$PID"
New-Item -ItemType Directory -Force $config | Out-Null
$env:FOLDERFOX_CONFIG_DIR = $config
Remove-Item Env:FOLDERFOX_PERF_LOG, Env:FOLDERFOX_DEBUG -ErrorAction SilentlyContinue
Push-Location $root
try {
    Write-Output "commit=$(git rev-parse --short HEAD)"
    # cargo writes progress to stderr, which "Stop" would treat as a failure.
    $ErrorActionPreference = "Continue"
    $log = Join-Path $config "bench.log"
    cargo test --release --locked -p folderfox -p folderfox-index -p folderfox-engine -p folderfox-media -p folderfox-services -p folderfox-git -p folderfox-convert -p folderfox-cloud --bin folderfox --lib -- $Filter --ignored --nocapture --test-threads=1 *> $log
    $status = $LASTEXITCODE
    Select-String -Path $log -Pattern 'BENCH(-SKIP)? .*' | ForEach-Object { $_.Matches[0].Value }
    if ($status -ne 0) { Get-Content $log -Tail 40 }
} finally {
    Pop-Location
    Remove-Item -Recurse -Force $config -ErrorAction SilentlyContinue
}
exit $status
