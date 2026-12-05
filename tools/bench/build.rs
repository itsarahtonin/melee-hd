//! Embeds the git commit revision compiled into `melee-bench` so benchmark banners always
//! report the build's own revision rather than whatever `HEAD` the checkout later moves to.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let dir = std::env::var("CARGO_MANIFEST_DIR").ok()?;
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    println!("cargo:rerun-if-changed=../../crates");
    println!("cargo:rerun-if-changed=../../tools");
    if let Some(head) = git(&["rev-parse", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={head}");
    }
    if let Some(index) = git(&["rev-parse", "--git-path", "index"]) {
        println!("cargo:rerun-if-changed={index}");
    }
    if let Some(sym) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(ref_path) = git(&["rev-parse", "--git-path", &sym])
    {
        println!("cargo:rerun-if-changed={ref_path}");
    }
    let rev = match git(&["rev-parse", "--short=8", "HEAD"]) {
        Some(hash) => {
            // Scope the dirty check to the exact workspace paths watched by Cargo above so an
            // unstaged edit cannot desync the cached clean banner.
            let dirty = git(&[
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--",
                ":(top)Cargo.toml",
                ":(top)Cargo.lock",
                ":(top)crates",
                ":(top)tools",
            ])
            .is_some();
            if dirty { format!("{hash}-dirty") } else { hash }
        }
        None => "unknown commit".into(),
    };
    println!("cargo:rustc-env=MELEE_BENCH_GIT_REV={rev}");
}
