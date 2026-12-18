//! Minimal DER reader/writer for SubjectPublicKeyInfo and PKCS#8.
//!
//! The reader is a strict generic TLV parser (X.690 DER subset: low tag
//! numbers, definite minimal lengths up to 4 length octets) so other key
//! formats can reuse it; the EC-specific encoders follow RFC 5480 (SPKI),
//! RFC 5208 (PKCS#8 `PrivateKeyInfo`) and RFC 5915 (`ECPrivateKey`).
use super::ec::{Curve, EcError, PrivateKey, PublicKey};
use super::hash::wipe;

/// Universal and context-specific tags used by key formats.
pub(crate) mod tag {
    pub(crate) const INTEGER: u8 = 0x02;
    pub(crate) const BIT_STRING: u8 = 0x03;
    pub(crate) const OCTET_STRING: u8 = 0x04;
    pub(crate) const NULL: u8 = 0x05;
    pub(crate) const OID: u8 = 0x06;
    pub(crate) const SEQUENCE: u8 = 0x30;
    /// `[0]` constructed (explicit tagging or implicit constructed types).
    pub(crate) const CONTEXT_0: u8 = 0xa0;
    /// `[1]` constructed.
    pub(crate) const CONTEXT_1: u8 = 0xa1;
    /// `[1]` primitive (implicitly tagged primitive type).
    pub(crate) const CONTEXT_1_PRIMITIVE: u8 = 0x81;
}

/// DER-encoded OID contents (without tag and length).
pub(crate) mod oid {
    /// id-ecPublicKey, 1.2.840.10045.2.1 (RFC 5480).
    pub(crate) const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    /// prime256v1 / secp256r1, 1.2.840.10045.3.1.7.
    pub(crate) const PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    /// secp384r1, 1.3.132.0.34.
    pub(crate) const SECP384R1: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
}

