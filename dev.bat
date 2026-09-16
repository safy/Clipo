@echo off
rem Build and run the debug build, teeing everything to dev.log.
rem
rem Mirrors vayou-slint's dev.bat, without that project's runtime-DLL handling:
rem capture and H.264 recording go straight through Media Foundation and
rem windows-capture, so nothing has to be reachable next to the exe. The only
rem external binary is the ffmpeg sidecar: it mixes the recording audio and
rem exports GIFs. The installer ships one; a build directory has none.

cd /d "%~dp0"
set LOG=dev.log

rem Verbose by default: the point of this script is watching a running app, and
rem at the default (warn) the log shows almost nothing. Values: trace, debug,
rem info, warn, error. Override with:  set CLIPO_LOG=info  &&  dev.bat
if not defined CLIPO_LOG set CLIPO_LOG=debug

rem A panic on the capture or overlay thread otherwise surfaces as a bare
rem "thread panicked" with no frames, which is useless when diagnosing.
set RUST_BACKTRACE=1

rem Without ffmpeg.exe beside the binary, recordings come out silent — one
rem WARN in the log and nothing on screen. The installed app has a copy, so
rem borrow it rather than leaving that to be discovered during a recording.
set FFMPEG_NOTE=
if not exist "target\debug\ffmpeg.exe" (
    if exist "%LOCALAPPDATA%\Programs\Clipo\ffmpeg.exe" (
        if not exist "target\debug\" mkdir "target\debug" >nul 2>&1
        copy /y "%LOCALAPPDATA%\Programs\Clipo\ffmpeg.exe" "target\debug\ffmpeg.exe" >nul
        echo ffmpeg:     borrowed from the installed Clipo
    ) else (
        where ffmpeg.exe >nul 2>&1
        if errorlevel 1 set FFMPEG_NOTE=1
    )
)

echo === Clipo ^(Slint^) dev ===
echo Log file:   %CD%\%LOG%
echo CLIPO_LOG:  %CLIPO_LOG%
if defined FFMPEG_NOTE echo Note:       no ffmpeg.exe - recordings will have NO AUDIO, and GIF export is off
echo.
echo Clipo lives in the tray - look for its icon once the build finishes.
echo.

powershell -NoProfile -ExecutionPolicy Bypass -Command "& { cargo run 2>&1 | Tee-Object -FilePath '%LOG%'; exit $LASTEXITCODE }"
set ERR=%ERRORLEVEL%

echo.
echo ===================================
echo Exit code: %ERR%
echo Full log:  %CD%\%LOG%
echo ===================================
pause
