use aes::{
    cipher::{Block, BlockDecrypt as AesBlockDecrypt, BlockEncrypt as AesBlockEncrypt, KeyInit},
    Aes128,
};
use twofish::Twofish;

pub(super) struct Twofish128Cipher {
    cipher: Twofish,
}

impl Twofish128Cipher {
    pub(super) fn new(key: &[u8; 16]) -> Self {
        Self {
            cipher: Twofish::new_from_slice(key).expect("Twofish-128 key length"),
        }
    }
}

impl BlockCipher for Twofish128Cipher {
    fn block_size(&self) -> usize {
        16
    }

    fn encrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut block = Block::<Twofish>::clone_from_slice(&input[..16]);
        self.cipher.encrypt_block(&mut block);
        output[..16].copy_from_slice(&block);
    }

    fn decrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut block = Block::<Twofish>::clone_from_slice(&input[..16]);
        self.cipher.decrypt_block(&mut block);
        output[..16].copy_from_slice(&block);
    }
}

pub(super) trait BlockCipher {
    fn block_size(&self) -> usize;
    fn encrypt_block(&self, input: &[u8], output: &mut [u8]);
    fn decrypt_block(&self, input: &[u8], output: &mut [u8]);
}

pub(super) struct Aes128Cipher {
    cipher: Aes128,
}

impl Aes128Cipher {
    pub(super) fn new(key: &[u8; 16]) -> Self {
        Self {
            cipher: Aes128::new_from_slice(key).expect("AES-128 key length"),
        }
    }
}

impl BlockCipher for Aes128Cipher {
    fn block_size(&self) -> usize {
        16
    }

    fn encrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut block = Block::<Aes128>::clone_from_slice(&input[..16]);
        self.cipher.encrypt_block(&mut block);
        output[..16].copy_from_slice(&block);
    }

    fn decrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut block = Block::<Aes128>::clone_from_slice(&input[..16]);
        self.cipher.decrypt_block(&mut block);
        output[..16].copy_from_slice(&block);
    }
}

pub(super) struct Rc5 {
    subkeys: [u32; 26],
}

impl Rc5 {
    pub(super) fn new(key: &[u8; 16]) -> Self {
        let mut words = key_words_be(key);
        let mut subkeys = [0u32; 26];
        subkeys[0] = 0xB7E1_5163;
        for index in 1..subkeys.len() {
            subkeys[index] = subkeys[index - 1].wrapping_add(0x9E37_79B9);
        }
        mix_key_schedule(&mut subkeys, &mut words);
        Self { subkeys }
    }
}

impl BlockCipher for Rc5 {
    fn block_size(&self) -> usize {
        8
    }

    fn encrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 8 && output.len() >= 8);
        let mut a = read_be_u32(input, 0).wrapping_add(self.subkeys[0]);
        let mut b = read_be_u32(input, 4).wrapping_add(self.subkeys[1]);
        for round in 1..=12 {
            a = (a ^ b)
                .rotate_left(b & 31)
                .wrapping_add(self.subkeys[2 * round]);
            b = (b ^ a)
                .rotate_left(a & 31)
                .wrapping_add(self.subkeys[2 * round + 1]);
        }
        output[..4].copy_from_slice(&a.to_be_bytes());
        output[4..8].copy_from_slice(&b.to_be_bytes());
    }

    fn decrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 8 && output.len() >= 8);
        let mut a = read_be_u32(input, 0);
        let mut b = read_be_u32(input, 4);
        for round in (1..=12).rev() {
            b = b
                .wrapping_sub(self.subkeys[2 * round + 1])
                .rotate_right(a & 31)
                ^ a;
            a = a.wrapping_sub(self.subkeys[2 * round]).rotate_right(b & 31) ^ b;
        }
        a = a.wrapping_sub(self.subkeys[0]);
        b = b.wrapping_sub(self.subkeys[1]);
        output[..4].copy_from_slice(&a.to_be_bytes());
        output[4..8].copy_from_slice(&b.to_be_bytes());
    }
}

pub(super) struct Rc6 {
    subkeys: [u32; 44],
}

