//! Lifecycle server: control-socket dispatch, frame notification channels,
//! and the poll loop, ported from the C `main.c` + `dispatcher.c`.
//!
//! The server owns the shared-memory ring and three Unix listeners (control,
//! main-frame, sub-frame). One control client holds "control" status: the
//! first client to send a lifecycle command is promoted; further lifecycle
//! commands from other clients are rejected with `STATUS_ERROR` but their
//! payload is still consumed so the connection stays usable. `CMD_HELLO` and
//! `CMD_SHUTDOWN` plus unknown commands are answered by the server itself;
//! every other known command reaches the [`CommandHandler`].

#[cfg(test)]
mod tests;

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::protocol::{
    CMD_HELLO, CMD_SHUTDOWN, CMD_VENC_GET_STREAM, CMD_VENC_RELEASE_STREAM, CMD_VPSS_DESTROY,
    CMD_VPSS_INIT, FrameNotification, MAX_CLIENTS, MAX_REQUEST_SIZE, STATUS_ERROR, STATUS_OK,
    STREAM_SUB, decode_request_header, encode_response, is_known_command, is_lifecycle_command,
};
use crate::ring::{Ring, RingError, VD_SHM_VERSION};
use crate::sys;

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
    /// channel. With no client on the target channel this is `Ok(())`. A
    /// write failure is returned to the caller; the dead client is only
    /// cleared when the poll loop observes its hang-up.
    pub fn notify(&self, stream_id: u32, notification: &FrameNotification) -> io::Result<()> {
        let channel = if stream_id == STREAM_SUB {
            &self.sub
        } else {
            &self.main
        };
        let mut guard = lock(channel);
        match guard.as_mut() {
            None => Ok(()),
            Some(stream) => stream.write_all(&notification.to_le_bytes()),
        }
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
        lock(&self.main).as_ref().map(|stream| stream.as_raw_fd())
    }

    /// The current sub-channel client descriptor, if any.
    fn sub_fd(&self) -> Option<RawFd> {
        lock(&self.sub).as_ref().map(|stream| stream.as_raw_fd())
    }

    /// Number of connected frame clients (0..=2).
    fn client_count(&self) -> usize {
        self.main_fd().is_some() as usize + self.sub_fd().is_some() as usize
    }
}

/// Which poll slot an index belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    ControlListener,
    MainListener,
    SubListener,
    Control,
    MainFrame,
    SubFrame,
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

/// A bound lifecycle server; [`Server::run`] consumes it.
pub struct Server {
    ring: Arc<Mutex<Ring>>,
    frames: FrameNotifier,
    ctrl_listener: UnixListener,
    frame_main_listener: UnixListener,
    frame_sub_listener: UnixListener,
    ctrl_path: PathBuf,
    frame_main_path: PathBuf,
    frame_sub_path: PathBuf,
}

