use aes::{Aes128, Aes192, Aes256};
use cipher::{BlockDecrypt, KeyInit, KeyIvInit, StreamCipher, StreamCipherSeek};
use zeroize::{Zeroize, ZeroizeOnDrop};

#[derive(Clone, ZeroizeOnDrop)]
enum CtrKey {
    Aes128([u8; 16]),
    Aes192([u8; 24]),
    Aes256([u8; 32]),
}

/// Hardware-accelerated AES-CTR stream cipher with random-access byte offset seeking
/// and automatic key zeroization on drop.
#[derive(Clone, ZeroizeOnDrop)]
pub struct AesCtrState {
    key: CtrKey,
    iv: [u8; 16],
}

impl AesCtrState {
    pub fn new(key: &[u8], iv: &[u8]) -> Result<Self, String> {
        let ctr_key = match key.len() {
            16 => CtrKey::Aes128(key.try_into().unwrap()),
            24 => CtrKey::Aes192(key.try_into().unwrap()),
            32 => CtrKey::Aes256(key.try_into().unwrap()),
            n => return Err(format!("Invalid AES-CTR key length {n} (expected 16, 24, or 32)")),
        };
        if iv.len() != 16 {
            return Err(format!("Invalid AES-CTR IV length {} (expected 16)", iv.len()));
        }
        Ok(Self {
            key: ctr_key,
            iv: iv.try_into().unwrap(),
        })
    }

    /// XOR keystream at stream byte offset `pos` directly onto `data`.
    pub fn apply_at(&self, pos: u64, data: &mut [u8]) {
        if data.is_empty() {
            return;
        }
        match &self.key {
            CtrKey::Aes128(k) => {
                let mut cipher = ctr::Ctr128BE::<Aes128>::new(k.into(), (&self.iv).into());
                cipher.seek(pos);
                cipher.apply_keystream(data);
            }
            CtrKey::Aes192(k) => {
                let mut cipher = ctr::Ctr128BE::<Aes192>::new(k.into(), (&self.iv).into());
                cipher.seek(pos);
                cipher.apply_keystream(data);
            }
            CtrKey::Aes256(k) => {
                let mut cipher = ctr::Ctr128BE::<Aes256>::new(k.into(), (&self.iv).into());
                cipher.seek(pos);
                cipher.apply_keystream(data);
            }
        }
    }
}

/// Hardware-accelerated AES-128-CBC decryptor carrying mutable chaining IV and
/// zeroizing key/IV material on drop.
pub struct Aes128CbcState {
    cipher: Aes128,
    key_backup: [u8; 16],
    iv: [u8; 16],
}

impl Drop for Aes128CbcState {
    fn drop(&mut self) {
        self.key_backup.zeroize();
        self.iv.zeroize();
    }
}

impl Aes128CbcState {
    pub fn new(key: &[u8], iv: &[u8]) -> Result<Self, String> {
        if key.len() != 16 {
            return Err(format!("Invalid AES-CBC key length {} (expected 16)", key.len()));
        }
        if iv.len() != 16 {
            return Err(format!("Invalid AES-CBC IV length {} (expected 16)", iv.len()));
        }
        let mut kb = [0u8; 16];
        kb.copy_from_slice(key);
        Ok(Self {
            cipher: Aes128::new_from_slice(key).map_err(|e| format!("AES init failed: {e}"))?,
            key_backup: kb,
            iv: iv.try_into().unwrap(),
        })
    }

    /// Decrypts whole 16-byte blocks in-place using AES-128-CBC and updates internal IV.
    /// `buf.len()` must be a multiple of 16.
    pub fn decrypt_blocks_in_place(&mut self, buf: &mut [u8]) -> Result<(), String> {
        if buf.len() % 16 != 0 {
            return Err(format!(
                "AES-CBC buffer length {} is not a multiple of 16",
                buf.len()
            ));
        }
        for chunk in buf.chunks_exact_mut(16) {
            let mut next_iv = [0u8; 16];
            next_iv.copy_from_slice(chunk);

            let block = aes::Block::from_mut_slice(chunk);
            self.cipher.decrypt_block(block);

            for i in 0..16 {
                chunk[i] ^= self.iv[i];
            }
            self.iv = next_iv;
        }
        Ok(())
    }

    /// Returns validated unpadded byte length for a final decrypted block slice,
    /// checking that the PKCS#7 padding byte is in `1..=16` and fits within `block.len()`.
    pub fn validate_pkcs7_unpad(plain_block: &[u8]) -> Option<usize> {
        if plain_block.len() < 16 {
            return None;
        }
        let pad = *plain_block.last()? as usize;
        if pad < 1 || pad > 16 || pad > plain_block.len() {
            return None;
        }
        Some(plain_block.len() - pad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher::BlockEncrypt;

    #[test]
    fn aes_ctr_unaligned_seek_and_256() {
        let key = [0x42u8; 32];
        let iv = [
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xfe,
        ];
        let st = AesCtrState::new(&key, &iv).unwrap();
        let plain = b"Hello world from Rust AES-CTR across block wraparound boundary!!";
        let mut full = plain.to_vec();
        st.apply_at(0, &mut full);

        // Decrypt in arbitrary slices starting at odd offsets
        let mut dec = vec![0u8; plain.len()];
        dec.copy_from_slice(&full);
        st.apply_at(0, &mut dec[..7]);
        st.apply_at(7, &mut dec[7..19]);
        st.apply_at(19, &mut dec[19..]);
        assert_eq!(&dec, plain);
    }

    #[test]
    fn aes_cbc_roundtrip_and_unpad() {
        let key = [0x11u8; 16];
        let iv = [0x22u8; 16];
        let msg = b"1234567890abcdefHello";
        let pad = 16 - (msg.len() % 16);
        let mut ct = msg.to_vec();
        ct.resize(msg.len() + pad, pad as u8);

        let enc = Aes128::new_from_slice(&key).unwrap();
        let mut prev = iv;
        for chunk in ct.chunks_exact_mut(16) {
            for i in 0..16 {
                chunk[i] ^= prev[i];
            }
            enc.encrypt_block(aes::Block::from_mut_slice(chunk));
            prev.copy_from_slice(chunk);
        }

        let mut cbc = Aes128CbcState::new(&key, &iv).unwrap();
        cbc.decrypt_blocks_in_place(&mut ct).unwrap();
        let unpadded = Aes128CbcState::validate_pkcs7_unpad(&ct).unwrap();
        assert_eq!(&ct[..unpadded], msg);
    }
}
