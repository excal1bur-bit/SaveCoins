# SaveCoins (SVC)

Ein **Lehrprojekt**: eine Blockchain mit Double-SHA-512-Proof-of-Work,
post-quantum Wallet und einem Tor-integrierten P2P-Netz.

> **Kein Produktivsystem.** Kein live Netz, kein Marktwert, keine geprüfte Kryptografie.
> Alles läuft lokal bzw. über einen von dir selbst betriebenen Tor-Daemon.

## Warum SHA-512 und warum hashbasierte Signaturen?

- Bitcoin nutzt Double-SHA-256. SHA-512 liefert 512 Bit Digests und ist auf
  64-Bit-CPUs schneller. Wichtig: **Nullstellen gehen nicht aus** – bei 18 führenden
  Nullbits bleiben rund 2^494 gültige Hashes; die Difficulty regelt die Blockzeit.
- Der echte Quanten-Vorteil: Grover halbiert die Security-Bits. SHA-512 behält
  quantenmechanisch ~256 Bit. Shor würde ECDSA brechen – deshalb nutzt der Wallet
  **Lamport-OTS im SHA-512-Merkle-Baum** statt ECDSA. Produktionsziel: SPHINCS+ (FIPS 205).

## Komponenten

| Executable | Zweck |
|---|---|
| `Sha512Miner.exe` | WinForms-Miner mit Difficulty-Anzeige und Hashrate |
| `SaveCoins.Miner.exe` | CLI-Miner (`mine`, `verify`), Multi-Thread |
| `SaveCoins.Wallet.exe` | PQ-Wallet, UTXO-Ledger, Transaktionen, Tor-Sync/Broadcast (CLI) |
| `SaveCoins.WalletGui.exe` | Vollständige Wallet-GUI (WinForms) mit allen Anwenderfunktionen |
| `SaveCoins.Node.exe` | P2P-Mesh, Block-Pieces, Mempool, RPC, Tor-SOCKS5 |

Gemeinsamer Kern: `Core.cs` (Blockheader, Crypto, Miner, SOCKS5).
Die Wallet-Logik liegt in `WalletEngine.cs` und wird von CLI und GUI gemeinsam genutzt –
beide schreiben auf dasselbe Format (`wallet/`, `ledger.txt`, `history.txt`).

Der Blockheader hat 152 Byte:

```
version(4) | prevHash(64) | merkleRoot(64) | timestamp(8) | difficulty(4) | nonce(8)
```

Der Genesis-Block aus dem ersten Mine (`Nonce 170855`, 20 Nullbits bei Difficulty 18)
liegt in `Genesis.cs`.

## Build

```bat
build.bat
```

Danach liegen fünf EXEs im Projektverzeichnis. Die Quellen sind mit dem
.NET-Framework-4.0-Compiler (`csc.exe`) kompatibel; es werden keine NuGet-Pakete benötigt.
Hinweis: `build.bat` überschreibt alle EXEs – laufende GUI-Prozesse (`Sha512Miner.exe`,
`SaveCoins.WalletGui.exe`) vorher schließen, sonst meldet der Compiler CS0016.

## Netzwerkbetrieb ohne Tor (lokaler Test)

```bat
SaveCoins.Node.exe --port 9333 --rpc-port 9400
```

In einer zweiten Konsole:

```bat
SaveCoins.Node.exe --port 9334 --seed 127.0.0.1:9333 --rpc-port 9401
```

Interaktive Node-Kommandos: `status`, `chain`, `peers`, `connect <host:port>`,
`mine [--message ...] [--difficulty n]`, `wait <s>`, `quit`.

Für Skripte: `--commands <datei>` liest Kommandos aus einer Textdatei.

Der Knoten gossipet neue Blöcke (`BLOCK`) und Transaktionen (`TX`). Beim Verbinden
tauschen Peers `HELLO`, `PEERS` und `HAVE` aus; fehlende Blöcke werden torrent-artig
als `REQUEST`/`PIECE` nachgeholt. Jeder empfangene Block wird vor dem Annehmen
vollständig verifiziert (Double-SHA-512, Hashgleichheit, führende Nullbits, Prev-Hash).

