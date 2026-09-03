//! AWS Signature V4 for the bring-your-own-keys S3 / R2 upload.
//!
//! Everything here is a pure function of its inputs: given a target, a key and
//! a pair of timestamps, [`sign_put`] returns the exact headers to send. The
//! sockets live in the platform layer, which is the only part that differs
//! between the Windows build (WinHTTP) and the Linux one.
//!
//! That split is not tidiness for its own sake. The signing used to sit inline
//! in a function whose second statement opens a WinHTTP session, so the one
//! piece of this code that is genuinely easy to get subtly wrong — a canonical
//! request that differs from the server's by one newline yields a signature
//! mismatch and a 403 with no hint — could not be exercised without a network
//! and a Windows box. Now it is a value in, a value out.

#[cfg(not(windows))]
mod transport;
#[cfg(not(windows))]
pub use transport::{download, get, upload, TransportError};

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

const SERVICE: &str = "s3";
const ALGORITHM: &str = "AWS4-HMAC-SHA256";
/// The four headers Clipo signs, in the lowercase-sorted order SigV4 demands.
const SIGNED_HEADERS: &str = "content-type;host;x-amz-content-sha256;x-amz-date";

/// Borrowed view of an S3-compatible target. Any S3 provider works: Cloudflare
/// R2, AWS S3, Backblaze B2, Wasabi, MinIO — only endpoint + region differ.
pub struct S3Target<'a> {
    pub endpoint: &'a str,
    pub region: &'a str,
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub bucket: &'a str,
    pub public_url: &'a str,
}

