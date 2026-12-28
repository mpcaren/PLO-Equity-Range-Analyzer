@echo off
rem Build the native Windows app (Rust + Slint): PLO5 Equity Lab.exe
rem Needs Rust (https://rustup.rs, default MSVC toolchain) and the Visual
rem Studio Build Tools ("Desktop development with C++"), which rustup's
rem installer offers to set up. Run from the repository root.
setlocal

where cargo >nul 2>&1
if errorlevel 1 (
    echo Rust is not installed. Get it from https://rustup.rs and run this again.
    exit /b 1
)

cargo build --release -p plo5-native
if errorlevel 1 exit /b 1

if not exist dist mkdir dist
copy /y "target\release\plo5-equity-lab-native.exe" "dist\PLO5 Equity Lab.exe" >nul
if errorlevel 1 exit /b 1

echo.
echo Built dist\PLO5 Equity Lab.exe
echo It is a single self-contained file: copy it anywhere and double-click it.
