//! `#![no_std]` glTF 2.0 `.glb` parser, humanoid + facial bone retargeter, auto-skinner,
//! and RAGE9-ready native meshlet packer.
//!
//! Pure `core` + `alloc` with zero external crate dependencies so mods compiled for
//! `x86_64-pc-windows-msvc` (`#![no_std]`) can load embedded or disk `.glb` models directly
//! into RAGE9 vertex/index/meshlet buffers.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

/// Maximum unique vertices per GPU meshlet (standard D3D12 / RAGE9 bound).
pub const MESHLET_MAX_VERTICES: usize = 128;
/// Maximum triangles per GPU meshlet (standard D3D12 / RAGE9 bound).
pub const MESHLET_MAX_TRIANGLES: usize = 128;

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const GLB_CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"

// glTF 2.0 component types
const COMP_BYTE: u32 = 5120;
const COMP_UBYTE: u32 = 5121;
const COMP_SHORT: u32 = 5122;
const COMP_USHORT: u32 = 5123;
const COMP_UINT: u32 = 5125;
const COMP_FLOAT: u32 = 5126;

/// Errors returned while parsing a binary `.glb` container or extracting glTF 2.0 geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlbError {
    /// Input buffer is shorter than the 12-byte GLB header or a declared chunk length.
    TooShort,
    /// Header magic does not equal `0x46546C67` ("glTF").
    BadMagic,
    /// GLB version is not 2.
    UnsupportedVersion,
    /// Container has no JSON chunk (`0x4E4F534A`).
    MissingJsonChunk,
    /// JSON chunk is not valid UTF-8 or failed to parse.
    InvalidJson,
    /// An accessor or embedded image references the BIN chunk (`0x004E4942`), which is absent.
    MissingBinChunk,
    /// An accessor, buffer view, or component type is out of bounds or unsupported.
    InvalidAccessor,
    /// The glTF scene contained no triangle geometry.
    EmptyMesh,
}

impl fmt::Display for GlbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("GLB data is truncated"),
            Self::BadMagic => f.write_str("invalid GLB magic (expected 'glTF')"),
            Self::UnsupportedVersion => f.write_str("unsupported GLB version (expected 2)"),
            Self::MissingJsonChunk => f.write_str("GLB is missing the JSON chunk"),
            Self::InvalidJson => f.write_str("GLB JSON chunk is invalid"),
            Self::MissingBinChunk => f.write_str("GLB is missing the BIN chunk"),
            Self::InvalidAccessor => f.write_str("invalid glTF accessor or bufferView"),
            Self::EmptyMesh => f.write_str("GLB contains no triangle geometry"),
        }
    }
}

/// Target coordinate system for extracted mesh positions, normals, and tangents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoordSystem {
    /// GTA VI / RAGE9 right-handed Z-up: `(x, -z, y)` (proper +90° rotation around X).
    #[default]
    GtaZUp,
    /// Native glTF 2.0 right-handed Y-up: `(x, y, z)`.
    GltfYUp,
}

/// Embedded PBR texture bytes sliced from the GLB BIN chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedImage {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// glTF 2.0 material alpha mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

/// Extracted glTF 2.0 PBR metallic-roughness material.
#[derive(Debug, Clone, PartialEq)]
pub struct GlbMaterial {
    pub name: String,
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub base_color_image: Option<EmbeddedImage>,
    pub normal_image: Option<EmbeddedImage>,
    pub metallic_roughness_image: Option<EmbeddedImage>,
}

impl Default for GlbMaterial {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            base_color_image: None,
            normal_image: None,
            metallic_roughness_image: None,
        }
    }
}

/// Extracted mesh, skin, and material data from a `.glb` asset.
#[derive(Debug, Clone)]
pub struct GlbAsset {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[u8; 4]>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    /// Per-triangle material index into [`Self::materials`] (`u16::MAX` if no material).
    /// Length matches `indices.len() / 3`.
    pub triangle_materials: Vec<u16>,
    pub joint_names: Vec<String>,
    pub inverse_bind_matrices: Vec<[f32; 16]>,
    pub materials: Vec<GlbMaterial>,
    pub coord_system: CoordSystem,
}

/// GTA VI 32-bit lowercase JOAAT humanoid body and facial bone IDs.
pub mod bones {
    /// Computes the 32-bit lowercase Jenkins one-at-a-time (JOAAT) hash used by RAGE9.
    pub const fn joaat_lower(s: &str) -> u32 {
        let bytes = s.as_bytes();
        let mut h: u32 = 0;
        let mut i = 0;
        while i < bytes.len() {
            let mut b = bytes[i];
            if b >= b'A' && b <= b'Z' {
                b += 32;
            }
            h = h.wrapping_add(b as u32);
            h = h.wrapping_add(h << 10);
            h ^= h >> 6;
            i += 1;
        }
        h = h.wrapping_add(h << 3);
        h ^= h >> 11;
        h = h.wrapping_add(h << 15);
        h
    }

    // Humanoid body bones (matching crates/viper-layout/src/game.rs::native_mesh::BONE_*)
    pub const SKEL_ROOT: u32 = 0x6686_685C;
    pub const SKEL_PELVIS: u32 = 0x8133_DE19;
    pub const SKEL_SPINE0: u32 = 0x41E5_D6A1;
    pub const SKEL_SPINE1: u32 = 0xE072_93B0;
    pub const SKEL_SPINE2: u32 = 0xF242_374F;
    pub const SKEL_SPINE3: u32 = 0x2B3F_A955;
    pub const SKEL_SPINE4: u32 = 0xFA0C_C6E4;
    pub const SKEL_SPINE5: u32 = 0xA54D_1D66;
    pub const SKEL_NECK0: u32 = 0x216B_0232;
    pub const SKEL_NECK1: u32 = 0x5F05_7D66;
    pub const SKEL_NECK2: u32 = 0x4F97_DE8B;
    pub const SKEL_NECK3: u32 = 0x7A87_3469;
    pub const SKEL_HEAD: u32 = 0x34C5_3E77;

    pub const SKEL_L_CLAVICLE: u32 = 0xFB61_FBB5;
    pub const SKEL_L_UPPER_ARM: u32 = 0x3363_E579;
    pub const SKEL_L_FOREARM: u32 = 0x052E_A8FA;
    pub const SKEL_L_HAND: u32 = 0xA49B_BD43;

    pub const SKEL_R_CLAVICLE: u32 = 0xB130_45DC;
    pub const SKEL_R_UPPER_ARM: u32 = 0x0295_D8F8;
    pub const SKEL_R_FOREARM: u32 = 0xB409_B89D;
    pub const SKEL_R_HAND: u32 = 0xB35A_BA83;

    pub const SKEL_L_THIGH: u32 = 0x3314_F242;
    pub const SKEL_L_CALF: u32 = 0xAF6F_89C0;
    pub const SKEL_L_FOOT: u32 = 0x3EC3_BB37;
    pub const SKEL_L_TOE0: u32 = 0x7E92_B994;

    pub const SKEL_R_THIGH: u32 = 0x364E_7F26;
    pub const SKEL_R_CALF: u32 = 0xD1BD_2D01;
    pub const SKEL_R_FOOT: u32 = 0xAFCE_3373;
    pub const SKEL_R_TOE0: u32 = 0xC5AE_0503;

    // Facial rig bones (32-bit lowercase JOAAT)
    pub const FACIAL_JAW: u32 = joaat_lower("FACIAL_jaw");
    pub const FACIAL_CHIN: u32 = joaat_lower("FACIAL_chin");
    pub const FACIAL_L_EYE: u32 = joaat_lower("FACIAL_L_eye");
    pub const FACIAL_R_EYE: u32 = joaat_lower("FACIAL_R_eye");
    pub const FACIAL_L_EYEBROW: u32 = joaat_lower("FACIAL_L_eyebrow");
    pub const FACIAL_R_EYEBROW: u32 = joaat_lower("FACIAL_R_eyebrow");
    pub const FACIAL_L_EYELID_UPPER: u32 = joaat_lower("FACIAL_L_eyelidUpper");
    pub const FACIAL_R_EYELID_UPPER: u32 = joaat_lower("FACIAL_R_eyelidUpper");
    pub const FACIAL_L_EYELID_LOWER: u32 = joaat_lower("FACIAL_L_eyelidLower");
    pub const FACIAL_R_EYELID_LOWER: u32 = joaat_lower("FACIAL_R_eyelidLower");
    pub const FACIAL_LIP_UPPER: u32 = joaat_lower("FACIAL_lipUpper");
    pub const FACIAL_LIP_LOWER: u32 = joaat_lower("FACIAL_lipLower");
    pub const FACIAL_L_LIP_CORNER: u32 = joaat_lower("FACIAL_L_lipCorner");
    pub const FACIAL_R_LIP_CORNER: u32 = joaat_lower("FACIAL_R_lipCorner");
    pub const FACIAL_L_CHEEK: u32 = joaat_lower("FACIAL_L_cheek");
    pub const FACIAL_R_CHEEK: u32 = joaat_lower("FACIAL_R_cheek");
    pub const FACIAL_TONGUE: u32 = joaat_lower("FACIAL_tongue");
}

// ============================================================================
// no_std math helpers
// ============================================================================

#[inline]
fn abs_f32(x: f32) -> f32 {
    f32::from_bits(x.to_bits() & 0x7FFF_FFFF)
}

#[inline]
fn clamp_f32(x: f32, lo: f32, hi: f32) -> f32 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// Pure `no_std` Newton-Raphson `sqrt(x)` for `f32`.
#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1FC0_0000);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn normalize3(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len_sq = dot3(v, v);
    if len_sq > 1e-12 {
        let inv = 1.0 / sqrt_f32(len_sq);
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

#[inline]
fn convert_vec3(v: [f32; 3], coords: CoordSystem) -> [f32; 3] {
    match coords {
        CoordSystem::GtaZUp => [v[0], -v[2], v[1]],
        CoordSystem::GltfYUp => v,
    }
}

#[inline]
fn mat4_identity() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, //
    ]
}

/// Column-major 4x4 matrix multiplication (`a * b`).
fn mat4_mul(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = a[row] * b[col * 4]
                + a[4 + row] * b[col * 4 + 1]
                + a[8 + row] * b[col * 4 + 2]
                + a[12 + row] * b[col * 4 + 3];
        }
    }
    out
}

/// Builds a column-major 4x4 TRS matrix from glTF translation, quaternion `[x,y,z,w]`, and scale.
fn mat4_from_trs(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> [f32; 16] {
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    let inv = if len_sq > 1e-12 {
        1.0 / sqrt_f32(len_sq)
    } else {
        1.0
    };
    let (x, y, z, w) = (q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv);
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);

    [
        (1.0 - 2.0 * (yy + zz)) * s[0],
        (2.0 * (xy + wz)) * s[0],
        (2.0 * (xz - wy)) * s[0],
        0.0,
        (2.0 * (xy - wz)) * s[1],
        (1.0 - 2.0 * (xx + zz)) * s[1],
        (2.0 * (yz + wx)) * s[1],
        0.0,
        (2.0 * (xz + wy)) * s[2],
        (2.0 * (yz - wx)) * s[2],
        (1.0 - 2.0 * (xx + yy)) * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ]
}

#[inline]
fn mat4_transform_point(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

/// Determinant of the upper-3x3 submatrix of a column-major 4x4 matrix.
#[inline]
fn mat4_det3(m: &[f32; 16]) -> f32 {
    let (a, b, c) = (m[0], m[4], m[8]);
    let (d, e, f) = (m[1], m[5], m[9]);
    let (g, h, i) = (m[2], m[6], m[10]);
    a * (e * i - f * h) + b * (f * g - d * i) + c * (d * h - e * g)
}

/// Column-major upper-3x3 cofactor matrix (`det(M) * (M^-1)^T`) for transforming normals.
/// When `det(M) < 0` (mirrored node), negates the cofactor so outward normals stay outward.
fn mat3_cofactor(m: &[f32; 16]) -> [f32; 9] {
    let (a, b, c) = (m[0], m[4], m[8]);
    let (d, e, f) = (m[1], m[5], m[9]);
    let (g, h, i) = (m[2], m[6], m[10]);
    let sign = if a * (e * i - f * h) + b * (f * g - d * i) + c * (d * h - e * g) < 0.0 {
        -1.0
    } else {
        1.0
    };
    // Stored column-major: col 0 = [C00, C10, C20], col 1 = [C01, C11, C21], col 2 = [C02, C12, C22]
    [
        (e * i - f * h) * sign,
        (c * h - b * i) * sign,
        (b * f - c * e) * sign,
        (f * g - d * i) * sign,
        (a * i - c * g) * sign,
        (c * d - a * f) * sign,
        (d * h - e * g) * sign,
        (b * g - a * h) * sign,
        (a * e - b * d) * sign,
    ]
}

#[inline]
fn mat3_transform_vec(m: &[f32; 9], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[3] * v[1] + m[6] * v[2],
        m[1] * v[0] + m[4] * v[1] + m[7] * v[2],
        m[2] * v[0] + m[5] * v[1] + m[8] * v[2],
    ]
}

