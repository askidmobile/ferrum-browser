//! Scratch-built production networking stack for Ferrum Browser:
//! URL parsing, bounded Brotli/DEFLATE/Gzip/Zlib decompression, Base64, charsets,
//! RFC 6265bis CookieJar, RFC 9111 HTTP Cache, HSTS, CSP, and hardened HTTP/1.1 & HTTPS client.

pub mod base64;
pub mod brotli;
pub mod broker;
pub mod cache;
pub mod charset;
mod coding;
pub mod cookie;
pub mod deflate;
pub mod digest;
mod integrity;
mod resource;
pub use resource::{EmbedderPolicy, ResourceKind, ResourcePolicy, javascript_mime};
pub use integrity::verify_integrity;
pub use digest::Sha2;
pub mod http;
pub mod lz4;
mod timing;
pub use timing::{NetworkTiming, ResourceTimingAccess};
mod progress;
pub use progress::{ResponsePart, Receiver as ResponseReceiver};
pub mod realtime;
mod http1;
pub use http1::Http1Pool;
mod http2;
mod http3;
pub use http3::Http3Pool;
pub use http2::Http2Pool;
mod transport;
pub use transport::HttpVersion;
mod embedding;
mod document_policy;
pub use embedding::EmbedPolicy;
pub mod security;
mod referrer;
pub use referrer::ReferrerPolicy;
mod suffix;
mod site_data;
pub use site_data::SiteDataScope;
pub mod url;
pub mod unicode;
mod web_request;
mod workers;
mod flights;
mod resolver;
pub use resolver::Resolver;
pub use workers::dispatch_http;
pub use web_request::{Credentials, is_forbidden_script_header, forbidden_request_header, simple_header};

pub use cache::{CacheBudgets, CacheStats, HttpCache};
pub use cookie::{CookieJar, SameSite, SameSiteContext};
pub use http::{CacheMode, HttpClient, HttpRequest, HttpResponse, RedirectMode};
pub use security::{
    extract_attachment_filename, is_valid_header_name, is_valid_header_value,
    is_valid_reason_phrase, sanitize_filename, CspPolicy, HstsStore,
};
pub use url::{is_public_suffix, registrable_domain_for_host, Url};
