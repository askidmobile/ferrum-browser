//! Optional script download events. Only the actual request (never the
//! OPTIONS check) gets an observer. Intermediates, opaque requests and
//! integrity-protected downloads stay on the fully validated path.
use crate::{
    CacheMode, Credentials, CspPolicy, HttpClient, HttpRequest, HttpResponse, Url,
    coding::{self, ContentDecoder},
    http::MAX_RESPONSE_BODY_BYTES,
    http1::Head,
    web_request::{Destination, Policy},
};
use ferrum_platform::wire_enum;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

pub enum ResponsePart {
    Headers(HttpResponse),
    Bytes(Vec<u8>),
    Uploaded(usize),
}
wire_enum!(ResponsePart {0=>Headers(response),1=>Bytes(chunk),2=>Uploaded(n)});

/// Called from the network thread in wire order. Returning false
/// abandons the transfer. A hook must not run JavaScript on this thread.
pub type Receiver = Arc<dyn Fn(ResponsePart) -> bool + Send + Sync>;

#[derive(Default)]
struct StreamState {
    decoder: Option<ContentDecoder>,
    cache_buf: Option<Vec<u8>>,
    skip_cache: bool,
}

#[derive(Clone)]
pub(crate) struct Download {
    pub(crate) receive: Receiver,
    started: Arc<AtomicBool>,
    uploaded: Arc<AtomicUsize>,
    credentials: Credentials,
    stream: Arc<Mutex<StreamState>>,
}
impl std::fmt::Debug for Download {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Download")
    }
}
impl Download {
    pub fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }
    pub fn skip_cache(&self) -> bool {
        self.stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .skip_cache
    }
    fn send(&self, part: ResponsePart) -> Result<(), String> {
        if (self.receive)(part) {
            Ok(())
        } else {
            Err("NetworkError: response consumer cancelled".into())
        }
    }
    // A redirect can replay a body but cannot restart the script's upload
    // counter. Offset by one to distinguish a zero-byte body from no body.
    pub fn uploaded(&self, n: usize) -> Result<(), String> {
        if self.uploaded.fetch_max(n + 1, Ordering::Relaxed) <= n {
            self.send(ResponsePart::Uploaded(n))?;
        }
        Ok(())
    }
    fn emit_decoded(&self, bytes: &[u8]) -> Result<(), String> {
        for part in bytes.chunks(64 * 1024) {
            self.send(ResponsePart::Bytes(part.to_vec()))?;
        }
        Ok(())
    }
    fn record_cache(state: &mut StreamState, slice: &[u8]) {
        if let Some(buf) = &mut state.cache_buf {
            if buf.len().saturating_add(slice.len()) <= crate::cache::MAX_BODY {
                buf.extend_from_slice(slice);
            } else {
                state.cache_buf = None;
                state.skip_cache = true;
            }
        }
    }
    pub fn bytes(&self, bytes: &[u8]) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        let decoded = {
            let mut state = self.stream.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(decoder) = &mut state.decoder {
                let mut out = Vec::new();
                decoder.push(bytes, &mut out)?;
                Self::record_cache(&mut state, &out);
                Some(out)
            } else {
                Self::record_cache(&mut state, bytes);
                None
            }
        };
        match decoded {
            Some(out) => self.emit_decoded(&out),
            None => self.emit_decoded(bytes),
        }
    }
    pub fn finish(&self) -> Result<Vec<u8>, String> {
        let (tail, cached) = {
            let mut state = self.stream.lock().unwrap_or_else(|e| e.into_inner());
            let mut tail = Vec::new();
            if let Some(decoder) = &mut state.decoder {
                decoder.finish(&mut tail)?;
                Self::record_cache(&mut state, &tail);
            }
            let cached = state.cache_buf.take().unwrap_or_default();
            (tail, cached)
        };
        if !tail.is_empty() {
            self.emit_decoded(&tail)?;
        }
        Ok(cached)
    }
}

pub(crate) mod multiplex;

fn has_no_store(fields: &[(String, String)]) -> bool {
    fields.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cache-control")
            && v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("no-store"))
    })
}

fn eligible(head: &Head, method: &str) -> bool {
    !(head.bodyless(method)
        || matches!(head.status, 205 | 301 | 302 | 303 | 307 | 308))
        && coding::supported_headers(&head.fields)
}

impl HttpClient {
    /// A response is delivered either as Headers followed by Bytes, or as
    /// a single buffered return value (cache hits, opaque/no-cors, SRI).
    /// An error after Headers terminates the body, not the fetch promise.
    pub fn send_for_script_streaming(
        &self,
        mut req: HttpRequest,
        origin: &Url,
        csp: Option<&CspPolicy>,
        credentials: Credentials,
        receive: Receiver,
    ) -> Result<HttpResponse, String> {
        if req.no_cors
            || !req.integrity.is_empty()
            || req.resource.is_some()
            || req.embedding.is_some()
            || req.method == "HEAD"
        {
            return self.send_for_script(req, origin, csp, credentials);
        }
        let progress = Download {
            receive,
            started: Arc::new(AtomicBool::new(false)),
            uploaded: Arc::new(AtomicUsize::new(0)),
            credentials,
            stream: Arc::new(Mutex::new(StreamState::default())),
        };
        req.progress = Some(progress.clone());
        let mut response = self.send_for_script(req, origin, csp, credentials)?;
        if progress.started() {
            // Drop the private validation/cache copy before encoding the
            // completion. No second body crosses the process boundary.
            response.body = Vec::new();
        }
        Ok(response)
    }
    pub(crate) fn begin_download<'a>(
        &self,
        req: &'a HttpRequest,
        head: &Head,
        tls: Option<&str>,
        start: Instant,
    ) -> Result<Option<&'a Download>, String> {
        let Some(download) = &req.progress else {
            return Ok(None);
        };
        if !eligible(head, &req.method) {
            return Ok(None);
        }
        let decoder = ContentDecoder::from_headers(&head.fields, MAX_RESPONSE_BODY_BYTES)?;
        let keep_cache = req.method == "GET"
            && req.body.is_none()
            && req.cache_mode != CacheMode::NoStore
            && !has_no_store(&head.fields);
        {
            let mut state = download.stream.lock().unwrap_or_else(|e| e.into_inner());
            state.decoder = decoder;
            state.cache_buf = keep_cache.then(Vec::new);
            state.skip_cache = !keep_cache;
        }
        let origin = req.initiator_url.as_ref().ok_or("Missing script origin")?;
        let policy = Policy {
            origin,
            csp: None,
            credentials: download.credentials,
            destination: Destination::Connect,
        };
        let mut response =
            self.finish_response_decoded(req, head.clone(), Vec::new(), tls.map(str::to_owned), start)?;
        // Apply the identical credentials and CORS header filter before
        // either the renderer or an in-process caller sees anything.
        policy.filter_response(&mut response)?;
        if download.started.swap(true, Ordering::AcqRel) {
            return Err("Duplicate response headers".into());
        }
        download.send(ResponsePart::Headers(response))?;
        Ok(Some(download))
    }
}
