#Requires -RunAsAdministrator
<#
.SYNOPSIS
    独立注册并启动 QuickUp NTFS 实时文件索引 Windows 服务（QuickUpIndexService）
#>
param(
    [string]$ServiceExe = "$PSScriptRoot\..\target\release\quickup_index_service.exe"
)

$ErrorActionPreference = "Stop"
$ServiceName = "QuickUpIndexService"
$ResolvedExe = (Resolve-Path $ServiceExe).Path

Write-Host "[1/3] 清理旧服务实例..." -ForegroundColor Cyan
sc.exe stop $ServiceName 2>$null | Out-Null
Start-Sleep -Milliseconds 600
sc.exe delete $ServiceName 2>$null | Out-Null
Start-Sleep -Milliseconds 500

Write-Host "[2/3] 注册 Windows 服务: $ServiceName -> $ResolvedExe" -ForegroundColor Cyan
$binPath = "`"$ResolvedExe`" --service"
sc.exe create $ServiceName binPath= $binPath start= auto DisplayName= "QuickUp File Index Service" | Out-Null
sc.exe description $ServiceName "QuickUp 自研 NTFS 实时文件索引后台服务（支持中文拼音全盘秒搜）" | Out-Null
sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/10000/restart/30000 | Out-Null

Write-Host "[3/3] 启动服务..." -ForegroundColor Cyan
sc.exe start $ServiceName | Out-Null
Write-Host "✓ 服务 $ServiceName 已注册并启动完成。" -ForegroundColor Green
