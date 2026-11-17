//! One Lumen at a time.
//!
//! Nothing used to stop a second copy of the app. Each copy drew its own status
//! item and its own popover, and each tried to register ⌘⇧L; the newcomer lost
//! the registration and painted the shortcut as unavailable while the first
//! copy kept working. Two menu bar icons that disagree about the light is the
//! failure this guard exists to prevent.
//!
//! The primary instance binds a Unix socket beside the config. A newcomer that
//! finds a live listener asks it to show itself and exits, so it never reaches
//! `NSApplication` and never draws anything. A socket with nobody behind it is
//! what a killed process leaves (`panic = "abort"` skips `Drop`), so it is
//! replaced rather than treated as an instance.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::Config;

/// What a newcomer says to the instance that already owns the menu bar. The
/// payload is not authoritative -- reaching the socket at all is the message --
/// but an honest protocol beats a bare connect.
const SHOW: &[u8] = b"show\n";

/// The outcome of asking to be the app.
pub enum Acquire {
    /// This process is the app: it owns the socket and must poll it.
    Primary(InstanceGuard),
    /// Another Lumen was running, and has been asked to show its popover.
    AlreadyRunning,
}

/// The primary instance's socket, and the right to be the primary.
///
/// Dropping it removes the file so the next launch starts cleanly; a crash can
/// skip the drop, which `acquire` handles as a stale socket.
pub struct InstanceGuard {
    listener: UnixListener,
    path: PathBuf,
}

impl InstanceGuard {
    /// How many launch requests arrived since the last call.
    ///
    /// Called from the run loop, which already turns every 25ms. Non-blocking:
    /// the listener is in non-blocking mode, so an idle app does no work here.
    pub fn drain_requests(&self) -> usize {
        let mut count = 0;
        // `would_block` is the ordinary idle case, and a client that gives up
        // mid-accept is not worth retrying.
        while let Ok((mut stream, _)) = self.listener.accept() {
            count += 1;
            // A well-behaved client closes after writing, so this read returns
            // at once. The timeout is for a client that does not, which must
            // not stall the main thread.
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let mut buf = [0u8; 32];
            let _ = stream.read(&mut buf);
        }
        count
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// `~/.lumen/app.sock`, next to the config so `LUMEN_HOME` isolates a dev run.
pub fn socket_path() -> PathBuf {
    Config::path().with_file_name("app.sock")
}

fn bind(path: &Path) -> std::io::Result<InstanceGuard> {
    let listener = UnixListener::bind(path)?;
    listener.set_nonblocking(true)?;
    // The socket is a channel into a process that holds the device's local key,
    // so it is restricted like the config rather than left at the umask default.
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    Ok(InstanceGuard {
        listener,
        path: path.to_path_buf(),
    })
}

/// Ask to be the app. Returns `Primary` when this process won, and
/// `AlreadyRunning` after telling the winner to show itself.
///
/// `Err` means the guard could not be set up at all (for example a read-only
/// home). Callers may start anyway; a duplicate icon is a worse product than no
/// duplicate, but refusing to launch is worse than both.
pub fn acquire(path: &Path) -> Result<Acquire, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }

    // A live listener is another Lumen. Nothing else is listening on a path we
    // own, so this probe is also how a stale file is told apart from the app.
    if let Ok(mut stream) = UnixStream::connect(path) {
        let _ = stream.write_all(SHOW);
        return Ok(Acquire::AlreadyRunning);
    }

    match bind(path) {
        Ok(guard) => Ok(Acquire::Primary(guard)),
        Err(first) => {
            // Either a crashed process left the file behind, or another Lumen
            // bound between the probe above and this bind. Ask once more before
            // treating the file as garbage.
            if let Ok(mut stream) = UnixStream::connect(path) {
                let _ = stream.write_all(SHOW);
                return Ok(Acquire::AlreadyRunning);
            }
            if first.kind() != ErrorKind::AddrInUse {
                return Err(format!("bind {}: {first}", path.display()));
            }
            let _ = std::fs::remove_file(path);
            bind(path).map(Acquire::Primary).map_err(|e| {
                format!(
                    "bind {} after removing the stale socket: {e}",
                    path.display()
                )
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A socket path of our own, short enough for `sockaddr_un`'s 104-byte
    /// limit even under the long per-user temp directory.
    fn temp_socket() -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir();
        dir.join(format!("lumen-{}-{n}.sock", std::process::id()))
    }

    fn expect_primary(acquired: Acquire) -> InstanceGuard {
        match acquired {
            Acquire::Primary(guard) => guard,
            Acquire::AlreadyRunning => panic!("expected to be the primary instance"),
        }
    }

    /// Whether this environment permits connecting to local Unix domain sockets.
    ///
    /// Sandboxed environments (such as macOS `sandbox-exec` without network
    /// outbound permissions) deny `connect()` on Unix sockets with `EPERM`.
    fn unix_sockets_connectable() -> bool {
        let probe = temp_socket();
        let Ok(listener) = UnixListener::bind(&probe) else {
            return false;
        };
        let connectable = match UnixStream::connect(&probe) {
            Ok(_) => true,
            Err(e) => {
                e.kind() != std::io::ErrorKind::PermissionDenied && e.raw_os_error() != Some(1)
            }
        };
        drop(listener);
        let _ = std::fs::remove_file(&probe);
        connectable
    }

    #[test]
    fn a_second_instance_defers_to_the_first_and_asks_it_to_show() {
        if !unix_sockets_connectable() {
            eprintln!("skipping: Unix socket connect not permitted in sandbox");
            return;
        }

        let path = temp_socket();
        let first = expect_primary(acquire(&path).expect("first acquire"));

        assert!(matches!(
            acquire(&path).expect("second acquire"),
            Acquire::AlreadyRunning
        ));
        assert_eq!(
            first.drain_requests(),
            1,
            "the newcomer's request must reach the running instance"
        );
        assert_eq!(first.drain_requests(), 0, "requests are consumed once");
    }

    #[test]
    fn a_socket_left_by_a_crash_does_not_block_the_next_launch() {
        let path = temp_socket();
        // A real stale socket: bind, then close the fd behind the path. That is
        // the state `panic = "abort"` leaves when it skips `Drop`.
        let listener = UnixListener::bind(&path).expect("plant the stale socket");
        let raw = listener.into_raw_fd();
        drop(unsafe { OwnedFd::from_raw_fd(raw) });
        assert!(
            path.exists(),
            "precondition: the file outlives the listener"
        );

        drop(expect_primary(
            acquire(&path).expect("a stale socket is not a running instance"),
        ));
        assert!(!path.exists(), "the guard owns its socket file");
    }

    #[test]
    fn two_socket_paths_are_independent_instances() {
        // `LUMEN_HOME` moves the socket, so a dev run and an installed run do
        // not fight over one guard.
        let a = temp_socket();
        let b = temp_socket();

        let _first = expect_primary(acquire(&a).expect("a"));
        let _second = expect_primary(acquire(&b).expect("b"));
    }

    #[test]
    fn an_idle_primary_reports_nothing() {
        let path = temp_socket();
        let guard = expect_primary(acquire(&path).expect("acquire"));
        assert_eq!(guard.drain_requests(), 0);
    }
}
