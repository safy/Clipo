//! WinHTTP transport for the bring-your-own-keys S3 / R2 upload.
//!
//! The signing moved to the `clipo-net` crate, which is platform-free and
//! carries the tests: this file is now only sockets. That split is what lets
//! the canonical-request construction be exercised without a network and a
//! Windows box — a signature that differs from the server's by one newline
//! comes back as a 403 with no hint, so it is the half worth testing.
//!
//! Bring-your-own-keys: every credential lives in the user's settings, never
//! embedded in the binary. Returns the public URL of the stored object.

use std::ffi::c_void;
use std::ptr;

use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WinHttpWriteData, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use clipo_net::Endpoint;
// Re-exported so `settings.rs` keeps constructing `upload::S3Target` unchanged.
pub use clipo_net::S3Target;

const USER_AGENT: &str = "Clipo/0.1 (+https://github.com/0hgawa/Clipo)";
const CHUNK: usize = 64 * 1024;

const DNS_TIMEOUT_MS: i32 = 10_000;
const CONNECT_TIMEOUT_MS: i32 = 15_000;
const SEND_TIMEOUT_MS: i32 = 90_000;
const RECEIVE_TIMEOUT_MS: i32 = 30_000;

#[derive(Debug, Error)]
pub enum UploadError {
    #[error("winhttp: {0}")]
    WinHttp(String),
    #[error("upload rejected (HTTP {status}): {body}")]
    Rejected { status: u32, body: String },
    #[error("response not utf-8")]
    NotUtf8,
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void, what: &'static str) -> Result<Self, UploadError> {
        if raw.is_null() {
            return Err(UploadError::WinHttp(format!("{what} returned null")));
        }
        Ok(Self(raw))
    }

    const fn raw(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a handle WinHTTP returned (non-null, checked in
        // `Handle::new`) and is closed exactly once — Drop runs once per Handle.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// PUT `bytes` to `<bucket>/<key>`, signed with SigV4. Returns the public URL
/// (`<public_url>/<key>`). Blocking — call from a worker thread.
pub fn upload(
    target: &S3Target<'_>,
    bytes: &[u8],
    key: &str,
    content_type: &str,
) -> Result<String, UploadError> {
    let (amz_date, date_stamp) = clipo_net::now_timestamps();
    let signed = clipo_net::sign_put(target, key, content_type, bytes, &amz_date, &date_stamp);

    let user_agent = wide(USER_AGENT);
    let session = Handle::new(
        // SAFETY: `user_agent` is a NUL-terminated UTF-16 buffer that outlives
        // the call; the remaining arguments are null or constants.
        unsafe {
            WinHttpOpen(
                PCWSTR(user_agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "WinHttpOpen",
    )?;
    // SAFETY: `session` is a live, non-null WinHTTP handle; the timeouts are
    // plain integers.
    unsafe {
        WinHttpSetTimeouts(
            session.raw(),
            DNS_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            RECEIVE_TIMEOUT_MS,
        )
    }
    .map_err(|e| UploadError::WinHttp(format!("SetTimeouts: {e}")))?;

    // The host, port and scheme all come from the resolved endpoint now. This
    // used to be the hostname string with a hardcoded 443 and an unconditional
    // TLS flag, which is right by luck for R2 and AWS and wrong for the
    // self-hosted S3 the settings screen offers: `http://localhost:9000`
    // became a DNS lookup for the host "localhost:9000" over TLS on 443.
    let host_wide = wide(&signed.endpoint.host);
    let connection = Handle::new(
        // SAFETY: `session` is live; `host_wide` is a NUL-terminated UTF-16
        // buffer that outlives the call.
        unsafe {
            WinHttpConnect(
                session.raw(),
                PCWSTR(host_wide.as_ptr()),
                signed.endpoint.port,
                0,
            )
        },
        "WinHttpConnect",
    )?;

    let path_wide = wide(&signed.canonical_uri);
    let verb_wide = wide("PUT");
    let request = Handle::new(
        // SAFETY: `connection` is live; `verb_wide`/`path_wide` are NUL-
        // terminated UTF-16 buffers that outlive the call; the rest is null/flags.
        unsafe {
            WinHttpOpenRequest(
                connection.raw(),
                PCWSTR(verb_wide.as_ptr()),
                PCWSTR(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null_mut(),
                secure_flag(signed.endpoint.secure),
            )
        },
        "WinHttpOpenRequest",
    )?;

    // Order matters only in that Authorization must be computed over exactly
    // these values; clipo-net returns them already in signing order.
    for (name, value) in &signed.headers {
        add_header(&request, &format!("{name}: {value}"))?;
    }

    let total_len = u32::try_from(bytes.len())
        .map_err(|_| UploadError::WinHttp("body larger than 4 GiB".into()))?;
    // SAFETY: `request` is live; no optional buffers are passed (`None`), only
    // the body length that follows via WriteData.
    unsafe { WinHttpSendRequest(request.raw(), None, None, 0, total_len, 0) }
        .map_err(|e| UploadError::WinHttp(format!("SendRequest: {e}")))?;
    for chunk in bytes.chunks(CHUNK) {
        write_all(&request, chunk)?;
    }
    // SAFETY: `request` is a live request handle; the reserved pointer is null
    // as the API requires.
    unsafe { WinHttpReceiveResponse(request.raw(), ptr::null_mut()) }
        .map_err(|e| UploadError::WinHttp(format!("ReceiveResponse: {e}")))?;

    let status = status_code(&request)?;
    if status == 200 || status == 204 {
        Ok(clipo_net::object_url(target.public_url, key))
    } else {
        let raw = read_response_bytes(&request, 16 * 1024).unwrap_or_default();
        let body = String::from_utf8_lossy(&raw).into_owned();
        let detail = clipo_net::s3_error_message(&body).unwrap_or(body);
        Err(UploadError::Rejected { status, body: detail })
    }
}

/// WinHTTP's per-request TLS flag. Absent (rather than a distinct "plain HTTP"
/// flag) is what selects cleartext, so the else arm is the type's zero value.
fn secure_flag(secure: bool) -> WINHTTP_OPEN_REQUEST_FLAGS {
    if secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS::default()
    }
}

/// Plain HTTPS GET as text (follows redirects automatically; 16 KiB cap).
/// Used by the update check. Blocking — call from a worker thread.
pub fn get(url: &str) -> Result<String, UploadError> {
    String::from_utf8(http_get_bytes(url, 16 * 1024)?).map_err(|_| UploadError::NotUtf8)
}

/// Download `url` as raw bytes (the update `clipo.exe`; 256 MiB ceiling). Follows
/// the GitHub release redirect automatically. Blocking — call from a worker.
pub fn download(url: &str) -> Result<Vec<u8>, UploadError> {
    http_get_bytes(url, 256 * 1024 * 1024)
}

fn http_get_bytes(url: &str, max: usize) -> Result<Vec<u8>, UploadError> {
    let endpoint = Endpoint::parse(url);
    let path = clipo_net::path_of(url);
    let user_agent = wide(USER_AGENT);
    let session = Handle::new(
        // SAFETY: `user_agent` is a NUL-terminated UTF-16 buffer that outlives
        // the call; the remaining arguments are null or constants.
        unsafe {
            WinHttpOpen(
                PCWSTR(user_agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "WinHttpOpen",
    )?;
    // SAFETY: `session` is a live, non-null WinHTTP handle; the timeouts are
    // plain integers.
    unsafe {
        WinHttpSetTimeouts(
            session.raw(),
            DNS_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            RECEIVE_TIMEOUT_MS,
        )
    }
    .map_err(|e| UploadError::WinHttp(format!("SetTimeouts: {e}")))?;

    let host_wide = wide(&endpoint.host);
    let connection = Handle::new(
        // SAFETY: `session` is live; `host_wide` is a NUL-terminated UTF-16
        // buffer that outlives the call.
        unsafe { WinHttpConnect(session.raw(), PCWSTR(host_wide.as_ptr()), endpoint.port, 0) },
        "WinHttpConnect",
    )?;
    let path_wide = wide(&path);
    let verb_wide = wide("GET");
    let request = Handle::new(
        // SAFETY: `connection` is live; `verb_wide`/`path_wide` are NUL-
        // terminated UTF-16 buffers that outlive the call; the rest is null/flags.
        unsafe {
            WinHttpOpenRequest(
                connection.raw(),
                PCWSTR(verb_wide.as_ptr()),
                PCWSTR(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null_mut(),
                secure_flag(endpoint.secure),
            )
        },
        "WinHttpOpenRequest",
    )?;
    // SAFETY: `request` is live; a GET carries no body (all lengths 0, no buffers).
    unsafe { WinHttpSendRequest(request.raw(), None, None, 0, 0, 0) }
        .map_err(|e| UploadError::WinHttp(format!("SendRequest: {e}")))?;
    // SAFETY: `request` is a live request handle; the reserved pointer is null
    // as the API requires.
    unsafe { WinHttpReceiveResponse(request.raw(), ptr::null_mut()) }
        .map_err(|e| UploadError::WinHttp(format!("ReceiveResponse: {e}")))?;
    let status = status_code(&request)?;
    let body = read_response_bytes(&request, max).unwrap_or_default();
    if status == 200 {
        Ok(body)
    } else {
        Err(UploadError::Rejected { status, body: String::from_utf8_lossy(&body).into_owned() })
    }
}
fn add_header(request: &Handle, header: &str) -> Result<(), UploadError> {
    let header_wide = wide(header);
    // SAFETY: `request` is live; the header slice (without the trailing NUL)
    // points into `header_wide`, which outlives the call.
    unsafe {
        WinHttpAddRequestHeaders(
            request.raw(),
            &header_wide[..header_wide.len() - 1],
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        )
    }
    .map_err(|e| UploadError::WinHttp(format!("AddRequestHeaders: {e}")))
}

fn write_all(request: &Handle, data: &[u8]) -> Result<(), UploadError> {
    let mut written: u32 = 0;
    let len =
        u32::try_from(data.len()).map_err(|_| UploadError::WinHttp("write chunk > 4 GiB".into()))?;
    // SAFETY: `request` is live; `data` outlives the call and `len` is its exact
    // length; `written` is a valid out-pointer.
    unsafe {
        WinHttpWriteData(
            request.raw(),
            Some(data.as_ptr().cast()),
            len,
            &raw mut written,
        )
    }
    .map_err(|e| UploadError::WinHttp(format!("WriteData: {e}")))?;
    if written != len {
        return Err(UploadError::WinHttp(format!(
            "WriteData short: {written}/{len}"
        )));
    }
    Ok(())
}

fn status_code(request: &Handle) -> Result<u32, UploadError> {
    let mut code: u32 = 0;
    let mut size = u32::try_from(std::mem::size_of::<u32>()).expect("size_of u32 fits u32");
    // SAFETY: `request` is live; `code`/`size` are valid out-pointers sized for a
    // u32 (NUMBER flag) and the header-name pointer is null for a status query.
    unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(std::ptr::from_mut(&mut code).cast()),
            &raw mut size,
            ptr::null_mut(),
        )
    }
    .map_err(|e| UploadError::WinHttp(format!("QueryHeaders status: {e}")))?;
    Ok(code)
}

fn read_response_bytes(request: &Handle, max: usize) -> Result<Vec<u8>, UploadError> {
    let mut buf: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0u8; 4096];
    loop {
        let mut available: u32 = 0;
        // SAFETY: `request` is live; `available` is a valid out-pointer.
        unsafe { WinHttpQueryDataAvailable(request.raw(), &raw mut available) }
            .map_err(|e| UploadError::WinHttp(format!("QueryDataAvailable: {e}")))?;
        if available == 0 {
            break;
        }
        let want = (available as usize).min(chunk.len());
        let mut read: u32 = 0;
        let want_u32 = u32::try_from(want).expect("want <= chunk.len() <= u32::MAX");
        // SAFETY: `request` is live; `chunk` is a valid buffer of `want_u32`
        // bytes and `read` is a valid out-pointer.
        unsafe { WinHttpReadData(request.raw(), chunk.as_mut_ptr().cast(), want_u32, &raw mut read) }
            .map_err(|e| UploadError::WinHttp(format!("ReadData: {e}")))?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read as usize]);
        if buf.len() > max {
            break;
        }
    }
    Ok(buf)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
