use super::error::{Error, Result};

mod ciphers;
mod metadata;
mod project_file;

use ciphers::{Aes128Cipher, BlockCipher, Camellia128, Rc5, Rc6, Twofish128Cipher};
use metadata::{mix_forward, mix_inverse};

pub use project_file::{
    decode_project_file, encode_project_file, inspect_project_file, project_file_block_algorithms,
    reencode_project_file, reencode_project_file_resized, UwinProjectFileInfo,
};

pub const FIXED_IV: [u8; 16] = [
    0x5E, 0x95, 0x7C, 0xE3, 0x2B, 0x79, 0xA1, 0xF9, 0x35, 0x17, 0x8E, 0xDA, 0x6C, 0xDE, 0x1D, 0x2F,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum WireAlgorithm {
    Aes128 = 1,
    Rc6_32_20_16 = 2,
    Twofish128 = 3,
    Camellia128 = 5,
    Rc5_32_12_16 = 6,
}

impl WireAlgorithm {
    pub fn from_wire_id(id: u8) -> Option<Self> {
        match id {
            1 => Some(Self::Aes128),
            2 => Some(Self::Rc6_32_20_16),
            3 => Some(Self::Twofish128),
            5 => Some(Self::Camellia128),
            6 => Some(Self::Rc5_32_12_16),
            _ => None,
        }
    }

    fn cipher(self, key: &[u8; 16]) -> Box<dyn BlockCipher> {
        match self {
            Self::Aes128 => Box::new(Aes128Cipher::new(key)),
            Self::Rc6_32_20_16 => Box::new(Rc6::new(key)),
            Self::Twofish128 => Box::new(Twofish128Cipher::new(key)),
            Self::Camellia128 => Box::new(Camellia128::new(key)),
            Self::Rc5_32_12_16 => Box::new(Rc5::new(key)),
        }
    }
}

/// Supplies the plaintext payload for an SNet frame carrying Type bit `0x80`.
///
/// Implementations may use a vendor-side decoder or implement the AES/RC5/RC6/Twofish/Camellia
/// wrapper entirely in Rust.
pub trait BlackBoxDecoder {
    fn decode(&self, wrapped: &[u8]) -> Result<Vec<u8>>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoBlackBoxDecoder;

impl BlackBoxDecoder for NoBlackBoxDecoder {
    fn decode(&self, _wrapped: &[u8]) -> Result<Vec<u8>> {
        Err(Error::BlackBoxRequired)
    }
}

/// Makes tests and external integrations easy without coupling the parser to a
/// particular decryption implementation.
impl<F> BlackBoxDecoder for F
where
    F: Fn(&[u8]) -> Result<Vec<u8>>,
{
    fn decode(&self, wrapped: &[u8]) -> Result<Vec<u8>> {
        self(wrapped)
    }
}

/// Pure Rust implementation of the BlackBox path used by SNet RDB payloads.
#[derive(Clone, Copy, Debug, Default)]
pub struct PureRustBlackBox;

impl BlackBoxDecoder for PureRustBlackBox {
    fn decode(&self, wrapped: &[u8]) -> Result<Vec<u8>> {
        decode_large(wrapped)
    }
}

pub fn decode_large(wrapped: &[u8]) -> Result<Vec<u8>> {
    let recovered = recover_large(wrapped)?;
    decrypt_body(
        recovered.algorithm,
        &recovered.metadata,
        &recovered.ciphertext,
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveredLarge {
    pub algorithm: WireAlgorithm,
    pub metadata: [u8; 20],
    pub metadata_offset: usize,
    pub ciphertext: Vec<u8>,
}

pub fn recover_large(wrapped: &[u8]) -> Result<RecoveredLarge> {
    let (metadata, metadata_offset, ciphertext) = recover_envelope(wrapped)?;
    let algorithm = WireAlgorithm::from_wire_id(metadata[16]).ok_or_else(|| {
        Error::BlackBox(format!("unsupported wire algorithm ID {}", metadata[16]))
    })?;
    Ok(RecoveredLarge {
        algorithm,
        metadata,
        metadata_offset,
        ciphertext,
    })
}

fn recover_envelope(wrapped: &[u8]) -> Result<([u8; 20], usize, Vec<u8>)> {
    if wrapped.len() < 21 {
        return Err(Error::BlackBox(format!(
            "BlackBox payload needs at least 21 bytes; got {}",
            wrapped.len()
        )));
    }

    let body_len = wrapped.len() - 20;
    let tail: &[u8; 20] = wrapped[wrapped.len() - 20..]
        .try_into()
        .expect("twenty-byte tail");
    let (metadata, metadata_offset) = if wrapped.len() <= 40 {
        (mix_inverse(tail), body_len)
    } else {
        let divisor = wrapped.len() - 40;
        let (mask, metadata_offset) = mix_forward(tail, divisor);
        if metadata_offset + 20 > wrapped.len() {
            return Err(Error::BlackBox(format!(
                "metadata range {}..{} is outside wrapped payload",
                metadata_offset,
                metadata_offset + 20
            )));
        }
        let mut metadata = [0u8; 20];
        for index in 0..20 {
            metadata[index] = wrapped[metadata_offset + index] ^ mask[index];
        }
        (metadata, metadata_offset)
    };
    let mut ciphertext = Vec::with_capacity(body_len);
    ciphertext.extend_from_slice(&wrapped[..metadata_offset]);
    ciphertext.extend_from_slice(&wrapped[metadata_offset + 20..]);
    debug_assert_eq!(ciphertext.len(), body_len);
    Ok((metadata, metadata_offset, ciphertext))
}

/// Deterministic counterpart used for offline differential tests. The caller
/// supplies all 20 metadata bytes; byte 16 is replaced with the algorithm ID.
pub fn encode_large_with_metadata(
    plaintext: &[u8],
    algorithm: WireAlgorithm,
    mut metadata: [u8; 20],
) -> Result<Vec<u8>> {
    if plaintext.is_empty() {
        return Err(Error::BlackBox(
            "BlackBox encoder needs at least one plaintext byte".to_owned(),
        ));
    }
    metadata[16] = algorithm as u8;
    let ciphertext = encrypt_body(algorithm, &metadata, plaintext)?;
    wrap_ciphertext(ciphertext, metadata)
}

fn wrap_ciphertext(ciphertext: Vec<u8>, metadata: [u8; 20]) -> Result<Vec<u8>> {
    if ciphertext.is_empty() {
        return Err(Error::BlackBox("cannot wrap empty ciphertext".into()));
    }
    if ciphertext.len() <= 20 {
        let (mixed, _) = mix_forward(&metadata, 2);
        let mut wrapped = ciphertext;
        wrapped.extend_from_slice(&mixed);
        return Ok(wrapped);
    }
    let tail: &[u8; 20] = ciphertext[ciphertext.len() - 20..]
        .try_into()
        .expect("twenty-byte tail");
    let (mask, metadata_offset) = mix_forward(tail, ciphertext.len() - 20);
    let mut obfuscated = [0u8; 20];
    for index in 0..20 {
        obfuscated[index] = metadata[index] ^ mask[index];
    }

    let mut wrapped = Vec::with_capacity(ciphertext.len() + 20);
    wrapped.extend_from_slice(&ciphertext[..metadata_offset]);
    wrapped.extend_from_slice(&obfuscated);
    wrapped.extend_from_slice(&ciphertext[metadata_offset..]);
    Ok(wrapped)
}

fn encrypt_body(
    algorithm: WireAlgorithm,
    metadata: &[u8; 20],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    crypt_body(algorithm, metadata, plaintext, true)
}

fn decrypt_body(
    algorithm: WireAlgorithm,
    metadata: &[u8; 20],
    ciphertext: &[u8],
) -> Result<Vec<u8>> {
    crypt_body(algorithm, metadata, ciphertext, false)
}

fn crypt_body(
    algorithm: WireAlgorithm,
    metadata: &[u8; 20],
    input: &[u8],
    encrypt: bool,
) -> Result<Vec<u8>> {
    let key: &[u8; 16] = metadata[..16].try_into().expect("sixteen-byte key");
    let cipher = algorithm.cipher(key);
    crypt_with_cipher(
        cipher.as_ref(),
        &FIXED_IV[..cipher.block_size()],
        input,
        encrypt,
    )
}

fn crypt_with_cipher(
    cipher: &dyn BlockCipher,
    iv: &[u8],
    input: &[u8],
    encrypt: bool,
) -> Result<Vec<u8>> {
    let block_size = cipher.block_size();
    if iv.len() < block_size {
        return Err(Error::BlackBox(format!(
            "cipher IV is {} bytes, need {block_size}",
            iv.len()
        )));
    }
    let full_len = input.len() / block_size * block_size;
    let mut output = vec![0u8; input.len()];
    let mut previous = iv[..block_size].to_vec();
    let mut temporary = vec![0u8; block_size];

    for offset in (0..full_len).step_by(block_size) {
        let block = &input[offset..offset + block_size];
        if encrypt {
            for index in 0..block_size {
                temporary[index] = block[index] ^ previous[index];
            }
            cipher.encrypt_block(&temporary, &mut output[offset..offset + block_size]);
            previous.copy_from_slice(&output[offset..offset + block_size]);
        } else {
            cipher.decrypt_block(block, &mut temporary);
            for index in 0..block_size {
                output[offset + index] = temporary[index] ^ previous[index];
            }
            previous.copy_from_slice(block);
        }
    }

    if full_len < input.len() {
        let seed = if full_len == 0 {
            &iv[..block_size]
        } else if encrypt {
            &output[full_len - block_size..full_len]
        } else {
            &input[full_len - block_size..full_len]
        };
        cipher.encrypt_block(seed, &mut temporary);
        for index in 0..input.len() - full_len {
            output[full_len + index] = input[full_len + index] ^ temporary[index];
        }
    }

    Ok(output)
}

#[cfg(test)]
mod pure_tests {
    use super::*;
    use crate::field_fixture;

    fn metadata() -> [u8; 20] {
        [
            0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED,
            0xFE, 0x0F, 0, 0xA5, 0x5A, 0xC3,
        ]
    }

    #[test]
    fn large_wrapper_round_trips_all_wire_algorithms() {
        for algorithm in [
            WireAlgorithm::Aes128,
            WireAlgorithm::Twofish128,
            WireAlgorithm::Rc5_32_12_16,
            WireAlgorithm::Rc6_32_20_16,
            WireAlgorithm::Camellia128,
        ] {
            for length in [1, 7, 16, 20, 41, 47, 63, 73, 1001, 1024] {
                let plaintext: Vec<u8> = (0..length).map(|value| (value * 37) as u8).collect();
                let wrapped =
                    encode_large_with_metadata(&plaintext, algorithm, metadata()).unwrap();
                assert_eq!(wrapped.len(), length + 20);
                assert_eq!(decode_large(&wrapped).unwrap(), plaintext, "{algorithm:?}");
            }
        }
    }

    #[test]
    fn decoder_trait_uses_pure_rust_path() {
        let plaintext = vec![0x5A; 1024];
        let wrapped =
            encode_large_with_metadata(&plaintext, WireAlgorithm::Rc6_32_20_16, metadata())
                .unwrap();
        assert_eq!(PureRustBlackBox.decode(&wrapped).unwrap(), plaintext);
    }

    #[test]
    fn live_aes_and_twofish_match_independent_vendor_plaintext() {
        // Original UDP frames from the 2026-10-20 SNET A capture. Expected
        // plaintext comes from a separate local reference decoder.
        // Includes a 292-byte Twofish body to cover the non-block tail.
        let cases = [
            (WireAlgorithm::Aes128, "snet-live/cipher-alg1-1"),
            (WireAlgorithm::Aes128, "snet-live/cipher-alg1-2"),
            (WireAlgorithm::Twofish128, "snet-live/cipher-alg3-1"),
            (WireAlgorithm::Twofish128, "snet-live/cipher-alg3-2"),
        ];
        for (algorithm, stem) in cases {
            let (Some(frame), Some(expected)) = (
                field_fixture(&format!("{stem}-frame.bin")),
                field_fixture(&format!("{stem}-plain.bin")),
            ) else {
                continue;
            };
            let wrapped = &frame[24..frame.len() - 8];
            let recovered = recover_large(wrapped).unwrap();
            assert_eq!(recovered.algorithm, algorithm);
            assert_eq!(decode_large(wrapped).unwrap(), expected, "{algorithm:?}");
            assert_eq!(
                encode_large_with_metadata(&expected, algorithm, recovered.metadata).unwrap(),
                wrapped,
                "vendor ciphertext re-encoding {algorithm:?}"
            );
        }
    }

    #[test]
    fn unknown_wire_algorithms_remain_rejected() {
        for id in [0, 4, 7, 255] {
            assert_eq!(WireAlgorithm::from_wire_id(id), None);
        }
    }
}

#[cfg(all(feature = "vendor-blackbox", windows, target_pointer_width = "32"))]
mod vendor {
    use super::*;
    use std::ffi::{c_char, c_void, CString};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    type Hmodule = *mut c_void;
    type OutBoxFn = unsafe extern "C" fn(*const c_void, *mut c_void, u32) -> u32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(path: *const u16) -> Hmodule;
        fn GetProcAddress(module: Hmodule, name: *const c_char) -> *mut c_void;
        fn FreeLibrary(module: Hmodule) -> i32;
    }

    pub struct VendorBlackBox {
        module: Hmodule,
        out_box: OutBoxFn,
    }

    impl VendorBlackBox {
        pub fn load(path: impl AsRef<Path>) -> Result<Self> {
            let mut wide: Vec<u16> = path.as_ref().as_os_str().encode_wide().collect();
            wide.push(0);
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if module.is_null() {
                return Err(Error::BlackBox(format!(
                    "could not load {}",
                    path.as_ref().display()
                )));
            }

            let symbol = CString::new("?BLACKBOX_OutBox@@YAIPBXPAXI@Z").unwrap();
            let address = unsafe { GetProcAddress(module, symbol.as_ptr()) };
            if address.is_null() {
                unsafe { FreeLibrary(module) };
                return Err(Error::BlackBox(
                    "BLACKBOX_OutBox export was not found".to_owned(),
                ));
            }

            let out_box = unsafe { std::mem::transmute::<*mut c_void, OutBoxFn>(address) };
            Ok(Self { module, out_box })
        }
    }

    impl BlackBoxDecoder for VendorBlackBox {
        fn decode(&self, wrapped: &[u8]) -> Result<Vec<u8>> {
            if wrapped.len() < 21 || wrapped.len() > u32::MAX as usize {
                return Err(Error::BlackBox(format!(
                    "invalid wrapped length {}",
                    wrapped.len()
                )));
            }
            let mut output = vec![0u8; wrapped.len()];
            let length = unsafe {
                (self.out_box)(
                    wrapped.as_ptr().cast(),
                    output.as_mut_ptr().cast(),
                    wrapped.len() as u32,
                )
            } as usize;
            if length == 0 || length > output.len() {
                return Err(Error::BlackBox(format!(
                    "BLACKBOX_OutBox returned {length}"
                )));
            }
            output.truncate(length);
            Ok(output)
        }
    }

    impl Drop for VendorBlackBox {
        fn drop(&mut self) {
            unsafe { FreeLibrary(self.module) };
        }
    }
}

#[cfg(all(feature = "vendor-blackbox", windows, target_pointer_width = "32"))]
pub use vendor::VendorBlackBox;