impl Rc6 {
    pub(super) fn new(key: &[u8; 16]) -> Self {
        let mut words = key_words_be(key);
        let mut subkeys = [0u32; 44];
        subkeys[0] = 0xB7E1_5163;
        for index in 1..subkeys.len() {
            subkeys[index] = subkeys[index - 1].wrapping_add(0x9E37_79B9);
        }
        mix_key_schedule(&mut subkeys, &mut words);
        Self { subkeys }
    }
}

impl BlockCipher for Rc6 {
    fn block_size(&self) -> usize {
        16
    }

    fn encrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut a = read_be_u32(input, 0);
        let mut b = read_be_u32(input, 4).wrapping_add(self.subkeys[0]);
        let mut c = read_be_u32(input, 8);
        let mut d = read_be_u32(input, 12).wrapping_add(self.subkeys[1]);

        for round in 1..=20 {
            let t = b
                .wrapping_mul(b.wrapping_mul(2).wrapping_add(1))
                .rotate_left(5);
            let u = d
                .wrapping_mul(d.wrapping_mul(2).wrapping_add(1))
                .rotate_left(5);
            a = (a ^ t)
                .rotate_left(u & 31)
                .wrapping_add(self.subkeys[2 * round]);
            c = (c ^ u)
                .rotate_left(t & 31)
                .wrapping_add(self.subkeys[2 * round + 1]);
            (a, b, c, d) = (b, c, d, a);
        }
        a = a.wrapping_add(self.subkeys[42]);
        c = c.wrapping_add(self.subkeys[43]);
        output[..4].copy_from_slice(&a.to_be_bytes());
        output[4..8].copy_from_slice(&b.to_be_bytes());
        output[8..12].copy_from_slice(&c.to_be_bytes());
        output[12..16].copy_from_slice(&d.to_be_bytes());
    }

    fn decrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut a = read_be_u32(input, 0).wrapping_sub(self.subkeys[42]);
        let mut b = read_be_u32(input, 4);
        let mut c = read_be_u32(input, 8).wrapping_sub(self.subkeys[43]);
        let mut d = read_be_u32(input, 12);

        for round in (1..=20).rev() {
            (a, b, c, d) = (d, a, b, c);
            let u = d
                .wrapping_mul(d.wrapping_mul(2).wrapping_add(1))
                .rotate_left(5);
            let t = b
                .wrapping_mul(b.wrapping_mul(2).wrapping_add(1))
                .rotate_left(5);
            c = c
                .wrapping_sub(self.subkeys[2 * round + 1])
                .rotate_right(t & 31)
                ^ u;
            a = a.wrapping_sub(self.subkeys[2 * round]).rotate_right(u & 31) ^ t;
        }
        d = d.wrapping_sub(self.subkeys[1]);
        b = b.wrapping_sub(self.subkeys[0]);
        output[..4].copy_from_slice(&a.to_be_bytes());
        output[4..8].copy_from_slice(&b.to_be_bytes());
        output[8..12].copy_from_slice(&c.to_be_bytes());
        output[12..16].copy_from_slice(&d.to_be_bytes());
    }
}

fn key_words_be(key: &[u8; 16]) -> [u32; 4] {
    [
        read_be_u32(key, 0),
        read_be_u32(key, 4),
        read_be_u32(key, 8),
        read_be_u32(key, 12),
    ]
}

fn mix_key_schedule(subkeys: &mut [u32], words: &mut [u32; 4]) {
    let iterations = 3 * subkeys.len().max(words.len());
    let (mut a, mut b, mut i, mut j) = (0u32, 0u32, 0usize, 0usize);
    for _ in 0..iterations {
        a = subkeys[i].wrapping_add(a).wrapping_add(b).rotate_left(3);
        subkeys[i] = a;
        b = words[j]
            .wrapping_add(a)
            .wrapping_add(b)
            .rotate_left(a.wrapping_add(b) & 31);
        words[j] = b;
        i = (i + 1) % subkeys.len();
        j = (j + 1) % words.len();
    }
}

pub(super) struct Camellia128 {
    kw: [u64; 4],
    k: [u64; 18],
    ke: [u64; 4],
}

