//! One-time OTA signing key generator.
//!
//!   cargo run --bin fwkeygen
//!
//! Prints a secret seed (keep offline, never commit) and the matching public
//! key to embed in the device firmware (`src/ota.rs`).

use ed25519_compact::KeyPair;

fn main() {
    let kp = KeyPair::generate();
    let seed = kp.sk.seed();
    let pk = kp.pk;

    println!("# --- SECRET: keep offline, do not commit ---");
    println!("# Set this where you run `just publish` (the signing machine):");
    println!("OTA_SIGNING_SEED={}", hex::encode(seed.as_ref()));
    println!();
    println!("# --- PUBLIC: embed in the device (src/ota.rs) ---");
    println!("pub const OTA_PUBLIC_KEY: [u8; 32] = {:?};", pk.as_ref());
    println!("# hex: {}", hex::encode(pk.as_ref()));
}
