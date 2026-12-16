//! Fetch CORS-preflight checks. Permissions belong to the top-level
//! network partition, requesting origin and exact URL. No result is put
//! on disk, shared across profiles or reused for an opaque origin.
use super::*;
use crate::SiteDataScope;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

const CAP: usize = 128;
const MAX_KEY: usize = 16 * 1024;
const MAX_AGE: u64 = 7200;

#[derive(PartialEq, Eq)]
struct Key {
    partition: String,
    origin: String,
    url: String,
}
impl Key {
    fn new(client: &HttpClient, req: &HttpRequest, policy: &Policy<'_>) -> Option<Self> {
        let origin = policy.origin_value();
        let partition = client.cookies.for_request(req).partition_key(&req.url);
        if origin == "null" || partition.is_empty() {
            return None;
        }
        let mut url = req.url.clone();
        url.fragment = None;
        let url = url.to_string();
        (origin.len() + partition.len() + url.len() <= MAX_KEY).then_some(Self {
            partition,
            origin,
            url,
        })
    }
}

struct Grant {
    key: Key,
    credentials: bool,
    method: String,
    names: Vec<String>,
    expires: Instant,
}
#[derive(Default)]
struct Store {
    generation: u64,
    items: VecDeque<Grant>,
}
#[derive(Clone, Default)]
pub(crate) struct Cache(Arc<Mutex<Store>>);
impl Cache {
    pub(crate) fn clear(&self, scope: &SiteDataScope) {
        if let Ok(mut g) = self.0.lock() {
            g.generation = g.generation.wrapping_add(1);
            g.items.retain(|e| !scope.matches_storage(&e.key.partition));
        }
    }
    pub(super) fn forget(&self, client: &HttpClient, req: &HttpRequest, policy: &Policy<'_>) {
        if let Some(key) = Key::new(client, req, policy)
            && let Ok(mut g) = self.0.lock()
        {
            g.items.retain(|e| e.key != key);
        }
    }
    fn lookup(&self, key: &Key, credentials: bool, method: &str, names: &[String]) -> (bool, u64) {
        let Ok(mut g) = self.0.lock() else {
            return (false, 0);
        };
        let now = Instant::now();
        g.items.retain(|e| e.expires > now);
        // Retain only permissions actually exercised, never infer that
        // a wildcard also authorizes a later credentialed request.
        let ok = g.items.iter().any(|e| {
            e.key == *key
                && (e.credentials || !credentials)
                && e.method == method
                && names.iter().all(|name| e.names.binary_search(name).is_ok())
        });
        (ok, g.generation)
    }
    fn store(&self, grant: Grant, generation: u64) {
        if grant.names.len() > 128
            || grant.method.len() + grant.names.iter().map(String::len).sum::<usize>() > MAX_KEY
        {
            return;
        }
        let Ok(mut g) = self.0.lock() else { return };
        if g.generation != generation {
            return;
        }
        g.items.retain(|e| {
            e.key != grant.key || e.credentials != grant.credentials || e.method != grant.method
        });
        if g.items.len() >= CAP {
            g.items.pop_front();
        }
        g.items.push_back(grant)
    }
}
fn unsafe_names(req: &HttpRequest) -> Vec<String> {
    let ranges = req
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("range"))
        .count();
    let mut names = Vec::new();
    let mut safe_size = 0;
    for (k, v) in &req.headers {
        if simple_header(k, v) || ranges == 1 && k.eq_ignore_ascii_case("range") && simple_range(v)
        {
            safe_size += v.chars().count();
        } else {
            names.push(k.to_ascii_lowercase());
        }
    }
    if safe_size > 1024 {
        names = req
            .headers
            .iter()
            .map(|(k, _)| k.to_ascii_lowercase())
            .collect()
    }
    names.sort_unstable();
    names.dedup();
    names
}
fn allowed(
    r: &HttpResponse,
    field: &str,
    needle: &str,
    wildcard: bool,
    case_sensitive: bool,
) -> bool {
    tokens(r, field).any(|value| {
        (wildcard && value == "*")
            || if case_sensitive {
                value == needle
            } else {
                value.eq_ignore_ascii_case(needle)
            }
    })
}
impl Policy<'_> {
    pub(super) fn preflight(
        &self,
        client: &HttpClient,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<(), String> {
        let names = unsafe_names(req);
        let simple_method = matches!(req.method.as_str(), "GET" | "HEAD" | "POST");
        if simple_method && !req.stream_body && !req.track_upload && names.is_empty() {
            return Ok(());
        }
        let credentials = self.credentials == Credentials::Include;
        let cache = &client.cache.preflight;
        let key = Key::new(client, req, self);
        let mut generation = 0;
        if let Some(key) = &key {
            let (ok, g) = cache.lookup(key, credentials, &req.method, &names);
            if ok {
                return Ok(());
            }
            generation = g;
        }
        let mut check = HttpRequest::subresource_get(req.url.clone(), self.origin);
        check.method = "OPTIONS".into();
        // The preliminary authorization belongs to the same fetch. Its
        // DNS wait must survive the page only when the original fetch can.
        check.keepalive = req.keepalive;
        check.headers.push(("Origin".into(), self.origin_value()));
        check
            .headers
            .push(("Access-Control-Request-Method".into(), req.method.clone()));
        if !names.is_empty() {
            check
                .headers
                .push(("Access-Control-Request-Headers".into(), names.join(", ")))
        }
        let mut anonymous = client.clone();
        anonymous.cookies = client.cookies.without_cookies();
        let r = anonymous.send_single(&check, start)?;
        self.check_cors(&r)?;
        let methods = "access-control-allow-methods";
        let headers = "access-control-allow-headers";
        let method_ok = simple_method || allowed(&r, methods, &req.method, !credentials, true);
        let names_ok = names.iter().all(|name| {
            allowed(
                &r,
                headers,
                name,
                !credentials && name != "authorization",
                false,
            )
        });
        let valid = tokens(&r, methods)
            .chain(tokens(&r, headers))
            .all(|item| item.is_empty() || crate::is_valid_header_name(item));
        if !(200..300).contains(&r.status) || !method_ok || !names_ok || !valid {
            return Err("CORS: preflight rejected".into());
        }
        let mut ages = tokens(&r, "access-control-max-age");
        let age = ages
            .next()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse().ok())
            .filter(|_| ages.next().is_none())
            .unwrap_or(5)
            .min(MAX_AGE);
        if let Some(key) = key
            && age > 0
        {
            cache.store(
                Grant {
                    key,
                    credentials,
                    method: req.method.clone(),
                    names,
                    expires: Instant::now() + Duration::from_secs(age),
                },
                generation,
            )
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_is_partitioned_by_origin_site_method_and_url_without_reusing_credentials() {
        let client = HttpClient::new();
        let page = Url::parse("https://app.example.org/index").unwrap();
        let api = Url::parse("https://api.example.net/data?x=1#1").unwrap();
        let req = HttpRequest::subresource_get(api, &page);
        let policy = Policy {
            origin: &page,
            csp: None,
            credentials: Credentials::Omit,
            destination: Destination::Connect,
        };
        let cache = &client.cache.preflight;
        let key = || Key::new(&client, &req, &policy).unwrap();
        let names = vec!["x-test".to_string()];
        let grant = || Grant {
            key: key(),
            method: "PUT".to_string(),
            credentials: false,
            names: names.clone(),
            expires: Instant::now() + Duration::from_secs(30),
        };
        cache.store(grant(), 0);
        assert!(cache.lookup(&key(), false, "PUT", &names).0);
        assert!(!cache.lookup(&key(), true, "PUT", &names).0);
        assert!(!cache.lookup(&key(), false, "DELETE", &names).0);
        assert!(!cache.lookup(&key(), false, "PUT", &["x-else".into()]).0);
        let mut other = client.clone();
        other.cookies = client
            .cookies
            .for_top_level(&Url::parse("https://outer.example.com/").unwrap());
        assert!(
            !cache
                .lookup(
                    &Key::new(&other, &req, &policy).unwrap(),
                    false,
                    "PUT",
                    &names
                )
                .0
        );
        let other_page = Url::parse("https://other.example.org/").unwrap();
        let changed_origin = Policy {
            origin: &other_page,
            ..policy
        };
        assert!(
            !cache
                .lookup(
                    &Key::new(&client, &req, &changed_origin).unwrap(),
                    false,
                    "PUT",
                    &names
                )
                .0
        );
        let mut updated = req.clone();
        updated.url.fragment = None;
        assert!(
            cache
                .lookup(
                    &Key::new(&client, &updated, &policy).unwrap(),
                    false,
                    "PUT",
                    &names
                )
                .0
        );
        updated.url.query = None;
        assert!(
            !cache
                .lookup(
                    &Key::new(&client, &updated, &policy).unwrap(),
                    false,
                    "PUT",
                    &names
                )
                .0
        );
        client
            .cache
            .clear_scope(&SiteDataScope::site(&req.url).unwrap());
        assert!(cache.lookup(&key(), false, "PUT", &names).0);
        client
            .cache
            .clear_scope(&SiteDataScope::site(&page).unwrap());
        cache.store(grant(), 0); // delayed reply predating clear
        assert!(!cache.lookup(&key(), false, "PUT", &names).0);
        cache.store(
            Grant {
                expires: Instant::now(),
                ..grant()
            },
            2,
        );
        assert!(!cache.lookup(&key(), false, "PUT", &names).0);
    }
}
