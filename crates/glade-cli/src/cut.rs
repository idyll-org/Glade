//! A program of Cut -- the IR a front end hands the back end, `docs/CUT.md`
//! -- read, lowered to AxCut, compiled to Glade's bytecode and run, or built
//! ahead of time. What `glade run`, `glade build` and `glade emit` do.

use std::path::{Path, PathBuf};

use crate::aot;
use crate::artifacts::Profile;
use cut_rt::OptLevel;

/// The program in the file at `path`, as it is run: read, and what is there
/// only for a debugger taken off (`cut::strip`) -- so that a build of
/// a program written to be debugged compiles to what it would have without.
fn read_to_run(path: &Path) -> Result<cut::Program, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut program = cut::parse(&text).map_err(|e| format!("{}:{e}", path.display()))?;
    cut::strip::program(&mut program);
    Ok(program)
}

/// The program in the file at `path`, lowered to run: read, and refused with
/// why where it does not read or is not lowered yet.
pub fn lowered(path: &Path) -> Result<axcut::Program, String> {
    let program = read_to_run(path)?;
    let lowered =
        cut::lower::executable(&program).map_err(|e| format!("{}: {e}", path.display()))?;
    // `IDYLL_DUMP_AXCUT=1`: every definition's AxCut on stderr, as a build
    // of a program's source prints it, to set the two beside each other.
    if std::env::var_os("IDYLL_DUMP_AXCUT").is_some() {
        for d in &lowered.defs {
            eprintln!("-- {} (L{})\n{}", d.name, d.label.0, d.block);
        }
    }
    Ok(lowered)
}

/// What `glade emit` prints of the program at `path`: `inlined`, the Cut it
/// is lowered from once its small definitions are inlined (`cut::inline`)
/// and its calls under a constructor made tail calls (`cut::trmc`); `axcut`,
/// each definition it is lowered to, under a line naming it; `bytecode`, the
/// image Glade runs, as text; or `asm`, the machine code an ahead-of-time
/// build compiles that image to at `opt`. A view of the back end's, for a
/// front end's tools to show: its form is not a contract (`docs/CUT.md`).
pub fn emitted(path: &Path, what: &str, opt: OptLevel) -> Result<String, String> {
    use std::fmt::Write;
    let mut out = String::new();
    match what {
        "bytecode" => out = crate::listing::bytecode(&image(path)?),
        "asm" => {
            let arch = aot::Target::host()?.arch;
            out = crate::listing::asm(&image(path)?, arch, opt);
        }
        "inlined" => {
            let program = read_to_run(path)?;
            out = cut::print::program(&cut::lower::optimized(&program));
        }
        "axcut" => {
            for d in &lowered(path)?.defs {
                let _ = writeln!(out, "-- {} (L{})\n{}", d.name, d.label.0, d.block);
            }
        }
        other => {
            return Err(format!(
                "`{other}` is not what `glade emit` prints: `inlined`, `axcut`, `bytecode`, \
                 `asm` or `image` (Silo's `llvm` is `silo emit llvm`)"
            ));
        }
    }
    Ok(out)
}

/// The program's bytecode image, encoded: what `glade emit image` writes.
pub fn image_bytes(path: &Path) -> Result<Vec<u8>, String> {
    Ok(glade_bytecode::image::encode(&image(path)?))
}

/// The program's bytecode image, kept beside the file, under `target`, for
/// the next run of the same text by the same `glade`.
///
/// A program that is run again and again -- the one a front end builds of a
/// package's macros is run once for every round of a build that calls them --
/// is read and lowered once: reading megabytes of Cut and lowering it is most
/// of what a short run costs. The image is named for what it was made of, the
/// text and the `glade` that lowered it, so one made of anything else is not
/// found, and is removed when its successor is written.
fn image(path: &Path) -> Result<glade_bytecode::Program, String> {
    let fresh = || -> Result<glade_bytecode::Program, String> {
        let program = lowered(path)?;
        glade_codegen::compile(&program).map_err(|e| e.msg)
    };
    // What `IDYLL_DUMP_AXCUT` prints is printed by lowering.
    if std::env::var_os("IDYLL_DUMP_AXCUT").is_some() {
        return fresh();
    }
    let Some((dir, stem, key)) = image_key(path) else {
        return fresh();
    };
    let kept = dir.join(format!("{stem}.{key:016x}.image"));
    if let Ok(bytes) = std::fs::read(&kept)
        && let Ok(image) = glade_bytecode::image::decode(&bytes)
    {
        return Ok(image);
    }
    let image = fresh()?;
    // Kept if it can be: a directory that cannot be written to costs the
    // next run the lowering, and this one nothing.
    if std::fs::create_dir_all(&dir).is_ok() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let prefix = format!("{stem}.");
            for e in entries.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(&prefix) && name.ends_with(".image") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        // Written whole or not at all: two runs of one program may start at once.
        let partial = dir.join(format!("{stem}.{key:016x}.{}.partial", std::process::id()));
        if std::fs::write(&partial, glade_bytecode::image::encode(&image)).is_ok() {
            let _ = std::fs::rename(&partial, &kept);
        }
        let _ = std::fs::remove_file(&partial);
    }
    Ok(image)
}

