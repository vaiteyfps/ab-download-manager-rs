//! Just enough OpenPGP (RFC 4880 / RFC 9580, version 4 packets) to check yt-dlp's detached
//! release signature against its pinned RSA signing key. Anything unusual is refused: other
//! key or signature versions, other algorithms, other signature types, unknown critical
//! subpackets, expired signatures and trailing data.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rsa::sha2::digest::Digest;
use rsa::sha2::{Sha256, Sha384, Sha512};
use rsa::{BoxedUint, Pkcs1v15Sign};
use sha1::Digest as _;
use std::time::{SystemTime, UNIX_EPOCH};

/// The error is the reason, for the log and the user.
type Result<T> = std::result::Result<T, String>;

/// The kinds of packets that are read (RFC 9580, section 5).
const SIGNATURE_PACKET: u8 = 2;
const PUBLIC_KEY_PACKET: u8 = 6;

/// RSA for everything, and RSA for signatures only.
const RSA_ALGORITHMS: [u8; 2] = [1, 3];

// ------------------------------------------------------------------ reading

/// Takes OpenPGP data apart, from front to back.
#[derive(Debug, Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or("truncated OpenPGP data")?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (taken, rest) = self.0.split_first_chunk().ok_or("truncated OpenPGP data")?;
        self.0 = rest;
        Ok(*taken)
    }

    fn u8(&mut self) -> Result<u8> {
        self.array().map(|[byte]| byte)
    }

    fn u16(&mut self) -> Result<usize> {
        self.array().map(|bytes| usize::from(u16::from_be_bytes(bytes)))
    }

    fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_be_bytes)
    }

    /// A number (the highest byte first) after its length in bits.
    fn number(&mut self) -> Result<&'a [u8]> {
        let bits = self.u16()?;
        let bytes = self.take(bits.div_ceil(8))?;
        // Only the normal form: the highest bit that is set is where the length says.
        let length = bytes.first().map_or(0, |first| bytes.len() * 8 - first.leading_zeros() as usize);
        if length == bits { Ok(bytes) } else { Err("malformed OpenPGP number".into()) }
    }

    /// Everything must have been read; `what` it was part of.
    fn end(self, what: &str) -> Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(format!("unexpected data {what}")) }
    }
}

/// Lengths of packets and subpackets that take two bytes, of which `first` is one.
fn two_byte_length(first: u8, second: u8) -> usize {
    ((usize::from(first) - 192) << 8) + usize::from(second) + 192
}

/// Decode ASCII armor. Its headers and check value are skipped: the signature covers what
/// matters.
fn dearmor(text: &str) -> Result<Vec<u8>> {
    let mut lines = text.lines().map(str::trim).skip_while(|line| !line.starts_with("-----BEGIN PGP "));
    lines.next().ok_or("no OpenPGP armor")?;
    let mut lines = lines.skip_while(|line| line.contains(": ")).peekable();
    lines.next_if(|line| line.is_empty());
    let mut encoded = String::new();
    for line in lines {
        if line.starts_with("-----END PGP ") {
            return STANDARD.decode(encoded).map_err(|e| format!("bad armor: {e}"));
        }
        if !line.starts_with('=') {
            encoded.push_str(line);
        }
    }
    Err("unterminated OpenPGP armor".into())
}

/// A packet: what it is, and what is in it.
#[derive(Debug, PartialEq, Eq)]
struct Packet<'a> {
    kind: u8,
    body: &'a [u8],
}

fn packets(data: &[u8]) -> Result<Vec<Packet<'_>>> {
    let mut data = Reader(data);
    let mut packets = Vec::new();
    while !data.0.is_empty() {
        packets.push(packet(&mut data)?);
    }
    Ok(packets)
}

fn packet<'a>(data: &mut Reader<'a>) -> Result<Packet<'a>> {
    let header = data.u8()?;
    if header & 0x80 == 0 {
        return Err("not an OpenPGP packet".into());
    }
    let is_new_format = header & 0x40 != 0;
    let (kind, length) = if is_new_format {
        let length = match data.u8()? {
            first @ 0..=191 => usize::from(first),
            first @ 192..=223 => two_byte_length(first, data.u8()?),
            255 => data.u32()? as usize,
            224..=254 => return Err("partial-length OpenPGP packets are not supported".into()),
        };
        (header & 0x3f, length)
    } else {
        let length = match header & 3 {
            0 => usize::from(data.u8()?),
            1 => data.u16()?,
            2 => data.u32()? as usize,
            _ => return Err("indeterminate-length OpenPGP packets are not supported".into()),
        };
        ((header >> 2) & 0x0f, length)
    };
    Ok(Packet { kind, body: data.take(length)? })
}