/// Strict DER reader over a byte slice. Every error is `EcError::Invalid`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Tag of the next element, if any.
    pub(crate) fn peek_tag(&self) -> Option<u8> {
        self.data.first().copied()
    }

    /// Reads the next TLV, returning its tag and contents.
    pub(crate) fn read_any(&mut self) -> Result<(u8, &'a [u8]), EcError> {
        let (&t, rest) = self.data.split_first().ok_or(EcError::Invalid)?;
        if t & 0x1f == 0x1f {
            // High-tag-number form is never used by the supported formats.
            return Err(EcError::Invalid);
        }
        let (&first, mut rest) = rest.split_first().ok_or(EcError::Invalid)?;
        let len = if first < 0x80 {
            first as usize
        } else {
            let count = (first & 0x7f) as usize;
            // 0x80 is the BER indefinite form; more than 4 octets is absurd.
            if count == 0 || count > 4 || rest.len() < count || rest[0] == 0 {
                return Err(EcError::Invalid);
            }
            let mut len = 0usize;
            for &b in &rest[..count] {
                len = (len << 8) | b as usize;
            }
            if len < 0x80 {
                return Err(EcError::Invalid);
            }
            rest = &rest[count..];
            len
        };
        if rest.len() < len {
            return Err(EcError::Invalid);
        }
        let (content, tail) = rest.split_at(len);
        self.data = tail;
        Ok((t, content))
    }

    /// Reads the next TLV, which must carry `expected` as its tag.
    pub(crate) fn read(&mut self, expected: u8) -> Result<&'a [u8], EcError> {
        match self.read_any()? {
            (t, content) if t == expected => Ok(content),
            _ => Err(EcError::Invalid),
        }
    }

    /// Reads the next TLV only when it carries tag `expected`.
    pub(crate) fn read_optional(&mut self, expected: u8) -> Result<Option<&'a [u8]>, EcError> {
        if self.peek_tag() == Some(expected) { self.read(expected).map(Some) } else { Ok(None) }
    }

    /// Reads a SEQUENCE and returns a reader over its contents.
    pub(crate) fn read_sequence(&mut self) -> Result<Reader<'a>, EcError> {
        self.read(tag::SEQUENCE).map(Reader::new)
    }

    /// Reads a non-negative INTEGER and returns its magnitude without the
    /// sign octet (at least one byte; `[0]` for zero). Rejects non-minimal
    /// and negative encodings.
    pub(crate) fn read_unsigned_integer(&mut self) -> Result<&'a [u8], EcError> {
        let content = self.read(tag::INTEGER)?;
        match content {
            [] => Err(EcError::Invalid),
            [b, ..] if b & 0x80 != 0 => Err(EcError::Invalid),
            [0, b, ..] if b & 0x80 == 0 => Err(EcError::Invalid),
            [0, rest @ ..] if !rest.is_empty() => Ok(rest),
            _ => Ok(content),
        }
    }

    /// Reads a non-negative INTEGER that fits in a `u64`.
    pub(crate) fn read_small_uint(&mut self) -> Result<u64, EcError> {
        let magnitude = self.read_unsigned_integer()?;
        if magnitude.len() > 8 {
            return Err(EcError::Invalid);
        }
        Ok(magnitude.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64))
    }

    /// Reads a BIT STRING with no unused bits and returns its octets.
    pub(crate) fn read_bit_string(&mut self) -> Result<&'a [u8], EcError> {
        match self.read(tag::BIT_STRING)? {
            [0, rest @ ..] => Ok(rest),
            _ => Err(EcError::Invalid),
        }
    }

    /// Reads an OBJECT IDENTIFIER and returns its encoded contents.
    pub(crate) fn read_oid(&mut self) -> Result<&'a [u8], EcError> {
        let content = self.read(tag::OID)?;
        // Non-empty, each base-128 subidentifier must be minimally encoded
        // (no leading 0x80), and the last octet must terminate (MSB clear).
        let mut subid_start = true;
        for &b in content {
            if subid_start && b == 0x80 {
                return Err(EcError::Invalid);
            }
            subid_start = b & 0x80 == 0;
        }
        if content.is_empty() || !subid_start {
            return Err(EcError::Invalid);
        }
        Ok(content)
    }

    /// Fails unless the input has been fully consumed.
    pub(crate) fn finish(&self) -> Result<(), EcError> {
        if self.is_empty() { Ok(()) } else { Err(EcError::Invalid) }
    }
}

/// Appends a TLV with a minimal DER length.
pub(crate) fn write_tlv(out: &mut Vec<u8>, t: u8, content: &[u8]) {
    out.push(t);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|&&b| b == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(content);
}

/// Encodes a single TLV.
pub(crate) fn tlv(t: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    write_tlv(&mut out, t, content);
    out
}

/// Appends a non-negative INTEGER from a big-endian magnitude (leading
/// zeros are stripped and a sign octet is added when needed).
#[cfg(test)]
pub(crate) fn write_unsigned_integer(out: &mut Vec<u8>, magnitude: &[u8]) {
    let skip = magnitude.iter().take_while(|&&b| b == 0).count();
    let m = &magnitude[skip..];
    let mut content = Vec::with_capacity(m.len() + 1);
    if m.first().is_none_or(|&b| b & 0x80 != 0) {
        content.push(0);
    }
    content.extend_from_slice(m);
    write_tlv(out, tag::INTEGER, &content);
    wipe(&mut content);
}

/// Appends a BIT STRING with no unused bits.
pub(crate) fn write_bit_string(out: &mut Vec<u8>, bits: &[u8]) {
    let mut content = Vec::with_capacity(bits.len() + 1);
    content.push(0);
    content.extend_from_slice(bits);
    write_tlv(out, tag::BIT_STRING, &content);
}

fn curve_oid(curve: Curve) -> &'static [u8] {
    match curve {
        Curve::P256 => oid::PRIME256V1,
        Curve::P384 => oid::SECP384R1,
    }
}

