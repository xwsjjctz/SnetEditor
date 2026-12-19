use super::{
    ciphers::Aes128Cipher, crypt_with_cipher, decrypt_body, recover_envelope, Error, Result,
    WireAlgorithm, FIXED_IV,
};

const V1_HEADER_LEN: usize = 16;
const V2_HEADER_LEN: usize = 26;
const PLAINTEXT_BLOCK_LEN: usize = 4096;
const WRAPPED_BLOCK_LEN: usize = PLAINTEXT_BLOCK_LEN + 20;
const FILE_ALGORITHM_AES128: u8 = 1;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UwinProjectFileInfo {
    pub version: u8,
    pub full_blocks: u32,
    pub tail_wrapped_bytes: u32,
    pub wrapped_bytes: usize,
    pub plaintext_bytes: usize,
    pub header_bytes: usize,
    pub header_random: Option<[u8; 16]>,
}

pub fn inspect_project_file(input: &[u8]) -> Result<UwinProjectFileInfo> {
    if input.len() < V1_HEADER_LEN {
        return Err(Error::BlackBox(format!(
            "UWin project file header is truncated: got {} bytes, need at least {V1_HEADER_LEN}",
            input.len()
        )));
    }
    let (version, header_bytes, full_blocks, tail_wrapped_bytes, header_random) =
        if input.starts_with(b"CRPTUWN1") {
            (
                1,
                V1_HEADER_LEN,
                read_u32_le(input, 8),
                read_u32_le(input, 12),
                None,
            )
        } else if input[0] == 0x43 && input[1] == 0x02 {
            if input.len() < V2_HEADER_LEN {
                return Err(Error::BlackBox(format!(
                    "UWin v2 project file header is truncated: got {} bytes, need {V2_HEADER_LEN}",
                    input.len()
                )));
            }
            let mut random = [0u8; 16];
            random.copy_from_slice(&input[10..V2_HEADER_LEN]);
            (
                2,
                V2_HEADER_LEN,
                read_u32_le(input, 2),
                read_u32_le(input, 6),
                Some(random),
            )
        } else {
            let signature = input[..8]
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            return Err(Error::BlackBox(format!(
                "unsupported UWin project file signature {signature}"
            )));
        };
    let tail_len = usize::try_from(tail_wrapped_bytes)
        .map_err(|_| Error::BlackBox("tail length does not fit this platform".to_owned()))?;
    if tail_len != 0 && !(21..WRAPPED_BLOCK_LEN).contains(&tail_len) {
        return Err(Error::BlackBox(format!(
            "invalid UWin tail block length {tail_len}; expected 0 or 21..{}",
            WRAPPED_BLOCK_LEN - 1
        )));
    }

    let full_wrapped_len = usize::try_from(full_blocks)
        .ok()
        .and_then(|count| count.checked_mul(WRAPPED_BLOCK_LEN))
        .ok_or_else(|| Error::BlackBox("UWin project file length overflows".to_owned()))?;
    let expected_len = header_bytes
        .checked_add(full_wrapped_len)
        .and_then(|length| length.checked_add(tail_len))
        .ok_or_else(|| Error::BlackBox("UWin project file length overflows".to_owned()))?;
    if input.len() != expected_len {
        return Err(Error::BlackBox(format!(
            "UWin project file length mismatch: header declares {expected_len} bytes, got {}",
            input.len()
        )));
    }

    let plaintext_bytes = usize::try_from(full_blocks)
        .ok()
        .and_then(|count| count.checked_mul(PLAINTEXT_BLOCK_LEN))
        .and_then(|length| length.checked_add(tail_len.saturating_sub(20)))
        .ok_or_else(|| Error::BlackBox("UWin plaintext length overflows".to_owned()))?;
    Ok(UwinProjectFileInfo {
        version,
        full_blocks,
        tail_wrapped_bytes,
        wrapped_bytes: input.len(),
        plaintext_bytes,
        header_bytes,
        header_random,
    })
}

