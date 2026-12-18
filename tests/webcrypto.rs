use ferrum_html::parse_html;
use ferrum_js::{Interrupt, JsRuntime, structured::Snapshot};
use ferrum_net::{HttpClient, Url};
use std::time::{Duration, Instant};

fn runtime(url: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><body></body>"),
        Url::parse(url).unwrap(),
        HttpClient::new(),
    )
}

fn eval_async(rt: &mut JsRuntime, body: &str) -> String {
    let wrapped = format!(
        r#"
        globalThis.__wc_done = false;
        globalThis.__wc_out = "";
        globalThis.__wc_err = "";
        (async () => {{
            {body}
        }})().then(
            v => {{ globalThis.__wc_out = String(v); globalThis.__wc_done = true; }},
            e => {{ globalThis.__wc_err = (e && e.name ? e.name + ": " + e.message : String(e)); globalThis.__wc_done = true; }}
        );
        "#
    );
    rt.eval_script(&wrapped)
        .unwrap_or_else(|e| panic!("eval failed: {e:?}"));
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        rt.tick_timers_and_raf();
        let done = rt.eval_script("globalThis.__wc_done").unwrap();
        if done.to_bool() {
            break;
        }
        assert!(
            Instant::now() < until,
            "async script timed out; console={:?}",
            rt.console
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let err = rt.eval_script("globalThis.__wc_err").unwrap();
    let err_s = rt.val_to_string(&err);
    assert!(
        err_s.is_empty(),
        "async script rejected with: {err_s}; console={:?}",
        rt.console
    );
    let out = rt.eval_script("globalThis.__wc_out").unwrap();
    rt.val_to_string(&out)
}

const HELPERS: &str = r#"
function toHex(buf) {
    return Array.from(new Uint8Array(buf), b => b.toString(16).padStart(2, '0')).join('');
}
function fromHex(s) {
    const out = new Uint8Array(s.length / 2);
    for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
    return out;
}
async function rejectName(fn) {
    let p;
    try {
        p = fn();
    } catch (e) {
        return 'SYNC:' + (e && e.name ? e.name : String(e));
    }
    if (!(p instanceof Promise)) return 'NOT_PROMISE';
    try {
        await p;
        return 'RESOLVED';
    } catch (e) {
        return e && e.name ? e.name : String(e);
    }
}
"#;

#[test]
fn webcrypto_digest_sha1_and_sha2_nist_vectors() {
    let mut rt = runtime("https://crypto.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            const enc = new TextEncoder();
            const abc = enc.encode('abc');
            const d1 = toHex(await crypto.subtle.digest('SHA-1', abc));
            const d256 = toHex(await crypto.subtle.digest({{ name: 'sha-256' }}, abc));
            const d384 = toHex(await crypto.subtle.digest('SHA-384', new DataView(abc.buffer)));
            const d512 = toHex(await crypto.subtle.digest({{ name: 'SHA-512' }}, abc.buffer));
            const empty256 = toHex(await crypto.subtle.digest('SHA-256', new Uint8Array(0)));

            // Detached ArrayBuffer is treated as empty per WebIDL BufferSource copy.
            const det = new ArrayBuffer(4);
            det.transfer();
            const detached256 = toHex(await crypto.subtle.digest('SHA-256', det));

            const badAlg = await rejectName(() => crypto.subtle.digest('MD5', abc));
            const badArg = await rejectName(() => crypto.subtle.digest('SHA-256', 'not-a-buffer'));
            const noArgs = await rejectName(() => crypto.subtle.digest('SHA-256'));
            return [d1, d256, d384, d512, empty256 === detached256, badAlg, badArg, noArgs].join('|');
            "#
        ),
    );
    assert_eq!(
        out,
        concat!(
            "a9993e364706816aba3e25717850c26c9cd0d89d|",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad|",
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7|",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f|",
            "true|NotSupportedError|TypeError|TypeError"
        )
    );
}