/// Maps a namedCurve OID to a supported curve.
pub(crate) fn curve_from_oid(id: &[u8]) -> Result<Curve, EcError> {
    if id == oid::PRIME256V1 {
        Ok(Curve::P256)
    } else if id == oid::SECP384R1 {
        Ok(Curve::P384)
    } else {
        Err(EcError::Unsupported)
    }
}

/// `AlgorithmIdentifier { id-ecPublicKey, namedCurve }`.
fn write_ec_algorithm(out: &mut Vec<u8>, curve: Curve) {
    let mut alg = Vec::with_capacity(32);
    write_tlv(&mut alg, tag::OID, oid::EC_PUBLIC_KEY);
    write_tlv(&mut alg, tag::OID, curve_oid(curve));
    write_tlv(out, tag::SEQUENCE, &alg);
}

/// Parses an EC `AlgorithmIdentifier`. Other algorithms, implicit curves
/// and explicit curve parameters are `Unsupported`; missing or malformed
/// parameters are `Invalid`.
fn read_ec_algorithm(r: &mut Reader<'_>) -> Result<Curve, EcError> {
    let mut alg = r.read_sequence()?;
    if alg.read_oid()? != oid::EC_PUBLIC_KEY {
        if !alg.is_empty() {
            alg.read_any()?;
        }
        alg.finish()?;
        return Err(EcError::Unsupported);
    }
    let curve_id = match alg.peek_tag() {
        Some(tag::OID) => {
            let id = alg.read_oid()?;
            alg.finish()?;
            id
        }
        Some(tag::NULL | tag::SEQUENCE) => {
            alg.read_any()?;
            alg.finish()?;
            return Err(EcError::Unsupported);
        }
        _ => return Err(EcError::Invalid),
    };
    curve_from_oid(curve_id)
}

/// Parses `data` as exactly one SEQUENCE and returns a reader over it.
fn outer_sequence(data: &[u8]) -> Result<Reader<'_>, EcError> {
    let mut outer = Reader::new(data);
    let body = outer.read_sequence()?;
    outer.finish()?;
    Ok(body)
}

/// SubjectPublicKeyInfo (RFC 5480) with an uncompressed point.
pub(crate) fn spki_encode(key: &PublicKey) -> Vec<u8> {
    let mut body = Vec::with_capacity(128);
    write_ec_algorithm(&mut body, key.curve());
    write_bit_string(&mut body, &key.to_sec1());
    tlv(tag::SEQUENCE, &body)
}

/// Parses an EC SubjectPublicKeyInfo and validates the point. The caller
/// checks that the returned curve matches the requested one.
pub(crate) fn spki_decode(data: &[u8]) -> Result<PublicKey, EcError> {
    let mut r = outer_sequence(data)?;
    let curve = read_ec_algorithm(&mut r)?;
    let point = r.read_bit_string()?;
    r.finish()?;
    PublicKey::from_sec1(curve, point)
}

/// PKCS#8 `PrivateKeyInfo` (RFC 5208) wrapping an RFC 5915 `ECPrivateKey`
/// with the parameters omitted (they are implied by the algorithm) and the
/// public key included, as browsers export it.
pub(crate) fn pkcs8_encode(key: &PrivateKey, public: &PublicKey) -> Vec<u8> {
    debug_assert_eq!(key.curve(), public.curve());
    let mut ec = Vec::with_capacity(192);
    write_tlv(&mut ec, tag::INTEGER, &[1]);
    write_tlv(&mut ec, tag::OCTET_STRING, key.d_bytes());
    let mut pk = Vec::with_capacity(104);
    write_bit_string(&mut pk, &public.to_sec1());
    write_tlv(&mut ec, tag::CONTEXT_1, &pk);
    let mut ec_seq = tlv(tag::SEQUENCE, &ec);
    wipe(&mut ec);

    let mut body = Vec::with_capacity(ec_seq.len() + 40);
    write_tlv(&mut body, tag::INTEGER, &[0]);
    write_ec_algorithm(&mut body, key.curve());
    write_tlv(&mut body, tag::OCTET_STRING, &ec_seq);
    wipe(&mut ec_seq);
    let out = tlv(tag::SEQUENCE, &body);
    wipe(&mut body);
    out
}

