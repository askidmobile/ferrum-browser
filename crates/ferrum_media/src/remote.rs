//! Sliding compressed-media buffer over the browser's normal network
//! client. Each block is also an independent candidate for the HTTP cache.
//! Never concatenate byte ranges across a URL, validator or size change.
use crate::{Bytes, MAX_INDEX, Res};
use ferrum_net::{HttpClient, HttpRequest, HttpResponse, ResourceKind, cache::ByteRange};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub const BLOCK: u64 = 256 * 1024;
const WINDOW: usize = 16;
const MAX_SIZE: u64 = 64 * 1024 * 1024 * 1024;
const MAX_FULL: u64 = 64 * 1024 * 1024;
const INVALID: &str = "Invalid media range response";
const CHANGED: &str = "Media changed while reading";

#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);
impl Cancel {
    pub fn stop(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn check(&self) -> Res<()> {
        if self.0.load(Ordering::Acquire) {
            Err("Playback cancelled".into())
        } else {
            Ok(())
        }
    }
}

pub struct Remote {
    client: HttpClient,
    request: HttpRequest,
    cancel: Cancel,
    size: u64,
    final_url: String,
    etag: Option<String>,
    full: Option<Vec<u8>>,
    window: VecDeque<(u64, Vec<u8>)>,
    pub origin_tainted: bool,
    taint_flag: Arc<AtomicBool>,
    pub fetched: u64,
    pub cached: u64,
    pub initial_status: u16,
    pub content_type: String,
    pub from_cache: bool,
}
fn strong(response: &HttpResponse) -> Option<String> {
    let mut values = response
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("etag"));
    let v = values.next()?.1.trim();
    if values.next().is_some()
        || v.len() < 2
        || !v.starts_with('"')
        || !v.ends_with('"')
        || v[1..v.len() - 1]
            .bytes()
            .any(|b| b < 33 || b == 34 || b == 127)
    {
        return None;
    }
    Some(v.to_owned())
}
impl Remote {
    pub fn open(client: HttpClient, request: HttpRequest, cancel: Cancel) -> Res<Self> {
        Self::open_tracked(client, request, cancel, Arc::new(AtomicBool::new(false)))
    }
    pub(crate) fn open_tracked(
        client: HttpClient,
        request: HttpRequest,
        cancel: Cancel,
        taint_flag: Arc<AtomicBool>,
    ) -> Res<Self> {
        if request.method != "GET"
            || request.initiator_url.is_none()
            || request.is_top_level_nav
            || !matches!(
                request.resource.as_ref().map(|r| r.kind),
                Some(ResourceKind::Media)
            )
            || request
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("range"))
        {
            return Err("Media requires a document subresource policy".into());
        }
        let http = matches!(request.url.scheme.as_str(), "http" | "https");
        let cross_no_cors = http
            && request.resource.as_ref().is_some_and(|p| p.cors.is_none())
            && request
                .initiator_url
                .as_ref()
                .is_some_and(|u| !u.same_origin(&request.url));
        if cross_no_cors {
            taint_flag.store(true, Ordering::Release);
        }
        let mut r = Self {
            client,
            request,
            cancel,
            size: 0,
            final_url: String::new(),
            etag: None,
            full: None,
            window: VecDeque::new(),
            origin_tainted: cross_no_cors,
            taint_flag,
            fetched: 0,
            cached: 0,
            initial_status: 0,
            content_type: String::new(),
            from_cache: false,
        };
        let mut first = r.fetch(http.then_some(0))?;
        r.initial_status = first.status;
        r.from_cache = first.from_cache;
        r.content_type = first.content_type().unwrap_or_default().to_owned();
        if first.status == 206 {
            let range = ByteRange::from_response(&first).ok_or(INVALID)?;
            if range.first != 0
                || range.total > MAX_SIZE
                || range.last + 1 != range.total.min(BLOCK)
            {
                return Err(INVALID.into());
            }
            r.size = range.total;
            r.etag = strong(&first);
            r.final_url = first.final_url.to_string();
            if range.last + 1 == range.total {
                r.full = Some(first.body);
                return Ok(r);
            }
            if r.etag.is_some() {
                r.window.push_back((0, first.body));
                return Ok(r);
            }
            // Without a strong validator, get one self-contained response
            // if possible. Never mix partial responses without validators.
            if r.size > MAX_FULL {
                return Err("Missing strong media validator".into());
            }
            first = r.fetch(None)?;
            r.initial_status = first.status;
            r.from_cache = first.from_cache;
            r.content_type = first.content_type().unwrap_or_default().to_owned();
        }
        if first.status != 200 || first.body.is_empty() || first.body.len() as u64 > MAX_FULL {
            return Err(INVALID.into());
        }
        r.size = first.body.len() as u64;
        r.final_url = first.final_url.to_string();
        r.full = Some(first.body);
        Ok(r)
    }
    pub fn final_url(&self) -> &str {
        &self.final_url
    }
    pub fn total_size(&self) -> u64 {
        self.size
    }
    pub fn is_fully_downloaded(&self) -> bool {
        self.full.is_some() || (self.size > 0 && self.fetched.saturating_add(self.cached) >= self.size)
    }
    fn fetch(&mut self, at: Option<u64>) -> Res<HttpResponse> {
        self.cancel.check()?;
        let mut req = self.request.clone();
        if let Some(a) = at {
            req.headers
                .push(("Range".into(), format!("bytes={a}-{}", a + BLOCK - 1)));
            // Only attach If-Range when it will not trigger a CORS preflight
            // (If-Range is not a CORS-safelisted request header per Fetch).
            let cors_cross = req.resource.as_ref().is_some_and(|p| p.cors.is_some())
                && req
                    .initiator_url
                    .as_ref()
                    .is_some_and(|u| !u.same_origin(&req.url));
            if !cors_cross
                && let Some(etag) = &self.etag
            {
                req.headers.push(("If-Range".into(), etag.clone()));
            }
        }
        let response = self.client.send(req)?;
        self.cancel.check()?;
        if response.origin_tainted {
            self.origin_tainted = true;
            self.taint_flag.store(true, Ordering::Release);
        }
        if response.from_cache {
            self.cached += response.body.len() as u64
        } else {
            self.fetched += response.body.len() as u64
        }
        Ok(response)
    }
    fn block(&mut self, start: u64) -> Res<&[u8]> {
        if let Some(i) = self.window.iter().position(|(at, _)| *at == start) {
            let item = self.window.remove(i).unwrap();
            self.window.push_back(item);
        } else {
            let response = self.fetch(Some(start))?;
            let range = ByteRange::from_response(&response).ok_or(CHANGED)?;
            if self.final_url != response.final_url.to_string()
                || self.etag != strong(&response)
                || self.size != range.total
                || range.first != start
                || range.last + 1 != self.size.min(start + BLOCK)
            {
                return Err(CHANGED.into());
            }
            if self.window.len() >= WINDOW {
                self.window.pop_front();
            }
            self.window.push_back((start, response.body));
        }
        Ok(&self.window.back().unwrap().1)
    }
}
impl Bytes for Remote {
    fn tainted(&self) -> bool {
        self.origin_tainted
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&mut self, at: u64, len: usize) -> Res<Vec<u8>> {
        self.cancel.check()?;
        if len > MAX_INDEX || at > self.size || len as u64 > self.size - at {
            return Err(INVALID.into());
        }
        if let Some(data) = &self.full {
            return Ok(data[at as usize..at as usize + len].to_vec());
        }
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let offset = at + out.len() as u64;
            let local = (offset % BLOCK) as usize;
            let chunk = self
                .block(offset - offset % BLOCK)?
                .get(local..)
                .ok_or(INVALID)?;
            let n = (len - out.len()).min(chunk.len());
            if n == 0 {
                return Err(INVALID.into());
            }
            out.extend_from_slice(&chunk[..n]);
        }
        Ok(out)
    }
    fn buffered(&self, from: u64, to: u64) -> bool {
        if from > to || to > self.size {
            return false;
        }
        if self.full.is_some() || from == to {
            return true;
        }
        (from / BLOCK..=(to - 1) / BLOCK)
            .all(|i| self.window.iter().any(|(off, _)| *off == i * BLOCK))
    }
}
