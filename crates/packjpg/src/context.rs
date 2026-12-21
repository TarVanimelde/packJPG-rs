use crate::error::{CodecError, ErrorTolerance, StageId};
use crate::math::{b_short, max_v};
use crate::tables::STD_HUFF_TABLES;

pub const PJG_MAGIC: [u8; 2] = *b"JS";
pub const APP_VERSION: u8 = 25;
pub const APP_NAME: &str = "packjpg";

pub const LEADING_RST_SENTINEL: u32 = u32::MAX;
pub const MAX_HUFF_BYTES: usize = 512 << 20;
pub const MAX_MERGED_JPEG_BYTES: usize = MAX_HUFF_BYTES + (128 << 20);
pub const MAX_RST_ENTRIES: usize = MAX_HUFF_BYTES / std::mem::size_of::<u32>();

#[inline]
pub fn try_zeroed_vec<T: Clone + Default>(len: usize) -> Result<Vec<T>, CodecError> {
    let mut v = Vec::new();
    if len > 0 {
        v.try_reserve_exact(len)
            .map_err(|_| CodecError::OutOfMemory)?;
        v.resize(len, T::default());
    }
    Ok(v)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JpegType {
    #[default]
    Unknown = 0,
    Sequential = 1,
    Progressive = 2,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ComponentInfo {
    pub qtable_idx: Option<u8>,
    pub huffdc: usize,
    pub huffac: usize,
    /// Horizontal sampling factor (`H_i`, corresponds to C++ `sfv`).
    pub h_samp: usize,
    /// Vertical sampling factor (`V_i`, corresponds to C++ `sfh`).
    pub v_samp: usize,
    pub mbs: usize,
    pub bcv: usize,
    pub bch: usize,
    pub bc: usize,
    pub ncv: usize,
    pub nch: usize,
    pub nc: usize,
    pub sid: usize,
    pub jid: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct HuffCodes {
    pub cval: [u16; 256],
    pub clen: [u16; 256],
    pub max_eobrun: u16,
}

impl Default for HuffCodes {
    fn default() -> Self {
        Self {
            cval: [0; 256],
            clen: [0; 256],
            max_eobrun: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HuffTree {
    pub l: [u16; 512],
    pub r: [u16; 512],
    pub lut_sym: [u8; 512],
    pub lut_len: [u8; 512],
}

impl Default for HuffTree {
    fn default() -> Self {
        Self {
            l: [0; 512],
            r: [0; 512],
            lut_sym: [0; 512],
            lut_len: [0; 512],
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct DecodeHuffTables {
    pub trees: [[HuffTree; 4]; 2],
    pub max_eobrun: [[u16; 4]; 2],
    pub eob_mask: [u16; 4],
    pub htset: [[bool; 4]; 2],
}

#[derive(Debug, Default, Clone)]
pub struct EncodeHuffTables {
    pub codes: [[HuffCodes; 4]; 2],
    pub htset: [[bool; 4]; 2],
}

#[derive(Debug, Clone)]
pub struct JpegBuffers {
    pub hdrdata: Vec<u8>,
    pub huffdata: Vec<u8>,
    pub grbgdata: Vec<u8>,
    pub rstp: Vec<u32>,
    pub scan_rst_end: Vec<u32>,
    pub scnp: Vec<u32>,
    pub rst_err: Vec<u8>,
    pub has_rst_err: bool,
    pub rstc: usize,
    pub scnc: usize,
    pub padbit: i8,
}

impl Default for JpegBuffers {
    fn default() -> Self {
        Self {
            hdrdata: Vec::new(),
            huffdata: Vec::new(),
            grbgdata: Vec::new(),
            rstp: Vec::new(),
            scan_rst_end: Vec::new(),
            scnp: Vec::new(),
            rst_err: Vec::new(),
            has_rst_err: false,
            rstc: 0,
            scnc: 0,
            padbit: -1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageGeometry {
    pub qtables: [[u16; 64]; 4],
    pub cmp_qtables: Vec<u16>,
    pub cmpnfo: [ComponentInfo; 4],
    pub cmpc: usize,
    pub imgwidth: usize,
    pub imgheight: usize,
    /// Maximum vertical sampling factor (`max(V_i)`, corresponds to C++ `sfhm`).
    pub max_v_samp: usize,
    /// Maximum horizontal sampling factor (`max(H_i)`, corresponds to C++ `sfvm`).
    pub max_h_samp: usize,
    pub mcuv: usize,
    pub mcuh: usize,
    pub mcuc: usize,
    pub jpegtype: JpegType,
}

impl Default for ImageGeometry {
    fn default() -> Self {
        Self {
            qtables: [[0; 64]; 4],
            cmp_qtables: Vec::new(),
            cmpnfo: std::array::from_fn(|_| ComponentInfo::default()),
            cmpc: 0,
            imgwidth: 0,
            imgheight: 0,
            max_v_samp: 0,
            max_h_samp: 0,
            mcuv: 0,
            mcuh: 0,
            mcuc: 0,
            jpegtype: JpegType::default(),
        }
    }
}

impl ImageGeometry {
    #[inline(never)]
    pub fn quant(&self, cmp: usize, bp: usize) -> u16 {
        if !self.cmp_qtables.is_empty() {
            self.cmp_qtables[cmp * 64 + bp]
        } else {
            let qidx = self.cmpnfo[cmp].qtable_idx.unwrap_or(0) as usize;
            self.qtables[qidx][bp]
        }
    }

    pub fn max_v(&self, cmp: usize, bp: usize) -> i32 {
        max_v(self.quant(cmp, bp), bp)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ScanParams {
    pub cs_cmpc: usize,
    pub cs_cmp: [usize; 4],
    pub cs_from: usize,
    pub cs_to: usize,
    pub cs_sah: u8,
    pub cs_sal: u8,
    pub rsti: usize,
}

#[inline(always)]
pub const fn compute_band_stride(bc: usize) -> usize {
    if bc >= 512 && bc <= usize::MAX / 2 && ((bc * 2) & 0x01FF) == 0 {
        if bc <= usize::MAX - 96 {
            bc + 96
        } else {
            bc
        }
    } else {
        bc
    }
}

#[derive(Debug, Clone)]
pub struct CoeffStorage {
    pub colldata: [Vec<i16>; 4],
    pub band_stride: [usize; 4],
    pub zdstdata: [Vec<u8>; 4],
    pub eobxhigh: [Vec<u8>; 4],
    pub eobyhigh: [Vec<u8>; 4],
    pub zdstxlow: [Vec<u8>; 4],
    pub zdstylow: [Vec<u8>; 4],
    pub zsrtscan: [[u8; 64]; 4],
    pub zdist: [[u32; 64]; 4],
    pub zdist_valid: bool,
}

impl Default for CoeffStorage {
    fn default() -> Self {
        Self {
            colldata: std::array::from_fn(|_| Vec::new()),
            band_stride: [0; 4],
            zdstdata: std::array::from_fn(|_| Vec::new()),
            eobxhigh: std::array::from_fn(|_| Vec::new()),
            eobyhigh: std::array::from_fn(|_| Vec::new()),
            zdstxlow: std::array::from_fn(|_| Vec::new()),
            zdstylow: std::array::from_fn(|_| Vec::new()),
            zsrtscan: [[0; 64]; 4],
            zdist: [[0; 64]; 4],
            zdist_valid: false,
        }
    }
}

impl CoeffStorage {
    #[inline(always)]
    pub const fn band_stride(&self, cmp: usize, bc: usize) -> usize {
        let s = self.band_stride[cmp];
        if s == 0 { bc } else { s }
    }

    #[inline(always)]
    pub fn band(&self, cmp: usize, bpos: usize, bc: usize) -> &[i16] {
        let start = bpos * self.band_stride(cmp, bc);
        &self.colldata[cmp][start..start + bc]
    }

    #[inline(always)]
    pub fn band_mut(&mut self, cmp: usize, bpos: usize, bc: usize) -> &mut [i16] {
        let start = bpos * self.band_stride(cmp, bc);
        &mut self.colldata[cmp][start..start + bc]
    }

    #[inline(always)]
    pub fn split_band_and_higher(&mut self, cmp: usize, bpos: usize, bc: usize) -> (&mut [i16], &[i16]) {
        let stride = self.band_stride(cmp, bc);
        let split = (bpos + 1) * stride;
        let (lo, hi) = self.colldata[cmp].split_at_mut(split);
        let start = bpos * stride;
        (&mut lo[start..start + bc], hi)
    }
}

#[derive(Debug, Default, Clone)]
pub struct IdctTables {
    /// `[cmp][ix/iy in {0, 7}][k in 0..8]` — exploits row-7 odd-sign symmetry & keeps only active rows.
    pub adpt_idct_1x8_r0: [[i32; 8]; 4],
    pub adpt_idct_1x8_r7: [[i32; 8]; 4],
    pub adpt_idct_8x1_r0: [[i32; 8]; 4],
    pub adpt_idct_8x1_r7: [[i32; 8]; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomSettings {
    pub nois_trs: [u8; 4],
    pub segm_cnt: [u8; 4],
}

impl CustomSettings {
    pub fn validate(&self, stage: StageId) -> Result<(), CodecError> {
        if self.nois_trs.iter().all(|&v| v <= 10)
            && self.segm_cnt.iter().all(|&v| (1..=49).contains(&v))
        {
            Ok(())
        } else {
            Err(CodecError::fatal(stage, "invalid compression settings"))
        }
    }
}

impl Default for CustomSettings {
    fn default() -> Self {
        Self {
            nois_trs: [6; 4],
            segm_cnt: [10; 4],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodecOptions {
    pub discard_meta: bool,
    pub error_tolerance: ErrorTolerance,
    pub custom_settings: Option<CustomSettings>,
}

impl Default for CodecOptions {
    fn default() -> Self {
        Self {
            discard_meta: false,
            error_tolerance: ErrorTolerance::Strict,
            custom_settings: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CodecSettings {
    pub err_tol: ErrorTolerance,
    pub disc_meta: bool,
    pub auto_set: bool,
    pub nois_trs: [u8; 4],
    pub segm_cnt: [u8; 4],
}

impl CodecSettings {
    pub fn validate(&self, stage: StageId) -> Result<(), CodecError> {
        if self.auto_set
            || (self.nois_trs.iter().all(|&v| v <= 10)
                && self.segm_cnt.iter().all(|&v| (1..=49).contains(&v)))
        {
            Ok(())
        } else {
            Err(CodecError::fatal(stage, "invalid compression settings"))
        }
    }
}

impl From<&CodecOptions> for CodecSettings {
    fn from(opts: &CodecOptions) -> Self {
        match opts.custom_settings {
            Some(c) => Self {
                err_tol: opts.error_tolerance,
                disc_meta: opts.discard_meta,
                auto_set: false,
                nois_trs: c.nois_trs,
                segm_cnt: c.segm_cnt,
            },
            None => Self {
                err_tol: opts.error_tolerance,
                disc_meta: opts.discard_meta,
                auto_set: true,
                nois_trs: [6; 4],
                segm_cnt: [10; 4],
            },
        }
    }
}

pub struct CodecContext {
    pub bufs: JpegBuffers,
    pub geom: ImageGeometry,
    pub scan: ScanParams,
    pub coeffs: CoeffStorage,
    pub idct: IdctTables,
    pub settings: CodecSettings,
}

impl CodecContext {
    pub fn new(opts: &CodecOptions) -> Self {
        Self {
            bufs: JpegBuffers {
                padbit: -1,
                ..JpegBuffers::default()
            },
            geom: ImageGeometry::default(),
            scan: ScanParams::default(),
            coeffs: CoeffStorage::default(),
            idct: IdctTables::default(),
            settings: CodecSettings::from(opts),
        }
    }
}

#[inline]
pub fn read_header_segment(hdrdata: &[u8], hpos: usize) -> Result<(u8, usize), CodecError> {
    let hdrs = hdrdata.len();
    if hpos > hdrs || hdrs - hpos < 4 {
        return Err(CodecError::fatal(
            StageId::None,
            "unexpected end of header data",
        ));
    }
    if hdrdata[hpos] != 0xFF {
        return Err(CodecError::fatal(
            StageId::None,
            "invalid marker prefix in header data",
        ));
    }
    let seg_type = hdrdata[hpos + 1];
    let len = 2usize + usize::from(b_short(hdrdata[hpos + 2], hdrdata[hpos + 3]));
    if len < 4 || len > hdrs - hpos {
        return Err(CodecError::fatal(
            StageId::None,
            "unexpected end of header data",
        ));
    }
    Ok((seg_type, len))
}

#[inline]
pub fn std_huff_table(idx: usize) -> &'static [u8] {
    STD_HUFF_TABLES[idx]
}
