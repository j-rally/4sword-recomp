//! wgpu resources: EFB, pipelines, texture cache, EFB copies, presentation.

use crate::tev::{self, ShaderKey, Uniforms, UNIFORM_SIZE};
use crate::texture as tx;
use crate::xform::OutVertex;
use crate::{efb_w_total, hash, wide_pad, EFB_H, EFB_W, SCREEN_W};
use rustc_hash::FxHashMap as HashMap;
use wgpu::util::DeviceExt;

pub const EFB_COLOR_FMT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub const EFB_DEPTH_FMT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Where the GBA screens go.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PanelPlace {
    #[default]
    Auto,
    Corners,
    Bottom,
}

/// GBA screen placement and size (0 small, 1 medium, 2 large).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PanelLayout {
    pub place: PanelPlace,
    pub size: u8,
}

impl Default for PanelLayout {
    fn default() -> Self {
        PanelLayout { place: PanelPlace::Auto, size: 1 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DrawRegs {
    pub cmode0: u32,
    pub zmode: u32,
    pub pe_ctrl: u32,
    pub cull: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct PipeKey {
    shader: ShaderKey,
    blend: u32,
    zmode: u32,
    cull: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct SampKey {
    wrap_s: u8,
    wrap_t: u8,
    mag: u8,
    min: u8,
    lod_min: u8,
    lod_max: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct TexBind {
    pub ids: [u64; 8],
    pub samp: [SampKey; 8],
}

/// One vertex in the GPU layout (see `tev::vertex_stride`): clip position, two RGBA8 colours,
/// `nt` texcoords (s, t, q).
#[inline(always)]
fn pack_one(o: &OutVertex, nt: usize, b: &mut [u8; 120]) {
    let col = |c: &[f32; 4]| -> [u8; 4] { c.map(|x| x.round().clamp(0.0, 255.0) as u8) };
    b[..16].copy_from_slice(bytemuck::bytes_of(&o.pos));
    b[16..20].copy_from_slice(&col(&o.col0));
    b[20..24].copy_from_slice(&col(&o.col1));
    for (k, t) in o.tex[..nt].iter().enumerate() {
        b[24 + 12 * k..36 + 12 * k].copy_from_slice(bytemuck::bytes_of(&[t[0], t[1], t[2]]));
    }
}

/// A GPU buffer filled front to back with `write_buffer` during one field. Regions are never
/// reused before the field's commands are submitted, so one submission can read them all.
struct Ring {
    buf: wgpu::Buffer,
    usage: wgpu::BufferUsages,
    cur: u64,
}

impl Ring {
    fn new(device: &wgpu::Device, usage: wgpu::BufferUsages, size: u64) -> Ring {
        let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("ring"), size, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Ring { buf, usage, cur: 0 }
    }

    /// Copy `data` in at an offset aligned to `align`; returns (buffer, offset).
    fn put(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &[u8], align: u64) -> (wgpu::Buffer, u64) {
        let len = (data.len() as u64).next_multiple_of(4);
        let mut off = self.cur.next_multiple_of(align);
        if off + len > self.buf.size() {
            // Too small for this field: a fresh, larger buffer (commands already recorded keep
            // the old one alive).
            let size = (self.buf.size() * 2).max(len.next_power_of_two());
            *self = Ring::new(device, self.usage, size);
            off = 0;
        }
        if data.len() as u64 == len {
            queue.write_buffer(&self.buf, off, data);
        } else {
            let mut v = data.to_vec();
            v.resize(len as usize, 0);
            queue.write_buffer(&self.buf, off, &v);
        }
        self.cur = off + len;
        (self.buf.clone(), off)
    }
}

struct Batch {
    pipe: PipeKey,
    uni: Uniforms,
    tex: TexBind,
    scissor: [u32; 4],
    /// Byte offset of the batch's first vertex in `verts`.
    voff: u64,
    count: u32,
}

pub struct TexEntry {
    pub tex: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub w: u32,
    pub h: u32,
}

struct CacheEntry {
    id: u64,
    ram_hash: u64,
    checked: u64,
}

pub struct EfbCopy {
    pub id: u64,
    pub w: u32,
    pub h: u32,
    pub ram_len: usize,
    pub ram_hash: u64,
    checked: u64,
    valid: bool,
    /// Copied the full width of a widescreen EFB (so the texture is wider than `w`).
    wide: bool,
}

#[derive(Default, Debug, Clone)]
pub struct GfxStats {
    pub batches: u64,
    pub flushes: u64,
    pub pipelines: u64,
    pub textures: u64,
    pub efb_copies: u64,
    pub xfb_copies: u64,
    pub depth_copies: u64,
    pub presents_ram: u64,
    pub presents_copy: u64,
}

pub struct Gfx {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub scale: u32,
    efb_color: wgpu::Texture,
    efb_color_view: wgpu::TextureView,
    efb_depth: wgpu::Texture,
    efb_depth_view: wgpu::TextureView,
    bgl_uni: wgpu::BindGroupLayout,
    bgl_tex: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    shaders: HashMap<ShaderKey, wgpu::ShaderModule>,
    pipelines: HashMap<PipeKey, wgpu::RenderPipeline>,
    samplers: HashMap<SampKey, wgpu::Sampler>,
    /// Textures by id (created by `TexCache`, shared with it).
    pub texs: Texs,
    /// Packed vertices (see `tev::vertex_stride`).
    pub verts: Vec<u8>,
    batches: Vec<Batch>,
    /// Staging for the uniform buffer (reused between flushes).
    ubytes: Vec<u8>,
    /// Scratch for `pack_indexed`.
    pk: Vec<u8>,
    /// Per-field arenas for vertex and uniform data (rewound once the field is submitted).
    vring: Ring,
    uring: Ring,
    /// Uniform bind group for the current `uring` buffer.
    ubg: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    enc: Option<wgpu::CommandEncoder>,
    // copy/clear/blit
    copy_bgl: wgpu::BindGroupLayout,
    copy_pipe: wgpu::RenderPipeline,
    clear_shader: wgpu::ShaderModule,
    clear_pipes: HashMap<u32, wgpu::RenderPipeline>,
    blit_shader: wgpu::ShaderModule,
    blit_pipes: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    linear: wgpu::Sampler,
    nearest: wgpu::Sampler,
    /// Textures for the players' GBA screens (240x160 each).
    panel_texs: Vec<Option<(wgpu::Texture, wgpu::TextureView)>>,
    /// Alpha-blended full-window pipeline and texture for menus drawn on the CPU.
    overlay_pipes: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    overlay_tex: Option<(wgpu::Texture, wgpu::TextureView, u32, u32)>,
    dummy: u64,
    pub stats: GfxStats,
}

/// Textures by id, shared between the emulation thread (which creates them) and the render
/// thread (which draws with them and frees them in command order).
pub type Texs = std::sync::Arc<std::sync::Mutex<HashMap<u64, TexEntry>>>;

/// The texture side of GX on the emulation thread: everything that reads guest RAM (texture
/// decode and caching, EFB-copy bookkeeping, XFB lookup). GPU objects it creates are handed to
/// the render thread by id through `texs`.
pub struct TexCache {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub scale: u32,
    pub texs: Texs,
    next_id: u64,
    cache: HashMap<(u32, u32, u32, u32, u32, u64), CacheEntry>,
    pub copies: HashMap<u32, EfbCopy>,
    pub xfbs: HashMap<u32, EfbCopy>,
    pub dummy: u64,
    ram_xfb: Option<u64>,
    frame: u64,
    /// Textures no longer referenced by the cache: freed by the render thread in order.
    pub freed: Vec<u64>,
    pub stats: GfxStats,
    pub log: bool,
}

/// An EFB copy for the render thread: source rectangle (0..1), shader mode, destination.
#[derive(Clone, Copy, Debug)]
pub struct CopyCmd {
    pub rect: [f32; 4],
    pub mode: [u32; 4],
    pub dst: u64,
    pub clear: Option<ClearCmd>,
}

/// An EFB clear of native rectangle `r` with the given colour/alpha/depth write mask (`key`).
#[derive(Clone, Copy, Debug)]
pub struct ClearCmd {
    pub key: u32,
    pub col: [f32; 4],
    pub z: f32,
    pub r: [u32; 4],
}

impl ClearCmd {
    pub fn from_bp(bp: &[u32], r: [u32; 4]) -> ClearCmd {
        let cm0 = bp[0x41];
        let zm = bp[0x40];
        let has_alpha = pe_has_alpha(bp[0x43]);
        let cw = cm0 & 8 != 0;
        let aw = cm0 & 16 != 0 && has_alpha;
        let zw = zm & 16 != 0;
        let key = cw as u32 | (aw as u32) << 1 | (zw as u32) << 2;
        let ar = bp[0x4F];
        let gb = bp[0x50];
        let col = [
            (ar & 255) as f32 / 255.0,
            ((gb >> 8) & 255) as f32 / 255.0,
            (gb & 255) as f32 / 255.0,
            if has_alpha { ((ar >> 8) & 255) as f32 / 255.0 } else { 1.0 },
        ];
        let z = (bp[0x51] & 0xFF_FFFF) as f32 / 16_777_216.0;
        ClearCmd { key, col, z, r }
    }
}

const COPY_WGSL: &str = r#"
struct C { rect: vec4<f32>, mode: vec4<u32> };
@group(0) @binding(0) var<uniform> cu: C;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
  let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
  var o: V;
  o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
  o.uv = vec2<f32>(p.x, 1.0 - p.y);
  return o;
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
  var c = textureSample(src, smp, mix(cu.rect.xy, cu.rect.zw, v.uv));
  if (cu.mode.z != 0u) { c.a = 1.0; }
  let f = cu.mode.x;
  if (cu.mode.y != 0u && f <= 3u) {
    let y = clamp(dot(c.rgb, vec3<f32>(0.257, 0.504, 0.098)) + 16.0 / 255.0, 0.0, 1.0);
    if (f <= 1u) { return vec4<f32>(y, y, y, y); }
    return vec4<f32>(y, y, y, c.a);
  }
  switch f {
    case 0u, 1u, 8u: { return c.rrrr; }
    case 2u, 3u: { return vec4<f32>(c.rrr, c.a); }
    case 4u: { return vec4<f32>(c.rgb, 1.0); }
    case 7u: { return c.aaaa; }
    case 9u: { return c.gggg; }
    case 10u: { return c.bbbb; }
    case 11u: { return vec4<f32>(c.rrr, c.g); }
    case 12u: { return vec4<f32>(c.ggg, c.b); }
    default: { return c; }
  }
}
"#;

const CLEAR_WGSL: &str = r#"
struct C { color: vec4<f32>, depth: vec4<f32> };
@group(0) @binding(0) var<uniform> cu: C;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
  let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4<f32>(p * 2.0 - 1.0, cu.depth.x, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return cu.color; }
"#;

const BLIT_WGSL: &str = r#"
@group(0) @binding(0) var<uniform> rect: vec4<f32>;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
  let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
  var o: V;
  o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
  o.uv = mix(rect.xy, rect.zw, vec2<f32>(p.x, 1.0 - p.y));
  return o;
}
// Scaling down (the game renders at several times the screen's resolution): average every
// source pixel under this screen pixel (bilinear taps at most 2 texels apart), so the extra
// resolution becomes anti-aliasing instead of shimmer. Scaling up: one tap.
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
  let dims = vec2<f32>(textureDimensions(src));
  let fp = vec2<f32>(abs(dpdx(v.uv).x), abs(dpdy(v.uv).y)) * dims;
  let n = clamp(ceil(fp * 0.5), vec2<f32>(1.0), vec2<f32>(4.0));
  let stp = fp / n / dims;
  let start = v.uv - stp * (n - 1.0) * 0.5;
  var acc = vec3<f32>(0.0);
  for (var y = 0.0; y < n.y; y += 1.0) {
    for (var x = 0.0; x < n.x; x += 1.0) {
      acc += textureSampleLevel(src, smp, start + stp * vec2<f32>(x, y), 0.0).rgb;
    }
  }
  return vec4<f32>(acc / (n.x * n.y), 1.0);
}
@fragment fn fs_alpha(v: V) -> @location(0) vec4<f32> { return textureSample(src, smp, v.uv); }
"#;

fn compare(f: u32) -> wgpu::CompareFunction {
    use wgpu::CompareFunction::*;
    [Never, Less, Equal, LessEqual, Greater, NotEqual, GreaterEqual, Always][(f & 7) as usize]
}

fn blend_factor(f: u32, src: bool, alpha_comp: bool, has_alpha: bool) -> wgpu::BlendFactor {
    use wgpu::BlendFactor::*;
    match f & 7 {
        0 => Zero,
        1 => One,
        2 => {
            if alpha_comp {
                if src { DstAlpha } else { SrcAlpha }
            } else if src {
                Dst
            } else {
                Src
            }
        }
        3 => {
            if alpha_comp {
                if src { OneMinusDstAlpha } else { OneMinusSrcAlpha }
            } else if src {
                OneMinusDst
            } else {
                OneMinusSrc
            }
        }
        4 => SrcAlpha,
        5 => OneMinusSrcAlpha,
        6 => {
            if has_alpha { DstAlpha } else { One }
        }
        _ => {
            if has_alpha { OneMinusDstAlpha } else { Zero }
        }
    }
}

fn pe_has_alpha(pe_ctrl: u32) -> bool {
    pe_ctrl & 7 == 1
}

impl Gfx {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, scale: u32, texs: Texs, dummy: u64) -> Gfx {
        let (efb_color, efb_depth) = Self::make_efb(&device, scale);
        let efb_color_view = efb_color.create_view(&Default::default());
        let efb_depth_view = efb_depth.create_view(&Default::default());
        let bgl_uni = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("uni"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(UNIFORM_SIZE),
                },
                count: None,
            }],
        });
        let mut entries = Vec::new();
        for i in 0..8 {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: i,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
        }
        for i in 0..8 {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 8 + i,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            });
        }
        let bgl_tex = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("tex"), entries: &entries });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tev"),
            bind_group_layouts: &[Some(&bgl_uni), Some(&bgl_tex)],
            immediate_size: 0,
        });

        // EFB copy pipeline
        let copy_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("copy"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let copy_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("copy"),
            bind_group_layouts: &[Some(&copy_bgl)],
            immediate_size: 0,
        });
        let copy_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("copy"),
            source: wgpu::ShaderSource::Wgsl(COPY_WGSL.into()),
        });
        let copy_pipe = simple_pipeline(&device, &copy_layout, &copy_shader, EFB_COLOR_FMT, None, wgpu::ColorWrites::ALL);
        let clear_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("clear"),
            source: wgpu::ShaderSource::Wgsl(CLEAR_WGSL.into()),
        });
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blit"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });
        let linear = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let nearest = device.create_sampler(&wgpu::SamplerDescriptor::default());
        let vring = Ring::new(&device, wgpu::BufferUsages::VERTEX, 8 << 20);
        let uring = Ring::new(&device, wgpu::BufferUsages::UNIFORM, 4 << 20);
        let mut g = Gfx {
            device,
            queue,
            scale,
            efb_color,
            efb_color_view,
            efb_depth,
            efb_depth_view,
            bgl_uni,
            bgl_tex,
            layout,
            shaders: HashMap::default(),
            pipelines: HashMap::default(),
            samplers: HashMap::default(),
            texs,
            verts: Vec::new(),
            batches: Vec::new(),
            ubytes: Vec::new(),
            pk: Vec::new(),
            vring,
            uring,
            ubg: None,
            enc: None,
            copy_bgl,
            copy_pipe,
            clear_shader,
            clear_pipes: HashMap::default(),
            blit_shader,
            blit_pipes: HashMap::default(),
            linear,
            nearest,
            panel_texs: vec![None, None, None, None],
            overlay_pipes: HashMap::default(),
            overlay_tex: None,
            dummy,
            stats: GfxStats::default(),
        };
        // Initial EFB clear.
        let (cv, dv) = (g.efb_color_view.clone(), g.efb_depth_view.clone());
        let enc = g.encoder();
        drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("efb init"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &cv,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &dv,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        }));
        g
    }

    fn make_efb(device: &wgpu::Device, scale: u32) -> (wgpu::Texture, wgpu::Texture) {
        let size = wgpu::Extent3d { width: efb_w_total() * scale, height: EFB_H * scale, depth_or_array_layers: 1 };
        let c = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb color"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: EFB_COLOR_FMT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let d = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: EFB_DEPTH_FMT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        (c, d)
    }

    fn encoder(&mut self) -> &mut wgpu::CommandEncoder {
        if self.enc.is_none() {
            self.enc = Some(self.device.create_command_encoder(&Default::default()));
        }
        self.enc.as_mut().unwrap()
    }

    /// Continue the previous batch with `added` more vertices if nothing changed.
    /// Pack transformed vertices for a draw with `ntex` texcoords; returns their byte offset.
    pub fn pack_verts<'a>(&mut self, v: impl ExactSizeIterator<Item = &'a OutVertex>, ntex: u8) -> u64 {
        let off = self.verts.len() as u64;
        let nt = ntex.min(8) as usize;
        let stride = 24 + 12 * nt;
        self.verts.reserve(v.len() * stride);
        let mut b = [0u8; 120];
        for o in v {
            pack_one(o, nt, &mut b);
            self.verts.extend_from_slice(&b[..stride]);
        }
        off
    }

    /// Like `pack_verts` for `verts[idx[0]], verts[idx[1]], ...`, packing each vertex once.
    pub fn pack_indexed(&mut self, verts: &[OutVertex], idx: &[u32], ntex: u8) -> u64 {
        let nt = ntex.min(8) as usize;
        let stride = 24 + 12 * nt;
        let mut pk = std::mem::take(&mut self.pk);
        pk.clear();
        pk.resize(verts.len() * stride, 0);
        let mut b = [0u8; 120];
        for (o, d) in verts.iter().zip(pk.chunks_exact_mut(stride)) {
            pack_one(o, nt, &mut b);
            d.copy_from_slice(&b[..stride]);
        }
        let off = self.verts.len() as u64;
        self.verts.reserve(idx.len() * stride);
        for &i in idx {
            let i = i as usize * stride;
            self.verts.extend_from_slice(&pk[i..i + stride]);
        }
        self.pk = pk;
        off
    }

    pub fn extend_last(&mut self, cull: u8, ntex: u8, voff: u64, added: u32) -> bool {
        match self.batches.last_mut() {
            Some(b) if b.pipe.cull == cull && b.pipe.shader.ntex == ntex && b.voff + b.count as u64 * crate::tev::vertex_stride(ntex) == voff => {
                b.count += added;
                true
            }
            _ => false,
        }
    }

    pub fn push_batch(&mut self, key: ShaderKey, regs: DrawRegs, uni: Uniforms, tex: TexBind, scissor: [u32; 4], voff: u64, count: u32) {
        let has_alpha = pe_has_alpha(regs.pe_ctrl);
        let blend = (regs.cmode0 & 0xFFFF) | ((has_alpha as u32) << 16);
        let pipe = PipeKey { shader: key, blend, zmode: regs.zmode & 0x1F, cull: regs.cull };
        self.batches.push(Batch { pipe, uni, tex, scissor, voff, count });
        self.stats.batches += 1;
    }

    fn sampler(&mut self, k: SampKey) -> wgpu::Sampler {
        if let Some(s) = self.samplers.get(&k) {
            return s.clone();
        }
        let wrap = |w: u8| match w {
            0 => wgpu::AddressMode::ClampToEdge,
            2 => wgpu::AddressMode::MirrorRepeat,
            _ => wgpu::AddressMode::Repeat,
        };
        let lin = |b: bool| if b { wgpu::FilterMode::Linear } else { wgpu::FilterMode::Nearest };
        let min_lin = k.min & 4 != 0;
        let mip = k.min & 3;
        let mip_lin = mip == 2;
        let all_lin = k.mag != 0 && min_lin && mip_lin;
        let s = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: None,
            address_mode_u: wrap(k.wrap_s),
            address_mode_v: wrap(k.wrap_t),
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: lin(k.mag != 0),
            min_filter: lin(min_lin),
            mipmap_filter: if mip_lin { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest },
            lod_min_clamp: if mip == 0 { 0.0 } else { k.lod_min as f32 / 16.0 },
            lod_max_clamp: if mip == 0 { 0.0 } else { (k.lod_max as f32 / 16.0).max(k.lod_min as f32 / 16.0) },
            compare: None,
            anisotropy_clamp: if all_lin { 16 } else { 1 },
            border_color: None,
        });
        self.samplers.insert(k, s.clone());
        s
    }

    fn pipeline(&mut self, k: &PipeKey) -> wgpu::RenderPipeline {
        if let Some(p) = self.pipelines.get(k) {
            return p.clone();
        }
        let _t = PipeTimer(std::time::Instant::now());
        let module = match self.shaders.get(&k.shader) {
            Some(m) => m.clone(),
            None => {
                let src = tev::generate(&k.shader);
                let m = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("tev"),
                    source: wgpu::ShaderSource::Wgsl(src.into()),
                });
                self.shaders.insert(k.shader, m.clone());
                m
            }
        };
        let nt = k.shader.ntex.min(8) as u64;
        let mut attrs = vec![
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Unorm8x4, offset: 16, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Unorm8x4, offset: 20, shader_location: 2 },
        ];
        for t in 0..nt {
            attrs.push(wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 24 + 12 * t, shader_location: 3 + t as u32 });
        }
        let cm = k.blend;
        let has_alpha = cm & (1 << 16) != 0;
        let blend_en = cm & 1 != 0;
        let logic_en = cm & 2 != 0;
        let blend = if blend_en {
            if cm & (1 << 11) != 0 {
                let c = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::ReverseSubtract };
                Some(wgpu::BlendState { color: c, alpha: c })
            } else {
                let sf = (cm >> 8) & 7;
                let df = (cm >> 5) & 7;
                Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: blend_factor(sf, true, false, has_alpha),
                        dst_factor: blend_factor(df, false, false, has_alpha),
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: blend_factor(sf, true, true, has_alpha),
                        dst_factor: blend_factor(df, false, true, has_alpha),
                        operation: wgpu::BlendOperation::Add,
                    },
                })
            }
        } else if logic_en {
            let op = (cm >> 12) & 15;
            let (s, d) = match op {
                0 => (wgpu::BlendFactor::Zero, wgpu::BlendFactor::Zero), // clear
                5 => (wgpu::BlendFactor::Zero, wgpu::BlendFactor::One),  // noop
                7 => (wgpu::BlendFactor::One, wgpu::BlendFactor::One),   // or (approx)
                _ => (wgpu::BlendFactor::One, wgpu::BlendFactor::Zero),  // copy and others
            };
            let c = wgpu::BlendComponent { src_factor: s, dst_factor: d, operation: wgpu::BlendOperation::Add };
            Some(wgpu::BlendState { color: c, alpha: c })
        } else {
            None
        };
        let mut writes = wgpu::ColorWrites::empty();
        if cm & 8 != 0 {
            writes |= wgpu::ColorWrites::COLOR;
        }
        if cm & 16 != 0 && has_alpha {
            writes |= wgpu::ColorWrites::ALPHA;
        }
        let z_en = k.zmode & 1 != 0;
        let ds = wgpu::DepthStencilState {
            format: EFB_DEPTH_FMT,
            depth_write_enabled: Some(z_en && k.zmode & 16 != 0),
            depth_compare: Some(if z_en { compare(k.zmode >> 1) } else { wgpu::CompareFunction::Always }),
            stencil: Default::default(),
            bias: Default::default(),
        };
        let cull = match k.cull {
            1 => Some(wgpu::Face::Back),
            2 => Some(wgpu::Face::Front),
            _ => None,
        };
        let p = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tev"),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: crate::tev::vertex_stride(k.shader.ntex),
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attrs,
                })],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: cull,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(ds),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: EFB_COLOR_FMT, blend, write_mask: writes })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.stats.pipelines += 1;
        self.pipelines.insert(*k, p.clone());
        p
    }

    /// Native scissor rectangle -> render-target pixels. In widescreen, a rectangle touching
    /// the original left or right edge extends to the new edge.
    fn sc_rect(&self, s: [u32; 4]) -> (u32, u32, u32, u32) {
        let k = self.scale;
        let pad = wide_pad();
        let wide = pad > 0;
        let x0 = if wide && s[0] == 0 { 0 } else { s[0] + pad };
        let x1 = if wide && s[2] >= SCREEN_W { efb_w_total() } else { (s[2] + pad).min(efb_w_total()) };
        (x0 * k, s[1] * k, x1.saturating_sub(x0) * k, (s[3] - s[1]) * k)
    }

    /// Batches recorded but not yet rendered.
    pub fn pending_batches(&self) -> usize {
        self.batches.len()
    }

    /// Render all pending batches into the EFB.
    pub fn flush(&mut self) {
        if self.batches.is_empty() {
            self.verts.clear();
            return;
        }
        self.stats.flushes += 1;
        let batches = std::mem::take(&mut self.batches);
        let (vbuf, vbase) = self.vring.put(&self.device, &self.queue, &self.verts, 4);
        self.verts.clear();
        // Uniform blocks: consecutive batches with identical uniforms share one slot.
        let mut ubytes = std::mem::take(&mut self.ubytes);
        ubytes.clear();
        let mut uoffs = Vec::with_capacity(batches.len());
        let mut last_uni: Option<usize> = None;
        for (i, b) in batches.iter().enumerate() {
            let same = last_uni.is_some_and(|j| bytemuck::bytes_of(&batches[j].uni) == bytemuck::bytes_of(&b.uni));
            if !same {
                let o = ubytes.len();
                ubytes.extend_from_slice(bytemuck::bytes_of(&b.uni));
                ubytes.resize(o + UNIFORM_SIZE as usize, 0);
                last_uni = Some(i);
            }
            uoffs.push((ubytes.len() - UNIFORM_SIZE as usize) as u32);
        }
        let (ubuf, ubase) = self.uring.put(&self.device, &self.queue, &ubytes, 256);
        self.ubytes = ubytes;
        if self.ubg.as_ref().is_none_or(|(b, _)| *b != ubuf) {
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.bgl_uni,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &ubuf, offset: 0, size: wgpu::BufferSize::new(UNIFORM_SIZE) }),
                }],
            });
            self.ubg = Some((ubuf.clone(), bg));
        }
        let ubg = self.ubg.as_ref().unwrap().1.clone();
        let ubase = ubase as u32;
        // Resolve pipelines and texture bind groups first.
        let mut tex_groups: HashMap<TexBind, wgpu::BindGroup> = HashMap::default();
        let mut draws = Vec::with_capacity(batches.len());
        let mut last_pipe: Option<(PipeKey, wgpu::RenderPipeline)> = None;
        for (i, b) in batches.iter().enumerate() {
            let p = match &last_pipe {
                Some((k, p)) if *k == b.pipe => p.clone(),
                _ => {
                    let p = self.pipeline(&b.pipe);
                    last_pipe = Some((b.pipe, p.clone()));
                    p
                }
            };
            if !tex_groups.contains_key(&b.tex) {
                let samplers: Vec<wgpu::Sampler> = b.tex.samp.iter().map(|&k| self.sampler(k)).collect();
                let views: Vec<wgpu::TextureView> = {
                    let texs = self.texs.lock().unwrap();
                    (0..8).map(|m| texs.get(&b.tex.ids[m]).unwrap_or(&texs[&self.dummy]).view.clone()).collect()
                };
                let mut entries = Vec::new();
                for m in 0..8 {
                    entries.push(wgpu::BindGroupEntry { binding: m as u32, resource: wgpu::BindingResource::TextureView(&views[m]) });
                }
                for m in 0..8 {
                    entries.push(wgpu::BindGroupEntry { binding: 8 + m as u32, resource: wgpu::BindingResource::Sampler(&samplers[m]) });
                }
                let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &self.bgl_tex, entries: &entries });
                tex_groups.insert(b.tex, bg);
            }
            draws.push((p, b.tex, ubase + uoffs[i], self.sc_rect(b.scissor), vbase + b.voff, b.count));
        }
        let cv = self.efb_color_view.clone();
        let dv = self.efb_depth_view.clone();
        let enc = self.encoder();
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("efb"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &cv,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &dv,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        // Skip state changes that repeat the previous draw's.
        let (mut cur_p, mut cur_u, mut cur_t, mut cur_sc) = (None::<wgpu::RenderPipeline>, u32::MAX, None::<TexBind>, (u32::MAX, 0, 0, 0));
        for (p, tex, uoff, sc, voff, count) in draws {
            if sc.2 == 0 || sc.3 == 0 {
                continue;
            }
            if cur_p.as_ref() != Some(&p) {
                pass.set_pipeline(&p);
                cur_p = Some(p);
            }
            if cur_u != uoff {
                pass.set_bind_group(0, &ubg, &[uoff]);
                cur_u = uoff;
            }
            if cur_t != Some(tex) {
                pass.set_bind_group(1, &tex_groups[&tex], &[]);
                cur_t = Some(tex);
            }
            if cur_sc != sc {
                pass.set_scissor_rect(sc.0, sc.1, sc.2, sc.3);
                cur_sc = sc;
            }
            pass.set_vertex_buffer(0, vbuf.slice(voff..));
            pass.draw(0..count, 0..1);
        }
    }

    /// Render thread side of an EFB copy (see `TexCache::efb_copy`).
    pub fn efb_copy(&mut self, cmd: &CopyCmd) {
        self.flush();
        let (rect, mode, id) = (cmd.rect, cmd.mode, cmd.dst);
        // Copy pass
        let mut cu = [0u8; 32];
        cu[0..16].copy_from_slice(bytemuck::cast_slice(&rect));
        cu[16..32].copy_from_slice(bytemuck::cast_slice(&mode));
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &cu, usage: wgpu::BufferUsages::UNIFORM });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.copy_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.efb_color_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear) },
            ],
        });
        let dst = self.texs.lock().unwrap().get(&id).map(|t| t.view.clone());
        let pipe = self.copy_pipe.clone();
        if let Some(dst) = dst {
            let enc = self.encoder();
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("efb copy"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipe);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        if let Some(c) = &cmd.clear {
            self.clear_rect(c);
        }
    }

    fn clear_rect(&mut self, c: &ClearCmd) {
        let (key, col, z, r) = (c.key, c.col, c.z, c.r);
        let (cw, aw, zw) = (key & 1 != 0, key & 2 != 0, key & 4 != 0);
        let pipe = match self.clear_pipes.get(&key) {
            Some(p) => p.clone(),
            None => {
                let mut writes = wgpu::ColorWrites::empty();
                if cw {
                    writes |= wgpu::ColorWrites::COLOR;
                }
                if aw {
                    writes |= wgpu::ColorWrites::ALPHA;
                }
                let ds = wgpu::DepthStencilState {
                    format: EFB_DEPTH_FMT,
                    depth_write_enabled: Some(zw),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: Default::default(),
                    bias: Default::default(),
                };
                let p = simple_pipeline(&self.device, &self.clear_layout(), &self.clear_shader, EFB_COLOR_FMT, Some(ds), writes);
                self.clear_pipes.insert(key, p.clone());
                p
            }
        };
        let mut cu = [0u8; 32];
        cu[0..16].copy_from_slice(bytemuck::cast_slice(&col));
        cu[16..20].copy_from_slice(bytemuck::bytes_of(&z));
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &cu, usage: wgpu::BufferUsages::UNIFORM });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipe.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() }],
        });
        let sc = self.sc_rect([r[0].min(EFB_W), r[1].min(EFB_H), r[2].min(EFB_W), r[3].min(EFB_H)]);
        let cv = self.efb_color_view.clone();
        let dv = self.efb_depth_view.clone();
        let enc = self.encoder();
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("efb clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &cv,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &dv,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if sc.2 > 0 && sc.3 > 0 {
            pass.set_pipeline(&pipe);
            pass.set_bind_group(0, &bg, &[]);
            pass.set_scissor_rect(sc.0, sc.1, sc.2, sc.3);
            pass.draw(0..3, 0..1);
        }
    }

    fn clear_layout(&self) -> wgpu::PipelineLayout {
        let bgl = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("clear"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("clear"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 })
    }

    /// End of a video field: submit everything recorded for it.
    pub fn end_field(&mut self) {
        self.flush();
        if let Some(enc) = self.enc.take() {
            self.queue.submit([enc.finish()]);
        }
        // Everything written to the arenas this field is in that submission.
        self.vring.cur = 0;
        self.uring.cur = 0;
    }

    /// Draw texture `id` (showing `vis_w` x `vis_h` native pixels from its top-left) into a target
    /// as a 4:3 picture, pillarboxed/letterboxed.
    #[allow(clippy::too_many_arguments)]
    pub fn blit(&mut self, enc: &mut wgpu::CommandEncoder, id: u64, vis_w: u32, vis_h: u32, target: &wgpu::TextureView, fmt: wgpu::TextureFormat, tw: u32, th: u32) {
        let pipe = match self.blit_pipes.get(&fmt) {
            Some(p) => p.clone(),
            None => {
                let bgl = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("blit"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::VERTEX,
                            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                });
                let layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
                let p = simple_pipeline(&self.device, &layout, &self.blit_shader, fmt, None, wgpu::ColorWrites::ALL);
                self.blit_pipes.insert(fmt, p.clone());
                p
            }
        };
        let Some(view) = self.texs.lock().unwrap().get(&id).map(|t| t.view.clone()) else { return };
        // Native-to-texture scale of this texture (copies are at internal resolution).
        let rect = [0.0f32, 0.0, 1.0, 1.0];
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&rect), usage: wgpu::BufferUsages::UNIFORM });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear) },
            ],
        });
        // 4:3 box (wider in widescreen); 640 native pixels of active video span 4:3 of it.
        let wf = (vis_w as f32 / 640.0).max(1.0);
        let aspect = 4.0 / 3.0 * wf;
        let (box_w, box_h) = if tw as f32 > th as f32 * aspect { (th as f32 * aspect, th as f32) } else { (tw as f32, tw as f32 / aspect) };
        let pic_w = box_w * (vis_w as f32 / (640.0 * wf)).min(1.0);
        let pic_h = box_h * (vis_h as f32 / 480.0).min(1.0);
        let x0 = (tw as f32 - pic_w) / 2.0;
        let y0 = (th as f32 - pic_h) / 2.0;
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("present"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipe);
        pass.set_bind_group(0, &bg, &[]);
        pass.set_viewport(x0, y0, pic_w, pic_h, 0.0, 1.0);
        pass.draw(0..3, 0..1);
    }

    /// Draw the players' GBA screens (`(player, 240x160 pixels as 0xAARRGGBB)`) over the
    /// presented picture. `layout`: Auto puts them in the side bars beside the game picture when
    /// they are wide enough (P1/P3 left, P2/P4 right), otherwise in the picture's corners;
    /// Corners always uses the corners; Bottom puts them in a row along the bottom. Call after `blit`.
    #[allow(clippy::too_many_arguments)]
    pub fn panels(&mut self, enc: &mut wgpu::CommandEncoder, vis_w: u32, target: &wgpu::TextureView, fmt: wgpu::TextureFormat, tw: u32, th: u32, list: &[(usize, &[u32])], layout: PanelLayout) {
        let Some(pipe) = self.blit_pipes.get(&fmt).cloned() else { return };
        if list.is_empty() {
            return;
        }
        let (gw, gh) = (240u32, 160u32);
        for &(p, px) in list {
            let slot = &mut self.panel_texs[p & 3];
            if slot.is_none() {
                let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("gba panel"),
                    size: wgpu::Extent3d { width: gw, height: gh, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = tex.create_view(&Default::default());
                *slot = Some((tex, view));
            }
            let (tex, _) = slot.as_ref().unwrap();
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                bytemuck::cast_slice(px),
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(gw * 4), rows_per_image: Some(gh) },
                wgpu::Extent3d { width: gw, height: gh, depth_or_array_layers: 1 },
            );
        }
        // Where the game picture is (as in `blit`).
        let wf = (vis_w as f32 / 640.0).max(1.0);
        let aspect = 4.0 / 3.0 * wf;
        let (box_w, box_h) = if tw as f32 > th as f32 * aspect { (th as f32 * aspect, th as f32) } else { (tw as f32, tw as f32 / aspect) };
        let (bx, by) = ((tw as f32 - box_w) / 2.0, (th as f32 - box_h) / 2.0);
        let side = bx;
        let rect = [0.0f32, 0.0, 1.0, 1.0];
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&rect), usage: wgpu::BufferUsages::UNIFORM });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("gba panels"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipe);
        // Small / medium / large.
        let size = [0.7f32, 1.0, 1.45][layout.size.min(2) as usize];
        let use_sides = layout.place == PanelPlace::Auto && side >= 160.0;
        for (i, &(p, _)) in list.iter().enumerate() {
            let Some((_, view)) = &self.panel_texs[p & 3] else { continue };
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipe.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.nearest) },
                ],
            });
            let right = p & 1 == 1;
            let lower = p >= 2;
            let (x, y, w, h) = if use_sides {
                // Side bars: two panels per bar, as big as fit (smaller when asked).
                let s = (side / gw as f32).min(th as f32 / 2.0 / gh as f32) * size.min(1.0);
                let (w, h) = (gw as f32 * s, gh as f32 * s);
                let x = if right { tw as f32 - side + (side - w) / 2.0 } else { (side - w) / 2.0 };
                let y = if lower { th as f32 / 2.0 + (th as f32 / 2.0 - h) / 2.0 } else { (th as f32 / 2.0 - h) / 2.0 };
                (x, y, w, h)
            } else if layout.place == PanelPlace::Bottom {
                // A row along the bottom of the picture, in player order.
                let n = list.len() as f32;
                let w = (box_w / 5.0 * size).min((box_w - (n + 1.0) * box_w / 80.0) / n);
                let h = w * gh as f32 / gw as f32;
                let m = box_w / 80.0;
                let row = n * w + (n - 1.0) * m;
                let x = bx + (box_w - row) / 2.0 + i as f32 * (w + m);
                (x, by + box_h - h - m, w, h)
            } else {
                let w = box_w / 5.0 * size;
                let h = w * gh as f32 / gw as f32;
                let m = box_w / 80.0;
                let x = if right { bx + box_w - w - m } else { bx + m };
                let y = if lower { by + box_h - h - m } else { by + m };
                (x, y, w, h)
            };
            pass.set_bind_group(0, &bg, &[]);
            pass.set_viewport(x.max(0.0), y.max(0.0), w, h, 0.0, 1.0);
            pass.draw(0..3, 0..1);
        }
    }


    /// Draw a picture made on the CPU (`w` x `h`, 0xAARRGGBB, straight alpha) over the whole
    /// target, scaled up with sharp pixels. Menus and messages use it.
    #[allow(clippy::too_many_arguments)]
    pub fn overlay(&mut self, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, fmt: wgpu::TextureFormat, tw: u32, th: u32, w: u32, h: u32, px: &[u32]) {
        if w == 0 || h == 0 || px.len() < (w * h) as usize {
            return;
        }
        let pipe = match self.overlay_pipes.get(&fmt) {
            Some(p) => p.clone(),
            None => {
                let tex_entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
                let bgl = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("overlay"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::VERTEX,
                            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                            count: None,
                        },
                        tex_entry(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                        tex_entry(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                    ],
                });
                let layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
                let p = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("overlay"),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState { module: &self.blit_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &self.blit_shader,
                        entry_point: Some("fs_alpha"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format: fmt, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    multiview_mask: None,
                    cache: None,
                });
                self.overlay_pipes.insert(fmt, p.clone());
                p
            }
        };
        if self.overlay_tex.as_ref().map(|t| (t.2, t.3) != (w, h)).unwrap_or(true) {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("overlay"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            self.overlay_tex = Some((tex, view, w, h));
        }
        let (tex, view, _, _) = self.overlay_tex.as_ref().unwrap();
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bytemuck::cast_slice(&px[..(w * h) as usize]),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let rect = [0.0f32, 0.0, 1.0, 1.0];
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&rect), usage: wgpu::BufferUsages::UNIFORM });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.nearest) },
            ],
        });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("overlay"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipe);
        pass.set_bind_group(0, &bg, &[]);
        // Integer scale so pixels stay square and sharp; centred.
        let s = (tw / w).min(th / h).max(1) as f32;
        let (vw, vh) = (w as f32 * s, h as f32 * s);
        pass.set_viewport(((tw as f32 - vw) / 2.0).max(0.0), ((th as f32 - vh) / 2.0).max(0.0), vw, vh, 0.0, 1.0);
        pass.draw(0..3, 0..1);
    }
}

