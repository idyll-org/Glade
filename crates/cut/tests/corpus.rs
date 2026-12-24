//! Idyll's Cut corpus, run by the reference interpreter and by the AxCut
//! machine: every program in `cut-corpus/` of the Idyll repository, against
//! what its `.expect` says.
//!
//! The corpus is Glade's copy of it, `tests/corpus` (copied by
//! `scripts/corpus.sh`, and run on `glade` by
//! `crates/glade-cli/tests/corpus.rs`), or the directory `CUT_CORPUS` names
//! -- an Idyll checkout's `cut-corpus/`, say, to try a newer one before it is
//! copied. Each program is `NAME.cut` and `NAME.expect`: the expect file's
//! `prints:` lines, each with a newline, then its `answer:` text with none,
//! are the program's standard output, and `exit:` its status. A program whose
//! expect file says `nondeterministic` -- it rolls dice or reads the clock --
//! is held to its status alone.

use cut::interp::{Options, run};
use cut::parse;
use std::path::{Path, PathBuf};

/// The programs the reference interpreter is known to disagree with, each
/// with why. A program listed here that agrees fails the test, as one that
/// is not in the corpus does, so that the list is only ever what is wrong
/// today.
const KNOWN_FAILURES: &[(&str, &str)] = &[("pure/handwritten-0115", STRAY_FIELD)];

/// The same for the AxCut machine, held to the answers the `.expect` files
/// give.
const MACHINE_KNOWN_FAILURES: &[(&str, &str)] = &[
    ("handlers/handwritten-0148", BYTE_AT_I64),
    ("handlers/handwritten-0156", BYTE_AT_I64),
    ("handlers/tutorial-md-3434", BYTE_AT_I64),
    ("pure/handwritten-0043", BYTE_AT_I64),
    ("pure/handwritten-0087", BYTE_AT_I64),
    ("pure/handwritten-0110", BYTE_AT_I64),
    ("pure/handwritten-0111", BYTE_AT_I64),
    ("pure/handwritten-0114", BYTE_AT_I64),
    ("pure/handwritten-0115", STRAY_FIELD),
    ("pure/handwritten-0116", BYTE_AT_I64),
    ("pure/handwritten-0117", BYTE_AT_I64),
    ("pure/handwritten-0119", BYTE_AT_I64),
    ("pure/handwritten-0122", BYTE_AT_I64),
    ("pure/handwritten-0124", BYTE_AT_I64),
    ("pure/handwritten-0126", BYTE_AT_I64),
    ("pure/handwritten-0128", BYTE_AT_I64),
    ("pure/handwritten-0132", BYTE_AT_I64),
    ("pure/handwritten-0133", BYTE_AT_I64),
    ("pure/handwritten-0135", BYTE_AT_I64),
    ("pure/handwritten-0138", BYTE_AT_I64),
    ("pure/handwritten-0142", BYTE_AT_I64),
    ("pure/handwritten-0147", BYTE_AT_I64),
    ("pure/tutorial-0005", BYTE_AT_I64),
    ("pure/tutorial-0006", BYTE_AT_I64),
    ("pure/tutorial-0044", BYTE_AT_I64),
    ("pure/tutorial-md-0380", BYTE_AT_I64),
    ("pure/tutorial-md-0397", BYTE_AT_I64),
    ("pure/tutorial-md-0409", BYTE_AT_I64),
    ("pure/tutorial-md-0411", BYTE_AT_I64),
    ("pure/tutorial-md-0421", BYTE_AT_I64),
    ("pure/tutorial-md-0423", BYTE_AT_I64),
    ("pure/tutorial-md-0437", BYTE_AT_I64),
    ("pure/tutorial-md-0441", BYTE_AT_I64),
    ("pure/tutorial-md-0456", BYTE_AT_I64),
    ("pure/tutorial-md-0458", BYTE_AT_I64),
    ("pure/tutorial-md-0475", BYTE_AT_I64),
    ("pure/tutorial-md-1596", BYTE_AT_I64),
    ("pure/tutorial-md-1807", BYTE_AT_I64),
    ("pure/tutorial-md-2001", BYTE_AT_I64),
];

const STRAY_FIELD: &str =
    "Idyll's lowering builds `List.Nil` with a stray field, which a case then binds none of";

const BYTE_AT_I64: &str = "Idyll binds what `stringByteAt` answers, a `u8`, at `i64`, \
     which the machine's check of representations refuses";