// ============================================================================
// 1. Minimal no_std recursive-descent JSON parser
// ============================================================================

/// Minimal JSON value tree for glTF 2.0 metadata.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    pub fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            JsonVal::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonVal::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        self.as_f64().map(|n| n as f32)
    }

    pub fn as_usize(&self) -> Option<usize> {
        match self {
            JsonVal::Num(n) if *n >= 0.0 => Some(*n as usize),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self {
            JsonVal::Num(n) if *n >= 0.0 => Some(*n as u32),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    const MAX_DEPTH: usize = 64;

    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, expected: u8) -> Result<(), GlbError> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(GlbError::InvalidJson)
        }
    }

    fn parse_value(&mut self) -> Result<JsonVal, GlbError> {
        self.skip_ws();
        let b = self.peek().ok_or(GlbError::InvalidJson)?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.parse_literal(b"true", JsonVal::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonVal::Bool(false)),
            b'n' => self.parse_literal(b"null", JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(GlbError::InvalidJson),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, GlbError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(GlbError::InvalidJson)
        }
    }

    fn parse_number(&mut self) -> Result<JsonVal, GlbError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(GlbError::InvalidJson);
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(GlbError::InvalidJson);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(GlbError::InvalidJson);
            }
        }
        let s = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| GlbError::InvalidJson)?;
        let n = s.parse::<f64>().map_err(|_| GlbError::InvalidJson)?;
        Ok(JsonVal::Num(n))
    }

    fn parse_hex4(&mut self) -> Result<u16, GlbError> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or(GlbError::InvalidJson)?;
        self.pos += 4;
        let mut v: u16 = 0;
        for &b in slice {
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err(GlbError::InvalidJson),
            };
            v = (v << 4) | d;
        }
        Ok(v)
    }

    fn parse_string(&mut self) -> Result<String, GlbError> {
        self.eat(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos).ok_or(GlbError::InvalidJson)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if let Some(ch) = char::from_u32(code as u32) {
                                out.push(ch);
                            } else {
                                out.push('\u{FFFD}');
                            }
                        }
                        _ => return Err(GlbError::InvalidJson),
                    }
                }
                0..=0x1F => return Err(GlbError::InvalidJson),
                _ => {
                    // Decode UTF-8 sequence starting at `self.pos - 1`.
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && self.bytes[self.pos] != b'"'
                        && self.bytes[self.pos] != b'\\'
                        && self.bytes[self.pos] >= 0x20
                    {
                        self.pos += 1;
                    }
                    let chunk = core::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| GlbError::InvalidJson)?;
                    out.push_str(chunk);
                }
            }
        }
        Err(GlbError::InvalidJson)
    }

    fn parse_array(&mut self) -> Result<JsonVal, GlbError> {
        if self.depth >= Self::MAX_DEPTH {
            return Err(GlbError::InvalidJson);
        }
        self.depth += 1;
        self.eat(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(GlbError::InvalidJson),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, GlbError> {
        if self.depth >= Self::MAX_DEPTH {
            return Err(GlbError::InvalidJson);
        }
        self.depth += 1;
        self.eat(b'{')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonVal::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.eat(b':')?;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Obj(entries));
                }
                _ => return Err(GlbError::InvalidJson),
            }
        }
    }
}

/// Parses a JSON string into a [`JsonVal`] tree.
pub fn parse_json(src: &str) -> Result<JsonVal, GlbError> {
    let mut p = JsonParser::new(src);
    let v = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        // GLB JSON chunks are padded with trailing spaces (0x20) which skip_ws handles,
        // or occasionally NUL bytes; tolerate trailing NUL padding.
        if p.bytes[p.pos..].iter().any(|&b| b != 0 && b != b' ') {
            return Err(GlbError::InvalidJson);
        }
    }
    Ok(v)
}

// ============================================================================
// 2. Binary GLB container & glTF 2.0 accessor / mesh / skin / material reader
// ============================================================================

#[inline]
fn rd_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn rd_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

#[inline]
fn rd_i16_le(data: &[u8], off: usize) -> Option<i16> {
    let b = data.get(off..off + 2)?;
    Some(i16::from_le_bytes([b[0], b[1]]))
}

#[inline]
fn rd_f32_le(data: &[u8], off: usize) -> Option<f32> {
    let b = data.get(off..off + 4)?;
    Some(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

struct GlbChunks<'a> {
    json: &'a [u8],
    bin: Option<&'a [u8]>,
}

fn parse_glb_chunks(data: &[u8]) -> Result<GlbChunks<'_>, GlbError> {
    if data.len() < 12 {
        return Err(GlbError::TooShort);
    }
    let magic = rd_u32_le(data, 0).ok_or(GlbError::TooShort)?;
    if magic != GLB_MAGIC {
        return Err(GlbError::BadMagic);
    }
    let version = rd_u32_le(data, 4).ok_or(GlbError::TooShort)?;
    if version != 2 {
        return Err(GlbError::UnsupportedVersion);
    }
    let total_len = rd_u32_le(data, 8).ok_or(GlbError::TooShort)? as usize;
    if total_len < 12 || total_len > data.len() {
        return Err(GlbError::TooShort);
    }

    let mut pos = 12usize;
    let mut json: Option<&[u8]> = None;
    let mut bin: Option<&[u8]> = None;

    while pos + 8 <= total_len {
        let chunk_len = rd_u32_le(data, pos).ok_or(GlbError::TooShort)? as usize;
        let chunk_type = rd_u32_le(data, pos + 4).ok_or(GlbError::TooShort)?;
        pos += 8;
        let end = pos.checked_add(chunk_len).ok_or(GlbError::TooShort)?;
        if end > total_len {
            return Err(GlbError::TooShort);
        }
        let slice = &data[pos..end];
        match chunk_type {
            GLB_CHUNK_JSON if json.is_none() => json = Some(slice),
            GLB_CHUNK_BIN if bin.is_none() => bin = Some(slice),
            _ => {}
        }
        pos = end;
    }

    Ok(GlbChunks {
        json: json.ok_or(GlbError::MissingJsonChunk)?,
        bin,
    })
}

struct AccessorView<'a> {
    data: &'a [u8],
    count: usize,
    stride: usize,
    component_type: u32,
    num_components: usize,
    normalized: bool,
}

fn component_size(comp_type: u32) -> Option<usize> {
    match comp_type {
        COMP_BYTE | COMP_UBYTE => Some(1),
        COMP_SHORT | COMP_USHORT => Some(2),
        COMP_UINT | COMP_FLOAT => Some(4),
        _ => None,
    }
}

fn type_components(ty: &str) -> Option<usize> {
    match ty {
        "SCALAR" => Some(1),
        "VEC2" => Some(2),
        "VEC3" => Some(3),
        "VEC4" => Some(4),
        "MAT2" => Some(4),
        "MAT3" => Some(9),
        "MAT4" => Some(16),
        _ => None,
    }
}

fn resolve_accessor<'a>(
    root: &JsonVal,
    bin: Option<&'a [u8]>,
    acc_idx: usize,
) -> Result<AccessorView<'a>, GlbError> {
    let bin = bin.ok_or(GlbError::MissingBinChunk)?;
    let accessors = root
        .get("accessors")
        .and_then(JsonVal::as_arr)
        .ok_or(GlbError::InvalidAccessor)?;
    let acc = accessors.get(acc_idx).ok_or(GlbError::InvalidAccessor)?;

    let bv_idx = acc
        .get("bufferView")
        .and_then(JsonVal::as_usize)
        .ok_or(GlbError::InvalidAccessor)?;
    let count = acc
        .get("count")
        .and_then(JsonVal::as_usize)
        .ok_or(GlbError::InvalidAccessor)?;
    let component_type = acc
        .get("componentType")
        .and_then(JsonVal::as_u32)
        .ok_or(GlbError::InvalidAccessor)?;
    let ty = acc
        .get("type")
        .and_then(JsonVal::as_str)
        .ok_or(GlbError::InvalidAccessor)?;
    let acc_off = acc.get("byteOffset").and_then(JsonVal::as_usize).unwrap_or(0);
    let normalized = matches!(acc.get("normalized"), Some(JsonVal::Bool(true)));

    let num_components = type_components(ty).ok_or(GlbError::InvalidAccessor)?;
    let comp_sz = component_size(component_type).ok_or(GlbError::InvalidAccessor)?;
    let elem_sz = num_components
        .checked_mul(comp_sz)
        .ok_or(GlbError::InvalidAccessor)?;

    let bvs = root
        .get("bufferViews")
        .and_then(JsonVal::as_arr)
        .ok_or(GlbError::InvalidAccessor)?;
    let bv = bvs.get(bv_idx).ok_or(GlbError::InvalidAccessor)?;
    let bv_off = bv.get("byteOffset").and_then(JsonVal::as_usize).unwrap_or(0);
    let bv_len = bv
        .get("byteLength")
        .and_then(JsonVal::as_usize)
        .ok_or(GlbError::InvalidAccessor)?;
    let stride = bv
        .get("byteStride")
        .and_then(JsonVal::as_usize)
        .filter(|&s| s > 0)
        .unwrap_or(elem_sz);

    if stride < elem_sz {
        return Err(GlbError::InvalidAccessor);
    }

    let start = bv_off
        .checked_add(acc_off)
        .ok_or(GlbError::InvalidAccessor)?;
    let bv_end = bv_off.checked_add(bv_len).ok_or(GlbError::InvalidAccessor)?;
    if bv_end > bin.len() || start > bv_end {
        return Err(GlbError::InvalidAccessor);
    }
    if count > 0 {
        let needed = (count - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(elem_sz))
            .ok_or(GlbError::InvalidAccessor)?;
        if start.checked_add(needed).ok_or(GlbError::InvalidAccessor)? > bv_end {
            return Err(GlbError::InvalidAccessor);
        }
    }

    Ok(AccessorView {
        data: &bin[start..bv_end],
        count,
        stride,
        component_type,
        num_components,
        normalized,
    })
}

impl AccessorView<'_> {
    fn read_f32(&self, elem: usize, comp: usize) -> Option<f32> {
        let comp_sz = component_size(self.component_type)?;
        let off = elem * self.stride + comp * comp_sz;
        match self.component_type {
            COMP_FLOAT => rd_f32_le(self.data, off),
            COMP_UBYTE => {
                let v = *self.data.get(off)? as f32;
                Some(if self.normalized { v / 255.0 } else { v })
            }
            COMP_USHORT => {
                let v = rd_u16_le(self.data, off)? as f32;
                Some(if self.normalized { v / 65535.0 } else { v })
            }
            COMP_BYTE => {
                let v = *self.data.get(off)? as i8 as f32;
                Some(if self.normalized {
                    clamp_f32(v / 127.0, -1.0, 1.0)
                } else {
                    v
                })
            }
            COMP_SHORT => {
                let v = rd_i16_le(self.data, off)? as f32;
                Some(if self.normalized {
                    clamp_f32(v / 32767.0, -1.0, 1.0)
                } else {
                    v
                })
            }
            COMP_UINT => rd_u32_le(self.data, off).map(|v| v as f32),
            _ => None,
        }
    }

    fn read_u32(&self, elem: usize, comp: usize) -> Option<u32> {
        let comp_sz = component_size(self.component_type)?;
        let off = elem * self.stride + comp * comp_sz;
        match self.component_type {
            COMP_UBYTE => self.data.get(off).map(|&v| v as u32),
            COMP_USHORT => rd_u16_le(self.data, off).map(|v| v as u32),
            COMP_UINT => rd_u32_le(self.data, off),
            _ => None,
        }
    }

    fn read_u8_color(&self, elem: usize, comp: usize) -> Option<u8> {
        let comp_sz = component_size(self.component_type)?;
        let off = elem * self.stride + comp * comp_sz;
        match self.component_type {
            COMP_UBYTE => self.data.get(off).copied(),
            COMP_USHORT => rd_u16_le(self.data, off).map(|v| (v >> 8) as u8),
            COMP_FLOAT => {
                let f = rd_f32_le(self.data, off)?;
                Some((clamp_f32(f, 0.0, 1.0) * 255.0 + 0.5) as u8)
            }
            _ => None,
        }
    }
}