#[test]
fn webcrypto_hmac_rfc4231_jwk_usages_and_extractability() {
    let mut rt = runtime("https://crypto.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            const enc = new TextEncoder();
            // RFC 4231 test case 1 (HMAC-SHA-256).
            const rawKey = fromHex('0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b');
            const data = enc.encode('Hi There');
            const key = await crypto.subtle.importKey(
                'raw', rawKey, {{ name: 'HMAC', hash: 'SHA-256' }}, true, ['verify', 'sign', 'sign']
            );
            const sig = await crypto.subtle.sign('HMAC', key, data);
            const ok = await crypto.subtle.verify('HMAC', key, sig, data);
            const badSig = new Uint8Array(sig.slice(0));
            badSig[0] ^= 1;
            const tampered = await crypto.subtle.verify('HMAC', key, badSig, data);

            // Export raw + JWK and re-import.
            const expRaw = toHex(await crypto.subtle.exportKey('raw', key));
            const expJwk = await crypto.subtle.exportKey('jwk', key);
            const reKey = await crypto.subtle.importKey(
                'jwk', expJwk, {{ name: 'HMAC', hash: {{ name: 'SHA-256' }} }}, false, ['verify']
            );
            const reOk = await crypto.subtle.verify('HMAC', reKey, sig, data);

            // Non-extractable rejection, wrong usage rejection, JWK mismatches.
            const noExport = await rejectName(() => crypto.subtle.exportKey('raw', reKey));
            const wrongUsage = await rejectName(() => crypto.subtle.sign('HMAC', reKey, data));
            const badJwkAlg = await rejectName(() => crypto.subtle.importKey(
                'jwk', {{ ...expJwk, alg: 'HS512' }}, {{ name: 'HMAC', hash: 'SHA-256' }}, true, ['sign']
            ));
            const badJwkExt = await rejectName(() => crypto.subtle.importKey(
                'jwk', {{ ...expJwk, ext: false }}, {{ name: 'HMAC', hash: 'SHA-256' }}, true, ['sign']
            ));
            const emptyUsage = await rejectName(() => crypto.subtle.generateKey(
                {{ name: 'HMAC', hash: 'SHA-256' }}, true, []
            ));

            // Generated HMAC key defaults to block size (SHA-384 -> 1024 bits).
            const gen = await crypto.subtle.generateKey(
                {{ name: 'HMAC', hash: 'SHA-384' }}, true, ['sign', 'verify']
            );
            const genSig = await crypto.subtle.sign('HMAC', gen, data);
            const genOk = await crypto.subtle.verify('HMAC', gen, genSig, data);

            // Non-byte-aligned HMAC key import masks unused trailing low bits (raw + jwk).
            const b64url = (bytes) => btoa(String.fromCharCode(...bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
            const kFfRaw = await crypto.subtle.importKey('raw', new Uint8Array([0xff]), {{ name: 'HMAC', hash: 'SHA-256', length: 1 }}, true, ['sign']);
            const k80Raw = await crypto.subtle.importKey('raw', new Uint8Array([0x80]), {{ name: 'HMAC', hash: 'SHA-256', length: 1 }}, true, ['sign']);
            const kFfJwk = await crypto.subtle.importKey('jwk', {{ kty: 'oct', k: b64url(new Uint8Array([0xff])), alg: 'HS256' }}, {{ name: 'HMAC', hash: 'SHA-256', length: 1 }}, true, ['sign']);
            const k9a = await crypto.subtle.importKey('raw', new Uint8Array([0xaa, 0xff]), {{ name: 'HMAC', hash: 'SHA-256', length: 9 }}, true, ['sign']);
            const k9b = await crypto.subtle.importKey('raw', new Uint8Array([0xaa, 0x80]), {{ name: 'HMAC', hash: 'SHA-256', length: 9 }}, true, ['sign']);
            const maskedOk =
                toHex(await crypto.subtle.sign('HMAC', kFfRaw, data)) === toHex(await crypto.subtle.sign('HMAC', k80Raw, data))
                && toHex(await crypto.subtle.sign('HMAC', kFfJwk, data)) === toHex(await crypto.subtle.sign('HMAC', k80Raw, data))
                && toHex(await crypto.subtle.exportKey('raw', kFfRaw)) === '80'
                && toHex(await crypto.subtle.exportKey('raw', kFfJwk)) === '80'
                && toHex(await crypto.subtle.sign('HMAC', k9a, data)) === toHex(await crypto.subtle.sign('HMAC', k9b, data))
                && toHex(await crypto.subtle.exportKey('raw', k9a)) === 'aa80';

            return [
                toHex(sig),
                ok, tampered,
                key.type, key.extractable, key.algorithm.name, key.algorithm.hash.name, key.algorithm.length,
                key.usages.join(','),
                expRaw === toHex(rawKey),
                expJwk.kty, expJwk.alg, expJwk.ext,
                reOk, noExport, wrongUsage, badJwkAlg, badJwkExt, emptyUsage,
                gen.algorithm.length, genSig.byteLength, genOk, maskedOk
            ].join('|');
            "#
        ),
    );
    assert_eq!(
        out,
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7|true|false|secret|true|HMAC|SHA-256|160|sign,verify|true|oct|HS256|true|true|InvalidAccessError|InvalidAccessError|DataError|DataError|SyntaxError|1024|48|true|true"
    );
}

#[test]
fn webcrypto_aes_gcm_cbc_ctr_and_kw_nist_vectors() {
    let mut rt = runtime("https://crypto.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            // AES-GCM test case 4 (128-bit key, 96-bit IV, AAD) & test case 5 (64-bit IV + 96-bit tag).
            const gcmKey = await crypto.subtle.importKey(
                'raw', fromHex('feffe9928665731c6d6a8f9467308308'), 'AES-GCM', true, ['encrypt', 'decrypt']
            );
            const aad = fromHex('feedfacedeadbeeffeedfacedeadbeefabaddad2');
            const pt = fromHex('d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39');
            const iv12 = fromHex('cafebabefacedbaddecaf888');
            const ctGcm = await crypto.subtle.encrypt({{ name: 'AES-GCM', iv: iv12, additionalData: aad, tagLength: 128 }}, gcmKey, pt);
            const decGcm = await crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv12, additionalData: aad }}, gcmKey, ctGcm);
            const iv8 = fromHex('cafebabefacedbad');
            const ctGcmShort = await crypto.subtle.encrypt({{ name: 'AES-GCM', iv: iv8, additionalData: aad, tagLength: 96 }}, gcmKey, pt);
            const decGcmShort = await crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv8, additionalData: aad, tagLength: 96 }}, gcmKey, ctGcmShort);

            // Tampered ciphertext and tampered AAD must reject with OperationError.
            const badCt = new Uint8Array(ctGcm.slice(0));
            badCt[badCt.length - 1] ^= 0x80;
            const gcmBadTag = await rejectName(() => crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv12, additionalData: aad }}, gcmKey, badCt));
            const gcmBadAad = await rejectName(() => crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv12, additionalData: new Uint8Array([1]) }}, gcmKey, ctGcm));
            const gcmBadTagLen = await rejectName(() => crypto.subtle.encrypt({{ name: 'AES-GCM', iv: iv12, tagLength: 88 }}, gcmKey, pt));
            const gcmEmptyIv = await rejectName(() => crypto.subtle.encrypt({{ name: 'AES-GCM', iv: new Uint8Array(0) }}, gcmKey, pt));

            // JWK export/import for AES-GCM.
            const gcmJwk = await crypto.subtle.exportKey('jwk', gcmKey);
            const gcm2 = await crypto.subtle.importKey('jwk', gcmJwk, 'AES-GCM', true, ['decrypt']);
            const decGcm2 = await crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv12, additionalData: aad }}, gcm2, ctGcm);

            // AES-CBC SP 800-38A vector + PKCS#7 padding check.
            const cbcKey = await crypto.subtle.importKey(
                'raw', fromHex('2b7e151628aed2a6abf7158809cf4f3c'), 'AES-CBC', true, ['encrypt', 'decrypt']
            );
            const cbcIv = fromHex('000102030405060708090a0b0c0d0e0f');
            const cbcPt = fromHex('6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51');
            const cbcCt = await crypto.subtle.encrypt({{ name: 'AES-CBC', iv: cbcIv }}, cbcKey, cbcPt);
            const cbcDec = await crypto.subtle.decrypt({{ name: 'AES-CBC', iv: cbcIv }}, cbcKey, cbcCt);
            const badPad = new Uint8Array(cbcCt.slice(0));
            badPad[badPad.length - 17] ^= 1;
            const cbcBadPad = await rejectName(() => crypto.subtle.decrypt({{ name: 'AES-CBC', iv: cbcIv }}, cbcKey, badPad));
            const cbcBadIv = await rejectName(() => crypto.subtle.encrypt({{ name: 'AES-CBC', iv: new Uint8Array(12) }}, cbcKey, cbcPt));

            // AES-CTR SP 800-38A vector + counter reuse guard.
            const ctrKey = await crypto.subtle.importKey(
                'raw', fromHex('2b7e151628aed2a6abf7158809cf4f3c'), 'AES-CTR', true, ['encrypt', 'decrypt']
            );
            const counter = fromHex('f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff');
            const ctrCt = await crypto.subtle.encrypt({{ name: 'AES-CTR', counter, length: 128 }}, ctrKey, cbcPt);
            const ctrDec = await crypto.subtle.decrypt({{ name: 'AES-CTR', counter, length: 128 }}, ctrKey, ctrCt);
            const ctrBadLen = await rejectName(() => crypto.subtle.encrypt({{ name: 'AES-CTR', counter, length: 0 }}, ctrKey, cbcPt));

            // AES-KW wrapKey / unwrapKey (RFC 3394 vector) + AES-GCM JWK wrap/unwrap.
            const kek = await crypto.subtle.importKey(
                'raw', fromHex('000102030405060708090a0b0c0d0e0f'), 'AES-KW', false, ['wrapKey', 'unwrapKey']
            );
            const target = await crypto.subtle.importKey(
                'raw', fromHex('00112233445566778899aabbccddeeff'), 'AES-GCM', true, ['encrypt', 'decrypt']
            );
            const wrappedKw = await crypto.subtle.wrapKey('raw', target, kek, 'AES-KW');
            const unwrappedKw = await crypto.subtle.unwrapKey('raw', wrappedKw, kek, 'AES-KW', 'AES-GCM', true, ['encrypt']);
            const unwrappedRaw = toHex(await crypto.subtle.exportKey('raw', unwrappedKw));

            const gcmWrapKey = await crypto.subtle.generateKey({{ name: 'AES-GCM', length: 256 }}, true, ['wrapKey', 'unwrapKey']);
            const wrapIv = crypto.getRandomValues(new Uint8Array(12));
            const wrappedJwk = await crypto.subtle.wrapKey('jwk', target, gcmWrapKey, {{ name: 'AES-GCM', iv: wrapIv }});
            const unwrappedJwk = await crypto.subtle.unwrapKey('jwk', wrappedJwk, gcmWrapKey, {{ name: 'AES-GCM', iv: wrapIv }}, 'AES-GCM', true, ['decrypt']);
            const unwrappedJwkRaw = toHex(await crypto.subtle.exportKey('raw', unwrappedJwk));

            return [
                toHex(ctGcm) === '42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47',
                toHex(decGcm) === toHex(pt),
                toHex(ctGcmShort) === '61353b4c2806934a777ff51fa22a4755699b2a714fcdc6f83766e5f97b6c742373806900e49f24b22b097544d4896b424989b5e1ebac0f07c23f45983612d2e79e3b0785561be14a',
                toHex(decGcmShort) === toHex(pt),
                toHex(decGcm2) === toHex(pt),
                gcmJwk.alg,
                gcmBadTag, gcmBadAad, gcmBadTagLen, gcmEmptyIv,
                toHex(cbcCt).startsWith('7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2'),
                toHex(cbcDec) === toHex(cbcPt),
                cbcBadPad, cbcBadIv,
                toHex(ctrCt) === '874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff',
                toHex(ctrDec) === toHex(cbcPt),
                ctrBadLen,
                toHex(wrappedKw) === '1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5',
                unwrappedRaw === '00112233445566778899aabbccddeeff',
                unwrappedJwkRaw === '00112233445566778899aabbccddeeff'
            ].join('|');
            "#
        ),
    );
    assert_eq!(
        out,
        "true|true|true|true|true|A128GCM|OperationError|OperationError|OperationError|OperationError|true|true|OperationError|OperationError|true|true|OperationError|true|true|true"
    );
}

