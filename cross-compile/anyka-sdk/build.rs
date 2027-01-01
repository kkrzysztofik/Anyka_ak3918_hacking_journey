// SPDX-License-Identifier: GPL-3.0-or-later
//! Builds the vendored fixed-point `vo-aacenc` sources and the C shim used by
//! `src/audio/aac`.

use std::env;
use std::path::PathBuf;

const AACENC_SOURCES: &[&str] = &[
    "aac_rom.c",
    "aacenc.c",
    "aacenc_core.c",
    "adj_thr.c",
    "band_nrg.c",
    "bit_cnt.c",
    "bitbuffer.c",
    "bitenc.c",
    "block_switch.c",
    "channel_map.c",
    "dyn_bits.c",
    "grp_data.c",
    "interface.c",
    "line_pe.c",
    "memalign.c",
    "ms_stereo.c",
    "pre_echo_control.c",
    "psy_configuration.c",
    "psy_main.c",
    "qc_main.c",
    "quantize.c",
    "sf_estim.c",
    "spreading.c",
    "stat_bits.c",
    "tns.c",
    "transform.c",
];

fn main() {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()));
    let vendor_dir = manifest_dir.join("third_party/vo-aacenc");

    let mut build = cc::Build::new();
    build
        .include(vendor_dir.join("aacenc/inc"))
        .include(vendor_dir.join("aacenc/basic_op"))
        .include(vendor_dir.join("common/include"))
        .flag("-D__unused=")
        // Upstream is not -Wall clean (misleading indentation, set-but-unused
        // locals); keep the build log quiet without modifying vendor sources.
        .warnings(false)
        .file(manifest_dir.join("csrc/aac_shim.c"))
        .file(vendor_dir.join("common/cmnMemory.c"))
        .file(vendor_dir.join("aacenc/basic_op/basicop2.c"))
        .file(vendor_dir.join("aacenc/basic_op/oper_32b.c"));

    for source in AACENC_SOURCES {
        build.file(vendor_dir.join("aacenc/src").join(source));
    }

    build.compile("anyka_vo_aacenc");

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=csrc/aac_shim.c");
    println!("cargo:rerun-if-changed=csrc/aac_shim.h");
    println!("cargo:rerun-if-changed=third_party/vo-aacenc");
}
