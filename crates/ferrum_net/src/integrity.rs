//! Subresource Integrity. Match the strongest supported digest of the
//! response body after transfer/content decoding and before charset decoding.
use crate::{Sha2, base64};

pub(crate) fn entry(token: &str) -> Option<(Sha2, &str)> {
    let bare = token.split('?').next()?;
    let (alg, digest) = bare.split_once('-')?;
    let hash = Sha2::parse(alg)?;
    if digest.is_empty() {
        return None;
    }
    Some((hash, digest))
}

fn valid(value: &str) -> bool {
    let core = value.trim_end_matches('=');
    !core.is_empty()
        && value.len() - core.len() <= 2
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'))
}

fn digest_matches(value: &str, actual: &[u8]) -> bool {
    value.len() <= actual.len().div_ceil(3) * 4
        && valid(value)
        && base64::decode(value).is_ok_and(|bytes| bytes == actual)
}

pub fn verify_integrity(metadata: &str, data: &[u8]) -> bool {
    let tokens = || metadata.split_ascii_whitespace().filter_map(entry);
    let Some(hash) = tokens().map(|(alg, _)| alg).max() else {
        return true;
    };
    let actual = hash.hash(data);
    tokens().any(|(alg, digest)| alg == hash && digest_matches(digest, &actual))
}

pub(crate) fn hash_source(expr: &str) -> Option<(Sha2, &str)> {
    let (alg, digest) = entry(expr.strip_prefix('\'')?.strip_suffix('\'')?)?;
    valid(digest).then_some((alg, digest))
}

pub(crate) fn inline_hash(sources: &[String], body: &str) -> bool {
    let mut cache: [Option<Vec<u8>>; 3] = Default::default();
    sources
        .iter()
        .filter_map(|s| hash_source(s))
        .any(|(alg, value)| {
            let bytes = cache[alg as usize].get_or_insert_with(|| alg.hash(body.as_bytes()));
            digest_matches(value, bytes)
        })
}

pub(crate) fn pins_all(sources: &[String], metadata: &str) -> bool {
    let mut any = false;
    for (hash, digest) in metadata.split_ascii_whitespace().filter_map(entry) {
        // An SRI match alone does not grant script permission. Each supplied
        // supported digest must also appear in this policy's source list.
        if !valid(digest)
            || !sources
                .iter()
                .filter_map(|s| hash_source(s))
                .any(|(h, v)| h == hash && v == digest)
        {
            return false;
        }
        any = true;
    }
    any
}

#[test]
fn strongest_supported_hash_only_and_multiple_candidates() {
    let data = b"abc";
    let value =
        |hash: Sha2, body: &[u8]| format!("{}-{}", hash.name(), base64::encode(&hash.hash(body)));
    let a = value(Sha2::Sha256, data);
    let b = value(Sha2::Sha512, b"wrong");
    let c = value(Sha2::Sha512, data);
    assert!(verify_integrity(&a, data));
    assert!(!verify_integrity(&a, b"modified"));
    assert!(!verify_integrity(&format!("{a} {b}"), data));
    assert!(verify_integrity(&format!("{a} {b} {c}"), data));
    assert!(verify_integrity(
        &c.replace('+', "-").replace('/', "_"),
        data
    ));
    assert!(verify_integrity("unsupported-123", data));
    assert!(!verify_integrity("sha256-invalid", data));
}