#[test]
fn webcrypto_pbkdf2_and_hkdf_rfc_vectors_and_derive_key() {
    let mut rt = runtime("https://crypto.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            const enc = new TextEncoder();

            // PBKDF2 RFC 6070 (SHA-1) + SHA-256 + deriveKey into AES-GCM.
            const pbkdfKey = await crypto.subtle.importKey(
                'raw', enc.encode('password'), 'PBKDF2', false, ['deriveBits', 'deriveKey']
            );
            const pbkdfExtErr = await rejectName(() => crypto.subtle.importKey(
                'raw', enc.encode('password'), 'PBKDF2', true, ['deriveBits']
            ));
            const pb1 = toHex(await crypto.subtle.deriveBits(
                {{ name: 'PBKDF2', salt: enc.encode('salt'), iterations: 4096, hash: 'SHA-1' }}, pbkdfKey, 160
            ));
            const pb256 = toHex(await crypto.subtle.deriveBits(
                {{ name: 'PBKDF2', salt: enc.encode('salt'), iterations: 1, hash: 'SHA-256' }}, pbkdfKey, 256
            ));
            const pbZeroIter = await rejectName(() => crypto.subtle.deriveBits(
                {{ name: 'PBKDF2', salt: enc.encode('salt'), iterations: 0, hash: 'SHA-256' }}, pbkdfKey, 256
            ));
            const pbZeroLen = await rejectName(() => crypto.subtle.deriveBits(
                {{ name: 'PBKDF2', salt: enc.encode('salt'), iterations: 1, hash: 'SHA-256' }}, pbkdfKey, 0
            ));
            const derivedAes = await crypto.subtle.deriveKey(
                {{ name: 'PBKDF2', salt: enc.encode('salt'), iterations: 1, hash: 'SHA-256' }},
                pbkdfKey,
                {{ name: 'AES-GCM', length: 256 }},
                true,
                ['encrypt', 'decrypt']
            );
            const derivedAesRaw = toHex(await crypto.subtle.exportKey('raw', derivedAes));

            // HKDF RFC 5869 test case 1 + empty length + deriveKey into HMAC.
            const hkdfKey = await crypto.subtle.importKey(
                'raw', fromHex('0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b'), 'HKDF', false, ['deriveBits', 'deriveKey']
            );
            const hk1 = toHex(await crypto.subtle.deriveBits(
                {{
                    name: 'HKDF',
                    hash: 'SHA-256',
                    salt: fromHex('000102030405060708090a0b0c'),
                    info: fromHex('f0f1f2f3f4f5f6f7f8f9')
                }},
                hkdfKey,
                42 * 8
            ));
            const hkEmpty = (await crypto.subtle.deriveBits(
                {{ name: 'HKDF', hash: 'SHA-256', salt: new Uint8Array(0), info: new Uint8Array(0) }},
                hkdfKey,
                0
            )).byteLength;
            const derivedHmac = await crypto.subtle.deriveKey(
                {{
                    name: 'HKDF',
                    hash: 'SHA-256',
                    salt: fromHex('000102030405060708090a0b0c'),
                    info: fromHex('f0f1f2f3f4f5f6f7f8f9')
                }},
                hkdfKey,
                {{ name: 'HMAC', hash: 'SHA-256', length: 256 }},
                true,
                ['sign']
            );
            const derivedHmacRaw = toHex(await crypto.subtle.exportKey('raw', derivedHmac));

            return [
                pbkdfExtErr,
                pb1 === '4b007901b765489abead49d926f721d065a429c1',
                pb256 === '120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b',
                derivedAesRaw === pb256,
                pbZeroIter, pbZeroLen,
                hk1 === '3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865',
                hkEmpty === 0,
                derivedHmacRaw === '3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf'
            ].join('|');
            "#
        ),
    );
    assert_eq!(
        out,
        "SyntaxError|true|true|true|OperationError|OperationError|true|true|true"
    );
}

