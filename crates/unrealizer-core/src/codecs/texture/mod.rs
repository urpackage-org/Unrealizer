//! Texture codecs. Each codec decodes a source payload to tightly-packed
//! RGBA8; encoders are added as target-format serialization needs them.

pub mod p8;

pub use p8::decode_p8;
