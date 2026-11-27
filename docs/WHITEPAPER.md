# SaveCoins: A Tor-Native and Clearnet Testnet Cash System

**Version 0.2 — 27 November 2026**  
**Network:** `svc-tor-v1` · **Protocol:** 4 · **Status:** experimental testnet

> This paper describes an experimental testnet implementation. It is not a
> production mainnet proposal, not audited, and not financial advice. The
> document is written in the classical cryptocurrency-whitepaper format: a
> problem statement, a concrete protocol, a state transition rule, and an
> explicit list of limitations.

## Abstract

We propose SaveCoins, an account-based electronic cash testnet whose peer-to-peer
layer runs over embedded Arti v3 onion services and, optionally, ordinary
clearnet TCP. Peers are identified by signed onion or clearnet endpoints and
publish directory records into an XOR-distance distributed hash table (DHT).
First contact is supplied by an editable, I2P-style roster; after one successful
connection, peer knowledge spreads by gossip and does not depend on a central
tracker. Blocks are downloaded torrent-style, one block per piece, and every
piece is fully validated before it is appended.

The ledger is a sequence of blocks containing one coinbase transaction followed
by signed transfers. Accounts carry a balance and a strictly increasing send
nonce. The automatic fee is `ceil(amount / 1000)`, with a floor of one base
unit, and is credited to the miner of the block that confirms the transfer.
Because the reference GUI runs a throttled background miner, fee income follows
proof of work rather than a privileged collector.

The current testnet begins with a deterministic genesis block followed by 36
premined reward blocks, split 2:1 between two initial wallets: 1200 SVC and 600
SVC. We describe the data structures, consensus rules, network protocol, fee
policy, and implementation, and we identify the work still required before any
public live launch.

---

## 1. Introduction

Electronic cash systems need three things: a way to transfer value without a
central clearing house, a way for strangers to agree on the order of transfers,
and a way for new participants to find the network. Bitcoin solved these with a
proof-of-work chain, a broadcast network, and a bootstrapping process based on
DNS seeds and hardcoded addresses.

SaveCoins explores the same problem with two different constraints:

1. **Transport privacy is available by default.** Nodes publish Arti onion
   services without an external Tor process, while operators may also advertise
   a signed clearnet endpoint for peers that cannot or need not use Tor.
2. **Discovery is a signed directory, not a tracker.** Signed peer records are
   stored in an XOR DHT and gossiped between neighbors. The bundled seed file is
   only an entry hint, analogous to I2P reseed data, and has no authority.

The implementation is written in Rust and consists of four binaries:
`svc-node`, `svc-wallet`, `svc-miner`, and `svc-gui`. The GUI connects to a
node, synchronizes balances and history, signs transactions locally, and has a
dedicated Miner tab for auto-mining controls and bounded manual mining batches.

---

## 2. Definitions

Let `H(x)` denote SHA3-256.

- **Coin:** `1 SVC = 10^8` base units.
- **Address:** `A = "svc1" || H(compressed P-256 public key)`.
- **Transaction id:** `txid = H(network | from | to | amount | fee | nonce | timestamp | public_key)`.
- **Signature:** P-256 ECDSA over `H("SVC-SIGN-v1" | canonical(tx))`.
- **Account state:** `(balance, nonce)`.
- **Chain state:** the map `S: Address -> Account` obtained by replaying every
  block from genesis.
- **Block reward:** `R = 50 SVC` per block.
- **Automatic fee:** `f(a) = max(1, ceil(a / 1000))` base units for `a > 0`.

A transaction is valid only if its signature verifies, its fee is at least
`f(amount)`, its sender nonce equals the sender's current confirmed nonce, and
the sender has sufficient balance for `amount + fee`.

---

## 3. Data structures

### 3.1 Transactions

A transfer contains the canonical fields needed for validation and a signature
produced by the sender. Coinbase transactions use the literal sender
`COINBASE` and carry no signature.

```rust
// src/core/tx.rs (abridged)
pub struct Transaction {
    pub from: String,
    pub to: String,
    pub amount: u64,
    pub fee: u64,
    pub nonce: u64,
    pub timestamp: u64,
    pub public_key: String, // compressed SEC1 hex; empty for coinbase
    pub signature: String,  // 64-byte compact ECDSA hex; empty for coinbase
}

impl Transaction {
    pub fn canonical(&self) -> Vec<u8> {
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            NETWORK, self.from, self.to, self.amount, self.fee,
            self.nonce, self.timestamp, self.public_key
        ).into_bytes()
    }

    pub fn id(&self) -> Hash {
        sha3_256(&self.canonical())
    }
}
```

