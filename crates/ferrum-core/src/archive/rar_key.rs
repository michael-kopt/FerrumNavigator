//! Passwords of RAR archives: the keys made from them, and the headers that
//! are encrypted with these. The files themselves are left to `UnRAR.exe`.

use std::fmt;
use std::io;
use std::sync::{Arc, Mutex};

use aes::cipher::{BlockCipherDecrypt, KeyInit};
use aes::{Aes128, Aes256};
use sha2::{Digest, Sha256};

pub(crate) const BLOCK: usize = 16;
/// The program's own limit for the rounds, as a power of two. Without one an
/// archive could keep the processor busy for hours.
const MAX_ROUNDS: u8 = 24;

/// Never shown, also not in messages for debugging.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Password(Arc<str>);

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password")
    }
}

impl Password {
    pub fn new(text: &str) -> Self {
        Self(text.into())
    }

    pub fn text(&self) -> &str {
        &self.0
    }
}

/// Why something needs a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Locked {
    /// Not even the names can be read.
    pub names: bool,
    /// There was a password, but not the right one.
    pub wrong: bool,
}

impl fmt::Display for Locked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match (self.wrong, self.names) {
            (true, true) => "The password for this archive is wrong.",
            (true, false) => "The password for this file is wrong, or the archive is damaged.",
            (false, true) => {
                "The names in this archive are protected with a password. It can be opened in a \
                 panel, which asks for the password, but not changed."
            }
            (false, false) => {
                "This file is protected with a password, which is asked for when you view it \
                 (F3) or unpack it (F5)."
            }
        })
    }
}

impl std::error::Error for Locked {}

impl Locked {
    pub(crate) fn error(names: bool, wrong: bool) -> io::Error {
        io::Error::other(Self { names, wrong })
    }

    /// Whether a password would have helped.
    pub fn of(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref().copied()
    }
}

/// What a RAR 5 archive says about the password of its headers or of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lock {
    salt: [u8; 16],
    rounds: u8,
    /// Tells a wrong password at once.
    check: Option<[u8; 8]>,
    /// The checksums are encrypted as well.
    pub sums: bool,
}

impl Lock {
    /// `None` when it asks for more than the program would do.
    pub fn new(flags: u64, rounds: u8, salt: &[u8], check: Option<&[u8]>) -> Option<Self> {
        // A check that is damaged itself would refuse the right password.
        let check = check.and_then(|check| {
            let (value, sum) = check.split_at_checked(8)?;
            let right = Sha256::digest(value)[..4] == *sum;
            right.then(|| value.try_into().ok()).flatten()
        });
        (rounds <= MAX_ROUNDS).then_some(Self {
            salt: salt.try_into().ok()?,
            rounds,
            check,
            sums: flags & 2 != 0,
        })
    }

    /// `None` when that shows only later.
    pub fn accepts(&self, keys: &Keys) -> Option<bool> {
        self.check.map(|check| keys.check == check)
    }
}

pub(crate) struct Keys {
    main: [u8; 32],
    sums: [u8; 32],
    check: [u8; 8],
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keys")
    }
}

/// HMAC-SHA-256 with the work for the key done once.
pub(crate) struct Hmac(Sha256, Sha256);

