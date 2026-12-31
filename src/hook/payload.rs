//! Reads a hook payload from the harness.

use serde_json::Value;
use std::io::{self, Read};

const MAX_BYTES: u64 = 64 << 20;

// Reads `input` to its end, so the harness never sees a closed pipe.
pub fn read(mut input: impl Read) -> Option<Value> {
    let mut bytes = Vec::new();
    let _ = input.by_ref().take(MAX_BYTES).read_to_end(&mut bytes);
    let _ = io::copy(&mut input, &mut io::sink());
    serde_json::from_slice(&bytes).ok()
}
