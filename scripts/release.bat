@echo off
rem Windows entry point for scripts\release.py. Example: scripts\release.bat run X.Y.Z
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0release.ps1" %*
exit /b %ERRORLEVEL%
