use crate::{
    CacheMode, Credentials, CspPolicy, EmbedPolicy, HttpRequest, HttpResponse, HttpVersion,
    NetworkTiming, RedirectMode, ReferrerPolicy, ResourceKind, ResourcePolicy, Url,
};
use ferrum_platform::ipc::{self, Decoder, Encoder, Result, Wire};
use ferrum_platform::{wire_enum, wire_fields};

impl Wire for Url {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        if self.includes_credentials() {
            return Err(ipc::invalid());
        }
        out.blob(self.to_string().as_bytes())
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        // Reparse instead of trusting independently supplied origin components.
        let raw = input.blob(ipc::MAX_PACKET)?;
        if raw.len() > 2 * 1024 * 1024 && !raw.starts_with(b"data:") {
            return Err(ipc::invalid());
        }
        let s = std::str::from_utf8(raw).map_err(|_| ipc::invalid())?;
        let parsed = Self::parse(s).map_err(|_| ipc::invalid())?;
        if parsed.to_string() != s {
            return Err(ipc::invalid());
        }
        Ok(parsed)
    }
}
impl Wire for CspPolicy {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        out.blob(self.raw.as_bytes())
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        let raw = input.string(512 * 1024)?;
        if raw.split(',').count() > 2048 {
            return Err(ipc::invalid());
        }
        Ok(Self::parse(&raw))
    }
}
wire_enum!(ReferrerPolicy {
    0=>StrictOriginWhenCrossOrigin,1=>NoReferrer,2=>NoReferrerWhenDowngrade,
    3=>Origin,4=>OriginWhenCrossOrigin,5=>SameOrigin,6=>StrictOrigin,7=>UnsafeUrl
});
wire_enum!(CacheMode {0=>Default,1=>NoStore,2=>Reload,3=>NoCache,4=>ForceCache,5=>OnlyIfCached});
wire_enum!(RedirectMode {0=>Follow,1=>Error,2=>Manual});
wire_enum!(Credentials {0=>Omit,1=>SameOrigin,2=>Include});
wire_enum!(ResourceKind {0=>Script,1=>Style,2=>Image,3=>Media,4=>Worker,5=>Font,6=>Fetch});
wire_enum!(HttpVersion {0=>Http10,1=>Http11,2=>Http2,3=>Http3});
wire_fields!(EmbedPolicy {
    ancestors,
    parent_policy,
    object
});
wire_fields!(ResourcePolicy {
    kind,
    csp,
    nonce,
    parser_inserted,
    cors
});
impl Wire for crate::timing::Completion {
    fn write(&self, _: &mut Encoder) -> Result<()> { Ok(()) }
    fn read(_: &mut Decoder<'_>) -> Result<Self> { Ok(Self(Some(std::time::Instant::now()))) }
}
impl Wire for crate::timing::Grant {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        out.blob(&self.recipient)?;
        self.protocol.write(out)?;
        self.secure.write(out)?;
        self.readable.write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self {
            recipient: input.blob(32)?.try_into().map_err(|_| ipc::invalid())?,
            protocol: input.read()?,
            secure: input.read()?,
            readable: input.read()?,
        })
    }
}
wire_fields!(NetworkTiming {
    fetch_start, dns_start, dns_end, connect_start, secure_start, connect_end,
    request_start, response_start, response_end, redirect_count, masked, completion, grant
});
wire_fields!(HttpResponse {
    final_url,
    version,
    status,
    reason,
    headers,
    body,
    encoded_body_size,
    duration_ms,
    timing,
    from_cache,
    origin_tainted,
    tls_info,
    csp,
    nosniff
});

// Never accept prepared request headers or a computed referrer from a renderer.
impl Wire for HttpRequest {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        self.method.write(out)?;
        self.url.write(out)?;
        self.headers.write(out)?;
        self.body.write(out)?;
        self.initiator_url.write(out)?;
        self.referrer_policy.write(out)?;
        self.same_origin_only.write(out)?;
        self.no_cors.write(out)?;
        self.keepalive.write(out)?;
        self.stream_body.write(out)?;
        self.track_upload.write(out)?;
        self.cache_mode.write(out)?;
        self.redirect.write(out)?;
        self.embedding.write(out)?;
        self.integrity.write(out)?;
        self.resource.write(out)?;
        self.history_entry.write(out)?;
        self.is_top_level_nav.write(out)?;
        self.bypass_cache.write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        let method = input.string(256)?;
        let url = input.read()?;
        let headers: Vec<(String, String)> = input.read()?;
        if headers.len() > 1024
            || headers
                .iter()
                .map(|(n, v)| n.len() + v.len())
                .sum::<usize>()
                > 1024 * 1024
        {
            return Err(ipc::invalid());
        }
        Ok(Self {
            method,
            url,
            headers,
            body: input.read()?,
            initiator_url: input.read()?,
            referrer_policy: input.read()?,
            same_origin_only: input.read()?,
            no_cors: input.read()?,
            keepalive: input.read()?,
            stream_body: input.read()?,
            track_upload: input.read()?,
            cache_mode: input.read()?,
            redirect: input.read()?,
            embedding: input.read()?,
            integrity: input.string(512 * 1024)?,
            resource: input.read()?,
            history_entry: input.read()?,
            progress: None,
            clock: Default::default(),
            is_top_level_nav: input.read()?,
            bypass_cache: input.read()?,
            referrer: None,
            prepared: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bound_metadata_is_recomputed() {
        let url = Url::parse("https://пример.рф:443/путь?тест#часть").unwrap();
        let mut request = HttpRequest::get(url.clone());
        request.clock = crate::timing::Clock::new(std::time::Instant::now(), 0., 0, false);
        request.clock.request();
        request.prepared = Some(vec![("Cookie".into(), "test".into())]);
        request.referrer = Some(url.clone());
        request.resource = Some(ResourcePolicy::new(
            ResourceKind::Image,
            Some(CspPolicy::parse("default-src * , img-src 'none'")),
        ));
        let result = HttpRequest::decode(&request.encode().unwrap()).unwrap();
        assert_eq!(result.url, url);
        assert!(result.clock.finish().request_start.is_none());
        assert!(result.prepared.is_none() && result.referrer.is_none());
        assert!(
            !result
                .resource
                .unwrap()
                .csp
                .unwrap()
                .allows_url("img-src", &url, &url)
        );
        assert!(
            Url::decode(&"https://somebody@example.org/".to_owned().encode().unwrap()).is_err()
        );
    }

    #[test]
    fn network_timing_preserves_offsets_without_a_foreign_instant() {
        let clock = crate::timing::Clock::new(std::time::Instant::now(), 0., 1, false);
        clock.request();
        clock.headers();
        let timing = clock.finish();
        let bytes = timing.encode().unwrap();
        let before = std::time::Instant::now();
        let copy = NetworkTiming::decode(&bytes).unwrap();
        assert!(copy.completion.0.unwrap() >= before);
        assert_eq!(copy.redirect_count, 1);
        assert_eq!(timing.request_start, copy.request_start);
        assert_eq!(timing.response_start, copy.response_start);
        assert_eq!(timing.response_end, copy.response_end);
        assert!(copy.secure_start.is_none());
    }
}
