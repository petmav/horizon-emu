//! NVENC's host encoder where there is none.
//!
//! NVENC's slices are read by the driver's parameter sets, which enable
//! the 8x8 transform (`transform_8x8_mode_flag`, part of the macroblock
//! syntax: see `h264::check`). OpenH264, the portable encoder the decoder
//! side uses, does not code the 8x8 transform \[from its sources: its
//! encoder writes no `transform_size_8x8_flag`\], so its slices would be
//! misread under those sets. No picture is made up instead: EXECUTE
//! refuses, the engine stops and no fence completes for it.

use super::{Encoded, Format, Rate};

/// An encoder: none exists.
pub enum Encoder {}

impl Encoder {
    pub fn new(format: Format) -> Result<Encoder, String> {
        Err(format!(
            "no H.264 encoder on this host for a {}x{} picture (macOS VideoToolbox only)",
            format.width, format.height
        ))
    }

    pub fn format(&self) -> Format {
        match *self {}
    }

    pub fn set_rate(&mut self, _rate: Rate) -> Result<(), String> {
        match *self {}
    }

    pub fn encode(&mut self, _luma: &[u8], _chroma: &[u8], _key: bool) -> Result<Encoded, String> {
        match *self {}
    }
}
