#![warn(clippy::all)]

//! Core library for Unrealizer: binary I/O, package parsing, and (in later
//! stages) IR conversion and target-format serialization.

pub mod binary;
pub mod compression;
pub mod error;
pub mod package;

pub use error::{ParseError, Result};
