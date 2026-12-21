//! One debugging session: a program of Cut built for debugging, running on
//! Glade's interpreter a step at a time, and everything a debugger asks of it
//! -- where it is, what the names hold, and how far to run before stopping
//! again.
//!
//! Nothing here speaks the protocol. [`crate::Adapter`] turns requests into
//! calls on a [`Session`] and its answers back into messages, which keeps
//! this testable with ordinary Rust and keeps the protocol code dull.
//!
//! # What it knows of the program
//!
//! Only what the Cut says (`docs/CUT.md`, "Positions and names"): its
//! positions (`@S:a-b s`) are where a step may stop, the files they are in
//! its `source`s, and its binders', definitions' and methods' shown names
//! (`x: i64 @"count" "Int"`, `def S @"main"`, `apply @"go"(..)`) what the
//! locals and the stack are called. A name the program does not show -- a
//! continuation, a temporary -- is not shown. Nothing here knows which
//! language the Cut was written from.
//!
//! # A call stack for a machine without one
//!
//! The machine has no `call` or `ret`: returning from a function is invoking
//! the continuation it was given, and that continuation is a frame on the
//! frame stack, or now and then a heap closure, laid out alike. Either way it
//! is a stack in every way that matters to a person reading one -- the
//! continuation captures what the caller will need when it resumes, including
//! *its* continuation -- so [`Session::frames`] walks that chain. The code
//! generator records which names are return continuations
//! ([`glade_bytecode::DebugInfo::returns`]) and which name each register and
//! each capture holds, and that is enough to draw the stack a source-level
//! debugger would.
//!
//! # Where a step stops
//!
//! At a *boundary*: the first instruction of a position. Stepping over and
//! out compare return continuations rather than counting frames: the frame a
//! step began in is identified by the continuation it will answer, which the
//! machine keeps current across collections ([`glade::Vm::pinned`]). Counting
//! frames would mean walking the whole chain at every boundary, which a deep
//! recursion makes quadratic.
//!
//! # One machine
//!
//! The program runs on one [`glade::Vm`], with no scheduler and no native
//! code: a thread operation (`spawn`, `atomically`) stops it with an error
//! saying threads cannot be debugged yet.

use cut_intern::InternedString;
use cut_rt::Loc;
use cut_rt::desc::{self, Desc};
use cut_rt::roles::{Role, TUPLE};
use glade::heap::Heap;
use glade::{Kind, Value, Vm};
use glade_bytecode::{DebugInfo, NameDesc, Pc, Program, Reg, Region};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A source file the program's positions are in.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Where it is on disk, if it is there.
    pub path: Option<PathBuf>,
    /// The path its `source` declaration gives.
    pub name: String,
    content: String,
    /// Byte offset of each line's start.
    line_starts: Vec<u32>,
}

impl SourceFile {
    pub fn new(path: Option<PathBuf>, name: String, content: String) -> SourceFile {
        let mut line_starts = vec![0];
        for (i, b) in content.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i as u32 + 1);
            }
        }
        SourceFile {
            path,
            name,
            content,
            line_starts,
        }
    }

    /// 1-based line and column of a byte offset. Columns count characters,
    /// which is what an editor shows for everything but astral-plane text.
    pub fn position(&self, offset: u32) -> (u32, u32) {
        let line = self.line_starts.partition_point(|&s| s <= offset).max(1) - 1;
        let start = self.line_starts[line] as usize;
        let end = (offset as usize).min(self.content.len());
        let col = self
            .content
            .get(start..end)
            .map_or(0, |s| s.chars().count());
        (line as u32 + 1, col as u32 + 1)
    }

    fn line_of(&self, offset: u32) -> u32 {
        self.position(offset).0
    }
}

/// A name the source wrote, as a register or a capture holds it.
#[derive(Debug, Clone)]
pub struct VarInfo {
    pub name: String,
    pub ty: String,
}

/// Why the program is not running.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    /// Paused before its first statement, because the launch asked for that,
    /// or on entering the function a launch asked to debug.
    Entry,
    Breakpoint,
    /// A step finished.
    Step,
    /// Someone asked it to stop.
    Pause,
    /// It failed. It can be inspected, but not resumed.
    Exception(String),
    /// It finished.
    Exited(Exit),
}

/// How a program finished.
#[derive(Debug, Clone, PartialEq)]
pub enum Exit {
    /// Its entry answered this value, shown.
    Returned(String),
    /// It called `Process.exit` with this status.
    Status(i32),
    /// It failed with this.
    Failed(String),
}

/// How to run until the next stop.
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    /// Until a breakpoint.
    Continue,
    /// To the next boundary anywhere.
    StepIn,
    /// To the next boundary in this function or the one it returns to.
    StepOver,
    /// To the next boundary in the function this one returns to.
    StepOut,
    /// To the first boundary inside the definition the image calls this
    /// (a symbol of Cut's), or a copy of it.
    Enter(String),
}

/// One frame of the reconstructed call stack.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The definition or function it is part of, as the program shows it.
    pub name: String,
    /// Where it is -- for a pending frame, where it will resume.
    pub loc: Option<Loc>,
    /// The names it can see, with their values.
    vars: Vec<(u32, Value)>,
}

/// A row in a variables view.
#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub ty: Option<String>,
    /// Non-zero when it can be expanded: pass it to [`Session::variables`].
    pub children: u32,
}

/// What a variables reference stands for, for as long as the program stays
/// stopped. Everything is renumbered when it runs again, which is the
/// protocol's rule too.
#[derive(Debug, Clone)]
enum Target {
    Locals(usize),
    Registers,
    Handlers,
    /// The clauses of one handler in force.
    Handler(Vec<(String, Value)>),
    Heap,
    Value(Value),
}

/// The scopes a frame offers.
#[derive(Debug, Clone)]
pub struct Scope {
    pub name: &'static str,
    pub reference: u32,
    /// Something to leave collapsed until asked.
    pub expensive: bool,
}

/// A function to debug rather than the program's entry: a definition, by
/// the name the program shows it by (`def S @"name"`) or its symbol, called
/// with these arguments, each a producer of Cut (`21`, `"text"`, `unit`,
/// `idyll:Std/Maybe.Just(1)`).
#[derive(Debug, Clone)]
pub struct Entry {
    pub function: String,
    pub args: Vec<String>,
    /// How what it answers is represented, as Cut writes a representation
    /// (`i64`, `str`, `ptr`), where the program has no call of it that says.
    pub result: Option<String>,
}

