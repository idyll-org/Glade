//! The debugger's session: stopping where asked, reading the stack back out
//! of a machine that has none, and showing the program's names by the names
//! its Cut gives them.

mod common;

use common::{PRELUDE, failing, handled, program, written};
use glade_dap::session::{Entry, Exit, Mode, Session, Stop, Variable};

fn launch(w: &common::Written) -> Session {
    Session::launch(&w.program, None).unwrap_or_else(|e| panic!("launch: {e}"))
}

/// Run until something other than a slice boundary stops it.
fn go(s: &mut Session, mode: Mode) -> Stop {
    s.resume(mode);
    run(s)
}

fn run(s: &mut Session) -> Stop {
    loop {
        if let Some(stop) = s.run(10_000) {
            return stop;
        }
    }
}

/// `(function, line)` of each frame, innermost first.
fn stack(s: &Session) -> Vec<(String, u32)> {
    s.frames(50)
        .into_iter()
        .map(|f| {
            let line = f
                .loc
                .and_then(|l| s.file(l).map(|file| file.position(l.span.start).0))
                .unwrap_or(0);
            (f.name, line)
        })
        .collect()
}

fn names(s: &Session) -> Vec<String> {
    stack(s).into_iter().map(|(n, _)| n).collect()
}

fn locals(s: &mut Session, frame: usize) -> Vec<Variable> {
    let scope = s.scopes(frame)[0].reference;
    s.variables(scope)
}

fn local(s: &mut Session, frame: usize, name: &str) -> Variable {
    let all = locals(s, frame);
    all.iter()
        .find(|v| v.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("no `{name}` in frame {frame}: {all:?}"))
}

fn finished() -> Stop {
    Stop::Exited(Exit::Returned("()".to_string()))
}

#[test]
fn it_runs_to_the_end_with_nothing_set() {
    let w = program("end");
    let mut s = launch(&w);
    assert_eq!(go(&mut s, Mode::Continue), finished());
    assert_eq!(s.take_output(), "48\n");
}

#[test]
fn it_stops_on_entry_at_the_first_position() {
    let w = program("entry");
    let mut s = launch(&w);
    assert_eq!(s.stop_at_entry(), Some(Stop::Entry));
    assert_eq!(stack(&s), [("main".to_string(), 10)]);
}

