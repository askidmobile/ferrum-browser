//! W3C Web Cryptography API: `Crypto`, `SubtleCrypto`, and `CryptoKey`.
//!
//! All cryptographic primitives are pure Rust with zero external crates:
//! - SHA-1 / SHA-256 / SHA-384 / SHA-512, HMAC, PBKDF2, HKDF (`hash`)
//! - Bitsliced AES-128/192/256 and CBC / CTR / GCM / KW (`aes`)
//! - Constant-time NIST P-256 / P-384 ECDSA and ECDH (`ec`)
//! - Strict DER SubjectPublicKeyInfo and PKCS#8 (`der`)
//! - Strict base64url JWK import/export (`jwk`)

mod aes;
mod der;
mod ec;
mod hash;
mod jwk;

use crate::{
    JsRuntime, JsVal, ObjId,
    interrupt::Interrupt,
    value::{ObjectKind, PromiseState, TypedKind},
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
};

use aes::Aes;
use ec::{Curve, EcError, PrivateKey, PublicKey};
use hash::{Hash, wipe};

type ResultVal = Result<JsVal, JsVal>;

// Canonical KeyUsage bitmask (W3C WebCrypto §13.1 order).
pub(crate) const USAGE_ENCRYPT: u8 = 1 << 0;
pub(crate) const USAGE_DECRYPT: u8 = 1 << 1;
pub(crate) const USAGE_SIGN: u8 = 1 << 2;
pub(crate) const USAGE_VERIFY: u8 = 1 << 3;
pub(crate) const USAGE_DERIVE_KEY: u8 = 1 << 4;
pub(crate) const USAGE_DERIVE_BITS: u8 = 1 << 5;
pub(crate) const USAGE_WRAP_KEY: u8 = 1 << 6;
pub(crate) const USAGE_UNWRAP_KEY: u8 = 1 << 7;

const USAGE_TABLE: [(u8, &str); 8] = [
    (USAGE_ENCRYPT, "encrypt"),
    (USAGE_DECRYPT, "decrypt"),
    (USAGE_SIGN, "sign"),
    (USAGE_VERIFY, "verify"),
    (USAGE_DERIVE_KEY, "deriveKey"),
    (USAGE_DERIVE_BITS, "deriveBits"),
    (USAGE_WRAP_KEY, "wrapKey"),
    (USAGE_UNWRAP_KEY, "unwrapKey"),
];

const MAX_HMAC_KEY_BITS: usize = 1_048_576; // 128 KiB
const MAX_PBKDF2_ITERATIONS: u32 = 100_000_000;
const MAX_DERIVED_BYTES: usize = 1_048_576; // 1 MiB
const MAX_CRYPTO_WORKERS: usize = 8;
const MAX_PENDING_CRYPTO_JOBS: usize = 64;

static ACTIVE_CRYPTO_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct WorkerPermit;

impl WorkerPermit {
    fn try_acquire() -> Option<Self> {
        ACTIVE_CRYPTO_WORKERS
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                (n < MAX_CRYPTO_WORKERS).then_some(n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        ACTIVE_CRYPTO_WORKERS.fetch_sub(1, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
enum DerivedKeySpec {
    Aes { mode: AesMode, length: u16 },
    Hmac { hash: Hash, length: usize },
    Pbkdf2,
    Hkdf,
}

enum DeriveTarget {
    Bits,
    Key {
        spec: DerivedKeySpec,
        extractable: bool,
        usages: u8,
    },
}

struct PendingCryptoJob {
    promise: ObjId,
    target: DeriveTarget,
}

struct Pbkdf2Work {
    id: u64,
    hash: Hash,
    password: SecretBytes,
    salt: Vec<u8>,
    iterations: u32,
    byte_len: usize,
    interrupt: Option<(Interrupt, u64)>,
}

impl Pbkdf2Work {
    fn is_interrupted(&self) -> bool {
        self.interrupt
            .as_ref()
            .is_some_and(|(ctrl, ver)| ctrl.version() != *ver)
    }
}

struct CryptoWorkResult {
    id: u64,
    output: Result<Option<Vec<u8>>, ()>,
}

pub(crate) struct CryptoJobs {
    cancel: Arc<AtomicBool>,
    pending: HashMap<u64, PendingCryptoJob>,
    queued: VecDeque<Pbkdf2Work>,
    done_tx: Option<mpsc::Sender<CryptoWorkResult>>,
    done_rx: Option<mpsc::Receiver<CryptoWorkResult>>,
    next_id: u64,
}

impl Default for CryptoJobs {
    fn default() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            pending: HashMap::new(),
            queued: VecDeque::new(),
            done_tx: None,
            done_rx: None,
            next_id: 1,
        }
    }
}

impl Drop for CryptoJobs {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.queued.clear();
    }
}

impl CryptoJobs {
    pub(crate) fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        for job in self.pending.values() {
            mark(job.promise);
        }
    }

    fn enqueue_pbkdf2(
        &mut self,
        promise: ObjId,
        target: DeriveTarget,
        hash: Hash,
        password: SecretBytes,
        salt: Vec<u8>,
        iterations: u32,
        byte_len: usize,
    ) -> Result<(), ()> {
        if self.pending.len() >= MAX_PENDING_CRYPTO_JOBS {
            return Err(());
        }
        if self.done_tx.is_none() {
            let (tx, rx) = mpsc::channel();
            self.done_tx = Some(tx);
            self.done_rx = Some(rx);
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.pending.insert(id, PendingCryptoJob { promise, target });
        self.queued.push_back(Pbkdf2Work {
            id,
            hash,
            password,
            salt,
            iterations,
            byte_len,
            interrupt: crate::interrupt::current(),
        });
        self.pump_queue();
        Ok(())
    }

    fn pump_queue(&mut self) {
        let Some(tx) = self.done_tx.as_ref() else {
            return;
        };
        while let Some(front) = self.queued.front() {
            if self.cancel.load(Ordering::Acquire) || front.is_interrupted() {
                let work = self.queued.pop_front().unwrap();
                let _ = tx.send(CryptoWorkResult {
                    id: work.id,
                    output: Ok(None),
                });
                continue;
            }
            let Some(permit) = WorkerPermit::try_acquire() else {
                break;
            };
            let work = self.queued.pop_front().unwrap();
            let cancel = Arc::clone(&self.cancel);
            let done_tx = tx.clone();
            let id = work.id;
            let spawned = std::thread::Builder::new()
                .name("ferrum-pbkdf2".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    let permit = permit;
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        hash::pbkdf2_cancellable(
                            work.hash,
                            work.password.as_slice(),
                            &work.salt,
                            work.iterations,
                            work.byte_len,
                            || cancel.load(Ordering::Acquire) || work.is_interrupted(),
                        )
                    }))
                    .map_err(|_| ());
                    drop(work);
                    drop(permit);
                    let _ = done_tx.send(CryptoWorkResult { id, output: res });
                });
            if spawned.is_err() {
                let _ = tx.send(CryptoWorkResult {
                    id,
                    output: Err(()),
                });
            }
        }
    }
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    tick_inner(rt, f64::INFINITY, 64, false)
}

pub(crate) fn tick_budgeted(rt: &mut JsRuntime, deadline: f64, max_jobs: usize) -> bool {
    tick_inner(rt, deadline, max_jobs.max(1), true)
}

fn tick_inner(rt: &mut JsRuntime, deadline: f64, max_jobs: usize, respect_yield: bool) -> bool {
    if !rt.crypto_jobs.busy() {
        return false;
    }
    rt.crypto_jobs.pump_queue();
    let mut settled = false;
    for _ in 0..max_jobs {
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (settled
                && ((respect_yield && crate::interrupt::yield_requested())
                    || rt.now_ms() >= deadline))
        {
            break;
        }
        let Some(res) = rt
            .crypto_jobs
            .done_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        else {
            break;
        };
        let Some(job) = rt.crypto_jobs.pending.remove(&res.id) else {
            if let Ok(Some(mut bytes)) = res.output {
                wipe(&mut bytes);
            }
            continue;
        };
        settled = true;
        match res.output {
            Ok(Some(bytes)) => match job.target {
                DeriveTarget::Bits => {
                    let val = crate::blob::buffer(rt, bytes);
                    rt.settle_promise(job.promise, val, false);
                }
                DeriveTarget::Key {
                    spec,
                    extractable,
                    usages,
                } => {
                    let key = build_derived_key(rt, spec, bytes, extractable, usages);
                    rt.settle_promise(job.promise, JsVal::Object(key), false);
                }
            },
            Ok(None) => {
                let err = dom_err(rt, "AbortError", "PBKDF2 operation was cancelled");
                rt.settle_promise(job.promise, err, true);
            }
            Err(()) => {
                let err = dom_err(rt, "OperationError", "PBKDF2 background worker failed");
                rt.settle_promise(job.promise, err, true);
            }
        }
    }
    if settled {
        rt.crypto_jobs.pump_queue();
    }
    settled
}

/// Retains only the leading `bit_len` bits of an HMAC key (W3C WebCrypto §29.4).
fn normalize_hmac_key_bits(raw: &mut [u8], bit_len: usize) {
    let rem = bit_len % 8;
    if rem != 0
        && let Some(last) = raw.last_mut()
    {
        *last &= 0xffu8 << (8 - rem);
    }
}

#[derive(Clone)]
pub(crate) struct SecretBytes(Vec<u8>);

