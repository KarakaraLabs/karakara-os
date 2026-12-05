// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Return `true` if `SIGINT` has been received.
pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

#[cfg(unix)]
extern "C" fn handle_sigint(_sig: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Install a lightweight `SIGINT` handler so `Ctrl+C` logs cleanly and exits with code 130.
#[cfg(unix)]
pub fn install_sigint_handler() {
    // SAFETY: `handle_sigint` only performs an async-signal-safe atomic store.
    unsafe {
        let _ = libc::signal(
            libc::SIGINT,
            handle_sigint as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(unix))]
pub fn install_sigint_handler() {}
