@echo off
setlocal EnableExtensions
rem ---------------------------------------------------------------
rem  Self-Evolving Trader - Windows launcher
rem  ASCII only on purpose: avoids GBK mojibake in cmd.exe.
rem  Works from any folder, never writes outside this project.
rem  Usage: start_trader.bat [--check] [--no-browser] [--help]
rem ---------------------------------------------------------------

chcp 65001 >nul 2>&1
set "PYTHONUTF8=1"
set "PYTHONIOENCODING=utf-8"
set "PYTHONUNBUFFERED=1"
title Self-Evolving Trader

cd /d "%~dp0"
set "PROJECT=%CD%"
set "URL=http://127.0.0.1:8777/"
set "OPEN_BROWSER=1"
set "CHECK_ONLY="
set "NO_PAUSE="

:parse_args
if "%~1"=="" goto :args_done
if /i "%~1"=="--check" (
  set "CHECK_ONLY=1"
  shift
  goto :parse_args
)
if /i "%~1"=="--no-browser" (
  set "OPEN_BROWSER="
  shift
  goto :parse_args
)
if /i "%~1"=="--no-pause" (
  set "NO_PAUSE=1"
  shift
  goto :parse_args
)
if /i "%~1"=="--help" goto :usage
if /i "%~1"=="/?" goto :usage
echo [WARN] Unknown option: %~1
shift
goto :parse_args

:args_done
echo ============================================================
echo  Self-Evolving Trader
echo  Project : %PROJECT%
echo ============================================================
echo.

call :sanity_check
if errorlevel 1 goto :fail

call :find_python
if not defined PY goto :no_python

echo [OK] Python found: %PY%
%PY% -c "import sys;print('     version:',sys.version.split()[0])"
%PY% -c "import sys;raise SystemExit(0 if sys.version_info[:2]>=(3,10) else 1)" >nul 2>&1
if errorlevel 1 (
  echo [ERROR] Python 3.10 or newer is required.
  goto :fail
)

call :check_packages
if errorlevel 1 (
  if defined CHECK_ONLY goto :fail
  echo.
  choice /c YN /m "Install the missing packages now with pip"
  if errorlevel 2 (
    echo [ERROR] Required packages are missing. Nothing started.
    goto :fail
  )
  echo.
  echo Installing packages, please wait...
  %PY% -m pip install --disable-pip-version-check --upgrade pip
  %PY% -m pip install --disable-pip-version-check fastapi "uvicorn[standard]" pandas numpy pyarrow httpx
  call :check_packages
  if errorlevel 1 (
    echo [ERROR] Installation did not complete. Nothing started.
    goto :fail
  )
)

if defined CHECK_ONLY (
  echo.
  echo [OK] Environment check passed. Run without --check to start.
  set "CODE=0"
  goto :finish
)

call :port_in_use
if errorlevel 1 goto :port_free
call :port_info
echo [WARN] Not starting a second copy.
if defined OPEN_BROWSER start "" "%URL%"
set "CODE=0"
goto :finish

:port_free

echo.
echo [OK] Starting server at %URL%
echo      Press Ctrl+C or close this window to stop.
echo.
if defined OPEN_BROWSER (
  start "" /b powershell -NoProfile -WindowStyle Hidden -Command "Start-Sleep -Seconds 5; Start-Process '%URL%'"
)

%PY% -m web.server
set "CODE=%ERRORLEVEL%"

echo.
echo Server stopped, exit code %CODE%.
if not "%CODE%"=="0" echo [ERROR] The server exited with an error. Read the log above.
goto :finish

:finish
echo.
if defined NO_PAUSE goto :finish_done
echo Press any key to close this window...
pause >nul
:finish_done
exit /b %CODE%

rem ---------------------------------------------------------------

:usage
echo Usage: start_trader.bat [--check] [--no-browser] [--no-pause] [--help]
echo.
echo   --check       only test Python and packages, do not start
echo   --no-browser  start the server without opening a browser
echo   --no-pause    do not wait for a key when this script ends
echo   --help        show this message
exit /b 0

