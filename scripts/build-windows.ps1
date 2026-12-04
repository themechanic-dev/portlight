# Builds Portlight for Windows on the build VM (320): pltsnet.dll (Go, with llvm-mingw for cgo),
# portlight-agent.exe, pl_client.dll and portlight-mcp.exe (Rust, MSVC) into out\windows, then the app
# (Flutter, M8) into app\build\windows\x64\runner\Release, then the two installers (Inno Setup, M9) into
# out\windows. The tools are in W:\tools (C:\setup\setup.ps1, C:\setup\flutter.ps1, Inno Setup in W:\tools\inno).
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 [-Profile release|dist]
param([string]$Profile = 'release')
# Native programs write their progress to stderr: Windows PowerShell 5.1 would take that as an error with
# 'Stop' (19/11/2026). Each step's exit code is checked instead.
$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'out\windows'
New-Item -ItemType Directory -Force $out | Out-Null
$env:RUSTUP_HOME = 'W:\tools\rustup'; $env:CARGO_HOME = 'W:\tools\cargo'
$env:GOPATH = 'W:\tools\gopath'; $env:GOCACHE = 'W:\tools\gocache'
$env:Path = "W:\tools\cargo\bin;W:\tools\go\bin;W:\tools\llvm-mingw\bin;C:\Program Files\Git\cmd;$env:Path"
# No folder of the build VM inside the programs (30/11/2026: W:\tools\cargo\registry\src\... in their panic
# messages), as scripts/build.sh does on Linux: the dependencies' and the sources' paths are written short.
# RUSTFLAGS takes the place of .cargo/config.toml's rustflags, so the static C runtime is said here again: without
# it the programs wanted VCRUNTIME140.dll and did not start on a clean Windows (02/12/2026, as on 19/11).
$env:RUSTFLAGS = ("$env:RUSTFLAGS -C target-feature=+crt-static --remap-path-prefix=$($env:CARGO_HOME)=/cargo --remap-path-prefix=$root=/portlight").Trim()

Write-Host '== Go: pltsnet.dll'
Push-Location (Join-Path $root 'go\pltsnet')
$env:CGO_ENABLED = '1'; $env:CC = 'x86_64-w64-mingw32-gcc'; $env:GOOS = 'windows'; $env:GOARCH = 'amd64'
# Tailscale's version, as it shows in the admin console: a Windows DLL has no Go build info, so without the
# stamp it said "1.104.7-ERR-BuildInfo" (28/11/2026).
$ts = (Select-String -Path go.mod -Pattern '^require tailscale\.com v(\S+)').Matches[0].Groups[1].Value
if (-not $ts) { throw 'tailscale.com version not found in go.mod' }
go build -trimpath -buildmode=c-shared -ldflags="-s -w -X tailscale.com/version.longStamp=$ts -X tailscale.com/version.shortStamp=$ts" -o (Join-Path $out 'pltsnet.dll') .
if ($LASTEXITCODE -ne 0) { throw "go build: $LASTEXITCODE" }
Pop-Location
Remove-Item (Join-Path $out 'pltsnet.h') -ErrorAction SilentlyContinue
# The C compiler for Go only: the Rust crates' C parts are built with MSVC.
Remove-Item Env:CC, Env:CGO_ENABLED, Env:GOOS, Env:GOARCH -ErrorAction SilentlyContinue

# C built by CMake (libopus) with the static C runtime, as the Rust side (scripts\windows-static-crt.cmake).
$env:CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_msvc = Join-Path $root 'scripts\windows-static-crt.cmake'
# CMake itself: the one of the Visual Studio Build Tools when none is on the PATH (02/12/2026: a clean build of
# libopus stopped at "is cmake not installed?"; until then it had only been built once, from a shell that had it).
if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) {
  $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
  $cmake = & $vswhere -latest -products * -find '**\CMake\bin\cmake.exe' | Select-Object -First 1
  if (-not $cmake) { throw 'cmake not found: Visual Studio Build Tools with "C++ CMake tools for Windows"' }
  $env:Path = "$(Split-Path -Parent $cmake);$env:Path"
}