## Tor-Integration

Voraussetzung: ein laufender Tor-Daemon mit SOCKS5 (Standard `127.0.0.1:9050`).
Tor selbst ist **nicht** im Repository enthalten.

Beispiel-`torrc`:

```
SocksPort 127.0.0.1:9050

HiddenServiceDir C:\tor\p2p
HiddenServicePort 9333 127.0.0.1:9333

HiddenServiceDir C:\tor\rpc
HiddenServicePort 9400 127.0.0.1:9400
```

Nach dem Start von Tor steht die `.onion`-Adresse in
`C:\tor\p2p\hostname` bzw. `C:\tor\rpc\hostname`.

Node mit Tor:

```bat
SaveCoins.Node.exe --port 9333 --tor 127.0.0.1:9050 --advertise <p2p-onion>:9333 --rpc-port 9400 --seed <peer-onion>:9333
```

- `--tor` leitet **alle** ausgehenden Peer-Verbindungen über SOCKS5.
- `--advertise` ist die Adresse, die other Peers im `HELLO`/`PEERS`-Austausch sehen.
- `.onion`-Seeds funktionieren nur mit `--tor`.
- Der RPC-Listener bindet nur an `127.0.0.1`; der Hidden Service macht ihn als
  `.onion` erreichbar. Für den RPC-Port sollte `HiddenServiceAuthorizeClient`
  verwendet werden, damit nur dein Wallet ihn erreichen kann.

Wallet über Tor:

```bat
SaveCoins.Wallet.exe sync --node <rpc-onion>:9400
SaveCoins.Wallet.exe sync --node <rpc-onion>:9400 --chain --mempool
SaveCoins.Wallet.exe broadcast --node <rpc-onion>:9400 --file transactions\<txid>.tx
```

Bei Zielen ohne `.onion` verbindet der Wallet direkt, solange kein `--tor` gesetzt ist.
`--tor host:port` erzwingt den Proxy auch für normale Hosts.

## Testnetz (Miner + Wallet integriert)

```powershell
cd testnet
.\run-testnet.ps1
```

Das Skript startet drei verkettete Knoten, minet den ersten Block direkt in das
Netz, prüft die Ausbreitung auf alle Knoten und bucht den Reward ins Wallet.
Details und Hinweise zum öffentlichen Betrieb stehen in `testnet/README.md`.

**Ehrlichkeit:** Von hier aus gibt es keinen öffentlich erreichbaren Server. Das
Testnetz wird öffentlich, indem du einen Knoten auf einer erreichbaren Maschine
bzw. als Tor-Hidden-Service startest und den Seed teilst.

Miner mit Node-Anbindung:

```bat
SaveCoins.Miner.exe mine --node 127.0.0.1:9400 --address <SVC-Adresse> --difficulty 12
```

- Der Miner holt vor dem Mining `TIP` vom Node (Prev-Hash und Difficulty).
- Die Reward-Adresse wird als `SHA512("svc-testnet-coinbase:" + Adresse)` im
  MerkleRoot gebunden; der Knoten lehnt abweichende Adressen ab.
- Nach dem Fund submitted er den Block per `SUBMIT` an den Node, der ihn
  validiert und an alle Peers gossipt.

Wallet-Reward einlösen:

```bat
SaveCoins.Wallet.exe claim --node 127.0.0.1:9400 --name patri
```

`claim` verifiziert jeden Coinbase-Block unabhängig (Double-SHA-512, Nullbits,
MerkleRoot-Bindung) und benutzt die Blockhash als TXID – ein Block kann nicht
zweimal gutgeschrieben werden. In der GUI gibt es dafür die Schaltfläche
**„Rewards vom Testnetz holen"** im Tab *Empfangen*.