// ------------------------------------------------------------------ keys

/// An RSA public key from a version 4 OpenPGP key.
#[derive(Debug)]
pub(super) struct RsaKey {
    modulus: Vec<u8>,
    exponent: Vec<u8>,
    /// The SHA-1 of the key's packet.
    fingerprint: [u8; 20],
}

impl RsaKey {
    /// The primary key of an armored public key block, which must be a version 4 RSA key.
    pub(super) fn from_armored(armored: &str) -> Result<Self> {
        let block = dearmor(armored)?;
        let packets = packets(&block)?;
        let packet = packets.first().ok_or("empty key block")?;
        if packet.kind != PUBLIC_KEY_PACKET {
            return Err("not an OpenPGP public key".into());
        }
        let mut body = Reader(packet.body);
        if body.u8()? != 4 {
            return Err("only version 4 keys are supported".into());
        }
        let _created = body.u32()?;
        if !RSA_ALGORITHMS.contains(&body.u8()?) {
            return Err("not an RSA key".into());
        }
        let (modulus, exponent) = (body.number()?.to_vec(), body.number()?.to_vec());
        body.end("in the key packet")?;
        let length = u16::try_from(packet.body.len()).map_err(|_| "the key is too long")?;
        let fingerprint = sha1::Sha1::new().chain_update([0x99]).chain_update(length.to_be_bytes()).chain_update(packet.body);
        Ok(Self { modulus, exponent, fingerprint: fingerprint.finalize().into() })
    }

    /// The fingerprint in upper-case hex, as it is usually written.
    pub(super) fn fingerprint_hex(&self) -> String {
        hex::encode_upper(self.fingerprint)
    }

    /// Whether `issuer` (a fingerprint, or the key id at its end) means this key.
    fn is(&self, issuer: &[u8]) -> bool {
        issuer == self.fingerprint || (issuer.len() == 8 && self.fingerprint.ends_with(issuer))
    }

    /// Check a detached signature (binary or armored) over `data` made by this key.
    pub(super) fn verify(&self, data: &[u8], signature: &[u8]) -> Result<()> {
        let signature = if signature.starts_with(b"-----BEGIN") {
            dearmor(std::str::from_utf8(signature).map_err(|_| "bad armor")?)?
        } else {
            signature.to_vec()
        };
        let packets = packets(&signature)?;
        let [Packet { kind: SIGNATURE_PACKET, body }] = packets.as_slice() else {
            return Err("expected exactly one signature".into());
        };
        let signature = Signature::read(body)?;
        signature.properties.check(self)?;
        let (digest, scheme) = signature.digest(data)?;
        if !digest.starts_with(&signature.digest_start) {
            return Err("the signature does not match the file".into());
        }
        self.verify_digest(scheme, &digest, signature.value)
    }

    fn verify_digest(&self, scheme: Pkcs1v15Sign, digest: &[u8], signature: &[u8]) -> Result<()> {
        let bits = (self.modulus.len() * 8) as u32;
        let number = |bytes| BoxedUint::from_be_slice(bytes, bits).map_err(|_| "bad key");
        let key = rsa::PublicKey::new(number(&self.modulus)?, number(&self.exponent)?).map_err(|e| format!("bad key: {e}"))?;
        // OpenPGP numbers have no leading zeros; RSA wants the signature as long as the modulus.
        let missing = self.modulus.len().checked_sub(signature.len()).ok_or("the signature is too long")?;
        let padded = [&vec![0; missing], signature].concat();
        key.verify(scheme, digest, &padded).map_err(|_| "the signature does not match the file".into())
    }
}

// ------------------------------------------------------------------ signatures

/// A version 4 RSA signature over a file.
#[derive(Debug)]
struct Signature<'a> {
    hash_algorithm: u8,
    /// The part of the signature itself that is signed together with the file.
    signed_part: &'a [u8],
    properties: Properties,
    /// The first two bytes of the digest, to notice a wrong file quickly.
    digest_start: [u8; 2],
    value: &'a [u8],
}

