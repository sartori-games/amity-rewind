//! The web build (`wasm32-unknown-emscripten`) links one console's core in: `REWIND_CORE_ARCHIVE`
//! names the static archive `scripts/build-core.sh <console> web` made. Native builds load the
//! core at run time and need nothing here.

fn main() {
    println!("cargo:rerun-if-env-changed=REWIND_CORE_ARCHIVE");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("emscripten") {
        return;
    }
    let archive = std::env::var("REWIND_CORE_ARCHIVE").expect("the web build needs REWIND_CORE_ARCHIVE: the core's static archive");
    println!("cargo:rerun-if-changed={archive}");
    println!("cargo:rustc-link-arg={archive}");
    // The vector units' compiler (src/jit/wasm.rs) puts its functions in the module's table.
    println!("cargo:rerun-if-changed=src/jit/wasm.js");
    println!("cargo:rustc-link-arg=--js-library={}/src/jit/wasm.js", std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    println!("cargo:rustc-link-arg=-sALLOW_TABLE_GROWTH=1");
    // The archive is named for the core (`pcsx_rearmed_libretro.a`), which names the console it serves.
    let stem = std::path::Path::new(&archive).file_stem().and_then(|s| s.to_str()).expect("an archive file name");
    println!("cargo:rustc-env=REWIND_LINKED_CORE={stem}");
    // PCSX-ReARMed's web build uses emscripten's zlib port instead of its own copy.
    println!("cargo:rustc-link-arg=-sUSE_ZLIB=1");
}
