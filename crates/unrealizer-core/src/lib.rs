#![warn(clippy::all)]

//! Core library for Unrealizer: binary I/O, package parsing, and (in later
//! stages) IR conversion and target-format serialization.

pub mod assets;
pub mod binary;
pub mod codecs;
pub mod compression;
pub mod convert;
pub mod error;
pub mod export;
pub mod ir;
pub mod package;

pub use error::{ParseError, Result};
