//! Resolve and authorize a worker's entry request in the owning realm.
//! A blob URL is a capability for the specific registered Blob. The URL
//! by itself can never promote a network response to that origin.
use super::*;
use ferrum_net::{
    CspPolicy, EmbedderPolicy, HttpClient, HttpRequest, HttpResponse, ReferrerPolicy, ResourceKind,
    ResourcePolicy, javascript_mime,
};
const MAX_SOURCE: usize = 16 * 1024 * 1024;
pub(super) struct Init {
    pub url: Url,
    pub module: bool,
    pub credentials: Credentials,
    pub origin: Url,
    pub http: HttpClient,
    pub policy: Option<CspPolicy>,
    pub name: String,
    pub bus: channels::Bus,
    pub partition: String,
    pub databases: crate::indexed::broker::Profile,
    pub database_partition: Option<String>,
    pub isolated: bool,
    pub profiling: bool,
    pub languages: Vec<String>,
    pub source: String,
    pub transfer_id: u64,
    pub started_at: Instant,
    pub ast_budget: usize,
    failure: Option<String>,
}
fn option(
    rt: &mut JsRuntime,
    opts: Option<&JsVal>,
    key: &str,
    default: &str,
) -> Result<String, JsVal> {
    match opts {
        Some(o @ JsVal::Object(_)) => {
            let val = rt.get_prop(o, key)?;
            if !matches!(val, JsVal::Undefined) {
                return Ok(rt.checked_text(&val)?.to_string());
            }
        }
        None | Some(JsVal::Undefined | JsVal::Null) => {}
        _ => return Err(rt.throw_str("TypeError: expected WorkerOptions")),
    }
    Ok(default.into())
}
fn source(mime: &str, bytes: &[u8], blob_worker: bool) -> Result<String, String> {
    // Browsers accept `new Blob([source])` workers whose MIME type is empty;
    // anti-bot widgets (Yandex SmartCaptcha PoW) rely on that behavior.
    let mime_ok = javascript_mime(mime)
        || (blob_worker
            && matches!(
                mime.trim().to_ascii_lowercase().as_str(),
                "" | "application/octet-stream"
            ));
    if !mime_ok {
        return Err("Worker script has an invalid JavaScript MIME type".into());
    }
    if bytes.len() > MAX_SOURCE {
        return Err("Worker source limit exceeded".into());
    }
    Ok(crate::blob::text(bytes))
}
fn script(response: &HttpResponse) -> Result<String, String> {
    if !(200..300).contains(&response.status) {
        return Err("Worker script request failed".into());
    }
    source(response.content_type().unwrap_or(""), &response.body, false)
}
fn url(rt: &mut JsRuntime, value: &JsVal, sink: &str) -> Result<Url, JsVal> {
    let text = crate::trusted::input(rt, value, crate::trusted::Type::Url, sink)?;
    Url::parse_web(&text, Some(&rt.document_base_url))
        .map_err(|_| throw_dom_exception(rt, 12, "SyntaxError"))
}
impl Init {
    pub fn parse(rt: &mut JsRuntime, args: &[JsVal]) -> Result<Self, JsVal> {
        let Some(value) = args.first() else {
            return Err(rt.throw_str("TypeError: worker URL required"));
        };
        let target = url(rt, value, "Worker constructor")?;
        let opts = args.get(1);
        let credentials = match option(rt, opts, "credentials", "same-origin")?.as_str() {
            "omit" => Credentials::Omit,
            "same-origin" => Credentials::SameOrigin,
            "include" => Credentials::Include,
            _ => return Err(rt.throw_str("TypeError: unknown worker credentials")),
        };
        let name = option(rt, opts, "name", "")?;
        let module = match option(rt, opts, "type", "classic")?.as_str() {
            "module" => true,
            "classic" => false,
            _ => return Err(rt.throw_str("TypeError: unknown worker type")),
        };
        if rt.frames.opaque
            || !matches!(rt.base_url.scheme.as_str(), "http" | "https")
            || target.includes_credentials()
            || !(rt.base_url.same_origin(&target)
                || target.scheme == "data"
                || (target.scheme == "blob" && target.web_origin() == rt.base_url.web_origin()))
        {
            return Err(throw_dom_exception(rt, 18, "SecurityError"));
        }
        // Fetching starts at construction. Revoking a URL immediately
        // afterwards does not remove a worker's copy of the source.
        let mut failure = None;
        let mut text = String::new();
        if rt
            .csp
            .as_ref()
            .is_some_and(|p| !p.allows_url("worker-src", &rt.base_url, &target))
        {
            failure = Some("Worker blocked by Content Security Policy".into())
        } else if target.scheme == "blob" {
            match crate::media::lookup_blob(rt, &target.to_string())
                .ok_or_else(|| "Unknown or revoked worker blob URL".to_string())
                .and_then(|b| source(&b.mime, b.bytes(), true))
            {
                Ok(s) => text = s,
                Err(e) => failure = Some(e),
            }
        }
        let started_at = Instant::now();
        let transfer_id = if matches!(target.scheme.as_str(), "blob" | "data") || failure.is_some() {
            0
        } else {
            next_net_request_id()
        };
        Ok(Self {
            url: target,
            module,
            credentials,
            origin: rt.base_url.clone(),
            http: rt.http_client.clone(),
            policy: rt.csp.clone(),
            name,
            bus: rt.channels.bus.clone(),
            databases: rt.indexed.profile.clone(),
            database_partition: rt.indexed.partition.clone(),
            partition: rt
                .channels
                .partition
                .clone()
                .unwrap_or_else(|| rt.base_url.origin()),
            isolated: rt.workers.isolated,
            profiling: rt.timeline.profilers.allowed,
            languages: rt.languages.clone(),
            source: text,
            transfer_id,
            started_at,
            ast_budget: rt.current_ast_budget(),
            failure,
        })
    }
    pub fn load(mut self) -> Result<(Self, Option<Transfer>), (String, Option<Transfer>)> {
        if let Some(error) = self.failure.take() {
            let t = (!matches!(self.url.scheme.as_str(), "blob" | "data")).then(|| {
                let req = HttpRequest::subresource_get(self.url.clone(), &self.origin);
                Transfer::with_kind(&req, TransferKind::Worker, self.started_at)
                    .finish(&Err(error.clone()), self.started_at)
            });
            return Err((error, t));
        }
        if self.url.scheme == "blob" {
            self.origin = Url::parse(&self.origin.origin()).map_err(|e| (e.to_string(), None))?;
            return Ok((self, None));
        }
        if self.url.scheme == "data" {
            // Local decoding only, after worker-src. Preserve the creator's
            // policies, but never its identity, storage or network credentials.
            let response = self.http
                .send(HttpRequest::get(self.url.clone()))
                .map_err(|e| (e, None))?;
            self.source = script(&response).map_err(|e| (e, None))?;
            self.http.isolate_data_worker(&self.origin);
            self.origin = Url::parse("data:,").map_err(|e| (e, None))?;
            self.credentials = Credentials::Omit;
            self.isolated = false;
            return Ok((self, None));
        }
        let mut request = HttpRequest::subresource_get(self.url.clone(), &self.origin);
        let mut policy = ResourcePolicy::new(ResourceKind::Worker, self.policy.take());
        policy.cors = Some(if self.module {
            self.credentials
        } else {
            Credentials::SameOrigin
        });
        request.resource = Some(policy);
        let tid = if self.transfer_id != 0 {
            self.transfer_id
        } else {
            next_net_request_id()
        };
        let transfer = Transfer::with_id_and_kind(
            tid,
            &request,
            TransferKind::Worker,
            TransferState::Pending,
            self.started_at,
        );
        let send_res = self.http.send(request);
        let response = match send_res {
            Ok(resp) => resp,
            Err(err) => {
                let finished = transfer.finish(&Err(err), self.started_at);
                return Err(("Worker script load failed".into(), Some(finished)));
            }
        };
        let mut finished = transfer.finish(&Ok(response.clone()), self.started_at);
        if !self.origin.same_origin(&response.final_url) || response.origin_tainted {
            finished.state = TransferState::Failed;
            return Err(("Invalid worker origin".into(), Some(finished)));
        }
        let embedder = EmbedderPolicy::from_response(&response);
        if self.http.embedder_policy != EmbedderPolicy::UnsafeNone
            && embedder == EmbedderPolicy::UnsafeNone
        {
            finished.state = TransferState::Failed;
            return Err(("Worker script did not opt in to COEP".into(), Some(finished)));
        }
        self.http.embedder_policy = embedder;
        self.http.referrer_policy = response
            .header("referrer-policy")
            .and_then(ReferrerPolicy::parse)
            .unwrap_or_default();
        self.source = match script(&response) {
            Ok(src) => src,
            Err(e) => {
                if (200..300).contains(&response.status) {
                    finished.state = TransferState::Failed;
                }
                return Err((e, Some(finished)));
            }
        };
        self.profiling = response.allows_js_profiling();
        self.policy = response.csp;
        self.origin = response.final_url.clone();
        self.url = response.final_url;
        Ok((self, Some(finished)))
    }
}
pub(super) fn import_scripts(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultValue {
    if rt.workers.scope.as_ref().is_none_or(|s| s.module) {
        return Err(rt.throw_str("TypeError: importScripts requires a classic worker"));
    }
    // Parse all URLs before executing the first script, then evaluate
    // them synchronously in order, sharing the caller's instruction cap.
    let urls = args
        .iter()
        .map(|v| url(rt, v, "WorkerGlobalScope importScripts"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut remaining = MAX_SOURCE;
    for target in urls {
        if crate::interrupt::requested() {
            return Err(throw_dom_exception(rt, 20, "AbortError"));
        }
        let mut req = HttpRequest::subresource_get(target, &rt.base_url);
        let mut policy = ResourcePolicy::new(ResourceKind::Script, rt.csp.clone());
        policy.parser_inserted = false;
        req.resource = Some(policy);
        let start = Instant::now();
        let mut pending = Transfer::with_kind(&req, TransferKind::Script, start);
        pending.state = TransferState::Pending;
        let pending_id = pending.id;
        if let Some(scope) = &rt.workers.scope {
            let mut active = rt.collect_active_transfers();
            active.push(pending.clone());
            *scope
                .active_transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = active;
            scope
                .activity_gen
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(w) = &scope.parent_waker {
                w();
            }
        }
        let send_res = rt.http_client.send(req);
        let finished = pending.finish(&send_res, start);
        if let Some(scope) = &rt.workers.scope {
            scope
                .active_transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|t| t.id != pending_id);
            scope.outgoing.send(super::Task::Transfers(vec![finished]));
            scope
                .activity_gen
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(w) = &scope.parent_waker {
                w();
            }
        } else {
            rt.transfers.push(finished);
        }
        rt.requests.bump_activity();
        let response = send_res.map_err(|_| throw_dom_exception(rt, 19, "NetworkError"))?;
        let text = script(&response).map_err(|_| throw_dom_exception(rt, 19, "NetworkError"))?;
        remaining = remaining
            .checked_sub(text.len())
            .ok_or_else(|| throw_dom_exception(rt, 22, "QuotaExceededError"))?;
        let imported_url = response.final_url.to_string();
        let budget = rt.current_ast_budget();
        let (code, origin) =
            crate::parser::parse_script_with_budget(&text, Some(&imported_url), budget)
                .map_err(|e| rt.throw_str(crate::parser::format_compile_error(&e).into_owned()))?;
        if !response.origin_tainted {
            rt.bind_profile_source(&origin, 1, 1);
        }
        rt.eval_parsed_with_origin(&code, Some(origin), rt.step_budget)?;
    }
    Ok(JsVal::Undefined)
}
