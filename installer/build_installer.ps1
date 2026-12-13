<#
.SYNOPSIS
    一键编译 QuickUp Release 二进制、构建单文件安装程序与便携包（输出至 dist/）
#>
$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path "$PSScriptRoot\..").Path
$DistDir = Join-Path $RepoRoot "dist"
$PortableDir = Join-Path $DistDir "QuickUp-1.1.0-portable"

Push-Location $RepoRoot
try {
    Write-Host "[1/3] 编译 Release 版主程序与 Windows 索引服务..." -ForegroundColor Cyan
    cargo build --release -p launcher_app -p index_service
    if ($LASTEXITCODE -ne 0) { throw "Release 主程序与服务编译失败" }

    Write-Host "[2/3] 构建自包含 UAC 一体化安装程序..." -ForegroundColor Cyan
    cargo build --release --manifest-path "installer\setup_bin\Cargo.toml"
    if ($LASTEXITCODE -ne 0) { throw "安装程序编译失败" }

    Write-Host "[3/3] 整理发布产物至 dist/ ..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
    New-Item -ItemType Directory -Force -Path $PortableDir | Out-Null

    $SetupOut = Join-Path $DistDir "QuickUp-Setup-1.1.0-x64.exe"
    Copy-Item -Force "installer\setup_bin\target\release\quickup_setup.exe" $SetupOut

    Copy-Item -Force "target\release\quickup.exe" (Join-Path $PortableDir "quickup.exe")
    Copy-Item -Force "target\release\quickup_index_service.exe" (Join-Path $PortableDir "quickup_index_service.exe")
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $PortableDir "launcher_app.exe"), (Join-Path $PortableDir "index_service.exe")
    Set-Content -Path (Join-Path $PortableDir "portable.flag") -Value "portable" -Encoding UTF8

    $sizeMb = [Math]::Round((Get-Item $SetupOut).Length / 1MB, 2)
    Write-Host "`n✓ 打包完成！" -ForegroundColor Green
    Write-Host "  - 单文件安装程序：$SetupOut ($sizeMb MB)"
    Write-Host "  - 绿色便携目录：  $PortableDir"
} finally {
    Pop-Location
}
