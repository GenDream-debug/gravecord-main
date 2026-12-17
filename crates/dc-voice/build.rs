fn main() {
    let root = "vendor/rnnoise-0.2";
    println!("cargo:rerun-if-changed=vendor");
    let mut build = cc::Build::new();
    build
        .include("vendor/compat")
        .include(format!("{root}/include"))
        .include(format!("{root}/src"))
        .define("RNNOISE_BUILD", None)
        .define("_USE_MATH_DEFINES", None)
        .define("_CRT_SECURE_NO_WARNINGS", None)
        .opt_level(2);
    if build.get_compiler().is_like_msvc() {
        build
            .flag("/std:c11")
            .flag("/wd4305")
            .flag("/wd4244")
            .define("restrict", "__restrict");
    }
    // Upstream Makefile.am's baseline sources only. No RTCD, AVX or external weights.
    for source in [
        "denoise",
        "rnn",
        "pitch",
        "kiss_fft",
        "celt_lpc",
        "nnet",
        "nnet_default",
        "parse_lpcnet_weights",
        "rnnoise_data",
        "rnnoise_tables",
    ] {
        build.file(format!("{root}/src/{source}.c"));
    }
    build.compile("gravecord_rnnoise");
}