#[test]
fn a_breakpoint_stops_with_the_caller_underneath() {
    let w = program("bp");
    let mut s = launch(&w);
    assert_eq!(s.set_breakpoints(&w.source, &[2]), vec![Some(2)]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    let st = stack(&s);
    assert_eq!(st[0], ("double".to_string(), 2), "{st:?}");
    assert_eq!(st[1], ("main".to_string(), 10), "where main waits: {st:?}");
    let x = local(&mut s, 0, "x");
    assert_eq!((x.value.as_str(), x.ty.as_deref()), ("21", Some("Int")));
    // Only names the program shows are shown: not `k`.
    let shown: Vec<String> = locals(&mut s, 0).into_iter().map(|v| v.name).collect();
    assert_eq!(shown, ["x"]);
    assert_eq!(s.evaluate(0, "x").map(|v| v.value), Some("21".to_string()));
    assert_eq!(s.evaluate(0, "k"), None);
}

#[test]
fn a_line_with_no_code_moves_to_the_next_one_that_has_some() {
    let w = program("move");
    let mut s = launch(&w);
    // Line 3 is blank, line 4 is `fun sum xs =`, and its body starts on 5.
    assert_eq!(s.set_breakpoints(&w.source, &[3, 40]), vec![Some(5), None]);
}

#[test]
fn a_recursive_function_has_a_frame_per_call() {
    let w = program("rec");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[6]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(names(&s), ["sum", "sum", "sum", "sum", "main"]);
    // The frames underneath still hold what each call bound.
    assert_eq!(local(&mut s, 1, "x").value, "3");
    assert_eq!(local(&mut s, 3, "x").value, "1");
    // What a frame holds is what its continuation kept: `x`, which the
    // addition after the call needs, and not `rest`, which nothing does.
    assert!(locals(&mut s, 3).iter().all(|v| v.name != "rest"));
    assert_eq!(local(&mut s, 4, "a").value, "42");
}

#[test]
fn stepping_in_enters_the_call_and_out_returns_from_it() {
    let w = program("step");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[10]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(names(&s), ["main"]);

    assert_eq!(go(&mut s, Mode::StepIn), Stop::Step);
    assert_eq!(stack(&s)[0], ("double".to_string(), 2));

    assert_eq!(go(&mut s, Mode::StepOut), Stop::Step);
    let back = stack(&s);
    assert_eq!(back, [("main".to_string(), 11)], "nothing left above main");
    assert_eq!(local(&mut s, 0, "a").value, "42");
}

#[test]
fn stepping_over_a_call_stays_in_the_function() {
    let w = program("over");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[10]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    let mut lines = vec![];
    loop {
        match go(&mut s, Mode::StepOver) {
            Stop::Step => {
                let st = stack(&s);
                assert_eq!(st[0].0, "main", "{st:?}");
                lines.push(st[0].1);
            }
            Stop::Exited(e) => {
                assert_eq!(e, Exit::Returned("()".to_string()));
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(lines, [11, 12]);
    assert_eq!(s.take_output(), "48\n");
}

#[test]
fn a_function_breakpoint_stops_where_it_is_entered() {
    let w = program("fun");
    let mut s = launch(&w);
    let at = s.set_function_breakpoints(&["sum".to_string(), "nothing".to_string()]);
    assert!(at[0].is_some() && at[1].is_none(), "{at:?}");
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(stack(&s)[0], ("sum".to_string(), 5));
    assert_eq!(local(&mut s, 0, "xs").value, "[1; 2; 3]");
    // Each call enters it again.
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(local(&mut s, 0, "xs").value, "[2; 3]");
    // By its symbol too.
    s.set_function_breakpoints(&["t:Main/double".to_string()]);
    let w2 = program("fun-symbol");
    let mut s2 = launch(&w2);
    s2.set_function_breakpoints(&["t:Main/double".to_string()]);
    assert_eq!(go(&mut s2, Mode::Continue), Stop::Breakpoint);
    assert_eq!(names(&s2)[0], "double");
}

#[test]
fn values_can_be_opened_up() {
    let w = program("open");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[5]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    let xs = local(&mut s, 0, "xs");
    assert_eq!(xs.ty.as_deref(), Some("List Int"));
    assert!(xs.children > 0, "{xs:?}");
    let items: Vec<String> = s
        .variables(xs.children)
        .into_iter()
        .map(|v| v.value)
        .collect();
    assert_eq!(items, ["1", "2", "3"]);
}

#[test]
fn output_is_captured_rather_than_printed() {
    let w = program("out");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[12]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(s.take_output(), "");
    assert_eq!(go(&mut s, Mode::Continue), finished());
    assert_eq!(s.take_output(), "48\n");
}

#[test]
fn a_failure_stops_where_it_happened() {
    let w = failing("fail");
    let mut s = launch(&w);
    match go(&mut s, Mode::Continue) {
        Stop::Exception(msg) => assert!(msg.contains("zero"), "{msg}"),
        other => panic!("{other:?}"),
    }
    let st = stack(&s);
    assert_eq!(st[0], ("f".to_string(), 2), "{st:?}");
    assert_eq!(st[1].0, "main", "{st:?}");
    assert_eq!(local(&mut s, 0, "n").value, "7");
    assert!(s.is_finished());
    // It cannot be run on.
    assert!(matches!(
        go(&mut s, Mode::Continue),
        Stop::Exited(Exit::Failed(_))
    ));
}

#[test]
fn the_handlers_in_force_are_shown_by_effect_and_operation() {
    let w = handled("handlers");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[4]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(names(&s)[0], "asker");
    let scopes: Vec<&str> = s.scopes(0).iter().map(|sc| sc.name).collect();
    assert_eq!(scopes, ["Locals", "Handlers", "Registers", "Heap"]);
    let reference = s.scopes(0)[1].reference;
    let handlers = s.variables(reference);
    assert_eq!(handlers.len(), 1, "{handlers:?}");
    assert_eq!(handlers[0].name, "Ask");
    assert_eq!(handlers[0].value, "handles ask");
    assert_eq!(handlers[0].ty.as_deref(), Some("t:Main/Ask"));
    let clauses = s.variables(handlers[0].children);
    assert_eq!(clauses.len(), 1, "{clauses:?}");
    assert_eq!(clauses[0].name, "ask");

    // Stepping in goes into the clause.
    assert_eq!(go(&mut s, Mode::StepIn), Stop::Step);
    assert_eq!(stack(&s)[0].1, 8, "{:?}", stack(&s));
    assert_eq!(go(&mut s, Mode::Continue), finished());
    assert_eq!(s.take_output(), "42");
}

#[test]
fn outside_a_handler_there_are_none() {
    let w = program("nohandlers");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[2]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    let reference = s.scopes(0)[1].reference;
    assert_eq!(s.variables(reference), vec![]);
}

#[test]
fn the_raw_machine_is_there_too() {
    let w = program("raw");
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[2]);
    go(&mut s, Mode::Continue);
    let reference = s.scopes(0)[2].reference;
    let regs = s.variables(reference);
    assert!(regs.iter().any(|r| r.name.contains("(x)")), "{regs:?}");
    let reference = s.scopes(0)[3].reference;
    let heap = s.variables(reference);
    assert!(heap.iter().any(|r| r.name == "instructions"), "{heap:?}");
}

#[test]
fn one_function_can_be_debugged_with_arguments_given() {
    let w = program("function");
    let entry = Entry {
        function: "sum".to_string(),
        args: vec!["t:Main/List.Cons(5, t:Main/List.Cons(6, t:Main/List.Nil))".to_string()],
        result: None,
    };
    let mut s = Session::launch(&w.program, Some(&entry)).unwrap();
    assert!(s.resume_until_entered());
    assert_eq!(run(&mut s), Stop::Entry);
    // The call is in tail position, so `sum` is the whole stack.
    assert_eq!(stack(&s), [("sum".to_string(), 5)]);
    assert_eq!(local(&mut s, 0, "xs").value, "[5; 6]");
    assert_eq!(
        go(&mut s, Mode::Continue),
        Stop::Exited(Exit::Returned("11".to_string()))
    );
    assert_eq!(s.take_output(), "", "main never ran");
}

#[test]
fn a_function_is_named_by_symbol_or_shown_name_and_counted() {
    let w = program("function-errors");
    let by_symbol = Entry {
        function: "t:Main/double".to_string(),
        args: vec!["4".to_string()],
        result: None,
    };
    let mut s = Session::launch(&w.program, Some(&by_symbol)).unwrap();
    assert_eq!(
        go(&mut s, Mode::Continue),
        Stop::Exited(Exit::Returned("8".to_string()))
    );
    let missing = Entry {
        function: "triple".to_string(),
        args: vec![],
        result: None,
    };
    let err = Session::launch(&w.program, Some(&missing)).err().unwrap();
    assert!(err.contains("`triple`"), "{err}");
    let miscounted = Entry {
        function: "double".to_string(),
        args: vec![],
        result: None,
    };
    let err = Session::launch(&w.program, Some(&miscounted))
        .err()
        .unwrap();
    assert!(err.contains("takes 1 argument (x: Int)"), "{err}");
    let unreadable = Entry {
        function: "double".to_string(),
        args: vec!["(".to_string()],
        result: None,
    };
    let err = Session::launch(&w.program, Some(&unreadable))
        .err()
        .unwrap();
    assert!(err.contains("did not read"), "{err}");
}

#[test]
fn a_thread_operation_stops_it_saying_threads_cannot_be_debugged() {
    let w = written("threads", "fun main () =\n  yield ()\n", |at| {
        format!(
            "entry t:Main/main\nanswer none\n{PRELUDE}\n\
             def t:Main/main @\"main\" (; k: ptr) =\n  \
             {} prim threadYield(unit; μ̃ u: unit. <unit | k>)\n",
            at("yield ()")
        )
    });
    let mut s = launch(&w);
    match go(&mut s, Mode::Continue) {
        Stop::Exception(msg) => assert!(msg.contains("threads can't be debugged yet"), "{msg}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(names(&s), ["main"]);
}

#[test]
fn the_console_sees_the_end_of_input_and_exit_ends_only_the_program() {
    let w = written(
        "console",
        "fun main () =\n  readLine ()\n  eprint \"no\"\n  exit 3\n",
        |at| {
            format!(
                "entry t:Main/main\nanswer none\n{PRELUDE}\n\
                 def t:Main/main @\"main\" (; k: ptr) =\n  \
                 {} perform t:Main/Console.readLine(unit; μ̃ line: ptr @\"line\" \"Maybe String\".\n    \
                 {} perform t:Main/Console.putErr(\"no\"; μ̃ u: unit.\n      \
                 {} perform t:Main/Process.exit(3; μ̃ v: unit. <unit | k>)))\n",
                at("readLine ()"),
                at("eprint \"no\""),
                at("exit 3"),
            )
        },
    );
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[3]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(local(&mut s, 0, "line").value, "None");
    assert_eq!(go(&mut s, Mode::Continue), Stop::Exited(Exit::Status(3)));
    assert_eq!(s.take_errors(), "no");
}

#[test]
fn a_local_function_is_shown_by_its_own_name() {
    let source = "fun main () =\n  let go n =\n    n * 3\n  in go 5\n";
    let w = written("local", source, |at| {
        format!(
            "entry t:Main/main\nanswer none\n{PRELUDE}\n\
             def t:Main/main @\"main\" (; k: ptr) =\n  \
             <cocase {{\n    \
             apply @\"go\"(n: i64 @\"n\" \"Int\"; k2: ptr) =>\n      \
             {} prim mul(n, 3; k2)\n  \
             }} | μ̃ go: ptr @\"go\" \"Int -> Int\".\n    \
             {} <go | apply(5; μ̃ r: i64 @\"r\" \"Int\". <unit | k>)>>\n",
            at("n * 3"),
            at("go 5"),
        )
    });
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[3, 4]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(stack(&s), [("main".to_string(), 4)]);
    let f = local(&mut s, 0, "go");
    assert_eq!(f.value, "<function in go>");
    assert_eq!(f.ty.as_deref(), Some("Int -> Int"));
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(
        stack(&s),
        [("go".to_string(), 3), ("main".to_string(), 4)],
        "{:?}",
        stack(&s)
    );
    assert_eq!(local(&mut s, 0, "n").value, "5");
    // And by that name a function breakpoint finds it.
    let mut s = launch(&w);
    assert!(s.set_function_breakpoints(&["go".to_string()])[0].is_some());
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    assert_eq!(names(&s)[0], "go");
}

#[test]
fn constructors_records_and_tuples_show_their_parts() {
    let source = "fun show p =\n  p\n\nfun main () = show (Pair 1 \"one\", { x = 2 })\n";
    let w = written("fields", source, |at| {
        format!(
            "entry t:Main/main\nanswer none\n{PRELUDE}\n\
             data t:Main/Pair {{ Pair(i64, str) }}\n\n\
             def t:Main/show @\"show\" (p: ptr @\"p\" \"(Pair, {{ x : Int }})\"; k: ptr) =\n  \
             {} <p | k>\n\n\
             def t:Main/main @\"main\" (; k: ptr) =\n  \
             {} t:Main/show(#tuple(t:Main/Pair.Pair(1, \"one\"), record {{ x = 2 }}); \
             μ̃ r: ptr. <unit | k>)\n",
            at("p\n"),
            at("show (Pair"),
        )
    });
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[2]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    let p = local(&mut s, 0, "p");
    assert_eq!(p.value, "(Pair(1, \"one\"), { x = 2 })");
    let parts = s.variables(p.children);
    assert_eq!(parts.len(), 2, "{parts:?}");
    let pair = s.variables(parts[0].children);
    let values: Vec<&str> = pair.iter().map(|v| v.value.as_str()).collect();
    assert_eq!(values, ["1", "\"one\""]);
    let record = s.variables(parts[1].children);
    assert_eq!(
        (record[0].name.as_str(), record[0].value.as_str()),
        ("x", "2")
    );
}

#[test]
fn a_handler_of_an_operation_resumed_twice_is_shown_too() {
    let source = "fun main () =\n  handle (if choose () then 2 else 1)\n  | choose () k -> k true + k false\n";
    let w = written("many", source, |at| {
        format!(
            "entry t:Main/main\nanswer none\n{PRELUDE}\n\
             effect t:Main/Choose {{ @many choose(unit) -> bool }}\n\n\
             def t:Main/main @\"main\" (; k: ptr) =\n  \
             handle {{\n    \
             t:Main/Choose.choose(u: unit; r: ptr, k2: ptr) =>\n      \
             {clause} <r | apply(true; μ̃ a: i64.\n        \
             <r | apply(false; μ̃ b2: i64. prim add(a, b2; k2))>)>;\n    \
             return(x: i64; k3: ptr) => <x | k3>\n  \
             }} in μ b.\n    \
             {body} perform t:Main/Choose.choose(unit; μ̃ c: bool @\"c\" \"Bool\".\n      \
             prim if(c; μ̃ u: unit. <2 | b>, μ̃ u: unit. <1 | b>))\n  \
             ; μ̃ n: i64 @\"n\" \"Int\". <unit | k>\n",
            clause = at("k true + k false"),
            body = at("if choose ()"),
        )
    });
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[2]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    let reference = s.scopes(0)[1].reference;
    let handlers = s.variables(reference);
    assert_eq!(handlers.len(), 1, "{handlers:?}");
    assert_eq!(
        (handlers[0].name.as_str(), handlers[0].value.as_str()),
        ("Choose", "handles choose")
    );
    assert_eq!(go(&mut s, Mode::Continue), finished());
}

#[test]
fn nested_handlers_are_shown_innermost_first() {
    let source = "fun main () =\n  handle (handle work () | ask () k -> k 1)\n  | tell s k -> k ()\n\nfun work () =\n  ask ()\n";
    let w = written("nested-handlers", source, |at| {
        format!(
            "entry t:Main/main\nanswer none\n{PRELUDE}\n\
             effect t:Main/Ask {{ ask(unit) -> i64 }}\n\
             effect t:Main/Tell {{ tell(str) -> unit; told(unit) -> i64 }}\n\n\
             def t:Main/work @\"work\" (u: unit; k: ptr) =\n  \
             {work} perform t:Main/Ask.ask(unit; k)\n\n\
             def t:Main/main @\"main\" (; k: ptr) =\n  \
             handle {{\n    \
             t:Main/Tell.tell(s: str; r: ptr, k2: ptr) => <r | apply(unit; k2)>;\n    \
             t:Main/Tell.told(v: unit; r: ptr, k2: ptr) => <r | apply(0; k2)>;\n    \
             return(x: i64; k3: ptr) => <x | k3>\n  \
             }} in μ outer.\n    \
             handle {{\n      \
             t:Main/Ask.ask(v: unit; r: ptr, k2: ptr) => <r | apply(1; k2)>;\n      \
             return(x: i64; k3: ptr) => <x | k3>\n    \
             }} in μ inner.\n      \
             {call} t:Main/work(unit; inner)\n    \
             ; outer\n  \
             ; μ̃ n: i64. <unit | k>\n",
            work = at("ask ()\n"),
            call = at("handle work ()"),
        )
    });
    let mut s = launch(&w);
    s.set_breakpoints(&w.source, &[6]);
    assert_eq!(go(&mut s, Mode::Continue), Stop::Breakpoint);
    let reference = s.scopes(0)[1].reference;
    let handlers: Vec<(String, String)> = s
        .variables(reference)
        .into_iter()
        .map(|v| (v.name, v.value))
        .collect();
    assert_eq!(
        handlers,
        [
            ("Ask".to_string(), "handles ask".to_string()),
            ("Tell".to_string(), "handles tell, told".to_string()),
        ]
    );
}
