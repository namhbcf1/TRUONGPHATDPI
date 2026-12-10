# Doi so phien ban o MOI noi mot lan: Cargo.toml + assets/app.rc (+ README neu co).
#
#   .\scripts\bump-version.ps1 1.0.1
#   git commit -am "v1.0.1" ; git tag v1.0.1 ; git push --tags
#
# Sau khi push tag, GitHub Actions build va tao Release kem EXE.

param(
    [Parameter(Mandatory = $true)][string]$Version
)

$ErrorActionPreference = "Stop"
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Version phai dang X.Y.Z (vi du 1.0.1)"
}
$here = Split-Path -Parent $PSScriptRoot
$parts = $Version.Split('.')
$v4 = "$($parts[0]),$($parts[1]),$($parts[2]),0"

# --- Cargo.toml ---
$cargo = Join-Path $here 'Cargo.toml'
$text = Get-Content $cargo -Raw
$new = $text -replace '(?m)^version\s*=\s*"[^"]+"', "version = `"$Version`""
if ($new -eq $text) { throw "khong thay dong version trong Cargo.toml" }
[System.IO.File]::WriteAllText($cargo, $new, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "OK  Cargo.toml -> $Version"

# --- assets/app.rc (FILEVERSION + PRODUCTVERSION + 2 x VALUE) ---
$rc = Join-Path $here 'assets\app.rc'
$text = Get-Content $rc -Raw
$new = $text `
    -replace '(?m)^FILEVERSION\s+[\d,]+', "FILEVERSION     $v4" `
    -replace '(?m)^PRODUCTVERSION\s+[\d,]+', "PRODUCTVERSION  $v4" `
    -replace '(?m)(VALUE "FileVersion",\s*)"[^"]+"', ('$1"' + "$Version.0" + '"') `
    -replace '(?m)(VALUE "ProductVersion",\s*)"[^"]+"', ('$1"' + "$Version.0" + '"')
[System.IO.File]::WriteAllText($rc, $new, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "OK  assets/app.rc -> $v4"

Write-Host ""
Write-Host "Buoc tiep theo:"
Write-Host "  cargo build --release      # build thu (build.rs se tu chay lai vi app.rc doi)"
Write-Host "  git commit -am `"v$Version`""
Write-Host "  git tag v$Version && git push --tags"
