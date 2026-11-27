param(
    [Parameter(Mandatory = $true)]
    [string[]]$Nodes,
    [string]$TorProxy = ''
)

$ErrorActionPreference = 'Continue'

$root    = Split-Path -Parent $MyInvocation.MyCommand.Path
$project = Split-Path -Parent $root
$wallet  = Join-Path $project 'SaveCoins.Wallet.exe'

if (-not (Test-Path $wallet)) { throw "Fehlt: $wallet (bitte build.bat ausfuehren)" }

foreach ($node in $Nodes) {
    Write-Output "=== $node ==="
    $args = @('sync', '--node', $node, '--chain', '--mempool')
    if ($TorProxy) { $args += @('--tor', $TorProxy) }
    & $wallet @args
}
