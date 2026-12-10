@echo off
chcp 65001 >nul
title Build TRUONGPHATDPI
cd /d "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build.ps1" %*
if %errorlevel% neq 0 pause