fn read_f32_array<const N: usize>(val: Option<&JsonVal>, default: [f32; N]) -> [f32; N] {
    let Some(arr) = val.and_then(JsonVal::as_arr) else {
        return default;
    };
    if arr.len() < N {
        return default;
    }
    let mut out = default;
    for i in 0..N {
        if let Some(f) = arr[i].as_f32() {
            out[i] = f;
        }
    }
    out
}

fn node_local_matrix(node: &JsonVal) -> [f32; 16] {
    if let Some(mat_arr) = node.get("matrix").and_then(JsonVal::as_arr) {
        if mat_arr.len() == 16 {
            let mut m = mat4_identity();
            for i in 0..16 {
                m[i] = mat_arr[i].as_f32().unwrap_or(m[i]);
            }
            return m;
        }
        return mat4_identity();
    }
    let t = read_f32_array(node.get("translation"), [0.0, 0.0, 0.0]);
    let r = read_f32_array(node.get("rotation"), [0.0, 0.0, 0.0, 1.0]);
    let s = read_f32_array(node.get("scale"), [1.0, 1.0, 1.0]);
    mat4_from_trs(t, r, s)
}

fn collect_scene_mesh_instances(
    root: &JsonVal,
    nodes: &[JsonVal],
    mesh_count: usize,
) -> Vec<(usize, [f32; 16])> {
    let locals: Vec<[f32; 16]> = nodes.iter().map(node_local_matrix).collect();
    let mut instances = Vec::new();

    // Prefer traversing the active scene's node hierarchy when `scenes` is present.
    let active_roots: Option<&[JsonVal]> = root
        .get("scenes")
        .and_then(JsonVal::as_arr)
        .and_then(|scenes| {
            let scene_idx = root.get("scene").and_then(JsonVal::as_usize).unwrap_or(0);
            scenes.get(scene_idx).or_else(|| scenes.first())
        })
        .and_then(|scene| scene.get("nodes"))
        .and_then(JsonVal::as_arr);

    if let Some(roots) = active_roots {
        let mut stack: Vec<(usize, [f32; 16], usize)> = Vec::new();
        for r in roots.iter().rev() {
            if let Some(ni) = r.as_usize() {
                if ni < nodes.len() {
                    stack.push((ni, mat4_identity(), 0));
                }
            }
        }
        while let Some((ni, parent_world, depth)) = stack.pop() {
            if depth > nodes.len() {
                continue;
            }
            let world = mat4_mul(parent_world, locals[ni]);
            let node = &nodes[ni];
            if let Some(mi) = node.get("mesh").and_then(JsonVal::as_usize) {
                if mi < mesh_count {
                    // Per glTF 2.0 spec, skinned mesh node transforms are ignored.
                    let xform = if node.get("skin").is_some() {
                        mat4_identity()
                    } else {
                        world
                    };
                    instances.push((mi, xform));
                }
            }
            if let Some(children) = node.get("children").and_then(JsonVal::as_arr) {
                for ch in children.iter().rev() {
                    if let Some(ci) = ch.as_usize() {
                        if ci < nodes.len() {
                            stack.push((ci, world, depth + 1));
                        }
                    }
                }
            }
        }
        if !instances.is_empty() {
            return instances;
        }
    }

    // Fallback: compute parent chains across all nodes.
    let n = nodes.len();
    let mut parents: Vec<Option<usize>> = vec![None; n];
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(children) = node.get("children").and_then(JsonVal::as_arr) {
            for ch in children {
                if let Some(ci) = ch.as_usize() {
                    if ci < n {
                        parents[ci] = Some(idx);
                    }
                }
            }
        }
    }
    for (ni, node) in nodes.iter().enumerate() {
        if let Some(mi) = node.get("mesh").and_then(JsonVal::as_usize) {
            if mi < mesh_count {
                let xform = if node.get("skin").is_some() {
                    mat4_identity()
                } else {
                    let mut chain = Vec::new();
                    let mut cur = Some(ni);
                    let mut guard = 0usize;
                    while let Some(c) = cur {
                        chain.push(c);
                        cur = parents[c];
                        guard += 1;
                        if guard > n {
                            break;
                        }
                    }
                    let mut world = mat4_identity();
                    for &idx in chain.iter().rev() {
                        world = mat4_mul(world, locals[idx]);
                    }
                    world
                };
                instances.push((mi, xform));
            }
        }
    }
    instances
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in input.as_bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn extract_embedded_image(
    root: &JsonVal,
    bin: Option<&[u8]>,
    tex_info: Option<&JsonVal>,
) -> Option<EmbeddedImage> {
    let tex_idx = tex_info?.get("index")?.as_usize()?;
    let textures = root.get("textures")?.as_arr()?;
    let img_idx = textures.get(tex_idx)?.get("source")?.as_usize()?;
    let images = root.get("images")?.as_arr()?;
    let img = images.get(img_idx)?;

    if let Some(bv_idx) = img.get("bufferView").and_then(JsonVal::as_usize) {
        let bin = bin?;
        let bvs = root.get("bufferViews")?.as_arr()?;
        let bv = bvs.get(bv_idx)?;
        let off = bv.get("byteOffset").and_then(JsonVal::as_usize).unwrap_or(0);
        let len = bv.get("byteLength")?.as_usize()?;
        let end = off.checked_add(len)?;
        let slice = bin.get(off..end)?;
        let mime_type = img
            .get("mimeType")
            .and_then(JsonVal::as_str)
            .unwrap_or("application/octet-stream")
            .to_string();
        return Some(EmbeddedImage {
            mime_type,
            bytes: slice.to_vec(),
        });
    }

    // Fallback: embedded data URI ("data:image/png;base64,..." or "data:image/jpeg;base64,...")
    let uri = img.get("uri").and_then(JsonVal::as_str)?;
    let rest = uri.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(',')?;
    if !header.ends_with(";base64") {
        return None;
    }
    let mime_type = header
        .strip_suffix(";base64")
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = decode_base64(payload)?;
    Some(EmbeddedImage { mime_type, bytes })
}

fn extract_materials(root: &JsonVal, bin: Option<&[u8]>) -> Vec<GlbMaterial> {
    let Some(mats) = root.get("materials").and_then(JsonVal::as_arr) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(mats.len());
    for mat in mats {
        let name = mat
            .get("name")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_string();
        let pbr = mat.get("pbrMetallicRoughness");
        let spec_gloss = mat
            .get("extensions")
            .and_then(|e| e.get("KHR_materials_pbrSpecularGlossiness"));
        let base_color_factor = if pbr.and_then(|p| p.get("baseColorFactor")).is_some() {
            read_f32_array(
                pbr.and_then(|p| p.get("baseColorFactor")),
                [1.0, 1.0, 1.0, 1.0],
            )
        } else {
            read_f32_array(
                spec_gloss.and_then(|sg| sg.get("diffuseFactor")),
                [1.0, 1.0, 1.0, 1.0],
            )
        };
        let metallic_factor = pbr
            .and_then(|p| p.get("metallicFactor"))
            .and_then(JsonVal::as_f32)
            .unwrap_or(1.0);
        let roughness_factor = pbr
            .and_then(|p| p.get("roughnessFactor"))
            .and_then(JsonVal::as_f32)
            .unwrap_or(1.0);

        let base_color_image = extract_embedded_image(
            root,
            bin,
            pbr.and_then(|p| p.get("baseColorTexture")),
        )
        .or_else(|| {
            extract_embedded_image(
                root,
                bin,
                spec_gloss.and_then(|sg| sg.get("diffuseTexture")),
            )
        });
        let normal_image = extract_embedded_image(root, bin, mat.get("normalTexture"));
        let metallic_roughness_image = extract_embedded_image(
            root,
            bin,
            pbr.and_then(|p| p.get("metallicRoughnessTexture")),
        );

        let alpha_mode = match mat.get("alphaMode").and_then(JsonVal::as_str) {
            Some("MASK") => AlphaMode::Mask,
            Some("BLEND") => AlphaMode::Blend,
            _ => AlphaMode::Opaque,
        };
        let alpha_cutoff = mat
            .get("alphaCutoff")
            .and_then(JsonVal::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);

        out.push(GlbMaterial {
            name,
            base_color_factor,
            metallic_factor,
            roughness_factor,
            alpha_mode,
            alpha_cutoff,
            base_color_image,
            normal_image,
            metallic_roughness_image,
        });
    }
    out
}

fn extract_skin0(
    root: &JsonVal,
    bin: Option<&[u8]>,
) -> Result<(Vec<String>, Vec<[f32; 16]>), GlbError> {
    let Some(skins) = root.get("skins").and_then(JsonVal::as_arr) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let Some(skin) = skins.first() else {
        return Ok((Vec::new(), Vec::new()));
    };
    let nodes = root
        .get("nodes")
        .and_then(JsonVal::as_arr)
        .unwrap_or(&[]);

    let mut joint_names = Vec::new();
    if let Some(joints) = skin.get("joints").and_then(JsonVal::as_arr) {
        joint_names.reserve(joints.len());
        for (ji, jv) in joints.iter().enumerate() {
            let name = jv
                .as_usize()
                .and_then(|ni| nodes.get(ni))
                .and_then(|n| n.get("name"))
                .and_then(JsonVal::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("joint_{ji}"));
            joint_names.push(name);
        }
    }

    let mut ibms = Vec::new();
    if let Some(ibm_idx) = skin.get("inverseBindMatrices").and_then(JsonVal::as_usize) {
        let acc = resolve_accessor(root, bin, ibm_idx)?;
        if acc.num_components != 16 {
            return Err(GlbError::InvalidAccessor);
        }
        ibms.reserve(acc.count);
        for i in 0..acc.count {
            let mut m = mat4_identity();
            for c in 0..16 {
                m[c] = acc.read_f32(i, c).ok_or(GlbError::InvalidAccessor)?;
            }
            ibms.push(m);
        }
    }

    Ok((joint_names, ibms))
}

/// Computes smooth area-weighted vertex normals for a triangle mesh.
fn compute_smooth_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut accum = vec![[0.0f32; 3]; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let e1 = sub3(positions[i1], positions[i0]);
        let e2 = sub3(positions[i2], positions[i0]);
        let face_n = cross3(e1, e2); // magnitude == 2 * triangle area
        for &idx in &[i0, i1, i2] {
            accum[idx][0] += face_n[0];
            accum[idx][1] += face_n[1];
            accum[idx][2] += face_n[2];
        }
    }
    accum
        .into_iter()
        .map(|n| normalize3(n, [0.0, 0.0, 1.0]))
        .collect()
}