impl Camellia128 {
    pub(super) fn new(key: &[u8; 16]) -> Self {
        let kl = u128::from_be_bytes(*key);
        let mut d1 = (kl >> 64) as u64;
        let mut d2 = kl as u64;
        d2 ^= camellia_f(d1, SIGMA[0]);
        d1 ^= camellia_f(d2, SIGMA[1]);
        d1 ^= (kl >> 64) as u64;
        d2 ^= kl as u64;
        d2 ^= camellia_f(d1, SIGMA[2]);
        d1 ^= camellia_f(d2, SIGMA[3]);
        let ka = (u128::from(d1) << 64) | u128::from(d2);

        let kl0 = halves(rotate128(kl, 0));
        let ka0 = halves(rotate128(ka, 0));
        let kl15 = halves(rotate128(kl, 15));
        let ka15 = halves(rotate128(ka, 15));
        let ka30 = halves(rotate128(ka, 30));
        let kl45 = halves(rotate128(kl, 45));
        let ka45 = halves(rotate128(ka, 45));
        let kl60 = halves(rotate128(kl, 60));
        let ka60 = halves(rotate128(ka, 60));
        let kl77 = halves(rotate128(kl, 77));
        let kl94 = halves(rotate128(kl, 94));
        let ka94 = halves(rotate128(ka, 94));
        let kl111 = halves(rotate128(kl, 111));
        let ka111 = halves(rotate128(ka, 111));

        Self {
            kw: [kl0.0, kl0.1, ka111.0, ka111.1],
            k: [
                ka0.0, ka0.1, kl15.0, kl15.1, ka15.0, ka15.1, kl45.0, kl45.1, ka45.0, kl60.1,
                ka60.0, ka60.1, kl94.0, kl94.1, ka94.0, ka94.1, kl111.0, kl111.1,
            ],
            ke: [ka30.0, ka30.1, kl77.0, kl77.1],
        }
    }
}

impl BlockCipher for Camellia128 {
    fn block_size(&self) -> usize {
        16
    }

    fn encrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut d1 = read_be_u64(input, 0) ^ self.kw[0];
        let mut d2 = read_be_u64(input, 8) ^ self.kw[1];
        forward_rounds(&mut d1, &mut d2, &self.k[0..6]);
        d1 = fl(d1, self.ke[0]);
        d2 = fl_inv(d2, self.ke[1]);
        forward_rounds(&mut d1, &mut d2, &self.k[6..12]);
        d1 = fl(d1, self.ke[2]);
        d2 = fl_inv(d2, self.ke[3]);
        forward_rounds(&mut d1, &mut d2, &self.k[12..18]);
        d2 ^= self.kw[2];
        d1 ^= self.kw[3];
        output[..8].copy_from_slice(&d2.to_be_bytes());
        output[8..16].copy_from_slice(&d1.to_be_bytes());
    }

    fn decrypt_block(&self, input: &[u8], output: &mut [u8]) {
        assert!(input.len() >= 16 && output.len() >= 16);
        let mut d2 = read_be_u64(input, 0) ^ self.kw[2];
        let mut d1 = read_be_u64(input, 8) ^ self.kw[3];
        reverse_rounds(&mut d1, &mut d2, &self.k[12..18]);
        d1 = fl_inv(d1, self.ke[2]);
        d2 = fl(d2, self.ke[3]);
        reverse_rounds(&mut d1, &mut d2, &self.k[6..12]);
        d1 = fl_inv(d1, self.ke[0]);
        d2 = fl(d2, self.ke[1]);
        reverse_rounds(&mut d1, &mut d2, &self.k[0..6]);
        d1 ^= self.kw[0];
        d2 ^= self.kw[1];
        output[..8].copy_from_slice(&d1.to_be_bytes());
        output[8..16].copy_from_slice(&d2.to_be_bytes());
    }
}

fn forward_rounds(d1: &mut u64, d2: &mut u64, keys: &[u64]) {
    for (index, key) in keys.iter().enumerate() {
        if index % 2 == 0 {
            *d2 ^= camellia_f(*d1, *key);
        } else {
            *d1 ^= camellia_f(*d2, *key);
        }
    }
}

fn reverse_rounds(d1: &mut u64, d2: &mut u64, keys: &[u64]) {
    for (index, key) in keys.iter().enumerate().rev() {
        if index % 2 == 0 {
            *d2 ^= camellia_f(*d1, *key);
        } else {
            *d1 ^= camellia_f(*d2, *key);
        }
    }
}

