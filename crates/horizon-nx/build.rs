use std::path::PathBuf;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "horizon" {
        println!("cargo:rustc-link-search=native=/opt/devkitpro/libnx/lib");
        println!("cargo:rustc-link-search=native=/opt/devkitpro/portlibs/switch/lib");
        println!(
            "cargo:rustc-link-search=native={}",
            pic_or_default("/opt/devkitpro/devkitA64/aarch64-none-elf/lib").display()
        );
        println!(
            "cargo:rustc-link-search=native={}",
            pic_or_default(gcc_dir()).display()
        );
        println!("cargo:rustc-link-lib=nx");
        println!("cargo:rustc-link-lib=sysbase");
        println!("cargo:rustc-link-lib=c");
        println!("cargo:rustc-link-lib=m");
        println!("cargo:rustc-link-lib=gcc");
        if std::env::var_os("CARGO_FEATURE_VULKAN").is_some() {
            link_nvk();
        }
    }
}

/// devkitA64 up to GCC 16.1 keeps position-independent libraries in `pic/`; later releases
/// build the default ones so (libnx's own `switch.specs` links them `-pie -z text`).
fn pic_or_default(lib: impl Into<PathBuf>) -> PathBuf {
    let lib = lib.into();
    let pic = lib.join("pic");
    if pic.is_dir() { pic } else { lib }
}

/// devkitA64's GCC folder (libgcc): `lib/gcc/aarch64-none-elf/<version>`, whichever version the
/// toolchain has, the newest if there are several.
fn gcc_dir() -> PathBuf {
    let root = PathBuf::from("/opt/devkitpro/devkitA64/lib/gcc/aarch64-none-elf");
    let version = |p: &PathBuf| -> Vec<u32> {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name.split('.').map(|part| part.parse().unwrap_or(0)).collect()
    };
    std::fs::read_dir(&root)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("libgcc.a").is_file())
        .max_by_key(version)
        .unwrap_or_else(|| root.join("16.1.0"))
}

/// Links NVK as scripts/localize_nvk.sh leaves it: one object whose only global definitions are
/// the vk* entry points, the top-down region's `nouveau_horizon_region_{alloc,free,stats}`
/// (memory.rs and the `top_down_alloc` allocator call these) and the measurement switches'
/// `nouveau_horizon_tune` (nvk_tune.rs), so its own copies of Rust's std and
/// of Mesa's helpers can't clash with the game's. What it still needs (nvk/lib/undefined_bh.txt)
/// comes from libnx, newlib, libstdc++, expat, zstd and zlib, all in devkitPro's toolchain and
/// portlibs.
fn link_nvk() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=HORIZON_NX_NVK_LIB");
    let dir = match std::env::var_os("HORIZON_NX_NVK_LIB") {
        Some(dir) => PathBuf::from(dir),
        // horizon-port/nvk/lib, next to the bevy-horizon checkout.
        None => PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../../nvk/lib"),
    };
    let lib = dir.join("libvulkan_bh.a");
    if !lib.is_file() {
        panic!(
            "horizon-nx's `vulkan` feature links {}, which is missing: run scripts/build_nvk.sh \
             and scripts/localize_nvk.sh, or set HORIZON_NX_NVK_LIB to the directory that has it",
            lib.display()
        );
    }
    println!("cargo:rerun-if-changed={}", lib.display());
    println!("cargo:rustc-link-search=native={}", dir.display());
    for name in ["vulkan_bh", "expat", "zstd", "z", "stdc++"] {
        println!("cargo:rustc-link-lib={name}");
    }
}
