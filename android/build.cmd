@echo off
rem Lumo 2.0 za Android: build na Windows-u (pokrece build.ps1)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build.ps1"
pause
