# build.ps1 - Dong goi TRUONGPHATDPI (ban Rust) thanh mot file EXE duy nhat.
#
#   .\build.ps1              # build release
#   .\build.ps1 -Selftest    # build roi chay kiem chung (can admin)
#
# Lan dau tien script se cai Rust toolchain + MinGW neu chua co.

param(
    [switch]$Selftest,
    [switch]$Clean
)

$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $here

function Step($n, $msg) { Write-Host ""; Write-Host "[$n] $msg" -ForegroundColor Cyan }
function Ok($msg)  { Write-Host "    OK   $msg" -ForegroundColor Green }
function Warn($msg){ Write-Host "    !    $msg" -ForegroundColor Yellow }
function Die($msg) { Write-Host "    LOI  $msg" -ForegroundColor Red; exit 1 }

Write-Host "=" * 66
Write-Host "  BUILD TRUONGPHATDPI (Rust)" -ForegroundColor White
Write-Host "=" * 66

# ---------------------------------------------------------------------------
Step 1 "Kiem tra toolchain"

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    $cargoExe = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
    if (Test-Path $cargoExe) {
        $env:PATH = "$(Join-Path $env:USERPROFILE '.cargo\bin');$env:PATH"
        $cargo = Get-Command cargo
    }
}
if (-not $cargo) {
    Warn "Chua co Rust. Dang cai (per-user, khong can admin)..."
    $init = Join-Path $env:TEMP "rustup-init.exe"
    Invoke-WebRequest -Uri "https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-gnu/rustup-init.exe" -OutFile $init -UseBasicParsing
    & $init -y --default-host x86_64-pc-windows-gnu --profile minimal --no-modify-path
    $env:PATH = "$(Join-Path $env:USERPROFILE '.cargo\bin');$env:PATH"
}
Ok "cargo $((cargo --version) -replace 'cargo ','')"

# MinGW lam linker
$mingw = Join-Path $env:USERPROFILE "mingw64\bin"
$gcc = if (Test-Path (Join-Path $mingw "gcc.exe")) { Join-Path $mingw "gcc.exe" }
       else { (Get-Command gcc.exe -ErrorAction SilentlyContinue).Source }

if (-not $gcc) {
    Warn "Chua co MinGW-w64. Dang tai (~264 MB)..."
    $zip = Join-Path $env:TEMP "mingw.zip"
    $url = "https://github.com/brechtsanders/winlibs_mingw/releases/download/16.2.0posix-23.1.3-14.0.0-ucrt-r3/winlibs-x86_64-posix-seh-gcc-16.2.0-mingw-w64ucrt-14.0.0-r3.zip"
    Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
    $tmp = Join-Path $env:TEMP "mingw_extract"
    if (Test-Path $tmp) { Remove-Item $tmp -Recurse -Force }
    Expand-Archive -Path $zip -DestinationPath $tmp -Force
    $inner = Get-ChildItem $tmp -Directory | Select-Object -First 1
    $dst = Join-Path $env:USERPROFILE "mingw64"
    if (Test-Path $dst) { Remove-Item $dst -Recurse -Force }
    Move-Item $inner.FullName $dst
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item $zip -Force -ErrorAction SilentlyContinue
    $gcc = Join-Path $dst "bin\gcc.exe"
}
$mingwBin = Split-Path -Parent $gcc
$env:PATH = "$mingwBin;$env:PATH"
Ok "MinGW $((& $gcc --version | Select-Object -First 1))"

# Cau hinh linker cho cargo (neu chua co)
$cfgPath = Join-Path $env:USERPROFILE ".cargo\config.toml"
$linker = ($gcc -replace '\\', '/')
$cfg = @"
[target.x86_64-pc-windows-gnu]
linker = "$linker"
ar = "$($linker -replace 'gcc\.exe$','ar.exe')"
"@
if (-not (Test-Path $cfgPath) -or -not (Select-String -Path $cfgPath -Pattern "x86_64-pc-windows-gnu" -Quiet)) {
    Set-Content $cfgPath $cfg -Encoding utf8
    Ok "da ghi cau hinh linker"
} else {
    Ok "cau hinh linker da co"
}

# ---------------------------------------------------------------------------
Step 2 "Kiem tra tai nguyen nhung"

$need = @{
    "assets\sonicdpi.exe"  = "engine DPI (build tu repo sonicdpi)"
    "assets\WinDivert.dll" = "WinDivert (LGPL, dong goi dong)"
    "assets\WinDivert64.sys" = "driver WinDivert"
    "assets\steam.toml"    = "profile Steam"
    "assets\dpi.ico"       = "icon"
    "assets\app.rc"        = "icon + version info"
}
foreach ($k in $need.Keys) {
    if (Test-Path $k) { Ok "$k  ($([math]::Round((Get-Item $k).Length/1KB,0)) KB)" }
    else { Die "thieu $k — $($need[$k])" }
}

# ---------------------------------------------------------------------------
Step 3 "Build"

if ($Clean) {
    Remove-Item "target" -Recurse -Force -ErrorAction SilentlyContinue
    Ok "da xoa target/"
}

cargo build --release
if ($LASTEXITCODE -ne 0) { Die "cargo build that bai" }

$exe = "target\release\truongphatdpi.exe"
if (-not (Test-Path $exe)) { Die "khong thay EXE" }
$mb = [math]::Round((Get-Item $exe).Length / 1MB, 2)
Ok "$exe  ($mb MB)"

# ---------------------------------------------------------------------------
Step 4 "Kiem tra ket qua"

$bytes = [System.IO.File]::ReadAllBytes((Resolve-Path $exe))
$ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
if ($ascii.Contains("TRUONGPHATCOMPUTER")) { Ok "co version info" } else { Warn "thieu version info" }

# icon + version nam trong .rsrc; chi bao khong co neu thieu han
if ($bytes.Length -gt 5MB) { Ok "tai nguyen nhung san co ve day du" }

if ($Selftest) {
    Write-Host ""
    Write-Host "Chay selftest (can quyen Administrator)..." -ForegroundColor Yellow
    & $exe --selftest
}

Write-Host ""
Write-Host "=" * 66
Write-Host "  XONG — $exe" -ForegroundColor Green
Write-Host "=" * 66
Write-Host ""
Write-Host "  Chay thu:  .\$exe"
Write-Host "  (double-click se hien UAC vi can quyen admin)"
