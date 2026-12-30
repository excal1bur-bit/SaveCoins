# Android wallet (`android/`)

The Android app is a native single-screen wallet for `svc-v2`. It creates or
imports a P-521 key, keeps it on the phone, shows node and chain information,
and signs transfers locally before submitting them to its embedded `svc-node`.
A foreground `SvcNodeService` hosts the real Rust node (compiled from this
repository as `libsavecoins.so` via JNI): it publishes a v3 Arti onion service,
bootstraps from `node.savecoin.eu:9411`, registers its signed onion peer record,
and continuously syncs peer lists and blocks over Tor. The wallet talks to the
node's token-protected loopback JSON RPC at `http://127.0.0.1:9500`; you can
still point it at `https://node.savecoin.eu` in the Node field.

```
android/
  settings.gradle, build.gradle, gradle.properties
  gradlew, gradle/wrapper/
  app/build.gradle
  app/src/main/AndroidManifest.xml
  app/src/main/jniLibs/   packaged Rust cdylib (libsavecoins.so) per ABI
  app/src/main/java/eu/savecoin/wallet/
    MainActivity.java     GUI and wallet flow
    SvcNodeService.java   foreground service hosting the embedded Rust node
    SvcNative.java        JNI entrypoints for start/stop
    SvcWallet.java        P-521 keys, address, canonical tx, ECDSA signature
    SvcSpv.java           partial-SPV header proof checks
    SvcPayment.java       canonical payment encoding
    NodeClient.java       loopback/HTTPS JSON client for /api/*
    WalletStore.java      Android Keystore + AES-GCM sealed key storage
  app/src/main/res/       layout, theme, icon, network security config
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
- Android SDK with platform 35, build-tools 35 and NDK 27.2.12479018.
- Rust stable with the `aarch64-linux-android`, `armv7-linux-androideabi` and
  `x86_64-linux-android` targets.
- Network access for Gradle, Maven Central and crates.io on the first build.

Build the embedded Rust node for every packed ABI first (the release workflow
runs the same step):

```bash
export ANDROID_HOME=/path/to/android-sdk
NDK="$ANDROID_HOME/ndk/27.2.12479018/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$NDK/aarch64-linux-android24-clang"
export AR_aarch64_linux_android="$NDK/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK/aarch64-linux-android24-clang"
export CC_armv7_linux_androideabi="$NDK/armv7a-linux-androideabi24-clang"
export AR_armv7_linux_androideabi="$NDK/llvm-ar"
export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER="$NDK/armv7a-linux-androideabi24-clang"
export CC_x86_64_linux_android="$NDK/x86_64-linux-android24-clang"
export AR_x86_64_linux_android="$NDK/llvm-ar"
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$NDK/x86_64-linux-android24-clang"
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
for pair in "aarch64-linux-android:arm64-v8a" "armv7-linux-androideabi:armeabi-v7a" "x86_64-linux-android:x86_64"; do
  target="${pair%%:*}"; abi="${pair##*:}"
  cargo build --release --lib --target "$target"
  mkdir -p "android/app/src/main/jniLibs/$abi"
  cp "target/$target/release/libsavecoins.so" "android/app/src/main/jniLibs/$abi/libsavecoins.so"
done

cd android
export JAVA_HOME=/path/to/jdk-21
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

`android/app/build.gradle` signs the release build when all four environment
variables are set (the GitHub release workflow receives them from repository
secrets; never commit a keystore or passwords):

```bash
SVC_KEYSTORE_PATH=/secure/savecoins-release.jks \
SVC_KEYSTORE_PASSWORD=... SVC_KEY_ALIAS=savecoins-release SVC_KEY_PASSWORD=... \
./gradlew assembleRelease
```

The release APK is written to `android/app/build/outputs/apk/release/app-release.apk`.
The published release certificate has SHA-256
`2471493c7dc4be0bc421b087b5b20a59982420de665b77dad995070c0a3598aa`
(`CN=SaveCoins Release`); verify it with
`apksigner verify --print-certs app-release.apk` and check the APK's SHA-256
against `SHA256SUMS` / `SHA256SUMS.asc` in the GitHub release (see
`SECURITY.md` and `scripts/verify-release.sh`).

## First run

