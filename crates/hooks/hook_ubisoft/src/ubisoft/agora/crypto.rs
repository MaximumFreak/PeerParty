//! Demonware's encryption of that time: triple DES in CBC mode, with an IV made from a number
//! sent in the clear.

use des::TdesEde3;
use des::cipher::generic_array::GenericArray;
use des::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use tiger::{Digest, Tiger};

const BLOCK: usize = 8;

/// The IV of a message: the start of the number's Tiger hash.
pub fn iv(seed: u32) -> [u8; BLOCK] {
    let hash = Tiger::digest(seed.to_le_bytes());
    let mut out = [0u8; BLOCK];
    let take = hash.len().min(BLOCK);
    if let (Some(dst), Some(src)) = (out.get_mut(..take), hash.get(..take)) {
        dst.copy_from_slice(src);
    }
    out
}

/// `data` is whole blocks.
pub fn encrypt(key: &[u8; 24], seed: u32, data: &[u8]) -> Vec<u8> {
    let cipher = TdesEde3::new(&GenericArray::from(*key));
    let mut last = iv(seed);
    let mut out = Vec::with_capacity(data.len());
    for block in data.as_chunks::<BLOCK>().0 {
        let mut xored = [0u8; BLOCK];
        for ((d, &a), &b) in xored.iter_mut().zip(block.iter()).zip(last.iter()) {
            *d = a ^ b;
        }
        let mut b = GenericArray::from(xored);
        cipher.encrypt_block(&mut b);
        last = b.into();
        out.extend_from_slice(&last);
    }
    out
}

pub fn decrypt(key: &[u8; 24], seed: u32, data: &[u8]) -> Vec<u8> {
    let cipher = TdesEde3::new(&GenericArray::from(*key));
    let mut last = iv(seed);
    let mut out = Vec::with_capacity(data.len());
    for block in data.as_chunks::<BLOCK>().0 {
        let mut b = GenericArray::from(*block);
        cipher.decrypt_block(&mut b);
        out.extend(b.iter().zip(last).map(|(a, x)| a ^ x));
        last = *block;
    }
    out
}