impl TexCache {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, scale: u32) -> TexCache {
        let mut t = TexCache {
            device,
            queue,
            scale,
            texs: Default::default(),
            next_id: 1,
            cache: HashMap::default(),
            copies: HashMap::default(),
            xfbs: HashMap::default(),
            dummy: 0,
            ram_xfb: None,
            frame: 1,
            freed: Vec::new(),
            stats: GfxStats::default(),
            log: std::env::var_os("FSA_LOG_GFX").is_some(),
        };
        t.dummy = t.upload_rgba(1, 1, &[vec![0, 0, 0, 0]]);
        t
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Upload an RGBA8 texture with the given mip levels; returns its id.
    pub fn upload_rgba(&mut self, w: u32, h: u32, levels: &[Vec<u8>]) -> u64 {
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        for (l, data) in levels.iter().enumerate() {
            let lw = (w >> l).max(1);
            let lh = (h >> l).max(1);
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: l as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lw * 4), rows_per_image: Some(lh) },
                wgpu::Extent3d { width: lw, height: lh, depth_or_array_layers: 1 },
            );
        }
        let view = tex.create_view(&Default::default());
        let id = self.new_id();
        self.texs.lock().unwrap().insert(id, TexEntry { tex, view, w, h });
        self.stats.textures += 1;
        id
    }

    pub fn render_target(&mut self, w: u32, h: u32) -> u64 {
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb copy"),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: EFB_COLOR_FMT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let id = self.new_id();
        self.texs.lock().unwrap().insert(id, TexEntry { tex, view, w, h });
        id
    }

    /// Find or create the textures used by the current TEV configuration.
    pub fn bind_textures(&mut self, ram: &[u8], bp: &[u32], tmem: &[u8], key: &ShaderKey) -> TexBind {
        let mut tb = TexBind { ids: [self.dummy; 8], samp: [SampKey::default(); 8] };
        let mut used = 0u8;
        for st in 0..key.nstages as usize {
            let tr = key.stages[st].tref;
            if tr & 0x40 != 0 {
                used |= 1 << (tr & 7);
            }
        }
        for j in 0..key.nind as usize {
            used |= 1 << ((key.iref >> (6 * j)) & 7);
        }
        for m in 0..8usize {
            if used & (1 << m) == 0 {
                continue;
            }
            let base = if m < 4 { 0x80 } else { 0xA0 };
            let r = |k: usize| bp[base + k * 4 + (m & 3)];
            let (mode0, mode1, img0, img3, tlut) = (r(0), r(1), r(2), r(5), r(6));
            let w = (img0 & 0x3FF) + 1;
            let h = ((img0 >> 10) & 0x3FF) + 1;
            let fmt = (img0 >> 20) & 0xF;
            let addr = (img3 & 0x00FF_FFFF) << 5 & 0x01FF_FFFF;
            let minf = (mode0 >> 5) & 7;
            let wants_mips = matches!(minf, 1 | 2 | 5 | 6);
            let max_levels = 32 - w.max(h).leading_zeros();
            let levels = if wants_mips { (((mode1 >> 8) & 0xFF) + 15) / 16 + 1 } else { 1 }.clamp(1, max_levels);
            let id = self.lookup_texture(ram, tmem, addr, fmt, w, h, levels, tlut);
            tb.ids[m] = id;
            let mips = self.texs.lock().unwrap().get(&id).map(|t| t.tex.mip_level_count() > 1).unwrap_or(false);
            tb.samp[m] = sampler_key(mode0, mode1, mips);
        }
        tb
    }

    #[allow(clippy::too_many_arguments)]
    fn lookup_texture(&mut self, ram: &[u8], tmem: &[u8], addr: u32, fmt: u32, w: u32, h: u32, levels: u32, tlut: u32) -> u64 {
        // EFB copy at this address?
        let frame = self.frame;
        if let Some(c) = self.copies.get_mut(&addr) {
            if c.w == w && c.h == h {
                if c.checked != frame {
                    let a = addr as usize;
                    c.valid = a + c.ram_len <= ram.len() && hash(&ram[a..a + c.ram_len]) == c.ram_hash;
                    c.checked = frame;
                }
                if c.valid {
                    return c.id;
                }
            }
        }
        let a = addr as usize;
        let mut total = 0usize;
        for l in 0..levels {
            total += tx::level_size(fmt, (w >> l).max(1), (h >> l).max(1));
        }
        if a >= ram.len() {
            return self.dummy;
        }
        let end = (a + total).min(ram.len());
        let (tlut_hash, tlut_fmt, tlut_bytes) = if tx::is_paletted(fmt) {
            let off = ((tlut & 0x3FF) << 9) as usize;
            let n = tx::palette_entries(fmt) * 2;
            let end = (off + n).min(tmem.len());
            (hash(&tmem[off..end]) | 1, (tlut >> 10) & 3, &tmem[off..end])
        } else {
            (0, 0, &tmem[0..0])
        };
        let key = (addr, fmt, w, h, levels | (tlut_fmt << 8), tlut_hash);
        if let Some(e) = self.cache.get_mut(&key) {
            if e.checked == frame {
                return e.id;
            }
            let hsh = hash(&ram[a..end]);
            e.checked = frame;
            if hsh == e.ram_hash {
                return e.id;
            }
        }
        // Decode
        let mut lv = Vec::new();
        let mut p = a;
        for l in 0..levels {
            let lw = (w >> l).max(1);
            let lh = (h >> l).max(1);
            let sz = tx::level_size(fmt, lw, lh);
            let src = &ram[p.min(ram.len())..(p + sz).min(ram.len())];
            lv.push(tx::decode(src, fmt, lw, lh, tlut_bytes, tlut_fmt));
            p += sz;
        }
        let id = self.upload_rgba(w, h, &lv);
        let hsh = hash(&ram[a..end]);
        if let Some(old) = self.cache.insert(key, CacheEntry { id, ram_hash: hsh, checked: frame }) {
            self.freed.push(old.id);
        }
        if self.log {
            eprintln!("[gfx] texture {addr:08X} fmt {fmt} {w}x{h} levels {levels}");
        }
        id
    }

    /// Forget every texture and EFB copy (after a save state is loaded: they belong to another
    /// timeline). Textures are decoded again from RAM; copies reappear when the game makes them.
    pub fn invalidate_all(&mut self) {
        let ids: Vec<u64> = self.cache.drain().map(|(_, e)| e.id).chain(self.copies.drain().map(|(_, c)| c.id)).chain(self.xfbs.drain().map(|(_, c)| c.id)).chain(self.ram_xfb.take()).collect();
        self.freed.extend(ids.into_iter().filter(|&id| id != self.dummy));
    }

    /// BP 0x52: copy the EFB to a texture or the XFB, optionally clearing it.
    pub fn efb_copy(&mut self, ram: &[u8], bp: &[u32], v: u32) -> CopyCmd {
        let src = bp[0x49];
        let size = bp[0x4A];
        let x = src & 0x3FF;
        let y = (src >> 10) & 0x3FF;
        let w = (size & 0x3FF) + 1;
        let h = ((size >> 10) & 0x3FF) + 1;
        let dest = (bp[0x4B] & 0x00FF_FFFF) << 5 & 0x01FF_FFFF;
        let stride = (bp[0x4D] & 0x3FF) * 32;
        let to_xfb = v & (1 << 14) != 0;
        let pe = bp[0x43];
        let pix_fmt = pe & 7;
        let k = self.scale;
        let half = v & (1 << 9) != 0 && !to_xfb;
        let (dw, dh) = if half { (w / 2, h / 2) } else { (w, h) };
        // Widescreen: a copy of the whole original width takes the whole wider EFB.
        let pad = wide_pad();
        let tw = efb_w_total() as f32;
        let wide = pad > 0 && x == 0 && w >= SCREEN_W;
        let (u0, u1) = if wide { (0.0, 1.0) } else { ((x + pad) as f32 / tw, (x + w + pad) as f32 / tw) };
        let rect = [u0, y as f32 / EFB_H as f32, u1, (y + h) as f32 / EFB_H as f32];
        let dpad = if !wide { 0 } else if half { pad / 2 } else { pad };
        let fmt_bits = (v >> 3) & 15;
        let real_fmt = fmt_bits / 2 + (fmt_bits & 1) * 8;
        let intensity = (v >> 15) & 1;
        if pix_fmt == 3 {
            self.stats.depth_copies += 1;
        }
        let mode = if to_xfb { [6u32, 0, (!pe_has_alpha(pe)) as u32, 0] } else { [real_fmt, intensity, (!pe_has_alpha(pe)) as u32, 0] };
        let (ram_len, tex_fmt, key_h) = if to_xfb {
            let lines = {
                let ys = bp[0x4E] & 0x1FF;
                if ys == 0 { h } else { (((h - 1) as f32) * 256.0 / ys as f32) as u32 + 1 }
            };
            ((stride.max(w * 2) * lines) as usize, 0, lines)
        } else {
            let tf = match real_fmt {
                0 => tx::FMT_I4,
                1 | 8..=10 => tx::FMT_I8,
                2 => tx::FMT_IA4,
                3 | 11 | 12 => tx::FMT_IA8,
                4 => tx::FMT_RGB565,
                5 => tx::FMT_RGB5A3,
                7 => tx::FMT_I8,
                _ => tx::FMT_RGBA8,
            };
            (tx::level_size(tf, dw, dh), tf, dh)
        };
        let _ = tex_fmt;
        let a = dest as usize;
        let ram_hash = if a + ram_len <= ram.len() { hash(&ram[a..a + ram_len]) } else { 0 };
        let map = if to_xfb { &mut self.xfbs } else { &mut self.copies };
        let reuse = map.get(&dest).filter(|c| c.w == dw && c.h == key_h && c.wide == wide).map(|c| c.id);
        let id = match reuse {
            Some(id) if self.texs.lock().unwrap().contains_key(&id) => id,
            _ => self.render_target((dw + 2 * dpad) * k, dh * k),
        };
        let entry = EfbCopy { id, w: dw, h: key_h, ram_len, ram_hash, checked: 0, valid: false, wide };
        if to_xfb {
            self.xfbs.insert(dest, entry);
            self.stats.xfb_copies += 1;
        } else {
            self.copies.insert(dest, entry);
            self.stats.efb_copies += 1;
        }
        if self.log {
            eprintln!("[gfx] copy {} {x},{y} {w}x{h} -> {dest:08X} fmt {real_fmt} int {intensity} clear {}", if to_xfb { "XFB" } else { "TEX" }, (v >> 11) & 1);
        }
        let clear = if v & (1 << 11) != 0 { Some(ClearCmd::from_bp(bp, [x, y, x + w, y + h])) } else { None };
        CopyCmd { rect, mode, dst: id, clear }
    }

    /// End of a video field: pick the texture holding the XFB at `addr`.
    /// Returns (texture id, visible width, height) in native pixels.
    pub fn end_field(&mut self, ram: &[u8], addr: u32, w: u32, h: u32) -> Option<(u64, u32, u32)> {
        self.frame += 1;
        let addr = addr & 0x01FF_FFFF;
        if w == 0 || h == 0 {
            return None;
        }
        // An XFB copy that starts at (or contains) this address and whose RAM is unchanged.
        let mut found = None;
        for (&a, c) in self.xfbs.iter() {
            if addr >= a && (addr as usize) < a as usize + c.ram_len.max(1) {
                let s = a as usize;
                if s + c.ram_len <= ram.len() && hash(&ram[s..s + c.ram_len]) == c.ram_hash {
                    // A widescreen copy shows its extra width too.
                    found = Some((c.id, if c.wide { c.w + 2 * wide_pad() } else { c.w }, c.h));
                    if a == addr {
                        break;
                    }
                }
            }
        }
        if let Some(f) = found {
            self.stats.presents_copy += 1;
            return Some(f);
        }
        // Otherwise the CPU wrote the XFB itself (YUV 4:2:2).
        let a = addr as usize;
        let n = (w * h * 2) as usize;
        if a + n > ram.len() {
            return None;
        }
        let px = yuyv_to_rgba(&ram[a..a + n], w, h);
        if let Some(old) = self.ram_xfb.take() {
            self.freed.push(old);
        }
        let id = self.upload_rgba(w, h, &[px]);
        self.ram_xfb = Some(id);
        self.stats.presents_ram += 1;
        Some((id, w, h))
    }

    /// Read a texture back as RGBA8 (for frame dumps).
    pub fn read_rgba(&self, id: u64) -> Option<(u32, u32, Vec<u8>)> {
        let tex = self.texs.lock().unwrap().get(&id)?.tex.clone();
        let (w, h) = (tex.width(), tex.height());
        let bpr = (w * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (bpr * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let data = slice.get_mapped_range().ok()?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let o = (y * bpr) as usize;
            out.extend_from_slice(&data[o..o + (w * 4) as usize]);
        }
        Some((w, h, out))
    }
}

