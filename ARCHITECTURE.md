# SaveCoins – Architektur (Prototyp)

## Überblick

| Komponente | Datei | Aufgabe |
| --- | --- | --- |
| Krypto/Konsens-Bausteine | `Core.cs` | SHA-512, Merkle-Root, Adressen, Gebühren, Difficulty |
| Genesis | `Genesis.cs` | Genesis-Header und Coinbase-Adresse |
| Node/P2P/RPC | `Node.cs` | Peers, Mempool, Chain, TORRENT/HAVE/REQUEST/PIECE, RPC |
| Wallet-Engine | `WalletEngine.cs` | Schlüssel, UTXOs, Signaturen, Verschlüsselung, Node-RPC |
| Wallet-CLI | `WalletCli.cs` | schlanke Kommandozeile über der Engine |
| Wallet-GUI | `WalletGui.cs` | WinForms-Oberfläche über derselben Engine |
| Miner-CLI | `CliMiner.cs` | `--loop`, `--blocks`, `--duration`, `--wallet` |
| Miner-GUI | `Program.cs` | klassischer WinForms-Miner |

Alle ausführbaren Programme werden aus denselben Quelldateien gebaut
(`build.bat`). GUI und CLI teilen sich `ledger.txt`, `wallet/` und `chain.dat`.

## Datendateien

| Datei | Inhalt |
| --- | --- |
| `chain.dat` | einzige Blockchain; ein Block pro Zeile |
| `chain.dat.torrent` | Manifest: Infohash, Pieces, Genesis, `piece.N` |
| `ledger.txt` | lokale UTXOs (`txid|adresse|betrag|zeit`) |
| `history.txt` | Ereignisprotokoll |
| `wallet.config` | RPC/P2P, Tor, Gebührensatz, Auto-Start, Seeds |
| `wallet/<name>.pqkey` | Root, Index, Baumhöhe und Seed (optional verschlüsselt) |
| `signatures/*.sig` | PQ-Signaturen mit Index, Höhe, Pfad, Root, Adresse |
| `transactions/*.tx` | signierte Transaktionsentwürfe |

## Block und Proof of Work

Der Header hat 152 Byte: Version, Height, Previous Hash, MerkleRoot, Timestamp,
Difficulty (int32 LE), Nonce (uint64 LE). Der Hash ist
`DoubleSHA512(header)`. Der Miner zählt führende Nullbits; der Node prüft PoW,
Zeitstempel, Anschluss an den Tip und die erwartete Difficulty.

Der MerkleRoot eines Coinbase-Blocks ist

```
SHA512("svc-testnet-coinbase:" + Empfängeradresse)
```

und bindet den Reward damit an den Header. Der Node lehnt einen Block ab, wenn
die zusätzlich übermittelte Adresse nicht zu diesem Root passt. Die Wallet
verifiziert beim `claim` Header-Hash, Nullbits und Coinbase-Root erneut; die
Blockhash dient als TXID, damit ein Block nicht doppelt gutgeschrieben wird.

## Difficulty

Alle 10 Blöcke wird die gemessene Blockzeit ausgewertet. Ziel sind 60 s/Block;
pro Epoche ist höchstens Faktor 2 erlaubt, die Grenzen liegen bei 8–32 Bits.
`TIP` meldet die Difficulty des *nächsten* Blocks. Der Node lehnt `persist` mit
abweichender Difficulty ab; CLI und GUI übernehmen den Wert standardmäßig
automatisch.

## UTXO-Ledger und Gebühren

`ledger.txt` ist ein lokales UTXO-Set. Transferierte Beträge, Wechselgeld und
Gebühr werden als eigene UTXOs geschrieben. Der Gebührensatz liegt zwischen
0,01 und 0,02; bei ganzen SVC-Zahlen ergibt sich daraus ein Mindestbetrag von
100 SVC. Der Gebührenempfänger ist die Coinbase-Adresse des Tip-Blocks.

Signierte Transaktionen enthalten `tx_fee`, `tx_fee_rate`, `tx_fee_to`,
`tx_change` und `tx_inputs`. Der Node prüft nicht nur den Bereich, sondern auch
ob die Gebühr exakt zu `Crypto.CalculateFee(amount, rate)` passt.

## Post-quantum-Signaturen

Lamport-One-Time-Signatures (256 Bits, SHA-512) werden in einem Merkle-Baum
organisiert.

- Neue Wallets: Höhe 12 → 4096 Einmal-Signaturen.
- Alte Wallets: gespeicherte Höhe (z. B. 4 → 16 Signaturen) bleibt gültig.
- Jeder Signatoreintrag trägt `height`, `index`, `path`, `root` und `address`.
- Der Baum wird nach dem ersten Aufbau im Prozess gecacht; danach ist das
  Signieren praktisch sofort.

Die optionale Verschlüsselung speichert unter `type=pq-merkle-lamport-enc-v1`
nur Adresse, Höhe und einen Base64-Block aus Salt (16 Byte), IV (16 Byte) und
AES-256-CBC-Chiffre. Der Schlüssel kommt aus PBKDF2 mit 10.000 Runden. Das ist
kein auditiertes Produktivformat.

## P2P und torrent-artiger Sync

Nachrichten: `HELLO`, `PEERS`, `TORRENT`, `HAVE`, `REQUEST`, `PIECE`, `BLOCK`,
`TX`. Peers tauschen Blöcke und den Mempool aus. Das Manifest enthält einen
Infohash über alle Block-Hashes, einen Piece pro Block, Genesis und
`piece.<height>`. Fehlende Pieces werden wie bei BitTorrent angefragt und
nacheinander nachgeladen.

Das ist bewusst **kein** BitTorrent-Wire-Protokoll, kein DHT und kein Tracker.
Andere BitTorrent-Clients können die Chain nicht direkt lesen.

## Tor

Der P2P-Teil unterstützt SOCKS5 (`.onion`-Seeds). Der RPC-Listener bindet nur an
`127.0.0.1`; für öffentliche Wallets sollte er als Hidden Service mit
`HiddenServiceAuthorizeClient` veröffentlicht werden. Die GUI übernimmt die
Tor-Einstellungen automatisch für den eingebetteten Node.

## Bekannte Grenzen

- Kein Fork-Wahl nach kumulierter Arbeit.
- Keine echte UTXO-Validierung im Knoten; der Mempool ist ein Gossip-Cache.
- Keine audited Kryptografie, kein Schutz vor Sybil/Eclipse.
- Tor verbirgt keine Beträge oder Zeitstempel.
- Kein Marktwert, keine Deckung, kein Produktivbetrieb.
