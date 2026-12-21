//! `glade dap` -- a debug adapter for a program of Cut, speaking the Debug
//! Adapter Protocol over stdin and stdout.
//!
//! An editor (or a front end's own `dap`, which builds the program and hands
//! the session over) starts it, sends `launch` with a file of Cut built with
//! positions and names (`docs/CUT.md`, "Positions and names"), and from then
//! on asks it to run, stop, step and describe what it sees. The debugging
//! itself is [`session::Session`]; this module is the protocol and the loop.
//! It knows nothing of the language the Cut was written from: every name and
//! type it shows is one the Cut gave it.
//!
//! # Launching
//!
//! ```json
//! {
//!   "program": "/abs/path/Main.cut",
//!   "args": ["what", "the", "program", "is", "given"],
//!   "stopOnEntry": false,
//!   "entry": { "function": "double", "args": ["21"], "result": "i64" }
//! }
//! ```
//!
//! `entry` is optional: debug one function, by the name the program shows it
//! by (`def S @"double"`) or its symbol, called with arguments written as
//! Cut (`21`, `"text"`, `unit`, a constructor applied), rather than the
//! program's own entry. It stops as the function is entered. `result` is how
//! what it answers is represented, as Cut writes a representation, where no
//! call of it in the program binds its value to say so; it is optional.
//!
//! # Running without blocking
//!
//! While the program runs, the adapter still has to answer: a `pause` has to
//! land, and an editor asks for threads and sets breakpoints whenever it likes.
//! So stdin is read on a thread of its own, and the program runs in slices of
//! [`SLICE`] instructions with the queue checked between them. A slice is small
//! enough that a pause feels immediate and large enough that checking costs
//! nothing measurable.
//!
//! # Output
//!
//! What the program writes would otherwise go to stdout, which is the
//! protocol. It is captured and forwarded as `output` events, which is where
//! an editor shows a debuggee's console; reading the console sees the end of
//! input, and `Process.exit` ends the program, not the adapter.

mod result;
pub mod session;

use serde_json::{Value as Json, json};
use session::{Exit, Mode, Session, Stop};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc;

/// Instructions run between looks at the request queue.
const SLICE: u64 = 20_000;

/// The one thread the debugger runs.
const THREAD: i64 = 1;

/// Serve one debugging session on stdin and stdout, until the editor
/// disconnects.
pub fn run() -> std::io::Result<()> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        while let Some(msg) = read_message(&mut input) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });
    let stdout = std::io::stdout();
    let mut adapter = Adapter::new(Box::new(stdout.lock()));
    adapter.serve(rx);
    Ok(())
}

/// Read one `Content-Length`-framed message.
pub fn read_message(input: &mut impl BufRead) -> Option<Json> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            if length.is_some() {
                break;
            }
            continue;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            length = v.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0; length?];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// Write one message, framed.
pub fn write_message(out: &mut impl Write, msg: &Json) -> std::io::Result<()> {
    let body = msg.to_string();
    write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    out.flush()
}

pub struct Adapter {
    out: Box<dyn Write>,
    seq: i64,
    session: Option<Session>,
    /// Breakpoints the editor set before the program was built, by file.
    pending_breakpoints: Vec<(PathBuf, Vec<u32>)>,
    /// Function breakpoints set before the program was built.
    pending_functions: Vec<String>,
    stop_on_entry: bool,
    running: bool,
    done: bool,
    lines_from_1: bool,
    columns_from_1: bool,
}

impl Adapter {
    pub fn new(out: Box<dyn Write>) -> Adapter {
        Adapter {
            out,
            seq: 1,
            session: None,
            pending_breakpoints: Vec::new(),
            pending_functions: Vec::new(),
            stop_on_entry: false,
            running: false,
            done: false,
            lines_from_1: true,
            columns_from_1: true,
        }
    }

    /// Handle messages from `rx`, running the program between them, until
    /// the editor says goodbye or goes away.
    pub fn serve(&mut self, rx: mpsc::Receiver<Json>) {
        while !self.done {
            let msg = if self.running {
                match rx.try_recv() {
                    Ok(m) => Some(m),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                }
            };
            if let Some(m) = msg {
                self.handle(m);
            }
            if self.running {
                self.slice();
            }
        }
    }

    /// Run until the program stops or finishes -- for a caller driving
    /// [`Adapter::handle`] by hand rather than through [`Adapter::serve`].
    pub fn settle(&mut self) {
        while self.running {
            self.slice();
        }
    }

