//! Just enough OpenPGP (RFC 4880 / RFC 9580, version 4 packets) to check yt-dlp's detached
//! release signature against its pinned RSA signing key. Anything unusual is refused: other
//! key or signature versions, other algorithms, other signature types, unknown critical
//! subpackets, expired signatures and trailing data.

use rsa::sha2::{Digest, Sha256, Sha384, Sha512};
use rsa::{BoxedUint, Pkcs1v15Sign};

/// An RSA public key read from a version 4 OpenPGP public key packet.
pub(super) struct RsaKey {
    n: Vec<u8>,
    e: Vec<u8>,
    /// Version 4 fingerprint (SHA-1 of the key packet).
    pub fingerprint: [u8; 20],
}

impl RsaKey {
    pub fn fingerprint_hex(&self) -> String {
        self.fingerprint.iter().map(|b| format!("{b:02X}")).collect()
    }
    fn key_id(&self) -> &[u8] {
        &self.fingerprint[12..]
    }
}

type R<T> = std::result::Result<T, String>;

/// Decode ASCII armor (headers and the CRC line are skipped; the signature check covers integrity).
fn dearmor(text: &str) -> R<Vec<u8>> {
    use base64::Engine;
    let mut lines = text.lines().map(str::trim);
    lines.by_ref().find(|l| l.starts_with("-----BEGIN PGP ")).ok_or("no OpenPGP armor")?;
    let mut b64 = String::new();
    let mut headers = true;
    for l in lines {
        if l.starts_with("-----END PGP ") {
            return base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()).map_err(|e| format!("bad armor: {e}"));
        }
        if headers {
            if l.is_empty() {
                headers = false;
                continue;
            }
            if l.contains(": ") {
                continue;
            }
            headers = false;
        }
        if l.starts_with('=') {
            continue; // CRC-24
        }
        b64.push_str(l);
    }
    Err("unterminated OpenPGP armor".into())
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> R<&'a [u8]> {
    if data.len() < n {
        return Err("truncated OpenPGP data".into());
    }
    let (head, rest) = data.split_at(n);
    *data = rest;
    Ok(head)
}

fn u16_at(data: &mut &[u8]) -> R<usize> {
    let b = take(data, 2)?;
    Ok(u16::from_be_bytes([b[0], b[1]]) as usize)
}

/// Split a binary stream into (tag, body) packets.
fn packets(mut data: &[u8]) -> R<Vec<(u8, &[u8])>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let h = take(&mut data, 1)?[0];
        if h & 0x80 == 0 {
            return Err("not an OpenPGP packet".into());
        }
        let (tag, len) = if h & 0x40 != 0 {
            let first = take(&mut data, 1)?[0] as usize;
            let len = match first {
                0..=191 => first,
                192..=223 => ((first - 192) << 8) + take(&mut data, 1)?[0] as usize + 192,
                255 => {
                    let b = take(&mut data, 4)?;
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
                }
                _ => return Err("partial-length OpenPGP packets are not supported".into()),
            };
            (h & 0x3f, len)
        } else {
            let len = match h & 3 {
                0 => take(&mut data, 1)?[0] as usize,
                1 => u16_at(&mut data)?,
                2 => {
                    let b = take(&mut data, 4)?;
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
                }
                _ => return Err("indeterminate-length OpenPGP packets are not supported".into()),
            };
            ((h >> 2) & 0x0f, len)
        };
        out.push((tag, take(&mut data, len)?));
    }
    Ok(out)
}

fn mpi<'a>(data: &mut &'a [u8]) -> R<&'a [u8]> {
    let bits = u16_at(data)?;
    let v = take(data, bits.div_ceil(8))?;
    // Canonical form: no leading zero bytes and the top bit where the bit count says.
    if v.first().is_some_and(|b| 8 - b.leading_zeros() as usize != (bits - 1) % 8 + 1) {
        return Err("malformed OpenPGP number".into());
    }
    Ok(v)
}

