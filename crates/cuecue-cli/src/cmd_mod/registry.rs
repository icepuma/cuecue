//! `cue mod registry` (Go's `runModRegistry`): a scratch in-memory module registry.

use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use cuecue_registry::server::{Memory, Server};

use crate::{Fail, Result};

/// Serves an empty registry with immutable tags on `addr` (default `localhost:0`), logging each
/// tag pushed, until SIGINT or SIGTERM; then shuts down, giving requests in progress 2s.
pub(super) fn registry(addr: Option<&str>) -> Result<()> {
    let addr = addr.unwrap_or("localhost:0");
    let mut mem = Memory::default();
    mem.on_tag = Some(Box::new(|repo, tag| println!("tagged {repo}@{tag}")));
    let mem = Mutex::new(mem);
    let server = Server::listen(
        addr,
        Arc::new(move |req| {
            mem.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .serve(req)
        }),
    )
    .map_err(|e| {
        // Go's `net.OpError` text, with the OS message as `syscall.Errno` reads.
        let e = e.to_string();
        let e = e.split(" (os error ").next().unwrap_or(&e);
        let mut c = e.chars();
        let e: String = c
            .next()
            .map_or_default(|f| f.to_lowercase().chain(c).collect());
        Fail::new(format!("listen tcp {addr}: {e}"))
    })?;
    println!("listening on {}", server.addr());
    let (tx, rx) = mpsc::channel();
    crate::signal::notify(&[crate::signal::SIGINT, crate::signal::SIGTERM], tx, ())
        .map_err(|e| Fail::new(e.to_string()))?;
    let _ = rx.recv();
    if !server.shutdown(Duration::from_secs(2)) {
        println!("HTTP server Shutdown: context deadline exceeded");
        return Err(Fail::new("context deadline exceeded"));
    }
    Ok(())
}
