@echo off
rem Run Unrealizer's automated checks. See docs\testing.md.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0test-all.ps1" %*
exit /b %ERRORLEVEL%
