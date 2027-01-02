//! `vendor-daemon` binary entry point.
//!
//! Initializes logging and the shutdown-signal handlers, binds the three
//! control/frame sockets and the shared ring with the C daemon's default
//! paths, and runs the server loop until `CMD_SHUTDOWN`, a shutdown signal,
//! or a fatal condition. The crash-only policy is preserved: on a server
//! crash the process exits immediately (code 1) without ring unmap/unlink
//! or socket cleanup, and the supervisor restarts the daemon pair.

use vendor_daemon_rs::logging;
use vendor_daemon_rs::protocol::STATUS_ERROR;
use vendor_daemon_rs::server::{
    CommandContext, CommandHandler, CommandOutcome, Server, ServerConfig, ServerExit,
};
use vendor_daemon_rs::sys;

/// Temporary command handler until the real backend is wired: replies
/// `STATUS_ERROR` to every command (no hardware surface yet) and preserves
/// the crash-only exit policy.
struct NoopHandler;

impl CommandHandler for NoopHandler {
    fn handle(&mut self, _ctx: &CommandContext, _command: i32, _payload: &[u8]) -> CommandOutcome {
        CommandOutcome::Reply {
            status: STATUS_ERROR,
            payload: Vec::new(),
        }
    }

    fn on_exit(&mut self, _ctx: &CommandContext, exit: ServerExit) {
        if exit == ServerExit::Crash {
            // Crash-only policy (C `main.c`): exit immediately so the
            // supervisor restarts the pair; the ring keeps its mapping and
            // the sockets keep their paths for the next generation.
            sys::exit_now(1);
        }
        // CleanShutdown: nothing to stop yet (push workers arrive with the
        // backend); the server core tears down the ring and sockets.
    }
}

fn main() {
    let logger = logging::init();
    logger.info("vendor-daemon starting");

    // Install SIGINT/SIGTERM/SIGHUP shutdown handling and ignore SIGPIPE
    // before the poll loop, as C `main.c` does.
    sys::signals::install();

    let server = match Server::bind(ServerConfig::default()) {
        Ok(server) => server,
        Err(err) => {
            logger.error(&format!("failed to bind daemon sockets/ring: {err}"));
            sys::exit_now(1);
        }
    };

    let exit = server.run_until(NoopHandler, sys::signals::shutdown_flag());
    match exit {
        ServerExit::CleanShutdown => logger.info("vendor-daemon exiting cleanly"),
        // Unreachable with `NoopHandler` (its hook exits on Crash); keep the
        // crash-only guarantee explicit for any future handler.
        ServerExit::Crash => sys::exit_now(1),
    }
}
