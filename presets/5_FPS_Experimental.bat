@echo off
setlocal
REM ============================================================================
REM  PRESET 5: Wave 13 FPS experimental (opt-in, not the default)
REM  Balanced 16 GB block from jaxe.bat, plus three switches that exist
REM  in this tree and default the other way:
REM    JAXE_HEAP_RECHECK=0
REM    JAXE_PIPELINE_WAIT_MS=16
REM    JAXE_LANE_CORE=1
REM  Does not set a title-affinity variable (there is none in this tree).
REM  Does not enable renderer port 1, in-place buffers, or a GPU detile.
REM  Does not lower JAXE_COMPUTE_WAIT_MS (stays 5000, character faces).
REM  Run warm_shaders.bat once before the first session. It already calls
REM  jaxe.exe warm --used --jobs 6. A 16 ms pipeline budget drops a
REM  draw whose pipeline is not ready yet.
REM  Select the same three switches from the launcher as profile wave13_fps,
REM  or run this file directly. The default profile stays balanced.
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
if not exist "%ROOT%\logs" mkdir "%ROOT%\logs"
for /f "delims==" %%V in ('set JAXE_ 2^>nul') do set "%%V="

set "JAXE_GAME_DIR=%GAME_DIR%"
set "JAXE_CACHE_DIR=%ROOT%\cache"
set "JAXE_DATA_DIR=%ROOT%\data"
set "JAXE_FIDELITYFX_DIR=%ROOT%\fidelityfx"
set "JAXE_LOG=info"
set "JAXE_LOG_FILE=%ROOT%\logs\last_run.log"
set "JAXE_FSR_PC=1"
set "JAXE_AMBIENT=0.75"
set "JAXE_AMBIENT_AIR=1.5"
set "JAXE_AMBIENT_REFLECT=1.0"
set "JAXE_SCALAR_SPLITS=0"
set "JAXE_FIDELITYFX_FRAMEGEN=1"
set "JAXE_FRAMEGEN_AHEAD=1"
set "JAXE_FRAMEGEN_HUDLESS=1"
set "JAXE_ALLOW_TEARING=1"
set "JAXE_VSYNC=0"
set "JAXE_FRAME_INTERVAL_MS=16.667"
set "JAXE_COMPUTE_WAIT_MS=5000"
set "JAXE_COMPUTE_LATE_WAIT_MS=400"
set "JAXE_HELPER_PRIORITY=1"
set "JAXE_SUBMIT_FRAMES=2"
set "JAXE_CARD_STEPS=2"
set "JAXE_PLACED_ORDER=1"
set "JAXE_FETCH_CHECK=1"
set "JAXE_TEXTURE_NO_WAIT=1"
set "JAXE_TEXTURE_LOOK_MS=350"
set "JAXE_RELAY=2"
set "JAXE_WIDE_BACK=1"
set "JAXE_WIDE_SPIN=100"
set "JAXE_CARD_REHASH_RUNS=1"
set "JAXE_JOIN_COPIES=1"
set "JAXE_JOIN_BARRIERS=1"
set "JAXE_UP_QUEUE=1"
set "JAXE_INDIRECT_WINDOW=0"
set "JAXE_RELAY_COPY=1"
set "JAXE_INDIRECT_BATCH=1"
set "JAXE_MAP_THREADS=1"
set "JAXE_CARD_AWAKE=1"
set "JAXE_SHOW_AFTER=1"
set "JAXE_KEEP_SHOWN=2"
set "JAXE_TEXTURE_AWAY_MS=10000"
set "JAXE_THIN=1"
set "JAXE_THIN_THREADS=4"
set "JAXE_LAND_THREADS=3"
set "JAXE_LAND_SKIP=1"
set "JAXE_JOIN_PARTS=16"
set "JAXE_UPLOAD_AHEAD=1"
set "JAXE_HOLES_ONCE=30"
set "JAXE_FILE_CACHE=1"
set "JAXE_WC_NO_BACK=1"
set "JAXE_CLOSED_PLAN=1"
set "JAXE_PORT_JOURNAL=1"
set "JAXE_PORT_GUARD=1"
set "JAXE_PORT_DESCRIPTORS=1"
set "JAXE_SWEEP_ASYNC=1"
set "JAXE_LIBRARY=1"
set "JAXE_LIBRARY_STORE_LATER=1"
set "JAXE_LIBRARY_SAVE_S=60"
set "JAXE_PIPELINE_BOOK=1"
set "JAXE_PIPELINE_WORKERS=4"
set "JAXE_RESIDENCY=1"
set "JAXE_SEGMENT_TIGHT=92"
set "JAXE_STAGING_IDLE_MS=1500"
set "JAXE_WINDOW_IDLE_MS=2500"
set "JAXE_SCRATCH_SPARE_MB=16"
set "JAXE_READ_KEEP_MB=16"
set "JAXE_WAIT_RESIDENT=textures"
set "JAXE_KEEP_FREED=0"
set "JAXE_LIST_IDLE_MOST=1024"
set "JAXE_LIST_IDLE_TRIM_S=60"
set "JAXE_LATE_WAIT_LISTS=160"
set "JAXE_BURY_LAG=4"
set "JAXE_SNAPSHOT_POOL=32"
set "JAXE_MEMORY_MAP=0"
set "JAXE_FILE_PHYSICAL=auto"
set "JAXE_STAGING_BAR=0"
set "JAXE_SEND_BAR=0"

REM === Wave 13 experimental (opt-in deltas) ===
set "JAXE_HEAP_RECHECK=0"
set "JAXE_PIPELINE_WAIT_MS=16"
set "JAXE_LANE_CORE=1"
set "JAXE_THIN_THREADS=6"
set "JAXE_WC_KEEP_STORES=1"

REM === RDNA4 crash-shader shield + overlay ===
set "JAXE_SKIP_PIPELINES=240cb516c1af0bc3"
set "JAXE_KBM_PC=1"
set "JAXE_PANEL=1"
set "JAXE_PANEL_POS=top-right"

echo ============================================================================
echo  jaxe — Preset: Wave 13 FPS experimental
echo  Heap recheck off ^| Pipeline wait 16 ms ^| Lane core on
echo  Run warm_shaders.bat first if this is a new shader cache.
echo ============================================================================
pushd "%ROOT%"
start "" /WAIT /B /ABOVENORMAL "%ROOT%\jaxe.exe" run --console series-s "%GAME_EXE%" --execute
popd
pause