pub fn decode_project_file(input: &[u8]) -> Result<Vec<u8>> {
    let info = inspect_project_file(input)?;
    let mut plaintext = Vec::with_capacity(info.plaintext_bytes);
    let mut offset = info.header_bytes;

    for _ in 0..info.full_blocks {
        let end = offset + WRAPPED_BLOCK_LEN;
        plaintext.extend_from_slice(&decode_project_block(&input[offset..end])?);
        offset = end;
    }

    if info.tail_wrapped_bytes != 0 {
        plaintext.extend_from_slice(&decode_project_block(&input[offset..])?);
    }
    debug_assert_eq!(plaintext.len(), info.plaintext_bytes);
    Ok(plaintext)
}

fn decode_project_block(wrapped: &[u8]) -> Result<Vec<u8>> {
    let (metadata, _, ciphertext) = recover_envelope(wrapped)?;
    let algorithm = metadata[16];
    let key: &[u8; 16] = metadata[..16]
        .try_into()
        .expect("sixteen-byte project-file key");
    if algorithm == FILE_ALGORITHM_AES128 {
        return crypt_with_cipher(&Aes128Cipher::new(key), &FIXED_IV, &ciphertext, false);
    }
    let algorithm = WireAlgorithm::from_wire_id(algorithm).ok_or_else(|| {
        Error::BlackBox(format!(
            "unsupported UWin project-file algorithm ID {algorithm}"
        ))
    })?;
    decrypt_body(algorithm, &metadata, &ciphertext)
}

/// Repack a same-size edit, retaining the vendor header and per-block algorithms.
/// Unchanged blocks are retained byte for byte. Length-changing edits are rejected.
pub fn reencode_project_file(template: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let info = inspect_project_file(template)?;
    if plaintext.len() != info.plaintext_bytes {
        return Err(Error::InvalidArgument(
            "project-file edit must preserve plaintext length".into(),
        ));
    }
    let mut output = template[..info.header_bytes].to_vec();
    let mut input_offset = info.header_bytes;
    for chunk in plaintext.chunks(PLAINTEXT_BLOCK_LEN) {
        let end = input_offset + chunk.len() + 20;
        let original = &template[input_offset..end];
        if decode_project_block(original)? == chunk {
            output.extend_from_slice(original);
        } else {
            output.extend_from_slice(&encode_project_block(original, chunk)?);
        }
        input_offset = end;
    }
    if decode_project_file(&output)? != plaintext {
        return Err(Error::BlackBox(
            "project-file round-trip verification failed".into(),
        ));
    }
    Ok(output)
}

/// Repack an edit that may change the plaintext length.
///
/// Meant for the text containers (`.pic`, `PicGroup.cfg`, `CtrlPrjSrc.iec`), where an edit
/// rarely keeps the byte count. Fixed-record files (`rdb/*.db`) must keep using
/// [`reencode_project_file`], whose length check is a safety net there.
///
/// Every wrapped block is self-contained (its key and algorithm travel in its own envelope),
/// so the plaintext is simply re-chunked at 4096 bytes and the two block counters in the
/// header are rewritten. Block `i` reuses the key/algorithm of template block `i`; blocks
/// beyond the template reuse those of its last block. Blocks whose plaintext and length are
/// unchanged are retained byte for byte. The header random bytes are kept (the 1.07a reader
/// does not use them).
pub fn reencode_project_file_resized(template: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let info = inspect_project_file(template)?;
    if plaintext.len() == info.plaintext_bytes {
        return reencode_project_file(template, plaintext);
    }
    if plaintext.is_empty() {
        return Err(Error::InvalidArgument(
            "project-file edit must not be empty".into(),
        ));
    }

    let mut template_blocks = Vec::new();
    let mut offset = info.header_bytes;
    for _ in 0..info.full_blocks {
        template_blocks.push(&template[offset..offset + WRAPPED_BLOCK_LEN]);
        offset += WRAPPED_BLOCK_LEN;
    }
    if info.tail_wrapped_bytes != 0 {
        template_blocks.push(&template[offset..]);
    }
    let last_block = *template_blocks
        .last()
        .ok_or_else(|| Error::InvalidArgument("template has no block to take a key from".into()))?;

    let full_blocks = u32::try_from(plaintext.len() / PLAINTEXT_BLOCK_LEN)
        .map_err(|_| Error::InvalidArgument("project-file edit is too large".into()))?;
    let tail_plain = plaintext.len() % PLAINTEXT_BLOCK_LEN;
    let tail_wrapped = if tail_plain == 0 {
        0
    } else {
        tail_plain as u32 + 20
    };
    let mut output = template[..info.header_bytes].to_vec();
    let counters = if info.version == 1 { 8 } else { 2 };
    output[counters..counters + 4].copy_from_slice(&full_blocks.to_le_bytes());
    output[counters + 4..counters + 8].copy_from_slice(&tail_wrapped.to_le_bytes());

    for (index, chunk) in plaintext.chunks(PLAINTEXT_BLOCK_LEN).enumerate() {
        let original = template_blocks.get(index).copied().unwrap_or(last_block);
        if original.len() == chunk.len() + 20 && decode_project_block(original)? == chunk {
            output.extend_from_slice(original);
        } else {
            output.extend_from_slice(&encode_project_block(original, chunk)?);
        }
    }
    if decode_project_file(&output)? != plaintext {
        return Err(Error::BlackBox(
            "project-file round-trip verification failed".into(),
        ));
    }
    Ok(output)
}