/// Where the image of the program at `path` is kept, the file's name without
/// its extension, and what names the image: the program's text and this
/// `glade`, by its size and when it was written.
fn image_key(path: &Path) -> Option<(PathBuf, String, u64)> {
    use std::hash::{Hash, Hasher};
    let text = std::fs::read(path).ok()?;
    let exe = std::fs::metadata(std::env::current_exe().ok()?).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    exe.len().hash(&mut h);
    exe.modified().ok()?.hash(&mut h);
    // What changes how a program of Cut is lowered: an image made one way is
    // not what a run asking for the other wants.
    for knob in ["IDYLL_CUT_INLINE", "IDYLL_CUT_GENERIC", "IDYLL_CUT_TRMC"] {
        std::env::var(knob).ok().hash(&mut h);
    }
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stem = path.file_stem()?.to_str()?.to_string();
    Some((root.join("target").join("cut"), stem, h.finish()))
}

/// Lower it for Glade and keep the image, running nothing: what a later
/// run of the same program reads rather than lowering it again.
pub fn kept_for_glade(path: &Path) -> Result<(), String> {
    image(path).map(|_| ())
}

/// How a program is run on Glade, past what it is: as `glade run` is told
/// with its flags.
pub struct GladeRun {
    /// The interpreter alone, or with the JIT compiling what runs often.
    pub engine: crate::runtime::Engine,
    /// How hard the JIT optimises.
    pub opt: OptLevel,
    /// Report what the collector did, after: `--gc-stats`.
    pub gc_stats: bool,
    /// Sample the run and write folded stacks here: `--profile-to`.
    pub sampling: Option<(PathBuf, glade::sched::Sampling)>,
    /// Write what the JIT saw each call site enter here: `--train`.
    pub train: Option<PathBuf>,
}

/// Run it on Glade: compiled to bytecode, which is interpreted, and what
/// runs often compiled to machine code as it goes -- as `glade run` does --
/// or, on [`Engine::Vm`](crate::runtime::Engine::Vm), interpreted
/// throughout, as it is where there is no JIT for the machine. What `how`
/// asks for besides is said as `glade run` says it.
pub fn run_on_glade(path: &Path, how: &GladeRun) -> Result<(), GladeFailure> {
    use crate::runtime::Engine;
    use GladeFailure::{Build, Program};
    if let Some((to, sampling)) = &how.sampling {
        // Frames are named by the debug info, which the kept image has none
        // of: one is compiled with it, the same instructions beside it.
        let image = glade_codegen::compile_with_debug_info(&lowered(path).map_err(Build)?)
            .map_err(|e| Build(e.msg))?;
        let jit = native(&image, how.engine, how.opt);
        let (result, profile, _) =
            crate::runtime::run_image_sampled(&image, jit.as_ref(), *sampling);
        match profile {
            None => eprintln!("profile: nothing was sampled"),
            Some(p) => {
                eprintln!("{}", crate::samples::summary(&p));
                let folded = crate::samples::folded(&p, &image);
                match std::fs::write(to, folded) {
                    Ok(()) => crate::status::status("Profile", to.display().to_string()),
                    Err(e) => eprintln!("profile: {}: {e}", to.display()),
                }
            }
        }
        return result.map(|_| ()).map_err(Program);
    }
    let image = image(path).map_err(Build)?;
    // Training is the JIT watching, whatever else was asked.
    let engine = if how.train.is_some() {
        Engine::Jit
    } else {
        how.engine
    };
    let jit = native(&image, engine, how.opt);
    let (result, stats) = crate::runtime::run_image_with_stats(&image, jit.as_ref());
    if let Some(to) = &how.train {
        let Some(jit) = &jit else {
            return Err(Build(
                "training needs the JIT, and there is none here".to_string(),
            ));
        };
        let calls = jit.calls();
        match crate::pgo::write(to, &image, &calls) {
            Ok(()) => crate::status::status(
                "Trained",
                format!(
                    "{} call sites, in {}",
                    calls.len(),
                    crate::aot::plain_path(&to.display().to_string())
                ),
            ),
            Err(e) => eprintln!("error: {e}"),
        }
    }
    if how.gc_stats
        && let Some(stats) = stats
    {
        eprintln!("{stats}");
    }
    result.map(|_| ()).map_err(Program)
}