impl Hmac {
    pub(crate) fn new(key: &[u8]) -> Self {
        let mut block = [0; 64];
        if key.len() > block.len() {
            block[..32].copy_from_slice(&Sha256::digest(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let start = |pad: u8| Sha256::new_with_prefix(block.map(|b| b ^ pad));
        Self(start(0x36), start(0x5C))
    }

    pub(crate) fn of(&self, data: &[u8]) -> [u8; 32] {
        let inner = self.0.clone().chain_update(data).finalize();
        self.1.clone().chain_update(inner).finalize().into()
    }
}

fn mix(to: &mut [u8; 32], from: &[u8; 32]) {
    to.iter_mut().zip(from).for_each(|(to, from)| *to ^= from);
}

impl Keys {
    /// PBKDF2, which goes on a little for the two other values.
    fn new(password: &Password, lock: &Lock) -> Self {
        let hmac = Hmac::new(password.text().as_bytes());
        let mut salt = lock.salt.to_vec();
        salt.extend([0, 0, 0, 1]);
        let mut round = hmac.of(&salt);
        let mut sum = round;
        let mut go_on = |rounds: u32| {
            for _ in 0..rounds {
                round = hmac.of(&round);
                mix(&mut sum, &round);
            }
            sum
        };
        let main = go_on((1 << lock.rounds) - 1);
        let sums = go_on(16);
        let mut check = [0; 8];
        for (at, byte) in go_on(16).into_iter().enumerate() {
            check[at % 8] ^= byte;
        }
        Self { main, sums, check }
    }

    /// The CRC-32 as an archive has it that encrypts them.
    pub fn sum(&self, crc: u32) -> u32 {
        let whole = Hmac::new(&self.sums).of(&crc.to_le_bytes());
        let parts = whole.as_chunks().0.iter();
        parts.fold(0, |sum, part| sum ^ u32::from_le_bytes(*part))
    }

    pub fn headers(&self, start: &[u8]) -> io::Result<Chain> {
        let start = start.try_into().map_err(io::Error::other)?;
        Ok(Chain(Aes::Long(Aes256::new(&self.main.into())), start))
    }
}

/// The keys made so far; making one takes long on purpose.
#[derive(Debug, Default)]
pub(crate) struct Ring(Mutex<Vec<(Password, Lock, Arc<Keys>)>>);

impl Ring {
    pub fn keys(&self, password: &Password, lock: &Lock) -> Arc<Keys> {
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let same = |(p, l, _): &&(Password, Lock, Arc<Keys>)| {
            p == password && l.salt == lock.salt && l.rounds == lock.rounds
        };
        if let Some((_, _, keys)) = known.iter().find(same) {
            return keys.clone();
        }
        let keys = Arc::new(Keys::new(password, lock));
        // Archives have one salt for all, or few.
        if known.len() >= 16 {
            known.remove(0);
        }
        known.push((password.clone(), lock.clone(), keys.clone()));
        keys
    }
}

#[derive(Clone)]
enum Aes {
    Short(Aes128),
    Long(Aes256),
}

/// Decrypts blocks that depend on the one before.
#[derive(Clone)]
pub(crate) struct Chain(Aes, [u8; BLOCK]);

impl Chain {
    pub fn decrypt(&mut self, data: &mut [u8]) {
        for block in data.as_chunks_mut::<BLOCK>().0 {
            let own = *block;
            let mut plain = own.into();
            match &self.0 {
                Aes::Short(key) => key.decrypt_block(&mut plain),
                Aes::Long(key) => key.decrypt_block(&mut plain),
            }
            for ((to, plain), before) in block.iter_mut().zip(plain).zip(self.1) {
                *to = plain ^ before;
            }
            self.1 = own;
        }
    }
}

/// The key of headers in the format of RAR 3 and 4: SHA-1 over many
/// repetitions of the password.
pub(crate) fn old_headers(password: &Password, salt: &[u8]) -> Chain {
    const ROUNDS: u32 = 0x4_0000;
    let mut raw: Vec<u8> = password
        .text()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    raw.extend(salt);
    let mut sha = Sha1::default();
    let mut start = [0; BLOCK];
    for round in 0..ROUNDS {
        sha.update(&mut raw);
        sha.update(&mut round.to_le_bytes()[..3]);
        if round % (ROUNDS / 16) == 0 {
            start[(round / (ROUNDS / 16)) as usize] = sha.clone().finish()[4] as u8;
        }
    }
    let state = sha.finish();
    let mut key = [0; 16];
    for (to, word) in key.as_chunks_mut().0.iter_mut().zip(state) {
        *to = word.to_le_bytes();
    }
    Chain(Aes::Short(Aes128::new(&key.into())), start)
}

/// SHA-1 with the flaw the format has: whole blocks of the data that are not
/// buffered are overwritten with what the calculation leaves behind. That
/// matters for passwords from 28 characters.
#[derive(Clone)]
struct Sha1 {
    state: [u32; 5],
    buffer: [u8; 64],
    len: u64,
}

impl Default for Sha1 {
    fn default() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            buffer: [0; 64],
            len: 0,
        }
    }
}

impl Sha1 {
    fn update(&mut self, mut data: &mut [u8]) {
        let used = (self.len % 64) as usize;
        self.len += data.len() as u64;
        if used + data.len() < 64 {
            self.buffer[used..used + data.len()].copy_from_slice(data);
            return;
        }
        let (first, rest) = data.split_at_mut(64 - used);
        self.buffer[used..].copy_from_slice(first);
        self.state = compress(self.state, &self.buffer).0;
        data = rest;
        let (blocks, rest) = data.as_chunks_mut::<64>();
        for block in blocks {
            let (state, left) = compress(self.state, block);
            self.state = state;
            for (to, word) in block.as_chunks_mut().0.iter_mut().zip(left) {
                *to = word.to_le_bytes();
            }
        }
        self.buffer[..rest.len()].copy_from_slice(rest);
    }

    fn finish(mut self) -> [u32; 5] {
        let bits = self.len * 8;
        let used = (self.len % 64) as usize;
        self.buffer[used..].fill(0);
        self.buffer[used] = 0x80;
        if used >= 56 {
            self.state = compress(self.state, &self.buffer).0;
            self.buffer.fill(0);
        }
        self.buffer[56..].copy_from_slice(&bits.to_be_bytes());
        compress(self.state, &self.buffer).0
    }
}

/// The new state, and the last 16 words of the schedule.
fn compress(state: [u32; 5], block: &[u8; 64]) -> ([u32; 5], [u32; 16]) {
    let mut words = [0u32; 16];
    for (word, bytes) in words.iter_mut().zip(block.as_chunks().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    let [mut a, mut b, mut c, mut d, mut e] = state;
    for i in 0..80 {
        if i >= 16 {
            let word = words[(i + 13) % 16] ^ words[(i + 8) % 16] ^ words[(i + 2) % 16];
            words[i % 16] = (word ^ words[i % 16]).rotate_left(1);
        }
        let (f, k) = match i / 20 {
            0 => (b & c | !b & d, 0x5A82_7999),
            1 => (b ^ c ^ d, 0x6ED9_EBA1),
            2 => (b & c | b & d | c & d, 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6u32),
        };
        let next = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(words[i % 16]);
        (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
    }
    let mut sum = state;
    for (to, add) in sum.iter_mut().zip([a, b, c, d, e]) {
        *to = to.wrapping_add(add);
    }
    (sum, words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksums_are_the_known_ones() {
        let sha1 = |text: &str| {
            let mut sha = Sha1::default();
            sha.update(&mut text.as_bytes().to_vec());
            sha.finish().map(|w| format!("{w:08x}")).concat()
        };
        assert_eq!(sha1("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // RFC 4231, cases 2 and 6.
        let start = |key: &[u8], data: &str| Hmac::new(key).of(data.as_bytes())[..4].to_vec();
        assert_eq!(
            start(b"Jefe", "what do ya want for nothing?"),
            [0x5b, 0xdc, 0xc1, 0x46]
        );
        assert_eq!(
            start(
                &[0xaa; 131],
                "Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            [0x60, 0xe4, 0x31, 0x59]
        );
    }

    #[test]
    fn a_password_is_never_printed() {
        assert_eq!(format!("{:?}", Password::new("secret")), "Password");
    }
}
