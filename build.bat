@echo off
setlocal
set FX=%WINDIR%\Microsoft.NET\Framework64\v4.0.30319
set REFS=/r:"%FX%\System.dll" /r:"%FX%\System.Core.dll" /r:"%FX%\System.Drawing.dll" /r:"%FX%\System.Windows.Forms.dll"
set SRC="%~dp0Core.cs" "%~dp0Program.cs" "%~dp0CliMiner.cs" "%~dp0WalletCli.cs" "%~dp0Genesis.cs" "%~dp0Node.cs" "%~dp0WalletEngine.cs" "%~dp0WalletGui.cs"

"%FX%\csc.exe" /nologo /target:winexe /out:"%~dp0Sha512Miner.exe" /main:SaveCoins.Gui.Program %REFS% %SRC%
if errorlevel 1 exit /b 1

"%FX%\csc.exe" /nologo /target:exe /out:"%~dp0SaveCoins.Miner.exe" /main:SaveCoins.Cli.Program %REFS% %SRC%
if errorlevel 1 exit /b 1

"%FX%\csc.exe" /nologo /target:exe /out:"%~dp0SaveCoins.Wallet.exe" /main:SaveCoins.WalletCli.Program %REFS% %SRC%
if errorlevel 1 exit /b 1

"%FX%\csc.exe" /nologo /target:exe /out:"%~dp0SaveCoins.Node.exe" /main:SaveCoins.Network.Program %REFS% %SRC%
if errorlevel 1 exit /b 1

"%FX%\csc.exe" /nologo /target:winexe /out:"%~dp0SaveCoins.WalletGui.exe" /main:SaveCoins.WalletGui.Program %REFS% %SRC%
if errorlevel 1 exit /b 1

echo Erstellt: Sha512Miner.exe, SaveCoins.Miner.exe, SaveCoins.Wallet.exe, SaveCoins.Node.exe, SaveCoins.WalletGui.exe