impl SecretBytes {
    fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyType {
    Secret,
    Public,
    Private,
}

impl KeyType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AesMode {
    Ctr,
    Cbc,
    Gcm,
    Kw,
}

impl AesMode {
    fn name(self) -> &'static str {
        match self {
            Self::Ctr => "AES-CTR",
            Self::Cbc => "AES-CBC",
            Self::Gcm => "AES-GCM",
            Self::Kw => "AES-KW",
        }
    }
    fn jwk_alg(self, bits: u16) -> Option<&'static str> {
        Some(match (self, bits) {
            (Self::Ctr, 128) => "A128CTR",
            (Self::Ctr, 192) => "A192CTR",
            (Self::Ctr, 256) => "A256CTR",
            (Self::Cbc, 128) => "A128CBC",
            (Self::Cbc, 192) => "A192CBC",
            (Self::Cbc, 256) => "A256CBC",
            (Self::Gcm, 128) => "A128GCM",
            (Self::Gcm, 192) => "A192GCM",
            (Self::Gcm, 256) => "A256GCM",
            (Self::Kw, 128) => "A128KW",
            (Self::Kw, 192) => "A192KW",
            (Self::Kw, 256) => "A256KW",
            _ => return None,
        })
    }
    fn allowed_usages(self) -> u8 {
        match self {
            Self::Kw => USAGE_WRAP_KEY | USAGE_UNWRAP_KEY,
            Self::Ctr | Self::Cbc | Self::Gcm => {
                USAGE_ENCRYPT | USAGE_DECRYPT | USAGE_WRAP_KEY | USAGE_UNWRAP_KEY
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyAlgorithm {
    Hmac { hash: Hash, length: usize },
    Aes { mode: AesMode, length: u16 },
    Pbkdf2,
    Hkdf,
    Ecdsa { curve: Curve },
    Ecdh { curve: Curve },
}

impl KeyAlgorithm {
    fn name(&self) -> &'static str {
        match self {
            Self::Hmac { .. } => "HMAC",
            Self::Aes { mode, .. } => mode.name(),
            Self::Pbkdf2 => "PBKDF2",
            Self::Hkdf => "HKDF",
            Self::Ecdsa { .. } => "ECDSA",
            Self::Ecdh { .. } => "ECDH",
        }
    }
}

#[derive(Clone)]
pub(crate) enum KeyMaterial {
    Secret(SecretBytes),
    EcPublic(PublicKey),
    EcPrivate(PrivateKey),
}

#[derive(Clone)]
pub struct CryptoKeyData {
    pub(crate) key_type: KeyType,
    pub(crate) extractable: bool,
    pub(crate) algorithm: KeyAlgorithm,
    pub(crate) usages: u8,
    pub(crate) material: KeyMaterial,
}

impl CryptoKeyData {
    pub(crate) fn byte_size(&self) -> usize {
        match &self.material {
            KeyMaterial::Secret(s) => s.as_slice().len(),
            KeyMaterial::EcPublic(p) => p.curve().field_len() * 2 + 1,
            KeyMaterial::EcPrivate(p) => p.d_bytes().len(),
        }
    }
}

/// Wire-serializable form of `CryptoKeyData` for `[Serializable]` structured
/// clone (both in-process workers and IPC / IndexedDB).
#[derive(Clone)]
pub(crate) struct SerializedCryptoKey {
    pub(crate) key_type: u8,
    pub(crate) extractable: bool,
    pub(crate) usages: u8,
    pub(crate) alg_kind: u8,
    pub(crate) alg_param: u32,
    pub(crate) material: Vec<u8>,
}

impl Drop for SerializedCryptoKey {
    fn drop(&mut self) {
        wipe(&mut self.material);
    }
}

ferrum_platform::wire_fields!(SerializedCryptoKey {
    key_type,
    extractable,
    usages,
    alg_kind,
    alg_param,
    material
});

const ALG_HMAC_SHA1: u8 = 1;
const ALG_HMAC_SHA256: u8 = 2;
const ALG_HMAC_SHA384: u8 = 3;
const ALG_HMAC_SHA512: u8 = 4;
const ALG_AES_CTR: u8 = 5;
const ALG_AES_CBC: u8 = 6;
const ALG_AES_GCM: u8 = 7;
const ALG_AES_KW: u8 = 8;
const ALG_PBKDF2: u8 = 9;
const ALG_HKDF: u8 = 10;
const ALG_ECDSA_P256: u8 = 11;
const ALG_ECDSA_P384: u8 = 12;
const ALG_ECDH_P256: u8 = 13;
const ALG_ECDH_P384: u8 = 14;

impl SerializedCryptoKey {
    pub(crate) fn from_key(key: &CryptoKeyData) -> Self {
        let key_type = match key.key_type {
            KeyType::Secret => 0,
            KeyType::Public => 1,
            KeyType::Private => 2,
        };
        let (alg_kind, alg_param) = match key.algorithm {
            KeyAlgorithm::Hmac { hash, length } => (
                match hash {
                    Hash::Sha1 => ALG_HMAC_SHA1,
                    Hash::Sha256 => ALG_HMAC_SHA256,
                    Hash::Sha384 => ALG_HMAC_SHA384,
                    Hash::Sha512 => ALG_HMAC_SHA512,
                },
                length as u32,
            ),
            KeyAlgorithm::Aes { mode, length } => (
                match mode {
                    AesMode::Ctr => ALG_AES_CTR,
                    AesMode::Cbc => ALG_AES_CBC,
                    AesMode::Gcm => ALG_AES_GCM,
                    AesMode::Kw => ALG_AES_KW,
                },
                u32::from(length),
            ),
            KeyAlgorithm::Pbkdf2 => (ALG_PBKDF2, 0),
            KeyAlgorithm::Hkdf => (ALG_HKDF, 0),
            KeyAlgorithm::Ecdsa { curve } => (
                match curve {
                    Curve::P256 => ALG_ECDSA_P256,
                    Curve::P384 => ALG_ECDSA_P384,
                },
                0,
            ),
            KeyAlgorithm::Ecdh { curve } => (
                match curve {
                    Curve::P256 => ALG_ECDH_P256,
                    Curve::P384 => ALG_ECDH_P384,
                },
                0,
            ),
        };
        let material = match &key.material {
            KeyMaterial::Secret(s) => s.as_slice().to_vec(),
            KeyMaterial::EcPublic(p) => p.to_sec1(),
            KeyMaterial::EcPrivate(p) => p.d_bytes().to_vec(),
        };
        Self {
            key_type,
            extractable: key.extractable,
            usages: key.usages,
            alg_kind,
            alg_param,
            material,
        }
    }

    pub(crate) fn to_key(&self) -> Option<CryptoKeyData> {
        let key_type = match self.key_type {
            0 => KeyType::Secret,
            1 => KeyType::Public,
            2 => KeyType::Private,
            _ => return None,
        };
        let (algorithm, material, allowed_usages, allow_empty) = match self.alg_kind {
            ALG_HMAC_SHA1 | ALG_HMAC_SHA256 | ALG_HMAC_SHA384 | ALG_HMAC_SHA512 => {
                if key_type != KeyType::Secret || self.material.is_empty() {
                    return None;
                }
                let max_bits = self.material.len().checked_mul(8)?;
                let len = self.alg_param as usize;
                if len == 0 || len > max_bits || len <= max_bits.saturating_sub(8) || len > MAX_HMAC_KEY_BITS {
                    return None;
                }
                let rem = len % 8;
                if rem != 0 && (self.material[self.material.len() - 1] & !(0xffu8 << (8 - rem))) != 0 {
                    return None;
                }
                let hash = match self.alg_kind {
                    ALG_HMAC_SHA1 => Hash::Sha1,
                    ALG_HMAC_SHA256 => Hash::Sha256,
                    ALG_HMAC_SHA384 => Hash::Sha384,
                    _ => Hash::Sha512,
                };
                (
                    KeyAlgorithm::Hmac { hash, length: len },
                    KeyMaterial::Secret(SecretBytes::new(self.material.clone())),
                    USAGE_SIGN | USAGE_VERIFY,
                    false,
                )
            }
            ALG_AES_CTR | ALG_AES_CBC | ALG_AES_GCM | ALG_AES_KW => {
                if key_type != KeyType::Secret {
                    return None;
                }
                let mode = match self.alg_kind {
                    ALG_AES_CTR => AesMode::Ctr,
                    ALG_AES_CBC => AesMode::Cbc,
                    ALG_AES_GCM => AesMode::Gcm,
                    _ => AesMode::Kw,
                };
                let length = u16::try_from(self.alg_param).ok()?;
                if !matches!(length, 128 | 192 | 256) || self.material.len() != (length as usize) / 8 {
                    return None;
                }
                (
                    KeyAlgorithm::Aes { mode, length },
                    KeyMaterial::Secret(SecretBytes::new(self.material.clone())),
                    mode.allowed_usages(),
                    false,
                )
            }
            ALG_PBKDF2 | ALG_HKDF => {
                if key_type != KeyType::Secret || self.extractable || self.alg_param != 0 {
                    return None;
                }
                let alg = if self.alg_kind == ALG_PBKDF2 {
                    KeyAlgorithm::Pbkdf2
                } else {
                    KeyAlgorithm::Hkdf
                };
                (
                    alg,
                    KeyMaterial::Secret(SecretBytes::new(self.material.clone())),
                    USAGE_DERIVE_KEY | USAGE_DERIVE_BITS,
                    false,
                )
            }
            ALG_ECDSA_P256 | ALG_ECDSA_P384 | ALG_ECDH_P256 | ALG_ECDH_P384 => {
                if self.alg_param != 0 {
                    return None;
                }
                let is_ecdsa = matches!(self.alg_kind, ALG_ECDSA_P256 | ALG_ECDSA_P384);
                let curve = if matches!(self.alg_kind, ALG_ECDSA_P256 | ALG_ECDH_P256) {
                    Curve::P256
                } else {
                    Curve::P384
                };
                let alg = if is_ecdsa {
                    KeyAlgorithm::Ecdsa { curve }
                } else {
                    KeyAlgorithm::Ecdh { curve }
                };
                match key_type {
                    KeyType::Public => {
                        let pk = PublicKey::from_sec1(curve, &self.material).ok()?;
                        let allowed = if is_ecdsa { USAGE_VERIFY } else { 0 };
                        (alg, KeyMaterial::EcPublic(pk), allowed, true)
                    }
                    KeyType::Private => {
                        let sk = PrivateKey::from_bytes(curve, &self.material).ok()?;
                        let allowed = if is_ecdsa {
                            USAGE_SIGN
                        } else {
                            USAGE_DERIVE_KEY | USAGE_DERIVE_BITS
                        };
                        (alg, KeyMaterial::EcPrivate(sk), allowed, false)
                    }
                    KeyType::Secret => return None,
                }
            }
            _ => return None,
        };
        if (self.usages & !allowed_usages) != 0 || (!allow_empty && self.usages == 0) {
            return None;
        }
        Some(CryptoKeyData {
            key_type,
            extractable: self.extractable,
            algorithm,
            usages: self.usages,
            material,
        })
    }
}

pub(crate) fn is_secure_context(rt: &JsRuntime) -> bool {
    rt.base_url.is_https() || rt.base_url.is_loopback() || rt.base_url.scheme == "file"
}

pub(crate) fn dom_err(rt: &mut JsRuntime, name: &str, message: &str) -> JsVal {
    crate::errors::dom(rt, name, message, None)
}

pub(crate) fn usage_names(mask: u8) -> Vec<&'static str> {
    USAGE_TABLE
        .iter()
        .filter_map(|&(bit, name)| ((mask & bit) != 0).then_some(name))
        .collect()
}

pub(crate) fn usages_mask_to_js_array(rt: &mut JsRuntime, mask: u8) -> ObjId {
    let items: Vec<JsVal> = usage_names(mask).into_iter().map(JsVal::str).collect();
    rt.alloc_array(items)
}

fn freeze_obj(rt: &mut JsRuntime, id: ObjId) {
    let _ = rt.lock_properties(&[JsVal::Object(id)], true);
}

fn build_algorithm_obj(rt: &mut JsRuntime, alg: &KeyAlgorithm) -> ObjId {
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(obj, "name", JsVal::str(alg.name()));
    match alg {
        KeyAlgorithm::Hmac { hash, length } => {
            let h = rt.alloc_plain_obj();
            rt.set_prop_raw(h, "name", JsVal::str(hash.name()));
            freeze_obj(rt, h);
            rt.set_prop_raw(obj, "hash", JsVal::Object(h));
            rt.set_prop_raw(obj, "length", JsVal::Number(*length as f64));
        }
        KeyAlgorithm::Aes { length, .. } => {
            rt.set_prop_raw(obj, "length", JsVal::Number(f64::from(*length)));
        }
        KeyAlgorithm::Ecdsa { curve } | KeyAlgorithm::Ecdh { curve } => {
            rt.set_prop_raw(obj, "namedCurve", JsVal::str(curve.name()));
        }
        KeyAlgorithm::Pbkdf2 | KeyAlgorithm::Hkdf => {}
    }
    freeze_obj(rt, obj);
    obj
}

pub(crate) fn alloc_crypto_key(rt: &mut JsRuntime, data: CryptoKeyData) -> ObjId {
    let algorithm = build_algorithm_obj(rt, &data.algorithm);
    let usages = usages_mask_to_js_array(rt, data.usages);
    freeze_obj(rt, usages);
    let proto = rt.dom_interfaces.get("CryptoKey").copied();
    rt.alloc_obj(
        proto,
        ObjectKind::CryptoKey {
            data: Arc::new(data),
            algorithm,
            usages,
        },
    )
}

fn illegal_ctor(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ResultVal {
    Err(rt.throw_str("TypeError: Illegal constructor"))
}

fn define_interface(rt: &mut JsRuntime, name: &'static str) -> ObjId {
    let proto = rt.alloc_plain_obj();
    rt.set_hidden(proto, "@@toStringTag", JsVal::str(name));
    let ctor = rt.alloc_native_fn(name, illegal_ctor);
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_prop_raw(proto, "constructor", JsVal::Object(ctor));
    rt.set_global(name, JsVal::Object(ctor));
    rt.dom_interfaces.insert(name, proto);
    proto
}

fn require_crypto(rt: &mut JsRuntime, this: &JsVal) -> Result<Option<ObjId>, JsVal> {
    if let JsVal::Object(id) = *this
        && let ObjectKind::Crypto(subtle) = rt.heap[id.0].kind
    {
        return Ok(subtle);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_subtle(rt: &mut JsRuntime, this: &JsVal) -> Result<(), JsVal> {
    if let JsVal::Object(id) = *this
        && matches!(rt.heap[id.0].kind, ObjectKind::SubtleCrypto)
    {
        return Ok(());
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_crypto_key_parts(
    rt: &mut JsRuntime,
    val: &JsVal,
) -> Result<(Arc<CryptoKeyData>, ObjId, ObjId), JsVal> {
    if let JsVal::Object(id) = *val
        && let ObjectKind::CryptoKey {
            data,
            algorithm,
            usages,
        } = &rt.heap[id.0].kind
    {
        return Ok((Arc::clone(data), *algorithm, *usages));
    }
    Err(rt.throw_str("TypeError: Expected CryptoKey"))
}

fn require_crypto_key(rt: &mut JsRuntime, val: &JsVal) -> Result<Arc<CryptoKeyData>, JsVal> {
    require_crypto_key_parts(rt, val).map(|(data, _, _)| data)
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let secure = is_secure_context(rt);

    let crypto_proto = define_interface(rt, "Crypto");
    rt.set_native_method(crypto_proto, "getRandomValues", crypto_get_random_values);
    rt.set_native_method(crypto_proto, "randomUUID", crypto_random_uuid);

    let subtle_obj = if secure {
        let key_proto = define_interface(rt, "CryptoKey");
        rt.native_getter(key_proto, "type", "get type", |rt, this, _| {
            let (data, _, _) = require_crypto_key_parts(rt, &this)?;
            Ok(JsVal::str(data.key_type.as_str()))
        });
        rt.native_getter(
            key_proto,
            "extractable",
            "get extractable",
            |rt, this, _| {
                let (data, _, _) = require_crypto_key_parts(rt, &this)?;
                Ok(JsVal::Bool(data.extractable))
            },
        );
        rt.native_getter(key_proto, "algorithm", "get algorithm", |rt, this, _| {
            let (_, algorithm, _) = require_crypto_key_parts(rt, &this)?;
            Ok(JsVal::Object(algorithm))
        });
        rt.native_getter(key_proto, "usages", "get usages", |rt, this, _| {
            let (_, _, usages) = require_crypto_key_parts(rt, &this)?;
            Ok(JsVal::Object(usages))
        });
        crate::web_apis::idl::finish(rt, "CryptoKey", None, 0, "", "");

        let subtle_proto = define_interface(rt, "SubtleCrypto");
        rt.set_native_method(subtle_proto, "encrypt", |rt, this, args| {
            let r = subtle_encrypt(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "decrypt", |rt, this, args| {
            let r = subtle_decrypt(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "sign", |rt, this, args| {
            let r = subtle_sign(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "verify", |rt, this, args| {
            let r = subtle_verify(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "digest", |rt, this, args| {
            let r = subtle_digest(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "generateKey", |rt, this, args| {
            let r = subtle_generate_key(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "deriveKey", |rt, this, args| {
            match subtle_derive_key(rt, &this, args) {
                Ok(promise) => Ok(promise),
                Err(err) => crate::blob::promise(rt, Err(err)),
            }
        });
        rt.set_native_method(subtle_proto, "deriveBits", |rt, this, args| {
            match subtle_derive_bits(rt, &this, args) {
                Ok(promise) => Ok(promise),
                Err(err) => crate::blob::promise(rt, Err(err)),
            }
        });
        rt.set_native_method(subtle_proto, "importKey", |rt, this, args| {
            let r = subtle_import_key(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "exportKey", |rt, this, args| {
            let r = subtle_export_key(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "wrapKey", |rt, this, args| {
            let r = subtle_wrap_key(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        rt.set_native_method(subtle_proto, "unwrapKey", |rt, this, args| {
            let r = subtle_unwrap_key(rt, &this, args);
            crate::blob::promise(rt, r)
        });
        crate::web_apis::idl::finish(rt, "SubtleCrypto", None, 0, "", "digest exportKey deriveBits");
        for (method, arity) in [
            ("encrypt", 3),
            ("decrypt", 3),
            ("sign", 3),
            ("verify", 4),
            ("generateKey", 3),
            ("deriveKey", 5),
            ("importKey", 5),
            ("wrapKey", 4),
            ("unwrapKey", 7),
        ] {
            if let Some(JsVal::Object(op)) =
                rt.heap[subtle_proto.0].props.get(method).map(|s| s.value.clone())
            {
                rt.heap[op.0].native_length = arity;
            }
        }

        rt.native_getter(crypto_proto, "subtle", "get subtle", |rt, this, _| {
            let subtle = require_crypto(rt, &this)?;
            Ok(subtle.map_or(JsVal::Undefined, JsVal::Object))
        });

        Some(rt.alloc_obj(Some(subtle_proto), ObjectKind::SubtleCrypto))
    } else {
        None
    };

    crate::web_apis::idl::finish(rt, "Crypto", None, 0, "getRandomValues", "");

    let crypto = rt.alloc_obj(Some(crypto_proto), ObjectKind::Crypto(subtle_obj));
    rt.set_global("crypto", JsVal::Object(crypto));
}

fn crypto_get_random_values(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    require_crypto(rt, &this)?;
    let Some(target) = args.first().cloned() else {
        return Err(rt.throw_str("TypeError: crypto.getRandomValues requires a TypedArray"));
    };
    if let JsVal::Object(oid) = &target
        && let Some((kind, buffer, byte_offset, length)) = rt.typed_info(*oid)
    {
        if matches!(
            kind,
            TypedKind::Float16 | TypedKind::Float32 | TypedKind::Float64
        ) {
            return Err(dom_err(
                rt,
                "TypeMismatchError",
                "getRandomValues requires an integer TypedArray",
            ));
        }
        let len = length.saturating_mul(kind.bytes_per_element());
        if len > 65_536 {
            return Err(dom_err(
                rt,
                "QuotaExceededError",
                "getRandomValues byteLength exceeds 65536",
            ));
        }
        rt.require_mutable(&buffer)?;
        let mut bytes = vec![0u8; len];
        ferrum_platform::secure_random(&mut bytes)
            .map_err(|_| dom_err(rt, "OperationError", "CSPRNG failure"))?;
        buffer.write(byte_offset, &bytes);
        wipe(&mut bytes);
        Ok(target)
    } else {
        Err(dom_err(
            rt,
            "TypeMismatchError",
            "getRandomValues requires an integer TypedArray",
        ))
    }
}

fn crypto_random_uuid(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    require_crypto(rt, &this)?;
    let mut b = [0u8; 16];
    ferrum_platform::secure_random(&mut b)
        .map_err(|_| dom_err(rt, "OperationError", "CSPRNG failure"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(JsVal::str(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )))
}

// ============================================================================
// WebIDL Argument Extraction Helpers
// ============================================================================

fn require_args<'a>(
    rt: &mut JsRuntime,
    args: &'a [JsVal],
    min: usize,
    op: &str,
) -> Result<&'a [JsVal], JsVal> {
    if args.len() < min {
        return Err(rt.throw_str(&format!(
            "TypeError: Failed to execute '{op}' on 'SubtleCrypto': {min} arguments required"
        )));
    }
    Ok(args)
}

/// Strict WebIDL `BufferSource` (rejects SharedArrayBuffer / views over SAB;
/// returns empty vec for detached ArrayBuffer/views per WebIDL §3.2.28).
fn buffer_source(rt: &mut JsRuntime, val: &JsVal, label: &str) -> Result<Vec<u8>, JsVal> {
    let JsVal::Object(oid) = *val else {
        return Err(rt.throw_str(&format!("TypeError: {label} must be a BufferSource")));
    };
    match &rt.heap[oid.0].kind {
        ObjectKind::ArrayBuffer(buf) => {
            if buf.block().is_some() {
                return Err(rt.throw_str(&format!(
                    "TypeError: {label} cannot be a SharedArrayBuffer"
                )));
            }
            if rt.buffer_limits(buf).detached {
                return Ok(Vec::new());
            }
            Ok(buf.copy(0..buf.len()))
        }
        ObjectKind::TypedArray { kind, view } => {
            if view.buffer.block().is_some() {
                return Err(rt.throw_str(&format!(
                    "TypeError: {label} cannot be backed by a SharedArrayBuffer"
                )));
            }
            let Some(avail) = rt.view_bytes(view) else {
                return Ok(Vec::new());
            };
            let width = kind.bytes_per_element();
            let n = avail / width * width;
            Ok(view.buffer.copy(view.byte_offset..view.byte_offset + n))
        }
        ObjectKind::DataView { view } => {
            if view.buffer.block().is_some() {
                return Err(rt.throw_str(&format!(
                    "TypeError: {label} cannot be backed by a SharedArrayBuffer"
                )));
            }
            let Some(n) = rt.view_bytes(view) else {
                return Ok(Vec::new());
            };
            Ok(view.buffer.copy(view.byte_offset..view.byte_offset + n))
        }
        _ => Err(rt.throw_str(&format!("TypeError: {label} must be a BufferSource"))),
    }
}

/// WebIDL `[EnforceRange]` unsigned integer conversion (`0..=max`).
fn enforce_range(rt: &mut JsRuntime, val: &JsVal, max: u64, label: &str) -> Result<u64, JsVal> {
    let n = rt.number_checked(val)?;
    if !n.is_finite() {
        return Err(rt.throw_str(&format!("TypeError: {label} is out of range")));
    }
    let t = n.trunc();
    if t < 0.0 || t > max as f64 {
        return Err(rt.throw_str(&format!("TypeError: {label} is out of range")));
    }
    Ok(t as u64)
}

fn alg_name(rt: &mut JsRuntime, val: &JsVal) -> Result<(String, Option<JsVal>), JsVal> {
    if let JsVal::Object(_) = val {
        let name_val = rt.get_prop(val, "name")?;
        if matches!(name_val, JsVal::Undefined) {
            return Err(rt.throw_str("TypeError: Algorithm dictionary requires 'name'"));
        }
        let name = rt.checked_text(&name_val)?.to_string();
        Ok((name, Some(val.clone())))
    } else {
        let name = rt.checked_text(val)?.to_string();
        Ok((name, None))
    }
}

fn require_alg_obj(rt: &mut JsRuntime, obj: Option<JsVal>, name: &str) -> Result<JsVal, JsVal> {
    obj.ok_or_else(|| rt.throw_str(&format!("TypeError: {name} requires an algorithm dictionary")))
}

fn parse_hash_identifier(rt: &mut JsRuntime, val: &JsVal) -> Result<Hash, JsVal> {
    let (name, _) = alg_name(rt, val)?;
    Hash::from_name(&name)
        .ok_or_else(|| dom_err(rt, "NotSupportedError", &format!("Unsupported hash '{name}'")))
}

fn require_hash_prop(rt: &mut JsRuntime, obj: &JsVal) -> Result<Hash, JsVal> {
    let v = rt.get_prop(obj, "hash")?;
    if matches!(v, JsVal::Undefined) {
        return Err(rt.throw_str("TypeError: Missing required 'hash' algorithm"));
    }
    parse_hash_identifier(rt, &v)
}

fn require_curve_prop(rt: &mut JsRuntime, obj: &JsVal) -> Result<Curve, JsVal> {
    let v = rt.get_prop(obj, "namedCurve")?;
    if matches!(v, JsVal::Undefined) {
        return Err(rt.throw_str("TypeError: Missing required 'namedCurve'"));
    }
    let name = rt.checked_text(&v)?.to_string();
    Curve::from_name(&name).ok_or_else(|| {
        dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported namedCurve '{name}'"),
        )
    })
}

fn parse_key_format(rt: &mut JsRuntime, val: &JsVal) -> Result<&'static str, JsVal> {
    let s = rt.checked_text(val)?.to_string();
    match s.as_str() {
        "raw" => Ok("raw"),
        "pkcs8" => Ok("pkcs8"),
        "spki" => Ok("spki"),
        "jwk" => Ok("jwk"),
        _ => Err(rt.throw_str(&format!("TypeError: Invalid KeyFormat '{s}'"))),
    }
}

fn parse_key_usages(rt: &mut JsRuntime, val: &JsVal) -> Result<u8, JsVal> {
    let items = rt.iterable_to_vec(val)?;
    let mut mask = 0u8;
    for item in items {
        let s = rt.checked_text(&item)?.to_string();
        let bit = match s.as_str() {
            "encrypt" => USAGE_ENCRYPT,
            "decrypt" => USAGE_DECRYPT,
            "sign" => USAGE_SIGN,
            "verify" => USAGE_VERIFY,
            "deriveKey" => USAGE_DERIVE_KEY,
            "deriveBits" => USAGE_DERIVE_BITS,
            "wrapKey" => USAGE_WRAP_KEY,
            "unwrapKey" => USAGE_UNWRAP_KEY,
            _ => return Err(rt.throw_str(&format!("TypeError: Invalid KeyUsage '{s}'"))),
        };
        mask |= bit;
    }
    Ok(mask)
}

fn check_usages(
    rt: &mut JsRuntime,
    usages: u8,
    allowed: u8,
    allow_empty: bool,
) -> Result<(), JsVal> {
    if (usages & !allowed) != 0 {
        return Err(dom_err(
            rt,
            "SyntaxError",
            "Key usages contain an unsupported usage for this algorithm",
        ));
    }
    if !allow_empty && usages == 0 {
        return Err(dom_err(rt, "SyntaxError", "Key usages cannot be empty"));
    }
    Ok(())
}

fn parse_aes_mode(upper: &str) -> Option<AesMode> {
    match upper {
        "AES-CTR" => Some(AesMode::Ctr),
        "AES-CBC" => Some(AesMode::Cbc),
        "AES-GCM" => Some(AesMode::Gcm),
        "AES-KW" => Some(AesMode::Kw),
        _ => None,
    }
}

fn check_key_alg_and_usage(
    rt: &mut JsRuntime,
    alg_upper: &str,
    key: &CryptoKeyData,
    required_usage: u8,
) -> Result<(), JsVal> {
    if !key.algorithm.name().eq_ignore_ascii_case(alg_upper) {
        return Err(dom_err(
            rt,
            "InvalidAccessError",
            "Key algorithm does not match requested operation",
        ));
    }
    if (key.usages & required_usage) == 0 {
        return Err(dom_err(
            rt,
            "InvalidAccessError",
            "Key usages do not permit this operation",
        ));
    }
    Ok(())
}

fn random_bytes(rt: &mut JsRuntime, len: usize) -> Result<Vec<u8>, JsVal> {
    let mut out = vec![0u8; len];
    ferrum_platform::secure_random(&mut out)
        .map_err(|_| dom_err(rt, "OperationError", "CSPRNG failure"))?;
    Ok(out)
}

fn ec_err(rt: &mut JsRuntime, err: EcError, op_err: bool) -> JsVal {
    if op_err {
        return match err {
            EcError::Unsupported => dom_err(rt, "NotSupportedError", "Unsupported elliptic curve"),
            EcError::Rng => dom_err(rt, "OperationError", "CSPRNG failure"),
            EcError::Invalid => dom_err(rt, "OperationError", "Elliptic curve operation failed"),
        };
    }
    // During importKey, namedCurve has already been validated; any remaining
    // DER/OID/point/scalar failure comes from invalid keyData -> DataError.
    dom_err(rt, "DataError", "Invalid elliptic curve key data")
}

// ============================================================================
// SubtleCrypto.digest
// ============================================================================

fn subtle_digest(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 2, "digest")?;
    let hash = parse_hash_identifier(rt, &args[0])?;
    let data = buffer_source(rt, &args[1], "data")?;
    Ok(crate::blob::buffer(rt, hash.digest(&data)))
}

// ============================================================================
// SubtleCrypto.encrypt / decrypt
// ============================================================================

fn aes_cipher_for_key(rt: &mut JsRuntime, key: &CryptoKeyData) -> Result<Aes, JsVal> {
    let KeyMaterial::Secret(ref bytes) = key.material else {
        return Err(dom_err(rt, "InvalidAccessError", "Expected secret AES key"));
    };
    Aes::new(bytes.as_slice())
        .ok_or_else(|| dom_err(rt, "OperationError", "Invalid AES key length"))
}

fn run_aes_encrypt(
    rt: &mut JsRuntime,
    mode: AesMode,
    alg_obj: Option<JsVal>,
    key: &CryptoKeyData,
    data: &[u8],
) -> Result<Vec<u8>, JsVal> {
    let cipher = aes_cipher_for_key(rt, key)?;
    match mode {
        AesMode::Gcm => {
            let obj = require_alg_obj(rt, alg_obj, "AES-GCM")?;
            let iv_val = rt.get_prop(&obj, "iv")?;
            let iv = buffer_source(rt, &iv_val, "iv")?;
            let aad_val = rt.get_prop(&obj, "additionalData")?;
            let aad = if matches!(aad_val, JsVal::Undefined) {
                Vec::new()
            } else {
                buffer_source(rt, &aad_val, "additionalData")?
            };
            let tag_val = rt.get_prop(&obj, "tagLength")?;
            let tag_bits = if matches!(tag_val, JsVal::Undefined) {
                128
            } else {
                enforce_range(rt, &tag_val, 255, "tagLength")? as usize
            };
            if !matches!(tag_bits, 32 | 64 | 96 | 104 | 112 | 120 | 128) {
                return Err(dom_err(rt, "OperationError", "Invalid AES-GCM tagLength"));
            }
            aes::gcm_encrypt(&cipher, &iv, &aad, data, tag_bits / 8)
                .ok_or_else(|| dom_err(rt, "OperationError", "AES-GCM encryption failed"))
        }
        AesMode::Cbc => {
            let obj = require_alg_obj(rt, alg_obj, "AES-CBC")?;
            let iv_val = rt.get_prop(&obj, "iv")?;
            let iv_vec = buffer_source(rt, &iv_val, "iv")?;
            let iv: [u8; 16] = iv_vec
                .try_into()
                .map_err(|_| dom_err(rt, "OperationError", "AES-CBC iv must be 16 bytes"))?;
            Ok(aes::cbc_encrypt(&cipher, &iv, data))
        }
        AesMode::Ctr => {
            let obj = require_alg_obj(rt, alg_obj, "AES-CTR")?;
            let ctr_val = rt.get_prop(&obj, "counter")?;
            let ctr_vec = buffer_source(rt, &ctr_val, "counter")?;
            let counter: [u8; 16] = ctr_vec
                .try_into()
                .map_err(|_| dom_err(rt, "OperationError", "AES-CTR counter must be 16 bytes"))?;
            let len_val = rt.get_prop(&obj, "length")?;
            if matches!(len_val, JsVal::Undefined) {
                return Err(rt.throw_str("TypeError: AES-CTR requires 'length'"));
            }
            let length = enforce_range(rt, &len_val, 255, "length")? as u32;
            aes::ctr(&cipher, &counter, length, data)
                .ok_or_else(|| dom_err(rt, "OperationError", "AES-CTR encryption failed"))
        }
        AesMode::Kw => aes::kw_wrap(&cipher, data)
            .ok_or_else(|| dom_err(rt, "OperationError", "AES-KW wrap failed")),
    }
}

fn run_aes_decrypt(
    rt: &mut JsRuntime,
    mode: AesMode,
    alg_obj: Option<JsVal>,
    key: &CryptoKeyData,
    data: &[u8],
) -> Result<Vec<u8>, JsVal> {
    let cipher = aes_cipher_for_key(rt, key)?;
    match mode {
        AesMode::Gcm => {
            let obj = require_alg_obj(rt, alg_obj, "AES-GCM")?;
            let iv_val = rt.get_prop(&obj, "iv")?;
            let iv = buffer_source(rt, &iv_val, "iv")?;
            let aad_val = rt.get_prop(&obj, "additionalData")?;
            let aad = if matches!(aad_val, JsVal::Undefined) {
                Vec::new()
            } else {
                buffer_source(rt, &aad_val, "additionalData")?
            };
            let tag_val = rt.get_prop(&obj, "tagLength")?;
            let tag_bits = if matches!(tag_val, JsVal::Undefined) {
                128
            } else {
                enforce_range(rt, &tag_val, 255, "tagLength")? as usize
            };
            if !matches!(tag_bits, 32 | 64 | 96 | 104 | 112 | 120 | 128) {
                return Err(dom_err(rt, "OperationError", "Invalid AES-GCM tagLength"));
            }
            aes::gcm_decrypt(&cipher, &iv, &aad, data, tag_bits / 8)
                .ok_or_else(|| dom_err(rt, "OperationError", "AES-GCM authentication failed"))
        }
        AesMode::Cbc => {
            let obj = require_alg_obj(rt, alg_obj, "AES-CBC")?;
            let iv_val = rt.get_prop(&obj, "iv")?;
            let iv_vec = buffer_source(rt, &iv_val, "iv")?;
            let iv: [u8; 16] = iv_vec
                .try_into()
                .map_err(|_| dom_err(rt, "OperationError", "AES-CBC iv must be 16 bytes"))?;
            aes::cbc_decrypt(&cipher, &iv, data)
                .ok_or_else(|| dom_err(rt, "OperationError", "AES-CBC decryption failed"))
        }
        AesMode::Ctr => {
            let obj = require_alg_obj(rt, alg_obj, "AES-CTR")?;
            let ctr_val = rt.get_prop(&obj, "counter")?;
            let ctr_vec = buffer_source(rt, &ctr_val, "counter")?;
            let counter: [u8; 16] = ctr_vec
                .try_into()
                .map_err(|_| dom_err(rt, "OperationError", "AES-CTR counter must be 16 bytes"))?;
            let len_val = rt.get_prop(&obj, "length")?;
            if matches!(len_val, JsVal::Undefined) {
                return Err(rt.throw_str("TypeError: AES-CTR requires 'length'"));
            }
            let length = enforce_range(rt, &len_val, 255, "length")? as u32;
            aes::ctr(&cipher, &counter, length, data)
                .ok_or_else(|| dom_err(rt, "OperationError", "AES-CTR decryption failed"))
        }
        AesMode::Kw => aes::kw_unwrap(&cipher, data)
            .ok_or_else(|| dom_err(rt, "OperationError", "AES-KW unwrap failed")),
    }
}

fn subtle_encrypt(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 3, "encrypt")?;
    let (name, alg_obj) = alg_name(rt, &args[0])?;
    let key = require_crypto_key(rt, &args[1])?;
    let data = buffer_source(rt, &args[2], "data")?;
    let upper = name.to_ascii_uppercase();
    let Some(mode) = parse_aes_mode(&upper).filter(|m| *m != AesMode::Kw) else {
        return Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported encrypt algorithm '{name}'"),
        ));
    };
    check_key_alg_and_usage(rt, &upper, &key, USAGE_ENCRYPT)?;
    let out = run_aes_encrypt(rt, mode, alg_obj, &key, &data)?;
    Ok(crate::blob::buffer(rt, out))
}

fn subtle_decrypt(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 3, "decrypt")?;
    let (name, alg_obj) = alg_name(rt, &args[0])?;
    let key = require_crypto_key(rt, &args[1])?;
    let data = buffer_source(rt, &args[2], "data")?;
    let upper = name.to_ascii_uppercase();
    let Some(mode) = parse_aes_mode(&upper).filter(|m| *m != AesMode::Kw) else {
        return Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported decrypt algorithm '{name}'"),
        ));
    };
    check_key_alg_and_usage(rt, &upper, &key, USAGE_DECRYPT)?;
    let out = run_aes_decrypt(rt, mode, alg_obj, &key, &data)?;
    Ok(crate::blob::buffer(rt, out))
}

// ============================================================================
// SubtleCrypto.sign / verify
// ============================================================================

fn subtle_sign(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 3, "sign")?;
    let (name, alg_obj) = alg_name(rt, &args[0])?;
    let key = require_crypto_key(rt, &args[1])?;
    let data = buffer_source(rt, &args[2], "data")?;
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "HMAC" => {
            check_key_alg_and_usage(rt, "HMAC", &key, USAGE_SIGN)?;
            let KeyAlgorithm::Hmac { hash, .. } = key.algorithm else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected HMAC key"));
            };
            let KeyMaterial::Secret(ref secret) = key.material else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected secret HMAC key"));
            };
            Ok(crate::blob::buffer(rt, hash::hmac(hash, secret.as_slice(), &data)))
        }
        "ECDSA" => {
            let obj = require_alg_obj(rt, alg_obj, "ECDSA")?;
            let hash = require_hash_prop(rt, &obj)?;
            check_key_alg_and_usage(rt, "ECDSA", &key, USAGE_SIGN)?;
            if key.key_type != KeyType::Private {
                return Err(dom_err(rt, "InvalidAccessError", "ECDSA sign requires a private key"));
            }
            let KeyMaterial::EcPrivate(ref sk) = key.material else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected ECDSA private key"));
            };
            // RFC 6979 section 3.6 hedged deterministic signing.
            let mut extra = [0u8; 32];
            ferrum_platform::secure_random(&mut extra)
                .map_err(|_| dom_err(rt, "OperationError", "CSPRNG failure"))?;
            let sig = ec::ecdsa_sign(sk, hash, &data, &extra).map_err(|e| ec_err(rt, e, true));
            wipe(&mut extra);
            Ok(crate::blob::buffer(rt, sig?))
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported sign algorithm '{name}'"),
        )),
    }
}

fn subtle_verify(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 4, "verify")?;
    let (name, alg_obj) = alg_name(rt, &args[0])?;
    let key = require_crypto_key(rt, &args[1])?;
    let signature = buffer_source(rt, &args[2], "signature")?;
    let data = buffer_source(rt, &args[3], "data")?;
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "HMAC" => {
            check_key_alg_and_usage(rt, "HMAC", &key, USAGE_VERIFY)?;
            let KeyAlgorithm::Hmac { hash, .. } = key.algorithm else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected HMAC key"));
            };
            let KeyMaterial::Secret(ref secret) = key.material else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected secret HMAC key"));
            };
            let expected = hash::hmac(hash, secret.as_slice(), &data);
            Ok(JsVal::Bool(hash::ct_eq(&expected, &signature)))
        }
        "ECDSA" => {
            let obj = require_alg_obj(rt, alg_obj, "ECDSA")?;
            let hash = require_hash_prop(rt, &obj)?;
            check_key_alg_and_usage(rt, "ECDSA", &key, USAGE_VERIFY)?;
            if key.key_type != KeyType::Public {
                return Err(dom_err(rt, "InvalidAccessError", "ECDSA verify requires a public key"));
            }
            let KeyMaterial::EcPublic(ref pk) = key.material else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected ECDSA public key"));
            };
            Ok(JsVal::Bool(ec::ecdsa_verify(pk, hash, &data, &signature)))
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported verify algorithm '{name}'"),
        )),
    }
}

// ============================================================================
// SubtleCrypto.generateKey
// ============================================================================

fn subtle_generate_key(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 3, "generateKey")?;
    let (name, alg_obj) = alg_name(rt, &args[0])?;
    let extractable = args[1].to_bool();
    let usages = parse_key_usages(rt, &args[2])?;
    let upper = name.to_ascii_uppercase();

    if let Some(mode) = parse_aes_mode(&upper) {
        let obj = require_alg_obj(rt, alg_obj, mode.name())?;
        let len_val = rt.get_prop(&obj, "length")?;
        if matches!(len_val, JsVal::Undefined) {
            return Err(rt.throw_str("TypeError: AES generateKey requires 'length'"));
        }
        let length = enforce_range(rt, &len_val, u16::MAX as u64, "length")? as u16;
        check_usages(rt, usages, mode.allowed_usages(), false)?;
        if !matches!(length, 128 | 192 | 256) {
            return Err(dom_err(
                rt,
                "OperationError",
                "AES key length must be 128, 192, or 256",
            ));
        }
        let raw = random_bytes(rt, (length / 8) as usize)?;
        let key = alloc_crypto_key(
            rt,
            CryptoKeyData {
                key_type: KeyType::Secret,
                extractable,
                algorithm: KeyAlgorithm::Aes { mode, length },
                usages,
                material: KeyMaterial::Secret(SecretBytes::new(raw)),
            },
        );
        return Ok(JsVal::Object(key));
    }

    match upper.as_str() {
        "HMAC" => {
            let obj = require_alg_obj(rt, alg_obj, "HMAC")?;
            let hash = require_hash_prop(rt, &obj)?;
            let len_val = rt.get_prop(&obj, "length")?;
            let length = if matches!(len_val, JsVal::Undefined) {
                hash.block_len() * 8
            } else {
                enforce_range(rt, &len_val, u32::MAX as u64, "length")? as usize
            };
            check_usages(rt, usages, USAGE_SIGN | USAGE_VERIFY, false)?;
            if length == 0 || length > MAX_HMAC_KEY_BITS {
                return Err(dom_err(rt, "OperationError", "Invalid HMAC key length"));
            }
            let mut raw = random_bytes(rt, length.div_ceil(8))?;
            normalize_hmac_key_bits(&mut raw, length);
            let key = alloc_crypto_key(
                rt,
                CryptoKeyData {
                    key_type: KeyType::Secret,
                    extractable,
                    algorithm: KeyAlgorithm::Hmac { hash, length },
                    usages,
                    material: KeyMaterial::Secret(SecretBytes::new(raw)),
                },
            );
            Ok(JsVal::Object(key))
        }
        "ECDSA" | "ECDH" => {
            let is_ecdsa = upper == "ECDSA";
            let obj = require_alg_obj(rt, alg_obj, if is_ecdsa { "ECDSA" } else { "ECDH" })?;
            let curve = require_curve_prop(rt, &obj)?;
            let allowed = if is_ecdsa {
                USAGE_SIGN | USAGE_VERIFY
            } else {
                USAGE_DERIVE_KEY | USAGE_DERIVE_BITS
            };
            check_usages(rt, usages, allowed, false)?;
            let priv_usages = if is_ecdsa {
                usages & USAGE_SIGN
            } else {
                usages & (USAGE_DERIVE_KEY | USAGE_DERIVE_BITS)
            };
            let pub_usages = if is_ecdsa { usages & USAGE_VERIFY } else { 0 };
            if priv_usages == 0 {
                return Err(dom_err(
                    rt,
                    "SyntaxError",
                    "Private key usages cannot be empty",
                ));
            }
            let (sk, pk) = ec::generate(curve, &mut |buf| {
                ferrum_platform::secure_random(buf).is_ok()
            })
            .map_err(|e| ec_err(rt, e, true))?;
            let alg = if is_ecdsa {
                KeyAlgorithm::Ecdsa { curve }
            } else {
                KeyAlgorithm::Ecdh { curve }
            };
            let pub_key = alloc_crypto_key(
                rt,
                CryptoKeyData {
                    key_type: KeyType::Public,
                    extractable: true,
                    algorithm: alg.clone(),
                    usages: pub_usages,
                    material: KeyMaterial::EcPublic(pk),
                },
            );
            let priv_key = alloc_crypto_key(
                rt,
                CryptoKeyData {
                    key_type: KeyType::Private,
                    extractable,
                    algorithm: alg,
                    usages: priv_usages,
                    material: KeyMaterial::EcPrivate(sk),
                },
            );
            let pair = rt.alloc_plain_obj();
            rt.set_prop_raw(pair, "publicKey", JsVal::Object(pub_key));
            rt.set_prop_raw(pair, "privateKey", JsVal::Object(priv_key));
            Ok(JsVal::Object(pair))
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported generateKey algorithm '{name}'"),
        )),
    }
}

// ============================================================================
// SubtleCrypto.deriveBits / deriveKey
// ============================================================================

enum DerivePlan {
    Sync(Vec<u8>),
    AsyncPbkdf2 {
        hash: Hash,
        password: SecretBytes,
        salt: Vec<u8>,
        iterations: u32,
        byte_len: usize,
    },
}

fn prepare_derive(
    rt: &mut JsRuntime,
    alg_val: &JsVal,
    base_key: &CryptoKeyData,
    length: Option<usize>,
    required_usage: u8,
) -> Result<DerivePlan, JsVal> {
    let (name, alg_obj) = alg_name(rt, alg_val)?;
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "PBKDF2" => {
            let obj = require_alg_obj(rt, alg_obj, "PBKDF2")?;
            let salt_val = rt.get_prop(&obj, "salt")?;
            let salt = buffer_source(rt, &salt_val, "salt")?;
            let iter_val = rt.get_prop(&obj, "iterations")?;
            if matches!(iter_val, JsVal::Undefined) {
                return Err(rt.throw_str("TypeError: PBKDF2 requires 'iterations'"));
            }
            let iterations = enforce_range(rt, &iter_val, u32::MAX as u64, "iterations")? as u32;
            let hash = require_hash_prop(rt, &obj)?;
            check_key_alg_and_usage(rt, "PBKDF2", base_key, required_usage)?;
            let Some(bits) = length else {
                return Err(dom_err(rt, "OperationError", "PBKDF2 requires a non-null length"));
            };
            if bits == 0 || bits % 8 != 0 || bits / 8 > MAX_DERIVED_BYTES {
                return Err(dom_err(
                    rt,
                    "OperationError",
                    "PBKDF2 length must be a positive multiple of 8",
                ));
            }
            if iterations == 0 || iterations > MAX_PBKDF2_ITERATIONS {
                return Err(dom_err(
                    rt,
                    "OperationError",
                    "PBKDF2 iterations must be greater than 0",
                ));
            }
            let KeyMaterial::Secret(ref password) = base_key.material else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected PBKDF2 key"));
            };
            Ok(DerivePlan::AsyncPbkdf2 {
                hash,
                password: password.clone(),
                salt,
                iterations,
                byte_len: bits / 8,
            })
        }
        "HKDF" => {
            let obj = require_alg_obj(rt, alg_obj, "HKDF")?;
            let hash = require_hash_prop(rt, &obj)?;
            let salt_val = rt.get_prop(&obj, "salt")?;
            let salt = buffer_source(rt, &salt_val, "salt")?;
            let info_val = rt.get_prop(&obj, "info")?;
            let info = buffer_source(rt, &info_val, "info")?;
            check_key_alg_and_usage(rt, "HKDF", base_key, required_usage)?;
            let Some(bits) = length else {
                return Err(dom_err(rt, "OperationError", "HKDF requires a non-null length"));
            };
            if bits % 8 != 0 {
                return Err(dom_err(
                    rt,
                    "OperationError",
                    "HKDF length must be a multiple of 8",
                ));
            }
            if bits == 0 {
                return Ok(DerivePlan::Sync(Vec::new()));
            }
            let KeyMaterial::Secret(ref ikm) = base_key.material else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected HKDF key"));
            };
            let out = hash::hkdf(hash, ikm.as_slice(), &salt, &info, bits / 8)
                .ok_or_else(|| dom_err(rt, "OperationError", "HKDF derived length too large"))?;
            Ok(DerivePlan::Sync(out))
        }
        "ECDH" => {
            let obj = require_alg_obj(rt, alg_obj, "ECDH")?;
            let pub_val = rt.get_prop(&obj, "public")?;
            let peer = require_crypto_key(rt, &pub_val)?;
            check_key_alg_and_usage(rt, "ECDH", base_key, required_usage)?;
            if base_key.key_type != KeyType::Private {
                return Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    "ECDH baseKey must be a private key",
                ));
            }
            if peer.key_type != KeyType::Public {
                return Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    "ECDH public parameter must be a public key",
                ));
            }
            let (KeyAlgorithm::Ecdh { curve: base_curve }, KeyMaterial::EcPrivate(sk)) =
                (&base_key.algorithm, &base_key.material)
            else {
                return Err(dom_err(rt, "InvalidAccessError", "Expected ECDH private key"));
            };
            let (KeyAlgorithm::Ecdh { curve: peer_curve }, KeyMaterial::EcPublic(pk)) =
                (&peer.algorithm, &peer.material)
            else {
                return Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    "ECDH public parameter must be an ECDH public key",
                ));
            };
            if base_curve != peer_curve {
                return Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    "ECDH keys use different named curves",
                ));
            }
            let mut secret = ec::ecdh(sk, pk).map_err(|e| ec_err(rt, e, true))?;
            let max_bits = secret.len() * 8;
            match length {
                None => Ok(DerivePlan::Sync(secret)),
                Some(0) => {
                    wipe(&mut secret);
                    Ok(DerivePlan::Sync(Vec::new()))
                }
                Some(bits) if bits > max_bits => {
                    wipe(&mut secret);
                    Err(dom_err(
                        rt,
                        "OperationError",
                        "Requested ECDH length exceeds curve field size",
                    ))
                }
                Some(bits) => {
                    let byte_len = bits.div_ceil(8);
                    let mut out = secret[..byte_len].to_vec();
                    wipe(&mut secret);
                    let rem = bits % 8;
                    if rem != 0 {
                        let last = out.len() - 1;
                        out[last] &= 0xffu8 << (8 - rem);
                    }
                    Ok(DerivePlan::Sync(out))
                }
            }
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported key derivation algorithm '{name}'"),
        )),
    }
}