The signature is excluded from the transaction id. This keeps the id stable
while still binding all policy-relevant fields to the signature.

Example transaction:

```json
{
  "from": "svc14f37a0cd9a951f302ebee735c10c2ec821c01d9b66ff649025b1e9a4b2b9a689",
  "to":   "svc11e1e7c404a8daabfdde5365e9f0d2d6768eda8c2c0de56934e073db0c995a8d3",
  "amount": 100000000,
  "fee": 100000,
  "nonce": 0,
  "timestamp": 1795768528,
  "public_key": "03...",
  "signature": "30..."
}
```

### 3.2 Blocks

A block contains an index, parent hash, timestamp, difficulty bits, nonce,
miner address, and an ordered transaction list. The first transaction must be
the coinbase; additional coinbase transactions are rejected.

```text
Block
 ├─ index
 ├─ previous_hash
 ├─ timestamp
 ├─ bits
 ├─ nonce
 ├─ miner
 └─ transactions[0..n]
      ├─ coinbase (index 0)
      └─ signed transfers (index 1..n)
```

Each block is stored as one JSON line in `chain.jsonl` and is also one torrent
piece. A joining node downloads pieces from peers but accepts a piece only if
it is the next contiguous height, matches the advertised manifest hash, and
passes full consensus validation.

---

## 4. Consensus

### 4.1 Transaction validation

```rust
// src/core/tx.rs (abridged)
pub fn check_transfer(tx: &Transaction) -> Result<()> {
    if !is_valid_address(&tx.from) || !is_valid_address(&tx.to) {
        return Err(anyhow!("invalid sender or recipient address"));
    }
    if tx.amount == 0 {
        bail!("transfer amount must be positive");
    }
    if tx.fee < minimum_fee(tx.amount) {
        bail!("fee below consensus minimum");
    }
    if address_from_public_key(&tx.public_key)? != tx.from {
        bail!("public key does not match sender address");
    }
    tx.verify_signature()?;
    Ok(())
}
```

### 4.2 Block validation

```rust
// src/core/chain.rs (abridged)
if block.index != previous.index + 1 { return Err(WrongHeight); }
if block.previous_hash != previous.hash() { return Err(WrongParent); }
if block.bits != expected_bits { return Err(WrongBits); }
if block.timestamp <= previous.timestamp
    || block.timestamp > now.saturating_add(120) { return Err(BadTimestamp); }
if !meets_difficulty(&block.hash(), block.bits) { return Err(WeakPoW); }
if !is_valid_address(&block.miner) { return Err(InvalidMiner); }
if !block.transactions[0].is_coinbase() { return Err(NoCoinbase); }
```

The coinbase must pay exactly `50 SVC` to `block.miner`, use the block height as
its nonce, and use the block timestamp. This binds the reward to both the miner
and the block.

### 4.3 State transition

Let `S[a]` be account `a`. Applying a transfer in block `B` with miner `m`:

```text
S[from].balance  -= amount + fee
S[from].nonce    += 1
S[to].balance    += amount
S[m].balance     += fee
S[m].balance     += R              (coinbase, once per block)
```

Receiving funds does not reset a nonce. Only sending increments it.

```rust
// src/core/chain.rs (abridged)
fn apply_transfer(
    accounts: &mut HashMap<String, Account>,
    tx: &Transaction,
    miner: &str,
) {
    let from = accounts.get(&tx.from).cloned().unwrap_or_default();
    accounts.insert(
        tx.from.clone(),
        Account {
            balance: from.balance - tx.amount - tx.fee,
            nonce: from.nonce + 1,
        },
    );
    credit(accounts, &tx.to, tx.amount);
    credit(accounts, miner, tx.fee); // fees follow proof of work
}
```

### 4.4 Fork choice

The current testnet uses a simple longest-chain rule: a candidate chain
replaces the local chain only if it is strictly longer and fully valid.

```rust
// src/core/chain.rs (abridged)
pub fn replace(&mut self, blocks: Vec<Block>, now: u64) -> Result<bool> {
    if blocks.len() <= self.blocks.len() { return Ok(false); }
    let mut candidate = Self::new();
    for block in blocks { candidate.push(block, now, false)?; }
    *self = candidate;
    Ok(true)
}
```

This is sufficient for a small testnet but is not a production rule: it compares
block count rather than accumulated work. A cumulative-work fork rule is listed
in the launch roadmap.

---

## 5. Fees and miner incentives

The automatic fee is calculated from the transfer amount, not from byte size:

