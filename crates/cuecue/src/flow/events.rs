//! Work from other threads done while run loops wait for their tasks.
//!
//! Go serves the requests to a service on goroutines of their own, each running a forked
//! run loop over the configuration while the command's run loop goes on. The configuration
//! lives on the controller's thread here, so the work comes to that thread: a [`Waker`]
//! wakes the run loop waiting there, which calls its [`Host`].

use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use super::{Controller, Data, TaskError};
use crate::context::Context;

/// What the run loop waits for.
pub(super) enum Msg {
    /// Task `.0` is done.
    Done(usize, Result<Option<Data>, TaskError>),
    /// A [`Waker`] woke the loop.
    Wake,
}

/// The host of run loops.
pub trait Host {
    /// Called with the run loop after the tasks' states change (Go's `Config.UpdateFunc`)
    /// and whenever a [`Waker`] wakes it.
    fn update(&self, ctx: &mut Context, c: &Controller);
}

/// Wakes the run loop waiting on the configuration's thread: the innermost one, if a host
/// runs a loop of its own.
#[derive(Clone, Default)]
pub struct Waker(Arc<Mutex<Vec<Sender<Msg>>>>);

impl std::fmt::Debug for Waker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waker").finish_non_exhaustive()
    }
}

impl Waker {
    /// Wakes the waiting run loop, if any.
    pub fn wake(&self) {
        let loops = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = loops.last() {
            let _ = tx.send(Msg::Wake);
        }
    }

    /// Makes `tx` the channel of the waiting run loop until the guard is dropped.
    pub(super) fn enter(&self, tx: Sender<Msg>) -> Entered {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(tx);
        Entered(self.clone())
    }
}

/// A run loop that a [`Waker`] wakes.
pub(super) struct Entered(Waker);

impl Drop for Entered {
    fn drop(&mut self) {
        (self.0)
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
    }
}

/// The host of a run loop and the waker that wakes it (a [`super::Config::events`]).
#[derive(Clone)]
pub struct Events {
    pub(super) host: Rc<dyn Host>,
    pub(super) waker: Waker,
}

impl Events {
    pub fn new(host: Rc<dyn Host>, waker: Waker) -> Events {
        Events { host, waker }
    }
}

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Events").finish_non_exhaustive()
    }
}
