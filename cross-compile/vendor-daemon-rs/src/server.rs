//! Lifecycle server: control-socket dispatch, frame notification channels,
//! and the poll loop, ported from the C `main.c` + `dispatcher.c`.
//!
//! The server owns the shared-memory ring and three Unix listeners (control,
//! main-frame, sub-frame). One control client holds "control" status: the
//! first client to send a lifecycle command is promoted; further lifecycle
//! commands from other clients are rejected with `STATUS_ERROR` but their
//! payload is still consumed so the connection stays usable. `CMD_HELLO`,
//! `CMD_SHUTDOWN`, the VPSS no-ops, reserved VENC pull commands, and unknown
//! commands are answered by the server itself; the remaining known commands
//! reach the [`CommandHandler`].

#[cfg(test)]
mod tests;

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::protocol::{
    CMD_HELLO, CMD_SHUTDOWN, CMD_VENC_GET_STREAM, CMD_VENC_RELEASE_STREAM, CMD_VPSS_DESTROY,
    CMD_VPSS_INIT, FrameNotification, MAX_CLIENTS, MAX_REQUEST_SIZE, STATUS_ERROR, STATUS_OK,
    STREAM_SUB, decode_request_header, encode_response, is_known_command, is_lifecycle_command,
};
use crate::ring::{Ring, RingError, VD_SHM_VERSION};
use crate::sys;

/// Absolute deadline for receiving one complete control request (header and
/// payload). C can block forever on a partial request; 6a deliberately turns
/// that into the crash-only path so the supervisor can recover.
const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

/// Lock a mutex, tolerating poisoning (a panicking handler must not take the
/// whole daemon down).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the server binds its sockets and creates the ring.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Control socket path.
    pub ctrl_path: PathBuf,
    /// Main-stream frame notification socket path.
    pub frame_main_path: PathBuf,
    /// Sub-stream frame notification socket path.
    pub frame_sub_path: PathBuf,
    /// Shared-memory ring file path.
    pub ring_path: PathBuf,
}

impl Default for ServerConfig {
    fn default() -> Self {
        use crate::protocol::{CTRL_SOCKET_PATH, FRAME_MAIN_SOCKET_PATH, FRAME_SUB_SOCKET_PATH};
        use crate::ring::VD_SHM_PATH;
        Self {
            ctrl_path: PathBuf::from(CTRL_SOCKET_PATH),
            frame_main_path: PathBuf::from(FRAME_MAIN_SOCKET_PATH),
            frame_sub_path: PathBuf::from(FRAME_SUB_SOCKET_PATH),
            ring_path: PathBuf::from(VD_SHM_PATH),
        }
    }
}

/// Failure modes of [`Server::bind`].
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// Socket or filesystem failure.
    #[error("server I/O failure: {0}")]
    Io(#[from] io::Error),
    /// Ring creation failure.
    #[error("ring failure: {0}")]
    Ring(#[from] RingError),
}

/// How a [`Server::run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerExit {
    /// `CMD_SHUTDOWN` arrived from the control client; sockets and ring were
    /// torn down cleanly.
    CleanShutdown,
    /// A fatal condition (control disconnect, oversized request, handler
    /// crash, or I/O failure). The daemon must exit and let its supervisor
    /// restart it, exactly as the C daemon does.
    Crash,
}

/// Shared state handed to every command handler.
#[derive(Clone)]
pub struct CommandContext {
    /// The shared-memory frame ring.
    pub ring: Arc<Mutex<Ring>>,
    /// The frame notification channels.
    pub frames: FrameNotifier,
}

/// What a handler wants the server to do with one request.
#[derive(Debug)]
pub enum CommandOutcome {
    /// Reply with this status and payload.
    Reply {
        /// Response status code.
        status: i32,
        /// Response payload.
        payload: Vec<u8>,
    },
    /// Abort the daemon: the handler hit an unrecoverable state.
    Crash,
}

/// Business logic for known, non-lifecycle commands.
pub trait CommandHandler {
    /// Handle one decoded request.
    fn handle(&mut self, ctx: &CommandContext, command: i32, payload: &[u8]) -> CommandOutcome;

