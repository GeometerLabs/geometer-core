//! systemd's notify protocol (`sd_notify`), without a library: a datagram to the socket named by
//! `NOTIFY_SOCKET`. `READY=1` says the Guard is serving; `WATCHDOG=1` is sent only while the Guard's own
//! self-check passes, so a Guard that is stuck stops sending it and systemd (with `WatchdogSec=`) restarts it.
//! Outside systemd the variable is absent and everything here does nothing.

use std::os::unix::net::UnixDatagram;
use std::time::Duration;

/// Send `msg` to the socket in `NOTIFY_SOCKET`. Returns whether there was a socket and it took the message.
pub fn send(msg: &str) -> bool {
    match std::env::var("NOTIFY_SOCKET") {
        Ok(p) if !p.is_empty() => send_to(&p, msg),
        _ => false,
    }
}

/// Send `msg` to a notify socket given as systemd does: a path, or `@name` for an abstract socket (Linux).
pub fn send_to(socket: &str, msg: &str) -> bool {
    let Ok(s) = UnixDatagram::unbound() else { return false };
    if let Some(name) = socket.strip_prefix('@') {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;
            return std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
                .and_then(|a| s.send_to_addr(msg.as_bytes(), &a))
                .is_ok();
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = name;
            return false;
        }
    }
    s.send_to(msg.as_bytes(), socket).is_ok()
}

/// How often systemd wants `WATCHDOG=1`: half of `WATCHDOG_USEC`, as `sd_watchdog_enabled` advises. `None`
/// when no watchdog is set, or it is meant for another process.
pub fn watchdog_interval() -> Option<Duration> {
    let usec: u64 = std::env::var("WATCHDOG_USEC").ok()?.parse().ok().filter(|u| *u > 0)?;
    if let Some(pid) = std::env::var("WATCHDOG_PID").ok().and_then(|p| p.parse::<u32>().ok())
        && pid != std::process::id()
    {
        return None;
    }
    Some(Duration::from_micros(usec / 2))
}

/// One heartbeat: `WATCHDOG=1` to `socket`, only when `healthy()` says the Guard can serve. Returns whether
/// it was sent.
pub fn heartbeat(socket: &str, healthy: impl FnOnce() -> bool) -> bool {
    healthy() && send_to(socket, "WATCHDOG=1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recv(s: &UnixDatagram) -> Option<String> {
        s.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut b = [0u8; 64];
        s.recv(&mut b).ok().map(|n| String::from_utf8_lossy(&b[..n]).to_string())
    }

    #[test]
    fn the_heartbeat_is_sent_only_after_a_passing_self_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify");
        let sock = UnixDatagram::bind(&path).unwrap();
        let p = path.to_str().unwrap();
        assert!(heartbeat(p, || true));
        assert_eq!(recv(&sock).as_deref(), Some("WATCHDOG=1"));
        // A stuck Guard fails its check: nothing is sent, so systemd's timer runs out.
        assert!(!heartbeat(p, || false));
        assert_eq!(recv(&sock), None);
        assert!(send_to(p, "READY=1"));
        assert_eq!(recv(&sock).as_deref(), Some("READY=1"));
    }

    #[test]
    fn no_socket_or_a_missing_one_is_not_an_error() {
        assert!(!send_to("/nonexistent/notify", "READY=1"));
    }
}