fn fl(input: u64, key: u64) -> u64 {
    let mut x1 = (input >> 32) as u32;
    let mut x2 = input as u32;
    let k1 = (key >> 32) as u32;
    let k2 = key as u32;
    x2 ^= (x1 & k1).rotate_left(1);
    x1 ^= x2 | k2;
    (u64::from(x1) << 32) | u64::from(x2)
}

fn fl_inv(input: u64, key: u64) -> u64 {
    let mut y1 = (input >> 32) as u32;
    let mut y2 = input as u32;
    let k1 = (key >> 32) as u32;
    let k2 = key as u32;
    y1 ^= y2 | k2;
    y2 ^= (y1 & k1).rotate_left(1);
    (u64::from(y1) << 32) | u64::from(y2)
}

fn camellia_f(input: u64, key: u64) -> u64 {
    // This is the exact four-table transform used by the vendor BlackBox. It uses
    // Camellia's S-boxes and SIGMA constants, but its final word mixing differs
    // from the published Camellia transform; preserving that behavior is
    // required for wire compatibility.
    let x = (input ^ key).to_be_bytes();
    let g1 = table_b(x[1]) ^ table_c(x[2]) ^ table_a(x[0]) ^ table_d(x[3]);
    let g2 = table_d(x[6]) ^ table_c(x[5]) ^ table_b(x[4]) ^ table_a(x[7]);
    let high = g2 ^ g1;
    let low = g1.rotate_right(1) ^ high;
    (u64::from(high) << 32) | u64::from(low)
}

fn table_a(index: u8) -> u32 {
    let value = SBOX1[index as usize];
    u32::from_be_bytes([value, value, value, 0])
}

fn table_b(index: u8) -> u32 {
    let value = SBOX1[index as usize].rotate_left(1);
    u32::from_be_bytes([0, value, value, value])
}

fn table_c(index: u8) -> u32 {
    let value = SBOX1[index as usize].rotate_right(1);
    u32::from_be_bytes([value, 0, value, value])
}

fn table_d(index: u8) -> u32 {
    let value = SBOX1[index.rotate_left(1) as usize];
    u32::from_be_bytes([value, value, 0, value])
}

fn rotate128(value: u128, count: u32) -> u128 {
    value.rotate_left(count)
}

fn halves(value: u128) -> (u64, u64) {
    ((value >> 64) as u64, value as u64)
}

fn read_be_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().expect("u32 block"))
}

fn read_be_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(bytes[offset..offset + 8].try_into().expect("u64 block"))
}

const SIGMA: [u64; 6] = [
    0xA09E_667F_3BCC_908B,
    0xB67A_E858_4CAA_73B2,
    0xC6EF_372F_E94F_82BE,
    0x54FF_53A5_F1D3_6F1C,
    0x10E5_27FA_DE68_2D1D,
    0xB056_88C2_B3E6_C1FD,
];

