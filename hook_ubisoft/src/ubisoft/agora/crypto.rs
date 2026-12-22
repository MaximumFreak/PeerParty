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
    std::array::from_fn(|i| hash[i])
}

/// `data` is whole blocks.
pub fn encrypt(key: &[u8; 24], seed: u32, data: &[u8]) -> Vec<u8> {
    let cipher = TdesEde3::new(&GenericArray::from(*key));
    let mut last = iv(seed);
    let mut out = Vec::with_capacity(data.len());
    for block in data.as_chunks::<BLOCK>().0 {
        let mut b = GenericArray::from(std::array::from_fn::<u8, BLOCK, _>(|i| block[i] ^ last[i]));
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
