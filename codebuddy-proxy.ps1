# codebuddy-proxy launcher for Windows (mirrors freepi-proxy.ps1).
#
#   powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1        # checks + build
#   powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1 -Run   # + start
#
# The proxy reads the CodeBuddy IDE sign-in token from
# %APPDATA%\CodeBuddy CN\Local State + state.vscdb (DPAPI), so sign in to
# CodeBuddy CN once before first run. For keep-alive use Task Scheduler or NSSM.

param([switch]$Run)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

if (-not $env:PORT) { $env:PORT = '8791' }
if (-not $env:HOST) { $env:HOST = '127.0.0.1' }
if (-not $env:CODEBUDDY_PROXY_LOG) { $env:CODEBUDDY_PROXY_LOG = Join-Path $PSScriptRoot 'codebuddy-proxy.log' }
# if (-not $env:OPENAI_COMPAT_KEY) { $env:OPENAI_COMPAT_KEY = 'pick-a-secret' }

# --- checks -----------------------------------------------------------------
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    Write-Host 'cargo not found. Install Rust: winget install Rustlang.Rustup' -ForegroundColor Red
    exit 1
}

$ideDb = Join-Path $env:APPDATA 'CodeBuddy CN\User\globalStorage\state.vscdb'
if (-not (Test-Path $ideDb)) {
    Write-Host "CodeBuddy CN IDE state not found at $ideDb" -ForegroundColor Yellow
    Write-Host 'Sign in to CodeBuddy CN once, or set CODEBUDDY_ACCESS_TOKEN / CODEBUDDY_TOKEN_FILE.'
}

# --- build ------------------------------------------------------------------
Write-Host 'Building codebuddy-proxy (release)...'
cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $PSScriptRoot 'target\release\codebuddy-proxy.exe'
Write-Host "Built: $exe"

if ($Run) {
    Write-Host "Starting on http://$($env:HOST):$($env:PORT)/v1 (Ctrl+C to stop)"
    & $exe
} else {
    Write-Host 'Run with -Run to start, e.g.:'
    Write-Host "  powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1 -Run"
}