/// What a function a launch debugged came to, where nothing said how its
/// value is represented.
pub const UNSHOWN: &str = "(a value the program does not say the representation of: give the \
                           entry a `result`, such as \"i64\")";

/// Why a launch could not start.
pub type LaunchError = String;

/// The symbol the definition a debugged function is called from is given.
const ENTRY: &str = "glade:Debug/\"#entry\"";

/// What a frame of that definition is shown as.
const ENTRY_TITLE: &str = "(debug entry)";

/// What a program that starts a thread or a transaction stops with.
pub const THREADS: &str = "threads can't be debugged yet: the debugger runs the program on one \
                           machine, with no scheduler, and this is a thread or transaction \
                           operation";

pub struct Session {
    image: &'static Program,
    debug: &'static DebugInfo,
    vm: Vm<'static>,
    pub files: HashMap<u32, SourceFile>,
    vars: HashMap<u32, VarInfo>,
    /// What the program shows each definition as, by the name the image has
    /// for it (its symbol), where it says.
    titles: HashMap<InternedString, String>,
    /// What the program shows the function a block is part of as, where it
    /// is not its definition -- a local function's -- by a name only that
    /// function's blocks take.
    functions: HashMap<u32, String>,
    /// `boundary[pc]`: the first instruction of a position.
    boundary: Vec<bool>,
    /// `breakpoint[pc]`: a line breakpoint is set there.
    breakpoint: Vec<bool>,
    /// `entered[pc]`: a function breakpoint is set there.
    entered: Vec<bool>,
    /// What the program has written since the last look, to standard output
    /// and to standard error.
    output: Arc<Mutex<String>>,
    errors: Arc<Mutex<String>>,
    /// The status `Process.exit` was called with, once it has been.
    status: Arc<Mutex<Option<i32>>>,
    mode: Mode,
    /// Where the running step began, for [`Mode::StepIn`] and [`Mode::StepOver`].
    step_from: Option<(u32, u32)>,
    /// Stop checks are skipped for the one instruction a resume starts on:
    /// it is where the last stop was, and stopping there again would never
    /// move.
    resumed: bool,
    /// Whether the program has stopped at all yet. Before it has, the first
    /// instruction is not somewhere it already stopped, and a breakpoint on it
    /// has to count.
    has_stopped: bool,
    /// Set by a failure or by the end: nothing more will run.
    finished: Option<Stop>,
    /// The instruction a failure happened at.
    failed_at: Option<Pc>,
    refs: Vec<Target>,
    /// The symbol of the function a launch asked to debug, if it asked.
    pub function: Option<String>,
    /// Whether what it answers is a value nothing says the representation
    /// of, and so cannot be shown.
    unshown: bool,
    pub entry: Pc,
}

