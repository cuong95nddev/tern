//! Background sessions: the `tern --server` daemon that keeps terminals
//! running while Tern is closed, and the client the UI talks to it with.

mod agent_probe;
mod chat;
pub mod client;
#[cfg(unix)]
pub mod fdpass;
pub mod host;
#[cfg(unix)]
pub mod images;
pub mod notify;
pub mod observer;
pub mod paths;
pub mod proto;
pub mod server;
pub mod services;
pub mod viewer;
#[cfg(windows)]
mod winsec;
#[cfg(windows)]
mod wmi;

/// The daemon's socket: a Unix domain socket, on Windows too (AF_UNIX,
/// Windows 10 1803 and later).
#[cfg(unix)]
pub(crate) use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
pub(crate) use uds_windows::{UnixListener, UnixStream};

/// A mutex a panic while it was held doesn't poison for the rest: one
/// session or client that panics mustn't take the whole daemon with it.
pub(crate) trait Locked<T> {
    fn locked(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> Locked<T> for std::sync::Mutex<T> {
    fn locked(&self) -> std::sync::MutexGuard<'_, T> {
        self.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
