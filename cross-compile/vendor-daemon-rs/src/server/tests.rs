//! Server lifecycle, control promotion, and frame notification tests.
//!
//! Every test binds a server on unique temp paths, connects its clients
//! before `run` starts, and uses bounded timeouts so a regression fails
//! instead of hanging.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::protocol::*;
use crate::ring::{Ring, VD_SHM_VERSION};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Unique socket/shm paths so tests never collide with each other or old runs.
fn unique_path(tag: &str, ext: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "vd-server-test-{}-{}-{}{}",
        std::process::id(),
        tag,
        n,
        ext
    ))
}

struct TestPaths {
    ctrl: PathBuf,
    frame_main: PathBuf,
    frame_sub: PathBuf,
    ring: PathBuf,
}

fn test_paths(tag: &str) -> TestPaths {
    TestPaths {
        ctrl: unique_path(tag, ".ctrl.sock"),
        frame_main: unique_path(tag, ".main.sock"),
        frame_sub: unique_path(tag, ".sub.sock"),
        ring: unique_path(tag, ".shm"),
    }
}

fn config(paths: &TestPaths) -> ServerConfig {
    ServerConfig {
        ctrl_path: paths.ctrl.clone(),
        frame_main_path: paths.frame_main.clone(),
        frame_sub_path: paths.frame_sub.clone(),
        ring_path: paths.ring.clone(),
    }
}

fn connect(path: &Path) -> UnixStream {
    let stream =
        UnixStream::connect(path).unwrap_or_else(|e| panic!("connect {}: {e}", path.display()));
    stream
        .set_read_timeout(Some(TEST_TIMEOUT))
        .unwrap_or_else(|e| panic!("set_read_timeout: {e}"));
    stream
}

fn send_request(stream: &mut UnixStream, command: i32, payload: &[u8]) {
    stream
        .write_all(&encode_request_header(command, payload.len() as u32))
        .unwrap_or_else(|e| panic!("write header: {e}"));
    if !payload.is_empty() {
        stream
            .write_all(payload)
            .unwrap_or_else(|e| panic!("write payload: {e}"));
    }
}

fn read_response(stream: &mut UnixStream) -> (i32, Vec<u8>) {
    let mut header = [0u8; 8];
    stream
        .read_exact(&mut header)
        .unwrap_or_else(|e| panic!("read response header: {e}"));
    let (status, len) = decode_response_header(&header);
    let mut payload = vec![0u8; len as usize];
    if len > 0 {
        stream
            .read_exact(&mut payload)
            .unwrap_or_else(|e| panic!("read response payload: {e}"));
    }
    (status, payload)
}

fn read_notification(stream: &mut UnixStream) -> FrameNotification {
    let mut bytes = [0u8; 20];
    stream
        .read_exact(&mut bytes)
        .unwrap_or_else(|e| panic!("read notification: {e}"));
    FrameNotification::from_le_bytes(&bytes)
}

fn assert_closed(outcome: std::io::Result<usize>, what: &str) {
    let closed = match &outcome {
        Ok(0) => true,
        Err(err) => err.kind() == std::io::ErrorKind::ConnectionReset,
        Ok(_) => false,
    };
    assert!(closed, "{what}, got {outcome:?}");
}

fn exit_of(rx: &mpsc::Receiver<ServerExit>) -> ServerExit {
    rx.recv_timeout(TEST_TIMEOUT)
        .unwrap_or_else(|e| panic!("server did not exit: {e}"))
}

fn le(value: u32) -> Vec<u8> {
    value.to_le_bytes().to_vec()
}

/// Handler that records commands and answers OK, optionally crashing on one
/// command id.
struct TestHandler {
    seen: Arc<Mutex<Vec<i32>>>,
    crash_on: i32,
}

impl TestHandler {
    fn new() -> (Self, Arc<Mutex<Vec<i32>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                seen: Arc::clone(&seen),
                crash_on: 0,
            },
            seen,
        )
    }
}