struct Expect {
    /// The `prints:` lines, each with its newline.
    prints: String,
    /// The `answer:` text.
    answer: String,
    status: i64,
    /// Only the status is checked.
    nondeterministic: bool,
}

impl Expect {
    /// The whole of standard output.
    fn output(&self) -> String {
        format!("{}{}", self.prints, self.answer)
    }
}

fn expect(text: &str) -> Expect {
    let mut prints = String::new();
    let mut answer = String::new();
    let mut status = 0;
    let mut nondeterministic = false;
    for line in text.lines() {
        if line.trim() == "nondeterministic" {
            nondeterministic = true;
        }
        if let Some(rest) = line.strip_prefix("prints:") {
            prints.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            prints.push('\n');
        } else if let Some(rest) = line.strip_prefix("answer:") {
            answer = rest.strip_prefix(' ').unwrap_or(rest).to_string();
        } else if let Some(rest) = line.strip_prefix("exit:") {
            status = rest.trim().parse().unwrap_or(-1);
        }
    }
    Expect {
        prints,
        answer,
        status,
        nondeterministic,
    }
}

fn programs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for p in entries.flatten().map(|e| e.path()) {
        if p.is_dir() {
            programs(&p, out);
        } else if p.extension().is_some_and(|e| e == "cut") {
            out.push(p);
        }
    }
}

/// A program of the corpus: its name -- `pure/handwritten-0115`, with `/`
/// on every system -- and what it is and should do.
struct Program {
    name: String,
    text: String,
    want: Option<Expect>,
}

/// Every program of the corpus, in order of name.
fn corpus() -> Vec<Program> {
    let root = match std::env::var_os("CUT_CORPUS") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus"),
    };
    let mut files = Vec::new();
    programs(&root, &mut files);
    files.sort();
    assert!(
        !files.is_empty(),
        "no `.cut` files under {}",
        root.display()
    );
    files
        .iter()
        .map(|cut| {
            let name = cut.strip_prefix(&root).unwrap_or(cut).with_extension("");
            Program {
                name: name.to_string_lossy().replace('\\', "/"),
                text: std::fs::read_to_string(cut).expect("a .cut file reads"),
                want: std::fs::read_to_string(cut.with_extension("expect"))
                    .ok()
                    .map(|t| expect(&t)),
            }
        })
        .collect()
}

/// Put what is wrong with program `name` -- `why`, or nothing if it agrees --
/// where it goes: among the known failures if `list` has it, and among the
/// bad otherwise -- or if it is listed and agrees, since the list is wrong
/// then.
fn sort(
    list: &[(&str, &str)],
    name: &str,
    why: Vec<String>,
    bad: &mut Vec<String>,
    known: &mut Vec<String>,
) {
    match (why.is_empty(), list.iter().find(|(n, _)| *n == name)) {
        (false, None) => bad.extend(why.into_iter().map(|w| format!("{name}: {w}"))),
        (false, Some((_, reason))) => known.push(format!("{name}: {reason}")),
        (true, Some(_)) => bad.push(format!(
            "{name}: agrees, and is listed as known to fail: take it off the list"
        )),
        (true, None) => {}
    }
}

/// Every program `list` has that the corpus does not, among the bad.
fn unlisted(list: &[(&str, &str)], corpus: &[Program], bad: &mut Vec<String>) {
    for (name, _) in list {
        if !corpus.iter().any(|p| p.name == *name) {
            bad.push(format!(
                "{name}: listed as known to fail, and not in the corpus: take it off the list"
            ));
        }
    }
}

#[test]
fn idylls_corpus_runs_as_idyll_says_it_does() {
    let corpus = corpus();
    let mut bad = Vec::new();
    let mut known = Vec::new();
    for Program { name, text, want } in &corpus {
        let Some(want) = want else {
            bad.push(format!("{name}: no .expect beside it"));
            continue;
        };
        let disagrees = match parse(text) {
            Err(e) => Some(format!("does not read: {e}")),
            Ok(program) => match run(&program, &Options::default()) {
                Ok(out)
                    if out.status == want.status
                        && (want.nondeterministic || out.output == want.output()) =>
                {
                    None
                }
                Ok(out) => Some(format!(
                    "printed {:?} with status {}, expected {:?} with status {}",
                    out.output,
                    out.status,
                    want.output(),
                    want.status
                )),
                Err((e, out)) => Some(format!("fails: {e} (after printing {:?})", out.output)),
            },
        };
        sort(
            KNOWN_FAILURES,
            name,
            disagrees.into_iter().collect(),
            &mut bad,
            &mut known,
        );
    }
    unlisted(KNOWN_FAILURES, &corpus, &mut bad);
    eprintln!(
        "{} of {} programs agree, and {} are known to fail:",
        corpus.len() - bad.len() - known.len(),
        corpus.len(),
        known.len()
    );
    for k in &known {
        eprintln!("  {k}");
    }
    assert!(
        bad.is_empty(),
        "{} of {} programs disagree:\n{}",
        bad.len(),
        corpus.len(),
        bad.join("\n")
    );
}