    /// Called after the poll loop ends and before the core cleanup.
    ///
    /// `exit` is the way the run ended. On [`ServerExit::Crash`] the binary
    /// hook exits the process immediately (crash-only policy: no ring
    /// unmap/unlink, no socket cleanup; the supervisor restarts the daemon
    /// pair). On [`ServerExit::CleanShutdown`] the hook may stop workers and
    /// detach hardware services before the core tears the ring down. The
    /// default does nothing.
    fn on_exit(&mut self, _ctx: &CommandContext, _exit: ServerExit) {}
}

/// The two frame notification channels; at most one client per channel.
#[derive(Clone, Default)]
pub struct FrameNotifier {
    main: Arc<Mutex<Option<UnixStream>>>,
    sub: Arc<Mutex<Option<UnixStream>>>,
}

impl FrameNotifier {
    /// A notifier with no connected clients.
    pub fn new() -> Self {
        Self::default()
    }

    /// Send one 20-byte frame notification.
    ///
    /// `STREAM_SUB` goes to the sub channel; every other id (including
    /// `STREAM_AUDIO`, which rides the main channel) goes to the main
    /// channel. With no client on the target channel this is `Ok(())`.
    /// Delivery is non-blocking: a full buffer, partial write, or dead peer
    /// closes that channel immediately and is returned as an error, so a
    /// stalled frame client cannot block the server's poll loop.
    pub fn notify(&self, stream_id: u32, notification: &FrameNotification) -> io::Result<()> {
        let channel = if stream_id == STREAM_SUB {
            &self.sub
        } else {
            &self.main
        };
        let mut guard = lock(channel);
        let bytes = notification.to_le_bytes();
        let result = {
            let Some(stream) = guard.as_mut() else {
                return Ok(());
            };
            let mut outcome: io::Result<()> = Ok(());
            loop {
                match stream.write(&bytes) {
                    Ok(n) if n == bytes.len() => break,
                    Ok(_) => {
                        outcome = Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "frame notification write was partial",
                        ));
                        break;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        outcome = Err(err);
                        break;
                    }
                }
            }
            outcome
        };
        if result.is_err() {
            *guard = None;
        }
        result
    }

    /// Register the main-channel client if the channel is free and the
    /// server-wide `MAX_CLIENTS` limit is not reached; otherwise the stream is
    /// dropped (closing it).
    fn store_main(&self, stream: UnixStream, client_count: usize) {
        let mut guard = lock(&self.main);
        if guard.is_none() && client_count < MAX_CLIENTS {
            *guard = Some(stream);
        }
    }

    /// Register the sub-channel client if the channel is free and the
    /// server-wide `MAX_CLIENTS` limit is not reached; see [`Self::store_main`].
    fn store_sub(&self, stream: UnixStream, client_count: usize) {
        let mut guard = lock(&self.sub);
        if guard.is_none() && client_count < MAX_CLIENTS {
            *guard = Some(stream);
        }
    }

    /// Drop the main-channel client after a hang-up.
    fn clear_main(&self) {
        *lock(&self.main) = None;
    }

    /// Drop the sub-channel client after a hang-up.
    fn clear_sub(&self) {
        *lock(&self.sub) = None;
    }

    /// The current main-channel client descriptor, if any.
    fn main_fd(&self) -> Option<RawFd> {
        lock(&self.main).as_ref().map(AsRawFd::as_raw_fd)
    }

    /// The current sub-channel client descriptor, if any.
    fn sub_fd(&self) -> Option<RawFd> {
        lock(&self.sub).as_ref().map(AsRawFd::as_raw_fd)
    }

    /// Number of connected frame clients (0..=2).
    fn client_count(&self) -> usize {
        self.main_fd().is_some() as usize + self.sub_fd().is_some() as usize
    }
}

/// What [`Server::process_request`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestAction {
    Continue,
    Shutdown,
    Crash,
}

/// Write one response frame; a failure is always fatal for the server.
fn write_response(stream: &mut UnixStream, status: i32, payload: &[u8]) -> io::Result<()> {
    stream.write_all(&encode_response(status, payload))
}

