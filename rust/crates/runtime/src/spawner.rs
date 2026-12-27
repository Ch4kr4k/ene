//! Starts programs from one thread that lives as long as ene does.
//!
//! The sandbox (`bwrap --die-with-parent`) asks the kernel to be killed when
//! its parent dies, and the kernel takes the *thread* that started it for the
//! parent. Tools run on threads that end after a few idle seconds or with the
//! turn, and a background job started on one was killed along with it.

use std::io;
use std::sync::{mpsc, Mutex, OnceLock, PoisonError};

type Work = Box<dyn FnOnce() + Send>;

fn queue() -> &'static Mutex<mpsc::Sender<Work>> {
    static QUEUE: OnceLock<Mutex<mpsc::Sender<Work>>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let (sender, work) = mpsc::channel::<Work>();
        // If this fails the receiver is gone, and `spawn_lasting` says so.
        let _ = std::thread::Builder::new()
            .name("ene-spawner".to_string())
            .spawn(move || work.into_iter().for_each(|work| work()));
        Mutex::new(sender)
    })
}

/// Runs `spawn`, which starts a program, on the lasting thread.
pub(crate) fn spawn_lasting<T: Send + 'static>(
    spawn: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let gone = || io::Error::other("the thread that starts programs has ended");
    let (reply, result) = mpsc::channel();
    queue()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send(Box::new(move || {
            let _ = reply.send(spawn());
        }))
        .map_err(|_| gone())?;
    result.recv().map_err(|_| gone())?
}