:sanity_check
if not exist "web\server.py" (
  echo [ERROR] web\server.py not found in %PROJECT%
  echo         Run this file from the project folder.
  exit /b 1
)
if not exist "sim\config.py" (
  echo [ERROR] sim\config.py not found in %PROJECT%
  exit /b 1
)
exit /b 0

:find_python
set "PY="
call :probe_command "py -3"
call :probe_command "python"
call :probe_command "python3"
for %%D in (313 312 311 310) do call :probe_path "%LOCALAPPDATA%\Programs\Python\Python%%D\python.exe"
for %%D in (313 312 311 310) do call :probe_path "C:\Program Files\Python%%D\python.exe"
for %%D in (313 312 311 310) do call :probe_path "C:\Python%%D\python.exe"
call :probe_path "%USERPROFILE%\.workbuddy\binaries\python\versions\3.13.12\python.exe"
call :probe_path "C:\Users\Administrator\.workbuddy\binaries\python\versions\3.13.12\python.exe"
exit /b 0

:probe_command
if defined PY exit /b 0
%~1 -c "import sys" >nul 2>&1
if errorlevel 1 exit /b 0
set "PY=%~1"
exit /b 0

:probe_path
if defined PY exit /b 0
if not exist "%~1" exit /b 0
"%~1" -c "import sys" >nul 2>&1
if errorlevel 1 exit /b 0
set "PY="%~1""
exit /b 0

:check_packages
set "MISSING="
%PY% -c "import fastapi" >nul 2>&1 || set "MISSING=fastapi"
%PY% -c "import uvicorn" >nul 2>&1 || set "MISSING=%MISSING% uvicorn"
%PY% -c "import pandas" >nul 2>&1 || set "MISSING=%MISSING% pandas"
%PY% -c "import numpy" >nul 2>&1 || set "MISSING=%MISSING% numpy"
%PY% -c "import pyarrow" >nul 2>&1 || set "MISSING=%MISSING% pyarrow"
%PY% -c "import httpx" >nul 2>&1 || set "MISSING=%MISSING% httpx"
if defined MISSING (
  echo [WARN] Missing packages:%MISSING%
  exit /b 1
)
echo [OK] Required packages are installed.
%PY% -c "import importlib.util as u;print('     websocket-client:', 'yes' if u.find_spec('websocket') else 'no (live depth disabled)')"
exit /b 0

:port_in_use
netstat -ano | findstr /c:":8777" | findstr /i "LISTENING" >nul
if errorlevel 1 exit /b 1
exit /b 0

:port_info
set "HOLDER="
set "HNAME=unknown"
for /f "tokens=5" %%a in ('netstat -ano ^| findstr /c:":8777" ^| findstr /i "LISTENING"') do if not defined HOLDER set "HOLDER=%%a"
if not defined HOLDER exit /b 0
for /f "tokens=1" %%b in ('tasklist /fi "PID eq %HOLDER%" /nh 2^>nul') do set "HNAME=%%b"
echo [WARN] Port 8777 is already in use by %HNAME% (PID %HOLDER%).
echo        That process is probably the server you started earlier.
echo        To stop it:  taskkill /PID %HOLDER% /F
exit /b 0

:no_python
echo [ERROR] Python 3.10+ was not found.
echo.
echo   Fix one of these and run this file again:
echo     1. Install Python from https://www.python.org/downloads/
echo        and tick "Add python.exe to PATH" during setup.
echo     2. Or install the py launcher: py -3 --version
echo     3. Or set PYTHON_HOME and add its folder to PATH.
echo.
echo   Direct paths already tried:
echo     %%LOCALAPPDATA%%\Programs\Python\Python313\python.exe
echo     C:\Program Files\Python313\python.exe
echo     C:\Users\Administrator\.workbuddy\binaries\python\versions\3.13.12\python.exe
goto :fail

:fail
echo.
set "CODE=1"
goto :finish
