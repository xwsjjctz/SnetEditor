//! CRC-32/ISO-HDLC as used by the UWin SNet envelope.

const POLYNOMIAL_REVERSED: u32 = 0xEDB8_8320;

pub fn ieee(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (POLYNOMIAL_REVERSED & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::ieee;

    #[test]
    fn standard_check_value() {
        assert_eq!(ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn empty_buffer() {
        assert_eq!(ieee(&[]), 0);
    }
}