#[test]
fn webcrypto_ecdsa_and_ecdh_p256_p384_formats_and_vectors() {
    let mut rt = runtime("https://crypto.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            const msg = new TextEncoder().encode('WebCrypto ECDSA P-256 & P-384');

            // 1. ECDSA P-256 & P-384 generateKey, sign, verify, raw/spki/pkcs8/jwk roundtrip.
            const results = [];
            for (const [curve, hash, sigLen] of [['P-256', 'SHA-256', 64], ['P-384', 'SHA-384', 96]]) {{
                const pair = await crypto.subtle.generateKey(
                    {{ name: 'ECDSA', namedCurve: curve }}, true, ['sign', 'verify']
                );
                const sig = await crypto.subtle.sign({{ name: 'ECDSA', hash }}, pair.privateKey, msg);
                const ok = await crypto.subtle.verify({{ name: 'ECDSA', hash }}, pair.publicKey, sig, msg);
                const bad = new Uint8Array(sig.slice(0));
                bad[sigLen - 1] ^= 1;
                const badOk = await crypto.subtle.verify({{ name: 'ECDSA', hash }}, pair.publicKey, bad, msg);

                const rawPub = await crypto.subtle.exportKey('raw', pair.publicKey);
                const spki = await crypto.subtle.exportKey('spki', pair.publicKey);
                const pkcs8 = await crypto.subtle.exportKey('pkcs8', pair.privateKey);
                const jwkPub = await crypto.subtle.exportKey('jwk', pair.publicKey);
                const jwkPriv = await crypto.subtle.exportKey('jwk', pair.privateKey);

                const pubFromRaw = await crypto.subtle.importKey('raw', rawPub, {{ name: 'ECDSA', namedCurve: curve }}, true, ['verify']);
                const pubFromSpki = await crypto.subtle.importKey('spki', spki, {{ name: 'ECDSA', namedCurve: curve }}, true, ['verify']);
                const pubFromJwk = await crypto.subtle.importKey('jwk', jwkPub, {{ name: 'ECDSA', namedCurve: curve }}, true, ['verify']);
                const privFromPkcs8 = await crypto.subtle.importKey('pkcs8', pkcs8, {{ name: 'ECDSA', namedCurve: curve }}, true, ['sign']);
                const privFromJwk = await crypto.subtle.importKey('jwk', jwkPriv, {{ name: 'ECDSA', namedCurve: curve }}, true, ['sign']);

                const sig2 = await crypto.subtle.sign({{ name: 'ECDSA', hash }}, privFromPkcs8, msg);
                const sig3 = await crypto.subtle.sign({{ name: 'ECDSA', hash }}, privFromJwk, msg);
                const allOk = sig.byteLength === sigLen && ok && !badOk
                    && await crypto.subtle.verify({{ name: 'ECDSA', hash }}, pubFromRaw, sig2, msg)
                    && await crypto.subtle.verify({{ name: 'ECDSA', hash }}, pubFromSpki, sig3, msg)
                    && await crypto.subtle.verify({{ name: 'ECDSA', hash }}, pubFromJwk, sig, msg);
                results.push(allOk);
            }}

            // 2. ECDSA error paths: empty private usages, curve mismatch on SPKI, JWK `alg` validation, wrong key type.
            const noSignUsage = await rejectName(() => crypto.subtle.generateKey(
                {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']
            ));
            const p256Pair = await crypto.subtle.generateKey({{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['sign', 'verify']);
            const p256Spki = await crypto.subtle.exportKey('spki', p256Pair.publicKey);
            const p256Jwk = await crypto.subtle.exportKey('jwk', p256Pair.publicKey);
            const p256GoodAlg = await crypto.subtle.importKey(
                'jwk', {{ ...p256Jwk, alg: 'ES256' }}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']
            );
            const p256BadAlg = await rejectName(() => crypto.subtle.importKey(
                'jwk', {{ ...p256Jwk, alg: 'ES384' }}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']
            ));
            const p256UnrelatedAlg = await rejectName(() => crypto.subtle.importKey(
                'jwk', {{ ...p256Jwk, alg: 'RS256' }}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']
            ));
            const p384Pair = await crypto.subtle.generateKey({{ name: 'ECDSA', namedCurve: 'P-384' }}, true, ['sign', 'verify']);
            const p384Jwk = await crypto.subtle.exportKey('jwk', p384Pair.publicKey);
            const p384GoodAlg = await crypto.subtle.importKey(
                'jwk', {{ ...p384Jwk, alg: 'ES384' }}, {{ name: 'ECDSA', namedCurve: 'P-384' }}, true, ['verify']
            );
            const p384BadAlg = await rejectName(() => crypto.subtle.importKey(
                'jwk', {{ ...p384Jwk, alg: 'ES256' }}, {{ name: 'ECDSA', namedCurve: 'P-384' }}, true, ['verify']
            ));
            // Also validate JWK `alg` on unwrapKey('jwk', ...).
            const wrapKey = await crypto.subtle.generateKey({{ name: 'AES-GCM', length: 128 }}, false, ['encrypt', 'unwrapKey']);
            const wIv = crypto.getRandomValues(new Uint8Array(12));
            const badWrappedJwk = await crypto.subtle.encrypt(
                {{ name: 'AES-GCM', iv: wIv }},
                wrapKey,
                new TextEncoder().encode(JSON.stringify({{ ...p256Jwk, alg: 'ES384' }}))
            );
            const unwrapBadAlg = await rejectName(() => crypto.subtle.unwrapKey(
                'jwk', badWrappedJwk, wrapKey, {{ name: 'AES-GCM', iv: wIv }}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']
            ));
            const jwkAlgOk = (p256GoodAlg instanceof CryptoKey) && (p384GoodAlg instanceof CryptoKey)
                && p256BadAlg === 'DataError' && p256UnrelatedAlg === 'DataError'
                && p384BadAlg === 'DataError' && unwrapBadAlg === 'DataError';

            const curveMismatch = await rejectName(() => crypto.subtle.importKey(
                'spki', p256Spki, {{ name: 'ECDSA', namedCurve: 'P-384' }}, true, ['verify']
            ));
            const badCurve = await rejectName(() => crypto.subtle.generateKey(
                {{ name: 'ECDSA', namedCurve: 'P-521' }}, true, ['sign', 'verify']
            ));
            const rsaNotSupported = await rejectName(() => crypto.subtle.generateKey(
                {{ name: 'RSA-OAEP', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }},
                true, ['encrypt', 'decrypt']
            ));

            // 3. ECDH P-256 NIST CAVP vector + generateKey + deriveBits + deriveKey -> HKDF -> AES-GCM.
            const b64url = (bytes) => btoa(String.fromCharCode(...bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
            const cavpPriv = await crypto.subtle.importKey('jwk', {{
                kty: 'EC', crv: 'P-256',
                d: b64url(fromHex('7d7dc5f71eb29ddaf80d6214632eeae03d9058af1fb6d22ed80badb62bc1a534')),
                x: b64url(fromHex('ead218590119e8876b29146ff89ca61770c4edbbf97d38ce385ed281d8a6b230')),
                y: b64url(fromHex('28af61281fd35e2fa7002523acc85a429cb06ee6648325389f59edfce1405141'))
            }}, {{ name: 'ECDH', namedCurve: 'P-256' }}, false, ['deriveBits']);
            const cavpPeer = await crypto.subtle.importKey('raw', fromHex(
                '04' +
                '700c48f77f56584c5cc632ca65640db91b6bacce3a4df6b42ce7cc838833d287' +
                'db71e509e3fd9b060ddb20ba5c51dcc5948d46fbf640dfe0441782cab85fa4ac'
            ), {{ name: 'ECDH', namedCurve: 'P-256' }}, true, []);
            const cavpZ = toHex(await crypto.subtle.deriveBits({{ name: 'ECDH', public: cavpPeer }}, cavpPriv, 256));

            const a = await crypto.subtle.generateKey({{ name: 'ECDH', namedCurve: 'P-256' }}, true, ['deriveBits', 'deriveKey']);
            const b = await crypto.subtle.generateKey({{ name: 'ECDH', namedCurve: 'P-256' }}, true, ['deriveBits', 'deriveKey']);
            const secA = toHex(await crypto.subtle.deriveBits({{ name: 'ECDH', public: b.publicKey }}, a.privateKey, 256));
            const secB = toHex(await crypto.subtle.deriveBits({{ name: 'ECDH', public: a.publicKey }}, b.privateKey, null));
            const secTrunc = toHex(await crypto.subtle.deriveBits({{ name: 'ECDH', public: b.publicKey }}, a.privateKey, 128));
            const secTooLong = await rejectName(() => crypto.subtle.deriveBits({{ name: 'ECDH', public: b.publicKey }}, a.privateKey, 264));

            // ECDH -> deriveKey(HKDF) -> deriveKey(AES-GCM) end-to-end.
            const hkdfA = await crypto.subtle.deriveKey({{ name: 'ECDH', public: b.publicKey }}, a.privateKey, 'HKDF', false, ['deriveKey']);
            const hkdfB = await crypto.subtle.deriveKey({{ name: 'ECDH', public: a.publicKey }}, b.privateKey, 'HKDF', false, ['deriveKey']);
            const salt = new Uint8Array(16);
            const info = new TextEncoder().encode('session');
            const aesA = await crypto.subtle.deriveKey({{ name: 'HKDF', hash: 'SHA-256', salt, info }}, hkdfA, {{ name: 'AES-GCM', length: 128 }}, false, ['encrypt']);
            const aesB = await crypto.subtle.deriveKey({{ name: 'HKDF', hash: 'SHA-256', salt, info }}, hkdfB, {{ name: 'AES-GCM', length: 128 }}, false, ['decrypt']);
            const iv = crypto.getRandomValues(new Uint8Array(12));
            const ct = await crypto.subtle.encrypt({{ name: 'AES-GCM', iv }}, aesA, msg);
            const pt = new TextDecoder().decode(await crypto.subtle.decrypt({{ name: 'AES-GCM', iv }}, aesB, ct));

            // ECDH public key usages must be empty; cross-curve must reject with InvalidAccessError.
            const b384 = await crypto.subtle.generateKey({{ name: 'ECDH', namedCurve: 'P-384' }}, true, ['deriveBits']);
            const crossCurve = await rejectName(() => crypto.subtle.deriveBits({{ name: 'ECDH', public: b384.publicKey }}, a.privateKey, 128));
            const ecdhPubUsageErr = await rejectName(() => crypto.subtle.importKey(
                'raw', fromHex('04' + '00'.repeat(64)), {{ name: 'ECDH', namedCurve: 'P-256' }}, true, ['deriveBits']
            ));

            return [
                results.join(','),
                jwkAlgOk,
                noSignUsage, curveMismatch, badCurve, rsaNotSupported,
                cavpZ === '46fc62106420ff012e54a434fbdd2d25ccc5852060561e68040dd7778997bd7b',
                secA.length === 64, secA === secB, secA.startsWith(secTrunc), secTooLong,
                pt === 'WebCrypto ECDSA P-256 & P-384',
                a.publicKey.usages.length === 0,
                crossCurve, ecdhPubUsageErr
            ].join('|');
            "#
        ),
    );
    assert_eq!(
        out,
        "true,true|true|SyntaxError|DataError|NotSupportedError|NotSupportedError|true|true|true|true|OperationError|true|true|InvalidAccessError|SyntaxError"
    );
}

#[test]
fn webcrypto_webidl_brands_secure_context_gc_and_structured_clone() {
    // 1. Secure context: interfaces, non-constructible, brand checks, caching, GC, structuredClone.
    let mut rt = runtime("https://secure.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            const ctorErrs = [Crypto, SubtleCrypto, CryptoKey].map(C => {{
                try {{ new C(); return 'OK'; }} catch (e) {{ return e.name; }}
            }});
            const tags = [
                Object.prototype.toString.call(crypto),
                Object.prototype.toString.call(crypto.subtle),
                crypto instanceof Crypto,
                crypto.subtle instanceof SubtleCrypto,
                crypto.subtle === crypto.subtle
            ];

            // Brand checks: Crypto getters/methods throw TypeError; SubtleCrypto rejects Promise with TypeError.
            const cryptoBrand = (() => {{
                try {{ Crypto.prototype.randomUUID.call({{}}); return 'OK'; }} catch (e) {{ return e.name; }}
            }})();
            const subtleGetterBrand = (() => {{
                try {{ Object.getOwnPropertyDescriptor(Crypto.prototype, 'subtle').get.call({{}}); return 'OK'; }} catch (e) {{ return e.name; }}
            }})();
            const keyGetterBrand = (() => {{
                try {{ Object.getOwnPropertyDescriptor(CryptoKey.prototype, 'type').get.call({{}}); return 'OK'; }} catch (e) {{ return e.name; }}
            }})();
            const subtleMethodBrand = await rejectName(() => SubtleCrypto.prototype.digest.call({{}}, 'SHA-256', new Uint8Array(1)));

            // CryptoKey cached frozen algorithm/usages + structuredClone (including non-extractable!).
            const key = await crypto.subtle.generateKey({{ name: 'HMAC', hash: 'SHA-256' }}, false, ['sign', 'verify']);
            const sameObj = key.algorithm === key.algorithm && key.usages === key.usages;
            const frozen = Object.isFrozen(key.algorithm) && Object.isFrozen(key.algorithm.hash) && Object.isFrozen(key.usages);
            const keyTag = Object.prototype.toString.call(key);
            const cloned = structuredClone(key);
            const data = new TextEncoder().encode('clone-check');
            const sig = await crypto.subtle.sign('HMAC', key, data);
            const cloneVerified = await crypto.subtle.verify('HMAC', cloned, sig, data);
            const cloneNonExt = await rejectName(() => crypto.subtle.exportKey('raw', cloned));

            // Crypto and SubtleCrypto are NOT cloneable (DataCloneError).
            const cryptoCloneErr = (() => {{
                try {{ structuredClone(crypto); return 'OK'; }} catch (e) {{ return e.name; }}
            }})();
            const subtleCloneErr = (() => {{
                try {{ structuredClone(crypto.subtle); return 'OK'; }} catch (e) {{ return e.name; }}
            }})();

            globalThis.__gcKey = key;
            return [
                ctorErrs.join(','),
                tags.join(','),
                cryptoBrand, subtleGetterBrand, keyGetterBrand, subtleMethodBrand,
                key instanceof CryptoKey, keyTag, sameObj, frozen,
                cloned instanceof CryptoKey, cloned !== key, cloned.extractable,
                cloneVerified, cloneNonExt, cryptoCloneErr, subtleCloneErr
            ].join('|');
            "#
        ),
    );
    assert_eq!(
        out,
        "TypeError,TypeError,TypeError|[object Crypto],[object SubtleCrypto],true,true,true|TypeError|TypeError|TypeError|TypeError|true|[object CryptoKey]|true|true|true|true|false|true|InvalidAccessError|DataCloneError|DataCloneError"
    );

    // Trigger GC and ensure cached `algorithm`, `usages`, and `crypto.subtle` survive intact.
    rt.collect_garbage();
    let after_gc = eval_async(
        &mut rt,
        r#"
        const k = globalThis.__gcKey;
        return [k.algorithm.name, k.algorithm.hash.name, k.usages.join(','), crypto.subtle instanceof SubtleCrypto].join('|');
        "#,
    );
    assert_eq!(after_gc, "HMAC|SHA-256|sign,verify|true");

    // Structured clone wire packet roundtrip + forged packet rejection.
    let key_val = rt.eval_script("globalThis.__gcKey").unwrap();
    let snap = Snapshot::capture(&mut rt, &key_val, 65536).unwrap();
    let packet = snap.to_packet().unwrap();
    let decoded = Snapshot::from_packet(&packet, 65536).unwrap();
    let restored = decoded.restore(&mut rt);
    rt.set_global("__restoredKey", restored);
    let wire_ok = eval_async(
        &mut rt,
        r#"
        const data = new TextEncoder().encode('wire-test');
        const sig = await crypto.subtle.sign('HMAC', globalThis.__gcKey, data);
        return await crypto.subtle.verify('HMAC', globalThis.__restoredKey, sig, data);
        "#,
    );
    assert_eq!(wire_ok, "true");

    // 2. Insecure context (`http://example.com/`): `subtle`, `SubtleCrypto`, `CryptoKey` absent.
    let mut insecure = runtime("http://insecure.example/");
    let ins_out = insecure
        .eval_script(
            "[crypto instanceof Crypto, 'subtle' in crypto, crypto.subtle === undefined, typeof SubtleCrypto, typeof CryptoKey].join('|')",
        )
        .unwrap();
    assert_eq!(
        insecure.val_to_string(&ins_out),
        "true|false|true|undefined|undefined"
    );
}

