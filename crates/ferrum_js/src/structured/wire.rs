//! Structured clone wire format for renderer processes. The browser routes
//! opaque bounded payloads. It neither interprets JS objects nor compiles
//! regular expressions. Only validated graphs can be restored in a realm.
use super::{Node, Snapshot, TypedKind, Value};
use ferrum_platform::ipc::{self, Decoder, Encoder, Wire};
use ferrum_platform::wire_enum;

wire_enum!(TypedKind {
    0=>Int8,1=>Uint8,2=>Uint8Clamped,3=>Int16,4=>Uint16,5=>Int32,6=>Uint32,7=>Float32,
    8=>Float64,9=>Float16,10=>BigInt64,11=>BigUint64
});
wire_enum!(Value {
    0=>Undefined,1=>Null,2=>Bool(b),3=>Number(n),4=>BigInt(n),5=>Text(s),6=>Units(s),7=>Ref(i)
});
wire_enum!(Node {
    0=>Record(p),1=>Array(length,p),2=>Map(items),3=>Set(items),4=>Regex(pattern,flags),5=>Date(ms),
    6=>Error(name,message),7=>File(bytes,mime,file),8=>Bytes(index),9=>Typed(i,kind,off,len),
    10=>View(i,off,len),11=>Boxed(v),12=>Geometry(g),13=>Image(w,h,i),14=>FileList(files),15=>DomError(detail),16=>FileSystem(handle),
    17=>WasmMemory(index,max_pages,memory64),18=>WasmModule(index),19=>DomQuad(p1,p2,p3,p4),20=>CryptoKey(key),
    21=>TransferredPort(index)
});

