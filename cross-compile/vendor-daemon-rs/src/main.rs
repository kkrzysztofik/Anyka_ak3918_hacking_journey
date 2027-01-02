//! `vendor-daemon` binary entry point.
//!
//! Initializes logging and the shutdown-signal handlers, binds the three
//! control/frame sockets and the shared ring with the C daemon's default
//! paths, and runs the server loop until `CMD_SHUTDOWN`, a shutdown signal,
//! or a fatal condition. The crash-only policy is preserved: on a server
//! crash the process exits immediately (code 1) without ring unmap/unlink
//! or socket cleanup, and the supervisor restarts the daemon pair.

use vendor_daemon_rs::backend::Backend;
use vendor_daemon_rs::logging;
use vendor_daemon_rs::server::{Server, ServerConfig, ServerExit};
use vendor_daemon_rs::sys;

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

    // The backend owns the hardware state and the command dispatch; its
    // exit hook applies the crash-only policy.
    let backend = Backend::new(server.context());
    let exit = server.run_until(backend, sys::signals::shutdown_flag());
    match exit {
        ServerExit::CleanShutdown => logger.info("vendor-daemon exiting cleanly"),
        // Unreachable with `Backend` (its hook exits on Crash); keep the
        // crash-only guarantee explicit for any future change.
        ServerExit::Crash => sys::exit_now(1),
    }
}
