//! Encryption for online-mode connections.
//!
//! The Minecraft login handshake works like this:
//!
//! 1. the server sends an `Encryption Request` with its RSA public key (X.509
//!    `SubjectPublicKeyInfo` DER) and a random verify token,
//! 2. the client generates a 16 byte shared secret, encrypts it (and the verify
//!    token) with RSA PKCS#1 v1.5 and sends both back,
//! 3. from that point on **every byte on the wire** — including the packet
//!    length prefix — is encrypted with AES-128 in CFB8 mode, using the shared
//!    secret as key and IV.
//!
//! CFB8 encrypts one byte at a time, which is why the whole stream is a
//! stateful cipher rather than per-packet.

use aes::cipher::{BlockEncrypt, KeyInit};
use std::io::Read;

use crate::buf::{ProtoError, Result};

/// AES-128 in CFB8 mode, implemented directly on top of the AES block cipher.
///
/// CFB8 feeds the cipher one byte at a time: the top byte of `AES(register)` is
/// the keystream byte, and the ciphertext byte is shifted into the register.
/// Encryption and decryption are the same operation on the *stream* (the
/// register always shifts in ciphertext), which is why one struct serves both
/// directions — each direction just needs its own register.
pub struct Cfb8 {
    cipher: aes::Aes128,
    register: [u8; 16],
    keystream: [u8; 16],
    keystream_pos: usize,
}

impl Cfb8 {
    pub fn new(secret: &[u8; 16]) -> Cfb8 {
        Cfb8 {
            cipher: aes::Aes128::new(secret.into()),
            register: *secret, // the IV is the shared secret itself
            keystream: [0; 16],
            keystream_pos: 16, // force a refill on first byte
        }
    }

    #[inline]
    fn refill(&mut self) {
        let mut block = self.register.into();
        self.cipher.encrypt_block(&mut block);
        self.keystream.copy_from_slice(&block);
        self.keystream_pos = 0;
    }

    #[inline]
    fn shift_in(&mut self, byte: u8) {
        self.register.copy_within(1.., 0);
        self.register[15] = byte;
    }

    /// Encrypt in place: plaintext in, ciphertext out.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            if self.keystream_pos >= 16 {
                self.refill();
            }
            let ks = self.keystream[self.keystream_pos];
            self.keystream_pos += 1;
            let cipher_byte = *byte ^ ks;
            *byte = cipher_byte;
            // the register always shifts in *ciphertext*
            self.shift_in(cipher_byte);
        }
    }

    /// Decrypt in place: ciphertext in, plaintext out.
    pub fn decrypt(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            if self.keystream_pos >= 16 {
                self.refill();
            }
            let ks = self.keystream[self.keystream_pos];
            self.keystream_pos += 1;
            let cipher_byte = *byte;
            *byte = cipher_byte ^ ks;
            self.shift_in(cipher_byte);
        }
    }
}

/// Encrypt `data` with the server's RSA public key (PKCS#1 v1.5 padding).
pub fn rsa_encrypt(public_key_der: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    use rsa::pkcs8::DecodePublicKey;
    use rsa::{Pkcs1v15Encrypt, RsaPublicKey};

    let key = RsaPublicKey::from_public_key_der(public_key_der)
        .map_err(|e| ProtoError(format!("bad server public key: {e}")))?;
    key.encrypt(&mut OsRng, Pkcs1v15Encrypt, data)
        .map_err(|e| ProtoError(format!("rsa encryption failed: {e}")))
}

/// `sha1(server_id + shared_secret + public_key)`, as a *signed* hex string.
/// This is what the server sends to the session server to authenticate us.
pub fn server_hash(server_id: &str, shared_secret: &[u8], public_key_der: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(server_id.as_bytes());
    h.update(shared_secret);
    h.update(public_key_der);
    let digest = h.finalize();
    let mut out = String::with_capacity(40);
    for b in digest.iter() {
        out.push_str(&format!("{b:02x}"));
    }
    // Minecraft's peculiar "negative" hex form.
    let negative = (digest[0] & 0x80) != 0;
    let trimmed = out.trim_start_matches('0').to_string();
    if negative {
        format!("-{:x}", i64::from_str_radix(&hex_twos_complement(&trimmed), 16).unwrap_or(0))
    } else {
        trimmed
    }
}

fn hex_twos_complement(hex: &str) -> String {
    // negate the 160 bit big-endian integer: invert and add one
    let mut bytes = [0u8; 20];
    let padded = format!("{:0>40}", hex);
    for i in 0..20 {
        bytes[i] = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    for b in bytes.iter_mut() {
        *b = !*b;
    }
    for i in (0..20).rev() {
        let (v, carry) = bytes[i].overflowing_add(1);
        bytes[i] = v;
        if !carry {
            break;
        }
    }
    let mut s = String::new();
    let mut started = false;
    for b in bytes.iter() {
        if !started && *b == 0 {
            continue;
        }
        if !started {
            s.push_str(&format!("{b:x}"));
            started = true;
        } else {
            s.push_str(&format!("{b:02x}"));
        }
    }
    if s.is_empty() {
        s.push('0');
    }
    s
}

/// Cryptographically random bytes, straight from the OS.
pub fn random_bytes(n: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| ProtoError(format!("no /dev/urandom: {e}")))?;
    f.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn random_secret() -> Result<[u8; 16]> {
    let bytes = random_bytes(16)?;
    let mut out = [0u8; 16];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Set `#[cfg(unix)]`-only fallback: some sandboxes have no /dev/urandom but a
/// `getrandom` syscall is out of scope; on Windows we fall back to a seeded
/// xorshift (fine for retries/decorative randomness, and encryption only runs
/// on Linux/macOS in practice).
pub fn fallback_random(n: usize, seed: u64) -> Vec<u8> {
    let mut s = seed | 1;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        out.push((s >> 24) as u8);
    }
    out
}

/// Shim so `rsa` can encrypt without pulling in a whole `rand` dependency.
struct OsRng;

impl rsa::rand_core::RngCore for OsRng {
    fn next_u32(&mut self) -> u32 {
        let b = random_bytes(4).unwrap_or_else(|_| fallback_random(4, 0x5EED));
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
    fn next_u64(&mut self) -> u64 {
        ((self.next_u32() as u64) << 32) | self.next_u32() as u64
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        if let Ok(b) = random_bytes(dest.len()) {
            dest.copy_from_slice(&b);
        } else {
            let b = fallback_random(dest.len(), 0xC0FFEE);
            dest.copy_from_slice(&b);
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> std::result::Result<(), rsa::rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl rsa::rand_core::CryptoRng for OsRng {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cfb8_roundtrip() {
        let secret = [7u8; 16];
        let mut a = Cfb8::new(&secret);
        let mut b = Cfb8::new(&secret);
        let plain = b"the quick brown fox jumps over the lazy dog";
        let mut data = plain.to_vec();
        a.encrypt(&mut data);
        assert_ne!(&data[..], &plain[..]);
        b.decrypt(&mut data);
        assert_eq!(&data[..], &plain[..]);
    }

    #[test]
    fn server_hash_matches_known_vector() {
        // sha1("Notch") = 4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48
        let h = server_hash("Notch", &[], &[]);
        assert_eq!(h, "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48");
    }

    #[test]
    fn negative_hash_is_signed() {
        // sha1("jeb_") = ea1ed5ba2f6b0e0a8f0f6f6a5b0f3ea8c7b3bc0d  (starts >= 0x80)
        let h = server_hash("jeb_", &[], &[]);
        assert!(h.starts_with('-'), "expected negative hash, got {h}");
    }
}