impl Session {
    /// The program of Cut in the file at `path`, built for debugging and
    /// stood at its entry, not yet run -- or at a call of `entry`'s function
    /// with `entry`'s arguments, where one is given.
    ///
    /// It is lowered as a debug build is (`cut::lower::debuggable`): with
    /// nothing inlined, and its positions and names kept.
    pub fn launch(path: &Path, entry: Option<&Entry>) -> Result<Session, LaunchError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot open {}: {e}", path_display(path)))?;
        let mut program = cut::parse(&text).map_err(|e| format!("{}:{e}", path_display(path)))?;
        let mut function = None;
        let mut answer = None;
        if let Some(entry) = entry {
            let def = find_def(&program, &entry.function)?;
            let symbol = def.symbol.to_string();
            answer = match &entry.result {
                Some(r) => Some(crate::result::named(r).ok_or_else(|| {
                    format!("`{r}` is not a representation: `i64`, `str`, `ptr` and the like")
                })?),
                None => crate::result::of(&program, &def.symbol),
            };
            if def.params.len() != entry.args.len() {
                let params: Vec<String> = def
                    .params
                    .iter()
                    .map(|b| match &b.shown {
                        Some(s) if s.ty.is_empty() => s.name.clone(),
                        Some(s) => format!("{}: {}", s.name, s.ty),
                        None => b.name.clone(),
                    })
                    .collect();
                return Err(format!(
                    "`{}` takes {} argument{} ({}), and {} {} given",
                    entry.function,
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    params.join(", "),
                    entry.args.len(),
                    if entry.args.len() == 1 { "was" } else { "were" },
                ));
            }
            if def.conts.len() != 1 {
                return Err(format!(
                    "`{}` takes {} continuations, and can only be debugged where it takes one",
                    entry.function,
                    def.conts.len()
                ));
            }
            // The call is a definition of its own, added to the text, so its
            // arguments are read as everything else is -- constructors,
            // strings, the program's own values.
            let added = format!(
                "\n\ndef {ENTRY} @{ENTRY_TITLE:?} (; k: ptr) =\n  {symbol}({}; k)\n",
                entry.args.join(", ")
            );
            program = cut::parse(&format!("{text}{added}")).map_err(|e| {
                format!(
                    "the arguments {} did not read as Cut: {e}",
                    entry.args.join(", ")
                )
            })?;
            program.entry = Some(cut::Symbol {
                lang: "glade".to_string(),
                package: "Debug".to_string(),
                path: vec!["#entry".to_string()],
            });
            // The value comes back to the debugger rather than being printed.
            program.answer = cut::Answer::None;
            function = Some(symbol);
        }
        if program.entry.is_none() {
            return Err(format!(
                "{} has no entry to run: name a function to debug",
                path_display(path)
            ));
        }
        let mut lowered = cut::lower::debuggable(&program)
            .map_err(|e| format!("the back end cannot compile this program: {e}"))?;
        // A program's entry answers `unit`, which a function need not: the
        // halt is told what it does, where that is known.
        let known = answer.as_ref().and_then(crate::result::lowered);
        if let (Some(rep), Some(start)) = (known, lowered.program.entry) {
            lowered.program.results.insert(start, rep);
        }
        let image = glade_codegen::compile_with_debug_info(&lowered.program).map_err(|e| e.msg)?;
        // A file read now is the file the positions were taken in, as far
        // as anything here can tell: one changed since shows the wrong lines.
        let files = program
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let path = PathBuf::from(&s.path);
                let content = std::fs::read_to_string(&path).unwrap_or_default();
                let path = path.is_file().then_some(path);
                (i as u32, SourceFile::new(path, s.path.clone(), content))
            })
            .collect();
        let vars = lowered
            .map
            .shown
            .iter()
            .map(|(n, s)| {
                (
                    n.0,
                    VarInfo {
                        name: s.name.clone(),
                        ty: s.ty.clone(),
                    },
                )
            })
            .collect();
        let titles = lowered
            .program
            .defs
            .iter()
            .filter_map(|d| Some((d.name, lowered.map.titles.get(&d.label)?.clone())))
            .collect();
        let functions = lowered
            .map
            .methods
            .iter()
            .map(|(n, t)| (n.0, t.clone()))
            .collect();
        let mut session = Session::from_parts(image, files, vars, titles)?;
        session.functions = functions;
        session.unshown = function.is_some() && known.is_none();
        session.function = function;
        Ok(session)
    }

    /// A session over an image compiled with debug information, given its
    /// source files by their ids, what each name is called and its type, and
    /// what each definition is called.
    pub fn from_parts(
        image: Program,
        files: HashMap<u32, SourceFile>,
        mut vars: HashMap<u32, VarInfo>,
        titles: HashMap<InternedString, String>,
    ) -> Result<Session, LaunchError> {
        // One program per session, and a session per process in practice: the
        // machine borrows its image for as long as it runs, and leaking one
        // image per launch is simpler than a self-referential struct.
        let image: &'static Program = Box::leak(Box::new(image));
        let debug: &'static DebugInfo = image
            .debug
            .as_deref()
            .ok_or("the program was compiled without debug information")?;
        let entry = image.entry.ok_or("the program has no entry point")?;
        // A specialized copy's variables go by the names of the originals.
        for (copy, original) in &debug.origins {
            if let Some(info) = vars.get(original).cloned() {
                vars.insert(*copy, info);
            }
        }

        let n = image.code.len();
        let mut boundary = vec![false; n];
        for (pc, slot) in boundary.iter_mut().enumerate() {
            let here = debug.loc(pc as Pc);
            if here.is_none() {
                continue;
            }
            // A continuation starts out in the position of the call that made
            // it. That is the right thing to show for it, and the wrong place
            // to stop: the call was already stopped at on the way in.
            if let Some(r) = debug.region_at(pc as Pc) {
                *slot = r.origin != here;
                continue;
            }
            *slot = pc == 0 || debug.loc(pc as Pc - 1) != here;
        }

        let output = Arc::new(Mutex::new(String::new()));
        let errors = Arc::new(Mutex::new(String::new()));
        let status = Arc::new(Mutex::new(None));
        let mut vm = Vm::new(image);
        let sink = output.clone();
        vm.io.output = Some(Box::new(move |s: &str| {
            sink.lock().unwrap_or_else(|p| p.into_inner()).push_str(s)
        }));
        let sink = errors.clone();
        vm.io.error = Some(Box::new(move |s: &str| {
            sink.lock().unwrap_or_else(|p| p.into_inner()).push_str(s)
        }));
        // Standard input is the protocol. A program that reads the console
        // under the debugger sees the end of input rather than stealing it.
        vm.io.input = Some(Box::new(|| None));
        // And the debugger outlives the program.
        let exited = status.clone();
        vm.io.exit = Some(Box::new(move |code| {
            *exited.lock().unwrap_or_else(|p| p.into_inner()) = Some(code)
        }));
        vm.start(entry);

        Ok(Session {
            image,
            debug,
            vm,
            files,
            vars,
            functions: HashMap::new(),
            titles,
            boundary,
            breakpoint: vec![false; n],
            entered: vec![false; n],
            output,
            errors,
            status,
            mode: Mode::Continue,
            step_from: None,
            resumed: false,
            has_stopped: false,
            finished: None,
            failed_at: None,
            refs: Vec::new(),
            function: None,
            unshown: false,
            entry,
        })
    }

    /// What the program has written to standard output since the last call.
    pub fn take_output(&mut self) -> String {
        std::mem::take(&mut *self.output.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// What the program has written to standard error since the last call.
    pub fn take_errors(&mut self) -> String {
        std::mem::take(&mut *self.errors.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn is_finished(&self) -> bool {
        self.finished.is_some()
    }

    // --- breakpoints ------------------------------------------------------

    /// Replace the breakpoints in the file at `path` with ones on `lines`.
    ///
    /// Answers, per requested line, the line the breakpoint really landed on --
    /// the first line at or just after it with code -- or `None` when there is
    /// none nearby.
    pub fn set_breakpoints(&mut self, path: &Path, lines: &[u32]) -> Vec<Option<u32>> {
        let wanted = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let ids: HashSet<u32> = self
            .files
            .iter()
            .filter(|(_, f)| {
                let named = PathBuf::from(&f.name);
                f.path.as_ref().unwrap_or(&named) == path
                    || f.path.as_ref().is_some_and(|p| {
                        std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()) == wanted
                    })
            })
            .map(|(id, _)| *id)
            .collect();

        // The first boundary of each line in each block, by line. Only the
        // first: a line holding a `let` and the call inside it has two, and a
        // breakpoint that stopped at both would take two presses to leave.
        let mut by_line: HashMap<u32, Vec<Pc>> = HashMap::new();
        let mut seen: HashSet<(Pc, u32)> = HashSet::new();
        for (pc, &b) in self.boundary.iter().enumerate() {
            if !b {
                continue;
            }
            let Some(loc) = self.debug.loc(pc as Pc) else {
                continue;
            };
            if !ids.contains(&loc.source) {
                continue;
            }
            let line = self.files[&loc.source].line_of(loc.span.start);
            let block = self.debug.region(pc as Pc).map_or(0, |r| r.entry);
            if seen.insert((block, line)) {
                by_line.entry(line).or_default().push(pc as Pc);
            }
        }

        for (pc, slot) in self.breakpoint.iter_mut().enumerate() {
            if let Some(loc) = self.debug.loc(pc as Pc)
                && ids.contains(&loc.source)
            {
                *slot = false;
            }
        }

        lines
            .iter()
            .map(|&line| {
                let (landed, pcs) =
                    (line..line + 3).find_map(|l| by_line.get(&l).map(|p| (l, p)))?;
                for &pc in pcs {
                    self.breakpoint[pc as usize] = true;
                }
                Some(landed)
            })
            .collect()
    }

    /// Replace the function breakpoints with ones on entering each function
    /// `names` names: by the name the program shows it by, or by its symbol.
    /// Answers, per name, where it stops -- the first position of each
    /// function of that name -- or `None` when no function has it.
    pub fn set_function_breakpoints(&mut self, names: &[String]) -> Vec<Option<Loc>> {
        self.entered.iter_mut().for_each(|b| *b = false);
        // Where each function begins: a definition's entry, and a method's
        // whose block the program shows by a name of its own.
        let starts: Vec<(Pc, String)> = self
            .debug
            .regions
            .iter()
            .filter(|r| {
                self.image.entries.contains(&r.entry)
                    || r.params.iter().any(|p| self.functions.contains_key(p))
            })
            .map(|r| (r.entry, self.region_title(r)))
            .collect();
        names
            .iter()
            .map(|name| {
                let mut at = None;
                for (entry, title) in &starts {
                    let region = self.debug.region_at(*entry).expect("a region's entry");
                    if title != name && &*region.name != name.as_str() {
                        continue;
                    }
                    // Its first position, where there is one: stopping
                    // there shows where the function is.
                    let pc = (region.entry..region.end)
                        .find(|&p| self.boundary[p as usize])
                        .unwrap_or(region.entry);
                    self.entered[pc as usize] = true;
                    at = at.or(self.debug.loc(pc).or_else(|| self.nearest_loc(pc)));
                }
                at
            })
            .collect()
    }

    // --- running ------------------------------------------------------------

    /// Start running in `mode`; [`Session::run`] does the running.
    pub fn resume(&mut self, mode: Mode) {
        self.refs.clear();
        self.step_from = self.line_at(self.vm.pc() as Pc);
        self.resumed = self.has_stopped;
        self.vm.pinned.clear();
        if !matches!(mode, Mode::Continue | Mode::Enter(_)) {
            let here = self.current_return();
            let parent = here.and_then(|k| self.parent_return(k));
            self.vm.pinned.push(here.unwrap_or(Value::Unit));
            self.vm.pinned.push(parent.unwrap_or(Value::Unit));
        }
        self.mode = mode;
    }

    /// Get ready to run until the function the launch asked to debug is
    /// entered. `false` if it asked for none, in which case nothing changes.
    pub fn resume_until_entered(&mut self) -> bool {
        match self.function.clone() {
            Some(f) => {
                self.resume(Mode::Enter(f));
                true
            }
            None => false,
        }
    }

    /// Stop at the first boundary, as a launch with `stopOnEntry` wants.
    pub fn stop_at_entry(&mut self) -> Option<Stop> {
        self.resume(Mode::StepIn);
        self.resumed = false;
        self.step_from = None;
        match self.run(u64::MAX) {
            Some(Stop::Step) => Some(Stop::Entry),
            other => other,
        }
    }

    /// Run at most `budget` instructions. `None` means it is still going.
    pub fn run(&mut self, budget: u64) -> Option<Stop> {
        if let Some(done) = &self.finished {
            return Some(done.clone());
        }
        for _ in 0..budget {
            let at = self.vm.pc() as Pc;
            if !std::mem::replace(&mut self.resumed, false)
                && let Some(stop) = self.should_stop(at)
            {
                self.refs.clear();
                self.has_stopped = true;
                return Some(stop);
            }
            match self.vm.step() {
                Ok(None) => {}
                Ok(Some(v)) => {
                    let shown = if self.unshown {
                        UNSHOWN.to_string()
                    } else {
                        self.vm.show(v)
                    };
                    let done = Stop::Exited(Exit::Returned(shown));
                    self.finished = Some(done.clone());
                    self.refs.clear();
                    return Some(done);
                }
                Err(e) if e.exited() => {
                    let code = self
                        .status
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .unwrap_or(0);
                    let done = Stop::Exited(Exit::Status(code));
                    self.finished = Some(done.clone());
                    self.refs.clear();
                    return Some(done);
                }
                Err(e) => {
                    let msg = if e.needs_scheduler() {
                        THREADS.to_string()
                    } else {
                        e.msg
                    };
                    self.failed_at = Some(at);
                    self.finished = Some(Stop::Exited(Exit::Failed(msg.clone())));
                    self.refs.clear();
                    return Some(Stop::Exception(msg));
                }
            }
        }
        None
    }

    fn should_stop(&self, pc: Pc) -> Option<Stop> {
        let i = pc as usize;
        if self.breakpoint.get(i).copied().unwrap_or(false)
            || self.entered.get(i).copied().unwrap_or(false)
        {
            return Some(Stop::Breakpoint);
        }
        if !self.boundary.get(i).copied().unwrap_or(false) {
            return None;
        }
        // Steps are by line, as a person reads code -- but a call that begins
        // on the line it was made from is still somewhere new, so a change of
        // frame counts as moving too.
        let moved = self.line_at(pc) != self.step_from;
        match &self.mode {
            Mode::Continue => None,
            Mode::Enter(name) => self
                .debug
                .region(pc)
                .is_some_and(|r| is_copy_of(&r.name, name))
                .then_some(Stop::Entry),
            Mode::StepIn => {
                let other_frame = self
                    .current_return()
                    .is_some_and(|k| k != self.vm.pinned[0]);
                (moved || other_frame).then_some(Stop::Step)
            }
            Mode::StepOver => {
                let k = self.current_return()?;
                let same = k == self.vm.pinned[0];
                let returned = k == self.vm.pinned[1];
                ((same && moved) || returned).then_some(Stop::Step)
            }
            Mode::StepOut => {
                let k = self.current_return()?;
                (k == self.vm.pinned[1]).then_some(Stop::Step)
            }
        }
    }

    /// The source and line of the instruction at `pc`.
    fn line_at(&self, pc: Pc) -> Option<(u32, u32)> {
        let loc = self.debug.loc(pc)?;
        Some((
            loc.source,
            self.files.get(&loc.source)?.line_of(loc.span.start),
        ))
    }

    /// The continuation the code at the current instruction will answer.
    fn current_return(&self) -> Option<Value> {
        let pc = self.here();
        self.debug
            .env(pc)
            .iter()
            .find(|(name, _)| self.debug.returns.contains(name))
            .and_then(|(_, r)| self.described(pc, *r))
    }

    /// The return continuation of whoever called the function `k` belongs to.
    ///
    /// A continuation that captures a function's return continuation is that
    /// function's; one that captures only another of the function's own
    /// continuations is still inside the same call -- `f (g x)` waiting for `g`
    /// before it waits for `f` -- so the walk goes through it.
    ///
    /// One that captures neither is the body of a `handle`: where its value
    /// goes is in a `Ref` it captures, not in the continuation itself, because
    /// a resumption can move it -- see the evidence passing in `cut::lower`.
    /// The walk goes on from whatever that `Ref` holds.
    fn parent_return(&self, k: Value) -> Option<Value> {
        let mut k = k;
        // A chain within one call is as long as its nesting, so this is bounded
        // by the program's shape; the cap is for a cycle nothing should build.
        for _ in 0..10_000 {
            let (region, a) = self.continuation(k)?;
            let heap = self.vm.heap();
            let named = |set: &HashSet<u32>| {
                (0..heap.len(a))
                    .find(|&i| region.params.get(i).is_some_and(|p| set.contains(p)))
                    .map(|i| heap.field(a, i))
            };
            if let Some(caller) = named(&self.debug.returns) {
                return Some(caller);
            }
            k = match named(&self.debug.continuations) {
                Some(inner) => inner,
                None => (0..heap.len(a)).map(|i| heap.field(a, i)).find_map(|f| {
                    let r = f
                        .addr()
                        .filter(|r| heap.is_object(*r) && heap.kind(*r) == Kind::Ref)?;
                    let target = heap.field(r, 0);
                    self.continuation(target).map(|_| target)
                })?,
            };
        }
        None
    }

    /// Where invoking the closure or frame at `a` goes: a frame carries its
    /// pc, a closure a method table.
    fn entry_of(&self, heap: &Heap, a: u32) -> Option<u32> {
        if heap.kind(a) == Kind::Frame {
            Some(heap.meta(a))
        } else {
            self.image
                .methods
                .get(heap.meta(a) as usize)
                .and_then(|t| t.first())
                .copied()
        }
    }

    /// `k`'s block, if it is a continuation this program built.
    fn continuation(&self, k: Value) -> Option<(&'static Region, u32)> {
        let a = k.addr()?;
        let heap = self.vm.heap();
        if !heap.is_object(a) || !matches!(heap.kind(a), Kind::Closure | Kind::Frame) {
            return None;
        }
        // Table 0 is the machine's own halt continuation: the bottom of the
        // stack.
        if heap.kind(a) == Kind::Closure && heap.meta(a) == 0 {
            return None;
        }
        let entry = self.entry_of(heap, a)?;
        Some((self.debug.region_at(entry)?, a))
    }

    /// The instruction a stopped program is at: the next one to run, or the
    /// one that failed.
    fn here(&self) -> Pc {
        self.failed_at.unwrap_or(self.vm.pc() as Pc)
    }

    /// What register `r` holds at `pc`, when the debug information can say: a
    /// register is only a word, and what it is comes from the name there and
    /// that name's descriptor.
    fn described(&self, pc: Pc, r: Reg) -> Option<Value> {
        let env = self.debug.env(pc);
        let (name, _) = env.iter().find(|(_, x)| *x == r)?;
        let d = match *self.debug.descs.get(name)? {
            NameDesc::Known(d) => d,
            NameDesc::Var(held) => {
                let (_, dr) = env.iter().find(|(n, _)| *n == held)?;
                self.vm.register(*dr as usize) as Desc
            }
        };
        (d != desc::ANY && (0..16).contains(&d)).then(|| self.vm.register_as(r as usize, d))
    }

    // --- looking ------------------------------------------------------------

    /// The call stack, innermost first, at most `max` deep.
    pub fn frames(&self, max: usize) -> Vec<Frame> {
        let pc = self.here();
        let mut out = Vec::new();
        let env = self.debug.env(pc);
        out.push(Frame {
            name: self
                .debug
                .region(pc)
                .map_or("?".to_string(), |r| self.region_title(r)),
            loc: self.debug.loc(pc).or_else(|| self.nearest_loc(pc)),
            vars: env
                .iter()
                .filter_map(|(n, r)| Some((*n, self.described(pc, *r)?)))
                .collect(),
        });
        let mut k = self.current_return();
        while out.len() < max {
            let Some((region, a)) = k.and_then(|k| self.continuation(k)) else {
                break;
            };
            let heap = self.vm.heap();
            let captures = heap.len(a);
            let vars = (0..captures)
                .filter_map(|i| region.params.get(i).map(|p| (*p, heap.field(a, i))))
                .collect();
            out.push(Frame {
                name: self.region_title(region),
                // Where it is waiting: the call that made the continuation.
                loc: region.origin.or_else(|| self.nearest_loc(region.entry)),
                vars,
            });
            k = self.parent_return(k.expect("walked above"));
        }
        out
    }

    /// What a frame of the block `r` is shown as: the function it is part of,
    /// where the program says, and otherwise its definition.
    fn region_title(&self, r: &Region) -> String {
        if let Some(title) = r.params.iter().find_map(|p| self.functions.get(p)) {
            return title.clone();
        }
        match self.titles.get(&r.name) {
            Some(title) => title.clone(),
            None if &*r.name == ENTRY => ENTRY_TITLE.to_string(),
            None => r.name.to_string(),
        }
    }

    /// The handlers in force, innermost first: each the effect it handles,
    /// and its clauses by their operations.
    ///
    /// They are the evidence the running code was handed: a list of `#ev(key,
    /// clause, target, rest)` entries (`docs/CUT.md`, "Evidence"), in one of
    /// its registers. A `handle` puts an entry for each operation it
    /// handles, all with the one target its value goes to, which is what
    /// tells one handler's from the next's.
    fn handlers(&self) -> Vec<Handler> {
        let heap = self.vm.heap();
        let entry = |v: Value| {
            v.addr().filter(|a| {
                heap.is_object(*a)
                    && heap.kind(*a) == Kind::Data
                    && self.image.ctor(heap.meta(*a)).is_some_and(|c| {
                        matches!(
                            &*c,
                            cut_rt::roles::evidence::ENTRY | cut_rt::roles::evidence::TAIL
                        )
                    })
            })
        };
        let pc = self.here();
        let Some(mut at) = (0..self.vm.live()).find_map(|r| entry(self.described(pc, r as Reg)?))
        else {
            return Vec::new();
        };
        let mut out: Vec<Handler> = Vec::new();
        loop {
            let key = match heap.field(at, 0) {
                Value::Str(s) => s.to_string(),
                other => other.kind().to_string(),
            };
            let (effect, op) = match key.rsplit_once('.') {
                Some((e, o)) => (e.to_string(), o.to_string()),
                None => (String::new(), key.clone()),
            };
            let target = heap.field(at, 2);
            let clause = heap.field(at, 1);
            match out.last_mut() {
                Some(h) if h.target == target && h.effect == effect => h.clauses.push((op, clause)),
                _ => out.push(Handler {
                    effect,
                    target,
                    clauses: vec![(op, clause)],
                }),
            }
            match entry(heap.field(at, 3)) {
                Some(next) => at = next,
                None => break,
            }
        }
        // A handle puts its clauses' entries on in front of what is there,
        // one at a time: the list has them last first.
        for h in &mut out {
            h.clauses.reverse();
        }
        out
    }

    /// The first position at or after `pc` in its block.
    fn nearest_loc(&self, pc: Pc) -> Option<Loc> {
        let end = self.debug.region(pc).map_or(pc + 1, |r| r.end);
        (pc..end).find_map(|p| self.debug.loc(p))
    }

    pub fn file(&self, loc: Loc) -> Option<&SourceFile> {
        self.files.get(&loc.source)
    }

    /// The scopes of frame `frame`.
    pub fn scopes(&mut self, frame: usize) -> Vec<Scope> {
        let mut out = vec![Scope {
            name: "Locals",
            reference: self.reference(Target::Locals(frame)),
            expensive: false,
        }];
        if frame == 0 {
            out.push(Scope {
                name: "Handlers",
                reference: self.reference(Target::Handlers),
                expensive: false,
            });
            out.push(Scope {
                name: "Registers",
                reference: self.reference(Target::Registers),
                expensive: true,
            });
            out.push(Scope {
                name: "Heap",
                reference: self.reference(Target::Heap),
                expensive: true,
            });
        }
        out
    }

    fn reference(&mut self, t: Target) -> u32 {
        self.refs.push(t);
        self.refs.len() as u32
    }

    /// The rows behind a reference from [`Session::scopes`] or a [`Variable`].
    pub fn variables(&mut self, reference: u32) -> Vec<Variable> {
        let Some(target) = self.refs.get(reference.wrapping_sub(1) as usize).cloned() else {
            return Vec::new();
        };
        match target {
            Target::Locals(frame) => {
                let Some(f) = self.frames(frame + 1).into_iter().nth(frame) else {
                    return Vec::new();
                };
                let mut seen = HashSet::new();
                let mut rows = Vec::new();
                let mut vars = f.vars;
                // Newest first, so a shadowed name shows its current binding:
                // a program of Cut's names are numbered as they are bound.
                vars.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
                for (name, value) in vars {
                    let Some(info) = self.vars.get(&name).cloned() else {
                        continue;
                    };
                    if !seen.insert(info.name.clone()) {
                        continue;
                    }
                    let ty = Some(info.ty).filter(|t| !t.is_empty());
                    rows.push((name, self.row(info.name, value, ty)));
                }
                // And shown in the order they were bound.
                rows.sort_by_key(|(n, _)| *n);
                rows.into_iter().map(|(_, row)| row).collect()
            }
            Target::Registers => {
                let pc = self.here();
                let names: HashMap<u8, u32> =
                    self.debug.env(pc).iter().map(|(n, r)| (*r, *n)).collect();
                (0..self.vm.live())
                    .map(|r| {
                        let label = match names.get(&(r as u8)).and_then(|n| self.vars.get(n)) {
                            Some(info) => format!("r{r} ({})", info.name),
                            None => format!("r{r}"),
                        };
                        match self.described(pc, r as Reg) {
                            Some(v) => self.row(label, v, None),
                            None => Variable {
                                name: label,
                                value: format!("{:#x}", self.vm.register(r)),
                                ty: None,
                                children: 0,
                            },
                        }
                    })
                    .collect()
            }
            Target::Handlers => self
                .handlers()
                .into_iter()
                .map(|h| {
                    let ops: Vec<&str> = h.clauses.iter().map(|(o, _)| o.as_str()).collect();
                    let value = format!("handles {}", ops.join(", "));
                    let name = h
                        .effect
                        .rsplit(['/', '.'])
                        .next()
                        .unwrap_or(&h.effect)
                        .to_string();
                    Variable {
                        name,
                        value,
                        ty: Some(h.effect.clone()).filter(|e| !e.is_empty()),
                        children: self.reference(Target::Handler(h.clauses)),
                    }
                })
                .collect(),
            Target::Handler(clauses) => clauses
                .into_iter()
                .map(|(op, clause)| self.row(op, clause, None))
                .collect(),
            Target::Heap => {
                let heap = self.vm.heap();
                let (collections, allocated) = (heap.collections, heap.allocated);
                let (used, capacity) = (heap.used(), heap.capacity());
                let plain = |name: &str, value: String| Variable {
                    name: name.to_string(),
                    value,
                    ty: None,
                    children: 0,
                };
                vec![
                    plain("used", format!("{used} slots")),
                    plain("capacity", format!("{capacity} slots")),
                    plain("collections", collections.to_string()),
                    plain("allocated", format!("{allocated} slots in total")),
                    plain("instructions", self.vm.steps.to_string()),
                    plain("pc", self.here().to_string()),
                ]
            }
            Target::Value(v) => self.children(v),
        }
    }

    /// Look a name up in frame `frame`, the way a hover or a watch asks.
    pub fn evaluate(&mut self, frame: usize, expr: &str) -> Option<Variable> {
        let f = self.frames(frame + 1).into_iter().nth(frame)?;
        let name = expr.trim();
        // The newest binding of the name, as the locals show it.
        let (n, value) = f
            .vars
            .iter()
            .filter(|(n, _)| self.vars.get(n).is_some_and(|i| i.name == name))
            .max_by_key(|(n, _)| *n)?;
        let ty = self
            .vars
            .get(n)
            .map(|i| i.ty.clone())
            .filter(|t| !t.is_empty());
        Some(self.row(name.to_string(), *value, ty))
    }

    fn row(&mut self, name: String, v: Value, ty: Option<String>) -> Variable {
        // A generic function's variable has a type variable for its static
        // type. The value knows what it is, for the kinds that carry it -- the
        // numbers, which a function generic over its number type is full of.
        let ty = match ty {
            Some(t) if is_type_variable(&t) => match v {
                Value::Obj(a) if self.vm.heap().is_object(a) => match self.vm.heap().kind(a) {
                    Kind::BigInt => Some("BigInt".to_string()),
                    Kind::Str => Some("String".to_string()),
                    _ => Some(t),
                },
                Value::Obj(_) => Some(t),
                other => Some(other.kind().to_string()),
            },
            other => other,
        };
        let children = if self.has_children(v) {
            self.reference(Target::Value(v))
        } else {
            0
        };
        Variable {
            name,
            value: self.preview(v, 5),
            ty,
            children,
        }
    }

    fn has_children(&self, v: Value) -> bool {
        let Some(a) = v.addr() else { return false };
        let heap = self.vm.heap();
        if !heap.is_object(a) {
            return false;
        }
        match heap.kind(a) {
            Kind::Array | Kind::Bytes => heap.array_len(a) > 0,
            Kind::Data => {
                heap.len(a) > 0 && !self.list_items(v).is_some_and(|items| items.is_empty())
            }
            Kind::MutArray
            | Kind::Record
            | Kind::Closure
            | Kind::Frame
            | Kind::Ref
            | Kind::Compact => heap.len(a) > 0,
            _ => false,
        }
    }

    fn children(&mut self, v: Value) -> Vec<Variable> {
        let Some(a) = v.addr() else { return Vec::new() };
        let heap = self.vm.heap();
        if !heap.is_object(a) {
            return Vec::new();
        }
        if heap.kind(a) == Kind::Data
            && let Some(items) = self.list_items(v)
        {
            return items
                .into_iter()
                .take(1000)
                .enumerate()
                .map(|(i, f)| self.row(format!("[{i}]"), f, None))
                .collect();
        }
        let n = heap.len(a);
        let fields: Vec<Value> = match heap.kind(a) {
            Kind::Array | Kind::Bytes => (0..heap.array_len(a).min(1000))
                .map(|i| heap.array_value(a, i))
                .collect(),
            _ => (0..n.min(1000)).map(|i| heap.field(a, i)).collect(),
        };
        match heap.kind(a) {
            Kind::Record => fields
                .chunks(2)
                .map(|pair| {
                    let label = match pair[0] {
                        Value::Str(s) => s.to_string(),
                        _ => "?".to_string(),
                    };
                    self.row(label, pair.get(1).copied().unwrap_or(Value::Unit), None)
                })
                .collect(),
            Kind::Array | Kind::Bytes | Kind::MutArray => fields
                .into_iter()
                .enumerate()
                .map(|(i, f)| self.row(format!("[{i}]"), f, None))
                .collect(),
            Kind::Closure | Kind::Frame => {
                let entry = self.entry_of(heap, a);
                let params = entry
                    .and_then(|pc| self.debug.region_at(pc))
                    .map(|r| r.params.clone())
                    .unwrap_or_default();
                fields
                    .into_iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let name = params
                            .get(i)
                            .and_then(|p| self.vars.get(p))
                            .map_or_else(|| format!("capture {i}"), |v| v.name.clone());
                        self.row(name, f, None)
                    })
                    .collect()
            }
            Kind::Ref | Kind::Compact => fields
                .into_iter()
                .map(|f| self.row("contents".to_string(), f, None))
                .collect(),
            Kind::Data => {
                // A constructor's fields by their names, where it has them.
                let labels = self
                    .image
                    .ctor(heap.meta(a))
                    .and_then(|c| self.image.ctor_fields.get(&c))
                    .cloned()
                    .unwrap_or_default();
                fields
                    .into_iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let label = labels
                            .get(i)
                            .map_or_else(|| i.to_string(), |l| l.to_string());
                        self.row(label, f, None)
                    })
                    .collect()
            }
            _ => fields
                .into_iter()
                .enumerate()
                .map(|(i, f)| self.row(i.to_string(), f, None))
                .collect(),
        }
    }

    /// The role the constructor called `name` plays, if any.
    fn role_of(&self, name: &str) -> Option<Role> {
        self.image
            .roles
            .iter()
            .find(|(_, c)| &**c == name)
            .map(|(r, _)| *r)
    }

    /// A list's elements, if `v` is one.
    fn list_items(&self, v: Value) -> Option<Vec<Value>> {
        let heap = self.vm.heap();
        let mut out = Vec::new();
        let mut cur = v;
        // A list as long as this is shown as long as this.
        while out.len() <= 100_000 {
            let a = cur.addr()?;
            if !heap.is_object(a) || heap.kind(a) != Kind::Data {
                return None;
            }
            let name = self.image.ctor(heap.meta(a))?;
            match (self.role_of(&name), heap.len(a)) {
                (Some(Role::Nil), 0) => return Some(out),
                (Some(Role::Cons), 2) => {
                    out.push(heap.field(a, 0));
                    cur = heap.field(a, 1);
                }
                _ => return None,
            }
        }
        Some(out)
    }

    /// A short rendering of `v`, `depth` levels deep at most.
    fn preview(&self, v: Value, depth: usize) -> String {
        let mut out = String::new();
        self.preview_into(&mut out, v, depth, &mut 60);
        out
    }

    fn preview_into(&self, out: &mut String, v: Value, depth: usize, budget: &mut usize) {
        if *budget == 0 {
            out.push('…');
            return;
        }
        *budget -= 1;
        let a = match v {
            Value::Obj(a) => a,
            Value::Str(s) => {
                let text: String = s.chars().take(80).collect();
                out.push_str(&format!("{text:?}"));
                return;
            }
            other => {
                out.push_str(&self.vm.show(other));
                return;
            }
        };
        let heap = self.vm.heap();
        if !heap.is_object(a) {
            out.push_str("<dangling>");
            return;
        }
        let n = heap.len(a);
        match heap.kind(a) {
            Kind::Str => {
                let bytes = heap.packed_bytes_in(a, 0, 4 * 80);
                let text: String = String::from_utf8_lossy(&bytes).chars().take(80).collect();
                out.push_str(&format!("{text:?}"));
            }
            Kind::BigInt => out.push_str(&self.vm.show(v)),
            Kind::Resume | Kind::Stack => out.push_str("<resumption>"),
            Kind::Channel => out.push_str("<channel>"),
            Kind::Task => out.push_str("<thread>"),
            Kind::TVar => out.push_str("<tvar>"),
            Kind::Ref => {
                out.push_str("ref ");
                self.nested(out, heap.field(a, 0), depth, budget);
            }
            Kind::Compact => {
                out.push_str("compact ");
                self.nested(out, heap.field(a, 0), depth, budget);
            }
            Kind::Closure | Kind::Frame => {
                let entry = self.entry_of(heap, a);
                let name = entry
                    .and_then(|pc| self.debug.region_at(pc))
                    .map(|r| self.region_title(r));
                match name {
                    Some(name) => out.push_str(&format!("<function in {name}>")),
                    None => out.push_str("<function>"),
                }
            }
            Kind::Array | Kind::Bytes | Kind::MutArray => {
                let mutable = heap.kind(a) == Kind::MutArray;
                if mutable {
                    out.push_str("mut ");
                }
                out.push_str("#[");
                let n = if mutable { n } else { heap.array_len(a) };
                self.list(
                    out,
                    (0..n).map(|i| {
                        if mutable {
                            heap.field(a, i)
                        } else {
                            heap.array_value(a, i)
                        }
                    }),
                    ", ",
                    depth,
                    budget,
                );
                out.push(']');
            }
            Kind::Record => {
                out.push_str("{ ");
                for j in 0..n / 2 {
                    if j > 0 {
                        out.push_str(", ");
                    }
                    if *budget == 0 || depth == 0 {
                        out.push('…');
                        break;
                    }
                    if let Value::Str(l) = heap.field(a, 2 * j) {
                        out.push_str(&format!("{l} = "));
                    }
                    self.preview_into(out, heap.field(a, 2 * j + 1), depth - 1, budget);
                }
                out.push_str(" }");
            }
            Kind::Data => {
                let ctor = self
                    .image
                    .ctor(heap.meta(a))
                    .map(|c| c.to_string())
                    .unwrap_or_default();
                let bare = ctor.rsplit(['.', '/']).next().unwrap_or(&ctor).to_string();
                if ctor == TUPLE {
                    out.push('(');
                    self.list(out, (0..n).map(|i| heap.field(a, i)), ", ", depth, budget);
                    out.push(')');
                } else if let Some(items) = self.list_items(v) {
                    out.push('[');
                    self.list(out, items.into_iter(), "; ", depth, budget);
                    out.push(']');
                } else if n == 0 {
                    out.push_str(&bare);
                } else {
                    out.push_str(&bare);
                    out.push('(');
                    self.list(out, (0..n).map(|i| heap.field(a, i)), ", ", depth, budget);
                    out.push(')');
                }
            }
        }
    }

    /// A value inside another.
    fn nested(&self, out: &mut String, v: Value, depth: usize, budget: &mut usize) {
        if depth == 0 {
            out.push('…');
            return;
        }
        self.preview_into(out, v, depth - 1, budget);
    }

    fn list(
        &self,
        out: &mut String,
        items: impl Iterator<Item = Value>,
        separator: &str,
        depth: usize,
        budget: &mut usize,
    ) {
        for (i, v) in items.enumerate() {
            if i > 0 {
                out.push_str(separator);
            }
            if *budget == 0 || depth == 0 {
                out.push('…');
                return;
            }
            self.preview_into(out, v, depth - 1, budget);
        }
    }
}

