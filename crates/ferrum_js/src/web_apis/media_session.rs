//! W3C Media Capabilities (`navigator.mediaCapabilities.decodingInfo`) and
//! W3C Media Session (`navigator.mediaSession`, `MediaMetadata`).
use super::{idl, native_getter_enum, navigator_realm, resolved};
use crate::value::{JsVal, ObjId, ObjectKind, PromiseState};
use crate::vm::JsRuntime;
use std::collections::{HashMap, HashSet};

pub(crate) struct MediaMetadataData {
    title: String,
    artist: String,
    album: String,
    artwork: ObjId,
}

#[derive(Default)]
struct MediaSessionData {
    metadata: Option<ObjId>,
    playback_state: &'static str,
    action_handlers: HashMap<&'static str, ObjId>,
    position_state: Option<(f64, f64, f64)>,
}

impl MediaSessionData {
    fn playback_state(&self) -> &'static str {
        if self.playback_state.is_empty() {
            "none"
        } else {
            self.playback_state
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    sessions: HashMap<ObjId, MediaSessionData>,
    capabilities: HashSet<ObjId>,
    metadata_entries: HashMap<ObjId, MediaMetadataData>,
}

impl State {
    pub(crate) fn trace(&self, _mark: impl FnMut(ObjId)) {}

    pub(crate) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.metadata_entries
            .keys()
            .copied()
            .chain(self.sessions.keys().copied())
    }

    pub(crate) fn edges(&self, id: ObjId) -> Vec<ObjId> {
        let mut out = Vec::new();
        if let Some(m) = self.metadata_entries.get(&id) {
            out.push(m.artwork);
        }
        if let Some(s) = self.sessions.get(&id) {
            if let Some(meta) = s.metadata {
                out.push(meta);
            }
            out.extend(s.action_handlers.values().copied());
        }
        out
    }

    pub(crate) fn sweep(&mut self, marked: &[bool]) {
        let is_live = |id: &ObjId| marked.get(id.0) == Some(&true);
        self.metadata_entries.retain(|id, _| is_live(id));
        self.sessions.retain(|id, _| is_live(id));
        self.capabilities.retain(is_live);
    }
}

fn rejected(rt: &mut JsRuntime, err: JsVal) -> JsVal {
    JsVal::Object(rt.create_promise(PromiseState::Rejected(err)))
}

