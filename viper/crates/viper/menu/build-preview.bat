@echo off
rem Haxe 4.x: set HAXE to haxe.exe, or have haxe on PATH.
cd /d "%~dp0"
if "%HAXE%"=="" set HAXE=haxe
"%HAXE%" -cp . -main Menu -swf menu-preview.swf -swf-version 10 -D swf-header=1920:1080:30:000000 -D no-swf-compress -D swf-script-timeout=5 -D viper_preview_main --macro "addGlobalMetadata(\"flash.Boot\", \"@:build(MenuBuild.rootFields())\", false)"
echo HAXE_EXIT=%ERRORLEVEL%
