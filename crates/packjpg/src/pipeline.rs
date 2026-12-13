use crate::bitops::ByteReader;
use crate::context::{CodecContext, CodecOptions, CustomSettings, PJG_MAGIC};
use crate::error::{CodecError, Format, StageId, WarningState};
use crate::jpeg_codec::{decode_jpeg, merge_jpeg, read_jpeg, recode_jpeg};
use crate::pjg_codec::{
    adapt_icos, check_range_and_build_zdst, pack_pjg, predict_dc, unpack_pjg, unpredict_dc,
};

/// Detects whether an input buffer begins with JPEG (`0xFF 0xD8`) or PJG (`"JS"`) magic bytes.
#[inline]
pub fn probe_format(input: &[u8]) -> Format {
    if input.len() < 2 {
        return Format::Unknown;
    }
    if input[0] == 0xFF && input[1] == 0xD8 {
        Format::Jpg
    } else if input[0] == PJG_MAGIC[0] && input[1] == PJG_MAGIC[1] {
        Format::Pjg
    } else {
        Format::Unknown
    }
}

#[inline]
fn check_stage_abort(warnings: &WarningState, ctx: &CodecContext) -> Result<(), CodecError> {
    if warnings.should_abort(ctx.settings.err_tol) {
        Err(warnings.clone().into_error())
    } else {
        Ok(())
    }
}

pub fn run_compress_pipeline(
    reader: &mut ByteReader<'_>,
    ctx: &mut CodecContext,
    warnings: &mut WarningState,
) -> Result<Vec<u8>, CodecError> {
    ctx.settings.validate(StageId::PackPjg)?;

    read_jpeg(
        reader,
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        &mut ctx.settings,
        warnings,
    )?;
    check_stage_abort(warnings, ctx)?;

    decode_jpeg(
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        ctx.settings.err_tol,
        warnings,
    )?;
    check_stage_abort(warnings, ctx)?;

    check_range_and_build_zdst(&ctx.geom, &mut ctx.coeffs)?;
    check_stage_abort(warnings, ctx)?;

    adapt_icos(&ctx.geom, &mut ctx.idct);
    predict_dc(&ctx.geom, &ctx.idct, &mut ctx.coeffs);

    let mut out = Vec::new();
    pack_pjg(&mut ctx.bufs, &ctx.geom, &mut ctx.coeffs, &ctx.settings, &mut out)?;
    check_stage_abort(warnings, ctx)?;

    Ok(out)
}

pub fn run_decompress_pipeline(
    reader: &mut ByteReader<'_>,
    ctx: &mut CodecContext,
    warnings: &mut WarningState,
) -> Result<Vec<u8>, CodecError> {
    unpack_pjg(
        reader,
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        &mut ctx.settings,
        warnings,
    )?;
    check_stage_abort(warnings, ctx)?;

    adapt_icos(&ctx.geom, &mut ctx.idct);
    unpredict_dc(&ctx.geom, &ctx.idct, &mut ctx.coeffs);

    recode_jpeg(
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &ctx.coeffs,
        warnings,
    )?;
    check_stage_abort(warnings, ctx)?;

    let mut out = Vec::new();
    merge_jpeg(&ctx.bufs, &mut out)?;
    check_stage_abort(warnings, ctx)?;

    Ok(out)
}

/// Output bytes together with non-fatal warnings and detected input format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertDetails {
    /// Encoded `.pjg` or reconstructed `.jpg` payload.
    pub output: Vec<u8>,
    /// Non-fatal warning message when `ErrorTolerance::Permissive` tolerated minor issues.
    pub warning: Option<String>,
    /// Detected source stream format (`Format::Jpg` or `Format::Pjg`).
    pub format: Format,
}

/// Auto-detects JPEG vs. PJG input and converts it in memory, returning [`ConvertDetails`].
pub fn convert_with_details(
    input: &[u8],
    opts: &CodecOptions,
) -> Result<ConvertDetails, CodecError> {
    if input.len() < 2 {
        return Err(CodecError::fatal(
            StageId::CheckFile,
            "input buffer too small",
        ));
    }

    let mut reader = ByteReader::new(input);
    let magic = reader.read_exact_slice(2).ok_or_else(|| {
        CodecError::fatal(StageId::CheckFile, "input buffer too small")
    })?;

    let format = if magic[0] == 0xFF && magic[1] == 0xD8 {
        Format::Jpg
    } else if magic[0] == PJG_MAGIC[0] && magic[1] == PJG_MAGIC[1] {
        Format::Pjg
    } else {
        return Err(CodecError::fatal(
            StageId::CheckFile,
            "filetype of input stream is unknown",
        ));
    };

    let mut ctx = CodecContext::new(opts);
    let mut warnings = WarningState::default();

    let output = match format {
        Format::Jpg => run_compress_pipeline(&mut reader, &mut ctx, &mut warnings)?,
        Format::Pjg => run_decompress_pipeline(&mut reader, &mut ctx, &mut warnings)?,
        Format::Unknown => unreachable!(),
    };

    Ok(ConvertDetails {
        output,
        warning: warnings.message,
        format,
    })
}

