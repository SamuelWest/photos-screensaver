@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0task.ps1" delete
pause
