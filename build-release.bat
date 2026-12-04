@echo off
call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" >nul
if errorlevel 1 exit /b 1
cd /d C:\Users\Martin\Desktop\jaxe-src
cargo build --release -p jaxe
exit /b %errorlevel%