/// Where to actually connect, resolved from the user's endpoint string.
///
/// This exists because the old code kept only a host *string*: it took
/// everything before the first `/` and handed that whole thing to
/// `WinHttpConnect` alongside a hardcoded port 443 and an unconditional TLS
/// flag. For R2 and AWS that is right by luck — they are always https on 443.
/// For the self-hosted S3 the settings screen offers, it is not: a MinIO
/// endpoint of `http://localhost:9000` became a DNS lookup for the hostname
/// "localhost:9000" over TLS on 443, which fails in a way that looks like bad
/// credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub secure: bool,
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    /// Parse `https://host`, `http://host:port`, or a bare `host` (assumed
    /// https, since every hosted provider is). A path, if present, is ignored —
    /// the bucket and key build the path.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let (secure, rest) = raw.strip_prefix("https://").map_or_else(
            || {
                raw.strip_prefix("http://")
                    .map_or((true, raw), |r| (false, r))
            },
            |r| (true, r),
        );
        let authority = rest.split('/').next().unwrap_or(rest);
        let (host, port) = split_host_port(authority);
        Self {
            secure,
            host,
            port: port.unwrap_or(if secure { 443 } else { 80 }),
        }
    }

    /// The value of the `Host` header, which is also what gets signed. HTTP
    /// omits the port when it is the scheme's default, and the signature must
    /// match the header actually sent — so this is the single source for both.
    #[must_use]
    pub fn authority(&self) -> String {
        let default = if self.secure { 443 } else { 80 };
        if self.port == default {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Split `host`, `host:port` or `[::1]:port` into its parts. A trailing colon
/// group that does not parse as a port is treated as part of the host rather
/// than silently dropped.
fn split_host_port(authority: &str) -> (String, Option<u16>) {
    // IPv6 literals are bracketed precisely so their colons are unambiguous.
    if let Some((inside, tail)) = authority.strip_prefix('[').and_then(|r| r.split_once(']')) {
        let port = tail.strip_prefix(':').and_then(|p| p.parse().ok());
        return (format!("[{inside}]"), port);
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => p
            .parse()
            .map_or_else(|_| (authority.to_owned(), None), |port| (h.to_owned(), Some(port))),
        None => (authority.to_owned(), None),
    }
}

/// A signed PUT, ready for whatever transport the platform provides.
#[derive(Debug, Clone)]
pub struct SignedPut {
    /// Where to open the connection.
    pub endpoint: Endpoint,
    /// Request path, already percent-encoded: `/<bucket>/<key>`.
    pub canonical_uri: String,
    /// Headers to send, in order. `Host` is not included: every HTTP client
    /// sets it from the connection, and sending it twice is how you get a
    /// signature mismatch.
    pub headers: Vec<(String, String)>,
}

/// Sign a PUT of `payload` to `<bucket>/<key>`.
///
/// The timestamps are parameters rather than read from the clock inside, which
/// is what makes the whole thing testable against a fixed vector. Call
/// [`now_timestamps`] for the real pair.
#[must_use]
pub fn sign_put(
    target: &S3Target<'_>,
    key: &str,
    content_type: &str,
    payload: &[u8],
    amz_date: &str,
    date_stamp: &str,
) -> SignedPut {
    let endpoint = Endpoint::parse(target.endpoint);
    let host = endpoint.authority();
    let canonical_uri = format!("/{}/{}", uri_encode(target.bucket), uri_encode(key));
    let payload_hash = sha256_hex(payload);

    // The canonical request, byte for byte as SigV4 defines it. The empty line
    // after the headers block is the (absent) query string; the blank line
    // before the signed-header list is part of the format, not a typo.
    let canonical_headers = format!(
        "content-type:{content_type}\nhost:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
    );
    let canonical_request =
        format!("PUT\n{canonical_uri}\n\n{canonical_headers}\n{SIGNED_HEADERS}\n{payload_hash}");
    let scope = format!("{date_stamp}/{}/{SERVICE}/aws4_request", target.region);
    let string_to_sign = format!(
        "{ALGORITHM}\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = hex(&hmac(
        &signing_key(target.secret_access_key, date_stamp, target.region),
        string_to_sign.as_bytes(),
    ));
    let authorization = format!(
        "{ALGORITHM} Credential={}/{scope}, SignedHeaders={SIGNED_HEADERS}, Signature={signature}",
        target.access_key_id
    );

    SignedPut {
        endpoint,
        canonical_uri,
        headers: vec![
            ("Content-Type".to_owned(), content_type.to_owned()),
            ("x-amz-content-sha256".to_owned(), payload_hash),
            ("x-amz-date".to_owned(), amz_date.to_owned()),
            ("Authorization".to_owned(), authorization),
        ],
    }
}

/// Public URL an uploaded object will be readable at.
#[must_use]
pub fn object_url(public_url: &str, key: &str) -> String {
    format!("{}/{key}", public_url.trim_end_matches('/'))
}

/// `(amz_date, date_stamp)` in UTC, e.g. `("20260903T143210Z", "20260903")`.
#[must_use]
pub fn now_timestamps() -> (String, String) {
    let now = chrono::Utc::now();
    (
        now.format("%Y%m%dT%H%M%SZ").to_string(),
        now.format("%Y%m%d").to_string(),
    )
}

/// Pull the human-readable reason out of an S3 error document, preferring
/// `<Message>` over the bare `<Code>`.
#[must_use]
pub fn s3_error_message(body: &str) -> Option<String> {
    for tag in ["Message", "Code"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        if let Some(start) = body.find(&open) {
            let from = start + open.len();
            if let Some(rel) = body[from..].find(&close) {
                let msg = body[from..from + rel].trim();
                if !msg.is_empty() {
                    return Some(msg.to_owned());
                }
            }
        }
    }
    None
}

/// Path component of a URL, for a plain GET (the update feed, the download).
#[must_use]
pub fn path_of(url: &str) -> String {
    let e = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    e.find('/').map_or_else(|| "/".to_owned(), |i| e[i..].to_owned())
}

// ─────── primitives ───────

fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hmac(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(msg);
    mac.finalize().into_bytes().to_vec()
}

fn signing_key(secret: &str, date_stamp: &str, region: &str) -> Vec<u8> {
    let k_date = hmac(format!("AWS4{secret}").as_bytes(), date_stamp.as_bytes());
    let k_region = hmac(&k_date, region.as_bytes());
    let k_service = hmac(&k_region, SERVICE.as_bytes());
    hmac(&k_service, b"aws4_request")
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Percent-encode everything outside RFC 3986's unreserved set. SigV4 requires
/// `/` itself to be encoded inside a path segment, which is why this is not the
/// same as a general URL path encoder.
fn uri_encode(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target<'a>(endpoint: &'a str, region: &'a str) -> S3Target<'a> {
        S3Target {
            endpoint,
            region,
            access_key_id: "AKIAIOSFODNN7EXAMPLE",
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            bucket: "shots",
            public_url: "https://cdn.example.com",
        }
    }

    fn header<'a>(s: &'a SignedPut, name: &str) -> &'a str {
        s.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map_or_else(|| panic!("header {name} missing"), |(_, v)| v.as_str())
    }

    // ─────── primitives against published vectors ───────

    #[test]
    fn signing_key_matches_the_aws_reference_vector() {
        // docs.aws.amazon.com, "derive-signing-key": secret
        // wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY, date 20150830,
        // region us-east-1, service iam. An independent oracle, unlike the
        // frozen signature below.
        let k_date = hmac(b"AWS4wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", b"20150830");
        let k_region = hmac(&k_date, b"us-east-1");
        let k_service = hmac(&k_region, b"iam");
        assert_eq!(
            hex(&hmac(&k_service, b"aws4_request")),
            "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9"
        );
    }

    #[test]
    fn sha256_matches_the_empty_string_digest() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hex_is_lowercase_and_zero_padded() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
    }

    #[test]
    fn uri_encode_passes_unreserved_and_escapes_everything_else() {
        assert_eq!(uri_encode("clipo-2026.png"), "clipo-2026.png");
        assert_eq!(uri_encode("a b/c"), "a%20b%2Fc"); // SigV4 encodes / in a segment
        assert_eq!(uri_encode("ação.png"), "a%C3%A7%C3%A3o.png"); // per-byte, not per-char
    }

    // ─────── endpoint resolution ───────

    #[test]
    fn endpoint_defaults_match_the_hosted_providers() {
        let r2 = Endpoint::parse("https://abc123.r2.cloudflarestorage.com");
        assert_eq!(
            r2,
            Endpoint {
                secure: true,
                host: "abc123.r2.cloudflarestorage.com".into(),
                port: 443
            }
        );
        // 443 is the https default, so it stays out of the Host header — which
        // is what keeps this byte-identical to the old host_of() behaviour for
        // every provider Clipo has actually talked to.
        assert_eq!(r2.authority(), "abc123.r2.cloudflarestorage.com");

        // A bare host is assumed https: every hosted provider is.
        assert_eq!(Endpoint::parse("s3.example.com"), Endpoint {
            secure: true,
            host: "s3.example.com".into(),
            port: 443
        });

        // A trailing path is not part of the authority.
        assert_eq!(Endpoint::parse("https://s3.example.com/ignored").host, "s3.example.com");
    }

    #[test]
    fn endpoint_keeps_an_explicit_port_and_scheme() {
        // The case the old code got wrong: this used to become a DNS lookup for
        // the hostname "localhost:9000", over TLS, on port 443.
        let minio = Endpoint::parse("http://localhost:9000");
        assert_eq!(minio, Endpoint { secure: false, host: "localhost".into(), port: 9000 });
        // Non-default port, so it belongs in the signed Host header.
        assert_eq!(minio.authority(), "localhost:9000");

        assert_eq!(Endpoint::parse("https://s3.internal:8443").port, 8443);
        // An explicit default port is still elided from the authority.
        assert_eq!(Endpoint::parse("http://example.com:80").authority(), "example.com");
    }

    #[test]
    fn endpoint_handles_ipv6_and_junk_ports() {
        let v6 = Endpoint::parse("http://[::1]:9000");
        assert_eq!(v6.host, "[::1]");
        assert_eq!(v6.port, 9000);
        assert_eq!(Endpoint::parse("https://[fe80::1]").host, "[fe80::1]");
        // A colon group that is not a number is part of the host, not a
        // silently discarded port.
        assert_eq!(Endpoint::parse("https://host:notaport").host, "host:notaport");
    }

    // ─────── the canonical request ───────

    #[test]
    fn signed_put_produces_the_four_headers_in_order() {
        let t = target("https://abc.r2.cloudflarestorage.com", "auto");
        let s = sign_put(&t, "clipo-1.png", "image/png", b"pixels", "20260903T101500Z", "20260903");

        let names: Vec<&str> = s.headers.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            names,
            ["Content-Type", "x-amz-content-sha256", "x-amz-date", "Authorization"]
        );
        // Host is deliberately absent: the transport sets it, and sending it
        // twice is a signature mismatch.
        assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("host")));

        assert_eq!(header(&s, "x-amz-content-sha256"), sha256_hex(b"pixels"));
        assert_eq!(header(&s, "x-amz-date"), "20260903T101500Z");
        assert_eq!(s.canonical_uri, "/shots/clipo-1.png");
    }

    #[test]
    fn authorization_carries_the_scope_and_signed_header_list() {
        let t = target("https://abc.r2.cloudflarestorage.com", "auto");
        let s = sign_put(&t, "a.png", "image/png", b"", "20260903T101500Z", "20260903");
        let auth = header(&s, "Authorization");

        assert!(auth.starts_with("AWS4-HMAC-SHA256 "), "{auth}");
        assert!(auth.contains("Credential=AKIAIOSFODNN7EXAMPLE/20260903/auto/s3/aws4_request"), "{auth}");
        assert!(auth.contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date"), "{auth}");
        // 64 lowercase hex characters, and nothing after them.
        let sig = auth.rsplit("Signature=").next().expect("a signature");
        assert_eq!(sig.len(), 64, "{sig}");
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{sig}");
    }

    #[test]
    fn a_key_needing_escapes_is_encoded_in_the_path() {
        let t = target("https://abc.r2.cloudflarestorage.com", "auto");
        let s = sign_put(&t, "my shot (1).png", "image/png", b"", "20260903T101500Z", "20260903");
        assert_eq!(s.canonical_uri, "/shots/my%20shot%20%281%29.png");
    }

    #[test]
    fn the_signature_changes_with_every_signed_input() {
        let t = target("https://abc.r2.cloudflarestorage.com", "auto");
        let base = sign_put(&t, "a.png", "image/png", b"one", "20260903T101500Z", "20260903");
        let sig = |s: &SignedPut| header(s, "Authorization").to_owned();

        // Each of these participates in the canonical request, so each must
        // move the signature. A stale one would mean a field silently dropped
        // out of the signing input.
        assert_ne!(sig(&base), sig(&sign_put(&t, "b.png", "image/png", b"one", "20260903T101500Z", "20260903")));
        assert_ne!(sig(&base), sig(&sign_put(&t, "a.png", "image/jpeg", b"one", "20260903T101500Z", "20260903")));
        assert_ne!(sig(&base), sig(&sign_put(&t, "a.png", "image/png", b"two", "20260903T101500Z", "20260903")));
        assert_ne!(sig(&base), sig(&sign_put(&t, "a.png", "image/png", b"one", "20260903T101501Z", "20260903")));
        // The host is signed, so two endpoints never share a signature.
        let other = target("https://s3.us-east-1.amazonaws.com", "auto");
        assert_ne!(sig(&base), sig(&sign_put(&other, "a.png", "image/png", b"one", "20260903T101500Z", "20260903")));
    }

    #[test]
    fn signing_is_deterministic() {
        let t = target("https://abc.r2.cloudflarestorage.com", "auto");
        let a = sign_put(&t, "a.png", "image/png", b"x", "20260903T101500Z", "20260903");
        let b = sign_put(&t, "a.png", "image/png", b"x", "20260903T101500Z", "20260903");
        assert_eq!(header(&a, "Authorization"), header(&b, "Authorization"));
    }

    /// The signing sequence exactly as it stood inline in `upload::upload`
    /// before the extraction, with only the clock lifted out into parameters.
    /// Kept verbatim on purpose — it is the oracle for the test below, so it
    /// must not be "cleaned up" to look like the new code.
    fn legacy_authorization(
        target: &S3Target<'_>,
        key: &str,
        content_type: &str,
        bytes: &[u8],
        amz_date: &str,
        date_stamp: &str,
    ) -> String {
        fn host_of(endpoint: &str) -> String {
            let e = endpoint
                .strip_prefix("https://")
                .or_else(|| endpoint.strip_prefix("http://"))
                .unwrap_or(endpoint);
            e.split('/').next().unwrap_or(e).to_owned()
        }

        let host = host_of(target.endpoint);
        let canonical_uri = format!("/{}/{}", uri_encode(target.bucket), uri_encode(key));
        let payload_hash = sha256_hex(bytes);
        let canonical_headers = format!(
            "content-type:{content_type}\nhost:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
        );
        let signed_headers = "content-type;host;x-amz-content-sha256;x-amz-date";
        let canonical_request =
            format!("PUT\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
        let scope = format!("{date_stamp}/{}/{SERVICE}/aws4_request", target.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );
        let signing_key = signing_key(target.secret_access_key, date_stamp, target.region);
        let signature = hex(&hmac(&signing_key, string_to_sign.as_bytes()));
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            target.access_key_id
        )
    }

    #[test]
    fn extraction_signs_identically_to_the_code_it_replaced() {
        // The point of the whole crate is that upload behaviour did not change.
        // Every endpoint here resolves to a default port, which is every
        // endpoint Clipo has ever successfully talked to, so old and new must
        // agree byte for byte.
        let cases = [
            ("https://abc123.r2.cloudflarestorage.com", "auto", "clipo-1.png", "image/png", &b"pixels"[..]),
            ("https://s3.us-east-1.amazonaws.com", "us-east-1", "a.mp4", "video/mp4", &b""[..]),
            ("s3.example.com", "eu-west-1", "my shot (1).png", "image/jpeg", &b"\x00\xff\x10"[..]),
            ("https://s3.example.com/ignored/path", "us-east-2", "ação.png", "image/png", &b"x"[..]),
        ];
        for (endpoint, region, key, ctype, payload) in cases {
            let t = target(endpoint, region);
            let new = sign_put(&t, key, ctype, payload, "20260903T101500Z", "20260903");
            let old = legacy_authorization(&t, key, ctype, payload, "20260903T101500Z", "20260903");
            assert_eq!(header(&new, "Authorization"), old, "endpoint {endpoint}");
        }
    }

    #[test]
    fn the_only_intended_divergence_is_a_non_default_port() {
        // A port in the endpoint is where old and new deliberately differ: the
        // old code signed "localhost:9000" as the host and then tried to
        // *resolve* that whole string over TLS on 443. The signature it
        // produced was arguably right; the connection could never be made. The
        // new code signs the same authority and connects where it says.
        let t = target("http://localhost:9000", "us-east-1");
        let s = sign_put(&t, "a.png", "image/png", b"x", "20260903T101500Z", "20260903");
        let old = legacy_authorization(&t, "a.png", "image/png", b"x", "20260903T101500Z", "20260903");

        // Same signed host, so the signatures still agree...
        assert_eq!(header(&s, "Authorization"), old);
        // ...but now the transport is told the truth about where to go.
        assert_eq!(s.endpoint.host, "localhost");
        assert_eq!(s.endpoint.port, 9000);
        assert!(!s.endpoint.secure);
    }

    // ─────── responses and URLs ───────

    #[test]
    fn s3_error_message_prefers_message_then_falls_back_to_code() {
        let xml = "<?xml version=\"1.0\"?><Error><Code>NoSuchBucket</Code>\
                   <Message>The specified bucket does not exist.</Message></Error>";
        assert_eq!(s3_error_message(xml).as_deref(), Some("The specified bucket does not exist."));
        assert_eq!(
            s3_error_message("<Error><Code>AccessDenied</Code></Error>").as_deref(),
            Some("AccessDenied")
        );
        assert_eq!(s3_error_message("<Error><Message>  </Message></Error>"), None);
        assert_eq!(s3_error_message("not xml"), None);
        assert_eq!(s3_error_message(""), None);
    }

    #[test]
    fn object_url_joins_with_exactly_one_slash() {
        assert_eq!(object_url("https://cdn.example.com", "a.png"), "https://cdn.example.com/a.png");
        assert_eq!(object_url("https://cdn.example.com/", "a.png"), "https://cdn.example.com/a.png");
        assert_eq!(object_url("https://cdn.example.com///", "a.png"), "https://cdn.example.com/a.png");
    }

    #[test]
    fn path_of_extracts_the_request_path() {
        assert_eq!(path_of("https://github.com/o/r/releases/latest.json"), "/o/r/releases/latest.json");
        assert_eq!(path_of("https://example.com"), "/");
        assert_eq!(path_of("http://example.com/a?b=c"), "/a?b=c");
    }

    #[test]
    fn now_timestamps_have_the_shape_sigv4_wants() {
        let (amz, stamp) = now_timestamps();
        assert_eq!(amz.len(), 16, "{amz}");
        assert!(amz.ends_with('Z') && amz.as_bytes()[8] == b'T', "{amz}");
        assert_eq!(stamp.len(), 8, "{stamp}");
        // The stamp is the date half of amz_date — they must agree, or the
        // credential scope and the signed date disagree and every PUT 403s.
        assert_eq!(&amz[..8], stamp);
        assert!(stamp.chars().all(|c| c.is_ascii_digit()), "{stamp}");
    }
}