fn sampler_key(mode0: u32, mode1: u32, mips: bool) -> SampKey {
    SampKey {
        wrap_s: (mode0 & 3) as u8,
        wrap_t: ((mode0 >> 2) & 3) as u8,
        mag: ((mode0 >> 4) & 1) as u8,
        min: if mips { ((mode0 >> 5) & 7) as u8 } else { ((mode0 >> 5) & 4) as u8 },
        lod_min: (mode1 & 0xFF) as u8,
        lod_max: ((mode1 >> 8) & 0xFF) as u8,
    }
}


fn simple_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    fmt: wgpu::TextureFormat,
    ds: Option<wgpu::DepthStencilState>,
    writes: wgpu::ColorWrites,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(layout),
        vertex: wgpu::VertexState { module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: ds,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format: fmt, blend: None, write_mask: writes })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Convert a YUV 4:2:2 (Y0 U Y1 V) external framebuffer to RGBA8.
pub fn yuyv_to_rgba(src: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let conv = |y: f32, u: f32, v: f32| -> [u8; 3] {
        let y = 1.164 * (y - 16.0);
        let r = y + 1.596 * (v - 128.0);
        let g = y - 0.392 * (u - 128.0) - 0.813 * (v - 128.0);
        let b = y + 2.017 * (u - 128.0);
        [r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8]
    };
    for p in 0..(w * h / 2) as usize {
        let s = &src[p * 4..p * 4 + 4];
        let (y0, u, y1, v) = (s[0] as f32, s[1] as f32, s[2] as f32, s[3] as f32);
        let a = conv(y0, u, v);
        let b = conv(y1, u, v);
        out[p * 8..p * 8 + 3].copy_from_slice(&a);
        out[p * 8 + 3] = 255;
        out[p * 8 + 4..p * 8 + 7].copy_from_slice(&b);
        out[p * 8 + 7] = 255;
    }
    out
}

/// Create a headless device (no window).
pub fn headless_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
}

/// Pipeline creation statistics (count, total host time): new pipelines stall the frame.
pub static PIPE_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static PIPE_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
struct PipeTimer(std::time::Instant);
impl Drop for PipeTimer {
    fn drop(&mut self) {
        PIPE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        PIPE_NANOS.fetch_add(self.0.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}
