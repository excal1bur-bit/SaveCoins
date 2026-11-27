# SaveCoins – öffentlich einsetzbares Testnetz-Paket

> **Wichtig, bitte zuerst lesen:** Ich kann von diesem Rechner aus **keinen**
> öffentlich erreichbaren Server bereitstellen. Dieses Paket enthält alles, um
> *dein* SaveCoins-Netz auf einer erreichbaren Maschine oder als Tor-Hidden-
> Service zu betreiben. Es bleibt ein **Prototyp mit Test-CoAins ohne Marktwert**.
> Es gibt kein echtes Geld, keine audierte Kryptografie und keine
> Konsenssicherheit gegen Angreifer.

## Was hier „öffentlich“ bedeutet

- Der P2P-Node spricht das gleiche Protokoll wie lokal: `HELLO`, `TORRENT`,
  `PEERS`, `HAVE`, `REQUEST`, `PIECE`, `BLOCK`, `TX`.
- **Torrent-artiger Chain-Sync:** Jeder Node schreibt ein `chain.dat.torrent`
  Manifest (Infohash über alle Piece-Hashes, ein Block = ein Piece, Genesis und
  `piece.N`). Beim Verbinden tauschen Nodes dieses Manifest aus und laden
  fehlende Pieces über `REQUEST`/`PIECE` nach. RPC `TORRENT` zeigt das Manifest.
  Das ist ein BitTorrent-*artiger* Swarm über das eigene P2P-Protokoll – **kein**
  offizielles BitTorrent-Wire-Protokoll, kein DHT, kein Tracker, keine Magnet-Links.
- Peers tauschen Blöcke und den Mempool untereinander aus; `CHAIN` und
  `MEMPOOL` liefern einen vollständigen Stand pro RPC-Verbindung.
- Sobald ein Node auf einer öffentlichen IP oder `.onion`-Adresse läuft und du
  den Seed teilst, kann jeder mit `SaveCoins.Node.exe --seed <endpoint>` beitreten.
- Die GUI startet den lokalen Node **automatisch beim Programmstart** (abschaltbar
  im Tab *Node & Mining*). Ist unter *Einstellungen* Tor aktiv, übernimmt der
  eingebettete Node automatisch den SOCKS5-Proxy; `.onion`-Seeds funktionieren
  damit ohne zusätzliche Eingabe.
- Die Wallet synchronisiert sich automatisch alle ~30 Sekunden mit dem Node und
  kann zusätzlich manuell `sync --chain --mempool` aufrufen.

## Transaktionsgebühren (1–2 %)

- Der Miner setzt den MerkleRoot auf
  `SHA512("svc-testnet-coinbase:" + Empfängeradresse)`. Der Node lehnt einen
  Block ab, wenn die übermittelte Adresse nicht dazu passt.
- Jede Transaktion enthält `tx_fee`, `tx_fee_rate` und `tx_fee_to`.
- Der Node akzeptiert nur Sätze zwischen **0,01 und 0,02** und nur eine Gebühr,
  die exakt zu `CalculateFee(amount, rate)` passt.
- Empfänger der Gebühr ist die Coinbase-Adresse des Tip-Blocks – also der Miner,
  auf dessen Block die Transaktion aufbaut.
- Das Demo-Ledger rechnet in **ganzen SVC**. Deshalb ist der Mindestbetrag
  **100 SVC**; nur so bleibt die tatsächliche Gebühr im Rahmen von 1–2 %.
  Beispiel: 100 SVC → 1 SVC bei 1 %, 2 SVC bei 2 %.

```bat
SaveCoins.Wallet.exe transfer --from patri --to bob --amount 100 --fee-rate 0.01
SaveCoins.Wallet.exe tx --from patri --to bob --amount 100 --fee-rate 0.02 --fee-to <miner-adresse>
SaveCoins.Wallet.exe broadcast --node <rpc-endpoint> --file transactions\<txid>.tx
```

## Automatische Difficulty

Die Kette passt die Difficulty alle **10 Blöcke** an die gemessene Blockzeit an
(Ziel: **60 s/Block**, pro Epoche maximal Faktor 2, Grenzen 8–32 Bits). Der Node
meldet die Difficulty für den *nächsten* Block über `TIP` und lehnt Blöcke mit
falscher Difficulty ab.

- CLI-Miner übernimmt die Node-Difficulty automatisch, solange `--difficulty`
  nicht explizit gesetzt wird.
- GUI:Checkbox **Difficulty vom Node übernehmen (auto)** ist standardmäßig aktiv.
- `--loop` holt nach jedem Block erneut `TIP` und baut automatisch weiter.

## Mining auf die eigene Wallet

```bat
REM Ein Block, Reward automatisch an die Adresse des Wallets "patri"
SaveCoins.Miner.exe mine --node <rpc-endpoint> --wallet patri --difficulty 12

REM Dauerbetrieb: nach jedem Block TIP neu holen und Kette automatisch weiterbauen
SaveCoins.Miner.exe mine --loop --blocks 100 --duration 21600 --wallet patri --node <rpc-endpoint>
```

In der GUI: Tab **Node & Mining** → Node starten, difficulty/threads wählen,
**Auto-Mining** und **Reward auto-claimen** aktivieren, dann *Mining starten*.

## Keine lokale Geld-Simulation mehr

Der Befehl `credit` und die GUI-Schaltfläche *Gutschrift simulieren* wurden
entfernt. `Engine.Credit` wirft jetzt eine `InvalidOperationException`.
Guthaben entsteht nur noch durch:

