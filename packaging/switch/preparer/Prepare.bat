@echo off
rem Prepares Horizon's Switch game files from your own Minecraft: Java Edition 26.3.
rem Double-click it. Extra options go to horizon-prepare.
setlocal
cd /d "%~dp0"
if not exist horizon-prepare.exe goto packed
if exist server.jar goto prepare

echo The Minecraft 26.3 server jar (62 MB) is needed. It is downloaded from Mojang;
echo downloading it accepts the Minecraft EULA: https://aka.ms/MinecraftEULA
set "answer="
set /p "answer=Download it now? [y/N] "
if /i not "%answer%"=="y" if /i not "%answer%"=="yes" goto declined
rem The 26.3 server jar research-lock.json pins; horizon-prepare checks its hash.
curl.exe -fL -o server.jar.part https://piston-data.mojang.com/v1/objects/33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c/server.jar || goto nodownload
move /y server.jar.part server.jar >nul

:prepare
horizon-prepare.exe --prepare --complete --server-jar server.jar --output resources %* || goto failed
echo.
echo Done. Copy the CONTENTS of the "resources" folder into switch\horizon\resources\
echo on the SD card, so horizon-resources.json sits directly inside it.
set code=0
goto end

:packed
echo Extract the whole zip first: right-click it, choose Extract All, then run
echo Prepare.bat from the extracted folder.
goto stopped

:declined
echo Nothing done. You can also put server.jar in this folder yourself.
goto stopped

:nodownload
echo The download failed. Check your connection and run this again.
goto stopped

:failed
echo.
echo It did not finish. The line starting "error:" above says why; README.txt lists the usual fixes.

:stopped
set code=1

:end
echo.
pause
exit /b %code%
