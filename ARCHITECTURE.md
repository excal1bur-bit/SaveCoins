# SaveCoins (SVC) – Beispielarchitektur

> **Status: Prototyp / Lehrprojekt.** Kein live Netz, keine echten Coins, kein Marktwert.
> Der lokale Ledger in `ledger.txt` ist eine Demo, keine Blockchain.

## 1. Ziele und wichtigste Korrekturen

**Nullstellen werden nicht „aufgebraucht".** Bei SHA-512 gibt es 2^512 mögliche
Digests. Bei 18 führenden Nullbits bleiben rund 2^494 gültige Hashes übrig. Jeder
neue Block Header (anderer Timestamp, andere Transaktionen, anderer
Previous-Hash) erzeugt ein völlig neues Suchfeld. Auch Bitcoin „läuft nicht voll":
die Difficulty wird alle 2016 Blöcke an die Hashrate angepasst, damit die
Blockzeit bei ~10 Minuten bleibt. Ein Wechsel des Hashverfahrens ist deshalb
keine Notwendigkeit, sondern eine Designentscheidung.

**Der berechtigte Zukunftsaspekt ist Quantencomputing.** Grover beschleunigt
Brute-Force-Suche quadratisch: SHA-256 hat quantenmechanisch ~128 Bit
Preimage-Sicherheit, SHA-512 ~256 Bit. Das ist ein solides Argument für SHA-512.
Shor bedroht dagegen ECDSA – auch Bitcoin –, nicht den Hash. Deshalb nutzt der
Wallet **hashbasierte Signaturen** statt ECDSA: Die Sicherheit hängt dann nur
noch an SHA-512. Produktionsziel ist SPHINCS+ (FIPS 205) oder ML-DSA
(FIPS 204) aus einer geprüften Bibliothek.

**Der Name erzeugt keine Stabilität.** „SaveCoins" ist der gewählte Name, aber
Preisstabilität entsteht nicht durch einen Namen und nicht durch SHA-512.
Der Prototyp garantiert eine *vorhersehbare Emission* (fixe Reward, Halving),
also Netz-/Emissionsstabilität. Preisstabilität wäre ein separat zu
definierendes,风险behaftetes Ziel (z. B. elastisches Supply mit Oracle) und ist
hier **nicht** implementiert.

## 2. Konsens-Grundlagen

| Parameter | Wert | Anmerkung |
|---|---|---|
| PoW | Double-SHA-512 | `SHA512(SHA512(header))` |
| Digest | 64 Byte | doppelt so groß wie Bitcoin |
| Difficulty | führende Nullbits | im Prototyp; Produktion: 512-Bit-Target via `BigInteger` |
| Zielblockzeit | 10 Minuten | wie Bitcoin |
| Adjustment | alle 2016 Blöcke | Target-Pivot, begrenzt auf Faktor 4 je Intervall |
| Chainwahl | höchste kumulierte Arbeit | nicht „längste Kette" |
| Reward | 50 SVC | Halving alle 210.000 Blöcke (Anlehnung) |
| Coinbase-Reife | 100 Blöcke | Ausgaben erst nach 100 Bestätigungen |

## 3. Blockheader (152 Byte)

| Offset | Länge | Feld |
|---|---:|---|
| 0 | 4 | Version (int32, LE) |
| 4 | 64 | Previous Block Hash (SHA-512) |
| 68 | 64 | Merkle Root (SHA-512-basiert) |
| 132 | 8 | Unix Timestamp (int64, LE) |
| 140 | 4 | Difficulty Bits (int32, LE) |
| 144 | 8 | Nonce (uint64, LE) |

Der 8-Byte-Nonce ist bewusst größer als bei Bitcoin: SHA-512 ist auf 64-Bit-CPUs
schneller, ein 32-Bit-Nonce wäre bei moderater Hashrate schnell erschöpft. In einem
echten Netz käme zusätzlich ein Extra-Nonce in der Coinbase-Transaktion hinzu.

Der Block aus dem Log ist ein gültiger Referenzblock: 152 Byte, Nonce 170.855,
20 führende Nullbits bei Difficulty 18, Hash
`00000C6C...B723929`.

## 4. Adressen und Wallet (post-quantum)

- Verfahren: **Lamport One-Time Signatures** in einem SHA-512-Merkle-Baum
  (Höhe 4, also 16 Einmal-Signaturen pro Wallet) – XMSS-artig, zustandsbehaftet.