fn parse_derived_key_spec(
    rt: &mut JsRuntime,
    alg_val: &JsVal,
    extractable: bool,
    usages: u8,
) -> Result<(DerivedKeySpec, Option<usize>), JsVal> {
    let (name, alg_obj) = alg_name(rt, alg_val)?;
    let upper = name.to_ascii_uppercase();
    if let Some(mode) = parse_aes_mode(&upper) {
        let obj = require_alg_obj(rt, alg_obj, mode.name())?;
        let len_val = rt.get_prop(&obj, "length")?;
        if matches!(len_val, JsVal::Undefined) {
            return Err(rt.throw_str("TypeError: Derived AES key algorithm requires 'length'"));
        }
        let length = enforce_range(rt, &len_val, u16::MAX as u64, "length")? as u16;
        if !matches!(length, 128 | 192 | 256) {
            return Err(dom_err(
                rt,
                "OperationError",
                "AES key length must be 128, 192, or 256",
            ));
        }
        check_usages(rt, usages, mode.allowed_usages(), false)?;
        return Ok((DerivedKeySpec::Aes { mode, length }, Some(usize::from(length))));
    }
    match upper.as_str() {
        "HMAC" => {
            let obj = require_alg_obj(rt, alg_obj, "HMAC")?;
            let hash = require_hash_prop(rt, &obj)?;
            let len_val = rt.get_prop(&obj, "length")?;
            let length = if matches!(len_val, JsVal::Undefined) {
                hash.block_len() * 8
            } else {
                enforce_range(rt, &len_val, u32::MAX as u64, "length")? as usize
            };
            if length == 0 || length > MAX_HMAC_KEY_BITS {
                return Err(dom_err(rt, "OperationError", "Invalid HMAC key length"));
            }
            check_usages(rt, usages, USAGE_SIGN | USAGE_VERIFY, false)?;
            Ok((DerivedKeySpec::Hmac { hash, length }, Some(length)))
        }
        "PBKDF2" | "HKDF" => {
            if extractable {
                return Err(dom_err(
                    rt,
                    "SyntaxError",
                    "PBKDF2 and HKDF keys cannot be extractable",
                ));
            }
            check_usages(rt, usages, USAGE_DERIVE_KEY | USAGE_DERIVE_BITS, false)?;
            let spec = if upper == "PBKDF2" {
                DerivedKeySpec::Pbkdf2
            } else {
                DerivedKeySpec::Hkdf
            };
            Ok((spec, None))
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported derivedKeyType '{name}'"),
        )),
    }
}

