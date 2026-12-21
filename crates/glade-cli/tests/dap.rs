//! `glade dap`: one debugging session served over stdin and stdout, as an
//! editor -- or a front end's own `dap`, handing the session over -- drives
//! it, with every message framed as the Debug Adapter Protocol frames them.

#[path = "../../glade-dap/tests/common/mod.rs"]
mod common;

use serde_json::{Value as Json, json};
use std::io::BufReader;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// `glade dap`, running, and what it has written so far.
struct Dap {
    child: Child,
    stdin: ChildStdin,
    from: mpsc::Receiver<Json>,
    seq: i64,
}

impl Dap {
    fn start() -> Dap {
        let mut child = Command::new(env!("CARGO_BIN_EXE_glade"))
            .arg("dap")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("glade dap starts");
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, from) = mpsc::channel();
        std::thread::spawn(move || {
            while let Some(m) = glade_dap::read_message(&mut stdout) {
                if tx.send(m).is_err() {
                    break;
                }
            }
        });
        Dap {
            child,
            stdin,
            from,
            seq: 0,
        }
    }

    fn send(&mut self, command: &str, arguments: Json) {
        self.seq += 1;
        let msg = json!({
            "seq": self.seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        });
        glade_dap::write_message(&mut self.stdin, &msg).expect("glade dap reads");
    }

    /// The next message, waiting a while for it.
    fn next(&mut self) -> Json {
        self.from
            .recv_timeout(Duration::from_secs(60))
            .expect("glade dap answers")
    }

    /// Messages until one `found` picks out, which is answered; the rest are
    /// kept in `seen`.
    fn until(&mut self, seen: &mut Vec<Json>, found: impl Fn(&Json) -> bool) -> Json {
        loop {
            let m = self.next();
            if found(&m) {
                return m;
            }
            seen.push(m);
        }
    }

    /// Send a request and answer its response.
    fn ask(&mut self, command: &str, arguments: Json) -> Json {
        self.send(command, arguments);
        let mut seen = Vec::new();
        let r = self.until(&mut seen, |m| {
            m["type"] == "response" && m["command"] == command
        });
        assert_eq!(r["success"], true, "{command}: {r}");
        r["body"].clone()
    }

    fn event(&mut self, name: &str, seen: &mut Vec<Json>) -> Json {
        self.until(seen, |m| m["type"] == "event" && m["event"] == name)
    }
}

#[test]
fn glade_dap_debugs_a_program_over_its_standard_streams() {
    let w = common::program("cli");
    let mut dap = Dap::start();
    let caps = dap.ask("initialize", json!({ "adapterID": "glade" }));
    assert_eq!(caps["supportsConfigurationDoneRequest"], true);
    dap.ask(
        "launch",
        json!({ "program": w.program, "args": ["a", "b"] }),
    );
    let set = dap.ask(
        "setBreakpoints",
        json!({ "source": { "path": w.source }, "breakpoints": [{ "line": 2 }] }),
    );
    assert_eq!(set["breakpoints"][0]["line"], 2);
    dap.ask("configurationDone", json!({}));
    let mut seen = Vec::new();
    let stopped = dap.event("stopped", &mut seen);
    assert_eq!(stopped["body"]["reason"], "breakpoint");
    let trace = dap.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["name"], "double");
    assert_eq!(trace["stackFrames"][1]["name"], "main");

    dap.ask(
        "setBreakpoints",
        json!({ "source": { "path": w.source }, "breakpoints": [] }),
    );
    dap.send("continue", json!({ "threadId": 1 }));
    let mut seen = Vec::new();
    dap.event("terminated", &mut seen);
    let printed: String = seen
        .iter()
        .filter(|m| m["event"] == "output")
        .map(|m| m["body"]["output"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        printed, "48\n",
        "what the program printed is an event, not stdout"
    );
    dap.ask("disconnect", json!({}));
    let status = dap.child.wait().unwrap();
    assert!(status.success(), "{status}");
}

#[test]
fn a_running_program_can_be_paused() {
    let w = common::written("cli-pause", "fun spin n =\n  spin n\n", |at| {
        format!(
            "entry t:Main/main\nanswer none\n{}\n\
             def t:Main/spin @\"spin\" (n: i64 @\"n\" \"Int\"; k: ptr) =\n  \
             {} t:Main/spin(n; k)\n\n\
             def t:Main/main @\"main\" (; k: ptr) =\n  t:Main/spin(3; k)\n",
            common::PRELUDE,
            at("spin n\n"),
        )
    });
    let mut dap = Dap::start();
    dap.ask("initialize", json!({}));
    dap.ask("launch", json!({ "program": w.program }));
    dap.ask("configurationDone", json!({}));
    std::thread::sleep(Duration::from_millis(100));
    dap.send("pause", json!({ "threadId": 1 }));
    let mut seen = Vec::new();
    let stopped = dap.event("stopped", &mut seen);
    assert_eq!(stopped["body"]["reason"], "pause");
    let trace = dap.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["name"], "spin");
    // It runs on from where it was paused.
    dap.ask(
        "setBreakpoints",
        json!({ "source": { "path": w.source }, "breakpoints": [{ "line": 2 }] }),
    );
    dap.send("continue", json!({ "threadId": 1 }));
    let stopped = dap.event("stopped", &mut seen);
    assert_eq!(stopped["body"]["reason"], "breakpoint");
    dap.ask("disconnect", json!({}));
    assert!(dap.child.wait().unwrap().success());
}
