# Cut corpus

Every program of Idyll's test corpora and of its tutorial's REPL sessions
that type checks and runs to an answer, as the Cut it is lowered to
([`docs/CUT.md`](../../docs/CUT.md)), with what running it gives. It is
Idyll's (`cut-corpus/` in github.com/idyll-org/Idyll), generated there by
Idyll's compiler and its reference interpreter, and copied here so that
Glade checks itself against it.

- `pure/`: no effects.
- `world/`: only the runtime's own effects, which the Cut's native table
  binds.
- `handlers/`: handlers of the program's own (`handle` and `perform`).

Each program is two files:

- `NAME.cut`, the Cut and nothing else: exactly what the lowering prints.
- `NAME.expect`, which has:
  - the Idyll source (`-- |` lines);
  - a `prints:` line for each line the program prints;
  - `answer:` with its answer as the REPL writes it, which the Cut computes
    and prints as its `answer str` (absent for `answer none`);
  - `exit:` with its exit status;
  - `unterminated`, if no newline ends the last line it prints, when the
    answer follows that line's text directly;
  - `nondeterministic`, if it uses random numbers or the clock, when what
    it prints cannot be expected again and only its exit status is checked.

So a program's whole standard output is its `prints:` lines, each followed
by a newline (but the last, if `unterminated` is there), then its `answer:`
text with no newline after it; and its exit status is `exit:`. That is what
`glade run` gives: what the program wrote, then the `answer str` exactly as it
is.

The answers are Idyll's reference interpreter's, its specification
(`idyll-eval/` in Idyll), so that no runtime is checked against itself.

A program that does not lower yet is listed in `not-lowered.txt`, with why.
Today there are none.

Don't edit it by hand. To copy a newer one from Idyll (its `master`, or a
checkout of it), from the repository's root:

```sh
scripts/corpus.sh [IDYLL_CHECKOUT]
```

To run every program and hold it to its `.expect`, from the repository's
root:

```sh
cargo test -p glade-cli --test corpus
cargo test -p cut --test corpus
```

The first (`crates/glade-cli/tests/corpus.rs`) runs them on `glade`, and the
second (`crates/cut/tests/corpus.rs`) on Cut's reference interpreter and on
the AxCut machine.
