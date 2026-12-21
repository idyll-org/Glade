//! Running an image on Glade: on its interpreter alone, or with the JIT
//! compiling what runs often, and what its collector did.

use cut_rt::OptLevel;
use std::fmt;

/// How Glade runs a program's bytecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Engine {
    /// The interpreter alone.
    Vm,
    /// The interpreter, compiling each block to machine code once it has run
    /// often enough -- see `glade::jit`.
    #[default]
    Jit,
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Engine::Vm => "vm",
            Engine::Jit => "jit",
        })
    }
}

/// No practical limit. The bound exists so a test harness can ask for one.
const UNBOUNDED: u64 = u64::MAX;

/// With [`Engine::Jit`], a JIT for `image`, compiling what gets hot -- after
/// `IDYLL_JIT_THRESHOLD` entries, or the default.
pub fn native(
    image: &glade_bytecode::Program,
    engine: Engine,
    opt: OptLevel,
) -> Result<Option<glade::jit::Native<'_>>, String> {
    native_at(image, engine, glade::jit::Native::threshold_from_env(), opt)
}

/// [`native`], compiling a block the `threshold`th time it is entered.
fn native_at(
    image: &glade_bytecode::Program,
    engine: Engine,
    threshold: u32,
    opt: OptLevel,
) -> Result<Option<glade::jit::Native<'_>>, String> {
    match engine {
        Engine::Jit => glade::jit::Native::jit(image, threshold, opt).map(Some),
        Engine::Vm => Ok(None),
    }
}

/// What the bytecode VM's collector did during a run.
#[derive(Debug, Clone)]
pub struct GcStats {
    /// Green threads that finished, `main` included. Each had a heap of its
    /// own, and the rest of these figures are summed over them.
    pub threads: u64,
    pub collections: u64,
    /// Heap slots allocated and copied by collections, in total.
    pub allocated: u64,
    pub copied: u64,
    pub gc_nanos: u64,
    pub run_nanos: u64,
    /// The main thread's heap -- nursery and old generation -- and slots held in
    /// compact regions, at the end.
    pub heap_slots: usize,
    pub region_slots: usize,
    /// Every pause, across every thread.
    pub pauses: glade::pauses::Pauses,
    /// Slots promoted to old generations, marking cycles, and the time marking
    /// took on any thread -- mostly not the program's.
    pub promoted: u64,
    pub cycles: u64,
    pub mark_nanos: u64,
    /// Slots and blocks moved out of sparse old blocks.
    pub evacuated: u64,
    pub evacuated_blocks: u64,
    /// The main thread's old generation at the end, and what its last marking
    /// cycle found alive in it.
    pub old_slots: usize,
    pub old_live: usize,
}

impl fmt::Display for GcStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = |slots: u64| human_bytes(slots * glade::heap::SLOT_BYTES as u64);
        let share = if self.run_nanos == 0 {
            0.0
        } else {
            100.0 * self.gc_nanos as f64 / self.run_nanos as f64
        };
        write!(
            f,
            "gc: {} collections across {} thread{}, {:.1} ms paused ({share:.1}% of {:.1} ms)\n\
             gc: {} allocated, {} copied in nurseries, {} promoted\n\
             gc: {} marking cycle{}, {:.1} ms marking, {} evacuated from {} block{}\n\
             gc: old generation {}, {} alive when last marked\n\
             gc: heap {}, compact regions {}\n\
             gc: pauses {}",
            self.collections,
            self.threads,
            if self.threads == 1 { "" } else { "s" },
            self.gc_nanos as f64 / 1e6,
            self.run_nanos as f64 / 1e6,
            bytes(self.allocated),
            bytes(self.copied),
            bytes(self.promoted),
            self.cycles,
            if self.cycles == 1 { "" } else { "s" },
            self.mark_nanos as f64 / 1e6,
            bytes(self.evacuated),
            self.evacuated_blocks,
            if self.evacuated_blocks == 1 { "" } else { "s" },
            bytes(self.old_slots as u64),
            bytes(self.old_live as u64),
            bytes(self.heap_slots as u64),
            bytes(self.region_slots as u64),
            pauses(&self.pauses),
        )
    }
}

/// The pause percentiles worth knowing when latency matters: the typical one,
/// the tail, and the worst.
fn pauses(p: &glade::pauses::Pauses) -> String {
    if p.count == 0 {
        return "none".to_string();
    }
    format!(
        "p50 {}, p99 {}, p99.9 {}, max {}",
        human_nanos(p.percentile(0.5)),
        human_nanos(p.percentile(0.99)),
        human_nanos(p.percentile(0.999)),
        human_nanos(p.max_nanos),
    )
}

fn human_nanos(n: u64) -> String {
    match n {
        0..=999 => format!("{n} ns"),
        1_000..=999_999 => format!("{:.1} us", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.2} ms", n as f64 / 1e6),
        _ => format!("{:.2} s", n as f64 / 1e9),
    }
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut x = n as f64;
    let mut unit = 0;
    while x >= 1024.0 && unit + 1 < UNITS.len() {
        x /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{x:.1} {}", UNITS[unit])
    }
}

/// Run a compiled image on the VM, and say what its collector did.
pub fn run_image_with_stats(
    image: &glade_bytecode::Program,
    native: Option<&glade::jit::Native>,
) -> (Result<String, String>, Option<GcStats>) {
    let Some(entry) = image.entry else {
        return (Err("program has no entry point".to_string()), None);
    };
    let started = std::time::Instant::now();
    let outcome =
        glade::sched::run_native(image, native, entry, UNBOUNDED, glade::sched::workers());
    let s = outcome.stats;
    let stats = GcStats {
        threads: s.threads,
        collections: s.collections,
        allocated: s.allocated,
        copied: s.copied,
        gc_nanos: s.gc_nanos,
        run_nanos: started.elapsed().as_nanos() as u64,
        heap_slots: s.heap_slots,
        region_slots: s.region_slots,
        pauses: s.pauses,
        promoted: s.promoted,
        cycles: s.cycles,
        mark_nanos: s.mark_nanos,
        evacuated: s.evacuated,
        evacuated_blocks: s.evacuated_blocks,
        old_slots: s.old_slots,
        old_live: s.old_live,
    };
    (outcome.result.map_err(|e| e.msg), Some(stats))
}

/// Run `image` taking a sample every `every` blocks entered, and hand back what
/// the samples came to along with the result.
pub fn run_image_sampled(
    image: &glade_bytecode::Program,
    native: Option<&glade::jit::Native>,
    sampling: glade::sched::Sampling,
) -> (
    Result<String, String>,
    Option<glade::profile::Profile>,
    glade::sched::Stats,
) {
    let Some(entry) = image.entry else {
        return (
            Err("program has no entry point".to_string()),
            None,
            Default::default(),
        );
    };
    let outcome = glade::sched::run_sampled(
        image,
        native,
        entry,
        UNBOUNDED,
        glade::sched::workers(),
        Some(sampling),
    );
    (
        outcome.result.map_err(|e| e.msg),
        outcome.profile,
        outcome.stats,
    )
}