#[test]
fn webcrypto_available_in_dedicated_worker_and_clones_keys_via_postmessage() {
    let mut rt = runtime("https://workers.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            const hmacKey = await crypto.subtle.generateKey({{ name: 'HMAC', hash: 'SHA-256' }}, false, ['sign', 'verify']);
            const msg = new TextEncoder().encode('window-to-worker');
            const winSig = await crypto.subtle.sign('HMAC', hmacKey, msg);

            const workerSrc = `
                self.onmessage = async (e) => {{
                    const {{ key, msg, winSig }} = e.data;
                    const verified = await self.crypto.subtle.verify('HMAC', key, winSig, msg);
                    const digest = Array.from(new Uint8Array(
                        await self.crypto.subtle.digest('SHA-256', new TextEncoder().encode('abc'))
                    ), b => b.toString(16).padStart(2, '0')).join('');
                    const aesKey = await self.crypto.subtle.generateKey({{ name: 'AES-GCM', length: 128 }}, true, ['encrypt', 'decrypt']);
                    const iv = self.crypto.getRandomValues(new Uint8Array(12));
                    const ct = await self.crypto.subtle.encrypt({{ name: 'AES-GCM', iv }}, aesKey, msg);
                    const pt = new TextDecoder().decode(await self.crypto.subtle.decrypt({{ name: 'AES-GCM', iv }}, aesKey, ct));
                    const ec = await self.crypto.subtle.generateKey({{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['sign', 'verify']);
                    const ecSig = await self.crypto.subtle.sign({{ name: 'ECDSA', hash: 'SHA-256' }}, ec.privateKey, msg);
                    const ecOk = await self.crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, ec.publicKey, ecSig, msg);
                    let noExt = 'RESOLVED';
                    try {{ await self.crypto.subtle.exportKey('raw', key); }} catch (err) {{ noExt = err.name; }}
                    self.postMessage([
                        self.crypto instanceof Crypto,
                        self.crypto.subtle instanceof SubtleCrypto,
                        key instanceof CryptoKey,
                        key.extractable,
                        verified,
                        noExt,
                        digest === 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
                        pt === 'window-to-worker',
                        ecOk
                    ].join('|'));
                }};
            `;
            const url = URL.createObjectURL(new Blob([workerSrc], {{ type: 'text/javascript' }}));
            const w = new Worker(url);
            const reply = await new Promise((resolve, reject) => {{
                w.onmessage = (e) => resolve(e.data);
                w.onerror = (e) => reject(new Error(e.message || 'worker error'));
                w.postMessage({{ key: hmacKey, msg, winSig }});
            }});
            w.terminate();
            URL.revokeObjectURL(url);
            return reply;
            "#
        ),
    );
    assert_eq!(
        out,
        "true|true|true|false|true|InvalidAccessError|true|true|true"
    );
}

