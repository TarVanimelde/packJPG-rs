use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=PACKJPG_CPP_DIR");
    println!("cargo:rerun-if-changed=cpp/oracle_bridge.cpp");

    let cpp_dir = env::var("PACKJPG_CPP_DIR").expect(
        "PACKJPG_CPP_DIR must be set to the root of the C++ packJPG repository to build packjpg-cpp-oracle",
    );
    let source_dir = PathBuf::from(&cpp_dir).join("source");
    assert!(
        source_dir.is_dir(),
        "PACKJPG_CPP_DIR/source does not exist: {}",
        source_dir.display()
    );

    let cpp_files = [
        "aricoder.cpp",
        "bitops.cpp",
        "codec_pipeline.cpp",
        "jpeg_codec.cpp",
        "pjg_codec.cpp",
    ];
    let headers = [
        "aricoder.h",
        "bitops.h",
        "codec_context.h",
        "codec_pipeline.h",
        "dct8x8.h",
        "jpeg_codec.h",
        "path_utils.h",
        "pjg_codec.h",
        "pjpgtbl.h",
    ];

    for h in headers {
        println!("cargo:rerun-if-changed={}", source_dir.join(h).display());
    }

    let mut build = cc::Build::new();
    build.cpp(true).std("c++17").include(&source_dir);

    for f in cpp_files {
        let p = source_dir.join(f);
        println!("cargo:rerun-if-changed={}", p.display());
        build.file(p);
    }

    build.file("cpp/oracle_bridge.cpp");

    if build.get_compiler().is_like_msvc() {
        build.flag("/EHsc");
    } else {
        build.flag_if_supported("-Wall");
        build.flag_if_supported("-fno-fast-math");
        // Upstream C++ v2.5n writes `ctx.rstp[ctx.rstc] = hufs` at jpeg_codec.cpp:1496
        // into reserved capacity slack (`reserve(... + 1)`), which trips GCC 15+
        // libstdc++ `_GLIBCXX_ASSERTIONS` in unoptimized (`-O0`) builds.
        build.flag_if_supported("-U_GLIBCXX_ASSERTIONS");
        build.define("_GLIBCXX_NO_ASSERTIONS", None);
    }

    build.compile("packjpg_cpp_oracle");
}
