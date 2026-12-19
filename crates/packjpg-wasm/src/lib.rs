#![forbid(unsafe_code)]

use packjpg::{CodecOptions, ErrorTolerance, Format};
use wasm_bindgen::prelude::*;

fn copy_input(input: &js_sys::Uint8Array) -> Result<Vec<u8>, JsError> {
    let len = usize::try_from(input.length())
        .map_err(|_| JsError::new("input exceeds addressable WebAssembly memory"))?;
    if len == 0 {
        return Ok(Vec::new());
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(len)
        .map_err(|_| JsError::new("out of memory error"))?;
    buf.resize(len, 0);
    if usize::try_from(input.length()).ok() != Some(len) {
        return Err(JsError::new(
            "input buffer changed size or was detached during allocation",
        ));
    }
    input.copy_to(&mut buf);
    Ok(buf)
}

fn parse_options(discard_meta: bool, err_tol: i32) -> Result<CodecOptions, JsError> {
    let error_tolerance = match err_tol {
        1 => ErrorTolerance::Strict,
        2 => ErrorTolerance::Permissive,
        _ => {
            return Err(JsError::new(
                "invalid error tolerance: expected 1 (strict) or 2 (permissive)",
            ))
        }
    };
    Ok(CodecOptions {
        discard_meta,
        error_tolerance,
        custom_settings: None,
    })
}

#[wasm_bindgen]
pub fn version() -> String {
    packjpg::VERSION.to_string()
}

#[wasm_bindgen]
pub fn probe_format(input: &js_sys::Uint8Array) -> String {
    if input.length() < 2 {
        return "unknown".to_string();
    }
    let header = [input.get_index(0), input.get_index(1)];
    match packjpg::probe_format(&header) {
        Format::Jpg => "jpg",
        Format::Pjg => "pjg",
        Format::Unknown => "unknown",
    }
    .to_string()
}

#[wasm_bindgen]
pub fn convert(
    input: &js_sys::Uint8Array,
    discard_meta: bool,
    err_tol: i32,
) -> Result<js_sys::Uint8Array, JsError> {
    let opts = parse_options(discard_meta, err_tol)?;
    let bytes = copy_input(input)?;
    let out = packjpg::convert(&bytes, &opts).map_err(|e| JsError::new(&e.to_string()))?;
    Ok(js_sys::Uint8Array::from(out.as_slice()))
}

#[wasm_bindgen]
pub fn compress(
    input: &js_sys::Uint8Array,
    discard_meta: bool,
    err_tol: i32,
) -> Result<js_sys::Uint8Array, JsError> {
    let opts = parse_options(discard_meta, err_tol)?;
    let bytes = copy_input(input)?;
    let out = packjpg::compress(&bytes, &opts).map_err(|e| JsError::new(&e.to_string()))?;
    Ok(js_sys::Uint8Array::from(out.as_slice()))
}

#[wasm_bindgen]
pub fn decompress(
    input: &js_sys::Uint8Array,
    discard_meta: bool,
    err_tol: i32,
) -> Result<js_sys::Uint8Array, JsError> {
    let opts = parse_options(discard_meta, err_tol)?;
    let bytes = copy_input(input)?;
    let out = packjpg::decompress(&bytes, &opts).map_err(|e| JsError::new(&e.to_string()))?;
    Ok(js_sys::Uint8Array::from(out.as_slice()))
}
