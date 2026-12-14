//! Single-instance IPC over a Unix domain socket so launching `nitium [URL...]` while
//! another instance is running opens a new window in the running process instead of
//! fighting over the CEF profile lock.

use std::path::PathBuf;

/// Attempts to forward `args` to an already-running Nitium instance for the active profile.
/// Returns `true` when the request was delivered and the caller should exit immediately.
pub fn try_forward_to_running_instance(args: &[String]) -> bool {
    if std::env::var_os("NITIUM_ALLOW_MULTIPLE_INSTANCES")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return false;
    }

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let Some(profile) = nitium_store::profile::Profile::default_location() else {
            return false;
        };
        let sock_path = profile.ipc_socket_path();
        let Ok(mut stream) = UnixStream::connect(&sock_path) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let mut payload = String::from("OPEN_WINDOW\n");
        for arg in args {
            let clean = arg.replace(['\r', '\n'], "");
            if !clean.is_empty() {
                payload.push_str(&clean);
                payload.push('\n');
            }
        }
        stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok()
    }

    #[cfg(not(unix))]
    {
        let _ = args;
        false
    }
}

/// Owns the single-instance listening socket and removes it on drop.
pub struct InstanceServer {
    socket_path: Option<PathBuf>,
}

impl InstanceServer {
    pub fn start(on_open_window: impl Fn(Vec<String>) + Send + 'static) -> Self {
        if std::env::var_os("NITIUM_ALLOW_MULTIPLE_INSTANCES")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        {
            return Self { socket_path: None };
        }

        #[cfg(unix)]
        {
            use std::io::{BufRead, BufReader};
            use std::os::unix::net::UnixListener;

            let Some(profile) = nitium_store::profile::Profile::default_location() else {
                return Self { socket_path: None };
            };
            let sock_path = profile.ipc_socket_path();
            if let Some(parent) = sock_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            // Remove any stale socket left behind by an unclean exit.
            let _ = std::fs::remove_file(&sock_path);
            let listener = match UnixListener::bind(&sock_path) {
                Ok(l) => l,
                Err(err) => {
                    eprintln!(
                        "nitium: cannot bind single-instance socket {}: {err}",
                        sock_path.display()
                    );
                    return Self { socket_path: None };
                }
            };
            let _ = std::thread::Builder::new()
                .name("nitium-instance-ipc".into())
                .spawn(move || {
                    for conn in listener.incoming().flatten() {
                        let reader = BufReader::new(conn);
                        let mut lines = reader.lines();
                        let Some(Ok(header)) = lines.next() else {
                            continue;
                        };
                        if header.trim() != "OPEN_WINDOW" {
                            continue;
                        }
                        let urls: Vec<String> = lines
                            .flatten()
                            .map(|l| l.trim().to_string())
                            .filter(|l| !l.is_empty())
                            .collect();
                        on_open_window(urls);
                    }
                });
            Self {
                socket_path: Some(sock_path),
            }
        }

        #[cfg(not(unix))]
        {
            let _ = on_open_window;
            Self { socket_path: None }
        }
    }
}

impl Drop for InstanceServer {
    fn drop(&mut self) {
        if let Some(path) = self.socket_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}
