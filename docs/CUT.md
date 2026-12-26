# The cut IRs: what a front end hands the back end

**Status: version 0, built and in use.** Every program Idyll runs or builds
is handed to Glade or Silo as this text. It is not frozen: a choice that is
still open is under [Open questions](#open-questions), and an `any` that holds
a number or another word is the one thing described here that is not built.

This is the contract between Idyll's front end and the back end that its
runtimes, Glade and Silo, share: the IRs a front end produces, as text, and
what every runtime agrees they mean. Idyll compiles to it, and another
language's front end could. No front end's types reach the back end. What
does reach it is described here, and nothing else is.

## Contents

1. [Two IRs](#two-irs)
2. [Representations](#representations)
3. [Names and symbols](#names-and-symbols)
4. [A program](#a-program)
5. [The declaration table](#the-declaration-table)
6. [Cut: the upper IR](#cut-the-upper-ir)
7. [Primitives](#primitives)
8. [Effects](#effects)
9. [Tail recursion modulo context](#tail-recursion-modulo-context)
10. [Positions and names: a program to debug](#positions-and-names-a-program-to-debug)
11. [AxCut: the lower IR](#axcut-the-lower-ir)
12. [Evidence](#evidence)
13. [Versions](#versions)
14. [Open questions](#open-questions)

## Two IRs

- **Cut** is the upper IR. It is a sequent calculus (λμμ̃, in the style of
  Sequent Core) typed by representations. A front end produces Cut. Most
  optimisation happens here, and the back end's reference interpreter runs Cut.
  That interpreter's answer is what a program means.
- **AxCut** is the lower IR: Cut focused and linearised until every cut has a
  variable on one side (Schuster et al., _Compiling Classical Sequent Calculus
  to Stock Hardware_, OOPSLA 2025). It keeps only machine-level passes, and the
  runtimes compile it: Glade to bytecode, Silo to LLVM.

A front end produces Cut only. AxCut is printed and never read: its text is
what Cut lowered to, written down for a person to look at.

| crate    | holds                                                                                                   |
| -------- | ------------------------------------------------------------------------------------------------------- |
| `cut-rt` | the runtime interface: primitives, descriptors, the numeric tower, text and hash rules, roles, evidence |
| `axcut`  | AxCut, its abstract machine, and its printer                                                            |
| `cut`    | Cut, its text format, its reference interpreter, and its lowering to AxCut                              |

None of them depends on any front end. They live in `crates/` beside Glade's
own; Silo, in a repository of its own, uses them as they are.

`glade run FILE.cut` runs a program of Cut's text: lowered to AxCut, compiled
to bytecode and run on Glade -- `--backend vm` by the interpreter alone,
`jit` (the default) compiling what runs often as it goes, `aot` compiled
ahead of time into an executable, which is run. `-O n` says how hard machine
code is optimised, and what follows `--` is the program's arguments. A program
that exports functions to C is built as a library of them instead.
`silo run FILE.cut [-O n] [--target TRIPLE] [-- ARGS]` builds the program as a
native executable with LLVM, through clang, and runs it. The lowering takes
everything here but a `μ` where a value is wanted other than as a
definition's argument, and refuses a program with one, saying so.

`glade build FILE.cut` builds what `run` would run and stops: the bytecode
image, kept beside the file under its `target/cut/` for the next run; with
`--aot`, or for a program that exports functions to C, the executable or
library, under `target/release/native/`. `silo build FILE.cut` (with
`--target TRIPLE` for another target) puts its executable or library under
`target/release/native/silo/`.
Each is named for the file. A front end's own `build` puts what it builds in
its package instead.

`glade emit axcut FILE.cut` prints what the program is lowered to, and
`silo emit llvm FILE.cut` the LLVM IR a Silo build of it compiles, each unit
after the first under a `; ---- unit NAME ----` line; neither runs it. Both
also print `inlined`, the Cut the program is lowered from once its small
definitions are inlined and its twins made (see
[Tail recursion modulo context](#tail-recursion-modulo-context)), and
`glade emit` prints `bytecode`, `asm` and `image` too, to the file `-o`
names. They are for a front end's tools to show the back end's lowering
beside its own. What they print is not a contract.

## Representations

A value's _representation_ is what a register holding it contains: how many
bits it is, and whether a collector follows it. Representations are the only
types either IR has.

| rep    | what it is                                                                            |
| ------ | ------------------------------------------------------------------------------------- |
| `i64`  | a 64-bit integer, two's complement, wrapping; untagged, in a register                 |
| `f64`  | an IEEE double                                                                        |
| `f32`  | an IEEE single                                                                        |
| `i8`   | sized integers, wrapping at their width: also `i16`, `i32`, `u8`, `u16`, `u32`, `u64` |
| `bool` | `false` or `true`                                                                     |
| `char` | a Unicode scalar value                                                                |
| `unit` | the one value of the unit type: no bits                                               |
| `sym`  | an interned name: a record label, an effect operation's key                           |
| `str`  | an immutable string, on the heap                                                      |
| `ptr`  | any other heap object: data, codata, an array, a record, a big integer, a `Ref`       |
| `'a`   | a representation variable: whatever its descriptor says at run time                   |
| `any`  | not known when compiled: boxed, and self-describing at run time                       |

`i64` is Idyll's `Int`. A language's arbitrary-precision integer
is a `ptr` to a big integer, which the numeric primitives handle (see
`cut_rt::num`).

### Descriptors and representation variables

Code generic over a type that is not erased takes the type's representation as
a run-time value, its _descriptor_ (`cut_rt::desc`), which names one of the
representations above. A definition that abstracts over representations names
its variables and, for each, the parameter that carries its descriptor:

```text
def idyll:Prelude/List.map <'a = da, 'b = db> (da: desc, db: desc, f: ptr, xs: ptr; k: ptr) = ...
```

`desc` is the representation of a descriptor parameter: an `i64` that a
linker and the back end know to be one. Inside the definition, a value of rep
`'a` is whatever `da` says. A call passes descriptors like any other argument:
one at a known representation passes a constant (`desc(i64)`, `desc(ptr)`), and
one at a variable passes the descriptor it was given. The back end's _specialise
on known arguments_ pass makes a copy for each constant it sees. Code it does
not specialise still runs, by reading the descriptor, which is what a debug
build and Glade's hot-patching rely on.

A front end decides which of its types are erased and which become
representation variables. Idyll erases everything of grade 0, which never
reaches the IR at all.

`any` is for a value whose representation depends on data the front end
erased, such as a type computed from a proof. Such a value is boxed, and a
runtime reads what it is from the value. There is no box for a word yet, so an
`any` holds what is a box already, a `ptr` or a `str`, and a program that can
be seen to give one an `i64`, a `bool` or any other word is refused
(`crates/cut/src/any.rs`).

## Names and symbols

Within a program, a definition, a constructor and an effect are each named by
a **symbol**: a flat, globally unique name. The IRs have no namespaces. A front
end flattens its module paths into symbols, and the symbols of different
front ends never collide:

```text
symbol   ::= lang ":" package "/" path
lang     ::= "idyll" | ...                    -- the front end
package  ::= name ("@" version)?               -- the package, and its version
path     ::= segment ("." segment)*            -- module path, then the name
segment  ::= ident | quoted
ident    ::= [A-Za-z_][A-Za-z0-9_]*
quoted   ::= '"' (any character but '"' and '\', or '\"', '\\')* '"'
```

For example:

```text
idyll:Json@1.2.0/Value.parse
idyll:Json@1.2.0-alpha.1/parse
idyll:App/double
idyll:Prelude/List."::"
idyll:Prelude/Nat."x'"
idyll:Prelude/Maybe.Just
```

`/` ends the package, so a version's dots and hyphens, and a lower-case name in
a package's root module, are never mistaken for one another. A package's name
is letters, digits and `_`, `-`, `.`, `+` and `:`: the last for a prompt, whose
entries are packages of their own, `idyll:repl:3/d0`. Within the path,
segments are separated by `.`, as Idyll writes paths. A segment that is not
a plain identifier, such as an operator, a constructor like `(::)`, or a name
with a prime, is quoted. A language's standard library has no version.

A constructor is named after its type, as a segment of the type's path:
`idyll:Prelude/Maybe.Just`. Within one program, constructors also have tags,
which the back end gives them. A front end writes symbols, never tags.

**A program is whole.** What a symbol names is declared or defined in the same
text: the back end links nothing, and a front end that compiles its packages
apart puts their texts together. Only what C calls is
[exported](#exports-to-c), by a name of its own.

## A program

A program is one text: a version line, then its declarations and definitions
in any order. `--` starts a comment that runs to the end of the line.

```text
cut 0
entry idyll:App/main
answer none

data idyll:App/Nat { Z; S(ptr) }
roles { ... }
native { ... }
val idyll:App/greeting : str = <"hello" | halt>
def idyll:App/double (n: i64; k: ptr) = prim add(n, n; k)
def idyll:App/main (; k: ptr) = ...
```

### Entry and answer

`entry` names the definition that runs: one with no parameters but its
continuation. `answer` says what becomes of its result:

- `answer none`: nothing is printed. A program `idyll run` runs is this.
- `answer str`: the result is a string, and is printed. A REPL's trailing
  expression is this: the front end wraps it in its own to-string first (see
  [Primitives](#primitives)).

A program with no `entry` is a library of what it
[exports to C](#exports-to-c). One that exports nothing either has nothing to
run, and is refused.

### Top-level values

```text
val <symbol> : <rep> = s
```

A `val` is computed once, when the program starts, before `entry` runs. `s`
gives its value to the continuation `halt`, and what it gives is the value.
Vals are computed in the order the program lists them. A front end lists them
so that every val comes after the vals it reads, across packages as OCaml
initialises modules. A val may perform effects, and they happen then, once. A
use of a val reads the value. It does not compute it again. A val that cannot
perform may be computed instead when it is first read, which a program cannot
tell apart, and a val nothing reads may not be computed at all.

A `def` is a statement with parameters and runs each time it is called. A
top-level value is a `val`, never a `def` without parameters.

## The declaration table

What a runtime knows about the program's own types and effects is said here.

### Data

Every data type a program uses is declared, with its constructors in order
and each constructor's fields' representations:

```text
data idyll:App/Nat { Z; S(ptr) }
data idyll:Prelude/List <'a> { Nil; "::"('a, ptr) }
data idyll:Prelude/Maybe <'a> { None; Just('a) }
```

A constructor's symbol is its type's followed by its name:
`idyll:Prelude/List."::"`. The back end gives the constructors tags in the
order declared. A `case` need not cover them all: one given a constructor it
has no arm for stops the program. A field of a type's representation variable
has that variable's representation, with the descriptor whatever the value was
built with.

The names are for diagnostics: a run-time error that has to say what it was
given names the constructor. How a language prints its values, such as
Idyll's `S (S Z) : Nat`, is its own business, done by a to-string it writes in
the language and compiles like any other code.

A tuple is the IR's own data, `#tuple`, and needs no declaration.

### Roles

A runtime builds some values itself, and recognises some. A native answers
with an optional value or a result, and `argv` makes a sequence. Which
declared constructor plays each
part is the front end's to say (`cut_rt::roles::Role`):

```text
roles {
  none = idyll:Prelude/Maybe.None
  some = idyll:Prelude/Maybe.Just
  ok   = idyll:Prelude/Result.Ok
  err  = idyll:Prelude/Result.Err
  nil  = idyll:Prelude/List.Nil
  cons = idyll:Prelude/List."::"
}
```

| role            | fields                                                      |
| --------------- | ----------------------------------------------------------- |
| `none`          | none: the empty optional value                              |
| `some`          | the value                                                   |
| `ok`            | the value                                                   |
| `err`           | the error                                                   |
| `nil`           | none: the empty list                                        |
| `cons`          | the first element, and the rest                             |
| `vector-empty`  | none                                                        |
| `vector-single` | an array of the elements                                    |
| `vector-full`   | seven: a vector as a tree, as `Std.Collections.Vector` is   |
| `vnode-leaf`    | an array of elements                                        |
| `vnode-branch`  | an optional size table, and an array of children            |
| `false`         | none: `False` built as data, which a branch treats as false |
| `file-meta`     | `isFile`, `isDir`, `len`, `readonly`, `modified`            |
| `listener`      | a socket that takes connections: its handle                 |
| `stream`        | a connection, plain or TLS: its handle                      |

A role's shape is the same in every language: what the table says, in that
field order. A program declares only the roles it uses. An operation that would
build an undeclared role fails, saying so. `file-meta` is a record the runtime
builds field by field. A declared constructor with those fields, in that order,
plays it.

### Native operations

An effect operation that no handler in the program answers is performed by
the runtime. A language keeps its own effects and operation names. The
`native` table binds each operation a program may leave unhandled to the
runtime operation that performs it:

```text
native {
  idyll:Prelude/Console.putStr  = Console.writeOutput
  idyll:Prelude/Console.readLine = Console.readLine
  idyll:Prelude/Fs.writeString  = Fs.writeString
}
```

The payload and answer must have the representations the runtime operation
takes and gives, from the table below. An operation that is not bound here,
and that no handler answers, stops the program where it is performed
(`unhandled effect idyll:App/Ask.ask`). It is not refused before then, since a
function that performs it may never be called.

The runtime's operations, as Glade and Silo perform them today. An operation
takes one value: one that takes several takes them as a tuple (`(str, str)`).
A front end performs its own operation with its arguments as they are,
`perform idyll:Prelude/Fs.writeString(path, text; c)`, and the back end packs
them into the tuple the runtime operation it is bound to takes. An optional
answer is the `none`/`some` roles, and a fallible one the `ok`/`err` roles with
a `str` error.

| operation                                          | takes                        | answers                                                     |
| -------------------------------------------------- | ---------------------------- | ----------------------------------------------------------- |
| `Console.writeOutput`                              | `str`                        | `unit`                                                      |
| `Console.writeError`                               | `str`                        | `unit`: to standard error, after standard output is flushed |
| `Console.readLine`                                 | `unit`                       | optional `str`                                              |
| `Console.readExact`                                | `i64`, a byte count          | optional `str`                                              |
| `Console.rawMode`                                  | `bool`, on or off            | `bool`: whether it could; not on Windows                    |
| `Console.readKey`                                  | `unit`                       | `(i64, str, i64)`: a key's code, its text, its modifiers (`cut_rt::terminal`) |
| `Console.terminalSize`                             | `unit`                       | `(i64, i64)`, columns and rows                              |
| `Fs.readToString`                                  | `str`, a path                | fallible `str`                                              |
| `Fs.readBytes`                                     | `str`                        | fallible array of `u8`                                      |
| `Fs.writeString`, `Fs.appendString`                | `(str, str)`                 | fallible `unit`                                             |
| `Fs.writeBytes`                                    | `(str, ptr)`, an array       | fallible `unit`                                             |
| `Fs.removeFile`, `Fs.createDir`, `Fs.createDirAll` | `str`                        | fallible `unit`                                             |
| `Fs.removeDir`, `Fs.removeDirAll`                  | `str`                        | fallible `unit`                                             |
| `Fs.rename`                                        | `(str, str)`                 | fallible `unit`                                             |
| `Fs.copy`                                          | `(str, str)`                 | fallible `i64`, the bytes copied                            |
| `Fs.readDir`                                       | `str`                        | fallible sequence of `str`, the entries' names              |
| `Fs.metadata`                                      | `str`                        | fallible `file-meta`                                        |
| `Fs.exists`, `Fs.isFile`, `Fs.isDir`               | `str`                        | `bool`                                                      |
| `Process.spawn`                                    | a command: see below         | fallible `(i64, str, str)`: status, output, error output    |
| `Process.status`                                   | a command                    | fallible `i64`, its status; it writes to this program's own output |
| `Process.exit`                                     | `i64`                        | does not return                                             |
| `Process.currentPid`                               | `unit`                       | `i64`                                                       |
| `Process.currentExe`                               | `unit`                       | `str`                                                       |
| `Process.currentDir`                               | `unit`                       | `str`                                                       |
| `Process.isTerminal`                               | `i64`, a stream              | `bool`                                                      |
| `Process.argv`                                     | `unit`                       | a sequence of `str`: see below                              |
| `Process.getEnv`                                   | `str`                        | optional `str`                                              |
| `Process.setEnv`                                   | `(str, str)`                 | `unit`                                                      |
| `Process.removeEnv`                                | `str`                        | `unit`                                                      |
| `Process.covered`                                  | `bool`                       | `i64`: how much of the program has been reached, for a fuzzer; 0 on Silo |
| `Process.ffiOpen` and the other `Process.ffi`_X_   | see `Std.Ffi`                | calls into C, and its memory (`cut_rt::ffi`)                |
| `Random.nextInt`, `Random.nextSeed`                | `unit`                       | `i64`                                                       |
| `Random.nextFloat`                                 | `unit`                       | `f64`, in `[0, 1)`                                          |
| `Random.intBetween`                                | `(i64, i64)`                 | `i64`                                                       |
| `Time.now`                                         | `unit`                       | `i64`, milliseconds                                         |
| `Time.monotonic`                                   | `unit`                       | `i64`, nanoseconds                                          |
| `Time.sleep`                                       | `i64`, milliseconds          | `unit`                                                      |
| `Test.fail`                                        | `str`                        | does not return: stops with the message, status 1           |
| `Log.logAt`                                        | `(i64, str)`, a level's rank | `unit`: a line to standard error, by `IDYLL_LOG`'s level    |
| `Net.tcpListen`, `Net.tcpConnect`                  | `(str, i64)`, host and port  | fallible `i64`, a socket's handle                           |
| `Net.tcpAccept`                                    | `i64`, a listener            | fallible `(i64, str)`: a stream and its peer's address      |
| `Net.tcpRead`                                      | `(i64, i64)`, at most so many| fallible array of `u8`; empty at the end of the stream      |
| `Net.tcpWrite`                                     | `(i64, ptr)`, an array       | fallible `i64`, the bytes written                           |
| `Net.tcpClose`                                     | `i64`                        | `unit`                                                      |
| `Net.tcpTimeout`                                   | `(i64, i64)`, milliseconds   | fallible `unit`                                             |
| `Net.tcpLocalPort`                                 | `i64`                        | fallible `i64`                                              |
| `Net.resolve`                                      | `str`, a host's name         | fallible sequence of `str`, its addresses                   |
| `Net.tlsConnect`, `Net.tlsAccept`                  | `(i64, str, str)`: see `Std.Tls` | fallible `i64`, the session that takes the stream's place |
| `Entropy.secureBytes`                              | `i64`, how many              | array of `u8` from the OS's secure generator; a count below 0 or past 2^20 stops the program |

A command is `(str, ptr, ptr, ptr)`: the program, a sequence of its
arguments, an optional directory to run it in, and a sequence of `(str, str)`
to set in its environment.

A sequence a runtime makes -- `Process.argv`'s, and any other an operation
answers as a sequence -- is a vector if the program declares the vector roles,
and a plain array of its elements if it does not. So a language without
that tree vector gets arrays, which the array primitives (`arrayLen`,
`arrayGet`) take apart.

A program that gives up says why with `Console.writeError` and stops with
`Process.exit`: a language's own way of giving up, an `Abort` effect say, is
its code over those two. `Test.fail` is for a failed assertion, which a test
runner reads. The IR's `error` takes only a literal, and is for the back end's
own use.

The reference interpreter performs most of these: not the sockets, the
terminal, calls into C, running another program, `Console.readExact` or
`Fs.metadata`. A language's `println` and similar conveniences are its own
code over these; a language binds the operation it means to the runtime's that
does it.

### Exports to C

```text
export "json_depth" = idyll:Json@1.2.0/depth -> i64
```

An export gives the name C calls a definition by, the definition, and the
representation of what it answers. The definition has one continuation and no
representation variables, and takes and answers what C has a type for: an
integer, `f64`, `f32`, `bool`, `char`, and `unit` for nothing. A program with
an export is built as a shared library of them.

## Cut: the upper IR

Cut has three sorts:

- **producers** `p`, which make a value;
- **consumers** `c`, which receive one;
- **statements** `s`, which are a producer meeting a consumer and do not return.

Data is built by producers and taken apart by consumers. Codata is the other
way round. A function is codata with one method, `apply`, and a continuation is
a consumer. So the IR has no separate notion of calling or returning.

```text
p ::= x                                     a variable
    | symbol                                a val's value (never a def's)
    | lit                                   42, 1.5, 'c', "text", true, unit
    | desc(rep)                             a descriptor, as a constant
    | K(p, ...)                             a declared constructor, applied
    | μ k. s                                the value s gives to k
    | cocase { m(x: rep, ...; k: ptr, ...) => s; ... }
                                            codata: an object with methods
    | record { l = p, ... }                 a record
    | [p, ...]                              an array
    | #tuple(p, ...)                        a tuple

c ::= k                                     a continuation variable
    | halt                                  the end: a val's value, the entry's answer
    | μ̃ x: rep. s                           bind the value to x, then s
    | case { K(x: rep, ...) => s; ...; _ => s }
                                            take data apart; `#tuple(x: rep, ...)`
                                            is a pattern too
    | m(p, ...; c, ...)                     call method m, with arguments and continuations

s ::= <p | c>                               the cut: give p to c
    | f(p, ...; c, ...)                     call a top-level definition
    | prim op(p, ...; c, ...)               a primitive: see Primitives
    | let x: rep = p in s
    | handle ... | perform ...              effects: see Effects
    | error "message"
```

The parser, `crates/cut/src/parse.rs`, is the exact syntax. A string or a
character is written with the escapes `\n`, `\t`, `\r`, `\0`, `\"`, `\'`,
`\\` and `\u{1F600}`, and a float with a digit on each side of its point.
Examples here write a constructor by its last segment, to be short; a program
writes its whole symbol, `idyll:Prelude/List.Nil`.

Every binder carries a representation, a continuation's included (`k: ptr`):
`μ̃ x: i64. s`, `case { "::"(h: 'a, t: ptr) => ... }`, `cocase { apply(x: i64;
k: ptr) => s }`. A val's symbol is a producer, and reads the value. A def's is
not: a def is a statement with parameters, so a front end that needs one as a
value wraps it in a `cocase` whose method calls it.
A definition is a statement with parameters, values first and then
continuations:

```text
def idyll:Prelude/List.length <'a = d> (d: desc, xs: ptr; k: ptr) =
  <xs | case { Nil => <0 | k>;
               "::"(h: 'a, t: ptr) =>
                 idyll:Prelude/List.length(d, t; μ̃ n: i64. prim add(n, 1; k)) }>
```

A front end lowers its functions into definitions like this one. Its closures
become `cocase` with an `apply` method. Its pattern matches become `case`, and
its effects `handle` and `perform`. Cut has no source types, no modules, no
implicit arguments, and nothing erased.

**Cut has no local recursion.** A recursive definition inside another is
lifted to the top level by the front end, with what it closes over as extra
parameters.

**Reserved hints.** A binder may carry hints the back end may use and must not
need, written after its representation with `@`: `x: ptr @once`, `x: ptr
@0..1`. Idyll's grades are the intended source, for Silo's linearisation to
skip uniqueness checks or place drops. v0 parses them on a parameter, a field
or a `let` and ignores them; on a `μ̃`'s binder the parser does not see where
one ends yet. One hint is read: `@"name" "type"`, what the source calls the
binder, for a debugger (see [Positions and
names](#positions-and-names-a-program-to-debug)).

A statement may be written at a position, `@S:a-b s`, which does nothing but
say where `s` came from: see the same section.

The **reference interpreter** runs Cut directly, by cut elimination: a cut of a
constructor against a `case` picks the arm, a cut of a `μ` against a consumer
substitutes, and so on. Its answer and what it prints define the program. The
AxCut machine, Glade and Silo must all agree with it.

## Primitives

`prim op(args; continuations)` runs a primitive of `cut_rt::Prim`, by its name
there with a small first letter: `Prim::ArrayLen` is `arrayLen`. Most
take one continuation, which receives the result. A test takes two, false
first:

```text
prim if(b; c_false, c_true)          branch on a bool
prim lt(x, y; c_false, c_true)       a comparison, branched on
prim lt(x, y; c)                     the same comparison, as a bool to c
```

`prim if` is how a `bool` is branched on. `case` is for data only. A literal
pattern is a comparison: `prim eq(n, 0; c_other, c_zero)`. A test's
continuations receive `unit`, so a branch is written `μ̃ u: unit. s`: no
consumer is value-less.

**A primitive's answer given straight to a continuation's name has no
representation written**, since a continuation is a `ptr`. Where the
primitive says what it answers -- a comparison a `bool`, `arrayLen` an `i64`,
arithmetic its operands' -- the back end takes that. Where the answer is
whatever was stored -- `arrayGet`, `getRef`, `select` -- it is taken to be a
`ptr`, which it is only if what was stored is. Anything else must be bound
at its representation first:

```text
prim arrayGet(xs, i; μ̃ x: 'a. <x | k>)    an element of rep 'a, to k
```

Glade's values carry their own tags, so a wrong guess there goes unnoticed;
Silo's do not, and a word taken for a pointer is followed.

The `i64` arithmetic is what `cut_rt::num` does, and what every runtime and
the reference interpreter agree on:

- `add`, `sub` and `mul` wrap.
- `div` rounds toward zero. `MIN / -1` wraps to `MIN`.
- `mod` is the remainder of that division, with the dividend's sign.
- `div` or `mod` by zero is a run-time error, "division by zero" or "modulo by
  zero". It is never undefined.

Floats have primitives of their own: `addF`, `subF`, `mulF` and `divF`, and
the tests `ltF`, `gtF`, `leF` and `geF`.

A record is built by `record { l = p, ... }` and taken apart a field at a
time, by its label -- written as a string literal, since it is a name the back
end is given and not a value the program computes:

```text
prim select(r, "x"; c)              the field `x` of `r`
prim extend(r, "x", p; c)           `r` with its `x` set, or added, to `p`
```

Reading a field a record does not have is a run-time error.

Text and arrays have their own primitives, among them `concatStrings` (an
array of strings, joined), `stringByteLength`, `stringByteAt` (the byte at an
index, as a `u8`; out of bounds is an error), `stringSlice`, `stringCompare`,
`arrayLen`, `arrayGet`, `arraySlice` and `arrayConcat`.

`prim abort(s; k)` stops the program with the string `s` on standard error and
status 1, as a run-time error does; in a thread other than the first it fails
that thread. It never answers, so its continuation may take any
representation, and it is no effect: no handler sees it.

**What a value looks like as text is the language's to decide.** A language
converts its values to strings in its own code, which is the same on every
runtime because it is ordinary code, and prints the string with
`Console.writeOutput`. Two primitives write a value as a runtime sees it:
`display`, a string as itself, and `show`, a string in quotes. Idyll's front
end gives `display` its numbers and nothing else: data comes out as the
runtime writes it, `S(Z)`, and not as Idyll does.

The sized integers do the same at their width. A conversion to one is named
for its type, as it is in source: `toUInt8`, `toInt32`. The full list of
primitives, with what each takes and answers, is `cut_rt::Prim`: it has the
bitwise ones, `Ref`s and mutable arrays, compact regions, threads, channels
and transactions besides those here. The reference interpreter runs no thread,
channel or transaction.

One primitive is the back end's own: `prim setField(dst, i, v; k)` writes `v`
into field `i` of the constructor `dst` and answers `unit`. Data is immutable
everywhere else, and this is not an exception a program can see: only
[tail recursion modulo context](#tail-recursion-modulo-context) writes it, into
a constructor it built a moment before and nothing else has seen. A front end
never writes it, and the reference interpreter, which runs Cut as a front end
writes it, does not have it.

## Effects

### Declaring an effect

```text
effect idyll:Prelude/Console { putStr(str) -> unit }
effect idyll:Search/Choose { @many choose(unit) -> bool }
effect idyll:Prelude/Fs { writeString(str, str) -> unit }
```

An operation may take several arguments. It is resumed **at most once**
unless it is marked `@many`. An effect with a `@many` operation has kind
`ManyEffect`; any other has kind `Effect`, which is the default. `Effect ≤
ManyEffect`: an effect of kind `Effect` may stand wherever a `ManyEffect` is
expected, never the reverse.

### Handling and performing

```text
s ::= handle { E.op(x: rep, ...; r: ptr, k: ptr) => s; ...
               return(x: rep; k: ptr) => s }
      in μ b. s ; c
    | perform E.op(p, ...; c)
```

- The body is `s`, under `μ b`: `b` is the body's own continuation, which
  passes what the body gives to the `return` clause.
- `c` is where the handle's value goes. Every clause binds it as `k`. A clause
  that does not resume gives its answer to `k`, as `fail(_; r, k) => <0 | k>`
  does.
- `r` is the resumption, a function: codata with one method `apply`, as any
  function is, so that it can go wherever a function can. `resume` names the
  same method, for a clause that calls it directly. Invoking it with a
  value and a continuation continues the body from the `perform`, and the
  resumed body's eventual answer goes to that continuation. A clause that
  resumes and then answers, `ask(; r, k) => <r | apply(10; k)>`, passes its
  own `k`. Handlers are deep.
- `perform E.op(p, ...; c)` performs the operation with its arguments. `c`
  receives what the clause resumes with.

A clause may resume an operation at most once unless the operation is `@many`.
A front end checks this, and the back end may rely on it.

### Effect variables

A definition generic over effects names its effect variables, each with a
kind, after its representation variables:

```text
def idyll:Prelude/List.map <'a = da, 'b = db; e: Effect> (...) = ...
def idyll:Search/all <e: ManyEffect> (...) = ...
```

The default is `Effect`. A row containing a `@many` operation can be passed
only where the variable is a `ManyEffect`.

### Rows

A definition, or a method of an object, may say what it can perform: its
row, after its parameters.

```text
def idyll:Main/twice (f: ptr; k: ptr) ! {idyll:Main/Choose} = ...
def idyll:Main/sumTo <e: ManyEffect> (f: ptr, n: i64; k: ptr) ! {idyll:Prelude/Ask | e} = ...
def idyll:Main/lifted <e1: Effect, e2: ManyEffect> (...) ! {| e1, e2} = ...
cocase { apply(x: i64; k: ptr) ! {idyll:Main/Choose} => ... }
def idyll:Main/show (n: i64; k: ptr) ! {} = ...
```

A row is the effects, by the symbols their `effect` declarations give them,
and then, after `|`, any of the definition's own effect variables, standing
for whatever they are instantiated with. `! {}` performs nothing. What a row
says is what the code can perform once it has its parameters, whether itself
or through anything it calls, minus what it handles itself.

A row is needed because the kinds of effect variables do not say everything.
A definition with no variables at all can still call a function that performs
a `@many` operation:

```text
def idyll:Main/twice (f: ptr; k: ptr) =
  <f | apply(unit; μ̃ a: i64. <f | apply(unit; μ̃ b: i64. prim add(a, b; k))>)>
```

Only `f`'s type says what `f` performs. The front end knows it; Cut, which
types every function as `ptr`, has to be told.

- A missing row means unknown. The lowering then assumes the worst, which is
  always sound.
- A row may name only declared effects, so an effect with no operations,
  which has no declaration, is left out. A row that names an undeclared
  effect, or a variable that is not an effect variable of the definition it
  is in, is refused when the program is read.
- A method's variables are those of the definition the method is written
  in.
- The reference interpreter ignores rows. A row that is wrong is the front
  end's error, and the lowering trusts it.

The lowering grades each effect by the rows, as the next section says.

### How the lowering chooses

A frame, and a stack segment, can each be returned into once. So nothing
between an operation that may be resumed twice and its handler may be
either. And a `perform` must find, between it and its handler, what the
handler set up: a segment to cut off, or none. Grading each place in the code
by itself cannot promise both. Take a handler of a one-shot effect whose body
can perform `choose`: it must not give its body a segment, so every `perform`
of its effect, wherever it is, must expect none. So the lowering grades
effects:

- **A heap effect** is one with a `@many` operation, one whose handler's body
  can perform a heap effect it does not handle, or one handled beside a heap
  effect. A handler of a heap effect gives its body no segment, and a
  `perform` of one cuts nothing off. The code between them keeps its
  continuations on the heap, as the codata they are in Cut, so resuming twice
  is invoking an object twice. No stack is ever copied.
- **Every other effect** is lowered by evidence passing (see
  [Evidence](#evidence)), with segments. A tail-resumptive
  clause, `op(x; r, k) => <r | apply(e; k)>` with `r` not otherwise used,
  is a plain call, made where the operation is performed, with the
  performing code's continuation for `k`. So is one that computes first:
  each way through its body, along `μ̃`s, `case` arms, `let`s, primitives,
  calls and `perform`s, ends `<r | apply(e; k)>` or in an error, and `r` and
  `k` appear nowhere else. A `perform` in such a clause still reaches only
  the handlers outside its own. Any other clause captures the continuation as
  a stack segment, which is resumed in place, at most once. Both runtimes
  lower it so: Glade with heap frame chunks, Silo with native stack
  segments. A resumption the front end proved is used at most once needs no
  run-time check.

Code keeps its continuations on the heap if its row may hold a heap effect.
That is a row that names one, has a `ManyEffect` variable, has an `Effect`
variable while some heap effect has no `@many` operation, or is missing
while any effect is heap. Other code may keep frames: nothing it can perform
is resumed twice, or handled without a segment, while its frames are live.
A program with no `@many` operation has no heap effects, and keeps frames
everywhere it can.

A whole-program analysis may move a `@many` operation that every handler
resumes at most once onto the `Effect` path. Nothing may depend on that, since
a program loaded later, or patched while it runs, may change it.

## Tail recursion modulo context

`crates/cut/src/trmc.rs`, from Leijen and Lorenzen, _Tail Recursion
Modulo Context_ (POPL 2023), the design Koka uses.

### Why

A tail call costs nothing here: a definition is handed its continuation, so
calling another with the same one is a jump. But the commonest recursion in a
functional program is not a tail call:

```text
def map (f: ptr, xs: ptr; k: ptr) =
  <xs | case { Nil => <Nil | k>;
               Cons(x: i64, r: ptr) =>
                 <f | apply(x; μ̃ y: i64. map(f, r; μ̃ ys: ptr. <Cons(y, ys) | k>))> }>
```

The recursive call's continuation builds a cell before anything reaches `k`,
so each element is a frame on the way down, live until the last element is
reached, and a return on the way back up. On Glade a frame is a slot on a
frame stack of heap chunks, so depth is memory and a collector's scanning. On
Silo a frame is a native stack frame, and depth is bounded: `main` runs on a
stack of a GiB and every other thread on 256 MiB. A map over four million
records on a thread does not fit (see [Measurements](#measurements)).

Doing the rewrite on Cut, in the back end, gives it to every front end and
both runtimes with one implementation, and leaves no pass for a front end to
write. Cut is also where the rewrite is easiest to state, because the context
is already there to read: `μ̃ ys. <Cons(y, ys) | k>` is a constructor with a
hole where the call's answer goes.

### The rewrite

For each definition with such a call, a **twin** in destination-passing style:

```text
def map#dps (dst: ptr, at: i64, hole: ptr, f: ptr, xs: ptr; k: ptr)
```

writes what `map(f, xs)` would have answered into field `at` of `dst`, and
answers `unit`. Its body is `map`'s with every tail position changed:

- a call under a context, `g(args; μ̃ r. <K(.., r, ..) | k>)`, builds
  `K(.., hole, ..)` with the placeholder where `r` was, writes it into `dst`,
  and goes on as `g#dps(cell, i, hole, args; k)` -- a tail call;
- a tail call, `g(args; k)`, goes on as `g#dps(dst, at, hole, args; k)`;
- anything else given to `k` -- `<Nil | k>`, `<ys | k>`, a primitive's
  answer, a closure called with `k` -- is written into `dst` instead.

`map` itself changes only at its calls under a context: it makes the
placeholder, builds the first cell around it, calls the twin to fill it in,
and answers the cell. That call is not a tail call, and is the one frame the
whole recursion takes.

```text
Cons(x, r) => <f | apply(x; μ̃ y.
                let hole = Nil in let cell = Cons(y, hole) in
                map#dps(cell, 1, hole, f, r; μ̃ u: unit. <cell | k>))>
```

`g` is the definition itself or any other in its **group**: the definitions
whose tail positions call each other in a cycle that goes through a context
at least once. `odds` building every other element of a list and `skip`
passing over the rest are one group, and both get twins; a definition that
only calls itself in tail position needs none and gets none.

### Which contexts

A context is a continuation that only builds around what it is given: `let`s
of constructors and tuples of names and literals, then one of them given to
`k`, with the answer in exactly one field of one constructor on the way down
from it. So:

- `Cons(y, r)`: one cell, the hole its second field;
- `Cons(a, Cons(b, r))`, or the same written with `let`s: two cells, built
  together, the inner one the next destination;
- `Step(#tuple(n, r))`, `Node(l, v, r)`: a tuple on the way is a cell like
  any constructor, and a tree fills its last subtree in place, its first being
  a call that returns -- to the definition, which builds that subtree in
  place too;
- several fields, any of them the hole: what matters is that the answer is
  in one.

Not a context, and left as written: a continuation that computes after the
call answers (`prim add(x, 1; ...)` before the cell is built -- Koka's
contexts of arithmetic are not taken), uses the answer twice, puts it in a
record, an array or an object, or gives it to anything but the definition's
own `k`. A hole whose representation is not `ptr` is not one either.

### Order of evaluation

Nothing a program can observe moves. Cut fixes the order already: the call's
arguments and every other field of the cell were computed before the call
was made, in the order the front end wrote them, and a context does nothing
but allocate. The rewrite moves the allocation from after the call to
before it, which no program can tell. Where a front end evaluates a
constructor's arguments left to right, a cell built of `f x` and of
`map f rest` calls `f` first, and it still does: that call is outside the
context, before the recursive call in the Cut as written, and before it
after.

### Effects

The writes are safe if nothing runs the rest of a recursion twice. A twin
writes into cells that are reachable only from the chain of calls filling
them, and from the outermost call's frame, which holds the first. A handler
that never resumes drops the chain, and it is freed. One that resumes does
so once -- every resumption is one-shot unless its operation is `@many` --
and the chain is finished as if nothing had happened. A resumption run
twice would run the rest of the recursion twice, writing into cells the first
run's answer already holds, so in a program that declares a `@many`
operation only the definitions no handler can capture are rewritten
(`crate::pure`, the set Silo's borrowing already relies on). A call under a
`handle` gives its answer to the handle's body, not the definition's `k`, so
it is never a context, and a definition whose `k` is captured by an object or
a handler is left alone.

### The placeholder, and each runtime's memory

Until it is filled, the hole holds a nullary constructor -- the first the
program declares, or the empty tuple -- made once by the outermost call and
handed down the twin as `hole`. It is a `ptr`, so every cell is built with
the descriptor its field will have when filled. Putting the destination
itself there instead would cost Glade nothing, but on Silo would count the
destination once more for every cell and make each cell and its parent point
at each other until the next step overwrites the hole. A nullary constructor
does neither:

- **Silo.** A nullary constructor is an odd word, which counting skips. The
  write is inline (`silo-llvm`'s `emit.rs`, `SetField`): load the old field, share the
  value, store it, erase the old by the new value's descriptor -- a no-op on
  the odd word. The field's descriptor is not rewritten, which is why the
  placeholder has to be a `ptr`. A cell is held by its parent's field and by
  the twin's argument and by nothing else, so nothing can see it change.
  Filling a hole ties no knot: what is written is always newer than what it
  is written into, so `emit::ties_knots` does not count `setField`, and a
  program that only builds lists this way carries no cycle collector. Under
  the tracing collector the write takes the SATB barrier of a reference
  store, which logs the overwritten value -- the placeholder, an odd word it
  skips -- and needs nothing for the new one: a cell made while marking is
  black, as every new block is (a reused one is logged and blackened), and
  one made before is reachable from the chain the roots hold, the first cell
  from the outermost frame on the native stack, which the pause scans. **Reuse** composes: the twin takes the input apart before
  it builds the cell, so where the input list is held only by the call, the
  new cell is built in the old one's block, and `map` over a list nobody else
  holds is an in-place loop. Over ten million elements the program acquires
  10,000,004 blocks, the same as without the rewrite, where the old block was
  kept for the cell built after the call returned, and 20,000,004 with
  `IDYLL_NO_REUSE`; what the rewrite takes away is the stack the blocks were
  kept on.
- **Glade.** The write is `Heap::set_field`: in place for a young cell, with
  the field's descriptor rewritten if it changed; for one promoted while the
  recursion ran, the SATB log of the old value while marking and the
  remembered set's barrier for an old object that comes to point at a young
  one -- the barriers any mutation of an old object takes. Native code fills
  a young cell inline (`crates/glade/src/codegen/thin.rs`, `field_set_young`)
  and leaves the rest to the interpreter. The placeholder is one small object
  per outermost call, not one per cell.
- **The AxCut machine** keeps a constructor's fields in a cell it may write
  for this one primitive (`axcut::machine::Fields`).
- **The reference interpreter** runs Cut as the front end wrote it, and never
  sees the rewrite.

### Where it runs

A program to run is lowered through `lower::optimized`, which runs
`specialize`, `inline` and then this. So every program a front end hands the
back end is rewritten, with nothing written in the front end's language.
`cut`'s own tests check that the rewritten program answers what the written
one does (`crates/cut/tests/trmc.rs`, every program of
`crates/cut/tests/programs.rs`, and Idyll's corpus in
`crates/cut/tests/corpus.rs`).

### Measurements

On the Windows desktop (x86-64), shared with other work, so a few percent
either way is noise: wall time, the shortest of five runs (or of seven, taken
alternately, for the trees), and the process's peak working set. Programs
compiled to Cut by a front end, then by the back end with the rewrite and
with `IDYLL_CUT_TRMC=0`; Glade's are ahead-of-time executables. They were taken
when the rewrite was made, with programs that are not kept here: read them as
one column against the other, not as today's times.

| program                                       | Glade, with      | Glade, without    | Silo, with      | Silo, without         |
| --------------------------------------------- | ---------------- | ----------------- | --------------- | --------------------- |
| a map over 10M elements, and their sum        | 2.30 s, 659 MiB  | 5.50 s, 1071 MiB  | 0.29 s, 388 MiB | 0.63 s, 846 MiB       |
| map, filter, append, every other, take: 10M   | 8.93 s, 790 MiB  | 20.70 s, 1184 MiB | 0.82 s, 579 MiB | 1.43 s, 846 MiB       |
| 4M records rotated, on a thread               |                  |                   | runs            | overflows its stack   |
| `binarytrees`                                 | 2.23 s, 85 MiB   | 1.97 s, 85 MiB    | 0.74 s, 42 MiB  | 0.75 s, 42 MiB        |
| `rbtree`                                      | 10.69 s, 391 MiB | 9.60 s, 391 MiB   | 2.27 s, 263 MiB | 2.19 s, 263 MiB       |
| `wordfreq`                                    | 0.37 s, 29 MiB   | 0.38 s, 30 MiB    | 0.11 s, 15 MiB  | 0.11 s, 15 MiB        |
| `matmul`, `fib`                               | the same         |                   | the same        |                       |

(The second row is Cut written by hand.) A list is where it pays: no frame
per element, so less than half the time and a third to a half less memory,
and on Silo a depth no thread's stack has room for. A tree is where it does not: its
recursion is only as deep as the tree, and on Glade the write and the
twin's longer calls cost more than the frame and the return they replace --
`binarytrees` and `rbtree` are 11 to 13% slower there, whether the nursery is
2 MiB or 128, and nothing more is handed back to the interpreter
(`IDYLL_TRAPS`), so it is the work per node, not promotion. On Silo the same
trees are within 3%.

`IDYLL_CUT_TRMC=0` leaves the rewrite out, to measure it by;
`glade emit inlined FILE.cut` prints the twins.

## Positions and names: a program to debug

A program a front end hands the back end as Cut may say where a person wrote
what it is compiled from, and what the source calls its names, so that the
back end can build a program of any front end's for a debugger to step
through.

```text
source idyll:App/"src/Main.idl" = "/home/me/App/src/Main.idl"

def idyll:App/d12f @"double" (v3: i64 @"x" "Int"; k: ptr) =
  @idyll:App/"src/Main.idl":15-20 prim add(v3, v3; k)
```

- **`source S = "path"`** declares a file positions are in, by a symbol.
  It is a symbol so that programs put together text by text, as a front end
  links the objects of its units, name their files apart: a package's own
  are under its own name. A program may declare one more than once, with one
  path, and a position in a file nothing declares is refused.
- **`@S:a-b s`** is the statement `s`, written at bytes `a` to `b` of the
  file `S` names. It does nothing. A debugger stops before the first
  instruction of a position, so a front end puts one where a person expects a
  step to stop: a call, a function's body, a branch of an `if` and an arm of
  a `match`, a `let` that computes, a top-level value's body.
- **`x: rep @"name" "type"`** says what the source calls the binder `x`, and
  its type as the front end writes types; the type may be left out. A
  debugger shows a value by these. `def S @"name"` and `val S @"name"` say
  the same of a declaration, which a stack is shown by, and
  `apply @"name"(..) => s` of the function a method is part of: a local
  function, which a front end makes an object of.

In memory, a position is `Statement::At(Pos, s)` (`Pos` is a source's place
among `Program::sources` and the two offsets), a name `Binder::shown`, and a
declaration's or a method's `Def::shown`, `Val::shown` and `Method::shown`.

**Through the passes.** Every pass keeps them: `specialize`, `inline` and
`trmc` look under a position for the shapes they rewrite, so that a program
with positions is rewritten as it would be without; an inlined definition
keeps its positions, which name their own file; a copy and a twin are shown
by the name of what they were made of. The lowering makes each position an
AxCut `Mark`, and records which AxCut name each shown binder became
(`lower::Map::shown`) and what each block's definition is shown as
(`Map::titles`) and each shown method's (`Map::methods`, by the evidence its
block alone takes). Glade's code generator, compiling with debug information
(`glade_codegen::compile_with_debug_info`), writes line, scope and register
tables from them.

**Not when running.** `glade` and `silo`, building or running, take all of
it off first (`cut::strip`), so a program built to be debugged compiles to
what it would have without, to the byte -- Glade's bytecode and Silo's LLVM
alike. A statement under a position is one more shape for a pass to look
through, and nothing a program runs should depend on each pass having done
so. `cut`'s own tests check the stronger thing anyway: every program of `tests/programs.rs`, with a
position on every statement and a name on every binder, reads back as
printed, answers what it answers without, is rewritten by the passes to the
same program once they are taken off, and compiles to the same bytecode.

**Debugging one.** A program of Cut built for debugging is lowered by
`lower::debuggable`: copied for its representations and given its twins, as
a debug build of Idyll's is, but with nothing inlined, since a call inlined
is not one to step into. `glade dap` debugs one so: a debug adapter, on
standard input and output, that lowers the file its `launch` names this way,
compiles it with debug information, and runs it on Glade's interpreter a step
at a time -- stopping before the first instruction of a position, showing the
stack by `def S @"name"` and `apply @"name"`, the locals by `@"name"
"type"`, and the handlers in force by their effects' symbols. A launch may
also name one definition and give its arguments as Cut, to debug it alone
(see the README).

## AxCut: the lower IR

AxCut's statements are listed in `axcut` (`Statement`, `Extern`), and
its abstract machine is `axcut::machine`. This is what `glade emit axcut`
prints of a definition `double` and a `main` that calls it, with
`IDYLL_CUT_INLINE=0` so that the call is still there:

```text
-- idyll:App/double (L0)
(v0, v1, v2) =>
  extern Add(v0, v0) -> (v3, v0, v1, v2);
  substitute [v1, v3] in (v1, v3)
    invoke v1#0

-- idyll:App/main (L1)
(v4, v5) =>
  extern lit Int(21)() -> (v6, v4, v5);
  new v9 [v4, v5] {
    #0 (v4, v5, v7) =>
      extern lit Unit() -> (v8, v4, v5, v7);
      substitute [v4, v8] in (v4, v8)
        invoke v4#0
  };
  substitute [v6, v9, v5] in (v6, v9, v5)
    jump #0
```

The last parameter of each is the [evidence](#evidence).

| statement                                                | what it does                                    |
| -------------------------------------------------------- | ----------------------------------------------- |
| `substitute [x, ...] in (params) s`                      | rebuild the environment as `[x, ...]`, then `s` |
| `jump #n`                                                | transfer to a definition, environment unchanged |
| `let x = K#t(y, ...); s`                                 | build data                                      |
| `switch x { #t (params) => s; ...; else (params) => s }` | branch on the tag                               |
| `new f [captures] { #m (params) => s; ... }; s`          | build codata                                    |
| `invoke f#m`                                             | call a method, consuming `f`                    |
| `extern op(args) -> (params); s`                         | a primitive with one continuation               |
| `extern op(args) { #i (params) => s; ... }`              | a primitive with several, such as a branch      |
| `error "message"`                                        | stop, saying why                                |

A block's parameters are the whole environment at that point, not only what
is new. Reading a dump is also reading the register assignment.

A thread is started by `prim threadSpawn(desc(rep), f; k)`: the function to
run, after the descriptor of what it answers. The task `k` is given is a
pointer, so nothing else at the spawn says how the thread's answer is
represented, and the machine that runs the thread has to be told. A spawn
written without the descriptor is of a thread whose answer nobody reads.

## Evidence

Effects lowered by evidence passing pass every function one hidden argument:
the handlers in scope, newest first. Its encoding is fixed by the back end
(`cut_rt::roles::evidence`), because the runtimes build it too: every
thread starts with the empty evidence.

```text
#ev(key: sym, clause: ptr, target: ptr, rest: ptr)    an ordinary clause
#evt(key: sym, clause: ptr, target: ptr, rest: ptr)   a tail-resumptive clause
#evnone                                               no handlers
```

`key` is the operation's symbol, as a `sym`. `clause` is the clause as codata.
`target` is a `Ref` holding where the handle's value goes. A `perform` walks
the evidence to the first entry with its key. If none has it, the runtime
performs the operation the `native` table binds it to.

A front end never builds evidence; the lowering does. This section is for the
back end's implementers.

## Versions

The first line of a program is `cut 0`: the IR's name and version. The reader
refuses a version it does not know rather than guessing, and says which it
found. Adding a primitive or a runtime operation does not change the version,
since an old reader refuses the unknown name. Changing a statement, a
representation, or what the table means does.

## Open questions

1. **Vectors.** The vector roles describe one tree vector, and a runtime
   answers a sequence as a plain array to a program that does not declare them.
   A language whose own vectors are flat may later want a flat-vector role, so
   that it gets its own type rather than a bare array. Not needed for v0.
2. **`any`.** Both runtimes rely on descriptors for every value whose
   representation is not known statically. An `any` that can hold a word needs
   a box with a descriptor in it, and primitives that accept one where they
   accept a `'a`.
3. **The primitive and operation tables.** The operations' table is kept by
   hand, and the primitives have none. Both are to be generated from `cut-rt`
   and checked against the runtimes before v0 is frozen, so that the document
   cannot drift from what runs.
4. **Multi-shot on Glade.** Glade could copy its heap frame chunks to resume a
   continuation twice. That is acceptable as an optimisation, as long as Cut's
   meaning does not change and both runtimes agree on the shared corpus.