/// One handler in force: the effect it handles, where its value goes, and
/// its clauses, by operation.
struct Handler {
    effect: String,
    target: Value,
    clauses: Vec<(String, Value)>,
}

/// The definition `name` names: the one the program shows by that name, or
/// the one whose symbol it is.
fn find_def<'p>(program: &'p cut::Program, name: &str) -> Result<&'p cut::Def, LaunchError> {
    let by_symbol = program.defs.iter().find(|d| d.symbol.to_string() == name);
    if let Some(d) = by_symbol {
        return Ok(d);
    }
    let shown: Vec<&cut::Def> = program
        .defs
        .iter()
        .filter(|d| d.shown.as_deref() == Some(name))
        .collect();
    match shown.as_slice() {
        [d] => Ok(d),
        [] => Err(format!(
            "no definition is shown as `{name}` or has it for its symbol"
        )),
        many => Err(format!(
            "more than one definition is shown as `{name}`; name one by its symbol: {}",
            many.iter()
                .map(|d| d.symbol.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Is the block named `block` part of the definition with the symbol
/// `symbol`, or a copy of it the lowering made (`symbol.<representations>`)?
fn is_copy_of(block: &str, symbol: &str) -> bool {
    block == symbol
        || block
            .strip_prefix(symbol)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// A path as a person writes it: without the `\\?\` prefix `canonicalize`
/// gives on Windows, which an editor would not recognise as the same file.
pub fn plain_path(p: &str) -> String {
    match p.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(unc) => format!(r"\\{unc}"),
            None => rest.to_string(),
        },
        None => p.to_string(),
    }
}

fn path_display(p: &Path) -> String {
    plain_path(&p.display().to_string())
}

/// `a`, `n1`: a type that is only a variable.
fn is_type_variable(ty: &str) -> bool {
    let mut chars = ty.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_alphanumeric())
}