fn is_mime_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn validate_media_mime(raw: &str, expected_type: &str) -> bool {
    if raw.is_empty() || raw.len() > 1024 || !raw.is_ascii() {
        return false;
    }
    let mut parts = raw.split(';');
    let Some(essence) = parts.next().map(str::trim) else {
        return false;
    };
    let Some((ty, sub)) = essence.split_once('/') else {
        return false;
    };
    if ty.is_empty()
        || sub.is_empty()
        || !ty.bytes().all(is_mime_token_byte)
        || !sub.bytes().all(is_mime_token_byte)
        || !(ty.eq_ignore_ascii_case(expected_type) || ty.eq_ignore_ascii_case("application"))
    {
        return false;
    }
    let mut seen_codecs = false;
    for param in parts {
        let param = param.trim();
        if param.is_empty() {
            continue;
        }
        let Some((name, value)) = param.split_once('=') else {
            return false;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() || !name.bytes().all(is_mime_token_byte) || value.is_empty() {
            return false;
        }
        let unquoted = if let Some(rest) = value.strip_prefix('"') {
            let Some(inner) = rest.strip_suffix('"') else {
                return false;
            };
            if inner.contains('"') {
                return false;
            }
            inner
        } else {
            if value.bytes().any(|b| b.is_ascii_whitespace() || b == b'"') {
                return false;
            }
            value
        };
        if name.eq_ignore_ascii_case("codecs") {
            if seen_codecs {
                return false;
            }
            seen_codecs = true;
            let codecs = unquoted.trim();
            // W3C Media Capabilities: each video/audio configuration describes a single codec.
            if codecs.is_empty() || codecs.contains(',') {
                return false;
            }
        }
    }
    true
}

fn validate_positive_u32_field(rt: &mut JsRuntime, obj: &JsVal, key: &str) -> Result<u32, JsVal> {
    let val = rt.get_prop(obj, key)?;
    if matches!(val, JsVal::Undefined) {
        return Err(rt.throw_str(format!("TypeError: Missing required member '{key}'")));
    }
    let n = rt.number_checked(&val)?;
    if !n.is_finite() || n < 1.0 || n > u32::MAX as f64 {
        return Err(rt.throw_str(format!("TypeError: Invalid '{key}' value")));
    }
    Ok(n.trunc() as u32)
}

fn validate_positive_u64_field(rt: &mut JsRuntime, obj: &JsVal, key: &str) -> Result<u64, JsVal> {
    let val = rt.get_prop(obj, key)?;
    if matches!(val, JsVal::Undefined) {
        return Err(rt.throw_str(format!("TypeError: Missing required member '{key}'")));
    }
    let n = rt.number_checked(&val)?;
    if !n.is_finite() || n < 1.0 || n > (u64::MAX as f64) {
        return Err(rt.throw_str(format!("TypeError: Invalid '{key}' value")));
    }
    Ok(n.trunc() as u64)
}

fn validate_positive_f64_field(rt: &mut JsRuntime, obj: &JsVal, key: &str) -> Result<f64, JsVal> {
    let val = rt.get_prop(obj, key)?;
    if matches!(val, JsVal::Undefined) {
        return Err(rt.throw_str(format!("TypeError: Missing required member '{key}'")));
    }
    let n = rt.number_checked(&val)?;
    if !n.is_finite() || n <= 0.0 {
        return Err(rt.throw_str(format!("TypeError: Invalid '{key}' value")));
    }
    Ok(n)
}

fn is_supported_channels(raw: &str) -> bool {
    if raw.is_empty() || !raw.is_ascii() {
        return false;
    }
    let mut parts = raw.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(primary) = first.parse::<u32>() else {
        return false;
    };
    if primary == 0 {
        return false;
    }
    parts.all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
}

fn mc_brand(rt: &JsRuntime, this: &JsVal) -> bool {
    matches!(this, JsVal::Object(id) if rt.media_session.capabilities.contains(id))
}

fn decoding_info_inner(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    if !mc_brand(rt, this) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    let Some(cfg @ JsVal::Object(_)) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'decodingInfo' on 'MediaCapabilities': 1 argument required and must be an object.",
        ));
    };

    let ty_val = rt.get_prop(cfg, "type")?;
    if matches!(ty_val, JsVal::Undefined) {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'decodingInfo' on 'MediaCapabilities': Missing required member 'type'.",
        ));
    }
    let ty = rt.checked_text(&ty_val)?;
    let is_mse = match &*ty {
        "file" => false,
        "media-source" => true,
        _ => {
            return Err(rt.throw_str(format!(
                "TypeError: Failed to execute 'decodingInfo' on 'MediaCapabilities': Invalid MediaDecodingType '{ty}'."
            )));
        }
    };

    let video_val = rt.get_prop(cfg, "video")?;
    let video = match video_val {
        JsVal::Undefined => None,
        JsVal::Object(_) => Some(video_val),
        _ => {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'decodingInfo' on 'MediaCapabilities': 'video' must be an object.",
            ));
        }
    };
    let audio_val = rt.get_prop(cfg, "audio")?;
    let audio = match audio_val {
        JsVal::Undefined => None,
        JsVal::Object(_) => Some(audio_val),
        _ => {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'decodingInfo' on 'MediaCapabilities': 'audio' must be an object.",
            ));
        }
    };
    if video.is_none() && audio.is_none() {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'decodingInfo' on 'MediaCapabilities': At least one of 'video' or 'audio' must be provided.",
        ));
    }

    let mut supported = true;

    if let Some(ref v) = video {
        let ct_val = rt.get_prop(v, "contentType")?;
        if matches!(ct_val, JsVal::Undefined) {
            return Err(rt.throw_str("TypeError: Missing required member 'contentType'"));
        }
        let ct = rt.checked_text(&ct_val)?;
        if !validate_media_mime(&ct, "video") {
            return Err(rt.throw_str("TypeError: Invalid video 'contentType'"));
        }
        let _w = validate_positive_u32_field(rt, v, "width")?;
        let _h = validate_positive_u32_field(rt, v, "height")?;
        let _bitrate = validate_positive_u64_field(rt, v, "bitrate")?;
        let _fps = validate_positive_f64_field(rt, v, "framerate")?;

        let gamut = rt.get_prop(v, "colorGamut")?;
        if !matches!(gamut, JsVal::Undefined) {
            let g = rt.checked_text(&gamut)?;
            if !matches!(&*g, "srgb" | "p3" | "rec2020") {
                return Err(rt.throw_str("TypeError: Invalid 'colorGamut'"));
            }
        }
        let tf = rt.get_prop(v, "transferFunction")?;
        if !matches!(tf, JsVal::Undefined) {
            let t = rt.checked_text(&tf)?;
            match &*t {
                "srgb" => {}
                "pq" | "hlg" => supported = false,
                _ => return Err(rt.throw_str("TypeError: Invalid 'transferFunction'")),
            }
        }
        let hdr = rt.get_prop(v, "hdrMetadataType")?;
        if !matches!(hdr, JsVal::Undefined) {
            let h = rt.checked_text(&hdr)?;
            if !matches!(&*h, "smpteSt2086" | "smpteSt2094-10" | "smpteSt2094-40") {
                return Err(rt.throw_str("TypeError: Invalid 'hdrMetadataType'"));
            }
            supported = false;
        }
        let mode = rt.get_prop(v, "scalabilityMode")?;
        if !matches!(mode, JsVal::Undefined) {
            let _ = rt.checked_text(&mode)?;
        }

        let media_ok = ferrum_media::MediaType::parse(&ct)
            .is_some_and(|kind| kind.video && if is_mse { kind.mse_enabled() } else { kind.supported() });
        supported &= media_ok;
    }

    if let Some(ref a) = audio {
        let ct_val = rt.get_prop(a, "contentType")?;
        if matches!(ct_val, JsVal::Undefined) {
            return Err(rt.throw_str("TypeError: Missing required member 'contentType'"));
        }
        let ct = rt.checked_text(&ct_val)?;
        if !validate_media_mime(&ct, "audio") {
            return Err(rt.throw_str("TypeError: Invalid audio 'contentType'"));
        }
        let channels = rt.get_prop(a, "channels")?;
        let layout = if !matches!(channels, JsVal::Undefined) {
            let ch = rt.checked_text(&channels)?;
            if !is_supported_channels(&ch) {
                supported = false;
            }
            Some(ch)
        } else {
            None
        };
        let bitrate = rt.get_prop(a, "bitrate")?;
        if !matches!(bitrate, JsVal::Undefined) {
            let n = rt.number_checked(&bitrate)?;
            if !n.is_finite() || n < 1.0 || n > (u64::MAX as f64) {
                return Err(rt.throw_str("TypeError: Invalid audio 'bitrate'"));
            }
        }
        let samplerate = rt.get_prop(a, "samplerate")?;
        let rate = if !matches!(samplerate, JsVal::Undefined) {
            let n = rt.number_checked(&samplerate)?;
            if !n.is_finite() || n < 1.0 || n > (u32::MAX as f64) {
                return Err(rt.throw_str("TypeError: Invalid audio 'samplerate'"));
            }
            Some(n as u32)
        } else {
            None
        };
        let spatial = rt.get_prop(a, "spatialRendering")?;
        if !matches!(spatial, JsVal::Undefined) && spatial.to_bool() {
            supported = false;
        }

        let media_ok = ferrum_media::MediaType::parse(&ct).is_some_and(|kind| {
            !kind.video && kind.accepts_audio_config(layout.as_deref(), rate)
                && if is_mse { kind.mse_enabled() } else { kind.supported() }
        });
        supported &= media_ok;
    }

    let ks_val = rt.get_prop(cfg, "keySystemConfiguration")?;
    if !matches!(ks_val, JsVal::Undefined) {
        if !matches!(ks_val, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: 'keySystemConfiguration' must be an object"));
        }
        let ks_name = rt.get_prop(&ks_val, "keySystem")?;
        if matches!(ks_name, JsVal::Undefined) {
            return Err(rt.throw_str("TypeError: Missing required member 'keySystem'"));
        }
        let ks_str = rt.checked_text(&ks_name)?;
        if ks_str.is_empty() {
            return Err(rt.throw_str("TypeError: Invalid empty 'keySystem'"));
        }
        for req_key in ["distinctiveIdentifier", "persistentState"] {
            let v = rt.get_prop(&ks_val, req_key)?;
            if !matches!(v, JsVal::Undefined) {
                let s = rt.checked_text(&v)?;
                if !matches!(&*s, "required" | "optional" | "not-allowed") {
                    return Err(rt.throw_str(format!("TypeError: Invalid '{req_key}'")));
                }
            }
        }
        let sessions = rt.get_prop(&ks_val, "sessionTypes")?;
        if !matches!(sessions, JsVal::Undefined) {
            if !matches!(sessions, JsVal::Object(_)) {
                return Err(rt.throw_str("TypeError: 'sessionTypes' must be a sequence"));
            }
            let _ = rt.collect_iterated_with(&sessions, |rt, item| {
                rt.checked_text(&item).map(|s| s.to_string())
            })?;
        }
        // Ferrum does not ship a proprietary DRM CDM.
        supported = false;
    }

    let out = rt.alloc_plain_obj();
    rt.set_prop_raw(out, "supported", JsVal::Bool(supported));
    rt.set_prop_raw(out, "smooth", JsVal::Bool(supported));
    rt.set_prop_raw(out, "powerEfficient", JsVal::Bool(supported));
    rt.set_prop_raw(out, "keySystemAccess", JsVal::Null);
    Ok(JsVal::Object(out))
}

