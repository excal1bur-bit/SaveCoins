//! SaveCoins (SVC): a fresh, Tor-native v2 early-beta network.
//!
//! No data from the old C# prototype (`chain.dat`, `ledger.txt`, wallet keys)
//! is read or migrated. Every node computes the same deterministic genesis.

#[cfg(target_os = "android")]
pub mod android;
pub mod core;
pub mod miner;
pub mod net;
pub mod node;
pub mod wallet;