/// Why [`run_on_glade`] did not run a program to its end.
#[derive(Debug)]
pub enum GladeFailure {
    /// It never ran: it did not read, lower or compile -- the compiler's
    /// error, said as one.
    Build(String),
    /// It ran and failed -- an `abort`, an index out of bounds, a failed
    /// assertion: the program's own error, said bare, as `glade run` and the
    /// executables say it.
    Program(String),
}

/// The JIT for `image` on `engine`, at `opt` -- none on the interpreter,
/// and none where this machine has no JIT, where it is interpreted.
fn native(
    image: &glade_bytecode::Program,
    engine: crate::runtime::Engine,
    opt: OptLevel,
) -> Option<glade::jit::Native<'_>> {
    crate::runtime::native(image, engine, opt).ok().flatten()
}

/// Where a build of a program puts what it makes, and the name it is made
/// under: beside a lone file, or in a front end's package as `glade build`
/// puts a package's (`--package`).
pub struct Place {
    /// The directory whose `target` it goes under.
    pub root: PathBuf,
    /// What the executable, and the image, are named.
    pub name: String,
    /// Which profile's directory of `target` it goes in.
    pub profile: Profile,
}

impl Place {
    /// Beside the file at `path`, under `target/release`, named for the
    /// file: where a lone program of Cut is built.
    pub fn beside(path: &Path) -> Result<Place, String> {
        let root = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("a file with a name")?;
        Ok(Place {
            root: root.to_path_buf(),
            name: name.to_string(),
            profile: Profile::Release,
        })
    }
}

/// Whether the program at `path` exports functions to C, and so is built as
/// a library of them rather than run: whether a line of it starts `export`,
/// which only a top-level declaration can.
pub fn is_library(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.lines().any(|l| l.starts_with("export ")))
}

/// Build it for Glade ahead of time -- its bytecode compiled to machine
/// code, linked with the `glade` runtime -- in `place`, and answer
/// where the executable is: or, for a program that exports functions to C,
/// the library of them. Its calls are guided by what a training run saw,
/// where `calls` names a profile of this image (`crate::pgo`).
pub fn build_for_glade(
    path: &Path,
    place: &Place,
    opt: OptLevel,
    calls: Option<&Path>,
) -> Result<PathBuf, String> {
    let (root, name, profile) = (place.root.as_path(), place.name.as_str(), place.profile);
    let program = lowered(path)?;
    let image = glade_codegen::compile(&program).map_err(|e| e.msg)?;
    let shown = |at: &Path| crate::aot::plain_path(&at.display().to_string());
    let calls = match calls {
        None => Default::default(),
        Some(at) => match crate::pgo::read(at, &image)? {
            crate::pgo::Found::Calls(calls) => {
                crate::status::status("Guided", format!("by {}", shown(at)));
                calls
            }
            crate::pgo::Found::Stale => {
                crate::status::note(
                    "Unguided",
                    format!(
                        "{} is of an older build; `glade run --train --calls FILE` makes a new one",
                        shown(at)
                    ),
                );
                Default::default()
            }
            crate::pgo::Found::None => Default::default(),
        },
    };
    if !program.exports.is_empty() {
        return aot::build_library(
            root,
            profile,
            opt,
            name,
            &image,
            &aot::glade_exports(&program.exports)?,
            aot::Target::host()?,
            &calls,
        );
    }
    aot::build(
        root,
        profile,
        opt,
        name,
        &image,
        aot::Target::host()?,
        &calls,
    )
}
