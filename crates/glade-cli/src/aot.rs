//! **Native executables and libraries**, compiled ahead of time.
//!
//! The bytecode image is compiled to machine code (`glade::codegen`), written
//! with the image into an object file, and linked by the system's C compiler
//! with a small `main` -- or, for a program that exports functions to C, the
//! functions it exports -- and the runtime as a static library. What comes out
//! is an ordinary executable or shared library, under `target/<profile>/native/`
//! beside the program (see [`crate::artifacts`]).
//!
//! # The runtime to link
//!
//! `libglade.a` (`glade.lib` on Windows), built for this machine: where
//! `GLADE_RUNTIME` names it; else the one built into this `glade` (see
//! `build.rs`); else beside this `glade`, as `lib/<triple>/<library>`,
//! `../lib/<library>` or plain `<library>`; else, in a checkout, where `cargo
//! build --release -p glade` leaves it.
//!
//! It must be built from the same runtime sources as this `glade`, whose code
//! generator assumes that runtime's layout: a library from other sources lacks
//! the symbol the program's `main` refers to (see `crates/glade/build.rs`), so
//! it does not link, and the next place is tried.
//!
//! # The linker
//!
//! The system's C compiler: `cc`, or on Windows the Visual Studio `cl.exe` for
//! the target, found as Rust finds it. `GLADE_CC` names another.

use crate::artifacts::{self, Profile};
use cut_rt::OptLevel;
use glade::codegen::{self, Arch, object::Format};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The runtime library's file name, for `format`.
pub fn library(format: Format) -> &'static str {
    match format {
        Format::Coff => "glade.lib",
        Format::MachO | Format::Elf => "libglade.a",
    }
}

/// The symbol a runtime library built from the sources this `glade` was
/// defines.
pub fn symbol() -> String {
    codegen::object::runtime_symbol()
}

/// The system a native build is for. The object format follows from it,
/// but not the other way round: Android's is ELF, as Linux's is, and its C
/// library, loader and linker are not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Os {
    Linux,
    Android,
    MacOs,
    Windows,
}

impl Os {
    /// The system this `glade` runs on.
    pub fn host() -> Os {
        if cfg!(target_os = "android") {
            Os::Android
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// What to compile for: this machine, which is the only one Glade builds for
/// ahead of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub arch: Arch,
    pub format: Format,
    pub os: Os,
}

impl Target {
    /// The machine this is running on.
    pub fn host() -> Result<Target, String> {
        let arch = Arch::host().ok_or("native code is for aarch64 and x86-64 only")?;
        Ok(Target {
            arch,
            format: Format::host(),
            os: Os::host(),
        })
    }

    /// The Rust target the runtime library for this is built for.
    pub fn triple(self) -> &'static str {
        match (self.arch, self.os) {
            (Arch::Aarch64, Os::Android) => "aarch64-linux-android",
            (Arch::X86_64, Os::Android) => "x86_64-linux-android",
            (Arch::Aarch64, Os::MacOs) => "aarch64-apple-darwin",
            (Arch::X86_64, Os::MacOs) => "x86_64-apple-darwin",
            (Arch::Aarch64, Os::Linux) => "aarch64-unknown-linux-gnu",
            (Arch::X86_64, Os::Linux) => "x86_64-unknown-linux-gnu",
            (Arch::Aarch64, Os::Windows) => "aarch64-pc-windows-msvc",
            (Arch::X86_64, Os::Windows) => "x86_64-pc-windows-msvc",
        }
    }
}

/// Compile `image` for `target` at `opt`, and link it into package `name`'s executable,
/// answering where it went.
pub fn build(
    root: &Path,
    profile: Profile,
    opt: OptLevel,
    name: &str,
    image: &glade_bytecode::Program,
    target: Target,
    calls: &codegen::Calls,
) -> Result<PathBuf, String> {
    let exe =
        native_dir(root, profile, target).join(format!("{name}{}", target.format.exe_suffix()));
    // An executable that is already the one this image makes is left alone --
    // and that matters more than it sounds. Linking is the slow part of an
    // `aot` build, and on macOS the *first* run of a newly written binary pays
    // for its signature to be checked, which is slower still. Relinking an
    // unchanged program therefore cost about a fifth of a second every time it
    // was run, against twenty milliseconds for the same program on the JIT.
    let stamp = exe.with_extension("stamp");
    let want = made_from(image, opt, target, calls);
    if exe.exists() && std::fs::read_to_string(&stamp).is_ok_and(|had| had == want) {
        return Ok(exe);
    }
    link_image(image, opt, target, calls, &exe)?;
    // After linking, so that a link that failed half-way is not taken for a
    // finished one.
    let _ = std::fs::write(&stamp, &want);
    Ok(exe)
}

/// What an executable was made from, as one line: the image, how it was
/// compiled, what for, and which runtime it was linked against. Anything that
/// would change the executable changes this.
fn made_from(
    image: &glade_bytecode::Program,
    opt: OptLevel,
    target: Target,
    calls: &codegen::Calls,
) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(&glade_bytecode::image::encode(image));
    feed(opt.name().as_bytes());
    feed(target.triple().as_bytes());
    // And what a profile said the calls enter, which the code is guarded on.
    let mut sites: Vec<_> = calls.iter().collect();
    sites.sort_by_key(|(pc, _)| **pc);
    for (pc, k) in sites {
        feed(&pc.to_le_bytes());
        feed(&[k.frame as u8]);
        feed(&k.meta.to_le_bytes());
    }
    // The runtime is linked in, so a new one makes a new executable. Its name
    // carries this compiler's identity (see `link_image`), and its file says
    // whether it has been rebuilt since.
    feed(symbol().as_bytes());
    for runtime in runtimes(target).unwrap_or_default() {
        if let Ok(meta) = std::fs::metadata(&runtime) {
            feed(&meta.len().to_le_bytes());
            if let Ok(t) = meta.modified()
                && let Ok(d) = t.duration_since(std::time::UNIX_EPOCH)
            {
                feed(&d.as_nanos().to_le_bytes());
            }
        }
    }
    format!("{h:016x}")
}

