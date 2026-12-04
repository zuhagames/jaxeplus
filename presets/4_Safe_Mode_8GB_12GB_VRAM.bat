@echo off
setlocal
REM ============================================================================
REM  PRESET 4: Safe Mode / 8-12 GB VRAM (Maximum Stability)
REM  Strictest VRAM & Commit budgets, NVMe physical pages, full descriptor
REM  page scans, VSync ON — use if you have 8-12 GB VRAM or flicker issues.
REM ============================================================================
for %%I in ("%~dp0..") do set "ROOT=%%~fI"
if not exist "%ROOT%\config.bat" (
    echo [ERROR] config.bat not found in "%ROOT%"!
    pause
    exit /b 1
)
call "%ROOT%\config.bat"
if not exist "%GAME_EXE%" (
    echo [ERROR] Edit config.bat first! Executable not found: "%GAME_EXE%"
    pause
    exit /b 1
)
if not exist "%ROOT%\cache" mkdir "%ROOT%\cache"
if not exist "%ROOT%\data" mkdir "%ROOT%\data"
for /f "delims==" %%V in ('set JAXE_ 2^>nul') do set "%%V="

set "JAXE_GAME_DIR=%GAME_DIR%"
set "JAXE_CACHE_DIR=%ROOT%\cache"
set "JAXE_DATA_DIR=%ROOT%\data"
set "JAXE_FIDELITYFX_DIR=%ROOT%\fidelityfx"
set "JAXE_LOG=info"
set "JAXE_FSR_PC=1"
set "JAXE_AMBIENT=0.75"
set "JAXE_AMBIENT_AIR=1.5"
set "JAXE_AMBIENT_REFLECT=1.0"
set "JAXE_SCALAR_SPLITS=0"
set "JAXE_FIDELITYFX_FRAMEGEN=1"
set "JAXE_FRAMEGEN_AHEAD=1"
set "JAXE_FRAMEGEN_HUDLESS=1"
set "JAXE_ALLOW_TEARING=0"
set "JAXE_VSYNC=1"
set "JAXE_FRAME_INTERVAL_MS=16.667"
set "JAXE_COMPUTE_WAIT_MS=5000"
set "JAXE_HELPER_PRIORITY=1"
set "JAXE_SUBMIT_FRAMES=1"
set "JAXE_CARD_STEPS=2"
set "JAXE_PLACED_ORDER=1"
set "JAXE_FETCH_CHECK=1"
set "JAXE_TEXTURE_NO_WAIT=1"
set "JAXE_RELAY=2"
set "JAXE_WIDE_BACK=1"
set "JAXE_WIDE_SPIN=100"
set "JAXE_CARD_REHASH_RUNS=1"
set "JAXE_JOIN_COPIES=1"
set "JAXE_JOIN_BARRIERS=1"
set "JAXE_UP_QUEUE=1"
set "JAXE_INDIRECT_WINDOW=1"
set "JAXE_RELAY_COPY=1"
set "JAXE_INDIRECT_BATCH=2"
set "JAXE_MAP_THREADS=1"
set "JAXE_CARD_AWAKE=1"
set "JAXE_SHOW_AFTER=1"
set "JAXE_KEEP_SHOWN=2"
set "JAXE_TEXTURE_AWAY_MS=10000"
set "JAXE_THIN=1"
set "JAXE_THIN_THREADS=4"
set "JAXE_LAND_THREADS=3"
set "JAXE_LAND_SKIP=1"
set "JAXE_JOIN_PARTS=12"
set "JAXE_UPLOAD_AHEAD=1"
set "JAXE_HOLES_ONCE=30"
set "JAXE_FILE_CACHE=1"
set "JAXE_WC_NO_BACK=1"
set "JAXE_CLOSED_PLAN=1"
set "JAXE_PORT_JOURNAL=1"
set "JAXE_PORT_GUARD=1"
REM Full page scans (zero descriptor flicker risk):
set "JAXE_PORT_DESCRIPTORS=0"
set "JAXE_LIBRARY=1"
set "JAXE_LIBRARY_STORE_LATER=1"
set "JAXE_LIBRARY_SAVE_S=60"
set "JAXE_PIPELINE_BOOK=1"
set "JAXE_PIPELINE_WORKERS=2"
set "JAXE_RESIDENCY=1"
set "JAXE_SEGMENT_TIGHT=85"
set "JAXE_SWEEP_ASYNC=1"
set "JAXE_TEXTURE_KEEP_PERCENT=40"
set "JAXE_TEXTURE_ROOM_PERCENT=65"
set "JAXE_TEXTURE_STAGE_MB=64"
set "JAXE_STAGING_MAX_MB=96"
set "JAXE_STAGING_IDLE_MS=1000"
set "JAXE_WINDOW_BUDGET_MB=96"
set "JAXE_WINDOW_IDLE_MS=2000"
set "JAXE_SEND_SPARE_MB=24"
set "JAXE_SCRATCH_SPARE_MB=16"
set "JAXE_READ_KEEP_MB=16"
set "JAXE_WAIT_RESIDENT=textures"
set "JAXE_CARD_BUFFERS_MIN_KB=128"
set "JAXE_CARD_BUFFERS_MB=768"
set "JAXE_CARD_ROOM_FOR_TARGETS_MB=2048"
set "JAXE_KEEP_FREED=0"
set "JAXE_LIST_IDLE_MOST=128"
set "JAXE_LIST_IDLE_TRIM_S=30"
set "JAXE_LATE_WAIT_LISTS=128"
set "JAXE_BURY_LAG=4"
set "JAXE_SNAPSHOT_POOL=24"
set "JAXE_MEMORY_MAP=0"
set "JAXE_FILE_PHYSICAL=1"
set "JAXE_STAGING_BAR=0"
set "JAXE_SEND_BAR=0"
set "JAXE_SKIP_PIPELINES=240cb516c1af0bc3"
set "JAXE_KBM_PC=1"
set "JAXE_PANEL=1"
set "JAXE_PANEL_POS=top-right"

echo ============================================================================
echo  jaxe — Preset: Safe Mode (8-12 GB VRAM / Max Compatibility)
echo  Strict VRAM/Commit Caps ^| NVMe Physical Pages ^| Full Descriptor Scans
echo ============================================================================
pushd "%ROOT%"
start "" /WAIT /B /ABOVENORMAL "%ROOT%\jaxe.exe" run --console series-s "%GAME_EXE%" --execute
popd
pause
