# Android wallet (`android/`)

The Android app is a native single-screen wallet for `svc-v2`. It creates or
imports a P-521 key, keeps it on the phone, shows node and chain information,
and signs transfers locally before submitting them to a public payment node.

```
android/
  settings.gradle, build.gradle, gradle.properties
  gradlew, gradle/wrapper/
  app/build.gradle
  app/src/main/AndroidManifest.xml
  app/src/main/java/eu/savecoin/wallet/
    MainActivity.java   GUI and wallet flow
    SvcWallet.java      P-521 keys, address, canonical tx, ECDSA signature
    NodeClient.java     HTTPS JSON client for /api/*
    WalletStore.java    Android Keystore + AES-GCM sealed key storage
  app/src/main/res/     layout, theme, icon, network security config
```

## Compatibility

The app implements the same formats as the Rust code:

| Item | Format |
| --- | --- |
| Network | `svc-v2` |
| Curve | NIST P-521 (`secp521r1`) |
| Private key | 66-byte big-endian scalar, 132 hex chars |
| Public key | compressed SEC1, 67 bytes, 134 hex chars |
| Address | `svc1` + SHA-512(compressed public key), 128 hex chars |
| Transaction canonical bytes | `svc-v2|from|to|amount|fee|nonce|timestamp|public_key` |
| Transaction fee | node quote from `POST /api/fee` (size × 1 base unit/byte); no user override |
| Signature prehash | `SHA-512("SVC-SIGN-v2" | canonical)` |
| Signature encoding | fixed-width `r || s`, 132 bytes, 264 hex chars |
| Wallet JSON | version `3`, `secret` field, same as `svc-wallet` |

The crypto was checked against the Rust implementation and with independent
Python `cryptography` verification: the same private scalar produces the same
public key, the same address, the same canonical bytes, and a signature the
Rust node accepts. An end-to-end test mined to an app-format wallet, submitted a
locally signed transaction through `POST /api/tx`, mined it, and confirmed the
balance update.

## Build

Requirements:

- JDK 17 or 21.
- Android SDK with platform 35 and build-tools 35.
- Network access for Gradle and Maven Central on the first build.

```bash
cd android
export JAVA_HOME=/path/to/jdk-21
export ANDROID_HOME=/path/to/android-sdk
./gradlew assembleDebug
```

The debug APK is written to:

```
android/app/build/outputs/apk/debug/app-debug.apk
```

Install it on a connected device or emulator:

```bash
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

The debug APK is signed with the standard Android debug key. It is fine for
testing but must not be distributed as a production build.

### Release build

Create a keystore once and keep it offline:

```bash
keytool -genkeypair -v -keystore savecoins-release.jks \
  -alias savecoins -keyalg RSA -keysize 4096 -validity 10000
```

Add a signing config to `android/app/build.gradle` (do not commit the keystore
or passwords):

```gradle
android {
    signingConfigs {
        release {
            storeFile file(System.getenv("SVC_KEYSTORE"))
            storePassword System.getenv("SVC_STORE_PASSWORD")
            keyAlias System.getenv("SVC_KEY_ALIAS")
            keyPassword System.getenv("SVC_KEY_PASSWORD")
        }
    }
    buildTypes {
        release {
            signingConfig signingConfigs.release
            minifyEnabled false
        }
    }
}
```

Then:

```bash
SVC_KEYSTORE=/secure/savecoins-release.jks \
SVC_STORE_PASSWORD=... SVC_KEY_ALIAS=savecoins SVC_KEY_PASSWORD=... \
./gradlew assembleRelease
```

The release APK is under `android/app/build/outputs/apk/release/`.

## First run

1. The app defaults to `https://node.savecoin.eu`. Change it only if you run
   your own node.
   The URL must use HTTPS. Cleartext is allowed only for `10.0.2.2`,
   `127.0.0.1` and `localhost` so the Android emulator can reach a node on the
   host machine.
