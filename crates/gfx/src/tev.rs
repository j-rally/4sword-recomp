//! TEV (texture environment) pixel pipeline -> WGSL.
//!
//! Integer arithmetic follows the hardware (and Dolphin's research into it): 8-bit a/b/c inputs,
//! 11-bit signed d input and registers, c expanded to 0..256, rounding bias inside the lerp.

use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Stage {
    pub cenv: u32,
    pub aenv: u32,
    /// texmap 0-2, texcoord 3-5, tex enable 6, colour channel 7-9
    pub tref: u32,
    pub kcsel: u8,
    pub kasel: u8,
    /// Indirect command (BP 0x10+stage, 21 bits).
    pub ind: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct ShaderKey {
    pub nstages: u8,
    pub stages: [Stage; 16],
    /// Four swap tables, 2 bits per component (r,g,b,a), 8 bits per table.
    pub swap: [u8; 4],
    /// comp0 0-2, comp1 3-5, logic 6-7
    pub alpha_test: u8,
    /// fsel 0-2, proj 3
    pub fog: u8,
    /// Replace output alpha with the constant alpha.
    pub const_alpha: bool,
    /// Texture coordinates carried per vertex (XF numTexGens, 0-8).
    pub ntex: u8,
    /// Number of indirect texture stages (GENMODE).
    pub nind: u8,
    /// Indirect stage texmap/texcoord pairs (BP 0x27, used stages only).
    pub iref: u32,
    /// Indirect texcoord scales, 4+4 bits (s, t) per indirect stage.
    pub iss: u32,
}

/// Packed vertex: position (4 x f32), two colours (4 x u8 each), then `ntex` texcoords (s, t, q).
pub fn vertex_stride(ntex: u8) -> u64 {
    24 + 12 * ntex as u64
}

pub const UNIFORM_SIZE: u64 = 768;

/// Per-draw uniform block (must match the WGSL struct below).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable, Default)]
pub struct Uniforms {
    pub creg: [[i32; 4]; 4],
    pub kreg: [[i32; 4]; 4],
    /// alpha ref0, ref1, constant alpha, unused
    pub aref: [i32; 4],
    /// fog colour rgb
    pub fogc: [i32; 4],
    /// fog A, C, B magnitude, B shift
    pub fogp: [f32; 4],
    /// texcoord scale (SU size registers) per texcoord
    pub su: [[f32; 4]; 8],
    /// 1/texture size per texmap
    pub invts: [[f32; 4]; 8],
    /// Indirect matrices: rows (ma, mc, me, 17 - scale) and (mb, md, mf, 17 - scale).
    pub imtx: [[i32; 4]; 6],
    pub _pad: [f32; 32],
    pub _pad2: [f32; 28],
}

const COMMON: &str = r#"
struct U {
  creg: array<vec4<i32>, 4>,
  kreg: array<vec4<i32>, 4>,
  aref: vec4<i32>,
  fogc: vec4<i32>,
  fogp: vec4<f32>,
  su: array<vec4<f32>, 8>,
  invts: array<vec4<f32>, 8>,
  imtx: array<vec4<i32>, 6>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var t0: texture_2d<f32>;
@group(1) @binding(1) var t1: texture_2d<f32>;
@group(1) @binding(2) var t2: texture_2d<f32>;
@group(1) @binding(3) var t3: texture_2d<f32>;
@group(1) @binding(4) var t4: texture_2d<f32>;
@group(1) @binding(5) var t5: texture_2d<f32>;
@group(1) @binding(6) var t6: texture_2d<f32>;
@group(1) @binding(7) var t7: texture_2d<f32>;
@group(1) @binding(8) var s0: sampler;
@group(1) @binding(9) var s1: sampler;
@group(1) @binding(10) var s2: sampler;
@group(1) @binding(11) var s3: sampler;
@group(1) @binding(12) var s4: sampler;
@group(1) @binding(13) var s5: sampler;
@group(1) @binding(14) var s6: sampler;
@group(1) @binding(15) var s7: sampler;

fn sr3(x: vec3<i32>, n: u32) -> vec3<i32> { return x >> vec3<u32>(n); }
fn sr1(x: i32, n: u32) -> i32 { return x >> n; }
fn uvof(tc: vec3<f32>, coord: u32, map: u32) -> vec2<f32> {
  var q = tc.z;
  if (q == 0.0) { q = 1.0; }
  return tc.xy / q * u.su[coord].xy * u.invts[map].xy;
}
fn texel(tc: vec3<f32>, coord: u32) -> vec2<f32> {
  var q = tc.z;
  if (q == 0.0) { q = 1.0; }
  return tc.xy / q * u.su[coord].xy;
}
fn ishift(v: vec2<i32>, s: i32) -> vec2<i32> {
  if (s >= 0) { return v >> vec2<u32>(u32(s)); }
  return v << vec2<u32>(u32(-s));
}
fn iwrap(v: i32, w: u32) -> i32 {
  if (w == 0u) { return v; }
  if (w >= 6u) { return 0; }
  let m = (256 >> (w - 1u)) << 7u;
  return v - m * i32(floor(f32(v) / f32(m)));
}
fn smp(c: vec4<f32>) -> vec4<i32> { return vec4<i32>(round(c * 255.0)); }
"#;

const KONST: [i32; 8] = [255, 223, 191, 159, 128, 96, 64, 32];
const COMP: [char; 4] = ['r', 'g', 'b', 'a'];

fn kc_expr(sel: u8) -> String {
    match sel {
        0..=7 => format!("vec3<i32>({})", KONST[sel as usize]),
        0x0C..=0x0F => format!("u.kreg[{}].rgb", sel - 0x0C),
        0x10..=0x1F => {
            let i = sel & 3;
            let c = COMP[((sel - 0x10) >> 2) as usize];
            format!("u.kreg[{i}].{c}{c}{c}")
        }
        _ => "vec3<i32>(0)".into(),
    }
}
fn ka_expr(sel: u8) -> String {
    match sel {
        0..=7 => format!("{}", KONST[sel as usize]),
        0x10..=0x1F => {
            let i = sel & 3;
            let c = COMP[((sel - 0x10) >> 2) as usize];
            format!("u.kreg[{i}].{c}")
        }
        _ => "0".into(),
    }
}

fn swz(table: u8) -> String {
    (0..4).map(|k| COMP[((table >> (2 * k)) & 3) as usize]).collect()
}

const CIN: [&str; 16] = [
    "prev.rgb",
    "prev.aaa",
    "c0.rgb",
    "c0.aaa",
    "c1.rgb",
    "c1.aaa",
    "c2.rgb",
    "c2.aaa",
    "tex.rgb",
    "tex.aaa",
    "ras.rgb",
    "ras.aaa",
    "vec3<i32>(255)",
    "vec3<i32>(128)",
    "kc",
    "vec3<i32>(0)",
];
const AIN: [&str; 8] = ["prev.a", "c0.a", "c1.a", "c2.a", "tex.a", "ras.a", "ka", "0"];
const DEST: [&str; 4] = ["prev", "c0", "c1", "c2"];

fn alpha_cmp(comp: u8, r: &str) -> String {
    match comp & 7 {
        0 => "false".into(),
        1 => format!("(av < {r})"),
        2 => format!("(av == {r})"),
        3 => format!("(av <= {r})"),
        4 => format!("(av > {r})"),
        5 => format!("(av != {r})"),
        6 => format!("(av >= {r})"),
        _ => "true".into(),
    }
}

pub fn generate(k: &ShaderKey) -> String {
    let mut s = String::with_capacity(8192);
    s.push_str(COMMON);
    let nt = (k.ntex as usize).min(8);
    s.push_str("struct VIn {
  @location(0) pos: vec4<f32>,
  @location(1) col0: vec4<f32>,
  @location(2) col1: vec4<f32>,
");
    for t in 0..nt {
        let _ = writeln!(s, "  @location({}) tc{t}: vec3<f32>,", 3 + t);
    }
    s.push_str("};
struct VOut {
  @builtin(position) pos: vec4<f32>,
  @location(0) col0: vec4<f32>,
  @location(1) col1: vec4<f32>,
");
    for t in 0..nt {
        let _ = writeln!(s, "  @location({}) tc{t}: vec3<f32>,", 2 + t);
    }
    s.push_str("};
@vertex fn vs(v: VIn) -> VOut {
  var o: VOut;
  o.pos = v.pos;
  o.col0 = v.col0 * 255.0;
  o.col1 = v.col1 * 255.0;
");
    for t in 0..nt {
        let _ = writeln!(s, "  o.tc{t} = v.tc{t};");
    }
    s.push_str("  return o;
}
");
    // Texcoords the vertex doesn't carry read as (0, 0, 1).
    let tc = |coord: u32| if (coord as usize) < nt { format!("i.tc{coord}") } else { "vec3<f32>(0.0, 0.0, 1.0)".to_string() };
    s.push_str("@fragment fn fs(i: VOut) -> @location(0) vec4<f32> {\n");
    s.push_str("  var prev = u.creg[0]; var c0 = u.creg[1]; var c1 = u.creg[2]; var c2 = u.creg[3];\n");
    s.push_str("  let ras0 = vec4<i32>(round(i.col0)); let ras1 = vec4<i32>(round(i.col1));\n");
    // Sample every texture any stage uses (sampling must be in uniform control flow).
    let n = (k.nstages as usize).clamp(1, 16);
    // Indirect stages: sample the offset textures.
    let nind = (k.nind as usize).min(4);
    for j in 0..nind {
        let map = (k.iref >> (6 * j)) & 7;
        let coord = (k.iref >> (6 * j + 3)) & 7;
        let ss = (k.iss >> (8 * j)) & 0xFF;
        let _ = writeln!(s, "  let ind{j} = smp(textureSample(t{map}, s{map}, texel({}, {coord}u) / vec2<f32>({}.0, {}.0) * u.invts[{map}].xy));",
            tc(coord), 1u32 << (ss & 15), 1u32 << (ss >> 4));
    }
    if k.stages[..n].iter().any(|g| g.ind != 0) {
        s.push_str("  var tevc = vec2<i32>(0);
");
    }
    for st in 0..n {
        let g = &k.stages[st];
        let map = g.tref & 7;
        let coord = (g.tref >> 3) & 7;
        let en = g.tref & 0x40 != 0;
        if g.ind != 0 {
            let ind = g.ind;
            let (bt, fmt, bias, mid) = ((ind & 3) as usize, (ind >> 2) & 3, (ind >> 4) & 7, (ind >> 9) & 15);
            let (sw, tw, fb) = ((ind >> 13) & 7, (ind >> 16) & 7, ind & (1 << 20) != 0);
            let _ = writeln!(s, "  {{ // indirect, stage {st}");
            let _ = writeln!(s, "    let fp = vec2<i32>(floor(texel({}, {coord}u) * 128.0));", tc(coord));
            if bt < nind {
                let mask = [0xFF, 0x1F, 0x0F, 0x07][fmt as usize];
                let bv = if fmt == 0 { -128 } else { 1 };
                let b = |bit: u32| if bias & bit != 0 { bv } else { 0 };
                let _ = writeln!(s, "    let crd = (ind{bt}.abg & vec3<i32>({mask})) + vec3<i32>({}, {}, {});", b(1), b(2), b(4));
            } else {
                s.push_str("    let crd = vec3<i32>(0);
");
            }
            let mi = (mid & 3) as usize;
            let trans = if mi == 0 {
                "vec2<i32>(0)".to_string()
            } else {
                let r0 = 2 * (mi - 1);
                match mid >> 2 {
                    0 => format!("ishift(vec2<i32>(dot(u.imtx[{r0}].xyz, crd), dot(u.imtx[{}].xyz, crd)) >> vec2<u32>(3u), u.imtx[{r0}].w)", r0 + 1),
                    1 => format!("ishift((fp * crd.xx) >> vec2<u32>(8u), u.imtx[{r0}].w)"),
                    _ => format!("ishift((fp * crd.yy) >> vec2<u32>(8u), u.imtx[{r0}].w)"),
                }
            };
            let _ = writeln!(s, "    let wc = vec2<i32>(iwrap(fp.x, {sw}u), iwrap(fp.y, {tw}u));");
            if fb {
                let _ = writeln!(s, "    tevc = tevc + wc + {trans};");
            } else {
                let _ = writeln!(s, "    tevc = wc + {trans};");
            }
            s.push_str("  }
");
            if en {
                let _ = writeln!(s, "  let smp{st} = smp(textureSample(t{map}, s{map}, vec2<f32>(tevc) / 128.0 * u.invts[{map}].xy));");
            }
        } else if en {
            let _ = writeln!(s, "  let smp{st} = smp(textureSample(t{map}, s{map}, uvof({}, {coord}u, {map}u)));", tc(coord));
        }
    }
    for st in 0..n {
        let g = &k.stages[st];
        let ce = g.cenv;
        let ae = g.aenv;
        let en = g.tref & 0x40 != 0;
        let chan = (g.tref >> 7) & 7;
        let rswap = swz(k.swap[(ae & 3) as usize]);
        let tswap = swz(k.swap[((ae >> 2) & 3) as usize]);
        let _ = writeln!(s, "  {{ // stage {st}");
        if en {
            let _ = writeln!(s, "    let tex = smp{st}.{tswap};");
        } else {
            s.push_str("    let tex = vec4<i32>(0);\n");
        }
        let ras = match chan {
            0 => format!("ras0.{rswap}"),
            1 => format!("ras1.{rswap}"),
            _ => "vec4<i32>(0)".into(),
        };
        let _ = writeln!(s, "    let ras = {ras};");
        let _ = writeln!(s, "    let kc = {}; let ka = {};", kc_expr(g.kcsel), ka_expr(g.kasel));
        let (cd, cc, cb, ca) = (ce & 15, (ce >> 4) & 15, (ce >> 8) & 15, (ce >> 12) & 15);
        let (ad, ac, ab, aa) = ((ae >> 4) & 7, (ae >> 7) & 7, (ae >> 10) & 7, (ae >> 13) & 7);
        let _ = writeln!(s, "    let ia = vec4<i32>({}, {}) & vec4<i32>(255);", CIN[ca as usize], AIN[aa as usize]);
        let _ = writeln!(s, "    let ib = vec4<i32>({}, {}) & vec4<i32>(255);", CIN[cb as usize], AIN[ab as usize]);
        let _ = writeln!(s, "    let ic = vec4<i32>({}, {}) & vec4<i32>(255);", CIN[cc as usize], AIN[ac as usize]);
        let _ = writeln!(s, "    let id = vec4<i32>({}, {});", CIN[cd as usize], AIN[ad as usize]);
        // colour
        let rc = combiner(ce, false);
        let ra = combiner(ae, true);
        let _ = writeln!(s, "    let rc = {rc};");
        let _ = writeln!(s, "    let ra = {ra};");
        let cdest = DEST[((ce >> 22) & 3) as usize];
        let adest = DEST[((ae >> 22) & 3) as usize];
        let _ = writeln!(s, "    {cdest} = vec4<i32>(rc, {cdest}.a);");
        let _ = writeln!(s, "    {adest}.a = ra;");
        s.push_str("  }\n");
    }
    let last = &k.stages[n - 1];
    let lc = DEST[((last.cenv >> 22) & 3) as usize];
    let la = DEST[((last.aenv >> 22) & 3) as usize];
    let _ = writeln!(s, "  var outc = vec4<i32>({lc}.rgb, {la}.a) & vec4<i32>(255);");
    // Alpha test
    let at = k.alpha_test;
    let (c0, c1, logic) = (at & 7, (at >> 3) & 7, (at >> 6) & 3);
    let always = match logic {
        0 => c0 == 7 && c1 == 7,
        1 => c0 == 7 || c1 == 7,
        _ => false,
    };
    if !always {
        s.push_str("  let av = outc.a;\n");
        let a = alpha_cmp(c0, "u.aref.x");
        let b = alpha_cmp(c1, "u.aref.y");
        let e = match logic {
            0 => format!("({a} && {b})"),
            1 => format!("({a} || {b})"),
            2 => format!("({a} != {b})"),
            _ => format!("({a} == {b})"),
        };
        let _ = writeln!(s, "  if (!{e}) {{ discard; }}");
    }
    // Fog
    let fsel = k.fog & 7;
    if fsel != 0 {
        s.push_str("  let zc = i.pos.z * 16777215.0;\n");
        if k.fog & 8 == 0 {
            s.push_str("  let ze = (u.fogp.x * 16777216.0) / (u.fogp.z - floor(zc / exp2(u.fogp.w)));\n");
        } else {
            s.push_str("  let ze = u.fogp.x * zc / 16777216.0;\n");
        }
        s.push_str("  var fog = clamp(ze - u.fogp.y, 0.0, 1.0);\n");
        match fsel {
            4 => s.push_str("  fog = 1.0 - exp2(-8.0 * fog);\n"),
            5 => s.push_str("  fog = 1.0 - exp2(-8.0 * fog * fog);\n"),
            6 => s.push_str("  fog = exp2(-8.0 * (1.0 - fog));\n"),
            7 => s.push_str("  fog = exp2(-8.0 * (1.0 - fog) * (1.0 - fog));\n"),
            _ => {}
        }
        s.push_str("  let ifog = i32(round(fog * 256.0));\n");
        s.push_str("  outc = vec4<i32>(sr3(outc.rgb * (256 - ifog) + u.fogc.rgb * ifog, 8u), outc.a);\n");
    }
    if k.const_alpha {
        s.push_str("  outc.a = u.aref.z;\n");
    }
    s.push_str("  return vec4<f32>(outc) / 255.0;\n}\n");
    s
}

/// Expression for one TEV combiner (colour: vec3 over .rgb, alpha: scalar over .a).
fn combiner(env: u32, alpha: bool) -> String {
    let bias = (env >> 16) & 3;
    let sub = (env >> 18) & 1 != 0;
    let clampv = (env >> 19) & 1 != 0;
    let shift = (env >> 20) & 3;
    let (cm, ty, sr) = if alpha { (".a", "i32", "sr1") } else { (".rgb", "vec3<i32>", "sr3") };
    let (a, b, c, d) = (format!("ia{cm}"), format!("ib{cm}"), format!("ic{cm}"), format!("id{cm}"));
    let raw = if bias == 3 {
        let cmp = (shift << 1) | sub as u32;
        let zero = format!("{ty}(0)");
        let sel = |cond: &str| format!("select({zero}, {c}, {cond})");
        let v = match cmp {
            0 => sel("ia.r > ib.r"),
            1 => sel("ia.r == ib.r"),
            2 => sel("(ia.r + ia.g * 256) > (ib.r + ib.g * 256)"),
            3 => sel("(ia.r + ia.g * 256) == (ib.r + ib.g * 256)"),
            4 => sel("(ia.r + ia.g * 256 + ia.b * 65536) > (ib.r + ib.g * 256 + ib.b * 65536)"),
            5 => sel("(ia.r + ia.g * 256 + ia.b * 65536) == (ib.r + ib.g * 256 + ib.b * 65536)"),
            6 => sel(&format!("{a} > {b}")),
            _ => sel(&format!("{a} == {b}")),
        };
        format!("({d} + {v})")
    } else {
        let left = [1, 2, 4, 1][shift as usize];
        let right = if shift == 3 { 1 } else { 0 };
        let lb = match (sub, (shift == 3) == alpha) {
            (false, true) => 128,
            (true, true) => 127,
            _ => 0,
        };
        let biasv = match bias {
            1 => " + 128",
            2 => " - 128",
            _ => "",
        };
        let op = if sub { "-" } else { "+" };
        let lerp = format!("{sr}((({a}) * 256 + ({b} - {a}) * ({c} + {sr}({c}, 7u))) * {left} + {lb}, 8u)");
        format!("{sr}((({d}{biasv}) * {left}) {op} {lerp}, {right}u)")
    };
    if clampv {
        format!("clamp({raw}, {ty}(0), {ty}(255))")
    } else {
        format!("clamp({raw}, {ty}(-1024), {ty}(1023))")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generates_valid_wgsl() {
        let mut k = ShaderKey { nstages: 2, ..Default::default() };
        // stage 0: out = tex * ras
        k.stages[0].cenv = (0xF << 12) | (0x8 << 8) | (0xA << 4) | 0xF | (1 << 19);
        k.stages[0].aenv = (7 << 13) | (4 << 10) | (5 << 7) | (7 << 4) | (1 << 19);
        k.stages[0].tref = 0x40;
        k.stages[0].ind = 0x270 | (1 << 20) | (2 << 13);
        k.stages[1].ind = 0x470 | 1;
        k.nind = 1;
        k.iref = 0x12;
        k.iss = 0x21;
        // stage 1: compare mode
        k.stages[1].cenv = (3 << 16) | (3 << 20) | (2 << 12) | (4 << 8);
        k.stages[1].aenv = (3 << 16) | (1 << 18) | (3 << 20);
        k.swap = [0b11_10_01_00; 4];
        k.alpha_test = 4 | (7 << 3);
        k.fog = 2;
        let src = generate(&k);
        let module = naga::front::wgsl::parse_str(&src).unwrap_or_else(|e| panic!("{}\n{}", e.emit_to_string(&src), src));
        let mut v = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all());
        v.validate(&module).unwrap_or_else(|e| panic!("{e:?}\n{src}"));
    }
}
