//! HTTP for everything that is not Windows.
//!
//! Windows has a system HTTP client with a system trust store, so it uses
//! WinHTTP and bundles no TLS at all — which is why that half still lives in
//! `src/upload.rs` and is not duplicated here. Linux has no such thing, so this
//! is `ureq` over rustls.
//!
//! The split is temporary and deliberate. When `src/main.rs` composes the seam
//! rather than calling Win32 directly, the WinHTTP transport moves in beside
//! this one and the public functions become a single `cfg`-selected pair. Doing
//! that move now would mean rewriting working Windows code that cannot be
//! compiled from here, which is a worse trade than a documented asymmetry.
//!
//! What is *not* duplicated is the part that matters: signing. Both sides call
//! the same [`sign_put`](crate::sign_put), which is why the canonical request
//! has one implementation and one set of tests rather than two that drift.

use std::io::Read as _;
use std::time::Duration;

use crate::{object_url, s3_error_message, sign_put, S3Target};

/// Matching the WinHTTP timeouts on the other side, so a slow bucket behaves
/// the same on both. Generous on send: a capture can be tens of megabytes on a
/// domestic uplink.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(90);

const USER_AGENT: &str = "Clipo/0.1 (+https://github.com/0hgawa/Clipo)";

/// How much of an error document to read back. S3 errors are a few hundred
/// bytes; anything larger is a misbehaving server, not a message for the user.
const ERROR_BODY_CAP: u64 = 16 * 1024;
/// The update feed.
const TEXT_CAP: u64 = 16 * 1024;
/// A downloaded release binary.
const DOWNLOAD_CAP: u64 = 256 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("http: {0}")]
    Http(String),
    #[error("upload rejected (HTTP {status}): {body}")]
    Rejected { status: u16, body: String },
    #[error("response not utf-8")]
    NotUtf8,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .user_agent(USER_AGENT)
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout(CALL_TIMEOUT)
        .build()
}

/// Read a response body with a ceiling, so a hostile or broken server cannot
/// make the app allocate without bound.
fn body_capped(response: ureq::Response, cap: u64) -> Result<Vec<u8>, TransportError> {
    let mut buf = Vec::new();
    response
        .into_reader()
        .take(cap)
        .read_to_end(&mut buf)
        .map_err(|e| TransportError::Http(e.to_string()))?;
    Ok(buf)
}

/// PUT `bytes` to `<bucket>/<key>`, signed with SigV4. Returns the public URL.
/// Blocking — call from a worker thread.
pub fn upload(
    target: &S3Target<'_>,
    bytes: &[u8],
    key: &str,
    content_type: &str,
) -> Result<String, TransportError> {
    let (amz_date, date_stamp) = crate::now_timestamps();
    let signed = sign_put(target, key, content_type, bytes, &amz_date, &date_stamp);

    // Rebuilt from the resolved endpoint rather than the user's string, so the
    // scheme, host and port the request goes to are the same three values that
    // were signed. A URL assembled any other way is how a signature and a
    // request quietly stop describing the same thing.
    let url = format!(
        "{}://{}{}",
        if signed.endpoint.secure { "https" } else { "http" },
        signed.endpoint.authority(),
        signed.canonical_uri
    );

    let mut request = agent().put(&url);
    for (name, value) in &signed.headers {
        request = request.set(name, value);
    }

    match request.send_bytes(bytes) {
        Ok(_) => Ok(object_url(target.public_url, key)),
        Err(ureq::Error::Status(status, response)) => {
            let raw = body_capped(response, ERROR_BODY_CAP).unwrap_or_default();
            let body = String::from_utf8_lossy(&raw).into_owned();
            // Providers put the useful sentence in <Message>; without this the
            // user sees a wall of XML instead of "the bucket does not exist".
            let detail = s3_error_message(&body).unwrap_or(body);
            Err(TransportError::Rejected { status, body: detail })
        }
        Err(e) => Err(TransportError::Http(e.to_string())),
    }
}

/// Plain HTTPS GET as text, for the update feed. Follows redirects.
pub fn get(url: &str) -> Result<String, TransportError> {
    String::from_utf8(get_bytes_capped(url, TEXT_CAP)?).map_err(|_| TransportError::NotUtf8)
}

/// Download a release binary. Follows the GitHub release redirect.
pub fn download(url: &str) -> Result<Vec<u8>, TransportError> {
    get_bytes_capped(url, DOWNLOAD_CAP)
}

fn get_bytes_capped(url: &str, cap: u64) -> Result<Vec<u8>, TransportError> {
    match agent().get(url).call() {
        Ok(response) => body_capped(response, cap),
        Err(ureq::Error::Status(status, response)) => {
            let raw = body_capped(response, ERROR_BODY_CAP).unwrap_or_default();
            Err(TransportError::Rejected {
                status,
                body: String::from_utf8_lossy(&raw).into_owned(),
            })
        }
        Err(e) => Err(TransportError::Http(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Endpoint;

    fn target(endpoint: &str) -> S3Target<'_> {
        S3Target {
            endpoint,
            region: "auto",
            access_key_id: "AK",
            secret_access_key: "secret",
            bucket: "shots",
            public_url: "https://cdn.example.com",
        }
    }

    /// The URL the transport builds, factored out of `upload` so the assembly
    /// can be checked without a socket. It is the step where a signature and a
    /// request can silently stop agreeing.
    fn request_url(endpoint: &str, key: &str) -> String {
        let t = target(endpoint);
        let signed = sign_put(&t, key, "image/png", b"", "20260903T101500Z", "20260903");
        format!(
            "{}://{}{}",
            if signed.endpoint.secure { "https" } else { "http" },
            signed.endpoint.authority(),
            signed.canonical_uri
        )
    }

    #[test]
    fn the_url_matches_the_host_that_was_signed() {
        let url = request_url("https://abc.r2.cloudflarestorage.com", "a.png");
        assert_eq!(url, "https://abc.r2.cloudflarestorage.com/shots/a.png");
        // Whatever host ends up in the URL is what the Host header will be, and
        // the signature covers that same string.
        let e = Endpoint::parse("https://abc.r2.cloudflarestorage.com");
        assert!(url.contains(&e.authority()));
    }

    #[test]
    fn a_custom_port_survives_into_the_url() {
        // The MinIO case. The old WinHTTP path signed "localhost:9000" and then
        // connected to port 443, so this is the assertion that the two halves
        // now agree.
        let url = request_url("http://localhost:9000", "a.png");
        assert_eq!(url, "http://localhost:9000/shots/a.png");
    }

    #[test]
    fn a_default_port_stays_out_of_the_url() {
        assert_eq!(
            request_url("https://s3.example.com:443", "a.png"),
            "https://s3.example.com/shots/a.png"
        );
    }

    #[test]
    fn a_key_needing_escapes_is_encoded_once_and_only_once() {
        // Double-encoding here is the classic way to get a 403 that looks like
        // a credentials problem: the path sent and the path signed must be the
        // same bytes.
        let url = request_url("https://s3.example.com", "my shot (1).png");
        assert_eq!(url, "https://s3.example.com/shots/my%20shot%20%281%29.png");
        assert!(!url.contains("%25"), "an encoded % means it was encoded twice");
    }

    #[test]
    fn the_caps_are_ordered_the_way_their_uses_are() {
        // A feed is small, an error document smaller, a release binary large.
        // Getting these the wrong way round truncates an update download into a
        // corrupt binary, which the signature check would then reject with a
        // message about tampering.
        const { assert!(ERROR_BODY_CAP <= TEXT_CAP) };
        const { assert!(TEXT_CAP < DOWNLOAD_CAP) };
    }
}
