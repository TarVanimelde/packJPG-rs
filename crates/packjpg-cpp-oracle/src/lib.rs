use std::ffi::CStr;
use std::os::raw::{c_char, c_int};

extern "C" {
    fn oracle_convert(
        in_ptr: *const u8,
        in_len: usize,
        discard_meta: c_int,
        err_tol: c_int,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
        out_errlevel: *mut c_int,
        err_buf: *mut c_char,
        err_buf_len: usize,
    ) -> c_int;

    fn oracle_compress_custom(
        in_ptr: *const u8,
        in_len: usize,
        nois_trs_4: *const u8,
        segm_cnt_4: *const u8,
        discard_meta: c_int,
        err_tol: c_int,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
        out_errlevel: *mut c_int,
        err_buf: *mut c_char,
        err_buf_len: usize,
    ) -> c_int;

    fn oracle_free(ptr: *mut u8);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OracleResult {
    pub ok: bool,
    pub errorlevel: i32,
    pub data: Vec<u8>,
    pub err_msg: String,
}

pub fn convert(input: &[u8], discard_meta: bool, err_tol: i32) -> OracleResult {
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let mut errlevel: c_int = 2;
    let mut err_buf = [0 as c_char; 512];

    let in_ptr = if input.is_empty() {
        std::ptr::NonNull::<u8>::dangling().as_ptr()
    } else {
        input.as_ptr()
    };

    let rc = unsafe {
        oracle_convert(
            in_ptr,
            input.len(),
            c_int::from(discard_meta),
            err_tol as c_int,
            &mut out_ptr,
            &mut out_len,
            &mut errlevel,
            err_buf.as_mut_ptr(),
            err_buf.len(),
        )
    };

    let data = if !out_ptr.is_null() {
        let slice = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
        let vec = slice.to_vec();
        unsafe { oracle_free(out_ptr) };
        vec
    } else {
        Vec::new()
    };

    let err_msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();

    OracleResult {
        ok: rc == 1,
        errorlevel: errlevel as i32,
        data,
        err_msg,
    }
}

pub fn compress_custom(
    input: &[u8],
    nois_trs: [u8; 4],
    segm_cnt: [u8; 4],
    discard_meta: bool,
    err_tol: i32,
) -> OracleResult {
    if !nois_trs.iter().all(|&v| v <= 10) || !segm_cnt.iter().all(|&v| (1..=49).contains(&v)) {
        return OracleResult {
            ok: false,
            errorlevel: 2,
            data: Vec::new(),
            err_msg: "invalid compression settings".to_string(),
        };
    }
    if input.len() < 2 || input[0] != 0xFF || input[1] != 0xD8 {
        return OracleResult {
            ok: false,
            errorlevel: 2,
            data: Vec::new(),
            err_msg: "compress_custom expects a JPEG input stream".to_string(),
        };
    }

    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let mut errlevel: c_int = 2;
    let mut err_buf = [0 as c_char; 512];

    let in_ptr = input.as_ptr();

    let rc = unsafe {
        oracle_compress_custom(
            in_ptr,
            input.len(),
            nois_trs.as_ptr(),
            segm_cnt.as_ptr(),
            c_int::from(discard_meta),
            err_tol as c_int,
            &mut out_ptr,
            &mut out_len,
            &mut errlevel,
            err_buf.as_mut_ptr(),
            err_buf.len(),
        )
    };

    let data = if !out_ptr.is_null() {
        let slice = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
        let vec = slice.to_vec();
        unsafe { oracle_free(out_ptr) };
        vec
    } else {
        Vec::new()
    };

    let err_msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();

    OracleResult {
        ok: rc == 1,
        errorlevel: errlevel as i32,
        data,
        err_msg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oracle_links_and_rejects_empty() {
        let res = convert(&[], false, 1);
        assert!(!res.ok);
        assert_eq!(res.errorlevel, 2);
        assert!(!res.err_msg.is_empty());
    }

    #[test]
    fn compress_custom_rejects_invalid_settings_without_ub() {
        let valid_jpg = [
            0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00,
            16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16,
            16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16,
            16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16,
            16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16,
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
            0xFF, 0xC4, 0x00, 0x1F, 0x00,
            0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
            0xFF, 0xC4, 0x00, 0x14, 0x10,
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00,
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
            0x1F, 0xFF, 0xD9,
        ];
        for (nois_trs, segm_cnt) in [
            ([32, 6, 6, 6], [10, 10, 10, 10]),
            ([11, 6, 6, 6], [10, 10, 10, 10]),
            ([6, 6, 6, 6], [0, 10, 10, 10]),
            ([6, 6, 6, 6], [50, 10, 10, 10]),
            ([6, 6, 6, 6], [10, 255, 10, 10]),
        ] {
            let res = compress_custom(&valid_jpg, nois_trs, segm_cnt, false, 1);
            assert!(!res.ok);
            assert_eq!(res.errorlevel, 2);
            assert!(res.data.is_empty());
        }
        let non_jpg = compress_custom(b"JS\x19\x00", [6; 4], [10; 4], false, 1);
        assert!(!non_jpg.ok);
        assert_eq!(non_jpg.errorlevel, 2);
    }
}
