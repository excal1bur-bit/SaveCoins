# SaveCoins Testnetz

> **Ehrlichkeit vorweg:** Ich kann von hier aus keinen öffentlich erreichbaren
> Server bereitstellen. Dieses Verzeichnis enthält ein **funktionierendes
> Multi-Knoten-P2P-Testnetz**, das mit denselben Protokollen arbeitet, die auch
> über öffentliche IPs oder Tor-Onion-Dienste laufen. Es wird *öffentlich*, indem
> du einen Knoten auf einer erreichbaren Maschine startest und den Seed teilst.

## Lokal starten und selbsttesten

```powershell
.\run-testnet.ps1
```

Das Skript:

1. startet drei Knoten (P2P 9333/9334/9335, RPC 9400/9401/9402) in eigenen
   Verzeichnissen `node1/`, `node2/`, `node3/` (jeweils mit eigener `chain.dat`),
2. verbindet node2 und node3 per Seed mit node1 (Mesh + Peer-Austausch),
3. mined den **ersten Block** mit `SaveCoins.Miner.exe --node 127.0.0.1:9400`
   und submitted ihn per RPC,
4. prüft per `STATUS`, ob alle drei Knoten Höhe 1 haben (Gossip funktioniert),
5. holt den Reward mit `SaveCoins.Wallet.exe claim` ins Wallet,
6. beendet die Knoten wieder.

Mit `.\run-testnet.ps1 -KeepRunning` bleiben die Knoten laufen. Die PIDs stehen
in `node-pids.txt`.

## Wie der Reward geschützt ist

Der Miner setzt den MerkleRoot auf

```
SHA512("svc-testnet-coinbase:" + Empfängeradresse)
```

und übermittelt die Adresse zusätzlich im `SUBMIT`-RPC. Der Knoten **lehnt den
Block ab**, wenn Adresse und MerkleRoot nicht übereinstimmen. Die Wallet
verifiziert beim `claim` zusätzlich und unabhängig:

- Double-SHA-512 des 152-Byte-Headers entspricht der Blockhash,
- führende Nullbits erfüllen die Difficulty,
- MerkleRoot entspricht `SHA512("svc-testnet-coinbase:" + eigene Adresse)`.

Die TXID der Gutschrift ist die **Blockhash** – ein Block kann daher nicht
zweimal gutgeschrieben werden. Der Reward beträgt im Prototyp 50 SVC.

## Öffentlich machen über Tor

Tor selbst ist nicht enthalten. Installiere Tor und ergänze in deiner `torrc`:

```
SocksPort 127.0.0.1:9050

HiddenServiceDir C:\tor\savecoins-p2p
HiddenServicePort 9333 127.0.0.1:9333

HiddenServiceDir C:\tor\savecoins-rpc
HiddenServicePort 9400 127.0.0.1:9400
HiddenServiceAuthorizeClient stealth deinwallet
```

Nach Neustart von Tor stehen die Namen in `C:\tor\savecoins-p2p\hostname`
und `C:\tor\savecoins-rpc\hostname`.

Knoten starten:

```bat
SaveCoins.Node.exe --port 9333 --rpc-port 9400 --tor 127.0.0.1:9050 --advertise <p2p-onion>:9333
```

Andere Teilnehmer verbinden sich mit:

```bat
SaveCoins.Node.exe --port 9333 --tor 127.0.0.1:9050 --seed <p2p-onion>:9333
```

Miner und Wallet über Tor:

```bat
SaveCoins.Miner.exe mine --node <rpc-onion>:9400 --address <deine-adresse>
SaveCoins.Wallet.exe claim --node <rpc-onion>:9400 --name patri
```

`HiddenServiceAuthorizeClient` ist für den RPC-Port dringend empfohlen – sonst
kann jeder die Kette lesen und Transaktionen einspeisen.

## Was dieses Testnetz noch nicht ist

- **Keine echte Konsensregel:** Der Knoten nimmt den ersten gültigen Anschluss
  an, noch keine Fork-Wahl nach kumulierter Arbeit.
- **Keine Difficulty-Adjustment:** Difficulty bleibt der Wert im Header.
- **Keine UTXO-Validierung im Knoten:** der Mempool ist ein Gossip-Cache;
  `claim` schreibt in ein lokales Demo-Ledger.
- **Kein Schutz vor Sybil/Eclipse** und keine echte Pseudonymität von Beträgen.
- Kein Marktwert. Es sind Test-CoAins ohne jede Deckung.
