//! Whether NordVPN is connected.
//!
//! [`check`] asks at most once a second and shares that answer between
//! callers (see its comment). To ask, it runs `/usr/bin/nordvpn status` by
//! absolute path, with stdin closed and a cleared environment, waits at most
//! five seconds (then kills it), and looks for the exact line
//! `Status: Connected`. Anything else counts as not connected: a missing
//! program, a failure to start, a non-zero exit, a timeout, or any other
//! output. This is the only code in key-gate that runs another program.
//!
//! The environment holds one variable, `HOME=/run/key-gate` ([`HOME`]): the
//! NordVPN command refuses to run without a writable home folder and keeps
//! its own log under it. The systemd unit's `RuntimeDirectory=key-gate`
//! creates `/run/key-gate`, owned by key-gate's user and emptied when the
//! service stops. Nothing of key-gate's is stored there.
//!
//! The check only lets a refusal say why. The real guarantee is the firewall
//! rule in `deploy/firewall.nft`, which lets key-gate's user send only over
//! loopback and NordVPN's own interface, so a request cannot leave over the
//! normal network even if the VPN drops after this check or its answer.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Whether NordVPN is connected, and if not, a fixed label for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vpn {
    Connected,
    Down(&'static str),
}

/// The NordVPN command, by absolute path.
const PROGRAM: &str = "/usr/bin/nordvpn";
/// The home folder the NordVPN command is given.
const HOME: &str = "/run/key-gate";
/// How long the NordVPN command may take.
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long NordVPN's answer is reused.
const FRESH: Duration = Duration::from_secs(1);

/// NordVPN's last answer and when it arrived, shared by every request.
static LAST: Mutex<Option<(Instant, Vpn)>> = Mutex::new(None);

/// Asks NordVPN whether it is connected, at most once a second. Concurrent
/// callers wait for the one `nordvpn status` in progress and share its
/// answer, and an answer under a second old is reused. Fails closed. A
/// request that passes on a reused answer just after NordVPN dropped is still
/// stopped by the firewall rule; its app gets the 502 for an unreachable
/// service instead of the NordVPN text.
pub fn check() -> Vpn {
    shared(&LAST, || status(PROGRAM, &["status"], TIMEOUT))
}

/// `last`'s answer while it is under [`FRESH`] old; otherwise `ask`'s, which
/// replaces it. The lock is held while `ask` runs, so callers that arrive
/// meanwhile get its answer instead of asking again. A panic in `ask` leaves
/// `last` as it was, so a poisoned lock is safe to take.
fn shared(last: &Mutex<Option<(Instant, Vpn)>>, ask: impl FnOnce() -> Vpn) -> Vpn {
    let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, vpn)) = last.filter(|(at, _)| at.elapsed() < FRESH) {
        return vpn;
    }
    let vpn = ask();
    *last = Some((Instant::now(), vpn));
    vpn
}

fn status(program: &str, args: &[&str], timeout: Duration) -> Vpn {
    let spawned = Command::new(program)
        .args(args)
        .env_clear()
        .env("HOME", HOME)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(_) => return Vpn::Down("nordvpn could not start"),
    };
    let deadline = Instant::now() + timeout;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Vpn::Down("nordvpn timed out");
            }
        }
    };
    if !exit.success() {
        return Vpn::Down("nordvpn failed");
    }
    let mut output = String::new();
    let read = child
        .stdout
        .take()
        .map(|mut out| out.read_to_string(&mut output));
    match read {
        Some(Ok(_)) => parse(&output),
        _ => Vpn::Down("nordvpn output unreadable"),
    }
}

