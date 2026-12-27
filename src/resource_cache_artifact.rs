//! Transport type and codec dispatcher for the host-side (L2) processed
//! resource cache (T-030). The host stores immutable blobs keyed by
//! `(scope, kind, CacheKind, url, variant)` in `resource_cache_host`; this
//! module defines what a blob means for the artifact kinds that carry
//! serialized live objects: decoded images and decoded fonts.
//!
//! - [`ArtifactKind::Image`] blobs are the `ferrum_image::wire` format:
//!   header + raw RGBA mip-pyramid levels (see `crates/ferrum_image/src/wire.rs`).
//! - [`ArtifactKind::Font`] blobs are raw unpacked sfnt bytes, the exact
//!   buffer [`TrueTypeFont::from_sfnt_data`] accepts, so a cache hit skips
//!   WOFF/WOFF2 decompression and table parsing.
//!
//! [`ArtifactBlob`] implements [`Wire`] so it can be embedded in a packet
//! (for example `HttpResponse.processed` in a later T-030 phase) without
//! additional framing. The wire shape is one kind tag byte followed by a
//! length-prefixed blob; the decoder rejects unknown tags and blobs above
//! [`MAX_ARTIFACT_BYTES`].
//!
//! Size bound: artifacts share the existing packet budget
//! (`ferrum_platform::ipc::MAX_PACKET`, 72 MiB). [`MAX_ARTIFACT_BYTES`] keeps
//! a 4 MiB margin for the packet header, URL, response headers and envelope,
//! so a blob never pushes its carrying packet over the packet limit. The
//! per-kind codecs enforce tighter limits of their own (24 MiB for images;
//! the font readers cap input at 12-24 MiB).

use crate::resource_cache::CacheKind;
use ferrum_image::{ImageResource, ImageWireError};
use ferrum_platform::ipc::{self, Decoder, Encoder, Result as IpcResult, Wire};
use ferrum_render::{TtfError, TrueTypeFont};
use std::sync::Arc;

/// Largest serialized artifact blob allowed in an L2 entry or packet, bytes.
/// [`ferrum_platform::ipc::MAX_PACKET`] (72 MiB) with a 4 MiB margin for the
/// packet header, URL, headers and envelope that travel in the same message.
pub const MAX_ARTIFACT_BYTES: usize = ipc::MAX_PACKET - 4 * 1024 * 1024;

const _: () = assert!(MAX_ARTIFACT_BYTES < ipc::MAX_PACKET);

/// Resource kinds whose processed form can be serialized into an L2 artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtifactKind {
    Image,
    Font,
}

impl ArtifactKind {
    /// Stable wire tag for the kind (`1` image, `2` font).
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Image => 1,
            Self::Font => 2,
        }
    }

    /// Maps an L1/L2 [`CacheKind`] to its artifact kind, or `None` for kinds
    /// without a codec here (styles, scripts, inline scripts).
    pub fn from_kind(kind: CacheKind) -> Option<Self> {
        match kind {
            CacheKind::Image => Some(Self::Image),
            CacheKind::Font => Some(Self::Font),
            CacheKind::Style | CacheKind::Script | CacheKind::InlineScript => None,
        }
    }
}

impl From<ArtifactKind> for u8 {
    fn from(kind: ArtifactKind) -> Self {
        kind.as_u8()
    }
}

impl TryFrom<u8> for ArtifactKind {
    type Error = ArtifactError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Image),
            2 => Ok(Self::Font),
            other => Err(ArtifactError::UnsupportedKind(other)),
        }
    }
}

/// Serialized processed artifact carried in an L2 entry or over IPC.
/// `bytes` is shared (`Arc`) so a font blob can hand its buffer straight to
/// [`TrueTypeFont::from_sfnt_data`] without copying.
#[derive(Clone)]
pub struct ArtifactBlob {
    pub kind: ArtifactKind,
    pub bytes: Arc<[u8]>,
}

impl ArtifactBlob {
    /// Wraps raw encoded bytes after checking the artifact size bound.
    pub fn new(kind: ArtifactKind, bytes: Arc<[u8]>) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_ARTIFACT_BYTES {
            return None;
        }
        Some(Self { kind, bytes })
    }
}