/// Where what is compiled for `target` goes: the host's where `run` looks;
/// another target's beside it, under its triple -- and without `\\?\`, which
/// `cl` takes for the start of a file name.
pub fn native_dir(root: &Path, profile: Profile, target: Target) -> PathBuf {
    let native = artifacts::native_dir(root, profile);
    let dir = PathBuf::from(plain_path(&native.to_string_lossy()));
    let _ = target;
    dir
}

/// Compile `image` for `target` at `opt` and link it into the executable
/// `exe`, with the object file and `main` it is linked from beside it --
/// what `glade build --aot` does.
pub fn link_image(
    image: &glade_bytecode::Program,
    opt: OptLevel,
    target: Target,
    calls: &codegen::Calls,
    exe: &Path,
) -> Result<(), String> {
    let runtimes = runtimes(target)?;
    let dir = match exe.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let name = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("{} is not a file name", exe.display()))?;

    let compiled = codegen::compile_guided(image, target.arch, opt, calls);
    let bytes = glade_bytecode::image::encode(image);
    let object = dir.join(format!("{name}.{}", target.format.object_extension()));
    write(
        &object,
        &codegen::object::write(&compiled, &bytes, target.format),
    )?;
    let main = dir.join(format!("{name}-main.c"));
    write(&main, codegen::object::main_c().as_bytes())?;

    link_with_runtime(&main, &object, &runtimes, &exe, target, false)
}

/// Link `main` and `object` with the first of `runtimes` built from this
/// compiler's sources into `exe` -- a library of C functions when `library`
/// -- or say why none would link.
fn link_with_runtime(
    main: &Path,
    object: &Path,
    runtimes: &[PathBuf],
    exe: &Path,
    target: Target,
    library: bool,
) -> Result<(), String> {
    let mut stale = Vec::new();
    for runtime in runtimes {
        match link(main, object, runtime, exe, target, library) {
            Ok(()) => return Ok(()),
            Err(e) if e.contains(&codegen::object::runtime_symbol()) => stale.push(runtime),
            Err(e) => return Err(e),
        }
    }
    let mut msg = String::from("no runtime library built from this compiler's sources:");
    for runtime in stale {
        msg.push_str(&format!("\n  {} is from another build", runtime.display()));
    }
    msg.push_str(&format!(
        "\nrebuild it with `cargo build --release --target {}` in `glade`",
        target.triple()
    ));
    Err(msg)
}

/// What a C function a Glade library exports takes or answers, for a value of
/// `rep`: as Silo's are, a number, a `Bool`, a `Char` or `()`.
fn glade_kind(rep: axcut::Rep) -> Option<u8> {
    use axcut::Rep;
    use glade::aot::kind;
    match rep {
        Rep::Int => Some(kind::INT),
        Rep::Float => Some(kind::FLOAT),
        Rep::Bits(d) => kind::of_bits(d),
        _ => None,
    }
}