fn build_derived_key(
    rt: &mut JsRuntime,
    spec: DerivedKeySpec,
    mut bytes: Vec<u8>,
    extractable: bool,
    usages: u8,
) -> ObjId {
    let (algorithm, extractable) = match spec {
        DerivedKeySpec::Aes { mode, length } => (KeyAlgorithm::Aes { mode, length }, extractable),
        DerivedKeySpec::Hmac { hash, length } => {
            normalize_hmac_key_bits(&mut bytes, length);
            (KeyAlgorithm::Hmac { hash, length }, extractable)
        }
        DerivedKeySpec::Pbkdf2 => (KeyAlgorithm::Pbkdf2, false),
        DerivedKeySpec::Hkdf => (KeyAlgorithm::Hkdf, false),
    };
    alloc_crypto_key(
        rt,
        CryptoKeyData {
            key_type: KeyType::Secret,
            extractable,
            algorithm,
            usages,
            material: KeyMaterial::Secret(SecretBytes::new(bytes)),
        },
    )
}

fn dispatch_derive_plan(rt: &mut JsRuntime, plan: DerivePlan, target: DeriveTarget) -> ResultVal {
    match plan {
        DerivePlan::Sync(bytes) => {
            let val = match target {
                DeriveTarget::Bits => crate::blob::buffer(rt, bytes),
                DeriveTarget::Key {
                    spec,
                    extractable,
                    usages,
                } => JsVal::Object(build_derived_key(rt, spec, bytes, extractable, usages)),
            };
            crate::blob::promise(rt, Ok(val))
        }
        DerivePlan::AsyncPbkdf2 {
            hash,
            password,
            salt,
            iterations,
            byte_len,
        } => {
            let promise = rt.create_promise(PromiseState::Pending);
            if rt
                .crypto_jobs
                .enqueue_pbkdf2(promise, target, hash, password, salt, iterations, byte_len)
                .is_err()
            {
                return Err(dom_err(
                    rt,
                    "OperationError",
                    "Too many pending PBKDF2 operations",
                ));
            }
            Ok(JsVal::Object(promise))
        }
    }
}