impl Snapshot {
    pub fn to_packet(&self) -> ipc::Result<Vec<u8>> {
        if !self.shared.is_empty()
            || !self.modules.is_empty()
            || self
                .objects
                .iter()
                .any(|n| matches!(n, Node::TransferredPort(_)))
        {
            return Err(ipc::invalid());
        }
        let mut output = Encoder::default();
        self.root.write(&mut output)?;
        self.objects.write(&mut output)?;
        self.buffers.write(&mut output)?;
        Ok(output.finish())
    }
    pub fn from_packet(bytes: &[u8], limit: usize) -> ipc::Result<Self> {
        // Account actual graph sizes on reception. No size supplied by
        // another renderer is trusted for allocation or inbox accounting.
        if bytes.len() > limit.saturating_mul(2) {
            return Err(ipc::invalid());
        }
        let mut input = Decoder::new(bytes)?;
        let mut result = Self {
            root: input.read()?,
            objects: input.read()?,
            buffers: input.read()?,
            shared: Default::default(),
            modules: Default::default(),
            size: 0,
        };
        input.end()?;
        let mut size = bytes.len();
        let valid = |v: &Value| !matches!(v,Value::Ref(i) if *i>=result.objects.len());
        if !valid(&result.root)
            || result.objects.len() > limit / 128
            || result.buffers.len() > result.objects.len()
        {
            return Err(ipc::invalid());
        }
        if result.buffers.iter().any(|(data, (max, immutable))| {
            max.is_some_and(|m| *immutable || m < data.len() || m > 64 * 1024 * 1024)
        }) {
            return Err(ipc::invalid());
        }
        let view = |i: usize, off: usize, len: Option<usize>, width: usize| {
            result.buffers.get(i).is_some_and(|(data, _)| {
                off.is_multiple_of(width)
                    && off <= data.len()
                    && len.is_none_or(|n| n.is_multiple_of(width) && n <= data.len() - off)
            })
        };
        for node in &result.objects {
            size = size.saturating_add(128);
            if let Node::Array(len, fields) = node {
                if *len > u32::MAX as usize {
                    return Err(ipc::invalid());
                }
                size += (*len).min(fields.len()) * 16;
            }
            let ok = match node {
                Node::Record(fields) | Node::Array(_, fields) => {
                    let mut next = 0;
                    size += fields.len() * 56;
                    fields.iter().all(|(k, v)| {
                        if let Node::Array(len, _) = node
                            && let Some(i) = crate::vm::array::index(k)
                        {
                            if i >= *len || i < next {
                                return false;
                            }
                            next = i + 1;
                        }
                        valid(v)
                    })
                }
                Node::Map(entries) => {
                    size += entries.len() * 96;
                    entries.iter().all(|(a, b)| valid(a) && valid(b))
                }
                Node::Set(items) => {
                    size += items.len() * 48;
                    items.iter().all(valid)
                }
                Node::FileSystem(f) => f.valid(),
                Node::Bytes(i) => *i < result.buffers.len(),
                Node::Typed(i, k, off, len) => view(*i, *off, *len, k.bytes_per_element()),
                Node::View(i, off, len) => view(*i, *off, *len, 1),
                Node::Boxed(v) => !matches!(v, Value::Ref(_) | Value::Null | Value::Undefined),
                Node::Regex(pattern, flags) => {
                    crate::regexp::Pattern::new(pattern.clone(), flags.clone()).is_ok()
                }
                Node::DomError(detail) => detail.limits.is_none_or(|(a, b)| {
                    detail.name == "QuotaExceededError"
                        && detail.code == 22
                        && [a, b]
                            .into_iter()
                            .flatten()
                            .all(|n| n.is_finite() && n >= 0.)
                }),
                Node::Image(w, h, index) => {
                    let pixels = u64::from(*w) * u64::from(*h);
                    *w > 0
                        && *h > 0
                        && pixels <= crate::web_apis::bitmap::MAX_PIXELS
                        && matches!(result.objects.get(*index),Some(Node::Typed(i,TypedKind::Uint8Clamped,off,n))
                        if result.buffers.get(*i).is_some_and(|(data,_)|
                            n.or_else(|| data.len().checked_sub(*off)) == Some(pixels as usize*4)))
                }
                Node::FileList(files) => {
                    size = size.saturating_add(files.len().saturating_mul(56));
                    files
                        .iter()
                        .all(|i| matches!(result.objects.get(*i), Some(Node::File(_, _, Some(_)))))
                }
                Node::DomQuad(p1, p2, p3, p4) => {
                    let pts = [*p1, *p2, *p3, *p4];
                    pts.iter().enumerate().all(|(k, i)| {
                        !pts[..k].contains(i)
                            && matches!(
                                result.objects.get(*i),
                                Some(Node::Geometry(g)) if g.is_writable_point()
                            )
                    })
                }
                Node::CryptoKey(k) => {
                    size = size.saturating_add(k.material.len());
                    k.to_key().is_some()
                }
                Node::WasmMemory(..) | Node::WasmModule(..) | Node::TransferredPort(..) => false,
                Node::Geometry(_)
                | Node::File(..)
                | Node::Date(_)
                | Node::Error(..) => true,
            };
            if !ok || size > limit.saturating_mul(3) {
                return Err(ipc::invalid());
            }
        }
        result.size = size;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_graphs_cannot_index_the_heap_or_overallocate() {
        for n in [
            Node::Array(usize::MAX, vec![]),
            Node::Boxed(Value::Ref(0)),
            Node::Bytes(1),
            Node::Typed(0, TypedKind::Uint16, 1, Some(2)),
            Node::View(0, 1, Some(usize::MAX)),
            Node::Record(vec![("x".into(), Value::Ref(1))]),
            Node::DomQuad(0, 0, 0, 0),
            Node::DomQuad(1, 2, 3, 4),
        ] {
            let a = Snapshot {
                root: Value::Ref(0),
                objects: vec![n],
                shared: Default::default(),
                modules: Default::default(),
                buffers: vec![(vec![1; 4], (None, false))],
                size: 0,
            };
            let bytes = a.to_packet().unwrap();
            assert!(Snapshot::from_packet(&bytes, 4096).is_err());
        }
    }

    #[test]
    fn dom_quad_wire_roundtrip_and_validation() {
        let mut rt = crate::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html>"),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        let quad = rt
            .eval_script("new DOMQuad({x:1,y:2,z:3,w:4},{x:5,y:6},{x:7,y:8},{x:9,y:10})")
            .unwrap();
        let snap = Snapshot::capture(&mut rt, &quad, 65536).unwrap();
        let packet = snap.to_packet().unwrap();
        let decoded = Snapshot::from_packet(&packet, 65536).unwrap();
        let restored = decoded.restore(&mut rt);
        rt.set_global("__restored_quad", restored);
        let check = rt
            .eval_script(
                "__restored_quad instanceof DOMQuad \
                 && JSON.stringify(__restored_quad.p1) === '{\"x\":1,\"y\":2,\"z\":3,\"w\":4}' \
                 && __restored_quad.p4.x === 9 && __restored_quad.p4.y === 10",
            )
            .unwrap();
        assert!(check.to_bool());

        // Read-only DOMPointReadOnly or aliased corners in a forged packet must be rejected.
        let ro_pt = rt.eval_script("new DOMPointReadOnly(1, 2)").unwrap();
        let ro_snap = Snapshot::capture(&mut rt, &ro_pt, 65536).unwrap();
        let Node::Geometry(ro_geom) = ro_snap.objects.into_iter().next().unwrap() else {
            unreachable!();
        };
        let forged = Snapshot {
            root: Value::Ref(0),
            objects: vec![
                Node::DomQuad(1, 2, 3, 4),
                Node::Geometry(ro_geom.clone()),
                Node::Geometry(ro_geom.clone()),
                Node::Geometry(ro_geom.clone()),
                Node::Geometry(ro_geom),
            ],
            shared: Default::default(),
            modules: Default::default(),
            buffers: vec![],
            size: 0,
        };
        let bytes = forged.to_packet().unwrap();
        assert!(Snapshot::from_packet(&bytes, 65536).is_err());
    }

    #[test]
    fn forged_crypto_key_packets_are_rejected() {
        use crate::webcrypto::SerializedCryptoKey;
        for bad in [
            // Invalid AES key length (15 bytes for 128-bit AES-GCM).
            SerializedCryptoKey {
                key_type: 0,
                extractable: true,
                usages: 1,
                alg_kind: 7,
                alg_param: 128,
                material: vec![1; 15],
            },
            // Extractable PBKDF2 key is illegal.
            SerializedCryptoKey {
                key_type: 0,
                extractable: true,
                usages: 1 << 5,
                alg_kind: 9,
                alg_param: 0,
                material: vec![1; 16],
            },
            // Off-curve P-256 public key.
            SerializedCryptoKey {
                key_type: 1,
                extractable: true,
                usages: 1 << 3,
                alg_kind: 11,
                alg_param: 0,
                material: {
                    let mut v = vec![0u8; 65];
                    v[0] = 4;
                    v
                },
            },
            // Zero P-256 private scalar.
            SerializedCryptoKey {
                key_type: 2,
                extractable: false,
                usages: 1 << 2,
                alg_kind: 11,
                alg_param: 0,
                material: vec![0; 32],
            },
            // Non-byte-aligned HMAC key with unmasked trailing low bits.
            SerializedCryptoKey {
                key_type: 0,
                extractable: true,
                usages: 1 << 2,
                alg_kind: 2,
                alg_param: 1,
                material: vec![0xff],
            },
        ] {
            let forged = Snapshot {
                root: Value::Ref(0),
                objects: vec![Node::CryptoKey(bad)],
                shared: Default::default(),
                modules: Default::default(),
                buffers: vec![],
                size: 0,
            };
            let bytes = forged.to_packet().unwrap();
            assert!(Snapshot::from_packet(&bytes, 65536).is_err());
        }
    }
}