impl Wire for ArtifactBlob {
    fn write(&self, out: &mut Encoder) -> IpcResult<()> {
        if self.bytes.is_empty() || self.bytes.len() > MAX_ARTIFACT_BYTES {
            return Err(ipc::invalid());
        }
        out.put(&[self.kind.as_u8()])?;
        out.blob(&self.bytes[..])
    }

    fn read(input: &mut Decoder<'_>) -> IpcResult<Self> {
        let tag = input.read::<u8>()?;
        let kind = ArtifactKind::try_from(tag).map_err(|_| ipc::invalid())?;
        let bytes = input.blob(MAX_ARTIFACT_BYTES)?;
        if bytes.is_empty() {
            return Err(ipc::invalid());
        }
        Ok(Self {
            kind,
            bytes: Arc::from(bytes),
        })
    }
}

/// Reason an artifact blob could not be encoded or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactError {
    /// Image wire format validation failed.
    Image(ImageWireError),
    /// Font sfnt validation failed.
    Font(TtfError),
    /// The artifact kind is not known by the wire tag.
    UnsupportedKind(u8),
    /// The artifact exceeds [`MAX_ARTIFACT_BYTES`].
    TooLarge(usize),
    /// The blob is empty or cannot be represented.
    Empty,
    /// The blob bytes do not belong to the requested [`CacheKind`].
    KindMismatch,
}

impl std::fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Image(err) => write!(f, "image artifact error: {err}"),
            Self::Font(err) => write!(f, "font artifact error: {err}"),
            Self::UnsupportedKind(tag) => write!(f, "unsupported artifact kind tag {tag}"),
            Self::TooLarge(len) => write!(f, "artifact of {len} bytes exceeds the size limit"),
            Self::Empty => f.write_str("empty artifact blob"),
            Self::KindMismatch => f.write_str("artifact kind does not match the cache kind"),
        }
    }
}

impl std::error::Error for ArtifactError {}

impl From<ImageWireError> for ArtifactError {
    fn from(err: ImageWireError) -> Self {
        Self::Image(err)
    }
}

impl From<TtfError> for ArtifactError {
    fn from(err: TtfError) -> Self {
        Self::Font(err)
    }
}

/// Decoded live object produced from an [`ArtifactBlob`].
pub enum DecodedArtifact {
    Image(ImageResource),
    Font(TrueTypeFont),
}

impl DecodedArtifact {
    /// Encodes the live object back into an artifact blob.
    pub fn encode(&self) -> Result<ArtifactBlob, ArtifactError> {
        match self {
            Self::Image(image) => encode_image_artifact(image),
            Self::Font(font) => encode_font_artifact(font),
        }
    }
}

/// Wraps already-encoded artifact bytes, enforcing the artifact size bound.
/// `encode_image_artifact` / `encode_font_artifact` are the typed entry points
/// that run the codecs first.
pub fn encode_artifact(kind: ArtifactKind, bytes: Vec<u8>) -> Result<ArtifactBlob, ArtifactError> {
    if bytes.is_empty() {
        return Err(ArtifactError::Empty);
    }
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge(bytes.len()));
    }
    Ok(ArtifactBlob {
        kind,
        bytes: Arc::from(bytes),
    })
}

/// Encodes a static decoded image (base pixels + materialized mip levels) into
/// an image artifact. Animated, tainted, oversized or oversized-holder images
/// return the corresponding [`ImageWireError`].
pub fn encode_image_artifact(image: &ImageResource) -> Result<ArtifactBlob, ArtifactError> {
    let bytes = ferrum_image::wire::encode_image(image)?;
    encode_artifact(ArtifactKind::Image, bytes)
}

/// Builds a font artifact from the font's unpacked sfnt buffer. The blob
/// shares the font's `Arc<[u8]>` allocation (no copy of the font data).
pub fn encode_font_artifact(font: &TrueTypeFont) -> Result<ArtifactBlob, ArtifactError> {
    let bytes = font.sfnt_arc();
    let len = bytes.len();
    if len == 0 {
        return Err(ArtifactError::Empty);
    }
    if len > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge(len));
    }
    Ok(ArtifactBlob {
        kind: ArtifactKind::Font,
        bytes,
    })
}