```rust
// src/core/tx.rs
pub fn auto_fee(amount: u64) -> u64 {
    if amount == 0 { return 0; }
    let divisor = BASIS_POINTS / FEE_BASIS_POINTS; // 10_000 / 10 = 1000
    let fee = amount / divisor + u64::from(!amount.is_multiple_of(divisor));
    fee.max(1)
}
```

For a 1 SVC transfer (`100_000_000` base units), the fee is `100_000` base
units, or `0.001 SVC`.

Higher fees are valid. Fees are credited to the miner of the block that includes
the transaction. This is intended to make fee income follow work. Equal
distribution across all connected peers would be vulnerable to Sybil attacks:
one operator could join with many identities and claim many shares. Sybil-
resistant identity or staking would be required before per-peer splitting could
be safe.

The GUI runs one throttled miner by default. Pending transactions trigger a
block immediately; otherwise it mines at most once per `--mine-interval`
(default 30 seconds). `--no-auto-mine` disables it.

---

## 6. Nonces, pending transactions, and replacement

Account nonces are sequential. A sender with confirmed nonce `n` may broadcast
nonce `n`; the next transfer uses `n+1`, and so on. The RPC reports
`pending_nonce` so a wallet can queue several transfers before the next block.

```rust
// src/node/rpc.rs (abridged)
fn next_nonce(address: &str, confirmed: u64, mempool: &[Transaction]) -> u64 {
    mempool
        .iter()
        .filter(|tx| tx.from == address)
        .map(|tx| tx.nonce.saturating_add(1))
        .fold(confirmed, u64::max)
}
```

If a transaction at an already-pending nonce is resubmitted, it replaces the old
one only when its fee is strictly higher:

```rust
// src/node/rpc.rs (abridged)
let replacement = mempool
    .iter()
    .position(|existing| existing.from == tx.from && existing.nonce == tx.nonce);

if let Some(index) = replacement {
    if tx.fee <= mempool[index].fee {
        bail!("nonce {} already pending; replacement requires a higher fee", tx.nonce);
    }
    mempool.remove(index);
} else if tx.nonce != next_nonce(&tx.from, account.nonce, &mempool) {
    bail!("nonce {} does not match next pending nonce {}", tx.nonce,
          next_nonce(&tx.from, account.nonce, &mempool));
}
```

Block templates sort transactions by sender, then nonce, then descending fee,
then id. This preserves nonce order while allowing a higher-fee replacement to
win at the same nonce.

```rust
// src/core/chain.rs (abridged)
sorted.sort_by(|a, b| {
    a.from.cmp(&b.from)
        .then(a.nonce.cmp(&b.nonce))
        .then(b.fee.cmp(&a.fee))
        .then(a.id_hex().cmp(&b.id_hex()))
});
```

Fee-rate priority across independent senders is future work; the current rule
gives priority only within a sender's nonce sequence.

---

## 7. Peer discovery and transport

Nodes publish Arti v3 onion endpoints of the form
`<56-char-onion>.onion:80`. They may additionally publish a clearnet endpoint
such as `203.0.113.7:9401`, `[2001:db8::1]:9401`, or `node.example.org:9401`.
Onion addresses retain strict 56-character base32 validation; clearnet hosts are
validated syntactically without DNS resolution during parsing. Each node signs
one `PeerRecord` per transport, containing its endpoint, height, tip, miner
address, and timestamp. Records are inserted into a local XOR DHT keyed by the
hash of their transport and endpoint, then shared with neighbors.

A node that enables clearnet runs a TCP listener and advertises the configured
endpoint in its signed record. Outbound connections use Arti streams for onion
endpoints and plain Tokio TCP streams for clearnet endpoints. Both transports
carry the same newline-delimited JSON protocol, so chain and transaction
propagation are identical above the transport layer.

First contact comes from three sources:

1. `seeds.default.txt`: a bundled, editable I2P-style roster.
2. `--bootstrap <endpoint>`: repeatable onion or clearnet invitations.
3. `<data-dir>/seeds.txt`: persistent user-maintained contacts.

None of these has authority. After one connection succeeds, DHT lookups and
gossip discover the rest of the network. Every maintenance tick shares a bounded
snapshot of the known peer list, not just the local node's own record:

```rust
// src/node/service.rs (abridged)
fn known_peer_gossip(state: &NodeState, limit: usize) -> Vec<PeerRecord> {
    let mut records = state.peers.lock().unwrap().records();
    records.truncate(limit);
    records
}

broadcast(
    &state,
    Message::Peers {
        peers: known_peer_gossip(&state, 32),
        hops: 0,
    },
    None,
);
```

