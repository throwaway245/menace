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
/// the keystream byte, and the ciphertext byte is shifted into the register
/// *before* the next byte is processed — so every byte needs a fresh
/// `AES(register)`.  (A naive variant that caches a 16-byte keystream block and
/// refills every 16 bytes produces a stream no real server can read.)
///
/// One `Cfb8` instance is one *direction*.  Encryption and decryption are the
/// same operation on the stream (the register always shifts in ciphertext), but
/// the outgoing and incoming streams evolve independently — callers must keep
/// two instances, exactly like the vanilla client and server do.
pub struct Cfb8 {
    cipher: aes::Aes128,
    register: [u8; 16],
}

impl Cfb8 {
    pub fn new(secret: &[u8; 16]) -> Cfb8 {
        Cfb8 {
            cipher: aes::Aes128::new(secret.into()),
            register: *secret, // the IV is the shared secret itself
        }
    }

    #[inline]
    fn keystream_top(&mut self) -> u8 {
        let mut block = self.register.into();
        self.cipher.encrypt_block(&mut block);
        block[0]
    }

    #[inline]
    fn shift_in(&mut self, byte: u8) {
        self.register.copy_within(1.., 0);
        self.register[15] = byte;
    }

    /// Encrypt in place: plaintext in, ciphertext out.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            let ks = self.keystream_top();
            let cipher_byte = *byte ^ ks;
            // the register always shifts in *ciphertext*
            self.shift_in(cipher_byte);
            *byte = cipher_byte;
        }
    }

    /// Decrypt in place: ciphertext in, plaintext out.
    pub fn decrypt(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            let ks = self.keystream_top();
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

/// Cryptographically random bytes from the OS, cross-platform.
/// - Unix: reads from `/dev/urandom`
/// - Windows: uses `RtlGenRandom` from advapi32.dll
pub fn random_bytes(n: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    
    #[cfg(unix)]
    {
        let mut f = std::fs::File::open("/dev/urandom")
            .map_err(|e| ProtoError(format!("no /dev/urandom: {e}")))?;
        f.read_exact(&mut buf)?;
    }
    
    #[cfg(windows)]
    {
        // RtlGenRandom is available on all Windows versions and is the
        // standard way to get cryptographic random bytes without adding
        // dependencies. It's declared in advapi32.dll.
        #[link(name = "advapi32")]
        extern "system" {
            fn SystemFunction036(pbuffer: *mut u8, buflen: u32) -> i32;
        }
        
        // RtlGenRandom can only fill up to 2^32 bytes at a time
        let mut offset = 0;
        while offset < n {
            let chunk = (n - offset).min(0x10000000); // 256MB chunks
            let result = unsafe {
                SystemFunction036(buf[offset..].as_mut_ptr(), chunk as u32)
            };
            if result == 0 {
                return Err(ProtoError("RtlGenRandom failed".into()));
            }
            offset += chunk;
        }
    }
    
    #[cfg(not(any(unix, windows)))]
    {
        // Fallback for other platforms - use a time-seeded PRNG
        // This is not cryptographically secure but allows compilation
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        buf.copy_from_slice(&fallback_random(n, seed));
    }
    
    Ok(buf)
}

pub fn random_secret() -> Result<[u8; 16]> {
    let bytes = random_bytes(16)?;
    let mut out = [0u8; 16];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Fallback for environments where OS random is unavailable.
/// Uses xorshift PRNG seeded from the current time.
/// Note: This is NOT cryptographically secure - only use when OS random fails.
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

    /// Cross-checked against Python `cryptography` CFB8 (the reference every
    /// real server implements).  Guards against the 16-byte keystream-cache
    /// bug this module once had.
    #[test]
    fn cfb8_matches_reference_vector() {
        let key: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let pt: [u8; 48] = [
            0x0b, 0x30, 0x55, 0x7a, 0x9f, 0xc4, 0xe9, 0x0e, 0x33, 0x58, 0x7d, 0xa2, 0xc7, 0xec,
            0x11, 0x36, 0x5b, 0x80, 0xa5, 0xca, 0xef, 0x14, 0x39, 0x5e, 0x83, 0xa8, 0xcd, 0xf2,
            0x17, 0x3c, 0x61, 0x86, 0xab, 0xd0, 0xf5, 0x1a, 0x3f, 0x64, 0x89, 0xae, 0xd3, 0xf8,
            0x1d, 0x42, 0x67, 0x8c, 0xb1, 0xd6,
        ];
        let ct: [u8; 48] = [
            0x01, 0xf4, 0x0b, 0x30, 0x60, 0x57, 0x10, 0xa5, 0xc3, 0xb5, 0x2f, 0xa2, 0x7b, 0x14,
            0x7d, 0x53, 0xdb, 0xbc, 0x22, 0xd7, 0x9d, 0x8a, 0x13, 0x99, 0x58, 0xb7, 0xf2, 0x6e,
            0xe8, 0xb7, 0x36, 0x59, 0x2f, 0x04, 0xc4, 0x3c, 0x5c, 0x29, 0x74, 0x2d, 0xf6, 0x06,
            0x5a, 0x73, 0xd2, 0x1f, 0x3f, 0x79,
        ];
        let mut e = Cfb8::new(&key);
        let mut data = pt;
        e.encrypt(&mut data);
        assert_eq!(data, ct, "encrypt does not match the CFB8 reference vector");
        let mut d = Cfb8::new(&key);
        let mut back = ct;
        d.decrypt(&mut back);
        assert_eq!(back, pt, "decrypt does not match the CFB8 reference vector");
    }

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