const SBOX1: [u8; 256] = [
    0x70, 0x82, 0x2C, 0xEC, 0xB3, 0x27, 0xC0, 0xE5, 0xE4, 0x85, 0x57, 0x35, 0xEA, 0x0C, 0xAE, 0x41,
    0x23, 0xEF, 0x6B, 0x93, 0x45, 0x19, 0xA5, 0x21, 0xED, 0x0E, 0x4F, 0x4E, 0x1D, 0x65, 0x92, 0xBD,
    0x86, 0xB8, 0xAF, 0x8F, 0x7C, 0xEB, 0x1F, 0xCE, 0x3E, 0x30, 0xDC, 0x5F, 0x5E, 0xC5, 0x0B, 0x1A,
    0xA6, 0xE1, 0x39, 0xCA, 0xD5, 0x47, 0x5D, 0x3D, 0xD9, 0x01, 0x5A, 0xD6, 0x51, 0x56, 0x6C, 0x4D,
    0x8B, 0x0D, 0x9A, 0x66, 0xFB, 0xCC, 0xB0, 0x2D, 0x74, 0x12, 0x2B, 0x20, 0xF0, 0xB1, 0x84, 0x99,
    0xDF, 0x4C, 0xCB, 0xC2, 0x34, 0x7E, 0x76, 0x05, 0x6D, 0xB7, 0xA9, 0x31, 0xD1, 0x17, 0x04, 0xD7,
    0x14, 0x58, 0x3A, 0x61, 0xDE, 0x1B, 0x11, 0x1C, 0x32, 0x0F, 0x9C, 0x16, 0x53, 0x18, 0xF2, 0x22,
    0xFE, 0x44, 0xCF, 0xB2, 0xC3, 0xB5, 0x7A, 0x91, 0x24, 0x08, 0xE8, 0xA8, 0x60, 0xFC, 0x69, 0x50,
    0xAA, 0xD0, 0xA0, 0x7D, 0xA1, 0x89, 0x62, 0x97, 0x54, 0x5B, 0x1E, 0x95, 0xE0, 0xFF, 0x64, 0xD2,
    0x10, 0xC4, 0x00, 0x48, 0xA3, 0xF7, 0x75, 0xDB, 0x8A, 0x03, 0xE6, 0xDA, 0x09, 0x3F, 0xDD, 0x94,
    0x87, 0x5C, 0x83, 0x02, 0xCD, 0x4A, 0x90, 0x33, 0x73, 0x67, 0xF6, 0xF3, 0x9D, 0x7F, 0xBF, 0xE2,
    0x52, 0x9B, 0xD8, 0x26, 0xC8, 0x37, 0xC6, 0x3B, 0x81, 0x96, 0x6F, 0x4B, 0x13, 0xBE, 0x63, 0x2E,
    0xE9, 0x79, 0xA7, 0x8C, 0x9F, 0x6E, 0xBC, 0x8E, 0x29, 0xF5, 0xF9, 0xB6, 0x2F, 0xFD, 0xB4, 0x59,
    0x78, 0x98, 0x06, 0x6A, 0xE7, 0x46, 0x71, 0xBA, 0xD4, 0x25, 0xAB, 0x42, 0x88, 0xA2, 0x8D, 0xFA,
    0x72, 0x07, 0xB9, 0x55, 0xF8, 0xEE, 0xAC, 0x0A, 0x36, 0x49, 0x2A, 0x68, 0x3C, 0x38, 0xF1, 0xA4,
    0x40, 0x28, 0xD3, 0x7B, 0xBB, 0xC9, 0x43, 0xC1, 0x15, 0xE3, 0xAD, 0xF4, 0x77, 0xC7, 0x80, 0x9E,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_round_trip(cipher: &dyn BlockCipher, plaintext: &[u8]) {
        let mut encrypted = vec![0u8; cipher.block_size()];
        let mut decrypted = vec![0u8; cipher.block_size()];
        cipher.encrypt_block(plaintext, &mut encrypted);
        cipher.decrypt_block(&encrypted, &mut decrypted);
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn rc5_round_trip() {
        assert_round_trip(&Rc5::new(&[0x42; 16]), &[0xA5; 8]);
    }

    #[test]
    fn aes128_round_trip() {
        assert_round_trip(&Aes128Cipher::new(&[0x42; 16]), &[0xA5; 16]);
    }

    #[test]
    fn rc6_round_trip() {
        assert_round_trip(&Rc6::new(&[0x42; 16]), &[0xA5; 16]);
    }

    #[test]
    fn blackbox_camellia_vector() {
        let key = hex_16("0123456789abcdeffedcba9876543210");
        let plaintext = hex_16("0123456789abcdeffedcba9876543210");
        let expected = hex_16("89ab9812007869023c377f04595016e9");
        let cipher = Camellia128::new(&key);
        let mut encrypted = [0u8; 16];
        let mut decrypted = [0u8; 16];
        cipher.encrypt_block(&plaintext, &mut encrypted);
        assert_eq!(encrypted, expected);
        cipher.decrypt_block(&encrypted, &mut decrypted);
        assert_eq!(decrypted, plaintext);
    }

    fn hex_16(value: &str) -> [u8; 16] {
        let mut result = [0u8; 16];
        for (index, output) in result.iter_mut().enumerate() {
            *output = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).unwrap();
        }
        result
    }
}