/// Parses a PKCS#8 EC private key (v1 `PrivateKeyInfo` or v2
/// `OneAsymmetricKey`). Inner `ECPrivateKey` parameters, when present, must
/// match the algorithm curve, and an embedded public key must equal `d * G`.
pub(crate) fn pkcs8_decode(data: &[u8]) -> Result<(PrivateKey, Option<PublicKey>), EcError> {
    let mut r = outer_sequence(data)?;
    let version = r.read_small_uint()?;
    if version > 1 {
        return Err(EcError::Invalid);
    }
    let curve = read_ec_algorithm(&mut r)?;
    let ec = r.read(tag::OCTET_STRING)?;
    if let Some(attrs) = r.read_optional(tag::CONTEXT_0)? {
        // attributes [0] IMPLICIT SET OF Attribute (each Attribute is a SEQUENCE).
        let mut a = Reader::new(attrs);
        while !a.is_empty() {
            a.read_sequence()?;
        }
    }
    let outer_public = if version == 1 {
        // publicKey [1] IMPLICIT BIT STRING (RFC 5958).
        match r.read_optional(tag::CONTEXT_1_PRIMITIVE)? {
            Some([0, rest @ ..]) => Some(PublicKey::from_sec1(curve, rest)?),
            Some(_) => return Err(EcError::Invalid),
            None => None,
        }
    } else {
        None
    };
    r.finish()?;

    let mut e = outer_sequence(ec)?;
    if e.read_small_uint()? != 1 {
        return Err(EcError::Invalid);
    }
    let d = e.read(tag::OCTET_STRING)?;
    if let Some(params) = e.read_optional(tag::CONTEXT_0)? {
        let mut p = Reader::new(params);
        let named = curve_from_oid(p.read_oid()?).map_err(|_| EcError::Invalid)?;
        p.finish()?;
        if named != curve {
            return Err(EcError::Invalid);
        }
    }
    let inner_public = match e.read_optional(tag::CONTEXT_1)? {
        Some(pk) => {
            let mut p = Reader::new(pk);
            let point = p.read_bit_string()?;
            p.finish()?;
            Some(PublicKey::from_sec1(curve, point)?)
        }
        None => None,
    };
    e.finish()?;

    // RFC 5915 fixes the length to `field_len`, but historical encoders
    // omitted leading zero bytes; left-pad shorter scalars while rejecting
    // empty or overlong octet strings (without branching on secret bytes).
    let len = curve.field_len();
    if d.is_empty() || d.len() > len {
        return Err(EcError::Invalid);
    }
    let mut padded = vec![0u8; len];
    padded[len - d.len()..].copy_from_slice(d);
    let key = PrivateKey::from_bytes(curve, &padded);
    wipe(&mut padded);
    let key = key?;
    if inner_public.is_some() || outer_public.is_some() {
        let derived = key.public_key();
        if inner_public.as_ref().is_some_and(|pk| *pk != derived)
            || outer_public.as_ref().is_some_and(|pk| *pk != derived)
        {
            return Err(EcError::Invalid);
        }
    }
    Ok((key, inner_public.or(outer_public)))
}

#[cfg(test)]
mod tests {
    use super::super::hash::hex;
    use super::*;

