//! Piece E5b, the bridge: Basalt loads the model and calls its run_session, which fills one E5Api from the
//! started sessions and hands it to this crate's `e5_main` (native/e5/shim.cpp, native/e5/e5_api.h). This crate
//! is the safe Rust side of that seam: the C struct as `repr(C)`, an `Engine` wrapper whose methods return
//! `Result<_, String>`, the `generate` driver over it, the `Conversation` that keeps one conversation on one slot
//! across runs (its recurrent state in snapshots), the C entry point that compares a run against the recorded
//! requests, the capture mode (E5_MODE=capture) that saves the draft model's training rows, and the agree mode
//! (E5_MODE=agree) that counts how often the model's pick equals the next token of the text. Nothing here
//! touches the GPU.

mod agree;
mod api;
mod capture;
mod conversation;
mod entry;
mod park;
mod serve;

pub use agree::run_with as agree_run_with;
pub use api::{generate, CapturedRows, Engine, E5Api, E5Sampling, Generated, ImageRows};
pub use capture::{fp8_e4m3, run_with};
pub use conversation::{
    check_images, image_mark, resume_at, Conversation, Event, Finish, ImageBlock, Run, RunOptions, Sampling,
    Snapshot, WindowNote,
};
pub use entry::e5_main;
pub use park::{park_budget_mib, Admitted, Drawer, Parked, DEFAULT_PARK_MIB, MIN_PARK_TOKENS};
pub use serve::{im_start_stops, serve, StopIds};