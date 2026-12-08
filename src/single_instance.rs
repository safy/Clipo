//! Single-instance guard.
//!
//! A tray-resident app must not stack copies: clicking the exe or its shortcut
//! while Clipo is already running should reuse the live instance, not spawn a
//! new one. The mechanism is a Windows named pipe.
//!
//! The first launch owns the pipe. A later launch connects, forwards its
//! argument (a media path, or empty for "just show the menu") and waits for the
//! owner's UI thread to acknowledge that it ran. No acknowledgement means that
//! thread is wedged: the owner is terminated and we take the pipe ourselves.
//! Without that probe a hung instance left Clipo unlaunchable — the zombie kept
//! the pipe, so every later launch forwarded into the void and exited silently.

use std::io::{Read as _, Write as _};
use std::os::windows::io::AsRawHandle as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

/// How long each side waits for the owner's UI thread to run the forwarded
/// handler. Deliberately generous: a healthy owner answers in milliseconds, and
/// the cost of guessing wrong is killing a live instance. Both sides use it, so
/// whichever gives up first the verdict is the same.
pub const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Written back once the owner's UI thread has actually run the handler.
const ACK: u8 = 1;

/// Terminates the forwarded argument. It is what makes a bare relaunch (empty
/// argument) still put a byte on the wire: without it the owner would block in
/// `ReadFile` waiting for data while the relaunch blocks waiting for the ack,
/// and that circular wait would look exactly like a wedged owner.
const EOM: u8 = b'\n';

/// Attempts (spaced by `CLAIM_RETRY_DELAY`) to own a pipe the previous holder is
/// still releasing — after a self-update relaunch, or an instance we just killed.
const CLAIM_ATTEMPTS: u32 = 20;
const CLAIM_RETRY_DELAY: Duration = Duration::from_millis(150);

/// Set while the UI thread is parked in a modal native dialog.
static UI_MODAL: AtomicBool = AtomicBool::new(false);

/// Whether the UI thread is parked in a modal dialog right now. A relaunch's
/// work is still queued for it and runs when the dialog closes; this only says
/// "don't wait for the answer", so an open folder picker is never mistaken for
/// a wedged UI thread and a live instance killed over it.
#[must_use]
pub fn ui_is_modal() -> bool {
    UI_MODAL.load(Ordering::Acquire)
}

/// Marks the UI thread as deliberately blocked for as long as this guard lives.
pub struct ModalGuard;

impl ModalGuard {
    #[must_use]
    pub fn enter() -> Self {
        UI_MODAL.store(true, Ordering::Release);
        Self
    }
}

impl Drop for ModalGuard {
    fn drop(&mut self) {
        UI_MODAL.store(false, Ordering::Release);
    }
}

/// Pipe names are machine-global, so namespace by user to avoid colliding with
/// another account's Clipo on the same PC.
fn pipe_path() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    format!(r"\\.\pipe\Clipo.SingleInstance.{user}")
}

pub enum Instance {
    /// We are the first launch; own the pipe and serve later launches.
    Primary(Server),
    /// Another instance is running; our arg was forwarded — the caller exits.
    Secondary,
}

/// Owns the listening end of the pipe. Created by [`acquire`], consumed by
/// [`Server::run`].
pub struct Server {
    pipe: HANDLE,
}

/// Carries the raw pipe handle across the thread boundary. The handle is owned
/// exclusively by the listener thread, so moving it is sound.
struct PipeHandle(HANDLE);
unsafe impl Send for PipeHandle {}

/// What happened when a relaunch handed its argument to the live owner.
enum Forwarded {
    /// The owner's UI thread ran the handler — our job is done, exit quietly.
    Acked,
    /// No acknowledgement: that UI thread is wedged. Carries the owner's pid.
    Wedged(u32),
    /// The pipe couldn't be opened at all — nobody to talk to, try owning it.
    Unreachable,
}

/// Try to own the single-instance pipe. `Some` → we're the primary; `None` →
/// another instance already holds it.
fn create_pipe() -> Option<HANDLE> {
    let path = pipe_path();
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // FILE_FLAG_FIRST_PIPE_INSTANCE makes this fail if the pipe already exists,
    // so the create itself is the lock — no separate mutex needed. Duplex so the
    // owner can acknowledge a forwarded launch.
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call;
    // the remaining arguments are sizes/flags with no pointers.
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,    // one instance, reused for the (rare, sequential) relaunches
            16,   // out buffer (one ack byte)
            4096, // in buffer
            0,    // default timeout
            None,
        )
    };
    (pipe != INVALID_HANDLE_VALUE).then_some(pipe)
}

/// Own the pipe, retrying while a previous holder finishes releasing it.
fn claim_pipe(attempts: u32) -> Option<HANDLE> {
    for i in 0..attempts {
        if i > 0 {
            thread::sleep(CLAIM_RETRY_DELAY);
        }
        if let Some(pipe) = create_pipe() {
            return Some(pipe);
        }
    }
    None
}

/// The pid on the other end of `pipe` — who we replace if it turns out wedged.
fn server_pid(pipe: &std::fs::File) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: `pipe` owns a live handle for the whole call; the API only writes
    // the out-param.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &raw mut pid) }.ok()?;
    (pid != 0).then_some(pid)
}

/// Kill a wedged owner so its pipe — and its dead tray icon — go away.
fn terminate(pid: u32) {
    // SAFETY: both calls take the handle opened here; failure is tolerated, the
    // process may have died on its own between the probe and now.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return;
        };
        let _ = TerminateProcess(process, 1);
        let _ = CloseHandle(process);
    }
}