/// Read exactly `buf.len()` bytes before `deadline`.
fn read_exact_deadline(
    stream: &mut UnixStream,
    buf: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "control request deadline exceeded",
            ));
        }
        stream.set_read_timeout(Some(deadline.saturating_duration_since(now)))?;
        match stream.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "control client closed mid-request",
                ));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Unix listener paired with its socket path. Dropping it closes the listener
/// and unlinks the path, covering partial construction and a server dropped
/// before `run`.
struct BoundListener {
    listener: UnixListener,
    path: PathBuf,
}

impl BoundListener {
    fn bind(path: &Path) -> io::Result<Self> {
        let listener = sys::unix_listener(path)?;
        Ok(Self {
            listener,
            path: path.to_path_buf(),
        })
    }

    fn accept(&self) -> io::Result<UnixStream> {
        match self.listener.accept() {
            Ok((stream, _)) => Ok(stream),
            Err(err) => Err(err),
        }
    }
}

impl AsRawFd for BoundListener {
    fn as_raw_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }
}

impl Drop for BoundListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A bound lifecycle server; [`Server::run`] consumes it.
pub struct Server {
    ring: Arc<Mutex<Ring>>,
    frames: FrameNotifier,
    ctrl_listener: BoundListener,
    frame_main_listener: BoundListener,
    frame_sub_listener: BoundListener,
}

impl Server {
    /// Create the ring (fatal on failure) and bind the three listeners,
    /// removing stale socket files first. Listeners exist before `run`, so
    /// clients may connect ahead of the poll loop.
    pub fn bind(config: ServerConfig) -> Result<Self, ServerError> {
        let ring = Ring::create(&config.ring_path)?;
        let ctrl_listener = BoundListener::bind(&config.ctrl_path)?;
        let frame_main_listener = BoundListener::bind(&config.frame_main_path)?;
        let frame_sub_listener = BoundListener::bind(&config.frame_sub_path)?;
        Ok(Self {
            ring: Arc::new(Mutex::new(ring)),
            frames: FrameNotifier::new(),
            ctrl_listener,
            frame_main_listener,
            frame_sub_listener,
        })
    }

    /// A fresh handle on the shared server state.
    pub fn context(&self) -> CommandContext {
        CommandContext {
            ring: Arc::clone(&self.ring),
            frames: self.frames.clone(),
        }
    }

    /// Run the poll loop until shutdown, crash, or fatal I/O failure.
    ///
    /// Delegates to [`Self::run_until`] with a shutdown flag that is never
    /// set, so only `CMD_SHUTDOWN` or a fatal condition ends the loop.
    pub fn run<H: CommandHandler>(self, handler: H) -> ServerExit {
        let never_set = AtomicBool::new(false);
        self.run_until(handler, &never_set)
    }

    /// Run the poll loop until the `shutdown` flag is set, `CMD_SHUTDOWN`
    /// arrives, or a fatal condition ends the run.
    ///
    /// The flag is checked before and after the bounded poll wait, so a
    /// signal-triggered shutdown is observed within ~1 s (matching C). The
    /// handler's [`CommandHandler::on_exit`] hook runs after the poll loop
    /// ends and before the core cleanup; a `Crash` hook exits the process
    /// and never reaches cleanup. Signal-triggered exits report
    /// [`ServerExit::CleanShutdown`].
    pub fn run_until<H: CommandHandler>(self, mut handler: H, shutdown: &AtomicBool) -> ServerExit {
        let ctx = self.context();
        let mut control_clients: Vec<UnixStream> = Vec::new();
        // The promoted control client, by descriptor (C `g_control_fd`).
        let mut control_fd: Option<RawFd> = None;
        let mut exit = ServerExit::Crash;

        'poll: loop {
            // C checks `g_shutdown` on every main-loop iteration; observe the
            // flag before and after the bounded poll wait.
            if shutdown.load(Ordering::Relaxed) {
                exit = ServerExit::CleanShutdown;
                break;
            }
            let control_count = control_clients.len();
            let (mut fds, main_frame_index, sub_frame_index) = self.poll_fds(&control_clients);

            match sys::poll(&mut fds, 1000) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
                Ok(0) => continue,
                Ok(_) => {}
            }

            if shutdown.load(Ordering::Relaxed) {
                exit = ServerExit::CleanShutdown;
                break;
            }

