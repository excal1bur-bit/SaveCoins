# SaveCoins (SVC) – Testnetz-Prototyp

> **Kein Produktivsystem.** Test-CoAins ohne Marktwert oder Deckung, keine
> auditierte Kryptografie, keine Konsenssicherheit gegen Angreifer. Tor verbirgt
> die IP-Adresse, nicht Beträge oder Zeitstempel.

## Aktueller Stand

- **Eine Chain für alles:** `chain.dat` wird von GUI, CLI-Miner und
  `SaveCoins.Node.exe` gemeinsam benutzt. Die alte `chain-walletgui.dat` wurde
  entfernt; ihr Stand (30 Blöcke) wurde übernommen.
- **Eine Wallet-Engine:** `WalletCli.cs` und `WalletGui.cs` nutzen beide
  `WalletEngine.cs` – identische Schlüssel, UTXOs, Gebühren, Signaturen und
  Node-RPCs.
- **Gebühren:** 1–2 %, bei ganzen SVC-Zahlen mindestens 100 SVC pro Transfer.
  Der Node prüft `tx_fee`, `tx_fee_rate` und `tx_fee_to` gegen die signierte
  Transaktion.
- **Difficulty:** alle 10 Blöcke, Ziel 60 s/Block, Faktor 0,5–2 je Epoche,
  Grenzen 8–32 Nullbits. Miner holen die nächste Difficulty per `TIP`.
- **Torrent-artiger Sync:** `TORRENT`-Manifest (Infohash, Pieces, Genesis),
  anschließend `HAVE`/`REQUEST`/`PIECE` über das eigene P2P-Protokoll. Kein
  offizielles BitTorrent, kein DHT, kein Tracker.
- **Tor:** `.onion`-Peers gehen über SOCKS5; der RPC lauscht nur auf Loopback und
  sollte als authentifizierter Hidden Service veröffentlicht werden.
- **Keine lokale Geld-Simulation:** `credit` und die GUI-Gutschrift wurden
  entfernt. Guthaben entsteht nur aus verifizierten Coinbase-Rewards oder
  signierten Transaktionen.

## Build

```bat
build.bat
```

Erzeugt `Sha512Miner.exe`, `SaveCoins.Miner.exe`, `SaveCoins.Wallet.exe`,
`SaveCoins.Node.exe` und `SaveCoins.WalletGui.exe`.

## GUI

`SaveCoins.WalletGui.exe` startet den lokalen Node automatisch (abschaltbar im
Tab *Node & Mining*) und übernimmt die Tor-Einstellungen. Tabs: Übersicht,
Senden, Empfangen, Node & Mining, Verlauf, Kontakte, Signatur, Einstellungen.

Im Tab *Einstellungen* gibt es **Wallet verschlüsseln** und
**Wallet entschlüsseln**. Verschlüsselte Wallets fragen beim Auswählen nach dem
Passwort.

## CLI

```bat
SaveCoins.Wallet.exe new --name alice
SaveCoins.Wallet.exe list
SaveCoins.Wallet.exe show --name alice --private
SaveCoins.Wallet.exe balance --name alice
SaveCoins.Wallet.exe transfer --from alice --to bob --amount 100 --fee-rate 0.01
SaveCoins.Wallet.exe tx --from alice --to bob --amount 100 --fee-rate 0.02
SaveCoins.Wallet.exe broadcast --file transactions\<txid>.tx
SaveCoins.Wallet.exe claim --name alice --node 127.0.0.1:9400
SaveCoins.Wallet.exe sync --node 127.0.0.1:9400 --chain --mempool
SaveCoins.Wallet.exe sign --name alice --message "Beispiel"
SaveCoins.Wallet.exe verify --file signatures\alice.0.sig --message "Beispiel"
SaveCoins.Wallet.exe encrypt --name alice --password geheim123
SaveCoins.Wallet.exe decrypt --name alice --password geheim123
```

`--tor 127.0.0.1:9050` leitet Node-Verbindungen über Tor. Ohne `--password`
fragt die CLI bei verschlüsselten Wallets interaktiv nach.

Mining:

```bat
SaveCoins.Miner.exe mine --loop --blocks 100 --wallet alice --node 127.0.0.1:9400
SaveCoins.Miner.exe mine --loop --duration 21600 --wallet alice --node 127.0.0.1:9400
```

Ohne explizites `--difficulty` wird die Difficulty vom Node übernommen.

## Signaturen und Verschlüsselung

Neue Wallets verwenden einen Merkle-Baum der Höhe 12 mit **4096 Lamport-One-Time-
Signaturen**. Bestehende Wallets behalten ihre gespeicherte Höhe (z. B. 16 bei
`patri`); alte Signaturen bleiben verifizierbar. Der Baum wird im Prozess
gecacht, sodass nur die erste Signatur eines Wallets mehrere Sekunden dauert.

Die Verschlüsselung nutzt PBKDF2-SHA1 (10.000 Runden) und AES-256-CBC mit
zufälligem Salt und IV. Sie ist ein Prototyp, kein auditiertes Format; ein
vergessenes Passwort ist nicht wiederherstellbar.

## Öffentlicher Betrieb

Siehe [`public/README.md`](public/README.md) für Tor-Hidden-Service,
`start-node.ps1`, `sync-devices.ps1` und die bekannten Grenzen. Von diesem
Rechner aus wird **kein** öffentlicher Server betrieben.

## Aufräumen

Entfernt wurden: `NextChain/` (inkl. alter Node- und Tor-Prozesse),
`_cryptotest.*`, `_pubtest.*`, `HelloWorld.exe`, das veraltete `testnet/`-Paket
und die doppelte `chain-walletgui.dat`. Ein Sicherungsstand liegt außerhalb des
Projekts unter
`C:\Users\patri\AppData\Local\Temp\opencode\svc-backup-20261127-021538`.