    /// Run one slice, and report whatever it stopped for.
    fn slice(&mut self) {
        let Some(s) = &mut self.session else {
            self.running = false;
            return;
        };
        let stop = s.run(SLICE);
        self.flush_output();
        if let Some(stop) = stop {
            self.running = false;
            self.report(stop);
        }
    }

    fn flush_output(&mut self) {
        let Some(s) = &mut self.session else { return };
        let (out, err) = (s.take_output(), s.take_errors());
        if !out.is_empty() {
            self.event("output", json!({ "category": "stdout", "output": out }));
        }
        if !err.is_empty() {
            self.event("output", json!({ "category": "stderr", "output": err }));
        }
    }

    fn report(&mut self, stop: Stop) {
        let (reason, text) = match stop {
            Stop::Entry => ("entry", None),
            Stop::Breakpoint => ("breakpoint", None),
            Stop::Step => ("step", None),
            Stop::Pause => ("pause", None),
            Stop::Exception(msg) => ("exception", Some(msg)),
            Stop::Exited(exit) => {
                // A program's entry gives back `()`, which says nothing; a
                // function's value is what it was run for.
                let (line, code) = match exit {
                    Exit::Returned(v) if v == "()" => (String::new(), 0),
                    Exit::Returned(v) => (format!("=> {v}\n"), 0),
                    Exit::Status(code) => (String::new(), code),
                    Exit::Failed(e) => (format!("{e}\n"), 1),
                };
                let category = if code == 0 { "console" } else { "stderr" };
                if !line.is_empty() {
                    self.event("output", json!({ "category": category, "output": line }));
                }
                self.event("exited", json!({ "exitCode": code }));
                self.event("terminated", json!({}));
                return;
            }
        };
        let mut body = json!({
            "reason": reason,
            "threadId": THREAD,
            "allThreadsStopped": true,
        });
        if let Some(t) = text {
            body["description"] = json!("Runtime error");
            body["text"] = json!(t);
        }
        self.event("stopped", body);
    }

    // --- messages -----------------------------------------------------------

    fn send(&mut self, mut msg: Json) {
        msg["seq"] = json!(self.seq);
        self.seq += 1;
        let _ = write_message(&mut self.out, &msg);
    }

    fn event(&mut self, event: &str, body: Json) {
        self.send(json!({ "type": "event", "event": event, "body": body }));
    }

    fn respond(&mut self, req: &Json, body: Json) {
        self.send(json!({
            "type": "response",
            "request_seq": req["seq"],
            "command": req["command"],
            "success": true,
            "body": body,
        }));
    }

    fn fail(&mut self, req: &Json, message: impl Into<String>) {
        let message = message.into();
        self.send(json!({
            "type": "response",
            "request_seq": req["seq"],
            "command": req["command"],
            "success": false,
            "message": message,
            "body": { "error": { "id": 1, "format": message, "showUser": true } },
        }));
    }

    pub fn handle(&mut self, req: Json) {
        if req["type"] != "request" {
            return;
        }
        let args = req["arguments"].clone();
        match req["command"].as_str().unwrap_or("") {
            "initialize" => {
                self.lines_from_1 = args["linesStartAt1"].as_bool().unwrap_or(true);
                self.columns_from_1 = args["columnsStartAt1"].as_bool().unwrap_or(true);
                self.respond(
                    &req,
                    json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsFunctionBreakpoints": true,
                        "supportsEvaluateForHovers": true,
                        "supportsTerminateRequest": true,
                    }),
                );
            }