/// Converts JPEG <-> PJG and verifies round-trip bit-exactness (matching C++ `-ver` under `-d` and custom settings).
pub fn convert_verified(input: &[u8], opts: &CodecOptions) -> Result<ConvertDetails, CodecError> {
    if input.len() < 2 {
        return Err(CodecError::fatal(
            StageId::CheckFile,
            "input buffer too small",
        ));
    }

    let mut reader = ByteReader::new(input);
    let magic = reader.read_exact_slice(2).ok_or_else(|| {
        CodecError::fatal(StageId::CheckFile, "input buffer too small")
    })?;

    let format = if magic[0] == 0xFF && magic[1] == 0xD8 {
        Format::Jpg
    } else if magic[0] == PJG_MAGIC[0] && magic[1] == PJG_MAGIC[1] {
        Format::Pjg
    } else {
        return Err(CodecError::fatal(
            StageId::CheckFile,
            "filetype of input stream is unknown",
        ));
    };

    let mut ctx = CodecContext::new(opts);
    let mut warnings = WarningState::default();

    let output = match format {
        Format::Jpg => {
            let pjg = run_compress_pipeline(&mut reader, &mut ctx, &mut warnings)?;
            let ver_opts = CodecOptions {
                discard_meta: false,
                error_tolerance: opts.error_tolerance,
                custom_settings: None,
            };
            let rt_jpg = decompress(&pjg, &ver_opts)?;
            if opts.discard_meta {
                let mut expected_jpg = Vec::new();
                merge_jpeg(&ctx.bufs, &mut expected_jpg)?;
                if rt_jpg != expected_jpg {
                    return Err(CodecError::fatal(
                        StageId::None,
                        "verification failed (round-trip byte mismatch)",
                    ));
                }
            } else if rt_jpg != input {
                return Err(CodecError::fatal(
                    StageId::None,
                    "verification failed (round-trip byte mismatch)",
                ));
            }
            pjg
        }
        Format::Pjg => {
            let jpg = run_decompress_pipeline(&mut reader, &mut ctx, &mut warnings)?;
            let ver_custom = if ctx.settings.auto_set {
                None
            } else {
                Some(CustomSettings {
                    nois_trs: ctx.settings.nois_trs,
                    segm_cnt: ctx.settings.segm_cnt,
                })
            };
            let comp_opts = CodecOptions {
                discard_meta: false,
                error_tolerance: opts.error_tolerance,
                custom_settings: ver_custom,
            };
            let rt_pjg = compress(&jpg, &comp_opts)?;
            if opts.discard_meta {
                let rt_opts = CodecOptions {
                    discard_meta: false,
                    error_tolerance: opts.error_tolerance,
                    custom_settings: None,
                };
                let rt_jpg = decompress(&rt_pjg, &rt_opts)?;
                if rt_jpg != jpg {
                    return Err(CodecError::fatal(
                        StageId::None,
                        "verification failed (round-trip byte mismatch)",
                    ));
                }
            } else if rt_pjg != input {
                return Err(CodecError::fatal(
                    StageId::None,
                    "verification failed (round-trip byte mismatch)",
                ));
            }
            jpg
        }
        Format::Unknown => unreachable!(),
    };

    Ok(ConvertDetails {
        output,
        warning: warnings.message,
        format,
    })
}

/// Auto-detects JPEG vs. PJG input and converts it in memory.
pub fn convert(input: &[u8], opts: &CodecOptions) -> Result<Vec<u8>, CodecError> {
    convert_with_details(input, opts).map(|d| d.output)
}

/// Losslessly compresses a JPEG buffer (`0xFF 0xD8`) into a packJPG `.pjg` stream.
pub fn compress(jpeg: &[u8], opts: &CodecOptions) -> Result<Vec<u8>, CodecError> {
    if probe_format(jpeg) != Format::Jpg {
        return Err(CodecError::fatal(
            StageId::CheckFile,
            "compress() expects a JPEG input stream (0xFF 0xD8)",
        ));
    }
    convert(jpeg, opts)
}

/// Restores a packJPG `.pjg` stream (`"JS"`) back into its exact original JPEG bytes.
pub fn decompress(pjg: &[u8], opts: &CodecOptions) -> Result<Vec<u8>, CodecError> {
    if probe_format(pjg) != Format::Pjg {
        return Err(CodecError::fatal(
            StageId::CheckFile,
            "decompress() expects a PJG input stream ('JS')",
        ));
    }
    convert(pjg, opts)
}
