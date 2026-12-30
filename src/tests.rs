// SPDX-License-Identifier: BUSL-1.1
//! What doesn't need two computers.

/// Ends the tests once they have gone on for as many seconds as `TESTS_END_AFTER` says, if it is set (ci/mutants.sh). One that waits for good, also in
/// a thread of its own, fails so. Whatever makes something to test calls this.
fn end_in_time() {
    static BEGUN: std::sync::Once = std::sync::Once::new();
    let seconds = std::env::var("TESTS_END_AFTER")
        .ok()
        .and_then(|seconds| seconds.parse().ok());
    if let Some(seconds) = seconds {
        BEGUN.call_once(|| {
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(seconds));
                eprintln!("the tests went on for too long");
                std::process::abort();
            });
        });
    }
}

// There is a server on Linux alone.
mod asked;
#[cfg(target_os = "linux")]
mod changes;
#[cfg(target_os = "linux")]
mod cuts;
mod journals;
#[cfg(target_os = "linux")]
mod listings;
#[cfg(target_os = "linux")]
mod made;
#[cfg(target_os = "linux")]
mod marks;
#[cfg(target_os = "linux")]
mod over_a_portal;
#[cfg(target_os = "linux")]
mod records;
#[cfg(target_os = "linux")]
mod sessions;
#[cfg(target_os = "linux")]
mod views;

#[cfg(target_os = "linux")]
use listings::*;
