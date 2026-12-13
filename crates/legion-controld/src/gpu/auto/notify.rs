//! The service's side of systemd's notification protocol (`Type=notify`, `WatchdogSec=`): short
//! datagrams to the socket in `NOTIFY_SOCKET`.

use std::ffi::OsString;
use std::io;
use std::os::linux::net::SocketAddrExt as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::{SocketAddr, UnixDatagram};

use tracing::warn;

const ENV: &str = "NOTIFY_SOCKET";

pub struct Notifier {
    to: Option<(UnixDatagram, SocketAddr)>,
}

impl Notifier {
    /// Silent when the service was not started by systemd.
    pub fn from_env() -> Self {
        Self::new(std::env::var_os(ENV))
    }

    fn new(name: Option<OsString>) -> Self {
        let to = name.filter(|name| !name.is_empty()).and_then(|name| {
            let open = || -> io::Result<_> {
                let address = match name.as_bytes().strip_prefix(b"@") {
                    Some(name) => SocketAddr::from_abstract_name(name)?,
                    None => SocketAddr::from_pathname(&name)?,
                };
                Ok((UnixDatagram::unbound()?, address))
            };
            open()
                .inspect_err(|err| warn!("cannot notify systemd: {err}"))
                .ok()
        });
        Self { to }
    }

    /// Start-up is complete.
    pub fn ready(&self) {
        self.send("READY=1");
    }

    /// The loop still runs; without this for `WatchdogSec=`, systemd kills the service, and the
    /// lock goes with it.
    pub fn alive(&self, status: &str) {
        self.send(&format!("WATCHDOG=1\nSTATUS={status}"));
    }

    pub fn stopping(&self) {
        self.send("STOPPING=1");
    }

    fn send(&self, message: &str) {
        let Some((socket, address)) = &self.to else {
            return;
        };
        if let Err(err) = socket.send_to_addr(message.as_bytes(), address) {
            warn!("cannot notify systemd: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_reach_the_socket() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notify");
        let socket = UnixDatagram::bind(&path).unwrap();
        let notifier = Notifier::new(Some(path.into()));
        let received = || {
            let mut buffer = [0; 256];
            let read = socket.recv(&mut buffer).unwrap();
            String::from_utf8(buffer[..read].to_vec()).unwrap()
        };
        notifier.ready();
        assert_eq!(received(), "READY=1");
        notifier.alive("asleep");
        assert_eq!(received(), "WATCHDOG=1\nSTATUS=asleep");
        notifier.stopping();
        assert_eq!(received(), "STOPPING=1");
        // Not under systemd.
        for name in [None, Some(OsString::new())] {
            Notifier::new(name).ready();
        }
    }
}
