//! The protocol an editor drives the debugger with: requests in, responses
//! and events out, framed as the Debug Adapter Protocol frames them.

mod common;

use common::{failing, handled, program};
use glade_dap::Adapter;
use serde_json::{Value as Json, json};
use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

#[derive(Clone, Default)]
struct Sink(Rc<RefCell<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Sink {
    /// Every message written so far, and forget them.
    fn take(&self) -> Vec<Json> {
        let bytes = std::mem::take(&mut *self.0.borrow_mut());
        let mut cursor = std::io::Cursor::new(bytes);
        let mut out = Vec::new();
        while let Some(m) = glade_dap::read_message(&mut cursor) {
            out.push(m);
        }
        out
    }
}

/// An adapter writing to a sink, and a way to send it requests.
struct Client {
    adapter: Adapter,
    sink: Sink,
    seq: i64,
}

impl Client {
    fn new() -> Client {
        let sink = Sink::default();
        Client {
            adapter: Adapter::new(Box::new(sink.clone())),
            sink,
            seq: 0,
        }
    }

    /// Send a request, run until the program stops if it starts, and answer
    /// everything written meanwhile.
    fn ask(&mut self, command: &str, arguments: Json) -> Vec<Json> {
        self.seq += 1;
        self.adapter.handle(json!({
            "seq": self.seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        }));
        self.adapter.settle();
        self.sink.take()
    }

    /// The body of the response to `command`, which has to have succeeded.
    fn body(&mut self, command: &str, arguments: Json) -> Json {
        let msgs = self.ask(command, arguments);
        let r = response(&msgs, command);
        assert_eq!(r["success"], true, "{r}");
        r["body"].clone()
    }
}

fn event<'a>(msgs: &'a [Json], name: &str) -> Option<&'a Json> {
    msgs.iter()
        .find(|m| m["type"] == "event" && m["event"] == name)
}

fn response<'a>(msgs: &'a [Json], command: &str) -> &'a Json {
    msgs.iter()
        .find(|m| m["type"] == "response" && m["command"] == command)
        .unwrap_or_else(|| panic!("no response to {command}: {msgs:?}"))
}

fn output(msgs: &[Json]) -> String {
    msgs.iter()
        .filter(|m| m["event"] == "output")
        .map(|m| m["body"]["output"].as_str().unwrap_or("").to_string())
        .collect()
}

