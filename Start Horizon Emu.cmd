@echo off
title Horizon Emu
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\start.ps1" %*
if errorlevel 1 pause
