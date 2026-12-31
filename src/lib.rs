//! SaveCoins (SVC): a fresh, Tor-native v2 beta network.
//!
//! Every node computes the same deterministic genesis.

#[cfg(target_os = "android")]
pub mod android;
pub mod core;
pub mod miner;
pub mod net;
pub mod node;
pub mod wallet;