/// Computes per-vertex tangents + handedness (`[tx, ty, tz, w]`) from positions, normals, and UVs.
/// Falls back to an orthonormal basis perpendicular to the normal when UVs are degenerate.
fn compute_tangents(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
) -> Vec<[f32; 4]> {
    let n = positions.len();
    let mut tan1 = vec![[0.0f32; 3]; n];
    let mut tan2 = vec![[0.0f32; 3]; n];

    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= n || i1 >= n || i2 >= n {
            continue;
        }
        let e1 = sub3(positions[i1], positions[i0]);
        let e2 = sub3(positions[i2], positions[i0]);
        let du1 = uvs[i1][0] - uvs[i0][0];
        let dv1 = uvs[i1][1] - uvs[i0][1];
        let du2 = uvs[i2][0] - uvs[i0][0];
        let dv2 = uvs[i2][1] - uvs[i0][1];

        let det = du1 * dv2 - du2 * dv1;
        if abs_f32(det) < 1e-12 {
            continue;
        }
        let inv_det = 1.0 / det;
        let sdir = [
            (dv2 * e1[0] - dv1 * e2[0]) * inv_det,
            (dv2 * e1[1] - dv1 * e2[1]) * inv_det,
            (dv2 * e1[2] - dv1 * e2[2]) * inv_det,
        ];
        let tdir = [
            (du1 * e2[0] - du2 * e1[0]) * inv_det,
            (du1 * e2[1] - du2 * e1[1]) * inv_det,
            (du1 * e2[2] - du2 * e1[2]) * inv_det,
        ];
        for &idx in &[i0, i1, i2] {
            tan1[idx][0] += sdir[0];
            tan1[idx][1] += sdir[1];
            tan1[idx][2] += sdir[2];
            tan2[idx][0] += tdir[0];
            tan2[idx][1] += tdir[1];
            tan2[idx][2] += tdir[2];
        }
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let nrm = normals[i];
        let t = tan1[i];
        // Gram-Schmidt orthogonalize: t' = normalize(t - n * dot(n, t))
        let ndt = dot3(nrm, t);
        let ortho = [t[0] - nrm[0] * ndt, t[1] - nrm[1] * ndt, t[2] - nrm[2] * ndt];
        let len_sq = dot3(ortho, ortho);
        if len_sq > 1e-12 {
            let inv = 1.0 / sqrt_f32(len_sq);
            let tx = [ortho[0] * inv, ortho[1] * inv, ortho[2] * inv];
            let w = if dot3(cross3(nrm, t), tan2[i]) < 0.0 {
                -1.0
            } else {
                1.0
            };
            out.push([tx[0], tx[1], tx[2], w]);
        } else {
            // Degenerate / missing UVs: build a deterministic orthonormal tangent.
            let ref_axis = if abs_f32(nrm[2]) < 0.9 {
                [0.0, 0.0, 1.0]
            } else {
                [1.0, 0.0, 0.0]
            };
            let tx = normalize3(cross3(ref_axis, nrm), [1.0, 0.0, 0.0]);
            out.push([tx[0], tx[1], tx[2], 1.0]);
        }
    }
    out
}

impl GlbAsset {
    /// Parses a binary `.glb` buffer using GTA VI Z-up coordinates (`CoordSystem::GtaZUp`).
    pub fn from_bytes(data: &[u8]) -> Result<Self, GlbError> {
        Self::from_bytes_with_coords(data, CoordSystem::GtaZUp)
    }

    /// Parses a binary `.glb` buffer with an explicit target coordinate system.
    pub fn from_bytes_with_coords(data: &[u8], coord_system: CoordSystem) -> Result<Self, GlbError> {
        let chunks = parse_glb_chunks(data)?;
        let json_str = core::str::from_utf8(chunks.json).map_err(|_| GlbError::InvalidJson)?;
        let root = parse_json(json_str)?;

        let meshes = root
            .get("meshes")
            .and_then(JsonVal::as_arr)
            .ok_or(GlbError::EmptyMesh)?;
        if meshes.is_empty() {
            return Err(GlbError::EmptyMesh);
        }

        let nodes = root.get("nodes").and_then(JsonVal::as_arr).unwrap_or(&[]);
        let mut instances = collect_scene_mesh_instances(&root, nodes, meshes.len());
        if instances.is_empty() {
            for mi in 0..meshes.len() {
                instances.push((mi, mat4_identity()));
            }
        }

        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut tangents = Vec::new();
        let mut uvs = Vec::new();
        let mut colors = Vec::new();
        let mut joints = Vec::new();
        let mut weights = Vec::new();
        let mut indices = Vec::new();
        let mut triangle_materials = Vec::new();

        let mut any_missing_normals = false;
        let mut any_missing_tangents = false;

        for (mesh_idx, world) in instances {
            let Some(prims) = meshes[mesh_idx]
                .get("primitives")
                .and_then(JsonVal::as_arr)
            else {
                continue;
            };
            let nrm_mat = mat3_cofactor(&world);
            let flip_winding = mat4_det3(&world) < 0.0;

            for prim in prims {
                // Default primitive mode is 4 (TRIANGLES); also support 5 (TRIANGLE_STRIP) and 6 (TRIANGLE_FAN).
                let mode = prim.get("mode").and_then(JsonVal::as_u32).unwrap_or(4);
                if mode != 4 && mode != 5 && mode != 6 {
                    continue;
                }
                let Some(attrs) = prim.get("attributes") else {
                    continue;
                };
                let Some(pos_acc_idx) = attrs.get("POSITION").and_then(JsonVal::as_usize) else {
                    continue;
                };
                let pos_acc = resolve_accessor(&root, chunks.bin, pos_acc_idx)?;
                if pos_acc.num_components != 3 || pos_acc.count == 0 {
                    return Err(GlbError::InvalidAccessor);
                }

                let base_vertex = positions.len() as u32;
                let vcount = pos_acc.count;

                // Positions
                positions.reserve(vcount);
                for i in 0..vcount {
                    let p = [
                        pos_acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                        pos_acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                        pos_acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                    ];
                    let wp = mat4_transform_point(&world, p);
                    positions.push(convert_vec3(wp, coord_system));
                }

                // Normals
                if let Some(nrm_idx) = attrs.get("NORMAL").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, nrm_idx)?;
                    if acc.num_components != 3 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    normals.reserve(vcount);
                    for i in 0..vcount {
                        let n = [
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                        ];
                        let wn = normalize3(mat3_transform_vec(&nrm_mat, n), [0.0, 1.0, 0.0]);
                        normals.push(convert_vec3(wn, coord_system));
                    }
                } else {
                    any_missing_normals = true;
                    normals.resize(normals.len() + vcount, [0.0, 0.0, 1.0]);
                }

                // Tangents
                if let Some(tan_idx) = attrs.get("TANGENT").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, tan_idx)?;
                    if acc.num_components != 4 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    tangents.reserve(vcount);
                    for i in 0..vcount {
                        let t = [
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                        ];
                        let w = acc.read_f32(i, 3).ok_or(GlbError::InvalidAccessor)?;
                        let wt = normalize3(mat3_transform_vec(&nrm_mat, t), [1.0, 0.0, 0.0]);
                        let ct = convert_vec3(wt, coord_system);
                        tangents.push([ct[0], ct[1], ct[2], if w < 0.0 { -1.0 } else { 1.0 }]);
                    }
                } else {
                    any_missing_tangents = true;
                    tangents.resize(tangents.len() + vcount, [1.0, 0.0, 0.0, 1.0]);
                }

                // UVs (TEXCOORD_0)
                if let Some(uv_idx) = attrs.get("TEXCOORD_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, uv_idx)?;
                    if acc.num_components != 2 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    uvs.reserve(vcount);
                    for i in 0..vcount {
                        uvs.push([
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                        ]);
                    }
                } else {
                    uvs.resize(uvs.len() + vcount, [0.0, 0.0]);
                }

                // Vertex colors (COLOR_0)
                if let Some(col_idx) = attrs.get("COLOR_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, col_idx)?;
                    if (acc.num_components != 3 && acc.num_components != 4) || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    colors.reserve(vcount);
                    for i in 0..vcount {
                        let r = acc.read_u8_color(i, 0).ok_or(GlbError::InvalidAccessor)?;
                        let g = acc.read_u8_color(i, 1).ok_or(GlbError::InvalidAccessor)?;
                        let b = acc.read_u8_color(i, 2).ok_or(GlbError::InvalidAccessor)?;
                        let a = if acc.num_components == 4 {
                            acc.read_u8_color(i, 3).ok_or(GlbError::InvalidAccessor)?
                        } else {
                            255
                        };
                        colors.push([r, g, b, a]);
                    }
                } else {
                    colors.resize(colors.len() + vcount, [255, 255, 255, 255]);
                }

                // Joints (JOINTS_0)
                if let Some(j_idx) = attrs.get("JOINTS_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, j_idx)?;
                    if acc.num_components != 4 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    joints.reserve(vcount);
                    for i in 0..vcount {
                        joints.push([
                            acc.read_u32(i, 0).ok_or(GlbError::InvalidAccessor)? as u16,
                            acc.read_u32(i, 1).ok_or(GlbError::InvalidAccessor)? as u16,
                            acc.read_u32(i, 2).ok_or(GlbError::InvalidAccessor)? as u16,
                            acc.read_u32(i, 3).ok_or(GlbError::InvalidAccessor)? as u16,
                        ]);
                    }
                } else {
                    joints.resize(joints.len() + vcount, [0, 0, 0, 0]);
                }

                // Weights (WEIGHTS_0)
                if let Some(w_idx) = attrs.get("WEIGHTS_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, w_idx)?;
                    if acc.num_components != 4 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    weights.reserve(vcount);
                    for i in 0..vcount {
                        let mut w = [
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 3).ok_or(GlbError::InvalidAccessor)?,
                        ];
                        for c in &mut w {
                            if *c < 0.0 || !c.is_finite() {
                                *c = 0.0;
                            }
                        }
                        let sum = w[0] + w[1] + w[2] + w[3];
                        if sum > 1e-6 {
                            let inv = 1.0 / sum;
                            w = [w[0] * inv, w[1] * inv, w[2] * inv, w[3] * inv];
                        } else {
                            w = [0.0, 0.0, 0.0, 0.0];
                        }
                        weights.push(w);
                    }
                } else {
                    weights.resize(weights.len() + vcount, [0.0, 0.0, 0.0, 0.0]);
                }

                // Indices + per-triangle material index
                let mat_idx: u16 = prim
                    .get("material")
                    .and_then(JsonVal::as_usize)
                    .and_then(|m| u16::try_from(m).ok())
                    .unwrap_or(u16::MAX);
                let mut raw_indices = Vec::new();
                if let Some(idx_acc_idx) = prim.get("indices").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, idx_acc_idx)?;
                    if acc.num_components != 1 {
                        return Err(GlbError::InvalidAccessor);
                    }
                    raw_indices.reserve(acc.count);
                    for i in 0..acc.count {
                        let raw = acc.read_u32(i, 0).ok_or(GlbError::InvalidAccessor)?;
                        if raw as usize >= vcount {
                            return Err(GlbError::InvalidAccessor);
                        }
                        raw_indices.push(base_vertex + raw);
                    }
                } else {
                    raw_indices.reserve(vcount);
                    for i in 0..vcount as u32 {
                        raw_indices.push(base_vertex + i);
                    }
                }

                let idx_start = indices.len();
                let mut push_tri = |a: u32, b: u32, c: u32| {
                    if flip_winding {
                        indices.push(a);
                        indices.push(c);
                        indices.push(b);
                    } else {
                        indices.push(a);
                        indices.push(b);
                        indices.push(c);
                    }
                };
                match mode {
                    4 => {
                        for tri in raw_indices.chunks_exact(3) {
                            push_tri(tri[0], tri[1], tri[2]);
                        }
                    }
                    5 => {
                        // TRIANGLE_STRIP
                        if raw_indices.len() >= 3 {
                            for k in 0..(raw_indices.len() - 2) {
                                if (k & 1) == 0 {
                                    push_tri(raw_indices[k], raw_indices[k + 1], raw_indices[k + 2]);
                                } else {
                                    push_tri(raw_indices[k + 1], raw_indices[k], raw_indices[k + 2]);
                                }
                            }
                        }
                    }
                    6 => {
                        // TRIANGLE_FAN
                        if raw_indices.len() >= 3 {
                            let root_v = raw_indices[0];
                            for k in 1..(raw_indices.len() - 1) {
                                push_tri(root_v, raw_indices[k], raw_indices[k + 1]);
                            }
                        }
                    }
                    _ => {}
                }
                let tri_count = (indices.len() - idx_start) / 3;
                triangle_materials.resize(triangle_materials.len() + tri_count, mat_idx);
            }
        }

        if positions.is_empty() || indices.len() < 3 {
            return Err(GlbError::EmptyMesh);
        }

        if any_missing_normals {
            normals = compute_smooth_normals(&positions, &indices);
        }
        if any_missing_tangents {
            tangents = compute_tangents(&positions, &normals, &uvs, &indices);
        }

        let (joint_names, inverse_bind_matrices) = extract_skin0(&root, chunks.bin)?;
        let materials = extract_materials(&root, chunks.bin);

        Ok(Self {
            positions,
            normals,
            tangents,
            uvs,
            colors,
            joints,
            weights,
            indices,
            triangle_materials,
            joint_names,
            inverse_bind_matrices,
            materials,
            coord_system,
        })
    }

    /// Returns `true` if the mesh already has at least one vertex with non-zero skin weights.
    pub fn has_skin_weights(&self) -> bool {
        self.weights
            .iter()
            .any(|w| (w[0] + w[1] + w[2] + w[3]) > 1e-4)
    }

    /// Auto-skins an unrigged `.glb` mesh (when `joints`/`weights` are absent or all zero)
    /// by normalizing vertex positions against the bounding box and assigning smooth blended
    /// humanoid weights across 15 canonical GTA VI body bones (`SKEL_Pelvis`, `SKEL_Spine0`,
    /// `SKEL_Spine2`, `SKEL_Spine3`, `SKEL_Head`, `SKEL_L/R_UpperArm`, `SKEL_L/R_Forearm`,
    /// `SKEL_L/R_Thigh`, `SKEL_L/R_Calf`, `SKEL_L/R_Foot`).
    pub fn auto_skin_humanoid(&mut self) {
        if self.has_skin_weights() || self.positions.is_empty() {
            return;
        }

        const AUTO_BONE_NAMES: [&str; 15] = [
            "SKEL_Pelvis",     // 0
            "SKEL_Spine0",     // 1
            "SKEL_Spine2",     // 2
            "SKEL_Spine3",     // 3
            "SKEL_Head",       // 4
            "SKEL_L_UpperArm", // 5
            "SKEL_L_Forearm",  // 6
            "SKEL_R_UpperArm", // 7
            "SKEL_R_Forearm",  // 8
            "SKEL_L_Thigh",    // 9
            "SKEL_L_Calf",     // 10
            "SKEL_L_Foot",     // 11
            "SKEL_R_Thigh",    // 12
            "SKEL_R_Calf",     // 13
            "SKEL_R_Foot",     // 14
        ];

        self.joint_names = AUTO_BONE_NAMES.iter().map(|s| (*s).to_string()).collect();
        self.inverse_bind_matrices = vec![mat4_identity(); AUTO_BONE_NAMES.len()];
        self.joints.resize(self.positions.len(), [0; 4]);
        self.weights.resize(self.positions.len(), [0.0; 4]);

        let mut bmin = [f32::MAX; 3];
        let mut bmax = [f32::MIN; 3];
        for p in &self.positions {
            for a in 0..3 {
                if p[a] < bmin[a] {
                    bmin[a] = p[a];
                }
                if p[a] > bmax[a] {
                    bmax[a] = p[a];
                }
            }
        }

        let up_axis = match self.coord_system {
            CoordSystem::GtaZUp => 2,
            CoordSystem::GltfYUp => 1,
        };
        let height = (bmax[up_axis] - bmin[up_axis]).max(1e-4);
        let cx = 0.5 * (bmin[0] + bmax[0]);
        let half_w = (0.5 * (bmax[0] - bmin[0])).max(1e-4);

        #[inline]
        fn tent(x: f32, center: f32, radius: f32) -> f32 {
            let d = abs_f32(x - center) / radius;
            if d >= 1.0 { 0.0 } else { 1.0 - d }
        }

        for (i, p) in self.positions.iter().enumerate() {
            let t = clamp_f32((p[up_axis] - bmin[up_axis]) / height, 0.0, 1.0);
            let nx = clamp_f32((p[0] - cx) / half_w, -1.0, 1.0);
            let ax = abs_f32(nx);
            let is_left = nx >= 0.0;

            let mut cand: [(u16, f32); 15] = [(0, 0.0); 15];
            for (b, slot) in cand.iter_mut().enumerate() {
                slot.0 = b as u16;
            }

            // Side blend: smooth transition across the midline so center vertices don't tear.
            let side_w = clamp_f32((ax - 0.04) / 0.16, 0.0, 1.0);
            let left_f = if is_left { 0.5 + 0.5 * side_w } else { 0.5 - 0.5 * side_w };
            let right_f = 1.0 - left_f;

            // Lower body: foot, calf, thigh, pelvis
            let w_foot = tent(t, 0.04, 0.10);
            let w_calf = tent(t, 0.20, 0.16);
            let w_thigh = tent(t, 0.38, 0.16);
            let w_pelvis = tent(t, 0.50, 0.12);

            cand[11].1 += w_foot * left_f;
            cand[14].1 += w_foot * right_f;
            cand[10].1 += w_calf * left_f;
            cand[13].1 += w_calf * right_f;
            cand[9].1 += w_thigh * left_f;
            cand[12].1 += w_thigh * right_f;
            cand[0].1 += w_pelvis;

            // Torso & head
            let arm_band = tent(t, 0.72, 0.18);
            let arm_reach = clamp_f32((ax - 0.32) / 0.22, 0.0, 1.0);
            let torso_keep = 1.0 - arm_band * arm_reach;

            cand[1].1 += tent(t, 0.58, 0.12) * torso_keep; // Spine0
            cand[2].1 += tent(t, 0.68, 0.12) * torso_keep; // Spine2
            cand[3].1 += tent(t, 0.78, 0.12) * torso_keep; // Spine3
            cand[4].1 += if t >= 0.85 {
                1.0
            } else {
                tent(t, 0.90, 0.12)
            }; // Head

            // Arms (upper arm + forearm)
            if arm_band > 0.0 && arm_reach > 0.0 {
                let forearm_f = clamp_f32((ax - 0.62) / 0.25, 0.0, 1.0);
                let upper_f = 1.0 - forearm_f;
                let w_arm = arm_band * arm_reach;
                if is_left {
                    cand[5].1 += w_arm * upper_f;
                    cand[6].1 += w_arm * forearm_f;
                } else {
                    cand[7].1 += w_arm * upper_f;
                    cand[8].1 += w_arm * forearm_f;
                }
            }

            // Pick top 4 bone weights (selection sort top 4 of 15).
            for slot in 0..4 {
                let mut best = slot;
                for j in (slot + 1)..cand.len() {
                    if cand[j].1 > cand[best].1 {
                        best = j;
                    }
                }
                cand.swap(slot, best);
            }

            let sum = cand[0].1 + cand[1].1 + cand[2].1 + cand[3].1;
            if sum > 1e-6 {
                let inv = 1.0 / sum;
                self.joints[i] = [cand[0].0, cand[1].0, cand[2].0, cand[3].0];
                self.weights[i] = [
                    cand[0].1 * inv,
                    cand[1].1 * inv,
                    cand[2].1 * inv,
                    cand[3].1 * inv,
                ];
            } else {
                self.joints[i] = [0, 0, 0, 0];
                self.weights[i] = [1.0, 0.0, 0.0, 0.0];
            }
        }
    }
}