fn parse(output: &str) -> Vpn {
    if output.lines().any(|line| line == "Status: Connected") {
        Vpn::Connected
    } else {
        Vpn::Down("nordvpn not connected")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const CONNECTED: &str = "Status: Connected\nServer: Example #1\nHostname: vpn.example.org\n\
        IP: 192.0.2.1\nCountry: Example\nCity: Example\nCurrent technology: NORDLYNX\n";
    const DISCONNECTED: &str = "Status: Disconnected\n";

    #[test]
    fn parses_status_output() {
        assert_eq!(parse(CONNECTED), Vpn::Connected);
        assert_eq!(parse(DISCONNECTED), Vpn::Down("nordvpn not connected"));
        assert_eq!(parse(""), Vpn::Down("nordvpn not connected"));
        assert_eq!(
            parse("Status: Connected?\n"),
            Vpn::Down("nordvpn not connected")
        );
    }

    #[test]
    fn fails_closed_for_a_missing_program() {
        let vpn = status("/nonexistent/nordvpn", &["status"], TIMEOUT);
        assert_eq!(vpn, Vpn::Down("nordvpn could not start"));
    }

    #[test]
    fn fails_closed_for_a_non_zero_exit() {
        // The NordVPN command's answer when it has no home folder.
        let fatal = "echo '2000/01/01 00:00:00 [Fatal] cannot get user home dir'; exit 1";
        assert_eq!(shell(fatal), Vpn::Down("nordvpn failed"));
        // A non-zero exit is down even when the output says connected.
        assert_eq!(
            shell("echo 'Status: Connected'; exit 1"),
            Vpn::Down("nordvpn failed")
        );
    }

    #[test]
    fn fails_closed_on_timeout() {
        let started = Instant::now();
        let vpn = status(
            "/bin/sh",
            &["-c", "exec /usr/bin/sleep 10"],
            Duration::from_millis(200),
        );
        assert_eq!(vpn, Vpn::Down("nordvpn timed out"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn reads_connected_from_a_program() {
        assert_eq!(
            shell("printf 'Status: Connected\\nServer: Example #1\\n'"),
            Vpn::Connected
        );
    }

    const DOWN: Vpn = Vpn::Down("test: not connected");

    #[test]
    fn reuses_an_answer_under_a_second_old() {
        let last = Mutex::new(None);
        let asked = AtomicUsize::new(0);
        let ask = || {
            asked.fetch_add(1, Ordering::SeqCst);
            Vpn::Connected
        };
        assert_eq!(shared(&last, ask), Vpn::Connected);
        assert_eq!(shared(&last, ask), Vpn::Connected);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn asks_again_after_a_second() {
        let last = Mutex::new(None);
        assert_eq!(shared(&last, || Vpn::Connected), Vpn::Connected);
        thread::sleep(FRESH + Duration::from_millis(50));
        // The connected answer is too old: NordVPN is asked, and its down
        // answer is used and then reused.
        assert_eq!(shared(&last, || DOWN), DOWN);
        assert_eq!(shared(&last, || Vpn::Connected), DOWN);
    }

    #[test]
    fn concurrent_callers_share_one_answer() {
        const CALLERS: usize = 32;
        let last = Mutex::new(None);
        let asked = AtomicUsize::new(0);
        let start = Barrier::new(CALLERS);
        let ask = || {
            asked.fetch_add(1, Ordering::SeqCst);
            // The other callers arrive while this one asks.
            thread::sleep(Duration::from_millis(100));
            Vpn::Connected
        };
        thread::scope(|scope| {
            let callers: Vec<_> = (0..CALLERS)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        shared(&last, ask)
                    })
                })
                .collect();
            for caller in callers {
                assert_eq!(caller.join().unwrap(), Vpn::Connected);
            }
        });
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failed_or_down_answer_still_refuses() {
        // A NordVPN command that cannot run is down, and that answer is
        // reused for the next caller.
        let last = Mutex::new(None);
        let missing = || status("/nonexistent/nordvpn", &["status"], TIMEOUT);
        assert_eq!(shared(&last, missing), Vpn::Down("nordvpn could not start"));
        assert_eq!(
            shared(&last, || Vpn::Connected),
            Vpn::Down("nordvpn could not start")
        );
        // So is a down answer.
        let last = Mutex::new(None);
        assert_eq!(shared(&last, || DOWN), DOWN);
        assert_eq!(shared(&last, || Vpn::Connected), DOWN);
    }

    /// Runs a shell script in the NordVPN command's place.
    fn shell(script: &str) -> Vpn {
        status("/bin/sh", &["-c", script], TIMEOUT)
    }
}