The current bundled roster contains one live onion, so operators should add
independent onion or clearnet peers for resilience. Onion addresses are
unguessable and clearnet hosts require a reachable address; a network with
literally zero contacts cannot be discovered.

---

## 8. Block and transaction propagation

The peer protocol carries messages including `Hello`, `Peers`, `DhtPut`,
`DhtGet`, `Have`, `Request`, `Piece`, `Tx`, and `Mempool`. A joining node
compares manifests, requests missing block indices, and verifies each piece.

```text
A Manifest lists one hash per block (one "piece") plus a Merkle infohash.
Have(height, hashes) advertises a tip.
Request(index) asks for one block.
Piece(index, data) carries base64 JSON of a block.
```

A `Tx` is validated and broadcast immediately. A mempool snapshot in the
handshake covers peers that were offline when the transaction was submitted.
The mempool is capped at 4096 entries.

The local JSON RPC is the boundary between the node and user-facing tools:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/status` | height, tip, peers, DHT count, fee policy |
| GET | `/api/balance?address=…` | balance, nonce, `pending_nonce` |
| GET | `/api/activity?address=…` | confirmed and pending history |
| GET | `/api/template?miner=…` | unsigned mining template |
| POST | `/api/tx` | broadcast a signed transfer |
| POST | `/api/block` | submit a mined block |

---

## 9. Initial distribution

The current testnet chain was rebuilt with a deterministic 2:1 allocation over
36 reward blocks following genesis.

| Recipient | Wallet file | Blocks | Amount |
| --- | --- | ---: | ---: |
| primary (`bitcoin`) | `/home/user/home/bitcoin.json` | 24 | 1200 SVC |
| secondary (`newcoin`) | `/home/user/home/newcoin.json` | 12 | 600 SVC |
| genesis protocol address | deterministic | 1 | 50 SVC |

Total supply at genesis + premine: `1850 SVC` in base units. The two initial
wallets receive `1800 SVC`, split exactly `1200:600 = 2:1`.

The distribution is generated by a weighted miner schedule:

```rust
// src/node/service.rs (abridged)
fn premine_schedule(shares: &[(String, u64)]) -> Vec<String> {
    let mut schedule = Vec::new();
    for (address, weight) in shares {
        for _ in 0..*weight {
            schedule.push(address.clone());
        }
    }
    schedule
}
```

With shares `[(bitcoin, 2), (newcoin, 1)]`, the sequence is
`bitcoin, bitcoin, newcoin, …` repeated nine times, giving 24 and 12 blocks.

Reproduction command:

```bash
PRIMARY=svc14f37a0cd9a951f302ebee735c10c2ec821c01d9b66ff649025b1e9a4b2b9a689
SECONDARY=svc11e1e7c404a8daabfdde5365e9f0d2d6768eda8c2c0de56934e073db0c995a8d3

./target/release/svc-node \
  --data-dir data/node1 \
  --rpc 127.0.0.1:9400 \
  --miner "$PRIMARY" \
  --premine 36 \
  --premine-share "$PRIMARY:2" \
  --premine-share "$SECONDARY:1"