    // Generated with OpenSSL 3.5: `openssl ecparam -genkey`, then
    // `openssl pkcs8 -topk8 -nocrypt -outform DER` and `openssl ec -pubout`.
    const P256_PKCS8: &str = "308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b0201010420\
        90137d3f6c025726dba0d98b599c133a9c05b7ec3bb0ce604ef4875d26cbdd6fa144034200042c7b8ef4f55454ddd60e60\
        04b907a4d8651a9c003f8bfa8b721f692b7c56382a40217eb6a49ee1c0b934b25f19a9a758e1a3ca1fca710632e398c8fa8a\
        3eae81";
    const P256_SPKI: &str = "3059301306072a8648ce3d020106082a8648ce3d030107034200042c7b8ef4f55454ddd60e60\
        04b907a4d8651a9c003f8bfa8b721f692b7c56382a40217eb6a49ee1c0b934b25f19a9a758e1a3ca1fca710632e398c8fa8a\
        3eae81";
    const P384_PKCS8: &str = "3081b6020100301006072a8648ce3d020106052b8104002204819e30819b0201010430a8a2b1\
        12ffb1047427a294089245c7490e49a27d6560dcd2d08eef1c3f1a84a0fe7a9dd91880a74a7296b4631d00ed89a1640362\
        00046486d52a0b4ab8d92b259104eb6d9abafc81c1d2a8911e0f99dbb8c976a7f49c343e7fdfa95667ce10535f85d0db23\
        36d7aa8327857e025ddea92d6e3e0204d6e08c23c5a43b5a52e4e537ed139bf8da636a39c2c7fa20b9ce455b21e2f083f5";
    const P384_SPKI: &str = "3076301006072a8648ce3d020106052b81040022036200046486d52a0b4ab8d92b259104eb6d\
        9abafc81c1d2a8911e0f99dbb8c976a7f49c343e7fdfa95667ce10535f85d0db2336d7aa8327857e025ddea92d6e3e0204\
        d6e08c23c5a43b5a52e4e537ed139bf8da636a39c2c7fa20b9ce455b21e2f083f5";

    #[test]
    fn openssl_vectors_roundtrip() {
        for (curve, p8, spki, d) in [
            (Curve::P256, P256_PKCS8, P256_SPKI, "90137d3f6c025726dba0d98b599c133a9c05b7ec3bb0ce604ef4875d26cbdd6f"),
            (
                Curve::P384,
                P384_PKCS8,
                P384_SPKI,
                "a8a2b112ffb1047427a294089245c7490e49a27d6560dcd2d08eef1c3f1a84a0fe7a9dd91880a74a7296b4631d00ed89",
            ),
        ] {
            let (p8, spki) = (hex(p8), hex(spki));
            let (key, public) = pkcs8_decode(&p8).unwrap();
            let public = public.unwrap();
            assert_eq!(key.curve(), curve);
            assert_eq!(key.d_bytes(), hex(d));
            assert_eq!(key.public_key(), public);
            assert_eq!(spki_decode(&spki).unwrap(), public);
            // Our encoders reproduce OpenSSL's output byte for byte.
            assert_eq!(pkcs8_encode(&key, &public), p8);
            assert_eq!(spki_encode(&public), spki);
        }
    }