impl CommandHandler for TestHandler {
    fn handle(&mut self, _ctx: &CommandContext, command: i32, _payload: &[u8]) -> CommandOutcome {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(command);
        if command == self.crash_on {
            CommandOutcome::Crash
        } else {
            CommandOutcome::Reply {
                status: STATUS_OK,
                payload: Vec::new(),
            }
        }
    }
}

/// Handler that grabs the ring Arc once, so tests can inspect the ring after
/// the server has exited.
struct RingGrabHandler {
    grabbed: Arc<Mutex<Option<Arc<Mutex<Ring>>>>>,
}

impl CommandHandler for RingGrabHandler {
    fn handle(&mut self, ctx: &CommandContext, _command: i32, _payload: &[u8]) -> CommandOutcome {
        *self
            .grabbed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&ctx.ring));
        CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        }
    }
}

/// Handler that notifies a frame channel with the stream id carried in the
/// first four payload bytes.
struct NotifyHandler;

impl CommandHandler for NotifyHandler {
    fn handle(&mut self, ctx: &CommandContext, _command: i32, payload: &[u8]) -> CommandOutcome {
        let mut stream_id = [0u8; 4];
        stream_id.copy_from_slice(&payload[..4]);
        let notification = FrameNotification {
            slot_index: 7,
            frame_len: 1234,
            flags: VD_NOTIFY_LAST_FRAGMENT,
            stream_id: u32::from_le_bytes(stream_id),
            seq_no: 42,
        };
        ctx.frames
            .notify(u32::from_le_bytes(stream_id), &notification)
            .unwrap_or_else(|e| panic!("notify: {e}"));
        CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        }
    }
}

fn spawn<H: CommandHandler + Send + 'static>(
    server: Server,
    handler: H,
) -> mpsc::Receiver<ServerExit> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let exit = server.run(handler);
        let _ = tx.send(exit);
    });
    rx
}

#[test]
fn test_default_config_uses_c_paths() {
    let cfg = ServerConfig::default();
    assert_eq!(cfg.ctrl_path, PathBuf::from(CTRL_SOCKET_PATH));
    assert_eq!(cfg.frame_main_path, PathBuf::from(FRAME_MAIN_SOCKET_PATH));
    assert_eq!(cfg.frame_sub_path, PathBuf::from(FRAME_SUB_SOCKET_PATH));
    assert_eq!(cfg.ring_path, PathBuf::from(crate::ring::VD_SHM_PATH));
}

#[test]
fn test_context_shares_ring_and_notifier() {
    let paths = test_paths("context");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let first = server.context();
    let second = server.context();
    assert!(Arc::ptr_eq(&first.ring, &second.ring));
    // Notifying with no connected clients is a no-op, not an error.
    let notification = FrameNotification {
        slot_index: 0,
        frame_len: 0,
        flags: 0,
        stream_id: STREAM_MAIN,
        seq_no: 0,
    };
    assert!(first.frames.notify(STREAM_MAIN, &notification).is_ok());
    assert!(first.frames.notify(STREAM_SUB, &notification).is_ok());
}

#[test]
fn test_frame_notifier_closes_dead_peer_and_recovers() {
    let notifier = FrameNotifier::new();
    let (server_end, mut client_end) = UnixStream::pair().unwrap_or_else(|e| panic!("pair: {e}"));
    notifier.store_main(server_end, 0);
    let notification = FrameNotification {
        slot_index: 2,
        frame_len: 20,
        flags: VD_NOTIFY_LAST_FRAGMENT,
        stream_id: STREAM_MAIN,
        seq_no: 9,
    };
    assert!(notifier.notify(STREAM_MAIN, &notification).is_ok());
    let mut bytes = [0u8; 20];
    client_end
        .read_exact(&mut bytes)
        .unwrap_or_else(|e| panic!("read notification: {e}"));
    assert_eq!(bytes, notification.to_le_bytes());
    drop(client_end);
    assert!(notifier.notify(STREAM_MAIN, &notification).is_err());
    assert!(
        notifier.main_fd().is_none(),
        "failed write should close the frame channel"
    );
    assert!(notifier.notify(STREAM_MAIN, &notification).is_ok());
}

