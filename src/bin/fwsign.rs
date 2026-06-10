//! Sign a firmware image with the offline OTA key.
//!
//!   $env:OTA_SIGNING_SEED = "<hex seed>"
//!   cargo run --bin fwsign -- path/to/rust-motor.bin
//!
//! Prints the detached Ed25519 signature (hex) to stdout. Uses incremental
//! signing so it matches the device's streaming `verify_incremental`.

use std::fs::File;
use std::io::Read;
use std::process::exit;

use ed25519_compact::{KeyPair, Noise, Seed};

fn main() {
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            eprintln!("usage: fwsign <firmware.bin>  (with OTA_SIGNING_SEED set)");
            exit(2);
        }
    };

    let seed_hex = match std::env::var("OTA_SIGNING_SEED") {
        Ok(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            eprintln!("OTA_SIGNING_SEED is not set");
            exit(2);
        }
    };

    let seed_bytes = hex::decode(seed_hex).unwrap_or_else(|e| {
        eprintln!("OTA_SIGNING_SEED is not valid hex: {}", e);
        exit(2);
    });
    let seed = Seed::from_slice(&seed_bytes).unwrap_or_else(|e| {
        eprintln!("OTA_SIGNING_SEED is not a valid 32-byte seed: {}", e);
        exit(2);
    });
    let key_pair = KeyPair::from_seed(seed);

    let mut file = File::open(&path).unwrap_or_else(|e| {
        eprintln!("could not open {}: {}", path, e);
        exit(1);
    });

    let mut state = key_pair.sk.sign_incremental(Noise::default());
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).unwrap_or_else(|e| {
            eprintln!("read error: {}", e);
            exit(1);
        });
        if n == 0 {
            break;
        }
        state.absorb(&buf[..n]);
    }
    let signature = state.sign();

    print!("{}", hex::encode(signature.as_ref()));
}
