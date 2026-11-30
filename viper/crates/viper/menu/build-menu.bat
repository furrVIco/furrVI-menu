@echo off
rem Haxe 4.x: set HAXE to haxe.exe, or have haxe on PATH.
cd /d "%~dp0"
if "%HAXE%"=="" set HAXE=haxe
"%HAXE%" -cp . -main Menu -swf menu.swf -swf-version 10 -D swf-header=1920:1080:30:000000 -D no-swf-compress -D swf-script-timeout=5 --macro "addGlobalMetadata(\"flash.Boot\", \"@:build(MenuBuild.rootFields())\", false)"
echo HAXE_EXIT=%ERRORLEVEL%
if errorlevel 1 exit /b %ERRORLEVEL%
python3 -I swf2gfx.py menu.swf menu.gfx
if errorlevel 1 exit /b %ERRORLEVEL%
echo GFX_BYTES=
for %%A in (menu.gfx) do echo %%~zA
