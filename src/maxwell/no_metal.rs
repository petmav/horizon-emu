//! `maxwell::metal` on a host without Metal: there is no renderer.
//! [`Renderer`] has no value, so `Option<Renderer>` is always `None`,
//! every channel draws with the software renderer, and the compiler knows
//! the callers' Metal paths are dead. Every method body is an empty match
//! on the renderer: none can pretend to have done any work. The
//! signatures are those of `metal`.

use std::sync::Arc;

use super::multisample::Samples;
use super::resources::Writes;
use super::surface::{Rect, Surface};
use super::texture::format::{ColorFormat, DepthFormat};
use super::{GpuMemory, Release, Unmodeled, WatchMark};

pub use super::host_draw::{
    Draw, Geometry, NativeDraw, NativeIndices, NativeStream, NativeVertices,
};

pub mod blit {
    pub use super::super::host_draw::Blit;
}

pub mod compute {
    pub use super::super::host_draw::Dispatch;
}

/// No Metal device on this host.
pub fn available() -> bool {
    false
}

/// `false`, as `metal` answers where its probe cannot run: there is no
/// host GPU whose arithmetic the translator could lean on.
pub fn flushes_subnormals() -> bool {
    false
}

/// The Metal renderer of a channel: none exists here.
pub enum Renderer {}

impl Renderer {
    pub fn new() -> Option<Renderer> {
        None
    }

    pub fn drop_caches(&self) {
        match *self {}
    }

    pub fn fallbacks(&self) -> (u64, Vec<(String, u64)>) {
        match *self {}
    }

    pub fn software_time(&self, _elapsed: std::time::Duration) {
        match *self {}
    }

    pub fn note_cpu_vertices(&self, _reason: &str) {
        match *self {}
    }

    #[cfg(test)]
    pub fn cpu_vertices(&self) -> Vec<(String, u64)> {
        match *self {}
    }

    #[cfg(test)]
    pub(crate) fn composites(&self) -> usize {
        match *self {}
    }

    pub fn flush(&self, _memory: &dyn GpuMemory, _writes: &Writes) -> Result<(), Unmodeled> {
        match *self {}
    }

    pub fn set_increment(&self, _increment: Arc<dyn Fn(u32) + Send + Sync>) {
        match *self {}
    }

    pub fn release(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _release: Release,
    ) -> Result<Option<Release>, Unmodeled> {
        match *self {}
    }

    pub fn complete(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _wait: bool,
    ) -> Result<(), Unmodeled> {
        match *self {}
    }

    pub fn reveal(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _start: u64,
        _end: u64,
    ) -> Result<(), Unmodeled> {
        match *self {}
    }

    pub fn settle(&self, _memory: &dyn GpuMemory, _writes: &Writes) -> Result<(), Unmodeled> {
        match *self {}
    }

    pub fn reset_passed(&self, _memory: &dyn GpuMemory, _writes: &Writes) -> Result<(), Unmodeled> {
        match *self {}
    }

    pub fn report_passed(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _address: u64,
        _one_word: bool,
        _time: u64,
        _counted: u64,
    ) -> Result<(), Unmodeled> {
        match *self {}
    }

    #[allow(clippy::too_many_arguments)]
    pub fn clear(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _target: (Surface, ColorFormat),
        _samples: Samples,
        _rect: Rect,
        _color: [f32; 4],
        _components: u8,
    ) -> Result<bool, Unmodeled> {
        match *self {}
    }

    pub fn clear_depth(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _target: (Surface, DepthFormat),
        _samples: Samples,
        _rect: Rect,
        _apply: impl Fn(&mut [u8]),
    ) -> Result<bool, Unmodeled> {
        match *self {}
    }

    pub fn draw(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _draw: &Draw<'_>,
    ) -> Result<bool, Unmodeled> {
        match *self {}
    }

    pub fn dispatch(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _dispatch: &compute::Dispatch<'_>,
    ) -> Result<bool, Unmodeled> {
        match *self {}
    }

    pub fn blit(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _blit: &blit::Blit,
    ) -> Result<bool, Unmodeled> {
        match *self {}
    }

    #[cfg(test)]
    pub(super) fn hold(
        &self,
        _memory: &dyn GpuMemory,
        _writes: &Writes,
        _surface: (Surface, ColorFormat),
        _log2: [u32; 2],
    ) -> Result<bool, Unmodeled> {
        match *self {}
    }
}

/// Engine memory for a channel with a Metal renderer, of which there is
/// none here.
pub struct Coherent<'a> {
    pub memory: &'a dyn GpuMemory,
    pub renderer: &'a Renderer,
    pub writes: &'a Writes,
}

impl GpuMemory for Coherent<'_> {
    fn read(&self, _address: u64, _buffer: &mut [u8]) -> Option<()> {
        match *self.renderer {}
    }

    fn write(&self, _address: u64, _data: &[u8]) -> Option<()> {
        match *self.renderer {}
    }

    fn probe(&self, _address: u64, _buffer: &mut [u8]) -> Option<()> {
        match *self.renderer {}
    }

    fn equals(&self, _address: u64, _expected: &[u8]) -> Option<bool> {
        match *self.renderer {}
    }

    fn watch(&self, _address: u64, _len: usize) -> Option<WatchMark> {
        match *self.renderer {}
    }

    fn unwritten_since(&self, _address: u64, _len: usize, _mark: WatchMark) -> bool {
        match *self.renderer {}
    }

    fn guard(&self, _address: u64, _len: usize) -> Option<crate::memory::DramGuard> {
        match *self.renderer {}
    }
}
