@echo off
chcp 65001 >nul
setlocal
set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
call "%ROOT%\config.bat"
if not exist "%GAME_EXE%" (
    echo [ERROR] Edit config.bat first! Not found: "%GAME_EXE%"
    pause
    exit /b 1
)
echo ============================================================================
echo  Pre-warming used pipelines — jaxe (6 workers)
echo  Make sure jaxe.exe is NOT running!
echo ============================================================================
set "JAXE_GAME_DIR=%GAME_DIR%"
set "JAXE_CACHE_DIR=%ROOT%\cache"
set "JAXE_DATA_DIR=%ROOT%\data"
set "JAXE_SCALAR_SPLITS=0"
set "JAXE_SKIP_PIPELINES=240cb516c1af0bc3"
set "JAXE_LIBRARY=1"
"%ROOT%\jaxe.exe" warm --used --jobs 6
pause
