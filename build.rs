use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_obj = out_dir.join("app_res.o");

    // Compile the Win32 manifest resource (ComCtl32 v6 visual styles + PerMonitorV2 DPI).
    let status = Command::new("windres")
        .args(["-I", "assets", "-O", "coff", "assets/app.rc"])
        .arg(&res_obj)
        .status();

    if let Ok(s) = status {
        if s.success() {
            println!("cargo:rustc-link-arg-bin=vdisplay-lite={}", res_obj.display());
        }
    }
}