impl<'a> Signature<'a> {
    fn read(body: &'a [u8]) -> Result<Self> {
        let mut rest = Reader(body);
        let [version, kind, algorithm, hash_algorithm] = rest.array()?;
        if version != 4 {
            return Err("only version 4 signatures are supported".into());
        }
        if kind != 0 {
            return Err("not a signature over a file".into());
        }
        if !RSA_ALGORITHMS.contains(&algorithm) {
            return Err("not an RSA signature".into());
        }
        let length = rest.u16()?;
        let hashed = rest.take(length)?;
        let signed_part = body.get(..6 + length).ok_or("truncated OpenPGP data")?;
        let length = rest.u16()?;
        let unhashed = rest.take(length)?;
        let digest_start = rest.array()?;
        let value = rest.number()?;
        rest.end("after the signature")?;

        let mut properties = Properties::default();
        properties.read(hashed, Area::Signed)?;
        properties.read(unhashed, Area::Unsigned)?;
        Ok(Self { hash_algorithm, signed_part, properties, digest_start, value })
    }

    /// The digest that must have been signed, and the RSA scheme that goes with it.
    fn digest(&self, data: &[u8]) -> Result<(Vec<u8>, Pkcs1v15Sign)> {
        match self.hash_algorithm {
            8 => Ok((self.hash::<Sha256>(data), Pkcs1v15Sign::new::<Sha256>())),
            9 => Ok((self.hash::<Sha384>(data), Pkcs1v15Sign::new::<Sha384>())),
            10 => Ok((self.hash::<Sha512>(data), Pkcs1v15Sign::new::<Sha512>())),
            _ => Err("unsupported signature hash (SHA-256, SHA-384 or SHA-512 only)".into()),
        }
    }

    /// The file, then the signed part of the signature, then how long that is.
    fn hash<D: Digest>(&self, data: &[u8]) -> Vec<u8> {
        let length = (self.signed_part.len() as u32).to_be_bytes();
        D::new().chain_update(data).chain_update(self.signed_part).chain_update([4, 0xff]).chain_update(length).finalize().to_vec()
    }
}

/// Where a subpacket of a signature is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Area {
    /// In the part that is signed together with the file.
    Signed,
    /// Behind it, where anyone could change it.
    Unsigned,
}

/// What a signature's subpackets say.
#[derive(Debug, Default)]
struct Properties {
    /// Seconds since 1970.
    created: Option<u32>,
    /// Seconds after `created`; 0 = never.
    expires_after: Option<u32>,
    /// Key ids or fingerprints.
    issuers: Vec<Vec<u8>>,
}

impl Properties {
    /// Take in the subpackets of an area. Times only count where they are signed.
    fn read(&mut self, data: &[u8], area: Area) -> Result<()> {
        let mut data = Reader(data);
        while !data.0.is_empty() {
            let length = match data.u8()? {
                first @ 0..=191 => usize::from(first),
                first @ 192..=254 => two_byte_length(first, data.u8()?),
                255 => data.u32()? as usize,
            };
            let mut subpacket = Reader(data.take(length)?);
            let kind = subpacket.u8()?;
            let is_critical = kind & 0x80 != 0;
            match kind & 0x7f {
                2 if area == Area::Signed => self.created = Some(time(subpacket).ok_or("bad creation time")?),
                3 if area == Area::Signed => self.expires_after = Some(time(subpacket).ok_or("bad expiration time")?),
                16 => self.issuers.push(subpacket.0.to_vec()),
                33 => match subpacket.0 {
                    [4, fingerprint @ ..] if fingerprint.len() == 20 => self.issuers.push(fingerprint.to_vec()),
                    _ => return Err("unsupported issuer fingerprint".into()),
                },
                other if is_critical => return Err(format!("unsupported critical signature subpacket {other}")),
                _ => {}
            }
        }
        Ok(())
    }

    /// The signature must be by `key` and still be valid.
    fn check(&self, key: &RsaKey) -> Result<()> {
        let created = self.created.ok_or("the signature has no creation time")?;
        if let Some(expires_after) = self.expires_after.filter(|seconds| *seconds > 0) {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
            if u64::from(created) + u64::from(expires_after) < now {
                return Err("the signature has expired".into());
            }
        }
        if self.issuers.iter().all(|issuer| key.is(issuer)) { Ok(()) } else { Err("signed by a different key".into()) }
    }
}

