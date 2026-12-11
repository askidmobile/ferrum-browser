//! Scratch-built networking stack for Ferrum Browser:
//! URL parsing, DEFLATE/Gzip/Zlib decompression, Base64, charsets, cookies, and HTTP/HTTPS client.

pub mod base64;
pub mod charset;
pub mod cookie;
pub mod deflate;
pub mod http;
pub mod url;

pub use cookie::CookieJar;
pub use http::{HttpClient, HttpRequest, HttpResponse};
pub use url::Url;
