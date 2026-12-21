//! Programs of Cut written by hand as a front end would write them to be
//! debugged: a source file in a made-up language, and its Cut with a
//! position on each statement a step may stop at and a shown name on each
//! binder and definition the source names.

#![allow(dead_code)]

use std::path::PathBuf;

/// A program on disk: its source and its Cut, in a directory removed when
/// this is dropped.
pub struct Written {
    pub dir: scratch::Scratch,
    pub source: PathBuf,
    pub program: PathBuf,
}

/// Write `source` and the Cut `cut` makes of it -- given a function that
/// spells the position of the first place a piece of text is in the source,
/// `@t:Main/"src/Main.toy":a-b` -- to a directory of their own.
pub fn written(
    tag: &str,
    source: &str,
    cut: impl Fn(&dyn Fn(&str) -> String) -> String,
) -> Written {
    let dir = scratch::scratch!("glade-dap-{}-{tag}", std::process::id());
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let path = dir.join("src").join("Main.toy");
    std::fs::write(&path, source).unwrap();
    let at = |what: &str| {
        let a = source
            .find(what)
            .unwrap_or_else(|| panic!("`{what}` is not in the source"));
        format!("@t:Main/\"src/Main.toy\":{a}-{}", a + what.len())
    };
    let text = format!(
        "cut 0\n{}\nsource t:Main/\"src/Main.toy\" = {:?}\n",
        cut(&at),
        path.display().to_string()
    );
    let program = dir.join("Main.cut");
    std::fs::write(&program, text).unwrap();
    Written {
        dir,
        source: path,
        program,
    }
}

/// What every program here declares: lists, and the console.
pub const PRELUDE: &str = "
data t:Main/List <'a> { Nil; Cons('a, ptr) }

data t:Main/Maybe <'a> { None; Some('a) }

roles {
  nil = t:Main/List.Nil
  cons = t:Main/List.Cons
  none = t:Main/Maybe.None
  some = t:Main/Maybe.Some
}

native {
  t:Main/Console.putStr = Console.writeOutput
  t:Main/Console.putErr = Console.writeError
  t:Main/Console.readLine = Console.readLine
  t:Main/Process.exit = Process.exit
}

effect t:Main/Console { putStr(str) -> unit; putErr(str) -> unit; readLine(unit) -> ptr }

effect t:Main/Process { exit(i64) -> unit }
";

/// A program that calls, recurses and prints.
pub const PROGRAM: &str = "\
fun double x =
  x + x

fun sum xs =
  match xs with
  | [] -> 0
  | x :: rest -> x + sum rest

fun main () =
  let a = double 21 in
  let b = sum [1; 2; 3] in
  println (a + b)
";

pub fn program(tag: &str) -> Written {
    written(tag, PROGRAM, |at| {
        format!(
            "entry t:Main/main
answer none
{PRELUDE}
def t:Main/double @\"double\" (x: i64 @\"x\" \"Int\"; k: ptr) =
  {body} prim add(x, x; k)

def t:Main/sum @\"sum\" (xs: ptr @\"xs\" \"List Int\"; k: ptr) =
  {matched} <xs | case {{
    t:Main/List.Nil => {nil} <0 | k>;
    t:Main/List.Cons(x: i64 @\"x\" \"Int\", rest: ptr @\"rest\" \"List Int\") =>
      {recur} t:Main/sum(rest; μ̃ s: i64.
        {add} prim add(x, s; k))
  }}>

def t:Main/main @\"main\" (; k: ptr) =
  {call} t:Main/double(21; μ̃ a: i64 @\"a\" \"Int\".
    {list} <t:Main/List.Cons(3, t:Main/List.Nil) | μ̃ l3: ptr.
      <t:Main/List.Cons(2, l3) | μ̃ l2: ptr.
        <t:Main/List.Cons(1, l2) | μ̃ l1: ptr.
          t:Main/sum(l1; μ̃ b: i64 @\"b\" \"Int\".
            {print} prim add(a, b; μ̃ c: i64.
              prim show(c; μ̃ s: str.
                prim concatStrings([s, \"\\n\"]; μ̃ line: str.
                  perform t:Main/Console.putStr(line; μ̃ u: unit. <unit | k>)))))>>>)
",
            body = at("x + x"),
            matched = at("match xs with"),
            nil = at("0\n"),
            recur = at("sum rest"),
            add = at("x + sum rest"),
            call = at("double 21"),
            list = at("sum [1; 2; 3]"),
            print = at("println (a + b)"),
        )
    })
}

/// A program that installs a handler and performs under it.
pub const HANDLED: &str = "\
effect Ask { ask : () -> Int }

fun asker () =
  ask () + 1

fun main () =
  let n = handle asker () with
    | ask () k -> k 41
  in println n
";

pub fn handled(tag: &str) -> Written {
    written(tag, HANDLED, |at| {
        format!(
            "entry t:Main/main
answer none
{PRELUDE}
effect t:Main/Ask {{ ask(unit) -> i64 }}

def t:Main/asker @\"asker\" (u: unit; k: ptr) ! {{t:Main/Ask}} =
  {body} perform t:Main/Ask.ask(unit; μ̃ a: i64 @\"a\" \"Int\". prim add(a, 1; k))

def t:Main/main @\"main\" (; k: ptr) =
  handle {{
    t:Main/Ask.ask(u: unit; r: ptr, k2: ptr) => {clause} <r | apply(41; k2)>;
    return(x: i64; k3: ptr) => <x | k3>
  }} in μ b.
    {call} t:Main/asker(unit; b)
  ; μ̃ n: i64 @\"n\" \"Int\".
    {print} prim show(n; μ̃ s: str.
      perform t:Main/Console.putStr(s; μ̃ u: unit. <unit | k>))
",
            body = at("ask () + 1"),
            clause = at("k 41"),
            call = at("asker ()"),
            print = at("println n"),
        )
    })
}

/// A program that fails: divides by zero.
pub const FAILING: &str = "\
fun f n =
  n / 0

fun main () = println (f 7)
";

pub fn failing(tag: &str) -> Written {
    written(tag, FAILING, |at| {
        format!(
            "entry t:Main/main
answer none
{PRELUDE}
def t:Main/f @\"f\" (n: i64 @\"n\" \"Int\"; k: ptr) =
  {body} prim div(n, 0; k)

def t:Main/main @\"main\" (; k: ptr) =
  {call} t:Main/f(7; μ̃ r: i64. prim show(r; μ̃ s: str.
    perform t:Main/Console.putStr(s; μ̃ u: unit. <unit | k>)))
",
            body = at("n / 0"),
            call = at("f 7"),
        )
    })
}