pub(super) fn install_media_capabilities(rt: &mut JsRuntime, nav_proto: ObjId) {
    let (_, mc_proto) = crate::channels::interface(
        rt,
        "MediaCapabilities",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    let mc = rt.alloc_obj(Some(mc_proto), ObjectKind::Ordinary);
    rt.dom_interfaces.insert("@nav.mediaCapabilities", mc);
    rt.media_session.capabilities.insert(mc);
    rt.set_native_method(mc_proto, "decodingInfo", |rt, this, args| {
        match decoding_info_inner(rt, &this, args) {
            Ok(val) => Ok(resolved(rt, val)),
            Err(err) => Ok(rejected(rt, err)),
        }
    });
    rt.set_native_method(mc_proto, "encodingInfo", |rt, this, _| {
        if !mc_brand(rt, &this) {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(rejected(rt, err));
        }
        let o = rt.alloc_plain_obj();
        rt.set_prop_raw(o, "supported", JsVal::Bool(false));
        rt.set_prop_raw(o, "smooth", JsVal::Bool(false));
        rt.set_prop_raw(o, "powerEfficient", JsVal::Bool(false));
        Ok(resolved(rt, JsVal::Object(o)))
    });
    idl::finish(
        rt,
        "MediaCapabilities",
        None,
        0,
        "decodingInfo encodingInfo",
        "",
    );
    native_getter_enum(
        rt,
        nav_proto,
        "mediaCapabilities",
        "get mediaCapabilities",
        |rt, this, _| {
            let Some(recv_realm) = navigator_realm(rt, &this) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            match rt.dom_interface_in_realm(recv_realm, "@nav.mediaCapabilities") {
                Some(id) => Ok(JsVal::Object(id)),
                None => Err(rt.throw_str("TypeError: Illegal invocation")),
            }
        },
    );
}

fn freeze_array(rt: &mut JsRuntime, arr: ObjId) {
    let obj = &mut rt.heap[arr.0];
    obj.extensible = false;
    obj.sealed_elements = true;
    obj.frozen_elements = true;
    obj.length_readonly = true;
}

fn convert_artwork(rt: &mut JsRuntime, val: &JsVal) -> Result<ObjId, JsVal> {
    if !matches!(val, JsVal::Object(_)) {
        return Err(rt.throw_str(
            "TypeError: Failed to convert 'artwork': value is not an iterable object.",
        ));
    }
    let items = rt.collect_iterated(val)?;
    let mut converted = Vec::with_capacity(items.len());
    for item in items {
        if !matches!(item, JsVal::Object(_)) {
            return Err(rt.throw_str(
                "TypeError: Failed to convert MediaImage: item must be an object.",
            ));
        }
        let src_val = rt.get_prop(&item, "src")?;
        if matches!(src_val, JsVal::Undefined) {
            return Err(rt.throw_str(
                "TypeError: Failed to convert MediaImage: missing required member 'src'.",
            ));
        }
        let raw_src = rt.checked_text(&src_val)?;
        let resolved_src = ferrum_net::Url::parse_web(&raw_src, Some(&rt.document_base_url))
            .map_err(|_| rt.throw_str("TypeError: Invalid MediaImage 'src' URL"))?
            .to_string();
        let sizes_val = rt.get_prop(&item, "sizes")?;
        let sizes = if matches!(sizes_val, JsVal::Undefined) {
            String::new()
        } else {
            rt.checked_text(&sizes_val)?.to_string()
        };
        let type_val = rt.get_prop(&item, "type")?;
        let mime = if matches!(type_val, JsVal::Undefined) {
            String::new()
        } else {
            rt.checked_text(&type_val)?.to_string()
        };

        let entry = rt.alloc_plain_obj();
        rt.set_prop_raw(entry, "src", JsVal::str(resolved_src));
        rt.set_prop_raw(entry, "sizes", JsVal::str(sizes));
        rt.set_prop_raw(entry, "type", JsVal::str(mime));
        for k in ["src", "sizes", "type"] {
            if let Some(slot) = rt.heap[entry.0].props.get_mut(k) {
                slot.writable = false;
                slot.configurable = false;
            }
        }
        rt.heap[entry.0].extensible = false;
        converted.push(JsVal::Object(entry));
    }
    let arr = rt.alloc_array(converted);
    freeze_array(rt, arr);
    Ok(arr)
}

fn metadata_id(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.media_session.metadata_entries.contains_key(id)
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_media_session(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.media_session.sessions.contains_key(id)
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn parse_action(action: &str) -> Option<&'static str> {
    match action {
        "play" => Some("play"),
        "pause" => Some("pause"),
        "seekbackward" => Some("seekbackward"),
        "seekforward" => Some("seekforward"),
        "previoustrack" => Some("previoustrack"),
        "nexttrack" => Some("nexttrack"),
        "skipad" => Some("skipad"),
        "stop" => Some("stop"),
        "seekto" => Some("seekto"),
        "togglemicrophone" => Some("togglemicrophone"),
        "togglecamera" => Some("togglecamera"),
        "hangup" => Some("hangup"),
        "previousslide" => Some("previousslide"),
        "nextslide" => Some("nextslide"),
        "enterpictureinpicture" => Some("enterpictureinpicture"),
        "voiceactivity" => Some("voiceactivity"),
        _ => None,
    }
}

pub(super) fn native_accessor_enum(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &str,
    get_name: &'static str,
    get_fn: crate::value::NativeFn,
    set_name: &'static str,
    set_fn: crate::value::NativeFn,
) {
    let getter = rt.alloc_native_fn(get_name, get_fn);
    rt.heap[getter.0].constructible = false;
    let setter = rt.alloc_native_fn(set_name, set_fn);
    rt.heap[setter.0].constructible = false;
    rt.heap[setter.0].native_length = 1;
    rt.heap[proto.0].accessor(key, getter, true, true);
    rt.heap[proto.0].accessor(key, setter, false, true);
}

pub(super) fn install_media_session(rt: &mut JsRuntime, nav_proto: ObjId) {
    let (_, meta_proto) = crate::channels::interface(
        rt,
        "MediaMetadata",
        |rt, this, args| {
            let JsVal::Object(id) = this else {
                return Err(rt.throw_str("TypeError: MediaMetadata requires new"));
            };
            if id == rt.global_obj {
                return Err(rt.throw_str("TypeError: MediaMetadata requires new"));
            }
            let (mut title, mut artist, mut album) = (String::new(), String::new(), String::new());
            let mut artwork = None;
            if let Some(init) = args.first()
                && !init.is_nullish()
            {
                if !matches!(init, JsVal::Object(_)) {
                    return Err(rt.throw_str(
                        "TypeError: Failed to construct 'MediaMetadata': parameter 1 is not an object.",
                    ));
                }
                let t = rt.get_prop(init, "title")?;
                if !matches!(t, JsVal::Undefined) {
                    title = rt.checked_text(&t)?.to_string();
                }
                let a = rt.get_prop(init, "artist")?;
                if !matches!(a, JsVal::Undefined) {
                    artist = rt.checked_text(&a)?.to_string();
                }
                let al = rt.get_prop(init, "album")?;
                if !matches!(al, JsVal::Undefined) {
                    album = rt.checked_text(&al)?.to_string();
                }
                let art = rt.get_prop(init, "artwork")?;
                if !matches!(art, JsVal::Undefined) {
                    artwork = Some(convert_artwork(rt, &art)?);
                }
            }
            let artwork = match artwork {
                Some(arr) => arr,
                None => {
                    let arr = rt.alloc_array(Vec::new());
                    freeze_array(rt, arr);
                    arr
                }
            };
            rt.media_session.metadata_entries.insert(
                id,
                MediaMetadataData {
                    title,
                    artist,
                    album,
                    artwork,
                },
            );
            Ok(JsVal::Object(id))
        },
        false,
    );

    native_accessor_enum(
        rt,
        meta_proto,
        "title",
        "get title",
        |rt, this, _| {
            let id = metadata_id(rt, &this)?;
            Ok(JsVal::str(
                rt.media_session.metadata_entries[&id].title.clone(),
            ))
        },
        "set title",
        |rt, this, args| {
            let id = metadata_id(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let text = rt.checked_text(val)?.to_string();
            rt.media_session.metadata_entries.get_mut(&id).unwrap().title = text;
            Ok(JsVal::Undefined)
        },
    );
    native_accessor_enum(
        rt,
        meta_proto,
        "artist",
        "get artist",
        |rt, this, _| {
            let id = metadata_id(rt, &this)?;
            Ok(JsVal::str(
                rt.media_session.metadata_entries[&id].artist.clone(),
            ))
        },
        "set artist",
        |rt, this, args| {
            let id = metadata_id(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let text = rt.checked_text(val)?.to_string();
            rt.media_session.metadata_entries.get_mut(&id).unwrap().artist = text;
            Ok(JsVal::Undefined)
        },
    );
    native_accessor_enum(
        rt,
        meta_proto,
        "album",
        "get album",
        |rt, this, _| {
            let id = metadata_id(rt, &this)?;
            Ok(JsVal::str(
                rt.media_session.metadata_entries[&id].album.clone(),
            ))
        },
        "set album",
        |rt, this, args| {
            let id = metadata_id(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let text = rt.checked_text(val)?.to_string();
            rt.media_session.metadata_entries.get_mut(&id).unwrap().album = text;
            Ok(JsVal::Undefined)
        },
    );
    native_accessor_enum(
        rt,
        meta_proto,
        "artwork",
        "get artwork",
        |rt, this, _| {
            let id = metadata_id(rt, &this)?;
            Ok(JsVal::Object(rt.media_session.metadata_entries[&id].artwork))
        },
        "set artwork",
        |rt, this, args| {
            let id = metadata_id(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let arr = convert_artwork(rt, val)?;
            rt.media_session.metadata_entries.get_mut(&id).unwrap().artwork = arr;
            Ok(JsVal::Undefined)
        },
    );
    idl::finish(rt, "MediaMetadata", None, 0, "", "");

    let (_, ms_proto) = crate::channels::interface(
        rt,
        "MediaSession",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    let ms = rt.alloc_obj(Some(ms_proto), ObjectKind::Ordinary);
    rt.dom_interfaces.insert("@nav.mediaSession", ms);
    rt.media_session
        .sessions
        .insert(ms, MediaSessionData::default());

    native_accessor_enum(
        rt,
        ms_proto,
        "metadata",
        "get metadata",
        |rt, this, _| {
            let sid = require_media_session(rt, &this)?;
            Ok(match rt.media_session.sessions[&sid].metadata {
                Some(id) => JsVal::Object(id),
                None => JsVal::Null,
            })
        },
        "set metadata",
        |rt, this, args| {
            let sid = require_media_session(rt, &this)?;
            match args.first() {
                None | Some(JsVal::Null) | Some(JsVal::Undefined) => {
                    rt.media_session.sessions.get_mut(&sid).unwrap().metadata = None;
                    Ok(JsVal::Undefined)
                }
                Some(JsVal::Object(id)) if rt.media_session.metadata_entries.contains_key(id) => {
                    rt.media_session.sessions.get_mut(&sid).unwrap().metadata = Some(*id);
                    Ok(JsVal::Undefined)
                }
                _ => Err(rt.throw_str(
                    "TypeError: Failed to set 'metadata' on 'MediaSession': parameter is not of type 'MediaMetadata'.",
                )),
            }
        },
    );
    native_accessor_enum(
        rt,
        ms_proto,
        "playbackState",
        "get playbackState",
        |rt, this, _| {
            let sid = require_media_session(rt, &this)?;
            Ok(JsVal::str(rt.media_session.sessions[&sid].playback_state()))
        },
        "set playbackState",
        |rt, this, args| {
            let sid = require_media_session(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let text = rt.checked_text(val)?;
            // Per WebIDL enum attribute setter rules, unrecognized values are ignored.
            let session = rt.media_session.sessions.get_mut(&sid).unwrap();
            match &*text {
                "none" => session.playback_state = "none",
                "paused" => session.playback_state = "paused",
                "playing" => session.playback_state = "playing",
                _ => {}
            }
            Ok(JsVal::Undefined)
        },
    );

    rt.set_native_method(ms_proto, "setActionHandler", |rt, this, args| {
        let sid = require_media_session(rt, &this)?;
        if args.len() < 2 {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'setActionHandler' on 'MediaSession': 2 arguments required.",
            ));
        }
        let action_str = rt.checked_text(&args[0])?;
        let Some(action) = parse_action(&action_str) else {
            return Err(rt.throw_str(format!(
                "TypeError: Failed to execute 'setActionHandler' on 'MediaSession': Invalid action '{action_str}'."
            )));
        };
        match &args[1] {
            JsVal::Null | JsVal::Undefined => {
                rt.media_session
                    .sessions
                    .get_mut(&sid)
                    .unwrap()
                    .action_handlers
                    .remove(action);
                Ok(JsVal::Undefined)
            }
            JsVal::Object(f) if rt.is_callable(*f) => {
                let handler = *f;
                rt.media_session
                    .sessions
                    .get_mut(&sid)
                    .unwrap()
                    .action_handlers
                    .insert(action, handler);
                Ok(JsVal::Undefined)
            }
            _ => Err(rt.throw_str(
                "TypeError: Failed to execute 'setActionHandler' on 'MediaSession': handler must be a function or null.",
            )),
        }
    });

    rt.set_native_method(ms_proto, "setPositionState", |rt, this, args| {
        let sid = require_media_session(rt, &this)?;
        let Some(state) = args.first() else {
            rt.media_session
                .sessions
                .get_mut(&sid)
                .unwrap()
                .position_state = None;
            return Ok(JsVal::Undefined);
        };
        if state.is_nullish() {
            rt.media_session
                .sessions
                .get_mut(&sid)
                .unwrap()
                .position_state = None;
            return Ok(JsVal::Undefined);
        }
        if !matches!(state, JsVal::Object(_)) {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'setPositionState' on 'MediaSession': parameter 1 is not an object.",
            ));
        }
        let dur_val = rt.get_prop(state, "duration")?;
        let rate_val = rt.get_prop(state, "playbackRate")?;
        let pos_val = rt.get_prop(state, "position")?;
        if matches!(dur_val, JsVal::Undefined)
            && matches!(rate_val, JsVal::Undefined)
            && matches!(pos_val, JsVal::Undefined)
        {
            rt.media_session
                .sessions
                .get_mut(&sid)
                .unwrap()
                .position_state = None;
            return Ok(JsVal::Undefined);
        }
        if matches!(dur_val, JsVal::Undefined) {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'setPositionState' on 'MediaSession': 'duration' is required.",
            ));
        }
        let duration = rt.number_checked(&dur_val)?;
        if duration.is_nan() || duration < 0.0 {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'setPositionState' on 'MediaSession': 'duration' must be non-negative.",
            ));
        }
        let playback_rate = if matches!(rate_val, JsVal::Undefined) {
            1.0
        } else {
            let r = rt.number_checked(&rate_val)?;
            if !r.is_finite() || r == 0.0 {
                return Err(rt.throw_str(
                    "TypeError: Failed to execute 'setPositionState' on 'MediaSession': 'playbackRate' must be finite and non-zero.",
                ));
            }
            r
        };
        let position = if matches!(pos_val, JsVal::Undefined) {
            0.0
        } else {
            let p = rt.number_checked(&pos_val)?;
            if !p.is_finite() || p < 0.0 || p > duration {
                return Err(rt.throw_str(
                    "TypeError: Failed to execute 'setPositionState' on 'MediaSession': 'position' must be between 0 and duration.",
                ));
            }
            p
        };
        rt.media_session
            .sessions
            .get_mut(&sid)
            .unwrap()
            .position_state = Some((duration, playback_rate, position));
        Ok(JsVal::Undefined)
    });

    idl::finish(rt, "MediaSession", None, 0, "", "setActionHandler");

    native_getter_enum(
        rt,
        nav_proto,
        "mediaSession",
        "get mediaSession",
        |rt, this, _| {
            let Some(recv_realm) = navigator_realm(rt, &this) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            match rt.dom_interface_in_realm(recv_realm, "@nav.mediaSession") {
                Some(id) => Ok(JsVal::Object(id)),
                None => Err(rt.throw_str("TypeError: Illegal invocation")),
            }
        },
    );
}
