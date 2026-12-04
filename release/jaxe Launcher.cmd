@echo off
rem The launcher hides this window once it is running. If it stays open, it shows why the launcher could not start.
start "jaxe launcher" powershell -NoProfile -NoExit -ExecutionPolicy Bypass -File "%~dp0jaxe.ps1"