/// The primary key of an armored public key block, which must be a version 4 RSA key.
pub(super) fn primary_rsa_key(armored: &str) -> R<RsaKey> {
    use sha1::Digest as _;
    let bin = dearmor(armored)?;
    let (tag, body) = *packets(&bin)?.first().ok_or("empty key block")?;
    if tag != 6 {
        return Err("not an OpenPGP public key".into());
    }
    let mut rest = body;
    if take(&mut rest, 1)?[0] != 4 {
        return Err("only version 4 keys are supported".into());
    }
    take(&mut rest, 4)?; // creation time
    if !matches!(take(&mut rest, 1)?[0], 1 | 3) {
        return Err("not an RSA key".into());
    }
    let n = mpi(&mut rest)?.to_vec();
    let e = mpi(&mut rest)?.to_vec();
    if !rest.is_empty() {
        return Err("unexpected data in the key packet".into());
    }
    let mut h = sha1::Sha1::new();
    h.update([0x99]);
    h.update((body.len() as u16).to_be_bytes());
    h.update(body);
    Ok(RsaKey { n, e, fingerprint: h.finalize().into() })
}

/// What the signature's subpackets say.
#[derive(Default)]
struct Subpackets {
    created: Option<u32>,
    expires_after: Option<u32>,
    issuers: Vec<Vec<u8>>,
}

fn read_subpackets(mut data: &[u8], hashed: bool, out: &mut Subpackets) -> R<()> {
    while !data.is_empty() {
        let first = take(&mut data, 1)?[0] as usize;
        let len = match first {
            0..=191 => first,
            192..=254 => ((first - 192) << 8) + take(&mut data, 1)?[0] as usize + 192,
            _ => {
                let b = take(&mut data, 4)?;
                u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
            }
        };
        let mut sp = take(&mut data, len)?;
        let kind = take(&mut sp, 1)?[0];
        let critical = kind & 0x80 != 0;
        match kind & 0x7f {
            2 if hashed => out.created = Some(u32::from_be_bytes(sp.try_into().map_err(|_| "bad creation time")?)),
            3 if hashed => out.expires_after = Some(u32::from_be_bytes(sp.try_into().map_err(|_| "bad expiration time")?)),
            16 => out.issuers.push(sp.to_vec()),
            33 => {
                if sp.len() != 21 || sp[0] != 4 {
                    return Err("unsupported issuer fingerprint".into());
                }
                out.issuers.push(sp[1..].to_vec());
            }
            other if critical => return Err(format!("unsupported critical signature subpacket {other}")),
            _ => {}
        }
    }
    Ok(())
}

