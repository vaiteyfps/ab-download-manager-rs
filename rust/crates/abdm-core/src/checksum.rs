//! Checksums of files.

use crate::{Error, Result, files};
use sha2::{Digest, Sha256, Sha512};
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;
use std::str::FromStr;

/// Files are read in pieces of this size.
const READ_BUFFER: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Algorithm {
    Sha256,
    Sha512,
}

/// A checksum the user gave: `sha256:<hex>` or `sha512:<hex>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checksum {
    algorithm: Algorithm,
    hex: String,
}

impl FromStr for Checksum {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let bad = || Error::BadChecksum(text.to_owned());
        let (name, hex) = text.trim().split_once(':').ok_or_else(bad)?;
        let (algorithm, length) = match name.trim().to_ascii_lowercase().as_str() {
            "sha256" | "sha-256" => (Algorithm::Sha256, 64),
            "sha512" | "sha-512" => (Algorithm::Sha512, 128),
            _ => return Err(bad()),
        };
        let hex = hex.trim().to_ascii_lowercase();
        if hex.len() != length || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        Ok(Self { algorithm, hex })
    }
}

impl Checksum {
    /// Fails if `file` is not the one this checksum belongs to.
    pub(crate) async fn verify(self, file: &Path) -> Result<()> {
        let path = file.to_path_buf();
        let got = files::blocking(move || match self.algorithm {
            Algorithm::Sha256 => hash_file::<Sha256>(&path),
            Algorithm::Sha512 => hash_file::<Sha512>(&path),
        })
        .await?;
        if got == self.hex { Ok(()) } else { Err(Error::ChecksumMismatch { expected: self.hex, got }) }
    }
}

/// The SHA-256 of a file, in lower-case hex. Reads the whole file on this thread.
pub(crate) fn sha256(file: &Path) -> io::Result<String> {
    hash_file::<Sha256>(file)
}

fn hash_file<D: Digest + io::Write>(path: &Path) -> io::Result<String> {
    let mut hasher = D::new();
    io::copy(&mut BufReader::with_capacity(READ_BUFFER, File::open(path)?), &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert!(format!("sha256:{}", "a".repeat(64)).parse::<Checksum>().is_ok());
        assert!(format!("SHA-512:{}", "B".repeat(128)).parse::<Checksum>().is_ok());
        assert!("md5:abc".parse::<Checksum>().is_err());
        assert!(format!("sha256:{}", "z".repeat(64)).parse::<Checksum>().is_err());
    }

    #[tokio::test]
    async fn files_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("abc.txt");
        std::fs::write(&file, b"abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256(&file).unwrap(), abc);
        let right: Checksum = format!("sha256:{}", abc.to_uppercase()).parse().unwrap();
        right.verify(&file).await.unwrap();
        let wrong: Checksum = format!("sha256:{}", "0".repeat(64)).parse().unwrap();
        assert!(matches!(wrong.verify(&file).await, Err(Error::ChecksumMismatch { got, .. }) if got == abc));
    }
}
