@echo off
rem Windows entry point for scripts\release.py. Example: scripts\release.bat run 0.3.6
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0release.ps1" %*
exit /b %ERRORLEVEL%