## Wallet-GUI

```bat
SaveCoins.WalletGui.exe
```

Die GUI deckt dieselben Funktionen wie die CLI ab und ist in sieben Registerkarten gegliedert:

| Tab | Funktionen |
|---|---|
| Übersicht | Empfangsadresse + Kopieren, Guthaben, UTXO-Anzahl, PQ-Signaturplätze, Node-Status, Schnellaktionen, Ereignisprotokoll |
| Senden | Empfänger aus Kontakten oder Adresse, Betrag, Transaktion erstellen & PQ-signieren, Vorschau, an Node broadcasten |
| Empfangen | Adresse anzeigen/kopieren, lokale Demo-Gutschrift simulieren |
| Verlauf | chronologische Liste aller Ereignisse (Erstellung, Gutschrift, TX, Signatur, Broadcast) |
| Kontakte | Adressbuch hinzufügen/entfernen, Doppelklick übernimmt Adresse ins Sendeformular |
| Signatur | beliebige Nachricht PQ-signieren und Signaturdatei verifizieren |
| Einstellungen | Node-Endpoint, Tor-SOCKS5, Tor-Zwang speichern und Verbindung testen |

Oben rechts: **Neu** (Wallet anlegen), **Backup** (Seed/Merkle-Root anzeigen – geheim halten!),
**Aktualisieren** / **Node-Status**. Node-Abfragen und Broadcast laufen im Hintergrund
(`BackgroundWorker`), damit die Oberfläche nicht blockiert. Konfiguration wird in
`wallet.config` gespeichert.

Alle Daten liegen im selben Format wie bei der CLI – ein Wechsel zwischen GUI und CLI
ist jederzeit ohne Migration möglich. Die Demo-Gutschrift im Tab „Empfangen" schreibt
nur in den lokalen `ledger.txt`, nicht in eine echte Blockchain.

## Wallet-Kommandos (CLI)

```bat
SaveCoins.Wallet.exe new --name patri
SaveCoins.Wallet.exe address --name patri
SaveCoins.Wallet.exe balance --name patri
SaveCoins.Wallet.exe credit --address <addr> --amount 50 --txid <blockhash>
SaveCoins.Wallet.exe sign --name patri --message "Hallo"
SaveCoins.Wallet.exe verify --file signatures\patri.0.sig --message "Hallo"
SaveCoins.Wallet.exe tx --from patri --to <addr> --amount 10
SaveCoins.Wallet.exe transfer --from patri --to <addr> --amount 10
```

**Wichtig:** Jeder Lamport-Blattindex darf nur **einmal** signiert werden. Der Wallet
zählt die verwendeten Indizes in `wallet/<name>.pqkey`. Nach 16 Signaturen muss ein
neuer Wallet erzeugt werden. Für Produktion: zustandsloses SPHINCS+.

## Was für ein echtes Netz noch fehlt

1. **Konsens**: Fork-Choice nach kumulierter Arbeit statt „erster gültiger Anschluss",
   Difficulty-Adjustment alle 2016 Blöcke, Coinbase-Reife.
2. **Transaktionen im Knoten**: UTXO-Validierung, Gebühren, Merkle-Root aus echten
   Transaktionen statt aus einer Nachricht. Der aktuelle Mempool ist nur ein Gossip-Cache.
3. **Peer-Discovery**: DHT/Kademlia statt Seed-Listen und Peer-Austausch.
4. **Anonymität**: Tor schützt die IP, **nicht** Beträge, Zeitstempel oder Metadaten.
   Für echte finanzielle Privatsphäre wären z. B. Confidential Transactions nötig.
5. **Betrieb**: Authentifizierte Hidden Services, Key-Store-Verschlüsselung,
   Update-Mechanismus, Monitoring, Sybil-/Eclipse-Schutz.

## Lizenz / Haftung

Ohne Gewähr. Keine finanzielle Beratung. Nicht für den Produktionseinsatz gedacht.