#[test]
fn webcrypto_pbkdf2_runs_off_interpreter_thread_and_respects_interrupt() {
    let mut rt = runtime("https://crypto.example/");
    let interrupt = Interrupt::default();
    let version = interrupt.version();

    // Start a huge 50,000,000-iteration PBKDF2 derivation inside an interrupt scope.
    let start = Instant::now();
    interrupt.run(version, || {
        rt.eval_script(
            r#"
            globalThis.__timerFired = false;
            globalThis.__pbkdfState = 'pending';
            setTimeout(() => { globalThis.__timerFired = true; }, 1);
            crypto.subtle.importKey('raw', new TextEncoder().encode('password'), 'PBKDF2', false, ['deriveBits'])
                .then(k => crypto.subtle.deriveBits(
                    { name: 'PBKDF2', salt: new TextEncoder().encode('salt'), iterations: 50000000, hash: 'SHA-256' },
                    k,
                    256
                ))
                .then(
                    () => { globalThis.__pbkdfState = 'resolved'; },
                    e => { globalThis.__pbkdfState = 'rejected:' + e.name; }
                );
            "#,
        )
        .unwrap();
    });
    // Must return immediately without blocking JS on 50M iterations.
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "PBKDF2 blocked interpreter thread for {:?}",
        start.elapsed()
    );
    assert!(rt.has_active_animations(), "runtime must report pending async PBKDF2 job");

    // Timers must keep making progress while PBKDF2 runs on its background thread.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        interrupt.run(version, || {
            rt.tick_timers_and_raf();
        });
        if rt.eval_script("globalThis.__timerFired").unwrap().to_bool() {
            break;
        }
        assert!(Instant::now() < deadline, "timer did not fire while PBKDF2 was running");
        std::thread::sleep(Duration::from_millis(2));
    }
    let pending_val = rt.eval_script("globalThis.__pbkdfState").unwrap();
    assert_eq!(rt.val_to_string(&pending_val), "pending");

    // Cancelling the Interrupt ticket must abandon the background PBKDF2 job promptly.
    interrupt.cancel();
    let cancel_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        rt.tick_timers_and_raf();
        let state_val = rt.eval_script("globalThis.__pbkdfState").unwrap();
        let state = rt.val_to_string(&state_val);
        if state != "pending" {
            assert_eq!(state, "rejected:AbortError");
            break;
        }
        assert!(
            Instant::now() < cancel_deadline,
            "PBKDF2 worker did not cancel after Interrupt::cancel()"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!rt.has_active_animations());
}

