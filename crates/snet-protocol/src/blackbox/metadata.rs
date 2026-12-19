const PRE_ADD_1: u32 = 0x1A97_509E;
const PRE_ADD_3: u32 = 0xA277_A5D6;
const POST_ADD_0: u32 = 0x2CF8_5F76;
const POST_ADD_2: u32 = 0x0CC9_1E1D;

const ROUND_KEYS: [u32; 30] = [
    0x9F78_61A5,
    0x6C82_46B4,
    0x1F83_CA2E,
    0x429B_3165,
    0x1C90_486D,
    0x1046_7B4F,
    0xFD3D_D788,
    0xD40B_DC07,
    0x0DEB_511F,
    0xA245_9A9B,
    0xCE14_2C41,
    0xBD6D_C43D,
    0x832D_5C12,
    0x8071_2A12,
    0xA5E2_4127,
    0xBE5C_E0E3,
    0x16B8_4FBE,
    0xDA37_13D4,
    0x8642_017B,
    0x9436_74CB,
    0xF9ED_F803,
    0x4914_508E,
    0xF916_8252,
    0xF262_2379,
    0xBD68_2A5D,
    0x2AF8_FBCA,
    0x2155_8A3A,
    0x96A3_9F50,
    0x032D_66E1,
    0xFCD2_E687,
];

pub(super) fn mix_forward(input: &[u8; 20], divisor: usize) -> ([u8; 20], usize) {
    assert!(divisor > 0);
    let mut words = read_words(input);
    words[1] = words[1].wrapping_add(PRE_ADD_1);
    words[3] = words[3].wrapping_add(PRE_ADD_3);

    for keys in ROUND_KEYS.as_chunks::<3>().0 {
        let a = words[1];
        let b = words[3];
        let rotate_a = a
            .wrapping_mul(a.wrapping_mul(2).wrapping_add(1))
            .rotate_left(5);
        let rotate_b = b
            .wrapping_mul(b.wrapping_mul(2).wrapping_add(1))
            .rotate_left(5);
        let t0 = (words[0] ^ rotate_a)
            .rotate_left(rotate_b & 31)
            .wrapping_add(keys[0]);
        let t1 = (words[2] ^ rotate_b)
            .rotate_left(rotate_a & 31)
            .wrapping_add(keys[1]);
        let t2 = (words[4] ^ t0).rotate_left(t1 & 31).wrapping_add(keys[2]);
        words = [a, t1, b, t2, t0];
    }

    let offset = words[0]
        .wrapping_mul(words[2])
        .rotate_left(5)
        .wrapping_rem(divisor as u32) as usize;
    words[0] = words[0].wrapping_add(POST_ADD_0);
    words[2] = words[2].wrapping_add(POST_ADD_2);
    (write_words(words), offset)
}

pub(super) fn mix_inverse(input: &[u8; 20]) -> [u8; 20] {
    let mut words = read_words(input);
    words[0] = words[0].wrapping_sub(POST_ADD_0);
    words[2] = words[2].wrapping_sub(POST_ADD_2);

    for keys in ROUND_KEYS.as_chunks::<3>().0.iter().rev() {
        let [a, t1, b, t2, t0] = words;
        let rotate_a = a
            .wrapping_mul(a.wrapping_mul(2).wrapping_add(1))
            .rotate_left(5);
        let rotate_b = b
            .wrapping_mul(b.wrapping_mul(2).wrapping_add(1))
            .rotate_left(5);
        let old_0 = t0.wrapping_sub(keys[0]).rotate_right(rotate_b & 31) ^ rotate_a;
        let old_2 = t1.wrapping_sub(keys[1]).rotate_right(rotate_a & 31) ^ rotate_b;
        let old_4 = t2.wrapping_sub(keys[2]).rotate_right(t1 & 31) ^ t0;
        words = [old_0, a, old_2, b, old_4];
    }

    words[1] = words[1].wrapping_sub(PRE_ADD_1);
    words[3] = words[3].wrapping_sub(PRE_ADD_3);
    write_words(words)
}

fn read_words(bytes: &[u8; 20]) -> [u32; 5] {
    let mut result = [0u32; 5];
    for (word, bytes) in result.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    result
}

fn write_words(words: [u32; 5]) -> [u8; 20] {
    let mut result = [0u8; 20];
    for (word, output) in words.iter().zip(result.as_chunks_mut::<4>().0) {
        output.copy_from_slice(&word.to_be_bytes());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_and_inverse_are_exact_inverses() {
        let input = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
            0xEE, 0xFF, 0x12, 0x34, 0x56, 0x78,
        ];
        let (mixed, offset) = mix_forward(&input, 1004);
        assert!(offset < 1004);
        assert_eq!(mix_inverse(&mixed), input);
    }
}
