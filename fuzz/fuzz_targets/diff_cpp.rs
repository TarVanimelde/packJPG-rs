#![no_main]

use libfuzzer_sys::fuzz_target;
use packjpg::{convert, CodecOptions, ErrorTolerance};

fuzz_target!(|data: &[u8]| {
    if data.len() > (1 << 20) {
        return;
    }

    for (err_tol_num, err_tol) in [(1i32, ErrorTolerance::Strict), (2i32, ErrorTolerance::Permissive)] {
        let opts = CodecOptions {
            error_tolerance: err_tol,
            ..CodecOptions::default()
        };
        let rs = convert(data, &opts);
        let cpp = packjpg_cpp_oracle::convert(data, false, err_tol_num);
        assert_eq!(
            rs.is_ok(),
            cpp.ok,
            "ok mismatch at err_tol={err_tol_num}: rs={:?}, cpp={:?}",
            rs.as_ref().err(),
            cpp.err_msg
        );
        if let Ok(rs_bytes) = rs {
            assert_eq!(rs_bytes, cpp.data, "byte mismatch at err_tol={err_tol_num}");
        }
    }
});
