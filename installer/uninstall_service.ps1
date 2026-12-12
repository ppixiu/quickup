#Requires -RunAsAdministrator
<#
.SYNOPSIS
    停止并卸载 QuickUp Windows 索引服务（QuickUpIndexService）
#>
$ServiceName = "QuickUpIndexService"

Write-Host "正在停止并移除服务 $ServiceName ..." -ForegroundColor Cyan
sc.exe stop $ServiceName 2>$null | Out-Null
Start-Sleep -Milliseconds 600
sc.exe delete $ServiceName 2>$null | Out-Null
Write-Host "✓ 服务 $ServiceName 已卸载。" -ForegroundColor Green
