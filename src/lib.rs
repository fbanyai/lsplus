//! lsplus: fast `ls` / `find` for Windows that reads NTFS metadata directly.
//!
//! The binary is a thin wrapper over [`app::run`]. The library form exists so that
//! integration tests and benchmarks can drive each engine directly.
#![deny(unsafe_code)]

#[cfg(not(windows))]
compile_error!("lsplus supports Windows only");

pub mod app;
pub mod cache;
pub mod cli;
pub mod filter;
pub mod index;
pub mod live;
pub mod output;
pub mod search;
pub mod walk;

#[allow(unsafe_code)]
pub mod ntfs;
