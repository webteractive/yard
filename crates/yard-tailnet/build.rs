//! Builds the Go binding (`go/`) into a C archive and links it (sharing spec §9), and injects
//! `YARD_BUILD_COMMIT` for `yard-tailnet --version`.

use std::path::{Path, PathBuf};
use std::process::Command;

const TAGS: &str = "ts_omit_peerapiserver,ts_omit_logtail";

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let go = std::env::var("GO").unwrap_or_else(|_| "go".into());
    check_go(&go);

    let status = Command::new(&go)
        .current_dir("go")
        .env("CGO_ENABLED", "1")
        // Never download another Go toolchain during a build.
        .env("GOTOOLCHAIN", "local")
        .args(["build", "-buildmode=c-archive", "-trimpath", "-mod=readonly", "-tags", TAGS, "-o"])
        .arg(out.join("libytn.a"))
        .arg(".")
        .status()
        .unwrap_or_else(|e| panic!("could not run {go}: {e}"));
    if !status.success() {
        panic!("go build of crates/yard-tailnet/go failed ({status})");
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=ytn");
    for framework in ["CoreFoundation", "Security", "IOKit"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rustc-link-lib=resolv");

    for file in ["go/go.mod", "go/go.sum"] {
        println!("cargo:rerun-if-changed={file}");
    }
    for entry in std::fs::read_dir("go").into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "go") {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    println!("cargo:rerun-if-env-changed=GO");

    commit();
}

/// Go 1.27.4 or later (what the pinned tailscale.com needs), or a build error that says what
/// to install.
fn check_go(go: &str) {
    const NEED: &str = "Go 1.27.4 or later is needed to build yard-tailnet: brew install go";
    let output = Command::new(go).arg("version").output();
    let Ok(output) = output.as_ref().map(|o| String::from_utf8_lossy(&o.stdout).to_string()) else {
        panic!("{NEED}");
    };
    // "go version go1.27.4 darwin/arm64"
    let version = output.split_whitespace().nth(2).and_then(|v| v.strip_prefix("go")).unwrap_or("");
    let mut parts = version.split(['.', 'r', 'b']).map(|p| p.parse::<u32>().unwrap_or(0));
    let found = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    if found < (1, 27, 4) {
        panic!("{NEED} (found {})", output.trim());
    }
}

fn commit() {
    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=YARD_BUILD_COMMIT={commit}");
    let git = Path::new("../../.git");
    println!("cargo:rerun-if-changed={}", git.join("HEAD").display());
    if let Ok(head) = std::fs::read_to_string(git.join("HEAD"))
        && let Some(reference) = head.trim().strip_prefix("ref: ")
    {
        println!("cargo:rerun-if-changed={}", git.join(reference).display());
    }
}