#[test]
fn test_hello_returns_epoch_and_version() {
    let paths = test_paths("hello");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    // The epoch lives in the ring header (offset 48); HELLO must echo it.
    let bytes = std::fs::read(&paths.ring).unwrap_or_else(|e| panic!("read ring: {e}"));
    let mut epoch_bytes = [0u8; 4];
    epoch_bytes.copy_from_slice(&bytes[48..52]);
    let epoch = u32::from_le_bytes(epoch_bytes);
    assert_ne!(epoch, 0, "epoch must be stamped at create");

    let mut client = connect(&paths.ctrl);
    let rx = spawn(server, TestHandler::new().0);
    send_request(&mut client, CMD_HELLO, &[]);
    let (status, payload) = read_response(&mut client);
    assert_eq!(status, STATUS_OK);
    assert_eq!(payload.len(), 8);
    let mut epoch_out = [0u8; 4];
    epoch_out.copy_from_slice(&payload[..4]);
    assert_eq!(u32::from_le_bytes(epoch_out), epoch);
    let mut version = [0u8; 4];
    version.copy_from_slice(&payload[4..]);
    assert_eq!(u32::from_le_bytes(version), VD_SHM_VERSION);

    send_request(&mut client, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut client).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_first_lifecycle_client_becomes_control_and_second_is_rejected() {
    let paths = test_paths("promote");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut first = connect(&paths.ctrl);
    let mut second = connect(&paths.ctrl);
    let (handler, seen) = TestHandler::new();
    let rx = spawn(server, handler);

    // The first lifecycle command promotes the first client.
    send_request(&mut first, CMD_VI_OPEN, &[]);
    assert_eq!(read_response(&mut first).0, STATUS_OK);
    // The second client's lifecycle command is rejected...
    send_request(&mut second, CMD_VI_OPEN, &[1, 2, 3]);
    assert_eq!(read_response(&mut second).0, STATUS_ERROR);
    // ...but its payload was consumed and the connection stays usable.
    send_request(&mut second, CMD_HELLO, &[]);
    assert_eq!(read_response(&mut second).0, STATUS_OK);
    // The handler only ever saw the promoted client's command.
    let seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(*seen, vec![CMD_VI_OPEN]);
    drop(seen);

    send_request(&mut first, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut first).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_non_lifecycle_command_allowed_from_second_client() {
    let paths = test_paths("non-lifecycle");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut first = connect(&paths.ctrl);
    let mut second = connect(&paths.ctrl);
    let (handler, seen) = TestHandler::new();
    let rx = spawn(server, handler);

    send_request(&mut first, CMD_VI_OPEN, &[]);
    assert_eq!(read_response(&mut first).0, STATUS_OK);
    // Streaming ops stay open to every client (C: set_iframe/set_rc).
    send_request(&mut second, CMD_VENC_SET_IFRAME, &[]);
    assert_eq!(read_response(&mut second).0, STATUS_OK);
    let seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(*seen, vec![CMD_VI_OPEN, CMD_VENC_SET_IFRAME]);
    drop(seen);

    send_request(&mut first, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut first).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_unknown_command_gets_error_without_handler() {
    let paths = test_paths("unknown");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut client = connect(&paths.ctrl);
    let (handler, seen) = TestHandler::new();
    let rx = spawn(server, handler);

    // Command id 999 is not in the C wire protocol.
    send_request(&mut client, 999, &[]);
    assert_eq!(read_response(&mut client).0, STATUS_ERROR);
    let seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(seen.is_empty(), "handler must not see unknown commands");
    drop(seen);

    send_request(&mut client, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut client).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_core_answers_vpss_and_reserved_commands_without_handler() {
    let paths = test_paths("core-commands");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut client = connect(&paths.ctrl);
    let (handler, seen) = TestHandler::new();
    let rx = spawn(server, handler);

    // C answers the VPSS lifecycle no-ops with OK and the reserved pull
    // commands with STATUS_ERROR in the dispatcher, not in a handler.
    for command in [CMD_VPSS_INIT, CMD_VPSS_DESTROY] {
        send_request(&mut client, command, &[]);
        assert_eq!(read_response(&mut client).0, STATUS_OK);
    }
    for command in [CMD_VENC_GET_STREAM, CMD_VENC_RELEASE_STREAM] {
        send_request(&mut client, command, &[]);
        assert_eq!(read_response(&mut client).0, STATUS_ERROR);
    }
    let seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        seen.is_empty(),
        "handler must not see core-answered commands"
    );
    drop(seen);

    send_request(&mut client, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut client).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_oversized_request_length_crashes() {
    let paths = test_paths("oversize");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut client = connect(&paths.ctrl);
    let rx = spawn(server, TestHandler::new().0);
    // The header claims more than MAX_REQUEST_SIZE; C disconnects without
    // reading the (nonexistent) payload, and the main loop exits.
    client
        .write_all(&encode_request_header(CMD_HELLO, MAX_REQUEST_SIZE + 1))
        .unwrap_or_else(|e| panic!("write header: {e}"));
    assert!(matches!(exit_of(&rx), ServerExit::Crash));
}

#[test]
fn test_partial_control_request_deadline_crashes() {
    let paths = test_paths("partial-request");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut client = connect(&paths.ctrl);
    let rx = spawn(server, TestHandler::new().0);
    // A complete header that promises five payload bytes, then only two bytes.
    client
        .write_all(&encode_request_header(CMD_HELLO, 5))
        .unwrap_or_else(|e| panic!("write header: {e}"));
    client
        .write_all(&[1, 2])
        .unwrap_or_else(|e| panic!("write partial payload: {e}"));
    assert!(matches!(exit_of(&rx), ServerExit::Crash));
}

#[test]
fn test_control_client_disconnect_crashes() {
    let paths = test_paths("ctrl-drop");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let client = connect(&paths.ctrl);
    let rx = spawn(server, TestHandler::new().0);
    // EOF on the control channel is fatal, exactly as in C.
    drop(client);
    assert!(matches!(exit_of(&rx), ServerExit::Crash));
}

#[test]
fn test_frame_client_disconnect_keeps_server_running() {
    let paths = test_paths("frame-drop");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let ctx = server.context();
    let frame = connect(&paths.frame_main);
    let mut ctrl = connect(&paths.ctrl);
    let rx = spawn(server, TestHandler::new().0);

    // Confirm the frame client is registered before dropping it.
    let deadline = std::time::Instant::now() + TEST_TIMEOUT;
    while ctx.frames.main_fd().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        ctx.frames.main_fd().is_some(),
        "frame client was not registered"
    );
    drop(frame);
    // Wait for the poll loop to observe the hang-up and clear the channel.
    let deadline = std::time::Instant::now() + TEST_TIMEOUT;
    while ctx.frames.main_fd().is_some() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        ctx.frames.main_fd().is_none(),
        "frame client was not cleared after hang-up"
    );
    // The server keeps serving: a clean shutdown still works.
    send_request(&mut ctrl, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut ctrl).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_cleanup_closes_frame_client_with_retained_context() {
    let paths = test_paths("cleanup-context");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let ctx = server.context();
    let mut frame = connect(&paths.frame_main);
    let mut ctrl = connect(&paths.ctrl);
    let rx = spawn(server, NotifyHandler);

    // Ensure the frame client is accepted and registered before shutdown.
    send_request(&mut ctrl, CMD_VENC_SET_IFRAME, &le(STREAM_MAIN));
    assert_eq!(read_response(&mut ctrl).0, STATUS_OK);
    assert_eq!(read_notification(&mut frame).stream_id, STREAM_MAIN);

    send_request(&mut ctrl, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut ctrl).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));

    // The retained context still holds a notifier clone, but cleanup closed
    // the accepted frame stream itself.
    let mut byte = [0u8; 1];
    let outcome = frame.read(&mut byte);
    assert_closed(outcome, "cleanup should close the retained frame client");
    drop(ctx);
}

#[test]
fn test_partial_bind_failure_unlinks_bound_sockets() {
    let paths = test_paths("partial-bind");
    let mut cfg = config(&paths);
    cfg.frame_sub_path = paths.frame_sub.join("missing").join("sub.sock");
    assert!(Server::bind(cfg).is_err());
    assert!(
        !paths.ctrl.exists(),
        "ctrl socket should be unlinked after a later bind failure"
    );
    assert!(
        !paths.frame_main.exists(),
        "main socket should be unlinked after a later bind failure"
    );
    assert!(
        !paths.ring.exists(),
        "ring file should be unlinked after bind failure"
    );
}

#[test]
fn test_max_clients_counts_control_and_frame_clients() {
    let paths = test_paths("max-clients");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let _main = connect(&paths.frame_main);
    let _sub = connect(&paths.frame_sub);
    let mut first = connect(&paths.ctrl);
    let mut second = connect(&paths.ctrl);
    let (handler, _seen) = TestHandler::new();
    let rx = spawn(server, handler);

    // Two frame clients plus two control clients reach MAX_CLIENTS (4).
    for client in [&mut first, &mut second] {
        send_request(client, CMD_HELLO, &[]);
        assert_eq!(read_response(client).0, STATUS_OK);
    }

    // A third control client is accepted and immediately closed by the server.
    let mut extra = connect(&paths.ctrl);
    let mut byte = [0u8; 1];
    let outcome = extra.read(&mut byte);
    assert_closed(outcome, "extra control client should be closed");

    // The four accepted clients still work; the first becomes control.
    send_request(&mut first, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut first).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_second_frame_client_is_rejected_and_first_still_receives() {
    let paths = test_paths("frame-second");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut first = connect(&paths.frame_main);
    let mut second = connect(&paths.frame_main);
    let mut ctrl = connect(&paths.ctrl);
    let rx = spawn(server, NotifyHandler);
    // The second connection is closed by the server: EOF or error on read.
    let mut byte = [0u8; 1];
    let outcome = second.read(&mut byte);
    assert_closed(outcome, "expected the extra frame client to be closed");
    // The first client is still the registered one: notifications arrive.
    send_request(&mut ctrl, CMD_VENC_SET_IFRAME, &le(STREAM_MAIN));
    assert_eq!(read_response(&mut ctrl).0, STATUS_OK);
    assert_eq!(read_notification(&mut first).stream_id, STREAM_MAIN);
    send_request(&mut ctrl, CMD_SHUTDOWN, &[]);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

#[test]
fn test_handler_crash_exits_server() {
    let paths = test_paths("handler-crash");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut client = connect(&paths.ctrl);
    let mut handler = TestHandler::new().0;
    handler.crash_on = CMD_VENC_SET_IFRAME;
    let rx = spawn(server, handler);
    send_request(&mut client, CMD_VENC_SET_IFRAME, &[]);
    assert!(matches!(exit_of(&rx), ServerExit::Crash));
}

#[test]
fn test_shutdown_requires_control_and_cleans_up() {
    let paths = test_paths("shutdown");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut control = connect(&paths.ctrl);
    let mut other = connect(&paths.ctrl);
    let grabbed: Arc<Mutex<Option<Arc<Mutex<Ring>>>>> = Arc::new(Mutex::new(None));
    let handler = RingGrabHandler {
        grabbed: Arc::clone(&grabbed),
    };
    let rx = spawn(server, handler);

    // Promote the control client with a lifecycle command first.
    send_request(&mut control, CMD_VI_OPEN, &[]);
    assert_eq!(read_response(&mut control).0, STATUS_OK);
    // A non-control client cannot shut the daemon down.
    send_request(&mut other, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut other).0, STATUS_ERROR);
    // The server keeps running.
    send_request(&mut control, CMD_VENC_SET_IFRAME, &[]);
    assert_eq!(read_response(&mut control).0, STATUS_OK);
    // The control client shuts it down.
    send_request(&mut control, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut control).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));

    // The ring carries the SHUTDOWN flag and all socket paths are unlinked.
    let ring = grabbed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .unwrap_or_else(|| panic!("handler never ran"))
        .clone();
    assert!(lock(&ring).is_shutdown());
    assert!(!paths.ctrl.exists());
    assert!(!paths.frame_main.exists());
    assert!(!paths.frame_sub.exists());
}