Write-Host '== Rust: tests, then portlight-agent.exe'
Push-Location $root
# Tests in the same profile as the program: its dependencies are built once, not twice.
cargo test -q --profile $Profile -p pl-proto -p pl-audio -p pl-agent
if ($LASTEXITCODE -ne 0) { throw "cargo test: $LASTEXITCODE" }
cargo build -q -p pl-agent --profile $Profile
if ($LASTEXITCODE -ne 0) { throw "cargo build: $LASTEXITCODE" }
Copy-Item "target\$Profile\pl-agent.exe" (Join-Path $out 'portlight-agent.exe') -Force

# The app's core apart from the agent: built together, Cargo would give both the same features (as on Linux).
Write-Host '== Rust: the app core (pl_client.dll) and Claude''s bridge (portlight-mcp.exe)'
cargo test -q --profile $Profile -p pl-client
if ($LASTEXITCODE -ne 0) { throw "cargo test pl-client: $LASTEXITCODE" }
cargo build -q -p pl-client --lib --bin portlight-mcp --profile $Profile
if ($LASTEXITCODE -ne 0) { throw "cargo build pl-client: $LASTEXITCODE" }
Copy-Item "target\$Profile\pl_client.dll" (Join-Path $out 'pl_client.dll') -Force
Copy-Item "target\$Profile\portlight-mcp.exe" (Join-Path $out 'portlight-mcp.exe') -Force

# The app's updater (Phase 3): a scheduled task runs it as SYSTEM every 15 minutes.
Write-Host '== Rust: the updater (portlight-update.exe)'
cargo test -q --profile $Profile -p pl-update
if ($LASTEXITCODE -ne 0) { throw "cargo test pl-update: $LASTEXITCODE" }
cargo build -q -p pl-update --bin portlight-update --profile $Profile
if ($LASTEXITCODE -ne 0) { throw "cargo build pl-update: $LASTEXITCODE" }
Copy-Item "target\$Profile\portlight-update.exe" (Join-Path $out 'portlight-update.exe') -Force
Pop-Location

Write-Host '== Flutter: the app'
$env:PUB_CACHE = 'W:\tools\pub-cache'
$env:Path = "W:\tools\flutter\bin;$env:Path"
Push-Location (Join-Path $root 'app')
# The version in portlight.exe's own details is the workspace's (it was the pubspec's 1.0.0+1, ΓΝΩΣΤΑ-BUG 27/11/2026),
# and the build number grows with it as Android's: MAJOR*1000000 + MINOR*1000 + PATCH.
$appVersion = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$v = $appVersion.Split('.') | ForEach-Object { [int]($_ -replace '[^0-9].*$', '') }
$buildNumber = $v[0] * 1000000 + $v[1] * 1000 + $v[2]
flutter build windows --release --build-name $appVersion --build-number $buildNumber
if ($LASTEXITCODE -ne 0) { throw "flutter build windows: $LASTEXITCODE" }
Pop-Location
Get-ChildItem (Join-Path $root 'app\build\windows\x64\runner\Release') | Select-Object Name, Length | Format-Table

Write-Host '== Inno Setup: the installers (M9)'
# Inno Setup 7 (free) in W:\tools\inno; the version is the workspace's, as in the Linux packages.
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
foreach ($iss in 'portlight.iss', 'portlight-agent.iss') {
  & 'W:\tools\inno\ISCC.exe' /Q "/DAppVersion=$version" (Join-Path $root "packaging\windows\$iss")
  if ($LASTEXITCODE -ne 0) { throw "ISCC ${iss}: $LASTEXITCODE" }
}

Write-Host '== done'
Get-ChildItem $out | Select-Object Name, Length | Format-Table
