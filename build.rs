use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=src/player/av_video.c");
    println!("cargo:rerun-if-changed=src/player/av_audio.c");
    for var in ["WINDRES", "CC", "AR", "FFMPEG_SHARED_DIR", "FFMPEG_SHARED_HOME"] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    compile_resources(&out_dir);
    compile_av_shim(&out_dir);
}

fn compile_resources(out_dir: &Path) {
    let windres = env_non_empty("WINDRES").unwrap_or_else(|| "windres".to_string());
    let res_obj = out_dir.join("app_icon.o");
    let status = Command::new(&windres)
        .args(["-O", "coff", "-i", "assets/app.rc", "-o"])
        .arg(&res_obj)
        .status()
        .unwrap_or_else(|e| panic!("failed to run windres ({windres}): {e}"));
    assert!(status.success(), "windres failed with status {status}");
    println!("cargo:rustc-link-arg={}", res_obj.display());
}

fn compile_av_shim(out_dir: &Path) {
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86_64".to_string());
    let default_ff = if arch == "aarch64" {
        r"D:\AI\Tools\ffmpeg-arm64-shared"
    } else {
        r"D:\AI\Tools\ffmpeg-shared"
    };
    let ff_dir = PathBuf::from(
        env_non_empty("FFMPEG_SHARED_DIR")
            .or_else(|| env_non_empty("FFMPEG_SHARED_HOME"))
            .unwrap_or_else(|| default_ff.to_string()),
    );
    let include = ff_dir.join("include");
    let lib = ff_dir.join("lib");
    assert!(
        include.join("libavformat/avformat.h").is_file(),
        "FFmpeg headers not found in {}",
        include.display()
    );

    let cc = env_non_empty("CC").unwrap_or_else(|| "clang".to_string());
    let ar = env_non_empty("AR").unwrap_or_else(|| "ar".to_string());
    let mut objs = Vec::new();
    for (src, obj_name) in [("src/player/av_video.c", "av_video.o"), ("src/player/av_audio.c", "av_audio.o")] {
        let obj = out_dir.join(obj_name);
        let status = Command::new(&cc)
            .args(["-c", "-O2", "-Wall", "-Wextra", "-Wno-unused-parameter", "-I"])
            .arg(&include)
            .args(["-o"])
            .arg(&obj)
            .arg(src)
            .status()
            .unwrap_or_else(|e| panic!("failed to run C compiler ({cc}): {e}"));
        assert!(status.success(), "compiling {src} failed with status {status}");
        objs.push(obj);
    }

    let archive = out_dir.join("libavshim.a");
    let _ = std::fs::remove_file(&archive);
    let status = Command::new(&ar)
        .args(["rcs"])
        .arg(&archive)
        .args(&objs)
        .status()
        .unwrap_or_else(|e| panic!("failed to run archiver ({ar}): {e}"));
    assert!(status.success(), "archiving libavshim.a failed with status {status}");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=avshim");
    println!("cargo:rustc-link-search=native={}", lib.display());
    for name in ["avformat", "avcodec", "avfilter", "avutil"] {
        println!("cargo:rustc-link-lib={name}");
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|s| !s.is_empty())
}