// ============================================================================
// 3. Humanoid + Facial Bone Retargeting
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Center,
    Left,
    Right,
}

fn normalize_joint_name(raw: &str) -> String {
    let mut s = String::with_capacity(raw.len());
    for b in raw.bytes() {
        let ch = match b {
            b'A'..=b'Z' => (b + 32) as char,
            b'a'..=b'z' | b'0'..=b'9' => b as char,
            _ => '_',
        };
        if ch == '_' && s.ends_with('_') {
            continue;
        }
        s.push(ch);
    }
    let trimmed = s.trim_matches('_');
    trimmed.to_string()
}

fn strip_known_prefixes(mut s: &str) -> &str {
    const PREFIXES: &[&str] = &[
        "mixamorig_",
        "mixamorig",
        "armature_",
        "bip01_",
        "bip001_",
        "valvebiped_",
        "j_bip_",
        "j_adj_",
        "j_sec_",
        "skel_",
        "def_",
        "cc_base_",
        "character1_",
        "wolf3d_",
        "facial_",
        "face_",
        "fb_",
        "bone_",
        "joint_",
    ];
    loop {
        let mut changed = false;
        for &p in PREFIXES {
            if let Some(rest) = s.strip_prefix(p) {
                let rest = rest.trim_start_matches('_');
                if !rest.is_empty() {
                    s = rest;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    s
}

/// Extracts `(side, stripped_base_name)` from a normalized joint name.
fn split_side(s: &str) -> (Side, String) {
    // Token-based prefix/suffix side detection first (e.g. `l_upperarm`, `eye_r`, `c_hips`).
    if let Some(rest) = s.strip_prefix("l_") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("r_") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("c_") {
        return (Side::Center, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_l") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_r") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("left_") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("right_") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_left") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_right") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("left") {
        if !rest.is_empty() {
            return (Side::Left, rest.trim_start_matches('_').to_string());
        }
    }
    if let Some(rest) = s.strip_prefix("right") {
        if !rest.is_empty() {
            return (Side::Right, rest.trim_start_matches('_').to_string());
        }
    }
    if let Some(rest) = s.strip_suffix("left") {
        if !rest.is_empty() {
            return (Side::Left, rest.trim_end_matches('_').to_string());
        }
    }
    if let Some(rest) = s.strip_suffix("right") {
        if !rest.is_empty() {
            return (Side::Right, rest.trim_end_matches('_').to_string());
        }
    }
    // Embedded `_l_` / `_r_` (e.g. `face_l_eye`, `bip01_l_upperarm`)
    if let Some(idx) = s.find("_l_") {
        let mut out = String::with_capacity(s.len());
        out.push_str(&s[..idx]);
        out.push('_');
        out.push_str(&s[idx + 3..]);
        return (Side::Left, out.trim_matches('_').to_string());
    }
    if let Some(idx) = s.find("_r_") {
        let mut out = String::with_capacity(s.len());
        out.push_str(&s[..idx]);
        out.push('_');
        out.push_str(&s[idx + 3..]);
        return (Side::Right, out.trim_matches('_').to_string());
    }

    (Side::Center, s.to_string())
}

/// Maps a glTF joint name (Mixamo, ReadyPlayerMe, VRoid/VRM, Bip01, Humanoid14, GTA VI,
/// or facial rig naming conventions) to a GTA VI 32-bit lowercase JOAAT bone ID.
pub fn retarget_joint_name(name: &str) -> Option<u32> {
    let norm = normalize_joint_name(name);
    if norm.is_empty() {
        return None;
    }
    let stripped = strip_known_prefixes(&norm);
    let (side, base_raw) = split_side(stripped);
    // Strip a second layer of prefixes if side was before `face_` / `skel_` (e.g. `J_Adj_L_FaceEye`).
    let base = strip_known_prefixes(&base_raw);

    // Compact alphanumeric form (no underscores) for matching camelCase-flattened names.
    let mut compact = String::with_capacity(base.len());
    for b in base.bytes() {
        if b != b'_' {
            compact.push(b as char);
        }
    }
    let c = compact.as_str();

    // ---- Facial joints ----
    if c.contains("tongue") {
        return Some(bones::FACIAL_TONGUE);
    }
    if c.contains("jaw") {
        return Some(bones::FACIAL_JAW);
    }
    if c.contains("chin") {
        return Some(bones::FACIAL_CHIN);
    }
    if c.contains("eyebrow") || c.contains("brow") {
        return match side {
            Side::Right => Some(bones::FACIAL_R_EYEBROW),
            _ => Some(bones::FACIAL_L_EYEBROW),
        };
    }
    if c.contains("eyelid") || c.contains("lid") {
        let is_lower = c.contains("lower") || c.contains("bot") || c.contains("down");
        return match (side, is_lower) {
            (Side::Right, false) => Some(bones::FACIAL_R_EYELID_UPPER),
            (Side::Right, true) => Some(bones::FACIAL_R_EYELID_LOWER),
            (_, false) => Some(bones::FACIAL_L_EYELID_UPPER),
            (_, true) => Some(bones::FACIAL_L_EYELID_LOWER),
        };
    }
    if c == "eye" || c == "eyeball" || c == "eye0" || c == "eye1" || c.ends_with("eye") {
        return match side {
            Side::Right => Some(bones::FACIAL_R_EYE),
            Side::Left => Some(bones::FACIAL_L_EYE),
            Side::Center => Some(bones::FACIAL_L_EYE),
        };
    }
    if c.contains("lip") || c.contains("mouth") {
        if c.contains("corner") || side != Side::Center {
            return match side {
                Side::Right => Some(bones::FACIAL_R_LIP_CORNER),
                _ => Some(bones::FACIAL_L_LIP_CORNER),
            };
        }
        if c.contains("lower") || c.contains("bot") || c.contains("down") {
            return Some(bones::FACIAL_LIP_LOWER);
        }
        return Some(bones::FACIAL_LIP_UPPER);
    }
    if c.contains("cheek") {
        return match side {
            Side::Right => Some(bones::FACIAL_R_CHEEK),
            _ => Some(bones::FACIAL_L_CHEEK),
        };
    }

    // ---- Humanoid body joints ----
    match c {
        "root" | "rootmotion" | "origin" => Some(bones::SKEL_ROOT),
        "pelvis" | "hips" | "hip" if side == Side::Center => Some(bones::SKEL_PELVIS),

        "spine" | "spine0" | "spine00" | "waist" => Some(bones::SKEL_SPINE0),
        "spine1" | "spine01" | "abdomen" => Some(bones::SKEL_SPINE1),
        "spine2" | "spine02" | "chest" | "torso" => Some(bones::SKEL_SPINE2),
        "spine3" | "spine03" | "upperchest" => Some(bones::SKEL_SPINE3),
        "spine4" | "spine04" => Some(bones::SKEL_SPINE4),
        "spine5" | "spine05" => Some(bones::SKEL_SPINE5),

        "neck" | "neck0" | "neck00" => Some(bones::SKEL_NECK0),
        "neck1" | "neck01" => Some(bones::SKEL_NECK1),
        "neck2" | "neck02" => Some(bones::SKEL_NECK2),
        "neck3" | "neck03" => Some(bones::SKEL_NECK3),

        "head" | "head0" | "headtop" | "headtopend" => Some(bones::SKEL_HEAD),

        // Clavicle / shoulder
        "clavicle" | "collar" | "collarbone" => match side {
            Side::Left => Some(bones::SKEL_L_CLAVICLE),
            Side::Right => Some(bones::SKEL_R_CLAVICLE),
            Side::Center => None,
        },
        // In Mixamo/VRoid/Humanoid14, "LeftShoulder" is clavicle or upper arm;
        // if named "shoulder" with no separate clavicle, map to clavicle if Mixamo/VRoid-like,
        // wait: in Brainrot Humanoid14 (`L_Shoulder`, `L_Elbow`, `L_Wrist`), `L_Shoulder` IS UpperArm!
        // Mapping `shoulder` -> `SKEL_*_CLAVICLE` vs `SKEL_*_UPPER_ARM`:
        // Mixamo uses `LeftShoulder` (clavicle) + `LeftArm` (upper arm), while Humanoid14 uses
        // `L_Shoulder` + `L_Elbow`. Both are valid humanoid arm root bones in GTA VI.
        "shoulder" => match side {
            Side::Left => Some(bones::SKEL_L_CLAVICLE),
            Side::Right => Some(bones::SKEL_R_CLAVICLE),
            Side::Center => None,
        },
        "upperarm" | "arm" | "uparm" | "bicep" | "humerus" => match side {
            Side::Left => Some(bones::SKEL_L_UPPER_ARM),
            Side::Right => Some(bones::SKEL_R_UPPER_ARM),
            Side::Center => None,
        },
        "forearm" | "lowerarm" | "elbow" | "loarm" => match side {
            Side::Left => Some(bones::SKEL_L_FOREARM),
            Side::Right => Some(bones::SKEL_R_FOREARM),
            Side::Center => None,
        },
        "hand" | "wrist" | "palm" => match side {
            Side::Left => Some(bones::SKEL_L_HAND),
            Side::Right => Some(bones::SKEL_R_HAND),
            Side::Center => None,
        },

        // Legs
        "thigh" | "upleg" | "upperleg" | "hip" | "femur" => match side {
            Side::Left => Some(bones::SKEL_L_THIGH),
            Side::Right => Some(bones::SKEL_R_THIGH),
            Side::Center => Some(bones::SKEL_PELVIS),
        },
        "calf" | "leg" | "lowerleg" | "shin" | "knee" => match side {
            Side::Left => Some(bones::SKEL_L_CALF),
            Side::Right => Some(bones::SKEL_R_CALF),
            Side::Center => None,
        },
        "foot" | "ankle" => match side {
            Side::Left => Some(bones::SKEL_L_FOOT),
            Side::Right => Some(bones::SKEL_R_FOOT),
            Side::Center => None,
        },
        "toe" | "toe0" | "toebase" | "toes" | "ball" => match side {
            Side::Left => Some(bones::SKEL_L_TOE0),
            Side::Right => Some(bones::SKEL_R_TOE0),
            Side::Center => None,
        },

        _ => None,
    }
}

// ============================================================================
// 4. RAGE9 Native Geometry & Meshlet Packer
// ============================================================================

/// Packed RAGE9 skinned vertex (48 bytes, 4-byte aligned, zero padding holes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RageSkinnedVertex {
    /// Position in GTA VI Z-up space.
    pub pos: [f32; 3],
    /// SNORM16 unit normal `(x, y, z, 0)`.
    pub normal: [i16; 4],
    /// SNORM16 unit tangent `(x, y, z, handedness)`.
    pub tangent: [i16; 4],
    /// Primary texture coordinates.
    pub uv: [f32; 2],
    /// RGBA8 vertex color.
    pub color: [u8; 4],
    /// Remapped RAGE9 skeleton bone palette indices.
    pub bone_indices: [u8; 4],
    /// Normalized bone weights summing to exactly `255`.
    pub bone_weights: [u8; 4],
}

/// A single GPU meshlet cluster (max 64 unique vertices, max 126 triangles).
#[derive(Debug, Clone)]
pub struct MeshletCluster {
    /// Global vertex indices referenced by this meshlet (`len() <= 64`).
    pub vertex_indices: Vec<u32>,
    /// Local triangle indices into `vertex_indices` (`len() <= 126`).
    pub local_triangles: Vec<[u8; 3]>,
    /// Bounding sphere `[center_x, center_y, center_z, radius]`.
    pub bounding_sphere: [f32; 4],
    /// Normal cone `[axis_x, axis_y, axis_z, cutoff]` for backface cluster culling.
    pub cone_axis_cutoff: [f32; 4],
}

/// RAGE9-ready packed vertex buffer, index buffer, and GPU meshlet clusters.
#[derive(Debug, Clone)]
pub struct NativeMeshPack {
    pub vertices: Vec<RageSkinnedVertex>,
    pub indices: Vec<u32>,
    pub meshlets: Vec<MeshletCluster>,
    pub bounding_min: [f32; 3],
    pub bounding_max: [f32; 3],
}

#[inline]
fn pack_snorm16(v: f32) -> i16 {
    let clamped = clamp_f32(v, -1.0, 1.0);
    let scaled = clamped * 32767.0;
    if scaled >= 0.0 {
        (scaled + 0.5) as i16
    } else {
        (scaled - 0.5) as i16
    }
}

/// Quantizes 4 non-negative normalized weights into `[u8; 4]` summing to exactly `255`.
fn quantize_weights_u8(w: [f32; 4]) -> [u8; 4] {
    let sum = w[0] + w[1] + w[2] + w[3];
    if sum <= 1e-6 {
        return [255, 0, 0, 0];
    }
    let inv = 255.0 / sum;
    let mut scaled = [0.0f32; 4];
    let mut out = [0u8; 4];
    let mut total: u16 = 0;
    for i in 0..4 {
        let v = clamp_f32(w[i] * inv, 0.0, 255.0);
        scaled[i] = v;
        out[i] = v as u8;
        total += out[i] as u16;
    }

    // Distribute remaining `255 - total` to slots with largest fractional parts.
    while total < 255 {
        let mut best_i = 0usize;
        let mut best_frac = -1.0f32;
        for i in 0..4 {
            if out[i] < 255 {
                let frac = scaled[i] - (out[i] as f32);
                if frac > best_frac {
                    best_frac = frac;
                    best_i = i;
                }
            }
        }
        out[best_i] += 1;
        scaled[best_i] = out[best_i] as f32;
        total += 1;
    }
    while total > 255 {
        let mut best_i = 0usize;
        for i in 1..4 {
            if out[i] > out[best_i] {
                best_i = i;
            }
        }
        out[best_i] -= 1;
        total -= 1;
    }
    out
}

fn finalize_meshlet(
    positions: &[[f32; 3]],
    vertex_indices: Vec<u32>,
    local_triangles: Vec<[u8; 3]>,
) -> MeshletCluster {
    // Bounding sphere: centroid + max distance.
    let mut center = [0.0f32; 3];
    if !vertex_indices.is_empty() {
        for &vi in &vertex_indices {
            let p = positions[vi as usize];
            center[0] += p[0];
            center[1] += p[1];
            center[2] += p[2];
        }
        let inv = 1.0 / (vertex_indices.len() as f32);
        center[0] *= inv;
        center[1] *= inv;
        center[2] *= inv;
    }
    let mut max_r_sq = 0.0f32;
    for &vi in &vertex_indices {
        let d = sub3(positions[vi as usize], center);
        let r_sq = dot3(d, d);
        if r_sq > max_r_sq {
            max_r_sq = r_sq;
        }
    }
    let bounding_sphere = [center[0], center[1], center[2], sqrt_f32(max_r_sq)];

    // Normal cone for backface culling.
    let mut avg_n = [0.0f32; 3];
    let mut tri_normals: Vec<[f32; 3]> = Vec::with_capacity(local_triangles.len());
    for tri in &local_triangles {
        let p0 = positions[vertex_indices[tri[0] as usize] as usize];
        let p1 = positions[vertex_indices[tri[1] as usize] as usize];
        let p2 = positions[vertex_indices[tri[2] as usize] as usize];
        let fnrm = cross3(sub3(p1, p0), sub3(p2, p0));
        let len_sq = dot3(fnrm, fnrm);
        if len_sq > 1e-12 {
            let inv = 1.0 / sqrt_f32(len_sq);
            let n = [fnrm[0] * inv, fnrm[1] * inv, fnrm[2] * inv];
            avg_n[0] += n[0];
            avg_n[1] += n[1];
            avg_n[2] += n[2];
            tri_normals.push(n);
        }
    }

    let avg_len_sq = dot3(avg_n, avg_n);
    let cone_axis_cutoff = if avg_len_sq > 1e-12 && !tri_normals.is_empty() {
        let inv = 1.0 / sqrt_f32(avg_len_sq);
        let axis = [avg_n[0] * inv, avg_n[1] * inv, avg_n[2] * inv];
        let mut min_dot = 1.0f32;
        for &n in &tri_normals {
            let d = dot3(n, axis);
            if d < min_dot {
                min_dot = d;
            }
        }
        let cutoff = if min_dot <= 0.0 {
            1.0 // cone half-angle >= 90 deg -> disable backface culling
        } else {
            -sqrt_f32(clamp_f32(1.0 - min_dot * min_dot, 0.0, 1.0))
        };
        [axis[0], axis[1], axis[2], cutoff]
    } else {
        [0.0, 0.0, 1.0, 1.0]
    };

    MeshletCluster {
        vertex_indices,
        local_triangles,
        bounding_sphere,
        cone_axis_cutoff,
    }
}

pub(crate) fn build_meshlets(positions: &[[f32; 3]], indices: &[u32]) -> Vec<MeshletCluster> {
    let mut meshlets = Vec::new();
    let mut cur_verts: Vec<u32> = Vec::with_capacity(MESHLET_MAX_VERTICES);
    let mut cur_tris: Vec<[u8; 3]> = Vec::with_capacity(MESHLET_MAX_TRIANGLES);

    for tri in indices.chunks_exact(3) {
        let (v0, v1, v2) = (tri[0], tri[1], tri[2]);
        if (v0 as usize) >= positions.len()
            || (v1 as usize) >= positions.len()
            || (v2 as usize) >= positions.len()
        {
            continue;
        }
        // Skip degenerate triangles.
        if v0 == v1 || v1 == v2 || v0 == v2 {
            continue;
        }

        let mut needed = 0usize;
        if !cur_verts.contains(&v0) {
            needed += 1;
        }
        if !cur_verts.contains(&v1) {
            needed += 1;
        }
        if !cur_verts.contains(&v2) {
            needed += 1;
        }

        if !cur_tris.is_empty()
            && (cur_verts.len() + needed > MESHLET_MAX_VERTICES
                || cur_tris.len() >= MESHLET_MAX_TRIANGLES)
        {
            let v = core::mem::replace(&mut cur_verts, Vec::with_capacity(MESHLET_MAX_VERTICES));
            let t = core::mem::replace(&mut cur_tris, Vec::with_capacity(MESHLET_MAX_TRIANGLES));
            meshlets.push(finalize_meshlet(positions, v, t));
        }

        let mut local = [0u8; 3];
        for (k, &gv) in [v0, v1, v2].iter().enumerate() {
            if let Some(pos) = cur_verts.iter().position(|&x| x == gv) {
                local[k] = pos as u8;
            } else {
                let pos = cur_verts.len() as u8;
                cur_verts.push(gv);
                local[k] = pos;
            }
        }
        cur_tris.push(local);
    }

    if !cur_tris.is_empty() {
        meshlets.push(finalize_meshlet(positions, cur_verts, cur_tris));
    }

    meshlets
}

impl NativeMeshPack {
    /// Packs a [`GlbAsset`] into RAGE9 skinned vertices, indices, and GPU meshlet clusters.
    ///
    /// `bone_remap` maps a GTA VI 32-bit lowercase JOAAT bone ID (from [`retarget_joint_name`])
    /// to a skeleton palette index (`u8`). Unrecognized joints fall back to `bone_remap(bones::SKEL_PELVIS)`.
    pub fn from_glb(asset: &GlbAsset, bone_remap: impl Fn(u32) -> u8) -> Self {
        let fallback_bone = bone_remap(bones::SKEL_PELVIS);
        let joint_palette: Vec<u8> = asset
            .joint_names
            .iter()
            .map(|name| {
                retarget_joint_name(name)
                    .map(&bone_remap)
                    .unwrap_or(fallback_bone)
            })
            .collect();

        let mut bounding_min = [f32::MAX; 3];
        let mut bounding_max = [f32::MIN; 3];
        let mut vertices = Vec::with_capacity(asset.positions.len());

        for i in 0..asset.positions.len() {
            let pos = asset.positions[i];
            for a in 0..3 {
                if pos[a] < bounding_min[a] {
                    bounding_min[a] = pos[a];
                }
                if pos[a] > bounding_max[a] {
                    bounding_max[a] = pos[a];
                }
            }

            let n = asset.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
            let t = asset.tangents.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 1.0]);
            let uv = asset.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            let color = asset.colors.get(i).copied().unwrap_or([255, 255, 255, 255]);
            let j = asset.joints.get(i).copied().unwrap_or([0; 4]);
            let w = asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);

            let bone_indices = [
                joint_palette.get(j[0] as usize).copied().unwrap_or(fallback_bone),
                joint_palette.get(j[1] as usize).copied().unwrap_or(fallback_bone),
                joint_palette.get(j[2] as usize).copied().unwrap_or(fallback_bone),
                joint_palette.get(j[3] as usize).copied().unwrap_or(fallback_bone),
            ];
            let bone_weights = quantize_weights_u8(w);

            vertices.push(RageSkinnedVertex {
                pos,
                normal: [
                    pack_snorm16(n[0]),
                    pack_snorm16(n[1]),
                    pack_snorm16(n[2]),
                    0,
                ],
                tangent: [
                    pack_snorm16(t[0]),
                    pack_snorm16(t[1]),
                    pack_snorm16(t[2]),
                    pack_snorm16(t[3]),
                ],
                uv,
                color,
                bone_indices,
                bone_weights,
            });
        }

        if asset.positions.is_empty() {
            bounding_min = [0.0; 3];
            bounding_max = [0.0; 3];
        }

        let meshlets = build_meshlets(&asset.positions, &asset.indices);

        Self {
            vertices,
            indices: asset.indices.clone(),
            meshlets,
            bounding_min,
            bounding_max,
        }
    }
}

