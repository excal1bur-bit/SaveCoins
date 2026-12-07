//! CPU miner: fetch a template from the node, find proof of work, submit block.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::Value;

use crate::core::chain::Block;
use crate::core::hash::meets_difficulty;
use crate::node::rpc::{DEFAULT_RPC, call};

pub struct MineOutcome {
    pub block: Block,
    pub hashes: u64,
    pub elapsed: Duration,
}

/// Search for a nonce. Returns `None` when `stop` is set.
pub fn mine(mut template: Block, stop: Arc<AtomicBool>) -> Option<MineOutcome> {
    let started = Instant::now();
    let mut hashes = 0u64;
    while !stop.load(Ordering::Relaxed) {
        if meets_difficulty(&template.hash(), template.bits) {
            return Some(MineOutcome {
                block: template,
                hashes,
                elapsed: started.elapsed(),
            });
        }
        template.nonce = template.nonce.wrapping_add(1);
        hashes += 1;
        if hashes % 4096 == 0 && stop.load(Ordering::Relaxed) {
            return None;
        }
    }
    None
}

fn fetch_template(rpc: &str, token: &str, miner: &str) -> Result<Block> {
    let value: Value = call(
        rpc,
        token,
        "GET",
        &format!("/api/template?miner={miner}"),
        None,
    )?;
    Ok(serde_json::from_value(value)?)
}

fn submit(rpc: &str, token: &str, block: &Block) -> Result<()> {
    let body = serde_json::to_string(block)?;
    call(rpc, token, "POST", "/api/block", Some(&body))?;
    Ok(())
}

/// Mine blocks until one of the limits is reached.
pub fn run(
    rpc: &str,
    token: &str,
    miner: &str,
    blocks: Option<u64>,
    duration: Option<u64>,
    stop: Arc<AtomicBool>,
    mut progress: impl FnMut(&MineOutcome, u64),
) -> Result<u64> {
    let address = urlencode(miner);
    let started = Instant::now();
    let mut mined = 0u64;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(limit) = blocks
            && mined >= limit
        {
            break;
        }
        if let Some(seconds) = duration
            && started.elapsed() >= Duration::from_secs(seconds)
        {
            break;
        }
        let template = fetch_template(rpc, token, &address)?;
        let Some(outcome) = mine(template, stop.clone()) else {
            break;
        };
        submit(rpc, token, &outcome.block)?;
        mined += 1;
        progress(&outcome, mined);
    }
    Ok(mined)
}

fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn default_rpc() -> &'static str {
    DEFAULT_RPC
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::chain::Chain;

    #[test]
    fn mining_finds_valid_pow() {
        let chain = Chain::new();
        let template = chain
            .template(&chain.tip().miner.clone(), &[], crate::net::protocol::now())
            .unwrap();
        let outcome = mine(template, Arc::new(AtomicBool::new(false))).unwrap();
        assert!(meets_difficulty(&outcome.block.hash(), outcome.block.bits));
        assert_eq!(outcome.block.index, 1);
        assert!(outcome.hashes < 10_000_000);
    }
}
