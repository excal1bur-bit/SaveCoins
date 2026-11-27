//! SaveCoins (SVC): a fresh, Tor-native testnet.
//!
//! No data from the old C# prototype (`chain.dat`, `ledger.txt`, wallet keys)
//! is read or migrated. Every node computes the same deterministic genesis.

pub mod core;
pub mod miner;
pub mod net;
pub mod node;
pub mod wallet;
