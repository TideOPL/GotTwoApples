@echo off
title GotTwoApples - Uninstall
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0files\install.ps1" -Uninstall
echo.
pause
