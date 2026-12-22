//! What the software pipeline and the engines hand a host GPU renderer:
//! a set-up or native draw, a compute launch and a texel-moving blit.
//! Plain data, apart from [`super::metal`] so that hosts without Metal,
//! which never have a renderer to hand it to, type-check the same calls.
//! `metal` re-exports all of it under its own names.

use std::borrow::Cow;
use std::sync::Arc;

use super::raster::{ColorOutput, Compare, DepthOutput, Triangle};
use super::resources::DrawTextures;
use super::shader::msl;
use super::shader::{Kernel, Launch, Program};
use super::surface::{Rect, Surface};
use super::texture::format::ColorFormat;

/// Where a draw's fragments come from.
pub enum Geometry<'a> {
    /// The software pipeline's set-up triangles, each drawn over its pixel
    /// bounding box and covered by its exact edge test.
    Triangles(&'a [Triangle]),
    /// Vertices shaded on the host GPU and rasterized by Metal.
    Native(&'a NativeDraw<'a>),
}

/// The vertex stage of a native draw (see `pipeline::native`).
pub struct NativeDraw<'a> {
    /// The vertex program.
    pub program: &'a Arc<Program>,
    /// Constant buffer contents of the vertex stage and their bound sizes.
    pub constants: &'a [(Vec<u8>, usize)],
    /// Attributes whose `SET_VERTEX_ATTRIBUTE_A` SOURCE is INACTIVE (bit
    /// per attribute): a program that reads one runs on the CPU, which
    /// refuses the read.
    pub inactive: u32,
    pub fetches: Vec<msl::Fetch>,
    /// By stream slot.
    pub streams: Vec<NativeStream>,
    /// The bytes of all streams, each at its offset.
    pub stream_bytes: Vec<u8>,
    /// How Metal's vertex ID names a vertex.
    pub vertices: NativeVertices,
    /// The triangles' vertices as Metal's indices, the provoking vertex
    /// first.
    pub indices: NativeIndices<'a>,
    /// The viewport words of `msl::NativeVertex::new` (without the layer).
    pub view: [f32; 9],
    /// The instance ID of the first instance, the instance per-instance
    /// streams step by for it, and how many instances are drawn (each
    /// the one after the last).
    pub instance: u32,
    pub fetch_instance: u32,
    pub instances: u32,
    /// Output words of the user clip distances.
    pub clip_words: Vec<u32>,
    /// Culled faces: 0 none, 1 front, 2 back.
    pub cull: u8,
    /// Front faces wind clockwise in Metal's framebuffer.
    pub front_clockwise: bool,
    /// Clip to the depth range (else clamp).
    pub depth_clip: bool,
    /// The polygon offset words of `native_depth_bias` (MSL prelude).
    pub depth_bias: [f32; 4],
    /// Points instead of triangles, each index naming one: their size
    /// (pixels) and whether they are point sprites, drawn as
    /// `pipeline::point_rule`'s squares.
    pub point: Option<(f32, bool)>,
}

/// How Metal's vertex ID gives a vertex's fetch index and vertex ID.
pub enum NativeVertices {
    /// It is the batch position: (fetch index, vertex ID) pairs by it.
    Listed(Vec<u32>),
    /// It is an index of the guest's index buffer: the fetch index is it
    /// plus `base_vertex`, the vertex ID it plus `id_base` (modulo 2^32).
    Indexed { base_vertex: u32, id_base: u32 },
}

/// The Metal indices of a native draw's triangles.
pub enum NativeIndices<'a> {
    /// Batch positions.
    Positions(Vec<u32>),
    /// Indices of the guest's index buffer as it holds them: two bytes
    /// each, or four (`wide`), little-endian.
    Buffer { bytes: Cow<'a, [u8]>, wide: bool },
}

/// A vertex stream's bytes from its first fetched element on: where they
/// are in [`NativeDraw::stream_bytes`].
pub struct NativeStream {
    pub offset: u32,
    pub first: u32,
    pub stride: u32,
    pub divisor: u32,
}

/// What a draw hands the Metal renderer once the software pipeline has
/// set it up.
pub struct Draw<'a> {
    pub program: &'a Arc<Program>,
    pub geometry: Geometry<'a>,
    /// Color outputs, and the surface of each (by `window` index).
    pub colors: &'a [ColorOutput],
    pub surfaces: &'a [Surface],
    pub bounds: Rect,
    pub blend_constant: [f32; 4],
    /// Constant buffer contents of the pixel stage and their bound sizes.
    pub constants: &'a [(Vec<u8>, usize)],
    pub textures: &'a DrawTextures<'a>,
    pub texture_buffer_index: u32,
    /// The alpha test (see `raster::Backend::alpha_test`).
    pub alpha_test: Option<(Compare, f32)>,
    /// The depth buffer and test (see `raster::Backend::depth`).
    pub depth: Option<(Surface, DepthOutput)>,
    /// Samples per pixel of the targets (see `pipeline::multisample`).
    pub multisample: super::pipeline::Multisample,
    /// `SET_ZPASS_PIXEL_COUNT` is enabled: the samples that pass the
    /// stencil and depth tests are counted ([`Renderer::report_passed`]).
    pub count_passed: bool,
}

/// A blit that moves texels: texel (`rect.x0 + i`, `rect.y0 + j`) of
/// `destination` becomes texel (`columns[i]`, `rows[j]`) of `source`.
pub struct Blit<'a> {
    pub source: Surface,
    pub destination: Surface,
    /// The format of both surfaces.
    pub format: ColorFormat,
    /// The destination texels written, inside the surface.
    pub rect: Rect,
    /// The source column of each column of `rect`, inside the surface.
    pub columns: &'a [u32],
    /// The source row of each row of `rect`.
    pub rows: &'a [u32],
}

/// One compute launch.
pub struct Dispatch<'a> {
    pub kernel: &'a Arc<Kernel>,
    /// The launch's constant buffers and their bound sizes.
    pub constants: &'a [(Vec<u8>, usize)],
    pub textures: &'a DrawTextures<'a>,
    /// The constant buffer holding the bound-texture handles.
    pub texture_buffer_index: u32,
    pub launch: Launch,
}