impl Server {
    /// Create the ring (fatal on failure) and bind the three listeners,
    /// removing stale socket files first. Listeners exist before `run`, so
    /// clients may connect ahead of the poll loop.
    pub fn bind(config: ServerConfig) -> Result<Self, ServerError> {
        let ring = Ring::create(&config.ring_path)?;
        let ctrl_listener = sys::unix_listener(&config.ctrl_path)?;
        let frame_main_listener = sys::unix_listener(&config.frame_main_path)?;
        let frame_sub_listener = sys::unix_listener(&config.frame_sub_path)?;
        Ok(Self {
            ring: Arc::new(Mutex::new(ring)),
            frames: FrameNotifier::new(),
            ctrl_listener,
            frame_main_listener,
            frame_sub_listener,
            ctrl_path: config.ctrl_path,
            frame_main_path: config.frame_main_path,
            frame_sub_path: config.frame_sub_path,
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
    pub fn run<H: CommandHandler>(self, mut handler: H) -> ServerExit {
        let ctx = self.context();
        let mut control_clients: Vec<UnixStream> = Vec::new();
        // The promoted control client, by descriptor (C `g_control_fd`).
        let mut control_fd: Option<RawFd> = None;
        let mut exit = ServerExit::Crash;

        'poll: loop {
            // Rebuild the tiny poll set each iteration: 3 listeners, then
            // control clients, then at most two frame clients.
            let mut fds: Vec<sys::PollFd> = vec![
                sys::PollFd::new(self.ctrl_listener.as_raw_fd(), sys::POLLIN),
                sys::PollFd::new(self.frame_main_listener.as_raw_fd(), sys::POLLIN),
                sys::PollFd::new(self.frame_sub_listener.as_raw_fd(), sys::POLLIN),
            ];
            let mut owners: Vec<Owner> = vec![
                Owner::ControlListener,
                Owner::MainListener,
                Owner::SubListener,
            ];
            for stream in &control_clients {
                fds.push(sys::PollFd::new(stream.as_raw_fd(), sys::POLLIN));
                owners.push(Owner::Control);
            }
            if let Some(fd) = self.frames.main_fd() {
                fds.push(sys::PollFd::new(fd, sys::POLLIN));
                owners.push(Owner::MainFrame);
            }
            if let Some(fd) = self.frames.sub_fd() {
                fds.push(sys::PollFd::new(fd, sys::POLLIN));
                owners.push(Owner::SubFrame);
            }

            match sys::poll(&mut fds, 1000) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
                Ok(0) => continue,
                Ok(_) => {}
            }

            // Accept new control connections; over MAX_CLIENTS the new
            // descriptor is dropped (closed) immediately, as in C.
            if fds[0].revents & sys::POLLIN != 0 {
                match self.ctrl_listener.accept() {
                    Ok((stream, _addr)) => {
                        if control_clients.len() + self.frames.client_count() < MAX_CLIENTS {
                            control_clients.push(stream);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        exit = ServerExit::Crash;
                        break;
                    }
                }
            }

            // Accept frame connections: one client per channel; extras are
            // dropped (closed) by `store_*` and then leave scope.
            for (index, is_main) in [(1usize, true), (2, false)] {
                if fds[index].revents & sys::POLLIN == 0 {
                    continue;
                }
                let listener = if is_main {
                    &self.frame_main_listener
                } else {
                    &self.frame_sub_listener
                };
                match listener.accept() {
                    Ok((stream, _addr)) => {
                        let client_count = control_clients.len() + self.frames.client_count();
                        if is_main {
                            self.frames.store_main(stream, client_count);
                        } else {
                            self.frames.store_sub(stream, client_count);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        exit = ServerExit::Crash;
                        break 'poll;
                    }
                }
            }

            // Service ready client slots (round-robin, as in C).
            let mut index = 3;
            while index < fds.len() {
                let revents = fds[index].revents;
                match owners[index] {
                    Owner::Control => {
                        if revents & (sys::POLLIN | sys::POLLHUP | sys::POLLERR) != 0 {
                            let stream = &mut control_clients[index - 3];
                            match self.process_request(stream, &mut handler, &ctx, &mut control_fd)
                            {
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
                        index += 1;
                    }
                    Owner::MainFrame => {
                        if revents & (sys::POLLHUP | sys::POLLERR) != 0 {
                            self.frames.clear_main();
                        }
                        index += 1;
                    }
                    Owner::SubFrame => {
                        if revents & (sys::POLLHUP | sys::POLLERR) != 0 {
                            self.frames.clear_sub();
                        }
                        index += 1;
                    }
                    // Listener slots were handled above; they never appear
                    // in the tail, but keep the match exhaustive.
                    Owner::ControlListener | Owner::MainListener | Owner::SubListener => {
                        index += 1;
                    }
                }
            }
        }

        self.cleanup(exit)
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
        let mut header = [0u8; 8];
        if stream.read_exact(&mut header).is_err() {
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
        if length > 0 && stream.read_exact(&mut payload).is_err() {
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

    /// Unlink the socket paths (both exit paths, so a crashed daemon leaves no
    /// stale sockets) and, on clean shutdown, mark the ring shut down; the
    /// `Ring` drop then unmaps and unlinks the mapping (C `vd_ring_shutdown` +
    /// `vd_ring_destroy`).
    fn cleanup(self, exit: ServerExit) -> ServerExit {
        let _ = std::fs::remove_file(&self.ctrl_path);
        let _ = std::fs::remove_file(&self.frame_main_path);
        let _ = std::fs::remove_file(&self.frame_sub_path);
        if exit == ServerExit::CleanShutdown {
            lock(&self.ring).shutdown();
        }
        exit
    }
}
