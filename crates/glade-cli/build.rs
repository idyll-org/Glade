//! Glade's runtime library, built for the target this `glade` is and put
//! where `src/aot.rs` embeds it, so that a release build makes native
//! executables and libraries ahead of time with nothing installed beside the
//! binary.
//!
//! Only for a release build of `glade`, or when `GLADE_EMBED_RUNTIME=1` asks:
//! the library is a release build of `crates/glade` with link-time
//! optimization, which is minutes, not seconds, and a debug `glade` in a
//! checkout finds the one `cargo build --release -p glade` leaves in the
//! workspace's `target` instead. `GLADE_EMBED_RUNTIME=0` leaves it out of a
//! release build too.
//!
//! It is built by a `cargo` of its own, in a target directory of its own, from
//! the same sources as this binary's code generator, so its fingerprint (see
//! `crates/glade/build.rs`) is the one the program it links refers to. A
//! failure to build it is a warning, not an error: `glade` still runs
//! programs, and says where else a runtime library can come from when it
//! wants one.
//!
//! It also says what `glade --version` says: `GLADE_CHANNEL` (`stable`,
//! `edge`), `GLADE_BUILD_DATE` and `GLADE_COMMIT`, which a release workflow
//! sets.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    println!("cargo:rerun-if-env-changed=GLADE_EMBED_RUNTIME");
    println!("cargo:rerun-if-changed=build.rs");

    for name in ["GLADE_CHANNEL", "GLADE_BUILD_DATE", "GLADE_COMMIT"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let said = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let number = env!("CARGO_PKG_VERSION");
    let version = match said("GLADE_CHANNEL").as_deref() {
        Some("stable") => number.to_string(),
        Some(channel) => {
            let stamp: Vec<String> = [said("GLADE_BUILD_DATE"), said("GLADE_COMMIT")]
                .into_iter()
                .flatten()
                .collect();
            if stamp.is_empty() {
                format!("{number}-{channel}")
            } else {
                format!("{number}-{channel} ({})", stamp.join(" "))
            }
        }
        None => format!("{number}-dev"),
    };
    println!("cargo:rustc-env=GLADE_VERSION={version}");

    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = here.join("..");
    // Every input the library -- and so its fingerprint -- depends on.
    for input in [
        "glade/src",
        "glade/build.rs",
        "glade/fingerprint.rs",
        "glade/Cargo.toml",
        "glade-bytecode",
        "cut-rt",
        "cut-intern",
        "cut-span",
    ] {
        println!("cargo:rerun-if-changed={}", crates.join(input).display());
    }
    let bytes = if wanted() {
        build(&out).unwrap_or_else(|e| {
            println!("cargo:warning=no Glade runtime library built into glade: {e}");
            Vec::new()
        })
    } else {
        Vec::new()
    };
    // Unchanged contents leave the file alone, so nothing recompiles for it.
    let embedded = out.join("runtime");
    if std::fs::read(&embedded).ok().as_deref() != Some(&bytes[..]) {
        std::fs::write(&embedded, &bytes).expect("OUT_DIR is writable");
    }
}

fn wanted() -> bool {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if arch != "x86_64" && arch != "aarch64" {
        return false;
    }
    match std::env::var("GLADE_EMBED_RUNTIME").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => std::env::var("PROFILE").as_deref() == Ok("release"),
    }
}

/// Build the runtime library and answer its bytes.
fn build(out: &Path) -> Result<Vec<u8>, String> {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = here.join("../..");
    let target = std::env::var("TARGET").map_err(|e| e.to_string())?;
    let dir = target_dir(out);
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args([
        "build",
        "--release",
        "--lib",
        "-p",
        "glade",
        "--target",
        &target,
    ])
    .arg("--manifest-path")
    .arg(workspace.join("Cargo.toml"))
    .arg("--target-dir")
    .arg(&dir);
    // What the outer build was told about itself is not for this one.
    for var in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET",
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_MAKEFLAGS",
        "MAKEFLAGS",
        "MFLAGS",
    ] {
        cmd.env_remove(var);
    }
    let built = cmd
        .output()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !built.status.success() {
        // What it said is in this script's output, which cargo keeps to
        // itself: the end of it goes in the warning, where it is seen.
        let said = String::from_utf8_lossy(&built.stderr);
        let lines: Vec<&str> = said.lines().collect();
        let tail = lines[lines.len().saturating_sub(15)..].join("\ncargo:warning=  ");
        return Err(format!(
            "`cargo build -p glade` failed ({}):\ncargo:warning=  {tail}",
            built.status
        ));
    }
    let lib = if target.contains("windows-msvc") {
        "glade.lib"
    } else {
        "libglade.a"
    };
    let path = dir.join(&target).join("release").join(lib);
    std::fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))
}

/// A target directory shared by every build of `glade` in this workspace --
/// debug and release, `build` and `check` -- beside theirs: `OUT_DIR` is
/// `<target>/<profile>/build/<package>/out`. Failing that, `OUT_DIR` itself.
fn target_dir(out: &Path) -> PathBuf {
    let build = out.ancestors().nth(2);
    match (build, out.ancestors().nth(4)) {
        (Some(b), Some(target)) if b.file_name().is_some_and(|n| n == "build") => {
            target.join("glade-runtime")
        }
        _ => out.join("glade"),
    }
}
