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
}