// ============================================================================
// 5. Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn load_brainrot(filename: &str) -> Option<Vec<u8>> {
        let path = alloc::format!(
            "{}/../../assets/brainrot/{}",
            env!("CARGO_MANIFEST_DIR"),
            filename
        );
        std::fs::read(&path).ok()
    }

    #[test]
    fn glb_error_cases() {
        assert_eq!(GlbAsset::from_bytes(&[]).unwrap_err(), GlbError::TooShort);
        assert_eq!(GlbAsset::from_bytes(&[0u8; 12]).unwrap_err(), GlbError::BadMagic);

        let mut bad_ver = [0u8; 12];
        bad_ver[0..4].copy_from_slice(&GLB_MAGIC.to_le_bytes());
        bad_ver[4..8].copy_from_slice(&1u32.to_le_bytes());
        bad_ver[8..12].copy_from_slice(&12u32.to_le_bytes());
        assert_eq!(GlbAsset::from_bytes(&bad_ver).unwrap_err(), GlbError::UnsupportedVersion);

        let mut no_json = [0u8; 12];
        no_json[0..4].copy_from_slice(&GLB_MAGIC.to_le_bytes());
        no_json[4..8].copy_from_slice(&2u32.to_le_bytes());
        no_json[8..12].copy_from_slice(&12u32.to_le_bytes());
        assert_eq!(GlbAsset::from_bytes(&no_json).unwrap_err(), GlbError::MissingJsonChunk);
    }

    #[test]
    fn json_parser_basics() {
        let v = parse_json(r#"{"a": 1, "b": -2.5e2, "c": [true, false, null, "hi\n\"there\""]}"#)
            .expect("valid json");
        assert_eq!(v.get("a").and_then(JsonVal::as_usize), Some(1));
        assert_eq!(v.get("b").and_then(JsonVal::as_f64), Some(-250.0));
        let arr = v.get("c").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(arr[0], JsonVal::Bool(true));
        assert_eq!(arr[1], JsonVal::Bool(false));
        assert_eq!(arr[2], JsonVal::Null);
        assert_eq!(arr[3].as_str(), Some("hi\n\"there\""));
    }

    #[test]
    fn bone_joaat_matches_game_layout() {
        use viper_rt::layout::game::native_mesh as nm;
        assert_eq!(bones::SKEL_ROOT, nm::BONE_ROOT);
        assert_eq!(bones::SKEL_PELVIS, nm::BONE_PELVIS);
        assert_eq!(bones::SKEL_SPINE0, nm::BONE_SPINE0);
        assert_eq!(bones::SKEL_SPINE1, nm::BONE_SPINE1);
        assert_eq!(bones::SKEL_SPINE2, nm::BONE_SPINE2);
        assert_eq!(bones::SKEL_SPINE3, nm::BONE_SPINE3);
        assert_eq!(bones::SKEL_NECK0, nm::BONE_NECK0);
        assert_eq!(bones::SKEL_HEAD, nm::BONE_HEAD);
        assert_eq!(bones::SKEL_L_CLAVICLE, nm::BONE_L_CLAVICLE);
        assert_eq!(bones::SKEL_L_UPPER_ARM, nm::BONE_L_UPPER_ARM);
        assert_eq!(bones::SKEL_L_FOREARM, nm::BONE_L_FOREARM);
        assert_eq!(bones::SKEL_L_HAND, nm::BONE_L_HAND);
        assert_eq!(bones::SKEL_R_CLAVICLE, nm::BONE_R_CLAVICLE);
        assert_eq!(bones::SKEL_R_UPPER_ARM, nm::BONE_R_UPPER_ARM);
        assert_eq!(bones::SKEL_R_FOREARM, nm::BONE_R_FOREARM);
        assert_eq!(bones::SKEL_R_HAND, nm::BONE_R_HAND);
        assert_eq!(bones::SKEL_L_THIGH, nm::BONE_L_THIGH);
        assert_eq!(bones::SKEL_L_CALF, nm::BONE_L_CALF);
        assert_eq!(bones::SKEL_L_FOOT, nm::BONE_L_FOOT);
        assert_eq!(bones::SKEL_L_TOE0, nm::BONE_L_TOE0);
        assert_eq!(bones::SKEL_R_THIGH, nm::BONE_R_THIGH);
        assert_eq!(bones::SKEL_R_CALF, nm::BONE_R_CALF);
        assert_eq!(bones::SKEL_R_FOOT, nm::BONE_R_FOOT);
        assert_eq!(bones::SKEL_R_TOE0, nm::BONE_R_TOE0);

        // Verify const fn joaat_lower matches hardcoded constants
        assert_eq!(bones::joaat_lower("SKEL_ROOT"), bones::SKEL_ROOT);
        assert_eq!(bones::joaat_lower("SKEL_Pelvis"), bones::SKEL_PELVIS);
        assert_eq!(bones::joaat_lower("SKEL_Head"), bones::SKEL_HEAD);
    }

    #[test]
    fn retarget_mixamo_rpm_vroid_and_facial() {
        // Mixamo
        assert_eq!(retarget_joint_name("mixamorig:Hips"), Some(bones::SKEL_PELVIS));
        assert_eq!(retarget_joint_name("mixamorig:Spine"), Some(bones::SKEL_SPINE0));
        assert_eq!(retarget_joint_name("mixamorig:Spine1"), Some(bones::SKEL_SPINE1));
        assert_eq!(retarget_joint_name("mixamorig:Spine2"), Some(bones::SKEL_SPINE2));
        assert_eq!(retarget_joint_name("mixamorig:Neck"), Some(bones::SKEL_NECK0));
        assert_eq!(retarget_joint_name("mixamorig:Head"), Some(bones::SKEL_HEAD));
        assert_eq!(retarget_joint_name("mixamorig:LeftShoulder"), Some(bones::SKEL_L_CLAVICLE));
        assert_eq!(retarget_joint_name("mixamorig:LeftArm"), Some(bones::SKEL_L_UPPER_ARM));
        assert_eq!(retarget_joint_name("mixamorig:LeftForeArm"), Some(bones::SKEL_L_FOREARM));
        assert_eq!(retarget_joint_name("mixamorig:LeftHand"), Some(bones::SKEL_L_HAND));
        assert_eq!(retarget_joint_name("mixamorig:RightUpLeg"), Some(bones::SKEL_R_THIGH));
        assert_eq!(retarget_joint_name("mixamorig:RightLeg"), Some(bones::SKEL_R_CALF));
        assert_eq!(retarget_joint_name("mixamorig:RightFoot"), Some(bones::SKEL_R_FOOT));
        assert_eq!(retarget_joint_name("mixamorig:RightToeBase"), Some(bones::SKEL_R_TOE0));

        // ReadyPlayerMe
        assert_eq!(retarget_joint_name("Hips"), Some(bones::SKEL_PELVIS));
        assert_eq!(retarget_joint_name("LeftUpLeg"), Some(bones::SKEL_L_THIGH));
        assert_eq!(retarget_joint_name("RightForeArm"), Some(bones::SKEL_R_FOREARM));
        assert_eq!(retarget_joint_name("LeftEye"), Some(bones::FACIAL_L_EYE));
        assert_eq!(retarget_joint_name("RightEye"), Some(bones::FACIAL_R_EYE));

        // VRoid / VRM
        assert_eq!(retarget_joint_name("J_Bip_C_Hips"), Some(bones::SKEL_PELVIS));
        assert_eq!(retarget_joint_name("J_Bip_C_Chest"), Some(bones::SKEL_SPINE2));
        assert_eq!(retarget_joint_name("J_Bip_C_UpperChest"), Some(bones::SKEL_SPINE3));
        assert_eq!(retarget_joint_name("J_Bip_L_UpperArm"), Some(bones::SKEL_L_UPPER_ARM));
        assert_eq!(retarget_joint_name("J_Bip_R_LowerLeg"), Some(bones::SKEL_R_CALF));
        assert_eq!(retarget_joint_name("J_Adj_L_FaceEye"), Some(bones::FACIAL_L_EYE));

        // Bip01 / Armature
        assert_eq!(retarget_joint_name("Armature|Bip01_L_Hand"), Some(bones::SKEL_L_HAND));
        assert_eq!(retarget_joint_name("Bip01_R_Foot"), Some(bones::SKEL_R_FOOT));

        // Facial bones
        assert_eq!(retarget_joint_name("jaw"), Some(bones::FACIAL_JAW));
        assert_eq!(retarget_joint_name("chin"), Some(bones::FACIAL_CHIN));
        assert_eq!(retarget_joint_name("eye_l"), Some(bones::FACIAL_L_EYE));
        assert_eq!(retarget_joint_name("eye_r"), Some(bones::FACIAL_R_EYE));
        assert_eq!(retarget_joint_name("eyebrow_l"), Some(bones::FACIAL_L_EYEBROW));
        assert_eq!(retarget_joint_name("eyelid_upper_r"), Some(bones::FACIAL_R_EYELID_UPPER));
        assert_eq!(retarget_joint_name("eyelid_lower_l"), Some(bones::FACIAL_L_EYELID_LOWER));
        assert_eq!(retarget_joint_name("lip_upper"), Some(bones::FACIAL_LIP_UPPER));
        assert_eq!(retarget_joint_name("lip_lower"), Some(bones::FACIAL_LIP_LOWER));
        assert_eq!(retarget_joint_name("lip_corner_r"), Some(bones::FACIAL_R_LIP_CORNER));
        assert_eq!(retarget_joint_name("cheek_l"), Some(bones::FACIAL_L_CHEEK));
        assert_eq!(retarget_joint_name("tongue"), Some(bones::FACIAL_TONGUE));
    }

    fn assert_valid_asset_and_pack(asset: &GlbAsset) {
        assert!(!asset.positions.is_empty());
        assert!(asset.indices.len() >= 3);
        assert_eq!(asset.normals.len(), asset.positions.len());
        assert_eq!(asset.tangents.len(), asset.positions.len());
        assert_eq!(asset.uvs.len(), asset.positions.len());
        assert_eq!(asset.colors.len(), asset.positions.len());
        assert_eq!(asset.joints.len(), asset.positions.len());
        assert_eq!(asset.weights.len(), asset.positions.len());

        // Unit-length normals & valid tangents
        for n in &asset.normals {
            let len = sqrt_f32(dot3(*n, *n));
            assert!((len - 1.0).abs() < 1e-3, "non-unit normal {n:?} len={len}");
        }
        for t in &asset.tangents {
            let len = sqrt_f32(t[0] * t[0] + t[1] * t[1] + t[2] * t[2]);
            assert!((len - 1.0).abs() < 1e-3, "non-unit tangent {t:?} len={len}");
            assert!(t[3] == 1.0 || t[3] == -1.0, "invalid tangent handedness {}", t[3]);
        }

        // Skin weights sum to 1.0
        for w in &asset.weights {
            let sum = w[0] + w[1] + w[2] + w[3];
            assert!((sum - 1.0).abs() < 1e-3, "weights {w:?} sum={sum}");
        }

        // Pack into RAGE9 native mesh + meshlets
        let pack = NativeMeshPack::from_glb(asset, |bone_id| (bone_id & 0x3F) as u8);
        assert_eq!(pack.vertices.len(), asset.positions.len());
        assert_eq!(pack.indices.len(), asset.indices.len());
        assert!(!pack.meshlets.is_empty());

        for v in &pack.vertices {
            let wsum: u16 = v.bone_weights.iter().map(|&b| b as u16).sum();
            assert_eq!(wsum, 255, "quantized bone weights must sum to 255: {:?}", v.bone_weights);
        }

        for m in &pack.meshlets {
            assert!(
                !m.vertex_indices.is_empty() && m.vertex_indices.len() <= MESHLET_MAX_VERTICES,
                "meshlet vertex count out of bounds: {}",
                m.vertex_indices.len()
            );
            assert!(
                !m.local_triangles.is_empty() && m.local_triangles.len() <= MESHLET_MAX_TRIANGLES,
                "meshlet triangle count out of bounds: {}",
                m.local_triangles.len()
            );
            assert!(m.bounding_sphere[3] >= 0.0 && m.bounding_sphere[3].is_finite());
            for tri in &m.local_triangles {
                for &li in tri {
                    assert!((li as usize) < m.vertex_indices.len());
                }
            }
        }
    }

    #[test]
    fn parse_real_brainrot_duck_and_auto_skin() {
        let Some(bytes) = load_brainrot("duck.glb") else { return };
        let mut asset = GlbAsset::from_bytes(&bytes).expect("parse duck.glb");
        assert!(!asset.has_skin_weights(), "duck.glb is unrigged");
        asset.auto_skin_humanoid();
        assert!(asset.has_skin_weights(), "auto_skin_humanoid must populate weights");
        assert_eq!(asset.joint_names.len(), 15);
        assert_valid_asset_and_pack(&asset);
    }

    #[test]
    fn parse_real_brainrot_tung_tung_sahur() {
        let Some(bytes) = load_brainrot("tung_tung_sahur.glb") else { return };
        let asset = GlbAsset::from_bytes(&bytes).expect("parse tung_tung_sahur.glb");
        assert!(asset.has_skin_weights(), "tung_tung_sahur.glb is skinned");
        assert_eq!(asset.joint_names.len(), 14);
        assert_eq!(asset.inverse_bind_matrices.len(), 14);
        for jn in &asset.joint_names {
            assert!(
                retarget_joint_name(jn).is_some(),
                "expected joint {jn:?} to retarget to a GTA VI bone"
            );
        }
        assert_valid_asset_and_pack(&asset);
    }

    #[test]
    fn parse_real_brainrot_ballerina_cappuccina() {
        let Some(bytes) = load_brainrot("ballerina_cappuccina.glb") else { return };
        let asset = GlbAsset::from_bytes(&bytes).expect("parse ballerina_cappuccina.glb");
        assert!(asset.has_skin_weights(), "ballerina_cappuccina.glb is skinned");
        assert_eq!(asset.joint_names.len(), 14);
        assert_eq!(asset.inverse_bind_matrices.len(), 14);
        assert!(!asset.materials.is_empty());
        assert_valid_asset_and_pack(&asset);
    }

    fn pack_glb_chunks(json: &str, bin: &[u8]) -> Vec<u8> {
        let mut json_bytes = json.as_bytes().to_vec();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin_bytes = bin.to_vec();
        while bin_bytes.len() % 4 != 0 {
            bin_bytes.push(0);
        }
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin_bytes.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&GLB_CHUNK_BIN.to_le_bytes());
        glb.extend_from_slice(&bin_bytes);
        glb
    }

    #[test]
    fn parse_interleaved_byte_stride_vertex_buffer() {
        // Pack POSITION (12B) + NORMAL (12B) + TEXCOORD_0 (8B) interleaved with byteStride = 32
        let verts: [([f32; 3], [f32; 3], [f32; 2]); 3] = [
            ([1.0, 2.0, 3.0], [0.0, 1.0, 0.0], [0.1, 0.2]),
            ([4.0, 5.0, 6.0], [1.0, 0.0, 0.0], [0.3, 0.4]),
            ([7.0, 8.0, 9.0], [0.0, 0.0, 1.0], [0.5, 0.6]),
        ];
        let mut bin = Vec::new();
        for &(p, n, uv) in &verts {
            for f in p {
                bin.extend_from_slice(&f.to_le_bytes());
            }
            for f in n {
                bin.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let vbuf_len = bin.len(); // 3 * 32 = 96
        let idx_off = bin.len();
        for idx in [0u16, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;

        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},",
                "\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
                "\"nodes\":[{{\"mesh\":0}}],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"TEXCOORD_0\":2}},\"indices\":3}}]}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[",
                    "{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":{},\"byteStride\":32}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}",
                "],",
                "\"accessors\":[",
                    "{{\"bufferView\":0,\"byteOffset\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":0,\"byteOffset\":12,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":0,\"byteOffset\":24,\"componentType\":5126,\"count\":3,\"type\":\"VEC2\"}},",
                    "{{\"bufferView\":1,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}}",
                "]}}"
            ),
            bin.len(),
            vbuf_len,
            idx_off,
            idx_len,
        );

        let glb = pack_glb_chunks(&json, &bin);
        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp)
            .expect("interleaved byteStride GLB should parse");
        assert_eq!(asset.positions.len(), 3);
        for (i, &(exp_p, exp_n, exp_uv)) in verts.iter().enumerate() {
            for k in 0..3 {
                assert!((asset.positions[i][k] - exp_p[k]).abs() < 1e-5);
                assert!((asset.normals[i][k] - exp_n[k]).abs() < 1e-5);
            }
            for k in 0..2 {
                assert!((asset.uvs[i][k] - exp_uv[k]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn parse_multi_node_hierarchy_trs_matrix_and_mirrored_scale() {
        // Single triangle in local space: (1,0,0), (2,0,0), (1,1,0) with normal (1,0,0)
        let pos: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 1.0, 0.0]];
        let nrm: [[f32; 3]; 3] = [[1.0, 0.0, 0.0]; 3];
        let mut bin = Vec::new();
        for p in &pos {
            for f in p {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let pos_len = bin.len();
        let nrm_off = bin.len();
        for n in &nrm {
            for f in n {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let nrm_len = bin.len() - nrm_off;
        let idx_off = bin.len();
        for idx in [0u16, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;

        // Node 0 (root): translation [10, 0, 0], rotation +90 deg around Z ([0, 0, 0.70710678, 0.70710678]), scale [2, 2, 2], children [1]
        // Node 1 (child): translation [0, 1, 0], mesh 0
        //   -> vertex (1,0,0) in local -> (1,1,0) in node0 local -> scaled (2,2,0) -> rotZ(+90) (-2,2,0) -> +[10,0,0] = (8, 2, 0)
        //   -> normal (1,0,0) rotated +90 deg around Z -> (0, 1, 0)
        // Node 2 (matrix node): explicit column-major matrix translating by [0, 5, 0] and scaling by 3 -> vertex (1,0,0) -> (3, 5, 0)
        // Node 3 (mirrored node): scale [-1, 1, 1], mesh 0 -> vertex (1,0,0) -> (-1,0,0), normal (1,0,0) -> (-1,0,0), winding flipped (0,2,1)
        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},",
                "\"scene\":0,\"scenes\":[{{\"nodes\":[0,2,3]}}],",
                "\"nodes\":[",
                    "{{\"translation\":[10,0,0],\"rotation\":[0,0,0.70710678,0.70710678],\"scale\":[2,2,2],\"children\":[1]}},",
                    "{{\"translation\":[0,1,0],\"mesh\":0}},",
                    "{{\"matrix\":[3,0,0,0, 0,3,0,0, 0,0,3,0, 0,5,0,1],\"mesh\":0}},",
                    "{{\"scale\":[-1,1,1],\"mesh\":0}}",
                "],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1}},\"indices\":2}}]}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[",
                    "{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}",
                "],",
                "\"accessors\":[",
                    "{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":1,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":2,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}}",
                "]}}"
            ),
            bin.len(),
            pos_len,
            nrm_off,
            nrm_len,
            idx_off,
            idx_len,
        );

        let glb = pack_glb_chunks(&json, &bin);
        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp)
            .expect("multi-node hierarchy GLB should parse");
        assert_eq!(asset.positions.len(), 9);
        assert_eq!(asset.indices.len(), 9);

        // Node 1 (child of rotated/scaled/translated root): vertex 0 == (8, 2, 0), normal == (0, 1, 0)
        assert!((asset.positions[0][0] - 8.0).abs() < 1e-3, "got {:?}", asset.positions[0]);
        assert!((asset.positions[0][1] - 2.0).abs() < 1e-3, "got {:?}", asset.positions[0]);
        assert!((asset.normals[0][0] - 0.0).abs() < 1e-3, "got {:?}", asset.normals[0]);
        assert!((asset.normals[0][1] - 1.0).abs() < 1e-3, "got {:?}", asset.normals[0]);

        // Node 2 (explicit matrix): vertex 3 == (3, 5, 0)
        assert!((asset.positions[3][0] - 3.0).abs() < 1e-3, "got {:?}", asset.positions[3]);
        assert!((asset.positions[3][1] - 5.0).abs() < 1e-3, "got {:?}", asset.positions[3]);

        // Node 3 (mirrored scale [-1,1,1]): vertex 6 == (-1, 0, 0), normal == (-1, 0, 0), winding flipped (6, 8, 7)
        assert!((asset.positions[6][0] - (-1.0)).abs() < 1e-3, "got {:?}", asset.positions[6]);
        assert!((asset.normals[6][0] - (-1.0)).abs() < 1e-3, "got {:?}", asset.normals[6]);
        assert_eq!(&asset.indices[6..9], &[6, 8, 7]);
    }
}