/// The C functions a library of `exports` has, as Glade's runtime calls them.
pub fn glade_exports(exports: &[axcut::Export]) -> Result<Vec<codegen::object::CExport>, String> {
    exports
        .iter()
        .map(|e| {
            let params = e
                .params
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    glade_kind(*r).ok_or_else(|| {
                        format!("`{}`'s argument {i} is not of a type C can pass", e.name)
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let result = glade_kind(e.result)
                .ok_or_else(|| format!("what `{}` answers is not of a type C can take", e.name))?;
            Ok(codegen::object::CExport {
                name: e.name.clone(),
                def: e.label.0,
                params,
                result,
            })
        })
        .collect()
}

/// Build `image` for Glade as a library of the C functions `exports` --
/// package `name`'s, named as this system names one, in its native directory
/// -- and answer where it is. Left alone if it is already what this makes.
#[allow(clippy::too_many_arguments)]
pub fn build_library(
    root: &Path,
    profile: Profile,
    opt: OptLevel,
    name: &str,
    image: &glade_bytecode::Program,
    exports: &[codegen::object::CExport],
    target: Target,
    calls: &codegen::Calls,
) -> Result<PathBuf, String> {
    let dir = native_dir(root, profile, target);
    let lib = dir.join(target.format.library_name(name));
    let stamp = lib.with_extension("stamp");
    let want = format!("{}\n{exports:?}", made_from(image, opt, target, calls));
    if lib.exists() && std::fs::read_to_string(&stamp).is_ok_and(|had| had == want) {
        return Ok(lib);
    }
    let runtimes = runtimes(target)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let compiled = codegen::compile_guided(image, target.arch, opt, calls);
    let bytes = glade_bytecode::image::encode(image);
    let object = dir.join(format!("{name}.{}", target.format.object_extension()));
    write(
        &object,
        &codegen::object::write(&compiled, &bytes, target.format),
    )?;
    let c = dir.join(format!("{name}-exports.c"));
    write(&c, codegen::object::library_c(exports)?.as_bytes())?;
    link_with_runtime(&c, &object, &runtimes, &lib, target, true)?;
    let _ = std::fs::write(&stamp, &want);
    Ok(lib)
}

/// Link `main`, `object` and `runtime` into `exe` -- a shared library when
/// `library` -- or say why the linker would not.
fn link(
    main: &Path,
    object: &Path,
    runtime: &Path,
    exe: &Path,
    target: Target,
    library: bool,
) -> Result<(), String> {
    let (mut cmd, cc) = compiler(target)?;
    match target.format {
        Format::MachO | Format::Elf => {
            cmd.arg(main).arg(object).arg(runtime).arg("-o").arg(exe);
            if library {
                // Its calls bind to its own runtime, whatever else the
                // process has loaded: a program of another runtime, or
                // another library of this one.
                cmd.arg("-shared").arg("-fPIC");
                if target.format == Format::Elf {
                    cmd.arg("-Wl,-Bsymbolic");
                }
            }
            if target.format == Format::MachO {
                let arch = match target.arch {
                    Arch::Aarch64 => "arm64",
                    Arch::X86_64 => "x86_64",
                };
                cmd.args(["-arch", arch]);
            }
        }
        Format::Coff => {
            // `main`'s own object goes beside the rest rather than wherever
            // this was run from.
            let mut fo = std::ffi::OsString::from("/Fo");
            fo.push(main.with_extension("obj"));
            let mut fe = std::ffi::OsString::from("/Fe");
            fe.push(exe);
            cmd.args(["/nologo", "/MD"]);
            if library {
                cmd.arg("/LD");
            }
            cmd.arg(fo).arg(fe).arg(main).arg(object).arg(runtime);
        }
    }
    cmd.args(target.format.system_libs());
    // On Windows the executable a run just made can stay open for a moment
    // after it exits -- a virus scanner looking at it -- and the linker cannot
    // replace it (LNK1104). That goes away by itself: wait for it, a little.
    let mut out;
    let mut tries = 0;
    loop {
        out = cmd
            .output()
            .map_err(|e| format!("could not run `{cc}` to link: {e}"))?;
        let said = String::from_utf8_lossy(&out.stdout);
        let locked = target.format == Format::Coff
            && !out.status.success()
            && said
                .lines()
                .any(|l| l.contains("LNK1104") && l.contains(&*exe.to_string_lossy()));
        if !locked || tries == 20 {
            break;
        }
        tries += 1;
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if !out.status.success() {
        // The Microsoft tools say what went wrong on standard output.
        return Err(format!(
            "linking {} failed:\n{}{}",
            exe.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// The C compiler that links for `target`, and what to call it in a message:
/// `GLADE_CC` if it is set -- on Windows, something that takes `cl`'s
/// arguments, like `clang-cl` -- else `cc`, or on Windows the Visual Studio
/// `cl.exe` for the target, with the environment it needs to find its headers
/// and libraries.
fn compiler(target: Target) -> Result<(Command, String), String> {
    if let Ok(cc) = std::env::var("GLADE_CC") {
        return Ok((Command::new(&cc), cc));
    }
    if target.format != Format::Coff {
        return Ok((Command::new("cc"), "cc".to_string()));
    }
    #[cfg(windows)]
    if let Some(cmd) = find_msvc_tools::find(target.triple(), "cl.exe") {
        return Ok((cmd, "cl.exe".to_string()));
    }
    Err(format!(
        "no C compiler to link for {}: install Visual Studio's C++ build tools, \
         or name a `cl`-compatible compiler with GLADE_CC",
        target.triple()
    ))
}

/// The runtime library built into this `glade`, for the machine it runs on:
/// empty if it was built without it (see `build.rs`).
static EMBEDDED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime"));

/// The embedded library, as a file a linker can be handed: under
/// `~/.idyll/lib/<its fingerprint>/`, written the first time it is wanted.
/// Its fingerprint names the directory, so a `glade` from other sources
/// writes its own beside it rather than over it.
fn embedded(lib: &str) -> Option<PathBuf> {
    if EMBEDDED.is_empty() {
        return None;
    }
    // Before anything is written: every rebuilt `glade` writes a directory
    // here, and a disk they have filled wants the room back first.
    crate::cache::auto();
    let dir = crate::cache::lib_dir()?.join(symbol());
    let path = dir.join(lib);
    if !std::fs::metadata(&path).is_ok_and(|m| m.len() == EMBEDDED.len() as u64) {
        std::fs::create_dir_all(&dir).ok()?;
        // Whole or not at all: another `glade` may be linking against it.
        let partial = dir.join(format!("{lib}.{}", std::process::id()));
        std::fs::write(&partial, EMBEDDED).ok()?;
        if std::fs::rename(&partial, &path).is_err() {
            let _ = std::fs::remove_file(&partial);
        }
    }
    // Used, not merely written, is what keeps it from being pruned.
    crate::cache::used(&dir);
    Some(path).filter(|p| p.is_file())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// Where a runtime library for `target` might be, most wanted first -- see the
/// module docs.
pub fn runtimes(target: Target) -> Result<Vec<PathBuf>, String> {
    let lib = library(target.format);
    if let Some(path) = std::env::var_os("GLADE_RUNTIME") {
        let path = PathBuf::from(path);
        return if path.is_file() {
            Ok(vec![path])
        } else {
            Err(format!(
                "GLADE_RUNTIME names {}, which is not there",
                path.display()
            ))
        };
    }
    let mut candidates = Vec::new();
    if let Some(path) = embedded(lib) {
        candidates.push(path);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        candidates.push(dir.join("lib").join(target.triple()).join(lib));
        candidates.push(dir.join("../lib").join(lib));
        candidates.push(dir.join(lib));
    }
    // A checkout: the workspace's own target directory.
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    for profile in ["release", "debug"] {
        candidates.push(built.join(target.triple()).join(profile).join(lib));
        candidates.push(built.join(profile).join(lib));
    }
    // Without the `\\?\` a path can come with, which the MSVC linker does not
    // read: it takes `\\?\D:\…\glade.lib` for `\\glade.lib`.
    let found: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|p| p.is_file())
        .map(|p| PathBuf::from(plain_path(&p.to_string_lossy())))
        .collect();
    if !found.is_empty() {
        return Ok(found);
    }
    Err(format!(
        "no Glade runtime library for {} -- build one with `cargo build --release -p glade` \
         in a checkout of Glade, or name it with GLADE_RUNTIME",
        target.triple()
    ))
}

/// `path` without the `\\?\` Windows puts in front of a long path, which
/// `cl` takes for the start of a file name.
pub fn plain_path(path: &str) -> String {
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}