#[test]
fn test_frame_notifications_route_main_audio_and_sub() {
    let paths = test_paths("notify");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut main = connect(&paths.frame_main);
    let mut sub = connect(&paths.frame_sub);
    let mut ctrl = connect(&paths.ctrl);
    let rx = spawn(server, NotifyHandler);

    // Main and audio notifications ride the main channel.
    for stream_id in [STREAM_MAIN, STREAM_AUDIO] {
        send_request(&mut ctrl, CMD_VENC_SET_IFRAME, &le(stream_id));
        assert_eq!(read_response(&mut ctrl).0, STATUS_OK);
        let notification = read_notification(&mut main);
        assert_eq!(notification.stream_id, stream_id);
        assert_eq!(notification.slot_index, 7);
        assert_eq!(notification.frame_len, 1234);
        assert_eq!(notification.flags, VD_NOTIFY_LAST_FRAGMENT);
        assert_eq!(notification.seq_no, 42);
    }
    // Sub notifications go to the sub channel.
    send_request(&mut ctrl, CMD_VENC_SET_IFRAME, &le(STREAM_SUB));
    assert_eq!(read_response(&mut ctrl).0, STATUS_OK);
    assert_eq!(read_notification(&mut sub).stream_id, STREAM_SUB);

    send_request(&mut ctrl, CMD_SHUTDOWN, &[]);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
}