/// What the AxCut machine made of a program.
#[derive(Debug, PartialEq)]
enum Ran {
    /// An answer: as the machine writes values, and its text if it is a
    /// string.
    Answered(String, Option<String>),
    /// No answer, and why.
    Failed(String),
}

/// What the AxCut machine makes of `p` lowered, or `None` if it does not
/// lower.
fn on_the_machine(p: &cut::Program) -> Option<Ran> {
    use axcut::machine::{Machine, Value};
    let lowered = cut::lower::lower(p).ok()?;
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || match Machine::run(&lowered, 500_000_000) {
            Ok(Value::Str(s)) => Ran::Answered(Value::Str(s).to_string(), Some(s.to_string())),
            Ok(v) => Ran::Answered(v.to_string(), None),
            Err(e) => Ran::Failed(e.msg),
        })
        .ok()?
        .join()
        .ok()
}

/// The corpus as the back end runs it -- specialized, inlined, and its calls
/// under a constructor made tail calls that fill it in
/// (`cut::trmc`) -- does on the AxCut machine what it does as Idyll
/// wrote it, wherever the machine runs it at all.
#[test]
fn idylls_corpus_optimized_answers_as_written() {
    let (mut compared, mut rewritten) = (0, 0);
    let mut bad = Vec::new();
    for Program { name, text, .. } in &corpus() {
        let Ok(program) = parse(text) else {
            continue;
        };
        let optimized = cut::lower::optimized(&program);
        if optimized.defs.iter().any(|d| d.symbol.last() == "#dps") {
            rewritten += 1;
        }
        // What the machine cannot run as written says nothing of the rewrite.
        let Some(want @ Ran::Answered(..)) = on_the_machine(&program) else {
            continue;
        };
        compared += 1;
        match on_the_machine(&optimized) {
            Some(got) if got == want => {}
            got => bad.push(format!("{name}: {want:?} as written, {got:?} optimized")),
        }
    }
    eprintln!("{compared} programs compared, {rewritten} with twins");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The AxCut machine answers what the `.expect` says, as written and
/// optimized, for every program it can be held to: one that answers a
/// string, prints nothing on the way, and always ends the same way, with
/// status 0. Programs that perform what the machine does not -- the world's
/// operations but printing, which it leaves to the runtimes -- are counted
/// and passed over.
#[test]
fn idylls_corpus_answers_on_the_machine_as_idyll_says() {
    let corpus = corpus();
    let (mut bad, mut known) = (Vec::new(), Vec::new());
    let (mut held, mut agree, mut unhandled, mut unlowered) = (0, 0, 0, 0);
    for Program { name, text, want } in &corpus {
        let Some(want) = want else {
            continue;
        };
        let Ok(program) = parse(text) else {
            continue;
        };
        if program.answer != cut::Answer::Str
            || !want.prints.is_empty()
            || want.nondeterministic
            || want.status != 0
        {
            continue;
        }
        held += 1;
        let mut why = Vec::new();
        for (how, p) in [
            ("as written", program.clone()),
            ("optimized", cut::lower::optimized(&program)),
        ] {
            match on_the_machine(&p) {
                None => unlowered += 1,
                Some(Ran::Answered(_, Some(s))) if s == want.answer => agree += 1,
                Some(Ran::Failed(e)) if e.starts_with("unhandled effect") => unhandled += 1,
                Some(Ran::Answered(shown, _)) => why.push(format!(
                    "{how}, answered {shown}, expected {:?}",
                    want.answer
                )),
                Some(Ran::Failed(e)) => why.push(format!("{how}, fails: {e}")),
            }
        }
        sort(MACHINE_KNOWN_FAILURES, name, why, &mut bad, &mut known);
    }
    unlisted(MACHINE_KNOWN_FAILURES, &corpus, &mut bad);
    eprintln!(
        "{held} of {} programs held to their answers on the machine, as written and \
         optimized: {agree} runs agree, {unhandled} perform what the machine does not, \
         {unlowered} do not lower, and {} programs are known to fail",
        corpus.len(),
        known.len()
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
