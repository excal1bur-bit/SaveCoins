param(
    [int]$Port = 9333,
    [int]$RpcPort = 9400,
    [string]$TorProxy = '127.0.0.1:9050',
    [string]$Advertise = '',
    [string[]]$Seeds = @(),
    [switch]$NoTor,
    [int]$RuntimeSeconds = 86400
)

$ErrorActionPreference = 'Stop'

$root    = Split-Path -Parent $MyInvocation.MyCommand.Path
$project = Split-Path -Parent $root
$nodeExe = Join-Path $project 'SaveCoins.Node.exe'
$data    = Join-Path $root 'node-data'

if (-not (Test-Path $nodeExe)) { throw "Fehlt: $nodeExe (bitte build.bat ausfuehren)" }
if (-not (Test-Path $data)) { New-Item -ItemType Directory -Path $data -Force | Out-Null }

Copy-Item $nodeExe (Join-Path $data 'SaveCoins.Node.exe') -Force
Set-Content (Join-Path $data 'commands.txt') @("wait $RuntimeSeconds", 'quit')

$args = @('--port', $Port, '--rpc-port', $RpcPort,
          '--commands', (Join-Path $data 'commands.txt'))
if (-not $NoTor) { $args += @('--tor', $TorProxy) }
if ($Advertise) { $args += @('--advertise', $Advertise) }
foreach ($seed in $Seeds) { $args += @('--seed', $seed) }

$proc = Start-Process -FilePath (Join-Path $data 'SaveCoins.Node.exe') `
    -ArgumentList $args `
    -RedirectStandardOutput (Join-Path $data 'out.txt') `
    -RedirectStandardError (Join-Path $data 'err.txt') `
    -PassThru -NoNewWindow

Write-Output "SaveCoins-Node gestartet: PID $($proc.Id)"
Write-Output "P2P      : $Port"
Write-Output "RPC      : 127.0.0.1:$RpcPort (nur lokal / Hidden Service)"
Write-Output "Seeds    : $(if ($Seeds.Count -gt 0) { $Seeds -join ', ' } else { 'keine' })"
Write-Output "Tor      : $(if ($NoTor) { 'deaktiviert' } else { $TorProxy })"
Write-Output "Advertise: $(if ($Advertise) { $Advertise } else { '127.0.0.1:' + $Port })"
Write-Output "Daten    : $data"