// ---- run_until / on_exit tests (Phase 6b Task 4) -------------------------

/// Records the exit kinds the handler saw and whether the ring was still
/// live when `on_exit` ran.
#[derive(Clone)]
struct ExitProbe {
    exits: Arc<Mutex<Vec<ServerExit>>>,
    ring_shutdown_at_exit: Arc<Mutex<Option<bool>>>,
    grabbed: Arc<Mutex<Option<Arc<Mutex<Ring>>>>>,
}

impl ExitProbe {
    fn new() -> Self {
        Self {
            exits: Arc::new(Mutex::new(Vec::new())),
            ring_shutdown_at_exit: Arc::new(Mutex::new(None)),
            grabbed: Arc::new(Mutex::new(None)),
        }
    }
}

/// Handler that grabs the ring on every command and optionally crashes on
/// one command id.
struct ExitRecordingHandler {
    probe: ExitProbe,
    crash_on: i32,
}

impl ExitRecordingHandler {
    fn new(probe: ExitProbe) -> Self {
        Self { probe, crash_on: 0 }
    }
}

impl CommandHandler for ExitRecordingHandler {
    fn handle(&mut self, ctx: &CommandContext, command: i32, _payload: &[u8]) -> CommandOutcome {
        *self
            .probe
            .grabbed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&ctx.ring));
        if command == self.crash_on {
            CommandOutcome::Crash
        } else {
            CommandOutcome::Reply {
                status: STATUS_OK,
                payload: Vec::new(),
            }
        }
    }

    fn on_exit(&mut self, _ctx: &CommandContext, exit: ServerExit) {
        let grabbed = self
            .probe
            .grabbed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shutdown = grabbed
            .as_ref()
            .map(|ring| {
                ring.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_shutdown()
            })
            .unwrap_or(false);
        drop(grabbed);
        *self
            .probe
            .ring_shutdown_at_exit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shutdown);
        self.probe
            .exits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(exit);
    }
}

