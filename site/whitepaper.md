# SaveCoins: A Tor-Native and Clearnet Experimental Cash System

**Version 1.0.0 — 1 January 2027**<br>
**Network:** `svc-v2` · **Protocol:** 5.0.0 (frozen, [`SPEC-v5.md`](SPEC-v5.md)) · **Status:** public v1.0.0 (dynamic fees, 0.1 sat/vB floor)

## Abstract

We propose SaveCoins, an account-based electronic cash whose peer-to-peer
layer runs over embedded Arti v3 onion services or
clearnet TCP. Peers are identified by signed onion or clearnet endpoints and
exchange address records over Bitcoin-style `getaddr`/`addr` gossip. First
contact is supplied by an editable, I2P-style roster; after one successful
connection, peer knowledge spreads by gossip and does not depend on a central
tracker. Blocks are downloaded inventory-first, one block per piece, and every
piece is fully validated before it is appended.

The ledger is a sequence of blocks containing one coinbase transaction followed
by signed transfers. Accounts carry a balance and a strictly increasing send
nonce. Fees use a Bitcoin-style dynamic model: the node estimates a congestion-
based fee rate from mempool state (1-block confirmation target) and quotes a
fee of `size_bytes * feerate / 1000`, with a minimum relay/consensus floor of
0.1 base unit per byte (0.1 sat/vB equivalent). The fee is credited to the
miner of the block that confirms the transfer. Coins are produced only by
proof-of-work mining, so fee income follows work rather than a privileged
collector.

The `svc-v2` chain begins with a deterministic genesis block and has no
premine or preset allocation. The subsidy is Bitcoin-style in its halving shape:
50 SVC per block, halved every 420,000 blocks, with a hard cap of 42,000,000
SVC. We describe the data structures,
consensus rules, network protocol, fee policy, and implementation, and we
identify the work still required before any production launch.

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
2. **Discovery is signed gossip, not a tracker.** Signed peer records are merged
   into a local peer store and re-gossiped between neighbours. The bundled seed
   file is only an entry hint, analogous to I2P reseed data, and has no
   authority.

The implementation is written in Rust and consists of four binaries:
`svc-node`, `svc-wallet`, `svc-miner`, and `svc-gui`. The GUI connects to a
node, synchronizes balances and history, signs transactions locally, and has a
dedicated Miner tab for auto-mining controls and bounded manual mining batches.

---

## 2. Definitions

Let `H(x)` denote SHA-512.

- **Coin:** `1 SVC = 10^8` base units.
- **Address:** `A = "svc1" || H(compressed P-521 public key)`.
- **Transaction id:** `txid = H(network | from | to | amount | fee | nonce | timestamp | public_key)`.
- **Signature:** P-521 ECDSA over the full 64-byte `H("SVC-SIGN-v2" | canonical(tx))` digest.
- **Account state:** `(balance, nonce)`.
- **Chain state:** the map `S: Address -> Account` obtained by replaying every
  block from genesis.
- **Block subsidy:** `R(h) = (50 * 10^8) >> floor(h / 420000)` base units
  (50 SVC initially, halved every 420,000 blocks, Bitcoin-style), subject to
  `sum R(h) = 42,000,000 * 10^8` base units.
- **Block reward:** subsidy `R(h)` plus included transaction fees, paid to
  `block.miner`.
- **Automatic fee:** `f(tx) = serialized_size(tx) × 1` base unit for a
  non-zero amount, where `serialized_size` is the canonical payload length
  plus the 132-byte compact P-521 signature.