/// Decodes an L2 blob back into its live object using the blob's kind.
pub fn decode_artifact(blob: &ArtifactBlob) -> Result<DecodedArtifact, ArtifactError> {
    if blob.bytes.is_empty() {
        return Err(ArtifactError::Empty);
    }
    if blob.bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge(blob.bytes.len()));
    }
    match blob.kind {
        ArtifactKind::Image => {
            let image = ferrum_image::wire::decode_image(&blob.bytes[..])?;
            Ok(DecodedArtifact::Image(image))
        }
        ArtifactKind::Font => {
            // Pass the shared buffer directly: from_sfnt_data keeps the same
            // allocation instead of copying the font bytes.
            let font = TrueTypeFont::from_sfnt_data(Arc::clone(&blob.bytes))?;
            Ok(DecodedArtifact::Font(font))
        }
    }
}

/// Decodes an L2 blob under the cache kind it was looked up with. A kind
/// mapping without a codec (`Style`, `Script`, `InlineScript`) is rejected
/// before any decoding work; a blob whose own kind does not match the lookup
/// kind is rejected as [`ArtifactError::KindMismatch`].
pub fn decode_artifact_for_kind(
    kind: CacheKind,
    blob: &ArtifactBlob,
) -> Result<DecodedArtifact, ArtifactError> {
    let expected = ArtifactKind::from_kind(kind).ok_or(ArtifactError::KindMismatch)?;
    if blob.kind != expected {
        return Err(ArtifactError::KindMismatch);
    }
    decode_artifact(blob)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_image::RgbaImage;

    /// Builds a minimal valid sfnt font with two glyphs: glyph 0 (notdef) and
    /// glyph 1 ('A' -> gid 1, advance 500, empty outline). Only the tables
    /// required by `TrueTypeFont` are present.
    fn minimal_sfnt() -> Arc<[u8]> {
        fn words(values: &[u16]) -> Vec<u8> {
            values.iter().flat_map(|n| n.to_be_bytes()).collect()
        }
        let mut head = vec![0u8; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
        let mut hhea = vec![0u8; 36];
        hhea[4..8].copy_from_slice(&words(&[800, (-200i16) as u16]));
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes()); // numberOfHMetrics
        let maxp = words(&[1, 0, 2]); // version 1.0, numGlyphs = 2
        // One hMetric (advance 500, lsb 0) + one trailing lsb for glyph 1.
        let mut hmtx = Vec::new();
        hmtx.extend_from_slice(&500u16.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes()); // version
        cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
        cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID: Windows
        cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID: Unicode BMP
        cmap.extend_from_slice(&12u32.to_be_bytes()); // subtable offset
        cmap.extend_from_slice(&4u16.to_be_bytes()); // format 4
        cmap.extend_from_slice(&32u16.to_be_bytes()); // subtable length
        cmap.extend_from_slice(&0u16.to_be_bytes()); // language
        cmap.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 (2 segments)
        cmap.extend_from_slice(&4u16.to_be_bytes()); // searchRange
        cmap.extend_from_slice(&1u16.to_be_bytes()); // entrySelector
        cmap.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
        cmap.extend_from_slice(&words(&[0x0041, 0xFFFF])); // endCode
        cmap.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
        cmap.extend_from_slice(&words(&[0x0041, 0xFFFF])); // startCode
        cmap.extend_from_slice(&words(&[0xFFC0, 1])); // idDelta ('A' -> gid 1)
        cmap.extend_from_slice(&words(&[0, 0])); // idRangeOffset
        let loca = words(&[0, 0, 5]); // short offsets: glyph 1 spans bytes 0..10
        let glyf = vec![0u8; 10];
        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
        ];
        let count = tables.len();
        let mut data = vec![0u8; 12 + 16 * count];
        data[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        data[4..6].copy_from_slice(&(count as u16).to_be_bytes());
        for (i, (tag, table)) in tables.iter().enumerate() {
            let at = 12 + 16 * i;
            let offset = data.len();
            data[at..at + 4].copy_from_slice(*tag);
            data[at + 8..at + 12].copy_from_slice(&(offset as u32).to_be_bytes());
            data[at + 12..at + 16].copy_from_slice(&(table.len() as u32).to_be_bytes());
            data.extend_from_slice(table);
            while data.len() % 4 != 0 {
                data.push(0);
            }
        }
        Arc::from(data)
    }

    #[test]
    fn artifact_kind_mapping_and_wire_tags() {
        assert_eq!(ArtifactKind::from_kind(CacheKind::Image), Some(ArtifactKind::Image));
        assert_eq!(ArtifactKind::from_kind(CacheKind::Font), Some(ArtifactKind::Font));
        assert_eq!(ArtifactKind::from_kind(CacheKind::Style), None);
        assert_eq!(ArtifactKind::from_kind(CacheKind::Script), None);
        assert_eq!(ArtifactKind::from_kind(CacheKind::InlineScript), None);
        assert_eq!(u8::from(ArtifactKind::Image), 1);
        assert_eq!(u8::from(ArtifactKind::Font), 2);
        assert_eq!(ArtifactKind::Image.as_u8(), 1);
        assert_eq!(ArtifactKind::Font.as_u8(), 2);
        assert_eq!(ArtifactKind::try_from(1), Ok(ArtifactKind::Image));
        assert_eq!(ArtifactKind::try_from(2), Ok(ArtifactKind::Font));
        assert_eq!(
            ArtifactKind::try_from(9).err(),
            Some(ArtifactError::UnsupportedKind(9))
        );
        assert_eq!(MAX_ARTIFACT_BYTES, ipc::MAX_PACKET - 4 * 1024 * 1024);
    }

    #[test]
    fn artifact_blob_wire_roundtrip() {
        let mut pixels = RgbaImage::new(2, 2);
        pixels.set_pixel(0, 0, [10, 20, 30, 255]);
        pixels.set_pixel(1, 1, [200, 100, 50, 128]);
        let image = ImageResource::from(pixels);
        let blob = encode_image_artifact(&image).unwrap();
        let encoded = blob.encode().unwrap();
        let decoded = ArtifactBlob::decode(&encoded).unwrap();
        assert_eq!(decoded.kind, ArtifactKind::Image);
        assert_eq!(&decoded.bytes[..], &blob.bytes[..]);

        // A font-tagged payload round-trips through Wire byte for byte.
        let source: Arc<[u8]> = Arc::from(&b"sfnt payload bytes"[..]);
        let font_blob = ArtifactBlob::new(ArtifactKind::Font, Arc::clone(&source)).unwrap();
        let wire = font_blob.encode().unwrap();
        let back = ArtifactBlob::decode(&wire).unwrap();
        assert_eq!(back.kind, ArtifactKind::Font);
        assert_eq!(&back.bytes[..], &source[..]);
        // Constructors refuse empty payloads, and the packet envelope leaves
        // headroom for a blob at the artifact bound.
        assert!(ArtifactBlob::new(ArtifactKind::Image, Arc::from(&[0u8; 0][..])).is_none());
        assert!(MAX_ARTIFACT_BYTES + 17 <= ipc::MAX_PACKET);
    }

    #[test]
    fn artifact_kind_roundtrip_through_decoded_artifact() {
        let mut pixels = RgbaImage::new(1, 1);
        pixels.set_pixel(0, 0, [1, 2, 3, 4]);
        let blob = encode_image_artifact(&ImageResource::from(pixels)).unwrap();
        let decoded = decode_artifact_for_kind(CacheKind::Image, &blob).unwrap();
        let reencoded = decoded.encode().unwrap();
        assert_eq!(reencoded.kind, ArtifactKind::Image);
        assert_eq!(&reencoded.bytes[..], &blob.bytes[..]);
        // A font lookup of an image blob is rejected instead of decoded.
        assert_eq!(
            decode_artifact_for_kind(CacheKind::Font, &blob).err(),
            Some(ArtifactError::KindMismatch)
        );
        assert_eq!(
            decode_artifact_for_kind(CacheKind::Style, &blob).err(),
            Some(ArtifactError::KindMismatch)
        );
    }

    #[test]
    fn image_artifact_roundtrip_decodes_same_pixels() {
        let mut pixels = RgbaImage::new(3, 2);
        for (i, px) in pixels.data.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[i as u8 * 10, 7, 9, 255]);
        }
        let source = ImageResource::from(pixels.clone());
        let blob = encode_image_artifact(&source).unwrap();
        let decoded = decode_artifact(&blob).unwrap();
        let DecodedArtifact::Image(restored) = decoded else {
            panic!("image artifact must decode to an image");
        };
        assert_eq!((restored.width, restored.height), (pixels.width, pixels.height));
        assert_eq!(restored.data, pixels.data);
        assert!(!restored.is_animated());
    }

    #[test]
    fn font_artifact_roundtrip_reuses_shared_sfnt_allocation() {
        let sfnt = minimal_sfnt();
        let font = TrueTypeFont::from_sfnt_data(Arc::clone(&sfnt)).unwrap();
        assert_eq!(font.glyph_index('A'), 1);
        let blob = encode_font_artifact(&font).unwrap();
        assert_eq!(blob.kind, ArtifactKind::Font);
        assert!(Arc::ptr_eq(&blob.bytes, &font.sfnt_arc()));
        let decoded = decode_artifact(&blob).unwrap();
        let DecodedArtifact::Font(restored) = decoded else {
            panic!("font artifact must decode to a font");
        };
        assert_eq!(restored.glyph_index('A'), 1);
        assert_eq!(restored.glyph_index('B'), 0);
        assert_eq!(restored.sfnt_data(), font.sfnt_data());
        assert_eq!(restored.glyph_h_metrics(0), font.glyph_h_metrics(0));
        // The decoded font shares the artifact blob's buffer, not a copy.
        assert!(Arc::ptr_eq(&restored.sfnt_arc(), &blob.bytes));
    }

    #[test]
    fn malformed_artifact_blobs_are_rejected() {
        // Empty bytes are rejected by encode_artifact, decode_artifact and Wire.
        assert_eq!(
            encode_artifact(ArtifactKind::Image, Vec::new()).err(),
            Some(ArtifactError::Empty)
        );
        let empty_blob = ArtifactBlob {
            kind: ArtifactKind::Image,
            bytes: Arc::from(&[0u8; 0][..]),
        };
        assert_eq!(decode_artifact(&empty_blob).err(), Some(ArtifactError::Empty));
        assert!(empty_blob.encode().is_err());

        // Unknown kind tag in the wire stream.
        let mut bad = vec![9u8];
        bad.extend_from_slice(&1u32.to_le_bytes());
        bad.push(0);
        assert!(ArtifactBlob::decode(&bad).is_err());
        // Declared blob length above MAX_ARTIFACT_BYTES is rejected before reading.
        let mut oversized = vec![ArtifactKind::Image.as_u8()];
        oversized.extend_from_slice(&((MAX_ARTIFACT_BYTES + 1) as u32).to_le_bytes());
        assert!(ArtifactBlob::decode(&oversized).is_err());
        // Trailing bytes after a valid blob.
        let valid = ArtifactBlob::new(ArtifactKind::Font, Arc::from(&b"abc"[..]))
            .unwrap()
            .encode()
            .unwrap();
        let mut trailing = valid.clone();
        trailing.push(0);
        assert!(ArtifactBlob::decode(&trailing).is_err());

        // Kind-specific decode errors are surfaced as ArtifactError.
        let junk = ArtifactBlob::new(ArtifactKind::Image, Arc::from(&b"not an image"[..])).unwrap();
        assert!(matches!(decode_artifact(&junk), Err(ArtifactError::Image(_))));
        let junk_font = ArtifactBlob::new(ArtifactKind::Font, Arc::from(&b"not a font"[..])).unwrap();
        assert!(matches!(decode_artifact(&junk_font), Err(ArtifactError::Font(_))));
        // A WOFF container is not an unpacked sfnt artifact.
        let woff = ArtifactBlob::new(ArtifactKind::Font, Arc::from(&b"wOF2..."[..])).unwrap();
        assert!(matches!(decode_artifact(&woff), Err(ArtifactError::Font(_))));
    }
}
