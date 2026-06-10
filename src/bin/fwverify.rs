//! Verify a firmware image against a signature + public key. Mirrors the
//! device's `verify_incremental` path exactly, so it's a quick way to confirm
//! an upload is good before the device tries to apply it.
//!
//!   cargo run --bin fwverify -- <firmware.bin> <signature-hex> <pubkey-hex>

use std::fs::File;
use std::io::Read;
use std::process::exit;

use ed25519_compact::{PublicKey, Signature};

fn main() {
    let mut args = std::env::args().skip(1);
    let (path, sig_hex, pk_hex) = match (args.next(), args.next(), args.next()) {
        (Some(a), Some(b), Some(c)) => (a, b, c),
        _ => {
            eprintln!("usage: fwverify <firmware.bin> <signature-hex> <pubkey-hex>");
            exit(2);
        }
    };

    let pk_bytes = hex::decode(pk_hex.trim()).unwrap_or_else(|e| {
        eprintln!("bad pubkey hex: {}", e);
        exit(2);
    });
    let sig_bytes = hex::decode(sig_hex.trim()).unwrap_or_else(|e| {
        eprintln!("bad signature hex: {}", e);
        exit(2);
    });
    let pk = PublicKey::from_slice(&pk_bytes).unwrap_or_else(|e| {
        eprintln!("bad pubkey: {}", e);
        exit(2);
    });
    let sig = Signature::from_slice(&sig_bytes).unwrap_or_else(|e| {
        eprintln!("bad signature: {}", e);
        exit(2);
    });

    let mut file = File::open(&path).unwrap_or_else(|e| {
        eprintln!("open {}: {}", path, e);
        exit(1);
    });
    let mut state = pk.verify_incremental(&sig).unwrap_or_else(|e| {
        eprintln!("verify init: {}", e);
        exit(1);
    });
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).unwrap_or_else(|e| {
            eprintln!("read: {}", e);
            exit(1);
        });
        if n == 0 {
            break;
        }
        state.absorb(&buf[..n]);
    }
    match state.verify() {
        Ok(()) => println!("OK: signature is valid"),
        Err(e) => {
            eprintln!("INVALID: {}", e);
            exit(1);
        }
    }
}