A transaction is valid only if its signature verifies, its fee is at least
`f(tx)`, its sender nonce equals the sender's current confirmed nonce, and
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
    pub signature: String,  // 132-byte compact ECDSA hex; empty for coinbase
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
        sha512(&self.canonical())
    }
}
```

The signature is excluded from the transaction id. This keeps the id stable
while still binding all policy-relevant fields to the signature.

Example transaction:

```json
{
  "from": "svc17c9177a79afefb7ff68bb25de80af088a5a865ca0b23a690a0c2867a380f3f2169ee55db1f7248aa2a87120a36f087da22de497796a13e7109448f6b2b4d1b8a",
  "to":   "svc1064be66510b529912f18102afd32d53227dce8cca54b02f507faecc4ca957c86395e0ddb15e40a139e6448c86f52b216a6a85832b656fe36cde60a3494aa09f2",
  "amount": 100000000,
  "fee": 565,
  "nonce": 0,
  "timestamp": 1795768528,
  "public_key": "03...",
  "signature": "30..."
}
```

### 3.2 Blocks

A block contains an index, parent hash, timestamp, a 512-bit proof-of-work
target, nonce, miner address, a transaction-id Merkle root (`tx_root`), and an
ordered transaction list. The first transaction must be the coinbase;
additional coinbase transactions are rejected. The target is stored as a
big-endian hex integer and compared directly with the block hash; the
leading-zero-bit count shown in the UI is derived from it for readability.
Because `tx_root` is committed in the block hash, light clients can verify a
transaction's inclusion with a Merkle authentication path against a validated
header.

```text
Block
 ├─ index
 ├─ previous_hash
 ├─ timestamp
 ├─ target (64-byte big-endian)
 ├─ nonce
 ├─ miner
 ├─ tx_root (Merkle root of ordered txids)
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
    if tx.fee < minimum_fee(tx) {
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
if block.target != expected_target { return Err(WrongTarget); }
if block.timestamp <= previous.timestamp
    || block.timestamp > now.saturating_add(120) { return Err(BadTimestamp); }
if !meets_target(&block.hash(), &block.target) { return Err(WeakPoW); }
if !is_valid_address(&block.miner) { return Err(InvalidMiner); }
if !block.transactions[0].is_coinbase() { return Err(NoCoinbase); }
```

The coinbase must pay exactly `R(block.index)` to `block.miner`, use the block
height as its nonce, and use the block timestamp. This binds the subsidy to both
the miner and the block; extra proof-of-work zeros never change the amount.

### 4.2.1 Difficulty retargeting

Every 10 blocks the node compares the timestamp span of those blocks with the
2700-second target (nine timestamp gaps at 300 seconds each). It then scales the
target by `actual / target`, clamping the observed span to a factor of four in
either direction:

```text
new_target = old_target * clamp(actual_span, 675, 10800) / 2700
new_target = min(new_target, pow_limit)
```

`pow_limit` is the easiest allowed target (`2^488 - 1`, equivalent to 24
leading zero bits). Genesis starts at that floor, so the chain never begins at a
trivially mineable difficulty. As in Bitcoin, difficulty moves in both
directions: when blocks arrive faster than five minutes the target shrinks;
when they arrive slower it grows again, but never beyond `pow_limit`. A
difficulty decrease after a burst of hash power is therefore normal protocol
behaviour, not a reset. There is no artificial ceiling on difficulty; the
equivalent difficulty keeps rising as hash power grows. This mirrors Bitcoin's
retarget rule, with a much shorter interval because a young chain with a handful
of miners cannot wait two weeks to adapt. The 42,000,000 SVC supply cap is
independent of difficulty; it is enforced by the coinbase subsidy schedule.
At five minutes per block, one 420,000-block halving epoch is about four years.

Proof of work is the Bitcoin predicate `H(block) <= target` over the full
512-bit SHA-512 digest, not a search for an all-zero hash. The displayed
leading-zero-bit count is only a human-readable summary of the target.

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

Fork choice follows Bitcoin's heaviest-chain rule. Each block contributes
`2^512 / (target + 1)` units of work; a node compares the sum over the whole
candidate chain with its own accumulated work. A candidate replaces the local
chain only when it is heavier, or when equal-work chains of the same length are
broken deterministically by the lower tip hash. Before switching, the node
replays every candidate block from genesis through the normal consensus checks,
so a peer cannot buy a reorganisation with an invalid or fabricated manifest.
Transactions confirmed only on the abandoned branch return to the mempool.

```rust
// src/core/chain.rs (abridged)
pub fn replace(&mut self, blocks: Vec<Block>, now: u64) -> Result<bool> {
    let candidate_work: f64 = blocks.iter().map(|b| Self::work(&b.target)).sum();
    let local_work = self.total_work();
    let tie_break = blocks.len() == self.blocks.len()
        && blocks.last().map(Block::hash) < self.blocks.last().map(Block::hash);
    if !(candidate_work > local_work || (candidate_work == local_work && tie_break)) {
        return Ok(false);
    }
    let mut candidate = Self::new();
    if blocks.first().map(Block::hash) != Some(candidate.blocks[0].hash()) {
        bail!("candidate chain does not share our genesis block");
    }
    for block in blocks.into_iter().skip(1) {
        candidate.push(block, now, false)?;
    }
    candidate.store = self.store.clone();
    *self = candidate;
    self.save_all()?;
    Ok(true)
}
```

This is Bitcoin's heaviest-chain rule adapted to SHA-512 targets. The equal-work
tie-break is deterministic so two honest nodes that mined at the same height
converge after exchanging manifests.

---

## 5. Fees and miner incentives

The automatic fee uses Bitcoin's algorithm: fee = serialized transaction size
in bytes × fee rate (base units per 1000 bytes, giving sub-byte precision).
SaveCoins uses a congestion-based mempool estimate (Bitcoin-style, 1-block
target) with a minimum relay/consensus floor of 100 base units/kvB = 0.1 base
unit/byte (0.1 sat/vB equivalent):

```rust
// src/core/tx.rs
pub const MIN_RELAY_FEE_RATE_PER_KVB: u64 = 100; // 0.1 sat/vB

pub fn fee_for_rate(tx: &Transaction, rate_per_kvb: u64) -> u64 {
    let rate = rate_per_kvb.max(MIN_RELAY_FEE_RATE_PER_KVB);
    let mut fee = fee_for_size(serialized_size(tx), rate).max(1);
    loop {
        let mut probe = tx.clone(); probe.fee = fee;
        let next = fee_for_size(serialized_size(&probe), rate).max(1);
        if next == fee { return fee; }
        fee = next;
    }
}

pub fn estimate_fee_for_tx(tx: &Transaction, mempool: &[Transaction], target_blocks: u64) -> u64 {
    fee_for_rate(tx, estimate_feerate_per_kvb(mempool, target_blocks))
}
```

A typical transfer pays around 57 base units at the 0.1 sat/vB floor (`~0.00000057 SVC`); under
mempool congestion the quoted rate rises so the transaction competes for the next block.

Wallets never ask the user for a fee. They send the transaction fields to
`POST /api/fee`; the node returns a congestion-based quote and the wallet signs
that fee. Higher fees remain valid. Fees are credited to the miner of the block
that includes the transaction. This preserves the existing blockchain and
transaction format (no chain reset); nodes below v1.0.0 may reject the new
lower-fee transactions until upgraded, which is an expected rollout detail.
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
        .then(feerate_per_kvb(b).cmp(&feerate_per_kvb(a)))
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
such as `203.0.113.7:9411`, `[2001:db8::1]:9411`, or `node.example.org:9411`.
Onion addresses retain strict 56-character base32 validation; clearnet hosts are
validated syntactically without DNS resolution during parsing. Each node signs
one `PeerRecord` per transport, containing its endpoint, height, tip, miner
address, and timestamp. Records are merged into a local peer store and re-gossiped to
neighbours with a hop limit.

A node that enables clearnet runs a TCP listener and advertises the configured
endpoint in its signed record. Outbound connections use Arti streams for onion
endpoints and plain Tokio TCP streams for clearnet endpoints. Both transports
carry the same newline-delimited JSON protocol, so chain and transaction
propagation are identical above the transport layer.

First contact comes from three sources:

1. `seeds.default.txt`: a bundled, editable I2P-style roster.
2. `--bootstrap <endpoint>`: repeatable onion or clearnet invitations.
3. `<data-dir>/seeds.txt`: persistent user-maintained contacts.

None of these has authority. After one connection succeeds, address gossip
discovers the rest of the network. Every maintenance tick shares a bounded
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
    Message::Addr {
        peers: known_peer_gossip(&state, 32),
        hops: 0,
    },
    None,
);
```

The bundled roster (`seeds.default.txt`) ships with the public first-contact
peer `node.savecoin.eu:9411`, so desktop GUI and Android nodes bootstrap
automatically, publish their signed onion endpoint there, and discover the rest
of the swarm by gossip. Private test networks can disable it with
`--no-default-seeds`. Onion addresses are unguessable and clearnet hosts require
a reachable address; a node with zero contacts cannot be discovered.

---

## 8. Block and transaction propagation

The peer protocol carries `version`, `verack`, `getaddr`, `addr`, `ping`,
`pong`, `manifest`, `getmanifest`, `inv`, `getdata`, `block`, `tx`, `mempool`
and `error`. A joining node compares cumulative work, requests a manifest, then
downloads only the missing or divergent blocks and verifies each piece.

```text
version/verack exchange genesis, height and cumulative work.
Manifest lists one hash per block (one "piece"), a Merkle infohash and work.
GetManifest asks a neighbour to publish its current manifest.
Inv(height, hashes, work) announces a tip without a full manifest.
GetData(index) asks for one block.
Block(index, data) carries base64 JSON of a block.
```

Every node also re-announces its tip periodically. This anti-entropy step heals
nodes that missed a broadcast or were temporarily partitioned: a lagging peer
compares work, downloads only the divergent suffix and validates the result
before adopting it. Block broadcasts prune confirmed transactions from the
mempool; a reorganisation restores transactions from the abandoned branch when
they are still valid.

A `Tx` is validated and broadcast immediately. A mempool snapshot in the
handshake covers peers that were offline when the transaction was submitted.
The mempool is capped at 4096 entries.

The local JSON RPC is the boundary between the node and user-facing tools:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/status` | height, tip, peers, dynamic fee policy, 42M supply cap |
| GET | `/api/balance?address=…` | balance, nonce, `pending_nonce` |
| GET | `/api/activity?address=…` | confirmed and pending history |
| GET | `/api/template?miner=…` | unsigned mining template |
| POST | `/api/tx` | broadcast a signed transfer |
| POST | `/api/block` | submit a mined block |
| GET | `/api/chain?from=0` | full chain as JSON Lines, matching `chain.jsonl` |
| GET | `/api/headers?from=0&count=100` | SPV headers with ordered txids and `tx_root` |
| GET | `/api/proof?txid=…` | Merkle inclusion proof for one transaction |
| GET | `/api/checkpoints` | frozen weak-subjectivity checkpoints |

`GET /api/chain` serves the same one-block-per-line format as the on-disk
ledger, so an operator can keep an off-site copy and restore it like a file from
a flash drive. `svc-node fetch-chain` downloads the response, replays every
block through consensus validation and only then replaces the destination file.
Wallets have a matching `svc-wallet export` / `svc-wallet import` pair, and the
desktop GUI exposes the same backup controls.

---

## 9. Initial distribution

There is **no premine or preset allocation** in `svc-v2`. A fresh data
directory contains only the deterministic genesis block. Coins enter
circulation solely when a miner builds and submits a proof-of-work block; the
subsidy starts at 50 SVC and halves every 420,000 blocks, for a total hard cap
of 42,000,000 SVC.

| Source | Recipient | Amount |
| --- | --- | --- |
| Genesis coinbase | deterministic genesis address | `R(0)` = 50 SVC |
| Explicitly mined block at height `h` | address supplied by the miner | `R(h)` |

No wallet starts with a balance. The genesis address has no published key, so
its coins are not spendable unless that key is known. The old `--premine`,
`--premine-share`, and weighted miner schedule were removed from `svc-v2`; the
previous test allocation is not part of this chain. The current GUI can
auto-mine continuously to the user's default local wallet.

Reproduction command for a fresh `svc-v2` node:

```bash
./target/release/svc-node \
  --data-dir data/v2 \
  --rpc 127.0.0.1:9400 \
  --no-tor --no-clearnet --no-default-seeds
```

Create coins only by an explicit mining request:

```bash
./target/release/svc-miner --data-dir data/v2 \
  mine --address <svc1...> --node 127.0.0.1:9400 --blocks 1
```

---

## 10. Security analysis

### Double spending

Sequential nonces and full replay validation prevent an account from spending
the same balance twice within a single canonical chain. A mempool transaction
reserves its nonce; lower nonces are counted as committed balance before a later
nonce is accepted.

### Forgery

Addresses are hashes of compressed P-521 public keys. `check_transfer` requires
that the public key hash to the sender address and that the ECDSA signature
verifies over the domain-separated canonical payload.

### Censorship and single points of failure

First-contact seeds are hints, not authorities. After one successful
connection, discovery is peer-to-peer. The bundled roster points at the public
clearnet invitation `node.savecoin.eu:9411`; resilience requires additional
independent onion or clearnet peers.

### Privacy

Onion transport hides the network location of nodes from ordinary peers. A node
that advertises a clearnet endpoint deliberately reveals that address and should
assume it is public. Neither transport makes the ledger private: addresses,
amounts, and graph structure are public to every node. Address reuse is
therefore discouraged.

### Consensus attacks

Protocol v5 adds median-past-time validation from height 12, frozen
weak-subjectivity checkpoints, signed gossip with identity and network diversity
quotas, bounded queues and per-connection message rate limits. These mitigate
timestamp manipulation, record flooding and casual Sybil/Eclipse attempts, but
peer identities are still cheap to generate: an attacker with a majority of hash
power can reorganize recent blocks, and a well-resourced network attacker can
still partition a small beta swarm. Independent adversarial review remains
a blocking requirement before real-value use.

### Economic centralization

No wallet holds a premine or privileged allocation. Supply comes only from
block subsidies and fees paid to miners who submit valid blocks. A public
launch still needs independent miners and broad adoption to avoid concentration
in the earliest miners.

---

## 11. Limitations and future work

1. **Fee-rate priority.** Add fee-rate ordering and mempool eviction so
   higher-fee independent transactions can be prioritized, with a GUI preset
   for economy/normal/priority.
2. **Miner telemetry.** Extend the desktop Miner tab with accepted/stale block
   history, lifetime fees earned and a CPU throttle; the Android miner already
   shows hashes, hash rate and submits each block as it is found.
3. **Seed resilience.** Recruit multiple independent seed operators and add
   GUI management of the default roster.
4. **Light clients.** Protocol v5 commits a transaction-id Merkle root
   (`tx_root`) in each block header; the desktop and Android wallets locally
   verify contiguous headers and transaction inclusion proofs without trusting
   a node's balance or history response. Further work: compare multiple
   independent nodes for chain agreement and add checkpoints as the chain matures.
5. **Formal review.** Fuzz the wire decoder, audit cryptographic code paths,
   and publish reproducible signed binaries.
6. **Emission review.** The subsidy is fixed at 50 SVC with a halving every
   420,000 blocks and a 42,000,000 SVC cap; review this schedule before any
   production launch.

---

## 12. Conclusion

SaveCoins demonstrates a compact experimental electronic cash network with onion and
clearnet transports, signed distributed peer discovery, Bitcoin-style
heaviest-chain fork choice and target retargeting, torrent-style block sync,
account-based transfers, automatic miner-paid fees, QR address sharing, and
desktop and Android wallets that can mine. `svc-v2` has no premine or preset
allocation; coins are created only by proof-of-work mining and issuance stops at
42,000,000 SVC.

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
5. NIST. *FIPS 180-4: Secure Hash Standard (SHS)*. 2015.
6. NIST. *FIPS 186-5: Digital Signature Standard (DSS)*. 2023.

---

## Appendix A: Running a node and wallet

```bash
# Build
cargo build --release

# Run a fresh node (genesis only, no premine)
./target/release/svc-node --data-dir data/v2 --rpc 127.0.0.1:9400 \
  --no-tor --no-clearnet --no-default-seeds

# Create coins only by an explicit mining request
./target/release/svc-miner --data-dir data/v2 \
  mine --address <svc1...> --node 127.0.0.1:9400 --blocks 1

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
        if meets_target(&template.hash(), &template.target) {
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
