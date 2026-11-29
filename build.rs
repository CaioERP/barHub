use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=res/barhub.rc");
    println!("cargo:rerun-if-changed=res/barhub.manifest");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR set by Cargo"));
    let out_obj = out_dir.join("barhub_res.o");

    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_fmt = match arch.as_str() {
        "x86_64" => Some("pe-x86-64"),
        "x86" => Some("pe-i386"),
        _ => None,
    };

    let candidates = ["llvm-windres", "x86_64-w64-mingw32-windres", "windres"];
    let mut compiled = false;

    for tool in candidates {
        let mut cmd = Command::new(tool);
        cmd.arg("-I")
            .arg("res")
            .arg("-O")
            .arg("coff");
        if let Some(fmt) = target_fmt {
            cmd.arg("-F").arg(fmt);
        }
        cmd.arg("-i")
            .arg("res/barhub.rc")
            .arg("-o")
            .arg(&out_obj);

        match cmd.status() {
            Ok(status) if status.success() => {
                compiled = true;
                break;
            }
            Ok(status) => {
                println!(
                    "cargo:warning={tool} failed to compile res/barhub.rc (exit: {status})"
                );
            }
            Err(_) => continue,
        }
    }

    if compiled {
        println!("cargo:rustc-link-arg-bin=barhub={}", out_obj.display());
    } else {
        println!(
            "cargo:warning=Could not find a working windres tool; building barhub without embedded manifest"
        );
    }
}