/// A subpacket that is nothing but a number of seconds.
fn time(subpacket: Reader<'_>) -> Option<u32> {
    subpacket.0.try_into().ok().map(u32::from_be_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_lengths() {
        // Old format, one-byte length; new format, two-byte length.
        assert_eq!(packets(&[0x88, 2, 1, 2]).unwrap(), [Packet { kind: 2, body: &[1, 2] }]);
        let mut long = vec![0xC2, 192, 8];
        long.extend([7; 200]);
        assert_eq!(packets(&long).unwrap(), [Packet { kind: 2, body: &[7; 200] }]);
        assert!(packets(&[0x88, 5, 1]).is_err(), "truncated");
        assert!(packets(&[0x08, 1, 1]).is_err(), "no packet bit");
        assert!(packets(&[0xC2, 0xE1, 1]).is_err(), "partial length");
        assert!(packets(&[0x8B, 1, 1]).is_err(), "no length");
    }

    #[test]
    fn numbers_must_be_canonical() {
        let number = |bytes: &'static [u8]| Reader(bytes).number();
        assert_eq!(number(&[0, 9, 1, 0xff]).unwrap(), [1, 0xff]);
        assert_eq!(number(&[0, 16, 0x80, 0]).unwrap(), [0x80, 0]);
        assert!(number(&[0, 16, 0, 0xff]).is_err(), "leading zero byte");
        assert!(number(&[0, 9, 0xff, 0xff]).is_err(), "bit count does not match");
        assert!(number(&[0, 16, 1]).is_err(), "truncated");
        assert!(number(&[0, 16, 1, 0]).is_err(), "top bit not set for a whole-byte count");
    }

    #[test]
    fn armor() {
        let armored = |body: &str| dearmor(&format!("text before\n-----BEGIN PGP SIGNATURE-----\n{body}-----END PGP SIGNATURE-----\n"));
        assert_eq!(armored("Version: 1\nComment: x\n\nAQID\nBAUG\n=abcd\n").unwrap(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(armored("\nAQID\n").unwrap(), [1, 2, 3]);
        assert_eq!(armored("AQID\n").unwrap(), [1, 2, 3], "no empty line");
        assert!(armored("\nA*ID\n").is_err(), "not base64");
        assert!(dearmor("-----BEGIN PGP SIGNATURE-----\n\nAQID\n").is_err(), "no end");
        assert!(dearmor("AQID").is_err(), "no beginning");
    }

    /// A creation time, which every signature must have.
    const CREATED: [u8; 6] = [5, 2, 0, 0, 0, 1];

    #[test]
    fn signature_properties() {
        let key = RsaKey { modulus: Vec::new(), exponent: Vec::new(), fingerprint: [7; 20] };
        let read = |signed: &[u8], unsigned: &[u8]| {
            let mut properties = Properties::default();
            properties.read(signed, Area::Signed)?;
            properties.read(unsigned, Area::Unsigned)?;
            properties.check(&key)
        };
        let with = |more: &[u8]| [CREATED.as_slice(), more].concat();
        assert!(read(&CREATED, &[]).is_ok());
        assert!(read(&[], &CREATED).is_err(), "a time that is not signed does not count");
        assert!(read(&with(&[5, 3, 0, 0, 0, 1]), &[]).is_err(), "expired");
        assert!(read(&with(&[5, 3, 0, 0, 0, 0]), &[]).is_ok(), "never expires");
        assert!(read(&with(&[9, 16, 7, 7, 7, 7, 7, 7, 7, 7]), &[]).is_ok(), "by its key id");
        assert!(read(&CREATED, &[9, 16, 7, 7, 7, 7, 7, 7, 7, 8]).is_err(), "another key");
        assert!(read(&with(&[2, 16, 7]), &[]).is_err(), "not a key id");
        let mut by_fingerprint = with(&[22, 33, 4]);
        by_fingerprint.extend([7; 20]);
        assert!(read(&by_fingerprint, &[]).is_ok());
        assert!(read(&with(&[2, 0x14, 1]), &[]).is_ok(), "unknown, but not critical");
        assert!(read(&with(&[2, 0x94, 1]), &[]).is_err(), "unknown and critical");
        assert!(read(&with(&[4, 2, 0, 0, 1]), &[]).is_err(), "a time that is too short");
        assert!(read(&with(&[9, 20, 1]), &[]).is_err(), "truncated");
    }
}
