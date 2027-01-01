//! Segments that are encrypted with AES-128.

use super::error;
use crate::Result;
use crate::sync::lock;
use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockDecryptMut, KeyIvInit};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;
use url::Url;

/// A key, or the value that encryption starts with (the "IV").
pub(super) type Block = [u8; 16];

/// Decrypts one segment.
pub(super) struct Cipher {
    /// The key of the stream.
    pub(super) key: Block,
    /// Makes sure that no two segments are encrypted alike.
    pub(super) iv: Block,
}

impl Cipher {
    /// Decrypt a whole segment in its place.
    pub(super) fn decrypt(&self, data: &mut Vec<u8>) -> Result<()> {
        let decryptor = cbc::Decryptor::<Aes128>::new(&self.key.into(), &self.iv.into());
        let plain = decryptor.decrypt_padded_mut::<Pkcs7>(data).map_err(|_| error("could not decrypt a segment (wrong key?)"))?;
        let length = plain.len();
        data.truncate(length);
        Ok(())
    }
}

/// The keys of a stream, by their address. Each is loaded once, however many segments need it.
#[derive(Default)]
pub(super) struct Keys(Mutex<HashMap<Url, Arc<OnceCell<Block>>>>);

impl Keys {
    /// The key at `url`. The first caller loads it with `load`, the others wait for it; if
    /// loading fails, the next one tries again.
    pub(super) async fn get<F>(&self, url: &Url, load: impl FnOnce() -> F) -> Result<Block>
    where
        F: Future<Output = Result<Block>>,
    {
        let key = Arc::clone(lock(&self.0).entry(url.clone()).or_default());
        key.get_or_try_init(load).await.copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use aes::cipher::BlockEncryptMut;

    /// The keys are fixed on purpose: about one wrong key in 256 leads to valid padding by chance,
    /// so with random ones this test would fail now and then. They protect nothing.
    #[test]
    fn segments_are_decrypted() {
        let cipher = Cipher { key: [7; 16], iv: 42u128.to_be_bytes() };
        let plain = b"some MPEG-TS bytes that are not block aligned".to_vec();
        let encrypted = cbc::Encryptor::<Aes128>::new(&cipher.key.into(), &cipher.iv.into()).encrypt_padded_vec_mut::<Pkcs7>(&plain);
        let mut data = encrypted.clone();
        cipher.decrypt(&mut data).unwrap();
        assert_eq!(data, plain);
        assert!(Cipher { key: [8; 16], ..cipher }.decrypt(&mut encrypted.clone()).is_err(), "wrong key");
        assert!(cipher.decrypt(&mut encrypted[..20].to_vec()).is_err(), "cut off");
        assert!(cipher.decrypt(&mut Vec::new()).is_err(), "nothing at all");
    }

    #[tokio::test]
    async fn keys_are_loaded_once() {
        let keys = Keys::default();
        let url = Url::parse("https://x.com/key").unwrap();
        let failed = keys.get(&url, || async { Err(Error::HttpStatus(503)) }).await;
        assert!(matches!(failed, Err(Error::HttpStatus(503))));
        assert_eq!(keys.get(&url, || async { Ok([1; 16]) }).await.unwrap(), [1; 16], "tried again after a failure");
        assert_eq!(keys.get(&url, || async { Ok([2; 16]) }).await.unwrap(), [1; 16], "not loaded a second time");
        let other = Url::parse("https://x.com/other").unwrap();
        assert_eq!(keys.get(&other, || async { Ok([2; 16]) }).await.unwrap(), [2; 16]);
    }
}