            "launch" => {
                let Some(program) = args["program"].as_str() else {
                    return self.fail(
                        &req,
                        "`program` is required: a file of Cut built with positions",
                    );
                };
                self.stop_on_entry = args["stopOnEntry"].as_bool().unwrap_or(false);
                let strings = |v: &Json| -> Vec<String> {
                    v.as_array()
                        .map(|xs| {
                            xs.iter()
                                .map(|x| match x.as_str() {
                                    Some(s) => s.to_string(),
                                    None => x.to_string(),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                };
                // What the program is given as its arguments.
                cut_rt::args::set(strings(&args["args"]));
                let entry = args["entry"]["function"].as_str().map(|f| session::Entry {
                    function: f.to_string(),
                    args: strings(&args["entry"]["args"]),
                    result: args["entry"]["result"].as_str().map(str::to_string),
                });
                match Session::launch(std::path::Path::new(program), entry.as_ref()) {
                    Ok(s) => {
                        self.session = Some(s);
                        for (path, lines) in std::mem::take(&mut self.pending_breakpoints) {
                            if let Some(s) = &mut self.session {
                                s.set_breakpoints(&path, &lines);
                            }
                        }
                        let names = std::mem::take(&mut self.pending_functions);
                        if let Some(s) = &mut self.session {
                            s.set_function_breakpoints(&names);
                        }
                        self.respond(&req, json!({}));
                        self.event("initialized", json!({}));
                    }
                    Err(e) => {
                        self.event(
                            "output",
                            json!({ "category": "stderr", "output": format!("{e}\n") }),
                        );
                        self.fail(&req, e);
                    }
                }
            }

            "setBreakpoints" => {
                let Some(path) = args["source"]["path"].as_str() else {
                    return self.respond(&req, json!({ "breakpoints": [] }));
                };
                let lines: Vec<u32> = args["breakpoints"]
                    .as_array()
                    .map(|bs| {
                        bs.iter()
                            .filter_map(|b| b["line"].as_u64())
                            .map(|l| self.line_in(l as u32))
                            .collect()
                    })
                    .unwrap_or_default();
                let path = PathBuf::from(path);
                let landed = match &mut self.session {
                    Some(s) => s.set_breakpoints(&path, &lines),
                    None => {
                        self.pending_breakpoints.retain(|(p, _)| *p != path);
                        self.pending_breakpoints.push((path, lines.clone()));
                        lines.iter().map(|l| Some(*l)).collect()
                    }
                };
                let breakpoints: Vec<Json> = landed
                    .into_iter()
                    .map(|l| match l {
                        Some(line) => json!({ "verified": true, "line": self.line_out(line) }),
                        None => json!({ "verified": false, "message": "no code on or just after this line" }),
                    })
                    .collect();
                self.respond(&req, json!({ "breakpoints": breakpoints }));
            }

            "setFunctionBreakpoints" => {
                let names: Vec<String> = args["breakpoints"]
                    .as_array()
                    .map(|bs| {
                        bs.iter()
                            .filter_map(|b| b["name"].as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let lines_from_1 = self.lines_from_1;
                let rows: Vec<Json> = match &mut self.session {
                    Some(s) => {
                        let landed = s.set_function_breakpoints(&names);
                        landed
                            .into_iter()
                            .zip(&names)
                            .map(|(at, name)| match at {
                                Some(loc) => {
                                    let mut row = json!({ "verified": true });
                                    if let Some(file) = s.file(loc) {
                                        let (line, _) = file.position(loc.span.start);
                                        let line = if lines_from_1 { line } else { line - 1 };
                                        row["line"] = json!(line);
                                        row["source"] = source_json(file);
                                    }
                                    row
                                }
                                None => json!({
                                    "verified": false,
                                    "message": format!("no function is called `{name}`"),
                                }),
                            })
                            .collect()
                    }
                    None => {
                        self.pending_functions = names.clone();
                        names.iter().map(|_| json!({ "verified": true })).collect()
                    }
                };
                self.respond(&req, json!({ "breakpoints": rows }));
            }

            "setExceptionBreakpoints" => self.respond(&req, json!({})),

            "configurationDone" => {
                self.respond(&req, json!({}));
                let Some(s) = &mut self.session else { return };
                if s.resume_until_entered() {
                    self.running = true;
                } else if self.stop_on_entry {
                    let stop = s.stop_at_entry();
                    self.flush_output();
                    if let Some(stop) = stop {
                        self.report(stop);
                    }
                } else {
                    s.resume(Mode::Continue);
                    self.running = true;
                }
            }

            "threads" => self.respond(
                &req,
                json!({ "threads": [{ "id": THREAD, "name": "main" }] }),
            ),

            "stackTrace" => {
                let start = args["startFrame"].as_u64().unwrap_or(0) as usize;
                let levels = match args["levels"].as_u64() {
                    Some(0) | None => 1000,
                    Some(n) => n as usize,
                };
                let Some(s) = &self.session else {
                    return self.respond(&req, json!({ "stackFrames": [], "totalFrames": 0 }));
                };
                let frames = s.frames(start + levels);
                let total = frames.len();
                let rows: Vec<Json> = frames
                    .iter()
                    .enumerate()
                    .skip(start)
                    .map(|(i, f)| {
                        let mut row = json!({ "id": i, "name": f.name, "line": 0, "column": 0 });
                        if let Some((file, loc)) =
                            f.loc.and_then(|l| s.file(l).map(|file| (file, l)))
                        {
                            let (line, col) = file.position(loc.span.start);
                            row["line"] = json!(self.line_out(line));
                            row["column"] = json!(self.column_out(col));
                            let (end_line, end_col) = file.position(loc.span.end);
                            row["endLine"] = json!(self.line_out(end_line));
                            row["endColumn"] = json!(self.column_out(end_col));
                            row["source"] = source_json(file);
                        }
                        row
                    })
                    .collect();
                self.respond(&req, json!({ "stackFrames": rows, "totalFrames": total }));
            }

            "scopes" => {
                let frame = args["frameId"].as_u64().unwrap_or(0) as usize;
                let Some(s) = &mut self.session else {
                    return self.respond(&req, json!({ "scopes": [] }));
                };
                let scopes: Vec<Json> = s
                    .scopes(frame)
                    .into_iter()
                    .map(|sc| {
                        json!({
                            "name": sc.name,
                            "variablesReference": sc.reference,
                            "expensive": sc.expensive,
                            "presentationHint": match sc.name {
                                "Locals" => "locals",
                                "Registers" => "registers",
                                _ => "",
                            },
                        })
                    })
                    .collect();
                self.respond(&req, json!({ "scopes": scopes }));
            }

            "variables" => {
                let reference = args["variablesReference"].as_u64().unwrap_or(0) as u32;
                let Some(s) = &mut self.session else {
                    return self.respond(&req, json!({ "variables": [] }));
                };
                let rows: Vec<Json> = s
                    .variables(reference)
                    .into_iter()
                    .map(|v| {
                        let mut row = json!({
                            "name": v.name,
                            "value": v.value,
                            "variablesReference": v.children,
                        });
                        if let Some(ty) = v.ty.filter(|t| !t.is_empty()) {
                            row["type"] = json!(ty);
                        }
                        row
                    })
                    .collect();
                self.respond(&req, json!({ "variables": rows }));
            }

            "evaluate" => {
                let frame = args["frameId"].as_u64().unwrap_or(0) as usize;
                let expr = args["expression"].as_str().unwrap_or("");
                let found = self.session.as_mut().and_then(|s| s.evaluate(frame, expr));
                match found {
                    Some(v) => {
                        let mut body =
                            json!({ "result": v.value, "variablesReference": v.children });
                        if let Some(ty) = v.ty.filter(|t| !t.is_empty()) {
                            body["type"] = json!(ty);
                        }
                        self.respond(&req, body)
                    }
                    None => self.fail(&req, format!("`{expr}` is not a name in scope here")),
                }
            }

            command @ ("continue" | "next" | "stepIn" | "stepOut") => {
                let mode = match command {
                    "continue" => Mode::Continue,
                    "next" => Mode::StepOver,
                    "stepIn" => Mode::StepIn,
                    _ => Mode::StepOut,
                };
                let Some(s) = &mut self.session else {
                    return self.fail(&req, "nothing is running");
                };
                if s.is_finished() {
                    return self.fail(
                        &req,
                        "the program has stopped for good: it failed or finished",
                    );
                }
                s.resume(mode);
                self.running = true;
                if command == "continue" {
                    self.respond(&req, json!({ "allThreadsContinued": true }));
                } else {
                    self.respond(&req, json!({}));
                }
            }

            "pause" => {
                self.respond(&req, json!({}));
                if self.running {
                    self.running = false;
                    self.flush_output();
                    self.report(Stop::Pause);
                }
            }

            "disconnect" | "terminate" => {
                self.respond(&req, json!({}));
                if req["command"] == "terminate" {
                    self.event("terminated", json!({}));
                }
                self.running = false;
                self.done = req["command"] == "disconnect";
            }

            other => self.fail(&req, format!("`{other}` is not supported")),
        }
    }

    fn line_in(&self, line: u32) -> u32 {
        if self.lines_from_1 { line } else { line + 1 }
    }

    fn line_out(&self, line: u32) -> u32 {
        if self.lines_from_1 { line } else { line - 1 }
    }

    fn column_out(&self, col: u32) -> u32 {
        if self.columns_from_1 { col } else { col - 1 }
    }
}

fn source_json(file: &session::SourceFile) -> Json {
    match &file.path {
        Some(p) => json!({
            "name": p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            "path": session::plain_path(&p.display().to_string()),
        }),
        None => json!({ "name": file.name }),
    }
}