fn subtle_derive_bits(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 2, "deriveBits")?;
    let base_key = require_crypto_key(rt, &args[1])?;
    let length = match args.get(2) {
        None | Some(JsVal::Undefined | JsVal::Null) => None,
        Some(v) => Some(enforce_range(rt, v, u32::MAX as u64, "length")? as usize),
    };
    let plan = prepare_derive(rt, &args[0], &base_key, length, USAGE_DERIVE_BITS)?;
    dispatch_derive_plan(rt, plan, DeriveTarget::Bits)
}

fn subtle_derive_key(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 5, "deriveKey")?;
    let base_key = require_crypto_key(rt, &args[1])?;
    let extractable = args[3].to_bool();
    let usages = parse_key_usages(rt, &args[4])?;
    let (spec, key_len) = parse_derived_key_spec(rt, &args[2], extractable, usages)?;
    let plan = prepare_derive(rt, &args[0], &base_key, key_len, USAGE_DERIVE_KEY)?;
    dispatch_derive_plan(
        rt,
        plan,
        DeriveTarget::Key {
            spec,
            extractable,
            usages,
        },
    )
}

// ============================================================================
// SubtleCrypto.importKey / exportKey
// ============================================================================

fn parse_hmac_import_length(
    rt: &mut JsRuntime,
    obj: &JsVal,
    byte_len: usize,
) -> Result<usize, JsVal> {
    let bit_len = byte_len.saturating_mul(8);
    if bit_len == 0 {
        return Err(dom_err(rt, "DataError", "HMAC key data cannot be empty"));
    }
    let len_val = rt.get_prop(obj, "length")?;
    if matches!(len_val, JsVal::Undefined) {
        if bit_len > MAX_HMAC_KEY_BITS {
            return Err(dom_err(rt, "DataError", "HMAC key exceeds maximum size"));
        }
        return Ok(bit_len);
    }
    let req = enforce_range(rt, &len_val, u32::MAX as u64, "length")? as usize;
    if req == 0 || req > bit_len || req <= bit_len.saturating_sub(8) || req > MAX_HMAC_KEY_BITS {
        return Err(dom_err(
            rt,
            "DataError",
            "HMAC length does not match key data length",
        ));
    }
    Ok(req)
}