- Seed: 32 zufällige Byte. Alle Geheimwerte werden deterministisch via
  `SHA512(seed || "L" || index || bit || choice)` abgeleitet.
- Öffentlicher Schlüssel: Merkle-Root aus den 16 Lamport-Public-Keys.
- Adresse: `S` + Base58Check(Version `0x00`, erste 20 Byte des Merkle-Root).
- Prüfsumme: erste 4 Byte von Double-SHA-512 – konsistent mit dem PoW, nicht
  kompatibel zu Bitcoin-Adressen.
- Signatur: Index + 256 freigelegte Geheimwerte + Lamport-Public-Key +
  Authentifizierungspfad. Verifikation prüft Hash-Ketten und Pfad bis zum Root.
- **WICHTIG:** Jeder Index darf nur einmal signiert werden. Der Wallet speichert
  deshalb einen Zähler. Wiederverwendung eines Index bricht die Sicherheit.
- Keystore in `wallet/<name>.pqkey` als Klartext-Hex → **nur Demo**. Produktion:
  SPHINCS+ (zustandslos), verschlüsselter Keystore (AES-GCM mit scrypt/PKDF2).

## 5. Komponenten

```
            +----------------+        +----------------+
            | GUI-Miner      |        | CLI-Miner      |  (Multi-Thread)
            | (WinForms)     |        | mine/verify    |
            +-------+--------+        +-------+--------+
                    |                        |
                    +----------+-------------+
                               |
                        +------v-------+
                        |  Core.cs     |  Blockheader, Crypto, HashEngine
                        |  PoW/Base58  |  (gemeinsam genutzt)
                        +------+-------+
                               |
        +----------------------+----------------------+
        |                      |                      |
+-------v--------+     +-------v--------+     +-------v--------+
| PQ Wallet CLI  |     | Node (Ziel)    |     | Ledger (Demo)  |
| keygen, sign   |     | Mempool, Chain |     | UTXO, History  |
| balance/transfer|    | P2P, JSON-RPC  |     | Dateibasiert   |
+----------------+     +----------------+     +----------------+
```

## 6. Ablauf eines Blocks

1. Transaktionen aus dem Mempool auswählen, Coinbase mit Reward + Gebühren bauen.
2. Merkle Root über alle Transaktionen mit SHA-512 berechnen.
3. Header mit Previous Hash, Timestamp und Difficulty füllen.
4. Nonce erhöhen, bis `DoubleSHA512(header)` das Difficulty-Ziel erfüllt.
5. Block validieren: PoW, Timestamp-Fenster, UTXO-Eingaben, Reward-Limit, Coinbase-Reife.
6. Block an die Kette mit der höchsten kumulierten Arbeit anhängen.
7. UTXO-Set aktualisieren; Coinbase erst nach 100 Blöcken ausgabefähig.

## 7. Bekannte Vereinfachungen / nächste Schritte

1. Difficulty als 512-Bit-`BigInteger`-Target statt Nullbit-Zähler.
2. Echte Transaktionen mit ECDSA-Signaturen und Gebühren.
3. P2P-Gossip, Mempool, Chain-Download und Reorg-Logik.
4. Persistenz in einer Datenbank statt Textdateien.
5. Migration auf SPHINCS+ (FIPS 205, zustandslos) und verschlüsselten Keystore.
6. Difficulty-Neukalibrierung an die tatsächliche SHA-512-Hashrate.

## 8. Build und Kommandos

`build.bat` erzeugt drei Executables aus denselben Quellen (unterschiedlicher
Einstiegspunkt über `/main`):

```
Sha512Miner.exe       GUI-Miner
SaveCoins.Miner.exe   CLI-Miner
SaveCoins.Wallet.exe  Wallet + Demo-Ledger
```

Beispiele:

```
SaveCoins.Miner.exe mine --difficulty 18 --threads 4 --message "Hello SHA-512 PoW"
SaveCoins.Miner.exe verify --header <152-Byte-Hex> --hash <64-Byte-Hex>
SaveCoins.Wallet.exe new --name patri
SaveCoins.Wallet.exe address --name patri
SaveCoins.Wallet.exe credit --address <addr> --amount 50 --txid <blockhash>
SaveCoins.Wallet.exe balance --name patri
SaveCoins.Wallet.exe transfer --from patri --to <addr> --amount 10
```
