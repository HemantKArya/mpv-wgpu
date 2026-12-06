use crate::types::*;

#[derive(Copy, Clone, Debug)]
pub struct Mat3(pub [[f32; 3]; 3]);

impl Mat3 {
    pub const IDENTITY: Self = Self([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);

    pub fn mul_mat(self, rhs: Self) -> Self {
        let mut out = [[0.0f32; 3]; 3];
        for r in 0..3 {
            for c in 0..3 {
                out[r][c] =
                    self.0[r][0] * rhs.0[0][c] + self.0[r][1] * rhs.0[1][c] + self.0[r][2] * rhs.0[2][c];
            }
        }
        Self(out)
    }

    pub fn invert(self) -> Self {
        let m = self.0;
        let a = m[1][1] * m[2][2] - m[1][2] * m[2][1];
        let b = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
        let c = m[1][0] * m[2][1] - m[1][1] * m[2][0];
        let d = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
        let e = m[0][0] * m[2][2] - m[0][2] * m[2][0];
        let f = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);
        let g = m[0][1] * m[1][2] - m[0][2] * m[1][1];
        let h = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
        let i = m[0][0] * m[1][1] - m[0][1] * m[1][0];
        let det = m[0][0] * a + m[0][1] * b + m[0][2] * c;
        if det.abs() < 1e-12 {
            return Self::IDENTITY;
        }
        let inv = 1.0 / det;
        Self([
            [a * inv, d * inv, g * inv],
            [b * inv, e * inv, h * inv],
            [c * inv, f * inv, i * inv],
        ])
    }

    /// Column-major 4x4 padded for WGSL `mat4x4<f32>` / `[vec4<f32>; 3]`
    pub fn to_wgsl_cols_vec4(self) -> [[f32; 4]; 3] {
        [
            [self.0[0][0], self.0[1][0], self.0[2][0], 0.0],
            [self.0[0][1], self.0[1][1], self.0[2][1], 0.0],
            [self.0[0][2], self.0[1][2], self.0[2][2], 0.0],
        ]
    }
}

pub fn infer_matrix(cs: &MpvWgpuColorSpace, fmt: MpvWgpuPixelFormat, width: u32, height: u32) -> MpvWgpuColorMatrix {
    if fmt.is_rgb() {
        return MpvWgpuColorMatrix::Rgb;
    }
    if cs.matrix != MpvWgpuColorMatrix::Auto {
        return cs.matrix;
    }
    if cs.primaries == MpvWgpuColorPrimaries::Bt2020 {
        return MpvWgpuColorMatrix::Bt2020Ncl;
    }
    if width >= 1280 || height > 576 {
        MpvWgpuColorMatrix::Bt709
    } else {
        MpvWgpuColorMatrix::Bt601
    }
}

pub fn infer_primaries(cs: &MpvWgpuColorSpace, width: u32, height: u32) -> MpvWgpuColorPrimaries {
    if cs.primaries != MpvWgpuColorPrimaries::Auto {
        return cs.primaries;
    }
    if matches!(cs.transfer, MpvWgpuTransfer::Pq | MpvWgpuTransfer::Hlg) {
        return MpvWgpuColorPrimaries::Bt2020;
    }
    if width >= 1280 || height > 576 {
        MpvWgpuColorPrimaries::Bt709
    } else if height == 576 {
        MpvWgpuColorPrimaries::Bt601_625
    } else {
        MpvWgpuColorPrimaries::Bt601_525
    }
}

pub fn infer_transfer(cs: &MpvWgpuColorSpace) -> MpvWgpuTransfer {
    if cs.transfer != MpvWgpuTransfer::Auto {
        return cs.transfer;
    }
    MpvWgpuTransfer::Bt1886
}