fn import_raw_bytes(
    rt: &mut JsRuntime,
    alg_val: &JsVal,
    mut raw: Vec<u8>,
    extractable: bool,
    usages: u8,
) -> ResultVal {
    let (name, alg_obj) = alg_name(rt, alg_val)?;
    let upper = name.to_ascii_uppercase();

    if let Some(mode) = parse_aes_mode(&upper) {
        let valid = check_usages(rt, usages, mode.allowed_usages(), false);
        if let Err(e) = valid {
            wipe(&mut raw);
            return Err(e);
        }
        let length = match raw.len() {
            16 => 128,
            24 => 192,
            32 => 256,
            _ => {
                wipe(&mut raw);
                return Err(dom_err(
                    rt,
                    "DataError",
                    "AES raw key must be 128, 192, or 256 bits",
                ));
            }
        };
        let key = alloc_crypto_key(
            rt,
            CryptoKeyData {
                key_type: KeyType::Secret,
                extractable,
                algorithm: KeyAlgorithm::Aes { mode, length },
                usages,
                material: KeyMaterial::Secret(SecretBytes::new(raw)),
            },
        );
        return Ok(JsVal::Object(key));
    }

    match upper.as_str() {
        "HMAC" => {
            let res = (|| -> Result<CryptoKeyData, JsVal> {
                let obj = require_alg_obj(rt, alg_obj, "HMAC")?;
                let hash = require_hash_prop(rt, &obj)?;
                check_usages(rt, usages, USAGE_SIGN | USAGE_VERIFY, false)?;
                let length = parse_hmac_import_length(rt, &obj, raw.len())?;
                normalize_hmac_key_bits(&mut raw, length);
                Ok(CryptoKeyData {
                    key_type: KeyType::Secret,
                    extractable,
                    algorithm: KeyAlgorithm::Hmac { hash, length },
                    usages,
                    material: KeyMaterial::Secret(SecretBytes::new(std::mem::take(&mut raw))),
                })
            })();
            wipe(&mut raw);
            Ok(JsVal::Object(alloc_crypto_key(rt, res?)))
        }
        "PBKDF2" | "HKDF" => {
            if extractable {
                wipe(&mut raw);
                return Err(dom_err(
                    rt,
                    "SyntaxError",
                    "PBKDF2 and HKDF keys cannot be extractable",
                ));
            }
            if let Err(e) = check_usages(rt, usages, USAGE_DERIVE_KEY | USAGE_DERIVE_BITS, false) {
                wipe(&mut raw);
                return Err(e);
            }
            let algorithm = if upper == "PBKDF2" {
                KeyAlgorithm::Pbkdf2
            } else {
                KeyAlgorithm::Hkdf
            };
            let key = alloc_crypto_key(
                rt,
                CryptoKeyData {
                    key_type: KeyType::Secret,
                    extractable: false,
                    algorithm,
                    usages,
                    material: KeyMaterial::Secret(SecretBytes::new(raw)),
                },
            );
            Ok(JsVal::Object(key))
        }
        "ECDSA" | "ECDH" => {
            let is_ecdsa = upper == "ECDSA";
            let obj = require_alg_obj(rt, alg_obj, if is_ecdsa { "ECDSA" } else { "ECDH" })?;
            let curve = require_curve_prop(rt, &obj)?;
            let allowed = if is_ecdsa { USAGE_VERIFY } else { 0 };
            check_usages(rt, usages, allowed, true)?;
            let pk = PublicKey::from_sec1(curve, &raw).map_err(|e| ec_err(rt, e, false))?;
            let alg = if is_ecdsa {
                KeyAlgorithm::Ecdsa { curve }
            } else {
                KeyAlgorithm::Ecdh { curve }
            };
            let key = alloc_crypto_key(
                rt,
                CryptoKeyData {
                    key_type: KeyType::Public,
                    extractable,
                    algorithm: alg,
                    usages,
                    material: KeyMaterial::EcPublic(pk),
                },
            );
            Ok(JsVal::Object(key))
        }
        _ => {
            wipe(&mut raw);
            Err(dom_err(
                rt,
                "NotSupportedError",
                &format!("Unsupported importKey algorithm '{name}'"),
            ))
        }
    }
}