    #[test]
    fn spki_rejects_malformed() {
        let spki = hex(P256_SPKI);
        let mut trailing = spki.clone();
        trailing.push(0);
        assert!(spki_decode(&trailing).is_err());
        assert!(spki_decode(&spki[..spki.len() - 1]).is_err());
        // Non-minimal length: 0x59 re-encoded as 81 59.
        let mut long = vec![0x30, 0x81];
        long.extend_from_slice(&spki[1..]);
        assert!(spki_decode(&long).is_err());
        // Indefinite length.
        let mut indefinite = vec![0x30, 0x80];
        indefinite.extend_from_slice(&spki[2..]);
        indefinite.extend_from_slice(&[0, 0]);
        assert!(spki_decode(&indefinite).is_err());
        // Point off the curve.
        let mut off = spki.clone();
        let last = off.len() - 1;
        off[last] ^= 1;
        assert_eq!(spki_decode(&off).unwrap_err(), EcError::Invalid);
        // Non-zero unused-bits octet.
        let mut unused = spki.clone();
        unused[25] = 1;
        assert!(spki_decode(&unused).is_err());
        // Unknown curve (secp521r1) and non-EC algorithm (rsaEncryption).
        let mut body = vec![];
        let mut alg = vec![];
        write_tlv(&mut alg, tag::OID, oid::EC_PUBLIC_KEY);
        write_tlv(&mut alg, tag::OID, &[0x2b, 0x81, 0x04, 0x00, 0x23]);
        write_tlv(&mut body, tag::SEQUENCE, &alg);
        write_bit_string(&mut body, &[4; 133]);
        assert_eq!(spki_decode(&tlv(tag::SEQUENCE, &body)).unwrap_err(), EcError::Unsupported);
        let mut body = vec![];
        let mut alg = vec![];
        write_tlv(&mut alg, tag::OID, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]);
        write_tlv(&mut alg, tag::NULL, &[]);
        write_tlv(&mut body, tag::SEQUENCE, &alg);
        write_bit_string(&mut body, &[0x30, 0x00]);
        assert_eq!(spki_decode(&tlv(tag::SEQUENCE, &body)).unwrap_err(), EcError::Unsupported);
        // Missing ECParameters in AlgorithmIdentifier is Invalid, not Unsupported.
        let mut body = vec![];
        write_tlv(&mut body, tag::SEQUENCE, &tlv(tag::OID, oid::EC_PUBLIC_KEY));
        write_bit_string(&mut body, &spki[26..]);
        assert_eq!(spki_decode(&tlv(tag::SEQUENCE, &body)).unwrap_err(), EcError::Invalid);
        // Explicit NULL (implicitCurve) is Unsupported.
        let mut body = vec![];
        let mut alg = vec![];
        write_tlv(&mut alg, tag::OID, oid::EC_PUBLIC_KEY);
        write_tlv(&mut alg, tag::NULL, &[]);
        write_tlv(&mut body, tag::SEQUENCE, &alg);
        write_bit_string(&mut body, &spki[26..]);
        assert_eq!(spki_decode(&tlv(tag::SEQUENCE, &body)).unwrap_err(), EcError::Unsupported);
        assert!(spki_decode(&[]).is_err());
    }

    /// Builds a PKCS#8 blob from parts so variants can be exercised.
    fn build_pkcs8(curve: Curve, version: u8, d: &[u8], params: Option<&[u8]>, public: Option<&[u8]>) -> Vec<u8> {
        let mut ec = vec![];
        write_tlv(&mut ec, tag::INTEGER, &[1]);
        write_tlv(&mut ec, tag::OCTET_STRING, d);
        if let Some(id) = params {
            write_tlv(&mut ec, tag::CONTEXT_0, &tlv(tag::OID, id));
        }
        if let Some(point) = public {
            let mut pk = vec![];
            write_bit_string(&mut pk, point);
            write_tlv(&mut ec, tag::CONTEXT_1, &pk);
        }
        let mut body = vec![];
        write_tlv(&mut body, tag::INTEGER, &[version]);
        write_ec_algorithm(&mut body, curve);
        write_tlv(&mut body, tag::OCTET_STRING, &tlv(tag::SEQUENCE, &ec));
        tlv(tag::SEQUENCE, &body)
    }

    #[test]
    fn pkcs8_variants() {
        let (key, public) = pkcs8_decode(&hex(P256_PKCS8)).unwrap();
        let public = public.unwrap();
        let d = key.d_bytes().to_vec();
        let point = public.to_sec1();
        // Parameters present and matching; public key omitted.
        let (k, p) = pkcs8_decode(&build_pkcs8(Curve::P256, 0, &d, Some(oid::PRIME256V1), None)).unwrap();
        assert_eq!(k.d_bytes(), &d[..]);
        assert!(p.is_none());
        // Mismatched parameters.
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 0, &d, Some(oid::SECP384R1), None)).is_err());
        // Embedded public key that does not belong to d.
        let other = PrivateKey::from_bytes(Curve::P256, &[7; 32]).unwrap().public_key();
        assert_eq!(
            pkcs8_decode(&build_pkcs8(Curve::P256, 0, &d, None, Some(&other.to_sec1()))).unwrap_err(),
            EcError::Invalid
        );
        // Compressed embedded public key is accepted.
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 0, &d, None, Some(&public.to_sec1_compressed()))).is_ok());
        // Version 1 (OneAsymmetricKey) is accepted, version 2 is not.
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 1, &d, None, Some(&point))).is_ok());
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 2, &d, None, Some(&point))).is_err());
        // Short private key octets are left-padded; zero and >= n rejected.
        let small = PrivateKey::from_bytes(Curve::P256, &{
            let mut b = [0u8; 32];
            b[31] = 5;
            b
        })
        .unwrap();
        let (k, _) = pkcs8_decode(&build_pkcs8(Curve::P256, 0, &[5], None, None)).unwrap();
        assert_eq!(k.d_bytes(), small.d_bytes());
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 0, &[0; 32], None, None)).is_err());
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 0, &[0xff; 32], None, None)).is_err());
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 0, &[1; 33], None, None)).is_err());
        // Overlong zero-padded scalar (33 bytes) is rejected.
        let mut overlong = vec![0u8];
        overlong.extend_from_slice(&d);
        assert_eq!(pkcs8_decode(&build_pkcs8(Curve::P256, 0, &overlong, None, None)).unwrap_err(), EcError::Invalid);
        assert!(pkcs8_decode(&build_pkcs8(Curve::P256, 0, &[], None, None)).is_err());
        // OneAsymmetricKey (v2) outer publicKey [1] IMPLICIT BIT STRING is
        // validated when present, and rejected on v1.
        let mut v2_body = vec![];
        write_tlv(&mut v2_body, tag::INTEGER, &[1]);
        write_ec_algorithm(&mut v2_body, Curve::P256);
        let mut inner = vec![];
        write_tlv(&mut inner, tag::INTEGER, &[1]);
        write_tlv(&mut inner, tag::OCTET_STRING, &d);
        write_tlv(&mut v2_body, tag::OCTET_STRING, &tlv(tag::SEQUENCE, &inner));
        let mut outer_pk = vec![0];
        outer_pk.extend_from_slice(&point);
        write_tlv(&mut v2_body, tag::CONTEXT_1_PRIMITIVE, &outer_pk);
        let (k, p) = pkcs8_decode(&tlv(tag::SEQUENCE, &v2_body)).unwrap();
        assert_eq!(k.d_bytes(), &d[..]);
        assert_eq!(p.as_ref(), Some(&public));
        // Corrupted outer publicKey (off-curve) and mismatched valid outer publicKey both fail.
        let mut bad_v2 = v2_body.clone();
        *bad_v2.last_mut().unwrap() ^= 1;
        assert_eq!(pkcs8_decode(&tlv(tag::SEQUENCE, &bad_v2)).unwrap_err(), EcError::Invalid);
        let mut wrong_v2 = vec![];
        write_tlv(&mut wrong_v2, tag::INTEGER, &[1]);
        write_ec_algorithm(&mut wrong_v2, Curve::P256);
        write_tlv(&mut wrong_v2, tag::OCTET_STRING, &tlv(tag::SEQUENCE, &inner));
        let mut wrong_pk = vec![0];
        wrong_pk.extend_from_slice(&other.to_sec1());
        write_tlv(&mut wrong_v2, tag::CONTEXT_1_PRIMITIVE, &wrong_pk);
        assert_eq!(pkcs8_decode(&tlv(tag::SEQUENCE, &wrong_v2)).unwrap_err(), EcError::Invalid);
        // Outer publicKey [1] is forbidden on version 0.
        let mut bad_v1 = vec![];
        write_tlv(&mut bad_v1, tag::INTEGER, &[0]);
        write_ec_algorithm(&mut bad_v1, Curve::P256);
        write_tlv(&mut bad_v1, tag::OCTET_STRING, &tlv(tag::SEQUENCE, &inner));
        write_tlv(&mut bad_v1, tag::CONTEXT_1_PRIMITIVE, &outer_pk);
        assert_eq!(pkcs8_decode(&tlv(tag::SEQUENCE, &bad_v1)).unwrap_err(), EcError::Invalid);
        // Wrong curve length for the algorithm.
        assert!(pkcs8_decode(&build_pkcs8(Curve::P384, 0, &d, None, Some(&point))).is_err());
        // Trailing garbage.
        let mut p8 = hex(P256_PKCS8);
        p8.push(0);
        assert!(pkcs8_decode(&p8).is_err());
    }

    #[test]
    fn generated_keys_roundtrip() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut rng = |buf: &mut [u8]| {
            for b in buf.iter_mut() {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                *b = (state >> 56) as u8;
            }
            true
        };
        for curve in [Curve::P256, Curve::P384] {
            let (key, public) = super::super::ec::generate(curve, &mut rng).unwrap();
            let p8 = pkcs8_encode(&key, &public);
            let (k2, p2) = pkcs8_decode(&p8).unwrap();
            assert_eq!(k2.d_bytes(), key.d_bytes());
            assert_eq!(p2.as_ref(), Some(&public));
            assert_eq!(spki_decode(&spki_encode(&public)).unwrap(), public);
        }
    }

    #[test]
    fn reader_primitives() {
        let mut r = Reader::new(&[0x02, 0x01, 0x00, 0x02, 0x02, 0x00, 0x80, 0x02, 0x01, 0x80]);
        assert_eq!(r.read_unsigned_integer().unwrap(), &[0]);
        assert_eq!(r.read_unsigned_integer().unwrap(), &[0x80]);
        assert!(r.read_unsigned_integer().is_err()); // negative
        assert!(Reader::new(&[0x02, 0x02, 0x00, 0x7f]).read_unsigned_integer().is_err());
        assert!(Reader::new(&[0x02, 0x00]).read_unsigned_integer().is_err());
        assert!(Reader::new(&[0x1f, 0x01, 0x00]).read_any().is_err());
        assert!(Reader::new(&[0x04, 0x82, 0x00, 0x80]).read_any().is_err());
        // Non-minimal OID subidentifier (leading 0x80) and truncated OID.
        assert!(Reader::new(&[0x06, 0x03, 0x2a, 0x80, 0x01]).read_oid().is_err());
        assert!(Reader::new(&[0x06, 0x02, 0x2a, 0x81]).read_oid().is_err());
        assert!(Reader::new(&[0x06, 0x00]).read_oid().is_err());
        assert_eq!(Reader::new(&[0x06, 0x03, 0x81, 0x80, 0x01]).read_oid().unwrap(), &[0x81, 0x80, 0x01]);
        let mut out = vec![];
        write_unsigned_integer(&mut out, &[0, 0, 0x80, 1]);
        assert_eq!(out, [0x02, 0x03, 0x00, 0x80, 0x01]);
        let mut out = vec![];
        write_unsigned_integer(&mut out, &[]);
        assert_eq!(out, [0x02, 0x01, 0x00]);
        let big = tlv(tag::OCTET_STRING, &[0xaa; 300]);
        assert_eq!(&big[..4], &[0x04, 0x82, 0x01, 0x2c]);
        let mut r = Reader::new(&big);
        assert_eq!(r.read(tag::OCTET_STRING).unwrap().len(), 300);
        r.finish().unwrap();
    }
}
