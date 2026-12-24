//! Piece E5b, the bridge: Basalt loads the model and calls its run_session, which fills one E5Api from the
//! started sessions and hands it to this crate's `e5_main` (native/e5/shim.cpp, native/e5/e5_api.h). This crate
//! is the safe Rust side of that seam: the C struct as `repr(C)`, an `Engine` wrapper whose methods return
//! `Result<_, String>`, the `generate` driver over it, the `Conversation` that keeps one conversation on one slot
//! across runs (its recurrent state in snapshots), and the C entry point that compares a run against the
//! recorded requests. Nothing here touches the GPU.

mod api;
mod conversation;
mod entry;
mod serve;

pub use api::{generate, Engine, E5Api, E5Sampling, Generated, ImageRows};
pub use conversation::{
    check_images, image_mark, resume_at, Conversation, Event, Finish, ImageBlock, Run, RunOptions, Sampling,
    Snapshot,
};
pub use entry::e5_main;
pub use serve::{im_start_stops, serve, StopIds};