fn import_spki_bytes(
    rt: &mut JsRuntime,
    alg_val: &JsVal,
    data: &[u8],
    extractable: bool,
    usages: u8,
) -> ResultVal {
    let (name, alg_obj) = alg_name(rt, alg_val)?;
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "ECDSA" | "ECDH" => {
            let is_ecdsa = upper == "ECDSA";
            let obj = require_alg_obj(rt, alg_obj, if is_ecdsa { "ECDSA" } else { "ECDH" })?;
            let curve = require_curve_prop(rt, &obj)?;
            let allowed = if is_ecdsa { USAGE_VERIFY } else { 0 };
            check_usages(rt, usages, allowed, true)?;
            let pk = der::spki_decode(data).map_err(|e| ec_err(rt, e, false))?;
            if pk.curve() != curve {
                return Err(dom_err(
                    rt,
                    "DataError",
                    "SPKI namedCurve does not match requested curve",
                ));
            }
            let alg = if is_ecdsa {
                KeyAlgorithm::Ecdsa { curve }
            } else {
                KeyAlgorithm::Ecdh { curve }
            };
            Ok(JsVal::Object(alloc_crypto_key(
                rt,
                CryptoKeyData {
                    key_type: KeyType::Public,
                    extractable,
                    algorithm: alg,
                    usages,
                    material: KeyMaterial::EcPublic(pk),
                },
            )))
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Format 'spki' is not supported for '{name}'"),
        )),
    }
}

fn import_pkcs8_bytes(
    rt: &mut JsRuntime,
    alg_val: &JsVal,
    data: &[u8],
    extractable: bool,
    usages: u8,
) -> ResultVal {
    let (name, alg_obj) = alg_name(rt, alg_val)?;
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "ECDSA" | "ECDH" => {
            let is_ecdsa = upper == "ECDSA";
            let obj = require_alg_obj(rt, alg_obj, if is_ecdsa { "ECDSA" } else { "ECDH" })?;
            let curve = require_curve_prop(rt, &obj)?;
            let allowed = if is_ecdsa {
                USAGE_SIGN
            } else {
                USAGE_DERIVE_KEY | USAGE_DERIVE_BITS
            };
            check_usages(rt, usages, allowed, false)?;
            let (sk, _) = der::pkcs8_decode(data).map_err(|e| ec_err(rt, e, false))?;
            if sk.curve() != curve {
                return Err(dom_err(
                    rt,
                    "DataError",
                    "PKCS#8 namedCurve does not match requested curve",
                ));
            }
            let alg = if is_ecdsa {
                KeyAlgorithm::Ecdsa { curve }
            } else {
                KeyAlgorithm::Ecdh { curve }
            };
            Ok(JsVal::Object(alloc_crypto_key(
                rt,
                CryptoKeyData {
                    key_type: KeyType::Private,
                    extractable,
                    algorithm: alg,
                    usages,
                    material: KeyMaterial::EcPrivate(sk),
                },
            )))
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Format 'pkcs8' is not supported for '{name}'"),
        )),
    }
}

fn import_jwk_obj(
    rt: &mut JsRuntime,
    jwk_val: &JsVal,
    alg_val: &JsVal,
    extractable: bool,
    usages: u8,
    isolated: bool,
) -> ResultVal {
    // Reject primitives, null, and BufferSource objects as JWK.
    if !matches!(jwk_val, JsVal::Object(id) if !matches!(
        rt.heap[id.0].kind,
        ObjectKind::ArrayBuffer(_) | ObjectKind::TypedArray { .. } | ObjectKind::DataView { .. }
    )) {
        return Err(rt.throw_str("TypeError: JWK keyData must be a JsonWebKey object"));
    }
    let (name, alg_obj) = alg_name(rt, alg_val)?;
    let upper = name.to_ascii_uppercase();

    if let Some(mode) = parse_aes_mode(&upper) {
        check_usages(rt, usages, mode.allowed_usages(), false)?;
        if jwk::str_opt(rt, jwk_val, "kty", isolated)?.as_deref() != Some("oct") {
            return Err(dom_err(rt, "DataError", "AES JWK 'kty' must be 'oct'"));
        }
        let mut raw = jwk::b64url_field(rt, jwk_val, "k", isolated)?;
        let length = match raw.len() {
            16 => 128,
            24 => 192,
            32 => 256,
            _ => {
                wipe(&mut raw);
                return Err(dom_err(
                    rt,
                    "DataError",
                    "AES JWK 'k' must be 128, 192, or 256 bits",
                ));
            }
        };
        if let Some(jwk_alg) = jwk::str_opt(rt, jwk_val, "alg", isolated)?
            && Some(jwk_alg.as_str()) != mode.jwk_alg(length)
        {
            wipe(&mut raw);
            return Err(dom_err(
                rt,
                "DataError",
                "AES JWK 'alg' does not match algorithm or key length",
            ));
        }
        if let Err(e) = jwk::check_common(rt, jwk_val, "enc", extractable, usages, isolated) {
            wipe(&mut raw);
            return Err(e);
        }
        let key = alloc_crypto_key(
            rt,
            CryptoKeyData {
                key_type: KeyType::Secret,
                extractable,
                algorithm: KeyAlgorithm::Aes { mode, length },
                usages,
                material: KeyMaterial::Secret(SecretBytes::new(raw)),
            },
        );
        return Ok(JsVal::Object(key));
    }

    match upper.as_str() {
        "HMAC" => {
            let obj = require_alg_obj(rt, alg_obj, "HMAC")?;
            let hash = require_hash_prop(rt, &obj)?;
            check_usages(rt, usages, USAGE_SIGN | USAGE_VERIFY, false)?;
            if jwk::str_opt(rt, jwk_val, "kty", isolated)?.as_deref() != Some("oct") {
                return Err(dom_err(rt, "DataError", "HMAC JWK 'kty' must be 'oct'"));
            }
            let mut raw = jwk::b64url_field(rt, jwk_val, "k", isolated)?;
            let res = (|| -> Result<CryptoKeyData, JsVal> {
                let length = parse_hmac_import_length(rt, &obj, raw.len())?;
                let expected_alg = match hash {
                    Hash::Sha1 => "HS1",
                    Hash::Sha256 => "HS256",
                    Hash::Sha384 => "HS384",
                    Hash::Sha512 => "HS512",
                };
                if let Some(jwk_alg) = jwk::str_opt(rt, jwk_val, "alg", isolated)?
                    && jwk_alg != expected_alg
                {
                    return Err(dom_err(
                        rt,
                        "DataError",
                        "HMAC JWK 'alg' does not match hash",
                    ));
                }
                jwk::check_common(rt, jwk_val, "sig", extractable, usages, isolated)?;
                normalize_hmac_key_bits(&mut raw, length);
                Ok(CryptoKeyData {
                    key_type: KeyType::Secret,
                    extractable,
                    algorithm: KeyAlgorithm::Hmac { hash, length },
                    usages,
                    material: KeyMaterial::Secret(SecretBytes::new(std::mem::take(&mut raw))),
                })
            })();
            wipe(&mut raw);
            Ok(JsVal::Object(alloc_crypto_key(rt, res?)))
        }
        "ECDSA" | "ECDH" => {
            let is_ecdsa = upper == "ECDSA";
            let obj = require_alg_obj(rt, alg_obj, if is_ecdsa { "ECDSA" } else { "ECDH" })?;
            let curve = require_curve_prop(rt, &obj)?;
            let d_opt = jwk::str_opt(rt, jwk_val, "d", isolated)?;
            let is_private = d_opt.is_some();
            if is_private {
                let allowed = if is_ecdsa {
                    USAGE_SIGN
                } else {
                    USAGE_DERIVE_KEY | USAGE_DERIVE_BITS
                };
                check_usages(rt, usages, allowed, false)?;
            } else {
                let allowed = if is_ecdsa { USAGE_VERIFY } else { 0 };
                check_usages(rt, usages, allowed, true)?;
            }
            if jwk::str_opt(rt, jwk_val, "kty", isolated)?.as_deref() != Some("EC") {
                return Err(dom_err(rt, "DataError", "EC JWK 'kty' must be 'EC'"));
            }
            jwk::check_common(
                rt,
                jwk_val,
                if is_ecdsa { "sig" } else { "enc" },
                extractable,
                usages,
                isolated,
            )?;
            if jwk::str_opt(rt, jwk_val, "crv", isolated)?.as_deref() != Some(curve.name()) {
                return Err(dom_err(
                    rt,
                    "DataError",
                    "EC JWK 'crv' does not match namedCurve",
                ));
            }
            if is_ecdsa
                && let Some(jwk_alg) = jwk::str_opt(rt, jwk_val, "alg", isolated)?
            {
                let expected = match curve {
                    Curve::P256 => "ES256",
                    Curve::P384 => "ES384",
                };
                if jwk_alg != expected {
                    return Err(dom_err(
                        rt,
                        "DataError",
                        "ECDSA JWK 'alg' does not match namedCurve",
                    ));
                }
            }
            let x = jwk::b64url_field(rt, jwk_val, "x", isolated)?;
            let y = jwk::b64url_field(rt, jwk_val, "y", isolated)?;
            if x.len() != curve.field_len() || y.len() != curve.field_len() {
                return Err(dom_err(
                    rt,
                    "DataError",
                    "EC JWK coordinates have invalid length",
                ));
            }
            let pk = PublicKey::from_affine(curve, &x, &y).map_err(|e| ec_err(rt, e, false))?;
            let alg = if is_ecdsa {
                KeyAlgorithm::Ecdsa { curve }
            } else {
                KeyAlgorithm::Ecdh { curve }
            };
            if let Some(d_str) = d_opt {
                let mut d_bytes = jwk::b64url_decode(&d_str)
                    .ok_or_else(|| dom_err(rt, "DataError", "Invalid base64url in JWK 'd'"))?;
                if d_bytes.len() != curve.field_len() {
                    wipe(&mut d_bytes);
                    return Err(dom_err(rt, "DataError", "EC JWK 'd' has invalid length"));
                }
                let sk_res = PrivateKey::from_bytes(curve, &d_bytes);
                wipe(&mut d_bytes);
                let sk = sk_res.map_err(|e| ec_err(rt, e, false))?;
                if sk.public_key() != pk {
                    return Err(dom_err(
                        rt,
                        "DataError",
                        "EC JWK 'd' does not match public coordinates",
                    ));
                }
                Ok(JsVal::Object(alloc_crypto_key(
                    rt,
                    CryptoKeyData {
                        key_type: KeyType::Private,
                        extractable,
                        algorithm: alg,
                        usages,
                        material: KeyMaterial::EcPrivate(sk),
                    },
                )))
            } else {
                Ok(JsVal::Object(alloc_crypto_key(
                    rt,
                    CryptoKeyData {
                        key_type: KeyType::Public,
                        extractable,
                        algorithm: alg,
                        usages,
                        material: KeyMaterial::EcPublic(pk),
                    },
                )))
            }
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Format 'jwk' is not supported for '{name}'"),
        )),
    }
}

