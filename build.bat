@echo off
setlocal EnableDelayedExpansion

cd /d "%~dp0"

if not defined RUSTUP_HOME if exist "D:\rust\.rustup" set "RUSTUP_HOME=D:\rust\.rustup"
if not defined RUSTUP_HOME if exist "M:\rust\.rustup" set "RUSTUP_HOME=M:\rust\.rustup"
if not defined CARGO_HOME if exist "D:\rust\.cargo" set "CARGO_HOME=D:\rust\.cargo"
if not defined CARGO_HOME if exist "M:\rust\.cargo" set "CARGO_HOME=M:\rust\.cargo"
if not defined RUSTUP_HOME set "RUSTUP_HOME=D:/rust/.rustup"
if not defined CARGO_HOME set "CARGO_HOME=D:/rust/.cargo"
set "PATH=%CARGO_HOME%\bin;%CARGO_HOME%\..\w64devkit\bin;%PATH%"

set "VER=0.3.4"
if exist "%~dp0Cargo.toml" (
    for /f "tokens=3 delims= " %%v in ('findstr /r /c:"^version = " "%~dp0Cargo.toml"') do (
        set "VER=%%~v"
        goto :got_ver
    )
)
:got_ver

set "MODE=%~1"
if "%MODE%"=="" (
    echo DMusic ^(Rust + CPUI 0.5.0^) Select build mode ^(version %VER%, outputs in dist^):
    echo   0: Run ^(debug^)
    echo   1: Release ^(dist\DMusic.exe^)
    echo   2: Release + Zip Package ^(dist\DMusic.%VER%.win_x64.zip + dist\latest.json^)
    echo   3: Test ^(cargo test^)
    choice /c 0123 /n /m "Enter choice [0/1/2/3]: "
    if errorlevel 4 (
        set "MODE=3"
    ) else if errorlevel 3 (
        set "MODE=2"
    ) else if errorlevel 2 (
        set "MODE=1"
    ) else (
        set "MODE=0"
    )
)

if "%MODE%"=="0" goto :do_run
if "%MODE%"=="3" goto :do_test

if not exist "%~dp0dist" mkdir "%~dp0dist"

if "%MODE%"=="1" goto :do_release
if "%MODE%"=="2" goto :do_package
echo [ERROR] Invalid mode: %MODE%
if "%~1"=="" pause
exit /b 1

:do_run
echo [DMusic] Running debug build...
cargo run
if errorlevel 1 goto :fail
if "%~1"=="" pause
goto :eof

:do_test
echo [DMusic] Running tests...
cargo test
if errorlevel 1 goto :fail
goto :done_no_dist

:do_release
call :build_release
if errorlevel 1 goto :fail
goto :done

:do_package
call :build_release
if errorlevel 1 goto :fail
set "ZIP=%~dp0dist\DMusic.%VER%.win_x64.zip"
echo [DMusic] Packaging "!ZIP!"...
powershell -NoProfile -Command "Compress-Archive -Path '%~dp0dist\DMusic.exe' -DestinationPath '!ZIP!' -Force"
if errorlevel 1 goto :fail
call :write_manifest standard "DMusic.%VER%.win_x64.zip" "!ZIP!"
if errorlevel 1 goto :fail
goto :done

:build_release
echo [DMusic] Building release binary...
cargo build --release --bin DMusic
if errorlevel 1 exit /b %errorlevel%
copy /y "%~dp0target\release\DMusic.exe" "%~dp0dist\DMusic.exe" >nul
if errorlevel 1 exit /b %errorlevel%
echo [DMusic] Output: "%~dp0dist\DMusic.exe"
exit /b %errorlevel%

:write_manifest
set "CH=%~1"
set "PKG_NAME=%~2"
set "PKG_PATH=%~3"
set "MANIFEST=%~dp0dist\latest.json"
set "NOTES_FILE=%~dp0dist\release_notes.txt"
echo [DMusic] Updating "!MANIFEST!" ^(%CH%^)...
powershell -NoProfile -Command "$mPath='%MANIFEST%'; $nPath='%NOTES_FILE%'; $ver='%VER%'; $ch='%CH%'; $name='%PKG_NAME%'; $size=(Get-Item '%PKG_PATH%').Length; $notes=\"DMusic $ver (Rust + CPUI 0.5.0)\"; if(Test-Path $nPath){ $notes=(Get-Content $nPath -Raw -Encoding UTF8).Trim() }; $data=$null; if(Test-Path $mPath){ try{ $raw=Get-Content $mPath -Raw -Encoding UTF8 | ConvertFrom-Json; if($raw.version -eq $ver){ $data=$raw } } catch{} }; $pkgs=@{}; if($data -and $data.packages){ foreach($p in $data.packages.PSObject.Properties){ $pkgs[$p.Name]=$p.Value } }; $pkgs[$ch]=[ordered]@{ name=$name; url=\"https://github.com/dhjz/dmusic/releases/latest/download/$name\"; size=[int64]$size }; $out=[ordered]@{ version=$ver; notes=$notes; packages=$pkgs }; $json=$out | ConvertTo-Json -Depth 4; [System.IO.File]::WriteAllText($mPath, $json, (New-Object System.Text.UTF8Encoding($false)))"
exit /b %errorlevel%

:fail
echo [ERROR] Build failed!
if "%~1"=="" pause
exit /b 1

:done_no_dist
echo Done!
if "%~1"=="" pause
goto :eof

:done
echo Done. Output in "%~dp0dist\"
if "%~1"=="" pause
endlocal
