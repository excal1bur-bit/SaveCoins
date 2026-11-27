param(
    [int]$Difficulty = 12,
    [int]$Threads = 4,
    [switch]$KeepRunning
)

$ErrorActionPreference = 'Stop'

$root    = Split-Path -Parent $MyInvocation.MyCommand.Path
$project = Split-Path -Parent $root
$nodeExe = Join-Path $project 'SaveCoins.Node.exe'
$miner   = Join-Path $project 'SaveCoins.Miner.exe'
$wallet  = Join-Path $project 'SaveCoins.Wallet.exe'
$pidFile = Join-Path $root 'node-pids.txt'

foreach ($exe in @($nodeExe, $miner, $wallet)) {
    if (-not (Test-Path $exe)) { throw "Fehlt: $exe (bitte zuerst build.bat ausfuehren)" }
}

function Stop-Nodes {
    if (Test-Path $pidFile) {
        foreach ($p in Get-Content $pidFile) {
            $proc = Get-Process -Id ([int]$p) -ErrorAction SilentlyContinue
            if ($proc -and $proc.ProcessName -eq 'SaveCoins.Node') {
                Stop-Process -Id ([int]$p) -Force -ErrorAction SilentlyContinue
            }
        }
        Remove-Item $pidFile -Force -ErrorAction SilentlyContinue
    }
}

Stop-Nodes

$ports = @(
    @{ P2P = 9333; RPC = 9400; Seeds = @() },
    @{ P2P = 9334; RPC = 9401; Seeds = @('127.0.0.1:9333') },
    @{ P2P = 9335; RPC = 9402; Seeds = @('127.0.0.1:9333') }
)

$processes = @()
for ($i = 0; $i -lt $ports.Count; $i++) {
    $dir = Join-Path $root ('node' + ($i + 1))
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    Remove-Item (Join-Path $dir 'chain.dat') -Force -ErrorAction SilentlyContinue
    Copy-Item $nodeExe (Join-Path $dir 'SaveCoins.Node.exe') -Force

    $cmdFile = Join-Path $dir 'commands.txt'
    Set-Content $cmdFile @('wait 3600', 'quit')

    $args = @('--port', $ports[$i].P2P, '--rpc-port', $ports[$i].RPC, '--commands', $cmdFile)
    foreach ($seed in $ports[$i].Seeds) { $args += @('--seed', $seed) }

    $p = Start-Process -FilePath (Join-Path $dir 'SaveCoins.Node.exe') `
            -ArgumentList $args `
            -RedirectStandardOutput (Join-Path $dir 'out.txt') `
            -RedirectStandardError (Join-Path $dir 'err.txt') `
            -PassThru -NoNewWindow
    $processes += $p
}
$processes | ForEach-Object { $_.Id } | Set-Content $pidFile

Write-Output '=== Testnetz gestartet (3 Knoten) ==='
Start-Sleep -Seconds 5

$address = (& $wallet address --name patri).Trim()
Write-Output ("Reward-Adresse: " + $address)
Write-Output ''

if ($KeepRunning) {
    Write-Output 'Knoten laufen. Mit -KeepRunning:$false oder Stop-Nodes beenden.'
    return
}

Write-Output '=== Node-Status vor dem Mining ==='
foreach ($n in $ports) {
    Write-Output ('RPC ' + $n.RPC + ': ' + ((& $wallet sync --node ('127.0.0.1:' + $n.RPC)) -join ' '))
}

Write-Output ''
Write-Output '=== Ersten Block minen und an das Netz submitten ==='
& $miner mine --difficulty $Difficulty --threads $Threads --node 127.0.0.1:9400 --address $address --message 'Erster SaveCoins Testnetz-Block'
$mineCode = $LASTEXITCODE
Write-Output ("Miner-ExitCode: " + $mineCode)

Write-Output ''
Write-Output '=== Warten auf Gossip ==='
Start-Sleep -Seconds 5

Write-Output '=== Node-Status nach dem Mining ==='
$propagated = 0
foreach ($n in $ports) {
    $status = (& $wallet sync --node ('127.0.0.1:' + $n.RPC)) -join ' '
    Write-Output ('RPC ' + $n.RPC + ': ' + $status)
    if ($status -like 'STATUS|1|*') { $propagated++ }
}
Write-Output ("Knoten mit Hoehe 1: " + $propagated + "/3")

Write-Output ''
Write-Output '=== Reward vom Testnetz holen ==='
& $wallet claim --node 127.0.0.1:9400 --name patri

Write-Output ''
Write-Output '=== Finaler Saldo ==='
& $wallet balance --name patri

Write-Output ''
Write-Output '=== Node-Logs (Auszug) ==='
foreach ($i in 0..2) {
    Write-Output ('--- node' + ($i + 1) + ' ---')
    Get-Content (Join-Path $root ('node' + ($i + 1) + '\out.txt')) -Tail 12
}

if (-not $KeepRunning) { Stop-Nodes }
