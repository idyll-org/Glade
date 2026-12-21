# Glade

Idyll's default runtime: a register bytecode VM, a JIT that compiles what runs
often to machine code (x86-64 and AArch64), and a low-pause generational
garbage collector. `idyll run` and `idyll test` run programs on it; `idyll
run --release` runs them on [Silo](https://github.com/idyll-org/Silo), the
runtime compiled ahead of time by LLVM.

Idyll's compiler lowers a program to **Cut**, a sequent-calculus IR
([`docs/CUT.md`](docs/CUT.md)), and hands it to a runtime as text. `glade`
reads it, lowers it to AxCut, compiles that to bytecode and runs it:

```sh
glade run program.cut -- some arguments      # run it
glade run --backend vm program.cut           # on the interpreter alone
glade run --backend aot program.cut          # compiled ahead of time
glade build program.cut                      # keep its image, run nothing
glade emit axcut program.cut                 # what it is lowered to
```

A program's output and exit status are its own. A failure of the program's
own -- an abort, a division by zero -- is said on standard error with status
1; a program that does not read or lower is said as `error:` and the file.

## Installing

Idyll's install script installs `glade` beside `idyll`, from this
repository's releases: `edge` is `main` as of its last push, and a version's
tag is a stable release. To build it yourself:

```sh
cargo build --release -p glade-cli     # target/release/glade
```

A release build builds the runtime library (`libglade.a`, `glade.lib` on
Windows) into the binary, for programs it builds ahead of time; a debug build
finds the one `cargo build --release -p glade` leaves in `target/`, or the one
`GLADE_RUNTIME` names. Building ahead of time links with the system's C
compiler (`cc`, or Visual Studio's `cl.exe`; `GLADE_CC` names another).

## The crates

The back end every runtime shares, which [Silo](https://github.com/idyll-org/Silo)
uses from here:

| crate        | holds                                                                     |
| ------------ | ------------------------------------------------------------------------- |
| `cut`        | Cut: its text, read and printed, its reference interpreter, its inliner, and its lowering to AxCut |
| `axcut`      | AxCut, the machine-level IR every runtime compiles, and its abstract machine |
| `cut-rt`     | what the runtimes agree on: primitives, descriptors, the numeric tower, text and hashing, the operating system's services |
| `cut-intern`, `cut-span` | interned names, and places in a source |

Glade's own:

| crate            | holds                                                     |
| ---------------- | --------------------------------------------------------- |
| `glade-bytecode` | the bytecode: a fixed-width register instruction set, and the image the runtime loads |
| `glade-codegen`  | AxCut compiled to bytecode                                |
| `glade`          | the machine: interpreter, JIT, scheduler, collector       |
| `glade-cli`      | the `glade` executable                                    |

## Testing

```sh
cargo build --release -p glade --lib   # the runtime library, for the AOT tests
cargo test --workspace
```

`tests/corpus` is Idyll's Cut corpus: every program of Idyll's test corpora
and tutorial, with what Idyll's reference interpreter says running it gives.
`crates/glade-cli/tests/corpus.rs` runs each on `glade` and holds it to that.
`scripts/corpus.sh` copies a newer one from Idyll.

## AI disclosure

Glade is written with AI coding agents: Anthropic's Claude, through Claude
Code.

## License

BSD 3-Clause; see [LICENSE](LICENSE).