/// Build a complete v2 (`43 02`) container from scratch, with no template file to borrow keys from.
///
/// For files UWin has never written in this project (new project, new station). Each wrapped
/// block is keyed by the first 16 bytes of the 20-byte metadata `metadata_for_block(index)`
/// returns, and byte 16 of it picks the wire algorithm (1 AES-128, 2 RC6, 3 Twofish, 5 Camellia,
/// 6 RC5; the vendor chooses one per block at random, so mixed files are normal). Anything else
/// becomes AES-128. `header_random` fills header bytes 10..26, which the 1.07a reader does not
/// use. Callers supply the randomness so the result stays reproducible in tests.
pub fn encode_project_file(
    plaintext: &[u8],
    header_random: [u8; 16],
    mut metadata_for_block: impl FnMut(usize) -> [u8; 20],
) -> Result<Vec<u8>> {
    if plaintext.is_empty() {
        return Err(Error::InvalidArgument(
            "project file must not be empty".into(),
        ));
    }
    let full_blocks = u32::try_from(plaintext.len() / PLAINTEXT_BLOCK_LEN)
        .map_err(|_| Error::InvalidArgument("project file is too large".into()))?;
    let tail = plaintext.len() % PLAINTEXT_BLOCK_LEN;
    let tail_wrapped = if tail == 0 { 0 } else { tail as u32 + 20 };
    let mut output = vec![0u8; V2_HEADER_LEN];
    output[..2].copy_from_slice(&[0x43, 0x02]);
    output[2..6].copy_from_slice(&full_blocks.to_le_bytes());
    output[6..10].copy_from_slice(&tail_wrapped.to_le_bytes());
    output[10..V2_HEADER_LEN].copy_from_slice(&header_random);
    for (index, chunk) in plaintext.chunks(PLAINTEXT_BLOCK_LEN).enumerate() {
        let mut metadata = metadata_for_block(index);
        if !matches!(metadata[16], 1 | 2 | 3 | 5 | 6) {
            metadata[16] = FILE_ALGORITHM_AES128;
        }
        output.extend(encode_project_block_with(&metadata, chunk)?);
    }
    if decode_project_file(&output)? != plaintext {
        return Err(Error::BlackBox(
            "project-file round-trip verification failed".into(),
        ));
    }
    Ok(output)
}

/// The wire algorithm ID of every wrapped block of a container, in order (1 = AES-128).
/// Diagnostic only: shows which ciphers the vendor chose for a given file.
pub fn project_file_block_algorithms(input: &[u8]) -> Result<Vec<u8>> {
    let info = inspect_project_file(input)?;
    let mut algorithms = Vec::new();
    let mut offset = info.header_bytes;
    for _ in 0..info.full_blocks {
        let (metadata, _, _) = recover_envelope(&input[offset..offset + WRAPPED_BLOCK_LEN])?;
        algorithms.push(metadata[16]);
        offset += WRAPPED_BLOCK_LEN;
    }
    if info.tail_wrapped_bytes != 0 {
        let (metadata, _, _) = recover_envelope(&input[offset..])?;
        algorithms.push(metadata[16]);
    }
    Ok(algorithms)
}

/// Encrypt and wrap one plaintext block with the key and algorithm of `key_source`.
fn encode_project_block(key_source: &[u8], chunk: &[u8]) -> Result<Vec<u8>> {
    let (metadata, _, _) = recover_envelope(key_source)?;
    encode_project_block_with(&metadata, chunk)
}