fn primaries_xy(p: MpvWgpuColorPrimaries) -> ([f32; 2], [f32; 2], [f32; 2], [f32; 2]) {
    let d65 = [0.3127, 0.3290];
    match p {
        MpvWgpuColorPrimaries::Bt601_525 => ([0.630, 0.340], [0.310, 0.595], [0.155, 0.070], d65),
        MpvWgpuColorPrimaries::Bt601_625 => ([0.640, 0.330], [0.290, 0.600], [0.150, 0.060], d65),
        MpvWgpuColorPrimaries::Bt2020 => ([0.708, 0.292], [0.170, 0.797], [0.131, 0.046], d65),
        MpvWgpuColorPrimaries::DisplayP3 => ([0.680, 0.320], [0.265, 0.690], [0.150, 0.060], d65),
        MpvWgpuColorPrimaries::Auto | MpvWgpuColorPrimaries::Bt709 | MpvWgpuColorPrimaries::Srgb => {
            ([0.640, 0.330], [0.300, 0.600], [0.150, 0.060], d65)
        }
    }
}

fn rgb_to_xyz_matrix(p: MpvWgpuColorPrimaries) -> Mat3 {
    let (r, g, b, w) = primaries_xy(p);
    let m = Mat3([
        [r[0] / r[1], g[0] / g[1], b[0] / b[1]],
        [1.0, 1.0, 1.0],
        [(1.0 - r[0] - r[1]) / r[1], (1.0 - g[0] - g[1]) / g[1], (1.0 - b[0] - b[1]) / b[1]],
    ]);
    let inv = m.invert();
    let wx = w[0] / w[1];
    let wy = 1.0;
    let wz = (1.0 - w[0] - w[1]) / w[1];
    let sr = inv.0[0][0] * wx + inv.0[0][1] * wy + inv.0[0][2] * wz;
    let sg = inv.0[1][0] * wx + inv.0[1][1] * wy + inv.0[1][2] * wz;
    let sb = inv.0[2][0] * wx + inv.0[2][1] * wy + inv.0[2][2] * wz;
    Mat3([
        [m.0[0][0] * sr, m.0[0][1] * sg, m.0[0][2] * sb],
        [m.0[1][0] * sr, m.0[1][1] * sg, m.0[1][2] * sb],
        [m.0[2][0] * sr, m.0[2][1] * sg, m.0[2][2] * sb],
    ])
}

pub fn gamut_conversion_matrix(src: MpvWgpuColorPrimaries, dst: MpvWgpuColorPrimaries) -> Mat3 {
    if src == dst {
        return Mat3::IDENTITY;
    }
    let src_xyz = rgb_to_xyz_matrix(src);
    let dst_xyz = rgb_to_xyz_matrix(dst);
    dst_xyz.invert().mul_mat(src_xyz)
}

