//! `BigInt`s at the edges of their small form: every program in
//! `tests/bigint/` run by `glade` on the interpreter, on the JIT at each
//! optimisation level, and under the copying collector, against its
//! `.expect` -- the program's standard output, as the reference interpreter
//! writes it (`the_reference_interpreter_agrees`, which is slow, checks that
//! it still does).
//!
//! A `BigInt` that fits 63 bits is held in its word rather than as an object
//! (`glade::value::SMALL_BIAS`), so each of these crosses from one form to the
//! other somewhere: `boundary` at 2^62, 2^63 and 2^64, a primitive at a time;
//! `loops` in loops hot enough to be compiled, whose native fast path has to
//! give way to the general one partway; and `heap` in the heap, through
//! collections, promotion, a `Ref`, a mutable array and a compact region.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/bigint")
}

fn expected(name: &str) -> String {
    let path = dir().join(name).with_extension("expect");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .replace("\r\n", "\n")
}

/// `name` run by `glade run` with `flags`, in a scratch directory so that the
/// image a run keeps beside its program is not left in the checkout.
fn glade(name: &str, flags: &[&str]) -> String {
    let scratch = scratch::scratch!("glade-bigint-{name}-{}", std::process::id());
    let program = scratch.join(name).with_extension("cut");
    std::fs::copy(dir().join(name).with_extension("cut"), &program).expect("copied");
    let out = Command::new(env!("CARGO_BIN_EXE_glade"))
        .arg("run")
        .args(flags)
        .arg(&program)
        .stdin(Stdio::null())
        .output()
        .expect("glade runs");
    assert!(
        out.status.success(),
        "{name} {flags:?}: status {:?}\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n")
}

const WAYS: &[&[&str]] = &[
    &["--backend", "vm"],
    &["--backend", "jit", "-O", "0"],
    &["--backend", "jit", "-O", "1"],
    &["--backend", "jit", "-O", "2"],
    &["--gc", "copying"],
];

#[track_caller]
fn every_way(name: &str) {
    let want = expected(name);
    for flags in WAYS {
        assert_eq!(glade(name, flags), want, "{name}, run {flags:?}");
    }
}

#[test]
fn arithmetic_at_the_edges_of_a_small_bigint() {
    every_way("boundary");
}

#[test]
fn compiled_loops_that_cross_the_edges() {
    every_way("loops");
}

#[test]
fn bigints_small_and_not_in_the_heap() {
    every_way("heap");
}

/// What the `.expect` files say is what the reference interpreter writes.
/// Slow in a debug build, so run on request: `cargo test -p glade-cli --test
/// bigint -- --ignored`.
#[test]
#[ignore]
fn the_reference_interpreter_agrees() {
    for name in ["boundary", "loops", "heap"] {
        let path = dir().join(name).with_extension("cut");
        let text = std::fs::read_to_string(&path).expect("the program");
        let p = cut::parse(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let opts = cut::interp::Options {
            fuel: u64::MAX,
            ..Default::default()
        };
        // It recurses as deep as the programs' lists are long.
        let out = std::thread::Builder::new()
            .stack_size(4 << 30)
            .spawn(move || cut::interp::run(&p, &opts).map_err(|(e, _)| e))
            .expect("a thread")
            .join()
            .expect("the interpreter ran")
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(out.output, expected(name), "{name}");
    }
}