```

The labels `bitcoin` and `newcoin` are wallet names in this SaveCoins testnet,
not external Bitcoin addresses.

---

## 10. Security analysis

### Double spending

Sequential nonces and full replay validation prevent an account from spending
the same balance twice within a single canonical chain. A mempool transaction
reserves its nonce; lower nonces are counted as committed balance before a later
nonce is accepted.

### Forgery

Addresses are hashes of compressed P-256 public keys. `check_transfer` requires
that the public key hash to the sender address and that the ECDSA signature
verifies over the domain-separated canonical payload.

### Censorship and single points of failure

First-contact seeds are hints, not authorities. After one successful
connection, discovery is peer-to-peer. However, the current default roster has
one live peer, so availability depends on that onion until more independent
onion or clearnet seeds are published.

### Privacy

Onion transport hides the network location of nodes from ordinary peers. A node
that advertises a clearnet endpoint deliberately reveals that address and should
assume it is public. Neither transport makes the ledger private: addresses,
amounts, and graph structure are public to every node. Address reuse is
therefore discouraged.

### Consensus attacks

The prototype has no cumulative-work fork choice, no Sybil resistance, no
median-past-time rule, and a low testnet difficulty. An attacker with sufficient
hash power can reorganize the chain. These are acceptable testnet limitations
but blocking issues for a live network.

### Economic centralization

Two wallets hold the entire premine. This is disclosed explicitly. A public
launch would need a different allocation, independent miners, and a transparent
emission schedule.

---

## 11. Limitations and future work

1. **Fee-rate priority.** Add fee-rate ordering and mempool eviction so
   higher-fee independent transactions can be prioritized, with a GUI preset
   for economy/normal/priority.
2. **Cumulative-work fork choice.** Replace block count with accumulated proof
   of work and add bounded difficulty retargeting.
3. **Miner telemetry.** Extend the new Miner tab with hash rate, accepted/stale
   blocks, lifetime fees earned, CPU throttle, and a cancel button for batches.
4. **Seed resilience.** Recruit multiple independent seed operators and add
   GUI management of the default roster.
5. **Light clients.** Add header sync and Merkle proofs so wallets need not
   store the full `chain.jsonl`.
6. **Formal review.** Fuzz the wire decoder, audit cryptographic code paths,
   and publish reproducible signed binaries.
7. **Genesis policy.** Decide whether the testnet premine is disclosed, burned,
   or replaced by a fresh live genesis before any production launch.

---

## 12. Conclusion

SaveCoins demonstrates a compact electronic cash testnet with onion and
clearnet transports, signed distributed peer discovery, torrent-style block
sync, account-based transfers, automatic miner-paid fees, and a GUI with a
dedicated Miner tab. The current chain is a transparent 2:1 testnet distribution
over two initial wallets.

The system is usable as a research and development network. It is not yet a
production currency. The remaining work is mostly in consensus hardening,
Sybil resistance, economic policy, and operational decentralization rather than
in the basic ledger mechanics.

---

## References

1. S. Nakamoto. *Bitcoin: A Peer-to-Peer Electronic Cash System*. 2008.
2. R. Dingledine, N. Mathewson, and P. Syverson. *Tor: The Second-Generation
   Onion Router*. USENIX Security Symposium, 2004.
3. The Arti Project. *Arti: A Rust Tor Implementation*. Tor Project documentation.
4. I2P Project. *Network Layer and Reseed Documentation*.
5. NIST. *FIPS 202: SHA-3 Standard*. 2015.
6. NIST. *FIPS 186-5: Digital Signature Standard (DSS)*. 2023.

---

## Appendix A: Running a node and wallet

```bash
# Build
cargo build --release

# Run a node with the published 2:1 distribution
PRIMARY=svc14f37a0cd9a951f302ebee735c10c2ec821c01d9b66ff649025b1e9a4b2b9a689
SECONDARY=svc11e1e7c404a8daabfdde5365e9f0d2d6768eda8c2c0de56934e073db0c995a8d3
./target/release/svc-node --data-dir data/node1 --rpc 127.0.0.1:9400 \
  --miner "$PRIMARY" --premine 36 \
  --premine-share "$PRIMARY:2" --premine-share "$SECONDARY:1"

# Optional: advertise a clearnet endpoint in addition to the onion service
./target/release/svc-node --data-dir data/clear --rpc 127.0.0.1:9401 \
  --clearnet 203.0.113.7:9402 --clearnet-bind 0.0.0.0:9402 \
  --bootstrap <a-peer-onion>:80 --bootstrap <a-peer-clearnet>:9402

# Inspect state
./target/release/svc-node status --rpc 127.0.0.1:9400
curl 'http://127.0.0.1:9400/api/balance?address=svc14f37a0cd9a951f302ebee735c10c2ec821c01d9b66ff649025b1e9a4b2b9a689'

# Send from a local wallet
./target/release/svc-wallet --wallet-dir /home/user/home transfer \
  --from bitcoin --to "$SECONDARY" --amount 1 --node 127.0.0.1:9400
```

## Appendix B: Mining loop

```rust
// src/miner/mod.rs (abridged)
pub fn mine(mut template: Block, stop: Arc<AtomicBool>) -> Option<MineOutcome> {
    let started = Instant::now();
    let mut hashes = 0u64;
    while !stop.load(Ordering::Relaxed) {
        if meets_difficulty(&template.hash(), template.bits) {
            return Some(MineOutcome { block: template, hashes,
                                      elapsed: started.elapsed() });
        }
        template.nonce = template.nonce.wrapping_add(1);
        hashes += 1;
    }
    None
}
```

The GUI uses a separate inverted stop flag so that pausing auto-mining does not
accidentally signal “continue” to the miner. Pending transactions trigger
`miner::run` immediately; idle blocks are rate-limited by `--mine-interval`. The
Miner tab also calls `miner::run` with a bounded block count, pausing auto-mining
for the duration of a manual batch so only one miner submits at a time.
