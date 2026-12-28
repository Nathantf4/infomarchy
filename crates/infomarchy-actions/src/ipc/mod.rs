//! Unix-socket IPC (`$XDG_RUNTIME_DIR/infomarchy.sock`). **Frozen**
//! (architect). Protocol: see `infomarchy_core::ipc`.

pub mod client;
pub mod server;

pub use client::send;
pub use server::{bind, serve, serve_bound, IpcRequest};