- verifizierte Coinbase-Rewards (`claim`, automatisch in der GUI), oder
- signierte Transaktionen (`transfer` / `tx` + `broadcast`).

Vor dem Entfernen wurde ein Backup angelegt und aus dem Projektordner in
`C:\Users\patri\AppData\Local\Temp\opencode\svc-backup-20261127-021538`
verschoben. Es enthält `ledger.txt`, `history.txt`, Konfiguration und Chain-Dateien.

## 6-Stunden-Lauf

Ein geprüfter Dauerlauf in einer isolierten Kopie läuft über
`sixhour_run.ps1` (temporärer Ordner `svc-6h-run`). Er minet mit
`--loop --duration 21600`, automatischer Difficulty und Reward-Adresse des
Wallets `patri`, löst danach alle Blöcke ein und übernimmt nur neue,
verifizierte Coinbase-UTXOs in `ledger.txt`. Ergebnis steht am Ende in
`C:\Users\patri\AppData\Local\Temp\opencode\sixhour-result.txt` und
`svc-sixhour-run.log`. Der Lauf startet von der vereinheitlichten `chain.dat`.

Manuell:

```bat
SaveCoins.Miner.exe mine --loop --duration 21600 --wallet patri --node 127.0.0.1:9400
SaveCoins.Wallet.exe claim --node 127.0.0.1:9400 --name patri
```

## Wallet-Funktionen

CLI (`SaveCoins.Wallet.exe`):

| Befehl | Funktion |
| --- | --- |
| `new`, `list`, `show`, `address` | PQ-Wallets anlegen und anzeigen |
| `balance` | Guthaben aus lokalen UTXOs |
| `transfer` |.signierte Überweisung mit 1–2 % Gebühr direkt ins Ledger |
| `tx`, `sign`, `verify`, `broadcast` | Transaktion erstellen, PQ-signieren, prüfen, an Node senden |
| `sync --chain --mempool` | Chain und Mempool vom Node ziehen |
| `claim` | Verifizierte Coinbase-Rewards einlösen (TXID = Blockhash) |
| `encrypt`, `decrypt` | Wallet-Datei mit PBKDF2 + AES-256-CBC schützen |

Neue Wallets erhalten **4096 Einmal-Signaturen** (Merkle-Höhe 12). Bestehende
Wallets behalten ihre gespeicherte Höhe (z. B. 16 Signaturen bei `patri`).
Die Engine baut den Baum beim ersten Signieren und hält ihn im Prozess cache;
dadurch kostet nur die erste Signatur eines Wallets mehrere Sekunden.

CLI und GUI nutzen dieselbe Engine, dasselbe `ledger.txt` und dieselbe
`chain.dat`. Die GUI startet den eingebetteten Node automatisch (abschaltbar),
minet auf den aktuellen Tip und claimed den Reward automatisch. Die alte
`getrennte` Chain `chain-walletgui.dat` wurde entfernt; ihr Stand wurde in
`chain.dat` übernommen.

## Node öffentlich starten

Voraussetzungen: `SaveCoins.Node.exe`, ein erreichbarer Port, optional Tor.

```powershell
.\start-node.ps1 -Port 9333 -RpcPort 9400 -TorProxy 127.0.0.1:9050 -Advertise "<p2p-onion>:9333"
```

`torrc`-Vorlage:

```
SocksPort 127.0.0.1:9050
HiddenServiceDir C:\tor\savecoins-p2p
HiddenServicePort 9333 127.0.0.1:9333

HiddenServiceDir C:\tor\savecoins-rpc
HiddenServicePort 9400 127.0.0.1:9400
HiddenServiceAuthorizeClient stealth deinwallet
```

Den RPC-Hidden-Service **nie ohne `HiddenServiceAuthorizeClient`** veröffentlichen;
sonst kann jeder die Kette lesen und Transaktionen einspeisen. Der RPC-Listener
selbst bindet nur an `127.0.0.1`.

Weitere Geräte verbinden:

```bat
SaveCoins.Node.exe --port 9333 --tor 127.0.0.1:9050 --seed <p2p-onion>:9333
SaveCoins.Wallet.exe sync --node <rpc-onion>:9400 --tor 127.0.0.1:9050 --chain --mempool
```

`.\sync-devices.ps1 -Nodes <rpc-endpoint1>,<rpc-endpoint2>` zeigt mehrere
Geräte/Knoten gleichzeitig an.

## Bekannte Grenzen

- Kein Fork-Wahl nach kumulierter Arbeit; der Node nimmt den ersten gültigen
  Anschluss an eine Kette an.
- Der torrent-artige Sync nutzt nur SaveCoins-Peers; andere BitTorrent-Clients
  können die Chain nicht direkt laden.
- Keine echte UTXO-Validierung im Knoten; der Mempool ist ein Gossip-Cache,
  das Ledger liegt lokal in `ledger.txt`.
- Die Difficulty wird alle 10 Blöcke angepasst, aber es gibt keinen Schutz vor
  Sybil/Eclipse und keine Fork-Wahl nach kumulierter Arbeit.
- Lamport-OTS ist zustandsbehaftet: neue Wallets haben **4096 Signaturen**, alte
  Wallets behalten ihre gespeicherte Anzahl. Nach Verbrauch neu anlegen.
- Wallet-Verschlüsselung ist ein Prototyp (PBKDF2 10.000 Runden, AES-256-CBC),
  kein auditiertes Format. Das Passwort ist nicht wiederherstellbar.
- Tor verbirgt die IP, nicht Beträge oder Zeitstempel.
- Kein Marktwert, keine Deckung, keine Audits. Bitte als Lehrprototyp behandeln.