1. On first launch the foreground service starts the embedded Rust `svc-node`
   and the app uses its loopback RPC `http://127.0.0.1:9500` with the generated
   `rpc-token` created before the first poll. Upgrades from 0.6.x migrate a
   previously saved `https://node.savecoin.eu` default back to loopback once.
   The node publishes a Tor v3 onion address, bootstraps from
   `node.savecoin.eu:9411` and syncs automatically. The first-run dialog asks
   to keep the node and miner running in the background: Allow grants the
   notification permission and asks for battery-optimization exemption; the
   `specialUse` foreground service keeps the process alive after the UI closes.
   To use a remote node instead, enter its HTTPS URL (for example
   `https://node.savecoin.eu`). Remote non-loopback URLs must use HTTPS;
   cleartext is permitted only for loopback and local emulator addresses.
2. Press **New wallet**. The app generates a P-521 key on the device.
3. Press **Export** and store the JSON offline. The key is sealed with an
   Android Keystore AES-256-GCM key; uninstalling the app or wiping the device
   destroys that key. Without an export, the funds are unrecoverable.
4. Press **QR** to display the receive address as a scannable code, or
   **Copy address**. The sender can scan it with **Scan recipient QR** in the
   Send card.
5. Mine or receive a small test amount, then press **Refresh**.
6. Press **Start mining** to mine blocks directly to the wallet address. The
   process-wide `MiningEngine` fetches a template, searches nonces with
   SHA-512, submits every block it finds and shows the running hash count and
   rate. **Stop** ends the loop after the current hash. The enabled/miner
   address is persisted, so the foreground `SvcNodeService` resumes mining after
   the app is closed or the service is recreated. Mining uses the phone CPU and
   will warm the device; keep the phone plugged in for long sessions.
7. Send a small test transfer. The app signs locally, asks for confirmation,
   and posts the signed transaction to `/api/tx`.

To migrate from the Rust CLI, paste a wallet v3 JSON file or the 132-hex
private scalar into **Import key**. Exporting from the app produces the same
JSON that `svc-wallet` reads from `data/wallet/<name>.json`.

## Remote node requirements

The embedded local node serves the payment API on loopback without `--public-api`.
If you switch to a remote node, it must expose the payment API behind HTTPS:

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
| `GET` | `/api/header?index=N` | SPV header |
| `GET` | `/api/headers?from=0&count=100` | contiguous header batch |
| `GET` | `/api/proof?txid=…` | Merkle inclusion proof |
| `GET` | `/api/checkpoints` | frozen checkpoint list |
| `GET` | `/api/template?miner=…` | unsigned mining template |
| `POST` | `/api/fee` | size-based fee quote |
| `POST` | `/api/tx` | raw signed transaction |
| `POST` | `/api/block` | mined block with a valid nonce |

No RPC token is stored by default. The optional **RPC token** field exists for
a private node that has not enabled `--public-api`. Never put the public
node's admin token in a distributed app.

See [`DEPLOY_PUBLIC_NODE.md`](DEPLOY_PUBLIC_NODE.md) for the complete server,
TLS, DNS, firewall and reverse-proxy setup.

## Security model and limits

- **Keys never leave the device.** The node receives only signed transactions.
- **SPV verification of confirmed history.** The app independently validates the
  header chain (genesis, linkage, proof of work, retarget, median-past-time and
  frozen checkpoints) and verifies each confirmed transaction's Merkle proof
  against a validated header. A node can still censor or withhold data, but it
  cannot invent a confirmed payment or alter a settled amount.
- **Address book, watch-only and offline signing.** Save named contacts in the
  Address book card and pick them when sending. Watch-only mode shows balances,
  history and payment QR codes without a private key on the online device; the
  **Offline signing** card produces and consumes `svc-unsigned-tx-v1` envelopes
  via QR or clipboard so an air-gapped device can sign with the real key. The
  offline signer verifies the fee, sender and public key locally and never
  contacts a node.
- **The keystore is device-bound.** Export before uninstalling, resetting, or
  moving to a new phone.
- **The wallet is a hot wallet unless you use watch-only + offline signing.**
  Keep treasury keys on an air-gapped device.
- **Mining trusts the node's template.** The app verifies the proof-of-work
  target before searching and the node revalidates the submitted block, but the
  app does not independently verify every transaction in the template.
- **Multi-account switching and push notifications are not implemented yet.**
  Background node/mining runs inside the foreground service while the device
  has battery/notification permission; Android may still throttle it under
  extreme power saving or force-stop.
- **Unaudited beta.** Do not store real value.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| `Connection failed` | `curl https://node.savecoin.eu/api/health`; certificate validity |
| `node returned HTTP 401` | the node is not started with `--public-api`, or a wrong token is saved |
| `node returned HTTP 429` | exceeded the per-IP edge read/submission rate limit or 30 public transactions per minute |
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