            // Accept new connections; over MAX_CLIENTS each descriptor is
            // dropped (closed) immediately, as in C.
            if fds[0].revents & sys::POLLIN != 0
                && self.accept_control_client(&mut control_clients).is_err()
            {
                exit = ServerExit::Crash;
                break;
            }
            for (index, is_main) in [(1usize, true), (2usize, false)] {
                if fds[index].revents & sys::POLLIN != 0
                    && self.accept_frame_client(is_main, &control_clients).is_err()
                {
                    exit = ServerExit::Crash;
                    break 'poll;
                }
            }

            // Service control clients that were in this poll set.
            for (offset, stream) in control_clients.iter_mut().take(control_count).enumerate() {
                if fds[3 + offset].revents & (sys::POLLIN | sys::POLLHUP | sys::POLLERR) == 0 {
                    continue;
                }
                match self.process_request(stream, &mut handler, &ctx, &mut control_fd) {
                    RequestAction::Continue => {}
                    RequestAction::Shutdown => {
                        exit = ServerExit::CleanShutdown;
                        break 'poll;
                    }
                    RequestAction::Crash => {
                        exit = ServerExit::Crash;
                        break 'poll;
                    }
                }
            }

            if let Some(index) = main_frame_index
                && fds[index].revents & (sys::POLLHUP | sys::POLLERR) != 0
            {
                self.frames.clear_main();
            }
            if let Some(index) = sub_frame_index
                && fds[index].revents & (sys::POLLHUP | sys::POLLERR) != 0
            {
                self.frames.clear_sub();
            }
        }

        // The exit hook runs after the poll loop and before the cleanup (C
        // stops the push workers before the ring teardown); a `Crash` hook
        // exits the process and never returns here.
        handler.on_exit(&ctx, exit);
        self.cleanup(exit)
    }

    /// Rebuild the poll set: three listeners, all control clients, then the
    /// currently connected main/sub frame clients. Returns their slot indexes.
    fn poll_fds(
        &self,
        control_clients: &[UnixStream],
    ) -> (Vec<sys::PollFd>, Option<usize>, Option<usize>) {
        let mut fds = vec![
            sys::PollFd::new(self.ctrl_listener.as_raw_fd(), sys::POLLIN),
            sys::PollFd::new(self.frame_main_listener.as_raw_fd(), sys::POLLIN),
            sys::PollFd::new(self.frame_sub_listener.as_raw_fd(), sys::POLLIN),
        ];
        for stream in control_clients {
            fds.push(sys::PollFd::new(stream.as_raw_fd(), sys::POLLIN));
        }
        let main_frame_index = self.frames.main_fd().map(|fd| {
            // Notification-only channels are watched for HUP/ERR only; a
            // client sending bytes must not make poll spin on unconsumed data.
            fds.push(sys::PollFd::new(fd, 0));
            fds.len() - 1
        });
        let sub_frame_index = self.frames.sub_fd().map(|fd| {
            fds.push(sys::PollFd::new(fd, 0));
            fds.len() - 1
        });
        (fds, main_frame_index, sub_frame_index)
    }

    /// Accept one pending control connection, enforcing the combined client
    /// limit; an extra connection is closed immediately.
    fn accept_control_client(&self, control_clients: &mut Vec<UnixStream>) -> io::Result<()> {
        let stream = match self.ctrl_listener.accept() {
            Ok(stream) => stream,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => return Ok(()),
            Err(err) => return Err(err),
        };
        if control_clients.len() + self.frames.client_count() < MAX_CLIENTS {
            control_clients.push(stream);
        }
        Ok(())
    }

    /// Accept one pending frame connection for the selected listener. Channel
    /// duplicates and connections over `MAX_CLIENTS` are closed immediately.
    fn accept_frame_client(&self, is_main: bool, control_clients: &[UnixStream]) -> io::Result<()> {
        let listener = if is_main {
            &self.frame_main_listener
        } else {
            &self.frame_sub_listener
        };
        let stream = match listener.accept() {
            Ok(stream) => stream,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => return Ok(()),
            Err(err) => return Err(err),
        };
        stream.set_nonblocking(true)?;
        let client_count = control_clients.len() + self.frames.client_count();
        if is_main {
            self.frames.store_main(stream, client_count);
        } else {
            self.frames.store_sub(stream, client_count);
        }
        Ok(())
    }

    /// Read one request frame from a control client and dispatch it.
    fn process_request<H: CommandHandler>(
        &self,
        stream: &mut UnixStream,
        handler: &mut H,
        ctx: &CommandContext,
        control_fd: &mut Option<RawFd>,
    ) -> RequestAction {
        // Any read failure on the control channel is fatal (C `process_request`
        // returning -1 makes the main loop `_exit(1)`).
        let deadline = Instant::now() + CONTROL_REQUEST_TIMEOUT;
        let mut header = [0u8; 8];
        if read_exact_deadline(stream, &mut header, deadline).is_err() {
            return RequestAction::Crash;
        }
        let (command, length) = decode_request_header(&header);
        if length > MAX_REQUEST_SIZE {
            // Oversized request: C disconnects without reading the payload.
            return RequestAction::Crash;
        }
        // The payload is always consumed, even for rejected commands, to keep
        // the stream in sync.
        let mut payload = vec![0u8; length as usize];
        if length > 0 && read_exact_deadline(stream, &mut payload, deadline).is_err() {
            return RequestAction::Crash;
        }

        // Lifecycle commands require control-client status (C
        // `acquire_control`): the first lifecycle client is promoted; others
        // are rejected with STATUS_ERROR but stay connected and usable.
        if is_lifecycle_command(command) {
            match *control_fd {
                None => *control_fd = Some(stream.as_raw_fd()),
                Some(owner) if owner != stream.as_raw_fd() => {
                    if write_response(stream, STATUS_ERROR, &[]).is_err() {
                        return RequestAction::Crash;
                    }
                    return RequestAction::Continue;
                }
                Some(_) => {}
            }
        }

        // HELLO is answered by the server itself: the ring epoch and the shm
        // protocol version (C `handle_hello`).
        if command == CMD_HELLO {
            let epoch = lock(&ctx.ring).header().epoch;
            if epoch == 0 {
                return self.reply(stream, STATUS_ERROR, &[]);
            }
            let mut body = Vec::with_capacity(8);
            body.extend_from_slice(&epoch.to_le_bytes());
            body.extend_from_slice(&VD_SHM_VERSION.to_le_bytes());
            return self.reply(stream, STATUS_OK, &body);
        }

        // SHUTDOWN is answered first, then the server tears down (C order).
        if command == CMD_SHUTDOWN {
            return match self.reply(stream, STATUS_OK, &[]) {
                RequestAction::Continue => RequestAction::Shutdown,
                other => other,
            };
        }

        // C answers these in the dispatcher without involving hardware.
        if matches!(command, CMD_VPSS_INIT | CMD_VPSS_DESTROY) {
            return self.reply(stream, STATUS_OK, &[]);
        }
        if matches!(command, CMD_VENC_GET_STREAM | CMD_VENC_RELEASE_STREAM) {
            return self.reply(stream, STATUS_ERROR, &[]);
        }

        // Unknown command ids get STATUS_ERROR without reaching the handler.
        if !is_known_command(command) {
            return self.reply(stream, STATUS_ERROR, &[]);
        }

        match handler.handle(ctx, command, &payload) {
            CommandOutcome::Reply { status, payload } => self.reply(stream, status, &payload),
            CommandOutcome::Crash => RequestAction::Crash,
        }
    }

    /// Send one response; a write failure is always fatal.
    fn reply(&self, stream: &mut UnixStream, status: i32, payload: &[u8]) -> RequestAction {
        if write_response(stream, status, payload).is_err() {
            RequestAction::Crash
        } else {
            RequestAction::Continue
        }
    }

    /// Clear both frame channels, unlink the socket paths via the listener
    /// guards, and on clean shutdown mark the ring shut down; the `Ring` drop
    /// then unmaps and unlinks the mapping (C `vd_ring_shutdown` +
    /// `vd_ring_destroy`). Both exit paths clean up in 6a.
    fn cleanup(self, exit: ServerExit) -> ServerExit {
        self.frames.clear_main();
        self.frames.clear_sub();
        if exit == ServerExit::CleanShutdown {
            lock(&self.ring).shutdown();
        }
        exit
    }
}
