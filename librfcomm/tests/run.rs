//! Tests for `rfcomm::run()`. This needs to be called from the main thread, which
//! is not possible with the standard test harness.

use std::panic::catch_unwind;
use std::time::{Duration, Instant};


fn main() {
    test_result();
    test_timer();
    test_panic();
    test_wait_closed();
    test_not_running();

    println!("all tests passed");
}

/// Using a runtime without `rfcomm::run()` must not block forever, also not after
/// that has returned. Only applies to macOS, where this cannot work.
fn test_not_running() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let session = async { tokio::time::timeout(Duration::from_secs(20), rfcomm::Session::new()).await };

    let result = runtime.block_on(session).expect("timed out");
    assert!(!cfg!(target_os = "macos") || result.is_err());
}

fn test_result() {
    // Repeat this to catch races between starting and stopping the event loop.
    for i in 0..1000 {
        assert_eq!(rfcomm::run(move || async move { i }), i);
    }
}

fn test_timer() {
    let start = Instant::now();

    rfcomm::run(|| async { tokio::time::sleep(Duration::from_millis(50)).await });

    assert!(start.elapsed() >= Duration::from_millis(50));
}

/// Must return immediately if there are no connections.
fn test_wait_closed() {
    let wait = || async { tokio::time::timeout(Duration::from_secs(1), rfcomm::wait_closed()).await };

    rfcomm::run(wait).expect("timed out").unwrap();
}

fn test_panic() {
    let result = catch_unwind(|| rfcomm::run(|| async { panic!("expected") }));
    let message = result.unwrap_err();

    assert_eq!(message.downcast_ref::<&str>(), Some(&"expected"));
}
