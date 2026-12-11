//! Go's `os/signal.Notify`.

use std::sync::mpsc::Sender;

pub(crate) use signal_hook::consts::{SIGINT, SIGTERM};

/// Sends `msg` on `tx` each time one of `signals` arrives (Go's `signal.Notify`); they no
/// longer end the process.
#[cfg(unix)]
pub(crate) fn notify<T: Clone + Send + 'static>(
    signals: &[i32],
    tx: Sender<T>,
    msg: T,
) -> std::io::Result<()> {
    let mut s = signal_hook::iterator::Signals::new(signals)?;
    std::thread::spawn(move || {
        for _ in s.forever() {
            if tx.send(msg.clone()).is_err() {
                break;
            }
        }
    });
    Ok(())
}

/// Sends `msg` on `tx` each time one of `signals` arrives (Go's `signal.Notify`); they no
/// longer end the process.
#[cfg(not(unix))]
pub(crate) fn notify<T: Clone + Send + 'static>(
    signals: &[i32],
    tx: Sender<T>,
    msg: T,
) -> std::io::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let flag = Arc::new(AtomicBool::new(false));
    for &s in signals {
        signal_hook::flag::register(s, flag.clone())?;
    }
    // Without a way to wait for a signal here, the flag is polled.
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if flag.swap(false, Ordering::SeqCst) && tx.send(msg.clone()).is_err() {
                break;
            }
        }
    });
    Ok(())
}
