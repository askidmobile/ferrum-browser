//! Scratch-built production networking stack for Ferrum Browser:
//! URL parsing, bounded DEFLATE/Gzip/Zlib decompression, Base64, charsets,
//! RFC 6265bis CookieJar, RFC 9111 HTTP Cache, HSTS, CSP, and hardened HTTP/1.1 & HTTPS client.

pub mod base64;
pub mod cache;
pub mod charset;
pub mod cookie;
pub mod deflate;
pub mod http;
pub mod security;
pub mod url;

pub use cache::{CacheStats, HttpCache};
pub use cookie::{CookieJar, SameSite, SameSiteContext};
pub use http::{HttpClient, HttpRequest, HttpResponse};
pub use security::{
    extract_attachment_filename, is_valid_header_name, is_valid_header_value, sanitize_filename,
    CspPolicy, HstsStore,
};
pub use url::{is_public_suffix, registrable_domain_for_host, Url};