/// Check a detached signature (binary or armored) over `data` made by `key`.
pub(super) fn verify_detached(key: &RsaKey, data: &[u8], signature: &[u8]) -> R<()> {
    let bin = if signature.starts_with(b"-----BEGIN") {
        dearmor(std::str::from_utf8(signature).map_err(|_| "bad armor")?)?
    } else {
        signature.to_vec()
    };
    let pk = packets(&bin)?;
    let [(2, body)] = pk.as_slice() else {
        return Err("expected exactly one signature".into());
    };
    let mut rest: &[u8] = body;
    let head = take(&mut rest, 4)?;
    let (version, kind, algo, hash) = (head[0], head[1], head[2], head[3]);
    if version != 4 {
        return Err("only version 4 signatures are supported".into());
    }
    if kind != 0x00 {
        return Err("not a signature over a file".into());
    }
    if !matches!(algo, 1 | 3) {
        return Err("not an RSA signature".into());
    }
    let hashed_len = u16_at(&mut rest)?;
    let hashed = take(&mut rest, hashed_len)?;
    let hashed_part = &body[..6 + hashed_len];
    let unhashed_len = u16_at(&mut rest)?;
    let unhashed = take(&mut rest, unhashed_len)?;
    let left16 = take(&mut rest, 2)?;
    let sig = mpi(&mut rest)?;
    if !rest.is_empty() {
        return Err("unexpected data after the signature".into());
    }

    let mut sub = Subpackets::default();
    read_subpackets(hashed, true, &mut sub)?;
    read_subpackets(unhashed, false, &mut sub)?;
    let created = sub.created.ok_or("the signature has no creation time")?;
    if let Some(after) = sub.expires_after.filter(|a| *a > 0) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if u64::from(created) + u64::from(after) < now {
            return Err("the signature has expired".into());
        }
    }
    if sub.issuers.iter().any(|i| i.as_slice() != key.fingerprint.as_slice() && i.as_slice() != key.key_id()) {
        return Err("signed by a different key".into());
    }

    // Hash: file, then the signature's hashed part, then the version 4 trailer.
    let trailer = |len: usize| {
        let mut t = vec![4u8, 0xff];
        t.extend_from_slice(&(len as u32).to_be_bytes());
        t
    };
    let (digest, scheme): (Vec<u8>, Pkcs1v15Sign) = match hash {
        8 => (
            Sha256::new().chain_update(data).chain_update(hashed_part).chain_update(trailer(hashed_part.len())).finalize().to_vec(),
            Pkcs1v15Sign::new::<Sha256>(),
        ),
        9 => (
            Sha384::new().chain_update(data).chain_update(hashed_part).chain_update(trailer(hashed_part.len())).finalize().to_vec(),
            Pkcs1v15Sign::new::<Sha384>(),
        ),
        10 => (
            Sha512::new().chain_update(data).chain_update(hashed_part).chain_update(trailer(hashed_part.len())).finalize().to_vec(),
            Pkcs1v15Sign::new::<Sha512>(),
        ),
        _ => return Err("unsupported signature hash (SHA-256, SHA-384 or SHA-512 only)".into()),
    };
    if digest[..2] != *left16 {
        return Err("the signature does not match the file".into());
    }

    let bits = (key.n.len() * 8) as u32;
    let n = BoxedUint::from_be_slice(&key.n, bits).map_err(|_| "bad key")?;
    let e = BoxedUint::from_be_slice(&key.e, bits).map_err(|_| "bad key")?;
    let public = rsa::PublicKey::new(n, e).map_err(|e| format!("bad key: {e}"))?;
    // OpenPGP numbers drop leading zeros; RSA wants the signature as long as the modulus.
    if sig.len() > key.n.len() {
        return Err("the signature is too long".into());
    }
    let mut padded = vec![0u8; key.n.len() - sig.len()];
    padded.extend_from_slice(sig);
    public.verify(scheme, &digest, &padded).map_err(|_| "the signature does not match the file".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_lengths() {
        // Old format, one-byte length; new format, two-byte length.
        assert_eq!(packets(&[0x88, 2, 1, 2]).unwrap(), vec![(2, &[1u8, 2][..])]);
        let mut long = vec![0xC2, 192, 8];
        long.extend(vec![7u8; 200]);
        assert_eq!(packets(&long).unwrap()[0].1.len(), 200);
        assert!(packets(&[0x88, 5, 1]).is_err(), "truncated");
        assert!(packets(&[0x08, 1, 1]).is_err(), "no packet bit");
        assert!(packets(&[0xC2, 0xE1, 1]).is_err(), "partial length");
    }

    #[test]
    fn numbers_must_be_canonical() {
        assert_eq!(mpi(&mut &[0, 9, 1, 0xff][..]).unwrap(), &[1, 0xff]);
        assert!(mpi(&mut &[0, 16, 0, 0xff][..]).is_err(), "leading zero byte");
        assert!(mpi(&mut &[0, 9, 0xff, 0xff][..]).is_err(), "bit count does not match");
        assert!(mpi(&mut &[0, 16, 1][..]).is_err(), "truncated");
        assert!(mpi(&mut &[0, 16, 1, 0][..]).is_err(), "top bit not set for a whole-byte count");
        assert_eq!(mpi(&mut &[0, 16, 0x80, 0][..]).unwrap(), &[0x80, 0]);
    }
}
