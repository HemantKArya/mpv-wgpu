use crate::error::NetError;
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit, StreamCipher, StreamCipherSeek};

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;
type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;

/// Decrypt an HLS AES-128-CBC segment with PKCS#7 unpadding.
pub fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>, NetError> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err(NetError::Crypto(format!(
            "AES-128-CBC input length ({}) must be a positive multiple of 16",
            ciphertext.len()
        )));
    }
    let mut buf = ciphertext.to_vec();
    let pt = Aes128CbcDec::new(key.into(), iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| NetError::Crypto("invalid PKCS#7 padding in AES-128-CBC payload".into()))?;
    Ok(pt.to_vec())
}

/// Derive default HLS media-sequence IV (big-endian 128-bit sequence number).
pub fn hls_sequence_iv(media_sequence: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..16].copy_from_slice(&media_sequence.to_be_bytes());
    iv
}

/// Apply AES-128-CTR in place starting at an arbitrary byte offset (for DASH CENC).
pub fn aes128_ctr_apply_in_place(
    key: &[u8; 16],
    iv: &[u8; 16],
    byte_offset: u64,
    data: &mut [u8],
) -> Result<(), NetError> {
    let mut cipher = Aes128Ctr::new(key.into(), iv.into());
    cipher
        .try_seek(byte_offset)
        .map_err(|_| NetError::Crypto("AES-CTR seek overflow".into()))?;
    cipher.apply_keystream(data);
    Ok(())
}