/// Encrypt and wrap one plaintext block with the key and algorithm named by `metadata`.
fn encode_project_block_with(metadata: &[u8; 20], chunk: &[u8]) -> Result<Vec<u8>> {
    let metadata = *metadata;
    let key: &[u8; 16] = metadata[..16].try_into().expect("key");
    let ciphertext = if metadata[16] == FILE_ALGORITHM_AES128 {
        crypt_with_cipher(&Aes128Cipher::new(key), &FIXED_IV, chunk, true)?
    } else {
        let algorithm = WireAlgorithm::from_wire_id(metadata[16])
            .ok_or_else(|| Error::BlackBox("unsupported project cipher".into()))?;
        super::encrypt_body(algorithm, &metadata, chunk)?
    };
    super::wrap_ciphertext(ciphertext, metadata)
}

fn read_u32_le(input: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(input[offset..offset + 4].try_into().expect("u32 field"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blackbox::encode_large_with_metadata;

    // This fixture exercises the short file layout and round trip. It cannot
    // establish compatibility with a file produced by another implementation.
    const TEST_CONTENT: [u8; 72] = [0x35; 72];

    fn short_file() -> Vec<u8> {
        crate::project_files::new_container(
            &TEST_CONTENT,
            &mut crate::project_files::SeededRandom(7),
        )
        .unwrap()
    }

    #[test]
    fn short_synthetic_file_has_consistent_lengths() {
        let file = short_file();
        assert_eq!(file.len(), 118);
        let info = inspect_project_file(&file).unwrap();
        assert_eq!(info.full_blocks, 0);
        assert_eq!(info.tail_wrapped_bytes, 92);
        assert_eq!(info.plaintext_bytes, TEST_CONTENT.len());
        assert_eq!(decode_project_file(&file).unwrap(), TEST_CONTENT);
    }

    #[test]
    #[ignore = "requires a private project file and an independently verified reference"]
    fn compares_private_project_file_with_reference() {
        let load = |name| {
            let path = std::env::var_os(name).expect("set both private fixture paths");
            std::fs::read(path).expect("cannot read private fixture")
        };
        let file = load("SNET_TEST_PROJECT_FILE");
        let expected = load("SNET_TEST_PROJECT_REFERENCE");
        // Do not print the sample or its contents on failure.
        assert!(!expected.is_empty());
        assert!(decode_project_file(&file).unwrap() == expected);
    }

    #[test]
    fn reencodes_aes_file_and_retains_template_header() {
        for len in [1usize, 20, 72, 4096, 4113] {
            let mut plain = vec![3; len];
            let mut metadata = [9; 20];
            metadata[16] = FILE_ALGORITHM_AES128;
            let key: &[u8; 16] = metadata[..16].try_into().unwrap();
            let mut template = vec![0; V2_HEADER_LEN];
            template[..2].copy_from_slice(&[0x43, 2]);
            template[2..6].copy_from_slice(&((len / 4096) as u32).to_le_bytes());
            template[6..10].copy_from_slice(
                &(if len % 4096 == 0 { 0 } else { len % 4096 + 20 } as u32).to_le_bytes(),
            );
            for chunk in plain.chunks(4096) {
                let cipher =
                    crypt_with_cipher(&Aes128Cipher::new(key), &FIXED_IV, chunk, true).unwrap();
                template.extend(super::super::wrap_ciphertext(cipher, metadata).unwrap());
            }
            assert_eq!(reencode_project_file(&template, &plain).unwrap(), template);
            plain[len - 1] = 55;
            let output = reencode_project_file(&template, &plain).unwrap();
            assert_eq!(&output[..26], &template[..26]);
            assert_eq!(decode_project_file(&output).unwrap(), plain);
        }
    }

    fn aes_template(plain: &[u8], metadata: [u8; 20]) -> Vec<u8> {
        let key: &[u8; 16] = metadata[..16].try_into().unwrap();
        let mut template = vec![0; V2_HEADER_LEN];
        template[..2].copy_from_slice(&[0x43, 2]);
        template[2..6].copy_from_slice(&((plain.len() / 4096) as u32).to_le_bytes());
        let tail = plain.len() % 4096;
        template[6..10]
            .copy_from_slice(&(if tail == 0 { 0 } else { tail + 20 } as u32).to_le_bytes());
        template[10..26].copy_from_slice(&[0xA5; 16]);
        for chunk in plain.chunks(4096) {
            let cipher =
                crypt_with_cipher(&Aes128Cipher::new(key), &FIXED_IV, chunk, true).unwrap();
            template.extend(super::super::wrap_ciphertext(cipher, metadata).unwrap());
        }
        template
    }

    #[test]
    fn resized_reencode_rechunks_and_rewrites_the_block_counters() {
        let mut metadata = [9; 20];
        metadata[16] = FILE_ALGORITHM_AES128;
        let original: Vec<u8> = (0..9000usize).map(|i| (i % 251) as u8).collect();
        let template = aes_template(&original, metadata);

        // same length: identical to the strict encoder
        assert_eq!(
            reencode_project_file_resized(&template, &original).unwrap(),
            template
        );
        // the strict encoder still refuses a length change
        assert!(reencode_project_file(&template, &original[..8999]).is_err());

        // grow / shrink across block boundaries, land on an exact multiple, drop to one byte
        for len in [9001usize, 12288, 12289, 16500, 8192, 4096, 4000, 21, 1] {
            let mut edited: Vec<u8> = original.iter().copied().cycle().take(len).collect();
            let last = edited.len() - 1;
            edited[last] ^= 0x5A;
            let output = reencode_project_file_resized(&template, &edited).unwrap();
            let info = inspect_project_file(&output).unwrap();
            assert_eq!(info.plaintext_bytes, len);
            assert_eq!(info.full_blocks as usize, len / 4096);
            assert_eq!(decode_project_file(&output).unwrap(), edited);
            // signature and header random bytes are retained
            assert_eq!(&output[..2], &template[..2]);
            assert_eq!(&output[10..26], &template[10..26]);
        }

        // an insertion in the last block leaves the untouched leading blocks byte-identical
        let mut appended = original.clone();
        appended.extend_from_slice(b"tail growth");
        let output = reencode_project_file_resized(&template, &appended).unwrap();
        assert_eq!(&output[26..26 + 2 * 4116], &template[26..26 + 2 * 4116]);

        assert!(reencode_project_file_resized(&template, &[]).is_err());
    }

    #[test]
    fn rejects_truncated_and_inconsistent_files() {
        assert!(inspect_project_file(&short_file()[..25]).is_err());
        let mut inconsistent = short_file();
        inconsistent[6..10].copy_from_slice(&91u32.to_le_bytes());
        assert!(inspect_project_file(&inconsistent).is_err());
    }

    #[test]
    fn rejects_wrong_signature() {
        let mut invalid = short_file();
        invalid[0] = 0;
        assert!(inspect_project_file(&invalid).is_err());
    }

    #[test]
    fn decodes_complete_4096_byte_block() {
        let plaintext: Vec<u8> = (0..PLAINTEXT_BLOCK_LEN)
            .map(|index| (index.wrapping_mul(37) & 0xFF) as u8)
            .collect();
        let mut metadata = [0u8; 20];
        metadata[..16].copy_from_slice(b"project-test-key");
        let wrapped =
            encode_large_with_metadata(&plaintext, WireAlgorithm::Camellia128, metadata).unwrap();
        assert_eq!(wrapped.len(), WRAPPED_BLOCK_LEN);

        let mut file = vec![0u8; V2_HEADER_LEN];
        file[0] = 0x43;
        file[1] = 0x02;
        file[2..6].copy_from_slice(&1u32.to_le_bytes());
        file.extend_from_slice(&wrapped);
        assert_eq!(decode_project_file(&file).unwrap(), plaintext);
    }

    #[test]
    fn decodes_v1_header_with_the_same_wrapped_blocks() {
        let mut file = b"CRPTUWN1".to_vec();
        file.extend_from_slice(&0u32.to_le_bytes());
        file.extend_from_slice(&92u32.to_le_bytes());
        file.extend_from_slice(&short_file()[V2_HEADER_LEN..]);

        let info = inspect_project_file(&file).unwrap();
        assert_eq!(info.version, 1);
        assert_eq!(info.header_bytes, V1_HEADER_LEN);
        assert_eq!(info.header_random, None);
        assert_eq!(decode_project_file(&file).unwrap(), TEST_CONTENT);
    }
}
