//! `glade`: run a program of Cut -- the IR Idyll lowers a program to (see
//! `docs/CUT.md`) -- on Glade, or build it ahead of time.
//!
//! ```text
//! glade run program.cut [-- ARGS]    lower it, compile it to bytecode, run it
//! glade build program.cut            keep its image; with --aot, or for a
//!                                    program that exports functions to C, a
//!                                    native executable or library
//! glade emit axcut program.cut       what it is made into, as text
//! glade dap                          debug one, over the Debug Adapter
//!                                    Protocol on stdin and stdout
//! ```
//!
//! What a front end needs of a runtime, and what `idyll` runs: a program's
//! output is its own, on standard output and standard error, and its exit
//! status is its own. A failure of the program's own (an abort, a division by
//! zero) is said bare on standard error with status 1; a program that does not
//! read or lower is said as `error: ` and the file, with status 1 too.

mod aot;
mod artifacts;
mod cache;
mod cut;
mod listing;
mod pgo;
mod runtime;
mod samples;
mod status;

use clap::{Parser, Subcommand};
use cut_rt::OptLevel;
use runtime::Engine;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "glade",
    version = env!("GLADE_VERSION"),
    about = "Runs a program of Cut on Glade, Idyll's default runtime",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a program of Cut: lowered to AxCut, compiled to bytecode, and run,
    /// with what runs often compiled to machine code as it goes. A program
    /// that exports functions to C is built as a library of them instead.
    Run {
        /// The program, as the text `docs/CUT.md` describes.
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// `vm` (the bytecode interpreter alone), `jit` (the default: what
        /// runs often is compiled as it goes) or `aot` (compiled ahead of
        /// time into an executable, which is run).
        #[arg(long, default_value = "jit", value_name = "BACKEND", value_parser = ["vm", "jit", "aot"])]
        backend: String,
        #[command(flatten)]
        opt: Opt,
        /// After the run, report what the garbage collector did.
        #[arg(long)]
        gc_stats: bool,
        /// Which collector to use: `generational` or `copying`.
        #[arg(long, value_parser = ["generational", "copying"])]
        gc: Option<String>,
        /// Sample where the program spends itself, and write folded stacks to
        /// this file.
        #[arg(long, value_name = "FILE")]
        profile_to: Option<PathBuf>,
        /// Block entries between samples, with `--profile-to`: a profile of
        /// work rather than of time.
        #[arg(long, value_name = "N")]
        sample_every: Option<u64>,
        /// Samples a second, for the profile of time.
        #[arg(long, value_name = "HZ", default_value_t = glade::profile::HZ)]
        sample_hz: u64,
        /// Run on the JIT and write what each call site was seen to enter to
        /// the file `--calls` names.
        #[arg(long, requires = "calls")]
        train: bool,
        /// What a training run saw each call site enter: `--train` writes it,
        /// and an `aot` build is guided by it where it is of the same image.
        #[arg(long, value_name = "FILE")]
        calls: Option<PathBuf>,
        /// What the program is given as its arguments.
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Build what `run` would run, and stop: the bytecode image, kept beside
    /// the file under `target/cut/` for the next run; or with `--aot`, or for
    /// a program that exports functions to C, the executable or library,
    /// under `target/release/native/`.
    Build {
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// Compile the bytecode to machine code ahead of time and link it
        /// into an executable.
        #[arg(long)]
        aot: bool,
        #[command(flatten)]
        opt: Opt,
        /// What a training run saw each call site enter, to guide the build.
        #[arg(long, value_name = "FILE")]
        calls: Option<PathBuf>,
    },
    /// Print what the program is made into, and run nothing: `inlined`, the
    /// Cut it is lowered from once its small definitions are inlined; `axcut`,
    /// the AxCut it is lowered to; `bytecode`, its image as text; `asm`, the
    /// machine code an `aot` build compiles that image to; or `image`, the
    /// image itself, which `--output` must name a file for.
    Emit {
        #[arg(value_name = "WHAT", value_parser = ["inlined", "axcut", "bytecode", "asm", "image"])]
        what: String,
        #[arg(value_name = "FILE")]
        file: PathBuf,
        #[command(flatten)]
        opt: Opt,
        /// Write it to this file, rather than printing it.
        #[arg(short = 'o', long = "output", value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Serve one debugging session over the Debug Adapter Protocol on stdin
    /// and stdout: the program a `launch` names, a file of Cut built with
    /// positions and names, run a step at a time.
    Dap,
}

#[derive(clap::Args)]
struct Opt {
    /// How hard machine code is optimised: 0, 1 or 2.
    #[arg(
        short = 'O',
        long = "opt-level",
        default_value = "2",
        value_name = "LEVEL"
    )]
    level: u8,
}