#[test]
fn webcrypto_wrap_and_unwrap_jwk_isolated_from_prototype_hooks() {
    let mut rt = runtime("https://crypto.example/");
    let out = eval_async(
        &mut rt,
        &format!(
            r#"{HELPERS}
            const wrappingKey = await crypto.subtle.generateKey({{ name: 'AES-GCM', length: 256 }}, false, ['wrapKey', 'unwrapKey']);
            const symKey = await crypto.subtle.importKey(
                'raw', fromHex('00112233445566778899aabbccddeeff'), 'AES-GCM', true, ['encrypt', 'decrypt']
            );
            const ecPair = await crypto.subtle.generateKey({{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['sign', 'verify']);
            const iv1 = crypto.getRandomValues(new Uint8Array(12));
            const iv2 = crypto.getRandomValues(new Uint8Array(12));

            // Install hostile prototype hooks on Object.prototype and Array.prototype.
            let hookCalls = 0;
            Object.prototype.toJSON = function() {{ hookCalls++; return {{ hijacked: true }}; }};
            Array.prototype.toJSON = function() {{ hookCalls++; return ['hijacked']; }};
            Object.prototype.ext = false;
            Object.prototype.use = 'wrong';
            const origIter = Array.prototype[Symbol.iterator];
            Array.prototype[Symbol.iterator] = function() {{ hookCalls++; throw new Error('iterator hijacked'); }};

            try {{
                const iterOf = (...xs) => ({{
                    [Symbol.iterator]() {{
                        let i = 0;
                        return {{ next() {{ return i < xs.length ? {{ value: xs[i++], done: false }} : {{ done: true }}; }} }};
                    }}
                }});
                const wrappedSym = await crypto.subtle.wrapKey('jwk', symKey, wrappingKey, {{ name: 'AES-GCM', iv: iv1 }});
                const unwrappedSym = await crypto.subtle.unwrapKey(
                    'jwk', wrappedSym, wrappingKey, {{ name: 'AES-GCM', iv: iv1 }}, 'AES-GCM', true, iterOf('encrypt', 'decrypt')
                );
                const symRaw = toHex(await crypto.subtle.exportKey('raw', unwrappedSym));

                const wrappedEc = await crypto.subtle.wrapKey('jwk', ecPair.privateKey, wrappingKey, {{ name: 'AES-GCM', iv: iv2 }});
                const unwrappedEc = await crypto.subtle.unwrapKey(
                    'jwk', wrappedEc, wrappingKey, {{ name: 'AES-GCM', iv: iv2 }}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, iterOf('sign')
                );
                const msg = new TextEncoder().encode('isolated-jwk');
                const sig = await crypto.subtle.sign({{ name: 'ECDSA', hash: 'SHA-256' }}, unwrappedEc, msg);
                const verified = await crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, ecPair.publicKey, sig, msg);

                // AES-KW wrapping of JWK whose JSON length is not divisible by 8 (e.g. 91 bytes).
                const kwKey = await crypto.subtle.generateKey({{ name: 'AES-KW', length: 128 }}, false, iterOf('wrapKey', 'unwrapKey'));
                const symSingleUsage = await crypto.subtle.importKey(
                    'raw', fromHex('00112233445566778899aabbccddeeff'), 'AES-GCM', true, iterOf('encrypt')
                );
                const kwWrappedJwk = await crypto.subtle.wrapKey('jwk', symSingleUsage, kwKey, 'AES-KW');
                const kwUnwrappedJwk = await crypto.subtle.unwrapKey(
                    'jwk', kwWrappedJwk, kwKey, 'AES-KW', 'AES-GCM', true, iterOf('encrypt')
                );
                const kwRaw = toHex(await crypto.subtle.exportKey('raw', kwUnwrappedJwk));
                const kwWrappedEc = await crypto.subtle.wrapKey('jwk', ecPair.privateKey, kwKey, 'AES-KW');
                const kwUnwrappedEc = await crypto.subtle.unwrapKey(
                    'jwk', kwWrappedEc, kwKey, 'AES-KW', {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, iterOf('sign')
                );
                const kwEcSig = await crypto.subtle.sign({{ name: 'ECDSA', hash: 'SHA-256' }}, kwUnwrappedEc, msg);
                const kwEcOk = await crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, ecPair.publicKey, kwEcSig, msg);

                // Caller-supplied Object.create(null) JWK with own getters must invoke getters.
                const nullProtoJwk = Object.create(null);
                Object.defineProperty(nullProtoJwk, 'kty', {{ get() {{ return 'oct'; }}, enumerable: true }});
                Object.defineProperty(nullProtoJwk, 'k', {{ get() {{ return 'ABEiM0RVZneImaq7zN3u_w'; }}, enumerable: true }});
                Object.defineProperty(nullProtoJwk, 'alg', {{ get() {{ return 'A128GCM'; }}, enumerable: true }});
                const importedNull = await crypto.subtle.importKey('jwk', nullProtoJwk, 'AES-GCM', true, iterOf('encrypt'));
                const importedNullRaw = toHex(await crypto.subtle.exportKey('raw', importedNull));

                const nullProtoNonExt = Object.create(null);
                Object.defineProperty(nullProtoNonExt, 'kty', {{ get() {{ return 'oct'; }}, enumerable: true }});
                Object.defineProperty(nullProtoNonExt, 'k', {{ get() {{ return 'ABEiM0RVZneImaq7zN3u_w'; }}, enumerable: true }});
                Object.defineProperty(nullProtoNonExt, 'ext', {{ get() {{ return false; }}, enumerable: true }});
                const nullExtErr = await rejectName(() => crypto.subtle.importKey(
                    'jwk', nullProtoNonExt, 'AES-GCM', true, iterOf('encrypt')
                ));

                return [
                    hookCalls === 0,
                    symRaw === '00112233445566778899aabbccddeeff',
                    verified,
                    kwRaw === '00112233445566778899aabbccddeeff',
                    kwEcOk,
                    importedNullRaw === '00112233445566778899aabbccddeeff',
                    nullExtErr
                ].join('|');
            }} finally {{
                delete Object.prototype.toJSON;
                delete Array.prototype.toJSON;
                delete Object.prototype.ext;
                delete Object.prototype.use;
                Array.prototype[Symbol.iterator] = origIter;
            }}
            "#
        ),
    );
    assert_eq!(out, "true|true|true|true|true|true|DataError");
}