2. Press **New wallet**. The app generates a P-521 key on the device.
3. Press **Export** and store the JSON offline. The key is sealed with an
   Android Keystore AES-256-GCM key; uninstalling the app or wiping the device
   destroys that key. Without an export, the funds are unrecoverable.
4. Press **QR** to display the receive address as a scannable code, or
   **Copy address**. The sender can scan it with **Scan recipient QR** in the
   Send card.
5. Mine or receive a small test amount, then press **Refresh**.
6. Press **Start mining** to mine blocks directly to the wallet address. The
   miner fetches a template, searches nonces with SHA-512, submits every block
   it finds and shows the running hash count and rate. **Stop** ends the loop
   after the current hash. Mining uses the phone CPU and will warm the device.
7. Send a small test transfer. The app signs locally, asks for confirmation,
   and posts the signed transaction to `/api/tx`.

To migrate from the Rust CLI, paste a wallet v3 JSON file or the 132-hex
private scalar into **Import key**. Exporting from the app produces the same
JSON that `svc-wallet` reads from `data/wallet/<name>.json`.

## Node requirements

The node must expose the payment API. Start it with `--public-api` and put it
behind HTTPS:

```bash
svc-node --data-dir /var/lib/savecoins \
  --rpc 127.0.0.1:9500 --public-api \
  --clearnet node.savecoin.eu:9411 --clearnet-bind 0.0.0.0:9411
```

The app uses only:

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/api/health` | reachability and network check |
| `GET` | `/api/status` | height, tip, difficulty, peers, mempool |
| `GET` | `/api/blocks` | recent block summaries |
| `GET` | `/api/balance?address=…` | confirmed balance and next nonce |
| `GET` | `/api/activity?address=…` | confirmed and pending history |
| `GET` | `/api/template?miner=…` | unsigned mining template |
| `POST` | `/api/tx` | raw signed transaction |
| `POST` | `/api/block` | mined block with a valid nonce |

No RPC token is stored by default. The optional **RPC token** field exists for
a private node that has not enabled `--public-api`. Never put the public
node's admin token in a distributed app.

See [`DEPLOY_PUBLIC_NODE.md`](DEPLOY_PUBLIC_NODE.md) for the complete server,
TLS, DNS, firewall and reverse-proxy setup.

## Security model and limits

- **Keys never leave the device.** The node receives only signed transactions.
- **The node is trusted for chain data.** This is not an SPV client: it asks the
  configured node for balances, history, height and tips. A malicious node can
  lie, hide transactions or censor, but it cannot forge a signature or move
  funds without the key.
- **Use your own node or a node you trust.** For stronger guarantees, query
  several independent nodes and compare, or add header/Merkle-proof
  verification in a future version.
- **The keystore is device-bound.** Export before uninstalling, resetting, or
  moving to a new phone.
- **The wallet is a hot wallet.** Keep only spending money on the phone; keep
  the treasury key offline.
- **Mining trusts the node's template.** The app verifies the proof-of-work
  target before searching and the node revalidates the submitted block, but the
  app does not independently verify every transaction in the template.
- **No address book, multi-account support, background sync, or push
  notifications yet.** The app is a first usable client, not a finished
  consumer product.
- **Unaudited beta.** Do not store real value.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| `Connection failed` | `curl https://node.savecoin.eu/api/health`; certificate validity |
| `node returned HTTP 401` | the node is not started with `--public-api`, or a wrong token is saved |
| `node returned HTTP 429` | more than 30 public transactions per minute from one IP |
| `nonce does not match` | press Refresh; another transaction was already submitted |
| `insufficient balance` | the fee plus amount exceeds the confirmed balance |
| `Wallet key unavailable` | Android Keystore key was lost; import the exported JSON |

## Tests run for this implementation

```bash
# Rust side
cargo test --all-targets
cargo clippy --all-targets -- -D warnings

# Android build
cd android && ./gradlew assembleDebug

# Crypto cross-check: Java SvcWallet vs. Rust and Python
# (generate a wallet with svc-wallet, import the same scalar in Java, compare
#  address/public key, then verify the Java signature with Rust/Python)
```