impl Opt {
    fn level(&self) -> OptLevel {
        match self.level {
            0 => OptLevel::O0,
            1 => OptLevel::O1,
            _ => OptLevel::O2,
        }
    }
}

/// The stack the whole command runs on. Reading, inlining and lowering walk a
/// program's structure recursively, and a main thread's stack is 1 MB on
/// Windows: a deep enough program runs out of it and kills the process. This
/// is address space reserved, and committed only as deep as a program needs.
const STACK: usize = 256 << 20;

fn main() {
    let cli = Cli::parse();
    let run = std::thread::Builder::new()
        .name("main".into())
        .stack_size(STACK)
        .spawn(move || command(cli))
        .expect("the main thread starts");
    // A panic has said what it was already; the exit status is Rust's own.
    std::process::exit(run.join().unwrap_or(101));
}

/// `cli` run, and the status to leave with.
fn command(cli: Cli) -> i32 {
    status::enable();
    let code = match cli.cmd {
        Cmd::Run {
            file,
            backend,
            opt,
            gc_stats,
            gc,
            profile_to,
            sample_every,
            sample_hz,
            train,
            calls,
            args,
        } => {
            let place = or_exit(cut::Place::beside(&file));
            let opt = opt.level();
            if let Some(gc) = gc {
                glade::heap::configure(glade::heap::GcConfig {
                    collector: match gc.as_str() {
                        "copying" => glade::heap::Collector::Copying,
                        _ => glade::heap::Collector::Generational,
                    },
                    ..glade::heap::GcConfig::from_env()
                });
            }
            if cut::is_library(&file) {
                // A library of what it exports to C is built, whatever else
                // was asked, and there is nothing to run.
                cut::build_for_glade(&file, &place, opt, calls.as_deref()).map(|lib| {
                    status::status("Built", lib.display().to_string());
                    0
                })
            } else if backend == "aot" && !train {
                cut::build_for_glade(&file, &place, opt, calls.as_deref()).and_then(|exe| {
                    std::process::Command::new(&exe)
                        .args(&args)
                        .status()
                        .map(|s| status::exit_code(&exe, s))
                        .map_err(|e| format!("{}: {e}", exe.display()))
                })
            } else {
                // The process is `glade`, not the program: what the program
                // was given is what followed `--`.
                cut_rt::args::set(args);
                let how = cut::GladeRun {
                    engine: if backend == "vm" {
                        Engine::Vm
                    } else {
                        Engine::Jit
                    },
                    opt,
                    gc_stats,
                    sampling: profile_to.map(|to| {
                        (
                            to,
                            glade::sched::Sampling {
                                every: sample_every,
                                hz: sample_hz,
                                depth: glade::profile::DEPTH,
                            },
                        )
                    }),
                    train: if train { calls.clone() } else { None },
                };
                match cut::run_on_glade(&file, &how) {
                    Ok(()) => Ok(0),
                    // The program's own failure, said bare and with status
                    // 1, as an executable says it: not `error: `, which is
                    // for a program that could not be run.
                    Err(cut::GladeFailure::Program(e)) => {
                        eprintln!("{e}");
                        Ok(1)
                    }
                    Err(cut::GladeFailure::Build(e)) => Err(e),
                }
            }
        }
        Cmd::Build {
            file,
            aot,
            opt,
            calls,
        } => {
            let place = or_exit(cut::Place::beside(&file));
            if aot || cut::is_library(&file) {
                cut::build_for_glade(&file, &place, opt.level(), calls.as_deref()).map(|built| {
                    status::status("Built", built.display().to_string());
                    0
                })
            } else {
                cut::kept_for_glade(&file).map(|()| 0)
            }
        }
        Cmd::Emit {
            what,
            file,
            opt,
            output,
        } => {
            if what == "image" {
                match &output {
                    Some(to) => cut::image_bytes(&file)
                        .and_then(|bytes| artifacts::write_bytes(to, &bytes))
                        .map(|()| 0),
                    None => {
                        Err("`glade emit image` is written to the file `--output` names"
                            .to_string())
                    }
                }
            } else {
                cut::emitted(&file, &what, opt.level()).and_then(|text| match &output {
                    Some(to) => artifacts::write_text(to, &text).map(|()| 0),
                    None => {
                        print!("{text}");
                        Ok(0)
                    }
                })
            }
        }
        Cmd::Dap => glade_dap::run().map(|()| 0).map_err(|e| e.to_string()),
    };
    match code {
        Ok(code) => code,
        Err(e) => {
            status::error(e);
            1
        }
    }
}

fn or_exit<T>(r: Result<T, String>) -> T {
    r.unwrap_or_else(|e| {
        status::error(e);
        std::process::exit(1)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_command_line_is_well_formed() {
        use clap::CommandFactory;
        super::Cli::command().debug_assert();
    }
}
