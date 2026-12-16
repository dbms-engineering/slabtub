use crate::codec::{Decoder, put_u32};
use crate::error::{Result, corruption};

pub struct BloomFilter {
    bits: Vec<u8>,
    k: u32,
}

pub fn hash(key: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325;
    for &b in key {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }

    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

fn bit_index(h: u64, i: u32, nbits: usize) -> usize {
    let h1 = h;
    let h2 = h.rotate_left(32) | 1;
    (h1.wrapping_add((i as u64).wrapping_mul(h2)) % nbits as u64) as usize
}

impl BloomFilter {
    pub fn build(hashes: &[u64], bits_per_key: u8) -> Self {
        let keys = hashes.len() as u32;
        let bits = (keys * bits_per_key as u32) / 8;
        BloomFilter {
            bits: vec![0; bits as usize],
            k: keys,
        }
    }

    pub fn encode(&self, buf: &mut Vec<u8>) {
        put_u32(buf, self.k);
        buf.extend_from_slice(&self.bits);
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let k = Decoder::new(data).u32()?;
        let bits = data[..4 * k as usize].to_vec();
        if k == 0 || k > 30 || bits.is_empty() {
            return Err(corruption("bloom filter k is invalid"));
        }
        Ok(BloomFilter { bits, k })
    }

    pub fn may_contain(&self, hash: u64) -> bool {
        let nbits = self.bits.len() * 8;
        (0..self.k).all(|i| {
            let bit = bit_index(hash, i, nbits);
            self.bits[bit / 8] & (1 << (bit % 8)) != 0
        })
    }
}