fn subtle_import_key(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 5, "importKey")?;
    let format = parse_key_format(rt, &args[0])?;
    let extractable = args[3].to_bool();
    let usages = parse_key_usages(rt, &args[4])?;
    match format {
        "jwk" => import_jwk_obj(rt, &args[1], &args[2], extractable, usages, false),
        "raw" => {
            let bytes = buffer_source(rt, &args[1], "keyData")?;
            import_raw_bytes(rt, &args[2], bytes, extractable, usages)
        }
        "spki" => {
            let bytes = buffer_source(rt, &args[1], "keyData")?;
            import_spki_bytes(rt, &args[2], &bytes, extractable, usages)
        }
        "pkcs8" => {
            let mut bytes = buffer_source(rt, &args[1], "keyData")?;
            let res = import_pkcs8_bytes(rt, &args[2], &bytes, extractable, usages);
            wipe(&mut bytes);
            res
        }
        _ => unreachable!(),
    }
}

fn export_key_inner(rt: &mut JsRuntime, format: &str, key: &CryptoKeyData) -> ResultVal {
    if !key.extractable {
        return Err(dom_err(rt, "InvalidAccessError", "Key is not extractable"));
    }
    match (&key.algorithm, &key.material) {
        (KeyAlgorithm::Aes { mode, length }, KeyMaterial::Secret(secret)) => match format {
            "raw" => Ok(crate::blob::buffer(rt, secret.as_slice().to_vec())),
            "jwk" => {
                let alg = mode
                    .jwk_alg(*length)
                    .ok_or_else(|| dom_err(rt, "OperationError", "Invalid AES key length"))?;
                Ok(jwk::export_oct(rt, secret.as_slice(), alg, key.usages))
            }
            _ => Err(dom_err(
                rt,
                "NotSupportedError",
                &format!("Format '{format}' is not supported for AES keys"),
            )),
        },
        (KeyAlgorithm::Hmac { hash, .. }, KeyMaterial::Secret(secret)) => match format {
            "raw" => Ok(crate::blob::buffer(rt, secret.as_slice().to_vec())),
            "jwk" => {
                let alg = match hash {
                    Hash::Sha1 => "HS1",
                    Hash::Sha256 => "HS256",
                    Hash::Sha384 => "HS384",
                    Hash::Sha512 => "HS512",
                };
                Ok(jwk::export_oct(rt, secret.as_slice(), alg, key.usages))
            }
            _ => Err(dom_err(
                rt,
                "NotSupportedError",
                &format!("Format '{format}' is not supported for HMAC keys"),
            )),
        },
        (KeyAlgorithm::Ecdsa { .. } | KeyAlgorithm::Ecdh { .. }, KeyMaterial::EcPublic(pk)) => {
            match format {
                "raw" => Ok(crate::blob::buffer(rt, pk.to_sec1())),
                "spki" => Ok(crate::blob::buffer(rt, der::spki_encode(pk))),
                "jwk" => Ok(jwk::export_ec(rt, pk.curve(), pk.x(), pk.y(), None, key.usages)),
                "pkcs8" => Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    "Cannot export a public key in 'pkcs8' format",
                )),
                _ => unreachable!(),
            }
        }
        (KeyAlgorithm::Ecdsa { .. } | KeyAlgorithm::Ecdh { .. }, KeyMaterial::EcPrivate(sk)) => {
            match format {
                "pkcs8" => {
                    let pk = sk.public_key();
                    Ok(crate::blob::buffer(rt, der::pkcs8_encode(sk, &pk)))
                }
                "jwk" => {
                    let pk = sk.public_key();
                    Ok(jwk::export_ec(
                        rt,
                        sk.curve(),
                        pk.x(),
                        pk.y(),
                        Some(sk.d_bytes()),
                        key.usages,
                    ))
                }
                "raw" | "spki" => Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    &format!("Cannot export a private key in '{format}' format"),
                )),
                _ => unreachable!(),
            }
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            "Export is not supported for this key",
        )),
    }
}

fn subtle_export_key(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 2, "exportKey")?;
    let format = parse_key_format(rt, &args[0])?;
    let key = require_crypto_key(rt, &args[1])?;
    export_key_inner(rt, format, &key)
}

// ============================================================================
// SubtleCrypto.wrapKey / unwrapKey
// ============================================================================

fn export_key_bytes(rt: &mut JsRuntime, format: &str, key: &CryptoKeyData) -> Result<Vec<u8>, JsVal> {
    if !key.extractable {
        return Err(dom_err(rt, "InvalidAccessError", "Key is not extractable"));
    }
    match (&key.algorithm, &key.material) {
        (KeyAlgorithm::Aes { mode, length }, KeyMaterial::Secret(secret)) => match format {
            "raw" => Ok(secret.as_slice().to_vec()),
            "jwk" => {
                let alg = mode
                    .jwk_alg(*length)
                    .ok_or_else(|| dom_err(rt, "OperationError", "Invalid AES key length"))?;
                Ok(jwk::export_oct_json(secret.as_slice(), alg, key.usages))
            }
            _ => Err(dom_err(
                rt,
                "NotSupportedError",
                &format!("Format '{format}' is not supported for AES keys"),
            )),
        },
        (KeyAlgorithm::Hmac { hash, .. }, KeyMaterial::Secret(secret)) => match format {
            "raw" => Ok(secret.as_slice().to_vec()),
            "jwk" => {
                let alg = match hash {
                    Hash::Sha1 => "HS1",
                    Hash::Sha256 => "HS256",
                    Hash::Sha384 => "HS384",
                    Hash::Sha512 => "HS512",
                };
                Ok(jwk::export_oct_json(secret.as_slice(), alg, key.usages))
            }
            _ => Err(dom_err(
                rt,
                "NotSupportedError",
                &format!("Format '{format}' is not supported for HMAC keys"),
            )),
        },
        (KeyAlgorithm::Ecdsa { .. } | KeyAlgorithm::Ecdh { .. }, KeyMaterial::EcPublic(pk)) => {
            match format {
                "raw" => Ok(pk.to_sec1()),
                "spki" => Ok(der::spki_encode(pk)),
                "jwk" => Ok(jwk::export_ec_json(
                    pk.curve(),
                    pk.x(),
                    pk.y(),
                    None,
                    key.usages,
                )),
                "pkcs8" => Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    "Cannot export a public key in 'pkcs8' format",
                )),
                _ => unreachable!(),
            }
        }
        (KeyAlgorithm::Ecdsa { .. } | KeyAlgorithm::Ecdh { .. }, KeyMaterial::EcPrivate(sk)) => {
            match format {
                "pkcs8" => {
                    let pk = sk.public_key();
                    Ok(der::pkcs8_encode(sk, &pk))
                }
                "jwk" => {
                    let pk = sk.public_key();
                    Ok(jwk::export_ec_json(
                        sk.curve(),
                        pk.x(),
                        pk.y(),
                        Some(sk.d_bytes()),
                        key.usages,
                    ))
                }
                "raw" | "spki" => Err(dom_err(
                    rt,
                    "InvalidAccessError",
                    &format!("Cannot export a private key in '{format}' format"),
                )),
                _ => unreachable!(),
            }
        }
        _ => Err(dom_err(
            rt,
            "NotSupportedError",
            "Export is not supported for this key",
        )),
    }
}

fn subtle_wrap_key(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 4, "wrapKey")?;
    let format = parse_key_format(rt, &args[0])?;
    let key = require_crypto_key(rt, &args[1])?;
    let wrapping_key = require_crypto_key(rt, &args[2])?;
    let (name, alg_obj) = alg_name(rt, &args[3])?;
    let upper = name.to_ascii_uppercase();
    let Some(mode) = parse_aes_mode(&upper) else {
        return Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported wrapKey algorithm '{name}'"),
        ));
    };
    check_key_alg_and_usage(rt, &upper, &wrapping_key, USAGE_WRAP_KEY)?;
    let mut plaintext = export_key_bytes(rt, format, &key)?;
    if format == "jwk" && mode == AesMode::Kw {
        // RFC 3394 requires 64-bit blocks; trailing ASCII spaces are valid JSON whitespace.
        let pad = (8 - (plaintext.len() % 8)) % 8;
        plaintext.resize(plaintext.len() + pad, b' ');
    }
    let wrapped = run_aes_encrypt(rt, mode, alg_obj, &wrapping_key, &plaintext);
    wipe(&mut plaintext);
    Ok(crate::blob::buffer(rt, wrapped?))
}

fn subtle_unwrap_key(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> ResultVal {
    require_subtle(rt, this)?;
    let args = require_args(rt, args, 7, "unwrapKey")?;
    let format = parse_key_format(rt, &args[0])?;
    let wrapped = buffer_source(rt, &args[1], "wrappedKey")?;
    let unwrapping_key = require_crypto_key(rt, &args[2])?;
    let (name, alg_obj) = alg_name(rt, &args[3])?;
    let extractable = args[5].to_bool();
    let usages = parse_key_usages(rt, &args[6])?;
    let upper = name.to_ascii_uppercase();
    let Some(mode) = parse_aes_mode(&upper) else {
        return Err(dom_err(
            rt,
            "NotSupportedError",
            &format!("Unsupported unwrapKey algorithm '{name}'"),
        ));
    };
    check_key_alg_and_usage(rt, &upper, &unwrapping_key, USAGE_UNWRAP_KEY)?;
    let mut bytes = run_aes_decrypt(rt, mode, alg_obj, &unwrapping_key, &wrapped)?;
    let res = match format {
        "raw" => import_raw_bytes(rt, &args[4], std::mem::take(&mut bytes), extractable, usages),
        "spki" => import_spki_bytes(rt, &args[4], &bytes, extractable, usages),
        "pkcs8" => import_pkcs8_bytes(rt, &args[4], &bytes, extractable, usages),
        "jwk" => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| dom_err(rt, "DataError", "Unwrapped JWK is not valid UTF-8"))?;
            let parsed = crate::vm::json_parse_str(rt, text)
                .map_err(|_| dom_err(rt, "DataError", "Unwrapped JWK is not valid JSON"))?;
            let JsVal::Object(oid) = parsed else {
                return Err(dom_err(rt, "DataError", "Unwrapped JWK must be a JSON object"));
            };
            if !matches!(rt.heap[oid.0].kind, ObjectKind::Ordinary) {
                return Err(dom_err(rt, "DataError", "Unwrapped JWK must be a JSON object"));
            }
            // Isolate from page-controlled `Object.prototype` / `Array.prototype` hooks.
            rt.heap[oid.0].set_proto(None);
            import_jwk_obj(rt, &parsed, &args[4], extractable, usages, true)
        }
        _ => unreachable!(),
    };
    wipe(&mut bytes);
    res
}

/// Verifies an IEEE P1363 raw `r || s` ECDSA P-256 SHA-256 signature against a
/// SEC1 uncompressed (`04||x||y`) or compressed (`02/03||x`) public key.
pub fn p256_verify(pubkey_sec1: &[u8], msg: &[u8], sig_raw: &[u8]) -> bool {
    let Ok(pk) = ec::PublicKey::from_sec1(ec::Curve::P256, pubkey_sec1) else {
        return false;
    };
    ec::ecdsa_verify(&pk, hash::Hash::Sha256, msg, sig_raw)
}

/// Derives the uncompressed SEC1 public key for a big-endian 32-byte P-256 scalar `d`.
pub fn p256_public_key_from_d(privkey_d: &[u8]) -> Result<Vec<u8>, String> {
    let sk = ec::PrivateKey::from_bytes(ec::Curve::P256, privkey_d)
        .map_err(|_| String::from("Invalid P-256 private scalar"))?;
    Ok(sk.public_key().to_sec1())
}

/// Deterministically signs `msg` (RFC 6979 HMAC-SHA256) with a P-256 scalar `d`,
/// returning `(pubkey_sec1, sig_raw_r_s)`.
pub fn p256_sign_with_d(privkey_d: &[u8], msg: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let sk = ec::PrivateKey::from_bytes(ec::Curve::P256, privkey_d)
        .map_err(|_| String::from("Invalid P-256 private scalar"))?;
    let sig = ec::ecdsa_sign(&sk, hash::Hash::Sha256, msg, &[])
        .map_err(|_| String::from("P-256 ECDSA signing failed"))?;
    Ok((sk.public_key().to_sec1(), sig))
}