/// Hand `arg` to the live owner and wait for its UI thread to confirm it ran.
/// The write/read pair runs on a scratch thread so a wedged owner can't make us
/// inherit its hang; on timeout that thread is abandoned, and terminating the
/// owner is what releases it.
fn forward(path: &str, arg: &str) -> Forwarded {
    let Ok(mut pipe) = std::fs::OpenOptions::new().read(true).write(true).open(path) else {
        return Forwarded::Unreachable;
    };
    // Resolved before the handshake, so an owner that never answers can still be
    // identified. `None` only means we have nobody to replace — the argument is
    // handed over either way.
    let pid = server_pid(&pipe);
    if let Some(pid) = pid {
        // SAFETY: pid is the server on this connection. The shell-launched
        // process transfers any foreground permission it has to that server.
        let _ = unsafe { AllowSetForegroundWindow(pid) };
    }
    let (tx, rx) = mpsc::sync_channel(1);
    // One write, so the owner's single ReadFile gets the whole message.
    let mut payload = Vec::with_capacity(arg.len() + 1);
    payload.extend_from_slice(arg.as_bytes());
    payload.push(EOM);
    thread::spawn(move || {
        let mut ack = [0u8; 1];
        let acked =
            pipe.write_all(&payload).is_ok() && pipe.read_exact(&mut ack).is_ok() && ack[0] == ACK;
        let _ = tx.send(acked);
    });
    match (rx.recv_timeout(ACK_TIMEOUT), pid) {
        (Ok(true), _) => Forwarded::Acked,
        // No ack: the owner hung up without one (its UI thread never ran the
        // handler) or never answered at all. Same verdict either way, so the two
        // sides' timeouts cannot race into different conclusions.
        (_, Some(pid)) => Forwarded::Wedged(pid),
        (_, None) => Forwarded::Unreachable,
    }
}

/// Become the primary instance, or — if a live one already exists — forward
/// `arg` to it and report [`Instance::Secondary`] so the caller can exit. An
/// owner whose UI thread no longer answers is replaced instead of deferred to.
#[must_use]
pub fn acquire(arg: &str) -> Instance {
    if let Some(pipe) = create_pipe() {
        return Instance::Primary(Server { pipe });
    }
    let attempts = match forward(&pipe_path(), arg) {
        Forwarded::Acked => return Instance::Secondary,
        Forwarded::Wedged(pid) => {
            tracing::warn!(pid, "primary instance stopped responding; replacing it");
            terminate(pid);
            CLAIM_ATTEMPTS
        }
        // Nobody answered the door; the owner may simply be on its way out.
        Forwarded::Unreachable => 1,
    };
    claim_pipe(attempts).map_or(Instance::Secondary, |pipe| Instance::Primary(Server { pipe }))
}

/// The relaunch right after a self-update: the prior instance is exiting and
/// about to release the pipe, so retry owning it for a short window before
/// falling back to the normal forward-and-exit. Without this the fresh build
/// could race the old one, lose, and exit — leaving no instance running.
#[must_use]
pub fn acquire_after_update(arg: &str) -> Instance {
    claim_pipe(CLAIM_ATTEMPTS).map_or_else(
        || acquire(arg),
        |pipe| Instance::Primary(Server { pipe }),
    )
}

impl Server {
    /// Spawn the listener. For every later launch, `on_msg` runs on the listener
    /// thread with the forwarded argument; it should hop to the UI thread and
    /// report whether that thread actually ran it. Only a `true` is acknowledged
    /// — that silence is exactly what lets a relaunch detect a wedged owner.
    pub fn run(self, on_msg: impl Fn(String) -> bool + Send + 'static) {
        let handle = PipeHandle(self.pipe);
        thread::spawn(move || {
            // Bind the whole wrapper (not the `.0` field) so the closure captures
            // the Send `PipeHandle`, not the bare non-Send HANDLE.
            let handle = handle;
            let pipe = handle.0;
            loop {
                // SAFETY: `pipe` is the valid handle from `acquire`, owned solely
                // by this thread; ConnectNamedPipe only waits for a client.
                let connected = unsafe { ConnectNamedPipe(pipe, None) };
                // ERROR_PIPE_CONNECTED means a client beat us here — still fine.
                if connected.is_err() && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
                    // SAFETY: same valid, thread-owned handle.
                    unsafe {
                        let _ = DisconnectNamedPipe(pipe);
                    }
                    continue;
                }
                let mut buf = [0u8; 4096];
                let mut read = 0u32;
                // SAFETY: `buf`/`read` are live stack locals; the handle is valid.
                let ok = unsafe { ReadFile(pipe, Some(&mut buf), Some(&raw mut read), None) };
                if ok.is_ok() {
                    let msg = String::from_utf8_lossy(&buf[..read as usize])
                        .trim_end_matches(EOM as char)
                        .to_owned();
                    if on_msg(msg) {
                        // SAFETY: same valid handle; the ack write and its flush
                        // both complete before the disconnect discards the pipe.
                        unsafe {
                            let _ = WriteFile(pipe, Some(&[ACK]), None, None);
                            let _ = FlushFileBuffers(pipe);
                        }
                    }
                }
                // SAFETY: same valid, thread-owned handle.
                unsafe {
                    let _ = DisconnectNamedPipe(pipe);
                }
            }
        });
    }
}