/// Returns (ycbcr_matrix_3x3, ycbcr_offset_vec3, component_scale)
/// Transforms raw normalized plane sample `[0..1]` into RGB `[0..1]`.
pub fn build_color_matrix_and_offset(
    fmt: MpvWgpuPixelFormat,
    cs: &MpvWgpuColorSpace,
    eq: &MpvWgpuEqualizer,
    width: u32,
    height: u32,
) -> (Mat3, [f32; 3], f32) {
    // Component scaling factor so LSB-packed 10/12-bit planar formats normalize to [0, 1]
    let comp_scale = match fmt {
        MpvWgpuPixelFormat::Yuv420p10 | MpvWgpuPixelFormat::Yuv422p10 | MpvWgpuPixelFormat::Yuv444p10 => {
            65535.0 / 1023.0
        }
        MpvWgpuPixelFormat::Yuv420p12 => 65535.0 / 4095.0,
        MpvWgpuPixelFormat::P010 => 65535.0 / 65472.0,
        _ => 1.0,
    };

    let matrix = infer_matrix(cs, fmt, width, height);
    let bit_depth = if cs.bit_depth >= 8 { cs.bit_depth } else { fmt.bit_depth() };
    let depth_div = ((1u32 << bit_depth.min(16)) - 1) as f32;
    let shift = 1u32 << (bit_depth.saturating_sub(8)).min(8);

    let (y_min, y_max, c_min, c_max, c_mid) = match cs.levels {
        MpvWgpuColorLevels::Full => (0.0, 1.0, 0.0, 1.0, 128.0 * (shift as f32) / depth_div),
        MpvWgpuColorLevels::Limited => (
            (16.0 * (shift as f32)) / depth_div,
            (235.0 * (shift as f32)) / depth_div,
            (16.0 * (shift as f32)) / depth_div,
            (240.0 * (shift as f32)) / depth_div,
            (128.0 * (shift as f32)) / depth_div,
        ),
    };

    let (kr, kb) = match matrix {
        MpvWgpuColorMatrix::Bt601 => (0.299f32, 0.114f32),
        MpvWgpuColorMatrix::Bt2020Ncl | MpvWgpuColorMatrix::Bt2020Cl => (0.2627, 0.0593),
        MpvWgpuColorMatrix::Smpte240m => (0.212, 0.087),
        MpvWgpuColorMatrix::Rgb | MpvWgpuColorMatrix::Xyz => {
            // Identity RGB with equalizer
            let eq_mat = equalizer_matrix(eq);
            let off = [eq.brightness, eq.brightness, eq.brightness];
            return (eq_mat, off, comp_scale);
        }
        MpvWgpuColorMatrix::Auto | MpvWgpuColorMatrix::Bt709 => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;

    // Base YCbCr -> RGB (full-range normalized Y in [0,1], Cb/Cr in [-0.5, 0.5])
    let base = Mat3([
        [1.0, 0.0, 2.0 * (1.0 - kr)],
        [1.0, -2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg],
        [1.0, 2.0 * (1.0 - kb), 0.0],
    ]);

    let y_scale = 1.0 / (y_max - y_min);
    let c_scale = 1.0 / (c_max - c_min);
    let range_mat = Mat3([
        [y_scale, 0.0, 0.0],
        [0.0, c_scale, 0.0],
        [0.0, 0.0, c_scale],
    ]);

    let eq_mat = equalizer_matrix(eq);
    let full_mat = eq_mat.mul_mat(base.mul_mat(range_mat));

    // Offset in input domain: -[y_min, c_mid, c_mid]
    let d0 = -y_min;
    let d1 = -c_mid;
    let d2 = -c_mid;
    let off = [
        full_mat.0[0][0] * d0 + full_mat.0[0][1] * d1 + full_mat.0[0][2] * d2 + eq.brightness,
        full_mat.0[1][0] * d0 + full_mat.0[1][1] * d1 + full_mat.0[1][2] * d2 + eq.brightness,
        full_mat.0[2][0] * d0 + full_mat.0[2][1] * d1 + full_mat.0[2][2] * d2 + eq.brightness,
    ];

    (full_mat, off, comp_scale)
}

fn equalizer_matrix(eq: &MpvWgpuEqualizer) -> Mat3 {
    let c = eq.contrast;
    let s = eq.saturation * c;
    let hue = eq.hue * std::f32::consts::PI;
    let cos_h = hue.cos();
    let sin_h = hue.sin();

    // Luma-preserving saturation + hue rotation in RGB space
    let rw = 0.2126f32;
    let gw = 0.7152f32;
    let bw = 0.0722f32;

    let sat_mat = Mat3([
        [rw * (c - s) + s, gw * (c - s), bw * (c - s)],
        [rw * (c - s), gw * (c - s) + s, bw * (c - s)],
        [rw * (c - s), gw * (c - s), bw * (c - s) + s],
    ]);

    // Hue rotation around (1, 1, 1) axis
    let k = 1.0 / 3.0;
    let sq = (1.0 / 3.0f32).sqrt();
    let hue_mat = Mat3([
        [
            cos_h + k * (1.0 - cos_h),
            k * (1.0 - cos_h) - sq * sin_h,
            k * (1.0 - cos_h) + sq * sin_h,
        ],
        [
            k * (1.0 - cos_h) + sq * sin_h,
            cos_h + k * (1.0 - cos_h),
            k * (1.0 - cos_h) - sq * sin_h,
        ],
        [
            k * (1.0 - cos_h) - sq * sin_h,
            k * (1.0 - cos_h) + sq * sin_h,
            cos_h + k * (1.0 - cos_h),
        ],
    ]);

    hue_mat.mul_mat(sat_mat)
}
