// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Running async network code from blocking worker threads, so that every
//! step ends: done, timed out or cancelled.

use std::{future::Future, io, sync::OnceLock, time::Duration};

use dc_core::Control;
use tokio::runtime::{Builder, Runtime};

/// How often a waiting step looks whether it was cancelled.
pub const POLL: Duration = Duration::from_millis(50);
/// Resolving the name and opening the connection, per address.
pub(crate) const CONNECT: Duration = Duration::from_secs(15);
/// One command and its reply.
pub(crate) const COMMAND: Duration = Duration::from_secs(30);
/// One block of file data.
pub(crate) const DATA: Duration = Duration::from_secs(60);

/// The threads that drive the connections, shared by all of them.
pub(crate) fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("net")
            .enable_all()
            .build()
            .expect("the network runtime starts")
    })
}

/// The error of a cancelled step.
pub(crate) fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// Whether `err` means the user cancelled.
pub(crate) fn is_cancelled(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::Interrupted
}

/// Runs `step` to its end, for at most `limit`. Cancelling `control` ends it
/// within [`POLL`]. Either way `step` is dropped, which closes what it was
/// opening; the connection it used is not usable any more.
pub(crate) fn block<T>(
    control: &Control,
    limit: Duration,
    step: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    if control.is_cancelled() {
        return Err(cancelled());
    }
    runtime().block_on(async {
        let cancel = async {
            while !control.is_cancelled() {
                tokio::time::sleep(POLL).await;
            }
        };
        tokio::select! {
            result = step => result,
            () = cancel => Err(cancelled()),
            () = tokio::time::sleep(limit) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("the server did not answer within {} s", limit.as_secs()),
            )),
        }
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_silent_step_times_out() {
        let err = block::<()>(
            &Control::new(),
            Duration::from_millis(20),
            std::future::pending(),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn cancelling_ends_a_silent_step() {
        let control = Control::new();
        let canceller = {
            let control = control.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                control.cancel();
            })
        };
        let start = Instant::now();
        let err = block::<()>(&control, Duration::from_secs(60), std::future::pending());
        assert!(is_cancelled(&err.unwrap_err()));
        assert!(start.elapsed() < Duration::from_secs(5));
        canceller.join().unwrap();
    }
}