fn spawn_until<H: CommandHandler + Send + 'static>(
    server: Server,
    handler: H,
    shutdown: Arc<AtomicBool>,
) -> mpsc::Receiver<ServerExit> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let exit = server.run_until(handler, &shutdown);
        let _ = tx.send(exit);
    });
    rx
}

#[test]
fn test_run_until_pre_set_shutdown_flag_exits_clean() {
    let paths = test_paths("until-pre");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let probe = ExitProbe::new();
    let shutdown = Arc::new(AtomicBool::new(true));
    let rx = spawn_until(
        server,
        ExitRecordingHandler::new(probe.clone()),
        Arc::clone(&shutdown),
    );
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
    let exits = probe
        .exits
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(*exits, vec![ServerExit::CleanShutdown]);
}

#[test]
fn test_run_until_observes_shutdown_flag_set_during_poll() {
    let paths = test_paths("until-mid");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let probe = ExitProbe::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let setter = Arc::clone(&shutdown);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        setter.store(true, Ordering::Relaxed);
    });
    let rx = spawn_until(
        server,
        ExitRecordingHandler::new(probe.clone()),
        Arc::clone(&shutdown),
    );
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));
    let exits = probe
        .exits
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(*exits, vec![ServerExit::CleanShutdown]);
}

#[test]
fn test_on_exit_runs_once_before_cleanup_on_shutdown() {
    let paths = test_paths("on-exit-shutdown");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut client = connect(&paths.ctrl);
    let probe = ExitProbe::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let rx = spawn_until(
        server,
        ExitRecordingHandler::new(probe.clone()),
        Arc::clone(&shutdown),
    );

    send_request(&mut client, CMD_VI_OPEN, &[]);
    assert_eq!(read_response(&mut client).0, STATUS_OK);
    send_request(&mut client, CMD_SHUTDOWN, &[]);
    assert_eq!(read_response(&mut client).0, STATUS_OK);
    assert!(matches!(exit_of(&rx), ServerExit::CleanShutdown));

    let exits = probe
        .exits
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(*exits, vec![ServerExit::CleanShutdown]);
    drop(exits);
    // The hook ran before cleanup: the ring was still live there...
    assert_eq!(
        *probe
            .ring_shutdown_at_exit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Some(false)
    );
    // ...and cleanup shut it down afterwards.
    let grabbed = probe
        .grabbed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ring = grabbed.as_ref().expect("handler grabbed the ring");
    assert!(
        ring.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_shutdown()
    );
}

#[test]
fn test_on_exit_sees_crash_kind_and_ring_stays_live() {
    let paths = test_paths("on-exit-crash");
    let server = Server::bind(config(&paths)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut client = connect(&paths.ctrl);
    let probe = ExitProbe::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut handler = ExitRecordingHandler::new(probe.clone());
    handler.crash_on = CMD_VENC_SET_IFRAME;
    let rx = spawn_until(server, handler, Arc::clone(&shutdown));

    send_request(&mut client, CMD_VENC_SET_IFRAME, &[]);
    assert!(matches!(exit_of(&rx), ServerExit::Crash));

    let exits = probe
        .exits
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(*exits, vec![ServerExit::Crash]);
    drop(exits);
    // Crash-only policy: the hook saw the ring still live and cleanup did
    // not mark it shut down.
    assert_eq!(
        *probe
            .ring_shutdown_at_exit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Some(false)
    );
    let grabbed = probe
        .grabbed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ring = grabbed.as_ref().expect("handler grabbed the ring");
    assert!(
        !ring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_shutdown()
    );
}
