//! Local speech-to-text: everything runs on this machine, nothing is sent.

pub mod cli;
pub mod engine;
pub mod feed;
pub mod fetch;
pub mod file;
pub mod filler;
pub mod models;
pub mod queue;
pub mod switch;
pub mod worker;