/// The locals of the top frame, as `(name, value, type)`.
fn locals(c: &mut Client) -> Vec<(String, String, String)> {
    let scopes = c.body("scopes", json!({ "frameId": 0 }));
    let reference = scopes["scopes"][0]["variablesReference"].clone();
    let vars = c.body("variables", json!({ "variablesReference": reference }));
    vars["variables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap().to_string(),
                v["value"].as_str().unwrap().to_string(),
                v["type"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn frames(c: &mut Client) -> Vec<(String, u64)> {
    let body = c.body("stackTrace", json!({ "threadId": 1 }));
    body["stackFrames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["name"].as_str().unwrap().to_string(),
                f["line"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn a_session_from_launch_to_exit() {
    let w = program("protocol");
    let path = w.source.display().to_string();
    let mut c = Client::new();
    let caps = c.body("initialize", json!({ "adapterID": "glade" }));
    assert_eq!(caps["supportsFunctionBreakpoints"], true);

    // Breakpoints set before the launch are kept for it.
    let early = c.body(
        "setBreakpoints",
        json!({ "source": { "path": path }, "breakpoints": [{ "line": 2 }] }),
    );
    assert_eq!(early["breakpoints"][0]["verified"], true);

    let msgs = c.ask("launch", json!({ "program": w.program }));
    assert_eq!(response(&msgs, "launch")["success"], true, "{msgs:?}");
    assert!(event(&msgs, "initialized").is_some());

    let set = c.body(
        "setBreakpoints",
        json!({ "source": { "path": path }, "breakpoints": [{ "line": 2 }, { "line": 3 }] }),
    );
    assert_eq!(
        set["breakpoints"][0],
        json!({ "verified": true, "line": 2 })
    );
    assert_eq!(
        set["breakpoints"][1],
        json!({ "verified": true, "line": 5 })
    );

    let msgs = c.ask("configurationDone", json!({}));
    let stopped = event(&msgs, "stopped").expect("stopped");
    assert_eq!(stopped["body"]["reason"], "breakpoint");
    assert_eq!(stopped["body"]["threadId"], 1);

    let threads = c.body("threads", json!({}));
    assert_eq!(threads["threads"][0]["id"], 1);

    let trace = c.body("stackTrace", json!({ "threadId": 1 }));
    let top = &trace["stackFrames"][0];
    assert_eq!(top["name"], "double");
    assert_eq!(top["line"], 2);
    assert_eq!(top["column"], 3);
    assert!(
        top["source"]["path"]
            .as_str()
            .unwrap()
            .ends_with("Main.toy")
    );
    assert_eq!(trace["stackFrames"][1]["name"], "main");
    assert_eq!(trace["totalFrames"], 2);

    assert_eq!(
        locals(&mut c),
        [("x".to_string(), "21".to_string(), "Int".to_string())]
    );
    let hover = c.body("evaluate", json!({ "frameId": 0, "expression": "x" }));
    assert_eq!(
        (hover["result"].clone(), hover["type"].clone()),
        (json!("21"), json!("Int"))
    );
    let msgs = c.ask("evaluate", json!({ "frameId": 0, "expression": "nope" }));
    assert_eq!(response(&msgs, "evaluate")["success"], false);

    // Step out, back into main with `a` bound.
    let msgs = c.ask("stepOut", json!({ "threadId": 1 }));
    assert_eq!(event(&msgs, "stopped").unwrap()["body"]["reason"], "step");
    assert_eq!(frames(&mut c), [("main".to_string(), 11)]);
    // Stepping over the call to `sum` still stops at the breakpoint in it.
    let msgs = c.ask("next", json!({ "threadId": 1 }));
    assert_eq!(
        event(&msgs, "stopped").unwrap()["body"]["reason"],
        "breakpoint"
    );
    assert_eq!(frames(&mut c)[0], ("sum".to_string(), 5));
    // Out of all of `sum`'s calls, with no breakpoints left in the way.
    c.body(
        "setBreakpoints",
        json!({ "source": { "path": path }, "breakpoints": [] }),
    );
    let msgs = c.ask("stepOut", json!({ "threadId": 1 }));
    assert_eq!(event(&msgs, "stopped").unwrap()["body"]["reason"], "step");
    assert_eq!(frames(&mut c), [("main".to_string(), 12)]);
    assert!(locals(&mut c).contains(&("b".to_string(), "6".to_string(), "Int".to_string())));

    // And to the end.
    let msgs = c.ask("continue", json!({ "threadId": 1 }));
    assert_eq!(output(&msgs), "48\n");
    assert_eq!(event(&msgs, "exited").unwrap()["body"]["exitCode"], 0);
    assert!(event(&msgs, "terminated").is_some());
    let msgs = c.ask("continue", json!({ "threadId": 1 }));
    assert_eq!(response(&msgs, "continue")["success"], false);
    c.body("disconnect", json!({}));
}

#[test]
fn stepping_in_from_entry() {
    let w = program("protocol-entry");
    let mut c = Client::new();
    c.body("initialize", json!({}));
    c.body(
        "launch",
        json!({ "program": w.program, "stopOnEntry": true }),
    );
    let msgs = c.ask("configurationDone", json!({}));
    assert_eq!(event(&msgs, "stopped").unwrap()["body"]["reason"], "entry");
    assert_eq!(frames(&mut c), [("main".to_string(), 10)]);
    let msgs = c.ask("stepIn", json!({ "threadId": 1 }));
    assert_eq!(event(&msgs, "stopped").unwrap()["body"]["reason"], "step");
    assert_eq!(
        frames(&mut c),
        [("double".to_string(), 2), ("main".to_string(), 10)]
    );
}

#[test]
fn function_breakpoints_by_shown_name() {
    let w = program("protocol-functions");
    let mut c = Client::new();
    c.body("initialize", json!({}));
    c.body("launch", json!({ "program": w.program }));
    let set = c.body(
        "setFunctionBreakpoints",
        json!({ "breakpoints": [{ "name": "sum" }, { "name": "missing" }] }),
    );
    assert_eq!(set["breakpoints"][0]["verified"], true);
    assert_eq!(set["breakpoints"][0]["line"], 5);
    assert_eq!(set["breakpoints"][1]["verified"], false);
    let msgs = c.ask("configurationDone", json!({}));
    assert_eq!(
        event(&msgs, "stopped").unwrap()["body"]["reason"],
        "breakpoint"
    );
    assert_eq!(frames(&mut c)[0], ("sum".to_string(), 5));
}

#[test]
fn a_function_is_debugged_with_the_arguments_the_launch_gives() {
    let w = program("protocol-function");
    let mut c = Client::new();
    c.body("initialize", json!({}));
    c.body(
        "launch",
        json!({
            "program": w.program,
            "entry": { "function": "double", "args": ["5"] },
        }),
    );
    let msgs = c.ask("configurationDone", json!({}));
    assert_eq!(event(&msgs, "stopped").unwrap()["body"]["reason"], "entry");
    assert_eq!(frames(&mut c), [("double".to_string(), 2)]);
    assert_eq!(locals(&mut c)[0].1, "5");
    let msgs = c.ask("continue", json!({ "threadId": 1 }));
    assert_eq!(output(&msgs), "=> 10\n");
    assert_eq!(event(&msgs, "exited").unwrap()["body"]["exitCode"], 0);
}

#[test]
fn the_handlers_scope_names_each_effect() {
    let w = handled("protocol-handlers");
    let path = w.source.display().to_string();
    let mut c = Client::new();
    c.body("initialize", json!({}));
    c.body("launch", json!({ "program": w.program }));
    c.body(
        "setBreakpoints",
        json!({ "source": { "path": path }, "breakpoints": [{ "line": 4 }] }),
    );
    c.ask("configurationDone", json!({}));
    let scopes = c.body("scopes", json!({ "frameId": 0 }));
    let names: Vec<&str> = scopes["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Locals", "Handlers", "Registers", "Heap"]);
    assert_eq!(scopes["scopes"][2]["expensive"], true);
    let handlers = c.body(
        "variables",
        json!({ "variablesReference": scopes["scopes"][1]["variablesReference"] }),
    );
    assert_eq!(
        handlers["variables"][0],
        json!({
            "name": "Ask",
            "value": "handles ask",
            "type": "t:Main/Ask",
            "variablesReference": handlers["variables"][0]["variablesReference"],
        })
    );
}

#[test]
fn a_failure_stops_as_an_exception() {
    let w = failing("protocol-fail");
    let mut c = Client::new();
    c.body("initialize", json!({}));
    c.body("launch", json!({ "program": w.program }));
    let msgs = c.ask("configurationDone", json!({}));
    let stopped = event(&msgs, "stopped").unwrap();
    assert_eq!(stopped["body"]["reason"], "exception");
    assert!(
        stopped["body"]["text"].as_str().unwrap().contains("zero"),
        "{stopped}"
    );
    assert_eq!(frames(&mut c)[0], ("f".to_string(), 2));
    let msgs = c.ask("next", json!({ "threadId": 1 }));
    assert_eq!(response(&msgs, "next")["success"], false);
}

#[test]
fn a_program_that_does_not_read_fails_to_launch_and_says_why() {
    let w = program("protocol-broken");
    std::fs::write(&w.program, "cut 0\nentry t:Main/main\nthis is not Cut\n").unwrap();
    let mut c = Client::new();
    let msgs = c.ask("launch", json!({ "program": w.program }));
    let r = response(&msgs, "launch");
    assert_eq!(r["success"], false);
    assert!(r["message"].as_str().unwrap().contains("Main.cut"), "{r}");
    let msgs = c.ask("launch", json!({}));
    assert_eq!(response(&msgs, "launch")["success"], false);
}
