@echo off
title Tide's Trainer - Uninstall
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0files\install.ps1" -Uninstall
echo.
pause
