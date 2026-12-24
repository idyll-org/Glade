//! **The reference interpreter**: what a Cut program means.
//!
//! It runs Cut as it is written, by cut elimination: a value given to a
//! `case` picks the arm, to a `μ̃` binds and continues, to a method call
//! enters the method; `<μ k. s | c>` runs `s` with `k` bound to `c`. What it
//! answers, what it prints and what it fails with are what the program does,
//! and the AxCut machine, Glade and Silo must all agree with it.
//!
//! It is a loop over states, never a recursion of the host's: a program that
//! recurses a million deep runs in constant host stack, as Cut's own
//! continuations are values on the heap.
//!
//! **A `μ` not in a cut.** `f(x, μ k. s)` gives `f` the value `s` gives `k`,
//! and so has to run `s` first, with `k` the rest of the call. That is
//! focusing -- `f(x, μ k. s)` is `<μ k. s | μ̃ y. f(x, y)>` -- and the
//! interpreter does it as it goes: evaluating a statement's producers is
//! pure, so on meeting a `μ` it runs the `μ`'s body with a continuation that
//! notes the value and runs the statement again, which this time finds it.
//!
//! **Effects.** A `handle` pushes a frame on the handlers in scope; a
//! `perform` runs the nearest clause for its operation, outside that frame,
//! with the resumption and the frame's continuation. Handlers are deep: the
//! resumption continues the body inside the frame. The frame keeps where its
//! value goes in a cell, which resuming sets to the resumption's own
//! continuation, so the clause that resumed gets the body's answer back -- as
//! The evidence `target` does. A consumer runs under the handlers that
//! were in scope where it was written; a method or a definition, under its
//! caller's. An operation no handler answers is performed by the runtime the
//! `native` table binds it to.
//!
//! **Primitives.** `prim op` is `cut_rt::Prim`'s `op`, by the name lowering
//! knows it by, and does what it does on every runtime: the numbers are
//! `cut_rt::num`'s, the text `cut_rt::text`'s, a hash `cut_rt::hash`'s, and
//! `show` writes a value as Glade does. A primitive that needs a scheduler
//! -- a green thread's, a transaction's -- and one that is the back end's
//! own, which a front end never writes, are refused, and say so.

use crate::*;
use cut_rt::Prim;
use cut_rt::num::{self, Arith, Bits, Cmp, IntTarget, Num, Width};
use cut_rt::roles::{Role, TUPLE};
use num_bigint::BigInt;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// What a run did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    /// What it wrote to standard output, the answer included.
    pub output: String,
    /// What it wrote to standard error.
    pub errors: String,
    /// Its exit status: `0`, or what `Process.exit` was given.
    pub status: i64,
}

/// What the program reads, and how far it may go.
#[derive(Debug, Clone)]
pub struct Options {
    /// The lines `Console.readLine` answers, in order.
    pub input: Vec<String>,
    /// What `Process.argv` answers.
    pub argv: Vec<String>,
    /// Steps before giving up, so that a test of a program that loops ends.
    pub fuel: u64,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            input: Vec::new(),
            argv: Vec::new(),
            fuel: 100_000_000,
        }
    }
}

/// Run `p` from its vals and then its entry. `Err` is a run-time error, with
/// what had been printed before it.
pub fn run(p: &Program, opts: &Options) -> Result<Outcome, (String, Outcome)> {
    let mut m = Machine::new(p, opts.clone());
    match m.main() {
        Ok(()) => Ok(m.outcome),
        Err(e) => Err((e, m.outcome)),
    }
}

// --- values ---------------------------------------------------------------------------

/// A value, as the interpreter holds one.
#[derive(Clone)]
pub enum Value<'p> {
    Int(i64),
    Float(f64),
    /// A sized integer: its width, and its bits masked to it, as
    /// `cut_rt::num` holds one.
    Word(Width, u64),
    Float32(f32),
    BigInt(Rc<BigInt>),
    Bool(bool),
    Char(char),
    Unit,
    Str(Rc<str>),
    Desc(Rep),
    Data(Rc<Data<'p>>),
    Tuple(Rc<Vec<Value<'p>>>),
    Array(Rc<Vec<Value<'p>>>),
    Record(Rc<Vec<(String, Value<'p>)>>),
    Obj(Rc<Obj<'p>>),
    Cont(Rc<Cont<'p>>),
    Resume(Rc<Resumption<'p>>),
    /// A mutable cell: a value with identity.
    Ref(Rc<RefCell<Value<'p>>>),
    /// A mutable array, from `stNewArray`: the other value with identity.
    MutArray(Rc<RefCell<Vec<Value<'p>>>>),
    /// A value put in a compact region, and the region.
    Compact(Rc<Compacted<'p>>),
}

/// What `compact` answers: the value, as it is -- nothing here moves, so a
/// region is only the count that makes `compactSize` say what Glade's would.
pub struct Compacted<'p> {
    value: Value<'p>,
    region: Rc<RefCell<Region<'p>>>,
}

/// A compact region, as far as sizing it goes: every value put in (which
/// keeps each part alive, so an address counted is never another's later),
/// the parts already counted, and the VM heap slots they add up to.
#[derive(Default)]
pub struct Region<'p> {
    roots: Vec<Value<'p>>,
    seen: HashSet<*const ()>,
    slots: usize,
}

pub struct Data<'p> {
    pub ctor: &'p Symbol,
    pub fields: Vec<Value<'p>>,
}

/// An object: its methods, and the environment they close over.
pub struct Obj<'p> {
    methods: &'p [Method],
    env: Env<'p>,
}

/// A continuation, as a value.
pub enum Cont<'p> {
    Halt,
    /// A consumer as written, with the names and the handlers in scope there.
    Consumer {
        c: &'p Consumer,
        env: Env<'p>,
        handlers: Handlers<'p>,
    },
    /// A handle's body's own continuation: what it answers goes to `return`.
    Return(Rc<Frame<'p>>),
    /// The rest of a statement whose `μ` is being run: see the module docs.
    Focus {
        at: Focused<'p>,
        hole: usize,
        filled: Rc<HashMap<usize, Value<'p>>>,
        env: Env<'p>,
        handlers: Handlers<'p>,
    },
}

/// What a [`Cont::Focus`] runs again.
#[derive(Clone)]
pub enum Focused<'p> {
    Statement(&'p Statement),
    /// A method call, given the object it was given.
    Method(&'p Consumer, Value<'p>),
}

/// A `perform`'s resumption: the frame it came through, and the
/// continuation the operation's value goes to.
pub struct Resumption<'p> {
    frame: Rc<Frame<'p>>,
    cont: Rc<Cont<'p>>,
}

/// A handler in scope.
pub struct Frame<'p> {
    handle: &'p Handle,
    env: Env<'p>,
    /// The handlers outside this one, which its clauses run under.
    outer: Handlers<'p>,
    /// Where the handle's value goes now.
    target: RefCell<Rc<Cont<'p>>>,
}

pub type Handlers<'p> = Option<Rc<HandlerList<'p>>>;

pub struct HandlerList<'p> {
    frame: Rc<Frame<'p>>,
    next: Handlers<'p>,
}

/// Names and their values: a persistent list, newest first.
pub type Env<'p> = Option<Rc<Binding<'p>>>;

pub struct Binding<'p> {
    name: &'p str,
    value: Value<'p>,
    next: Env<'p>,
}

fn bind<'p>(env: &Env<'p>, name: &'p str, value: Value<'p>) -> Env<'p> {
    Some(Rc::new(Binding {
        name,
        value,
        next: env.clone(),
    }))
}

fn lookup<'p>(env: &Env<'p>, name: &str) -> Option<Value<'p>> {
    let mut at = env;
    while let Some(b) = at {
        if b.name == name {
            return Some(b.value.clone());
        }
        at = &b.next;
    }
    None
}

impl<'p> Value<'p> {
    fn kind(&self) -> &'static str {
        match self {
            Value::Int(_) => "an i64",
            Value::Float(_) => "a float",
            Value::Word(w, _) => match w {
                Width::I8 => "an i8",
                Width::I16 => "an i16",
                Width::I32 => "an i32",
                Width::U8 => "a u8",
                Width::U16 => "a u16",
                Width::U32 => "a u32",
                Width::U64 => "a u64",
            },
            Value::Float32(_) => "an f32",
            Value::BigInt(_) => "a big integer",
            Value::Bool(_) => "a bool",
            Value::Char(_) => "a char",
            Value::Unit => "unit",
            Value::Str(_) => "a str",
            Value::Desc(_) => "a descriptor",
            Value::Data(_) => "data",
            Value::Tuple(_) => "a tuple",
            Value::Array(_) => "an array",
            Value::Record(_) => "a record",
            Value::Obj(_) => "an object",
            Value::Cont(_) => "a continuation",
            Value::Resume(_) => "a resumption",
            Value::Ref(_) => "a ref",
            Value::MutArray(_) => "a mutable array",
            Value::Compact(_) => "a compact value",
        }
    }
}

// --- the machine ---------------------------------------------------------------------

enum State<'p> {
    Exec(Exec<'p>),
    Give(Value<'p>, Rc<Cont<'p>>),
    Done,
}

/// A statement to run, where, and what of it is already known.
struct Exec<'p> {
    at: Focused<'p>,
    env: Env<'p>,
    handlers: Handlers<'p>,
    filled: Rc<HashMap<usize, Value<'p>>>,
}

/// Evaluating a producer: its value, or a `μ` that must run first.
enum Eval<'p> {
    Value(Value<'p>),
    Mu(&'p Producer),
}

struct Machine<'p> {
    program: &'p Program,
    defs: HashMap<&'p Symbol, &'p Def>,
    vals: HashMap<&'p Symbol, Value<'p>>,
    natives: HashMap<&'p Symbol, &'p str>,
    roles: HashMap<&'p str, &'p Symbol>,
    /// The primitive each name a `prim` gives is, once looked up.
    prims: HashMap<&'p str, Option<Prim>>,
    opts: Options,
    input: std::collections::VecDeque<String>,
    outcome: Outcome,
    /// What a `halt` received last.
    halted: Option<Value<'p>>,
    steps: u64,
    /// Set by `Process.exit`: the run is over.
    exited: bool,
    /// `Random`'s state: `0` until it is first asked.
    seed: u64,
    /// When the run began, for `Time.monotonic`.
    started: std::time::Instant,
}

type R<T> = Result<T, String>;

fn err<T>(msg: impl Into<String>) -> R<T> {
    Err(msg.into())
}

impl<'p> Machine<'p> {
    fn new(program: &'p Program, opts: Options) -> Machine<'p> {
        Machine {
            program,
            defs: program.defs.iter().map(|d| (&d.symbol, d)).collect(),
            vals: HashMap::new(),
            natives: program
                .natives
                .iter()
                .map(|(op, rt)| (op, rt.as_str()))
                .collect(),
            roles: program.roles.iter().map(|(r, k)| (r.as_str(), k)).collect(),
            prims: HashMap::new(),
            input: opts.input.iter().cloned().collect(),
            opts,
            outcome: Outcome::default(),
            halted: None,
            steps: 0,
            exited: false,
            seed: 0,
            started: std::time::Instant::now(),
        }
    }

    fn main(&mut self) -> R<()> {
        for v in &self.program.vals {
            let value = self.run_to_halt(&v.body)?;
            if self.exited {
                return Ok(());
            }
            self.vals.insert(&v.symbol, value);
        }
        let Some(entry) = &self.program.entry else {
            return Ok(());
        };
        let Some(def) = self.defs.get(entry).copied() else {
            return err(format!("the entry `{entry}` is not defined"));
        };
        if !def.params.is_empty() || def.conts.len() != 1 {
            return err(format!(
                "the entry `{entry}` must take only its continuation"
            ));
        }
        let env = bind(&None, &def.conts[0], Value::Cont(Rc::new(Cont::Halt)));
        let answer = self.run(State::Exec(Exec {
            at: Focused::Statement(&def.body),
            env,
            handlers: None,
            filled: Rc::default(),
        }))?;
        if self.exited {
            return Ok(());
        }
        if self.program.answer == Answer::Str {
            match answer {
                Value::Str(s) => self.outcome.output.push_str(&s),
                other => return err(format!("the answer is {}, not a str", other.kind())),
            }
        }
        Ok(())
    }

    /// Run `s` until it gives `halt` a value.
    fn run_to_halt(&mut self, s: &'p Statement) -> R<Value<'p>> {
        self.run(State::Exec(Exec {
            at: Focused::Statement(s),
            env: None,
            handlers: None,
            filled: Rc::default(),
        }))
    }

    fn run(&mut self, mut state: State<'p>) -> R<Value<'p>> {
        self.halted = None;
        loop {
            self.steps += 1;
            if self.steps > self.opts.fuel {
                return err("out of fuel: the program ran too long");
            }
            state = match state {
                State::Exec(e) => self.exec(e)?,
                State::Give(v, k) => self.give(v, k)?,
                State::Done => {
                    return Ok(self.halted.take().unwrap_or(Value::Unit));
                }
            };
        }
    }

    // --- giving a value to a continuation -------------------------------------------------

    fn give(&mut self, v: Value<'p>, k: Rc<Cont<'p>>) -> R<State<'p>> {
        match &*k {
            Cont::Halt => {
                self.halted = Some(v);
                Ok(State::Done)
            }
            Cont::Return(frame) => {
                let (x, kname, body) = &frame.handle.ret;
                let target = frame.target.borrow().clone();
                let env = bind(&frame.env, &x.name, v);
                let env = bind(&env, kname, Value::Cont(target));
                Ok(exec(Focused::Statement(body), env, frame.outer.clone()))
            }
            Cont::Focus {
                at,
                hole,
                filled,
                env,
                handlers,
            } => {
                let mut filled = (**filled).clone();
                filled.insert(*hole, v);
                Ok(State::Exec(Exec {
                    at: at.clone(),
                    env: env.clone(),
                    handlers: handlers.clone(),
                    filled: Rc::new(filled),
                }))
            }
            Cont::Consumer { c, env, handlers } => match c {
                Consumer::MuTilde(x, s) => Ok(exec(
                    Focused::Statement(s),
                    bind(env, &x.name, v),
                    handlers.clone(),
                )),
                Consumer::Case(arms) => self.case(arms, v, env, handlers),
                Consumer::Method(..) => Ok(State::Exec(Exec {
                    at: Focused::Method(c, v),
                    env: env.clone(),
                    handlers: handlers.clone(),
                    filled: Rc::default(),
                })),
                Consumer::Var(_) | Consumer::Halt => {
                    unreachable!("a variable or `halt` is resolved before it is given anything")
                }
            },
        }
    }

    fn case(
        &mut self,
        arms: &'p [Arm],
        v: Value<'p>,
        env: &Env<'p>,
        handlers: &Handlers<'p>,
    ) -> R<State<'p>> {
        let fields: Vec<Value<'p>> = match &v {
            Value::Data(d) => d.fields.clone(),
            Value::Tuple(t) => (**t).clone(),
            _ => Vec::new(),
        };
        for arm in arms {
            let hit = match (&arm.pattern, &v) {
                (Pattern::Con(k), Value::Data(d)) => k == d.ctor,
                (Pattern::Tuple, Value::Tuple(_)) => true,
                (Pattern::Default, _) => true,
                _ => false,
            };
            if !hit {
                continue;
            }
            let mut env = env.clone();
            if arm.pattern != Pattern::Default {
                if arm.fields.len() != fields.len() {
                    return err(format!(
                        "an arm binds {} fields of a value with {}",
                        arm.fields.len(),
                        fields.len()
                    ));
                }
                for (b, f) in arm.fields.iter().zip(fields.iter()) {
                    env = bind(&env, &b.name, f.clone());
                }
            }
            return Ok(exec(Focused::Statement(&arm.body), env, handlers.clone()));
        }
        let what = match &v {
            Value::Data(d) => format!("`{}`", d.ctor),
            other => other.kind().to_string(),
        };
        err(format!("no arm of a case matches {what}"))
    }

    // --- running a statement -----------------------------------------------------------

    fn exec(&mut self, e: Exec<'p>) -> R<State<'p>> {
        let Exec {
            at,
            env,
            handlers,
            filled,
        } = e;
        // A `μ` met while evaluating: run its body, then come back here.
        let suspend = |mu: &'p Producer, at: Focused<'p>| -> State<'p> {
            let Producer::Mu(k, s) = mu else {
                unreachable!("only a μ suspends")
            };
            let back = Cont::Focus {
                at,
                hole: mu as *const Producer as usize,
                filled: filled.clone(),
                env: env.clone(),
                handlers: handlers.clone(),
            };
            exec(
                Focused::Statement(s),
                bind(&env, k, Value::Cont(Rc::new(back))),
                handlers.clone(),
            )
        };
        let s = match at {
            Focused::Method(c, obj) => {
                let Consumer::Method(m, args, conts) = c else {
                    unreachable!("a method is focused on a method call")
                };
                let vals = match self.evals(args, &env, &handlers, &filled)? {
                    Ok(vs) => vs,
                    Err(mu) => return Ok(suspend(mu, Focused::Method(c, obj))),
                };
                let ks = self.conts(conts, &env, &handlers)?;
                return self.invoke(obj, m, vals, ks, handlers);
            }
            // A position does nothing.
            Focused::Statement(s) => s.bare(),
        };
        match s {
            // A `μ` cut against a consumer runs its body with the consumer as `k`.
            Statement::Cut(Producer::Mu(k, body), c) => {
                let k_val = self.cont(c, &env, &handlers)?;
                Ok(exec(
                    Focused::Statement(body),
                    bind(&env, k, Value::Cont(k_val)),
                    handlers,
                ))
            }
            Statement::Cut(p, c) => {
                let v = match self.eval(p, &env, &handlers, &filled)? {
                    Eval::Value(v) => v,
                    Eval::Mu(mu) => return Ok(suspend(mu, Focused::Statement(s))),
                };
                let k = self.cont(c, &env, &handlers)?;
                Ok(State::Give(v, k))
            }
            Statement::Let(x, p, body) => {
                let v = match self.eval(p, &env, &handlers, &filled)? {
                    Eval::Value(v) => v,
                    Eval::Mu(mu) => return Ok(suspend(mu, Focused::Statement(s))),
                };
                Ok(exec(
                    Focused::Statement(body),
                    bind(&env, &x.name, v),
                    handlers,
                ))
            }
            Statement::Call(f, args, conts) => {
                let vals = match self.evals(args, &env, &handlers, &filled)? {
                    Ok(vs) => vs,
                    Err(mu) => return Ok(suspend(mu, Focused::Statement(s))),
                };
                let ks = self.conts(conts, &env, &handlers)?;
                let Some(def) = self.defs.get(f).copied() else {
                    return err(format!("`{f}` is not defined"));
                };
                if def.params.len() != vals.len() || def.conts.len() != ks.len() {
                    return err(format!(
                        "`{f}` takes {} values and {} continuations, and was given {} and {}",
                        def.params.len(),
                        def.conts.len(),
                        vals.len(),
                        ks.len()
                    ));
                }
                let mut env = None;
                for (b, v) in def.params.iter().zip(vals) {
                    env = bind(&env, &b.name, v);
                }
                for (k, v) in def.conts.iter().zip(ks) {
                    env = bind(&env, k, Value::Cont(v));
                }
                Ok(exec(Focused::Statement(&def.body), env, handlers))
            }
            Statement::Prim(op, args, conts) => {
                let vals = match self.evals(args, &env, &handlers, &filled)? {
                    Ok(vs) => vs,
                    Err(mu) => return Ok(suspend(mu, Focused::Statement(s))),
                };
                let ks = self.conts(conts, &env, &handlers)?;
                self.prim(op, vals, ks)
            }
            Statement::Perform(op, args, c) => {
                let vals = match self.evals(args, &env, &handlers, &filled)? {
                    Ok(vs) => vs,
                    Err(mu) => return Ok(suspend(mu, Focused::Statement(s))),
                };
                let k = self.cont(c, &env, &handlers)?;
                self.perform(op, vals, k, handlers)
            }
            Statement::Handle(h) => {
                let target = self.cont(&h.cont, &env, &handlers)?;
                let frame = Rc::new(Frame {
                    handle: h,
                    env: env.clone(),
                    outer: handlers.clone(),
                    target: RefCell::new(target),
                });
                let inside = Some(Rc::new(HandlerList {
                    frame: frame.clone(),
                    next: handlers,
                }));
                let b = Value::Cont(Rc::new(Cont::Return(frame)));
                Ok(exec(
                    Focused::Statement(&h.body),
                    bind(&env, &h.body_cont, b),
                    inside,
                ))
            }
            Statement::Error(msg) => err(msg.clone()),
            Statement::At(..) => unreachable!("a position is looked under"),
        }
    }

    fn invoke(
        &mut self,
        obj: Value<'p>,
        m: &str,
        vals: Vec<Value<'p>>,
        ks: Vec<Rc<Cont<'p>>>,
        handlers: Handlers<'p>,
    ) -> R<State<'p>> {
        match obj {
            Value::Obj(o) => {
                let Some(method) = o.methods.iter().find(|x| x.name == m) else {
                    return err(format!("the object has no method `{m}`"));
                };
                if method.params.len() != vals.len() || method.conts.len() != ks.len() {
                    return err(format!(
                        "`{m}` takes {} values and {} continuations, and was given {} and {}",
                        method.params.len(),
                        method.conts.len(),
                        vals.len(),
                        ks.len()
                    ));
                }
                let mut env = o.env.clone();
                for (b, v) in method.params.iter().zip(vals) {
                    env = bind(&env, &b.name, v);
                }
                for (k, v) in method.conts.iter().zip(ks) {
                    env = bind(&env, k, Value::Cont(v));
                }
                Ok(exec(Focused::Statement(&method.body), env, handlers))
            }
            Value::Resume(r) => {
                // A function's method, since a resumption goes wherever a
                // function can; `resume` names the same method.
                if !matches!(m, "apply" | "resume") || vals.len() != 1 || ks.len() != 1 {
                    return err("a resumption is a function: `apply(v; k)`");
                }
                let (v, k) = (vals.into_iter().next(), ks.into_iter().next());
                *r.frame.target.borrow_mut() = k.expect("one continuation");
                Ok(State::Give(v.expect("one value"), r.cont.clone()))
            }
            other => err(format!("`{m}` called on {}, not an object", other.kind())),
        }
    }

    fn perform(
        &mut self,
        op: &'p Symbol,
        vals: Vec<Value<'p>>,
        k: Rc<Cont<'p>>,
        handlers: Handlers<'p>,
    ) -> R<State<'p>> {
        let mut at = &handlers;
        while let Some(h) = at {
            if let Some(clause) = h.frame.handle.clauses.iter().find(|c| &c.op == op) {
                if clause.params.len() != vals.len() {
                    return err(format!(
                        "`{op}` takes {} arguments, and was given {}",
                        clause.params.len(),
                        vals.len()
                    ));
                }
                let frame = h.frame.clone();
                let resumption = Value::Resume(Rc::new(Resumption {
                    frame: frame.clone(),
                    cont: k,
                }));
                let target = frame.target.borrow().clone();
                let mut env = frame.env.clone();
                for (b, v) in clause.params.iter().zip(vals) {
                    env = bind(&env, &b.name, v);
                }
                env = bind(&env, &clause.resumption, resumption);
                env = bind(&env, &clause.cont, Value::Cont(target));
                return Ok(exec(
                    Focused::Statement(&clause.body),
                    env,
                    frame.outer.clone(),
                ));
            }
            at = &h.next;
        }
        match self.natives.get(op).copied() {
            Some(native) => self.native(native, op, vals, k),
            None => err(format!(
                "`{op}` is performed, but no handler answers it and the native table does not bind it"
            )),
        }
    }

    // --- evaluating ---------------------------------------------------------------------

    fn cont(&mut self, c: &'p Consumer, env: &Env<'p>, handlers: &Handlers<'p>) -> R<Rc<Cont<'p>>> {
        Ok(match c {
            Consumer::Var(k) => match lookup(env, k) {
                Some(Value::Cont(c)) => c,
                Some(other) => {
                    return err(format!("`{k}` is {}, not a continuation", other.kind()));
                }
                None => return err(format!("`{k}` is not bound")),
            },
            Consumer::Halt => Rc::new(Cont::Halt),
            _ => Rc::new(Cont::Consumer {
                c,
                env: env.clone(),
                handlers: handlers.clone(),
            }),
        })
    }

    fn conts(
        &mut self,
        cs: &'p [Consumer],
        env: &Env<'p>,
        handlers: &Handlers<'p>,
    ) -> R<Vec<Rc<Cont<'p>>>> {
        cs.iter().map(|c| self.cont(c, env, handlers)).collect()
    }

    /// Every one of `ps`, or the first `μ` among them still to run.
    fn evals(
        &mut self,
        ps: &'p [Producer],
        env: &Env<'p>,
        handlers: &Handlers<'p>,
        filled: &HashMap<usize, Value<'p>>,
    ) -> R<Result<Vec<Value<'p>>, &'p Producer>> {
        let mut out = Vec::with_capacity(ps.len());
        for p in ps {
            match self.eval(p, env, handlers, filled)? {
                Eval::Value(v) => out.push(v),
                Eval::Mu(mu) => return Ok(Err(mu)),
            }
        }
        Ok(Ok(out))
    }

    fn eval(
        &mut self,
        p: &'p Producer,
        env: &Env<'p>,
        handlers: &Handlers<'p>,
        filled: &HashMap<usize, Value<'p>>,
    ) -> R<Eval<'p>> {
        let all = |m: &mut Self, ps: &'p [Producer]| m.evals(ps, env, handlers, filled);
        Ok(Eval::Value(match p {
            Producer::Var(x) => match lookup(env, x) {
                Some(v) => v,
                None => return err(format!("`{x}` is not bound")),
            },
            Producer::Val(s) => match self.vals.get(s) {
                Some(v) => v.clone(),
                None => return err(format!("`{s}` is read before it is computed, or is no val")),
            },
            Producer::Int(n) => Value::Int(*n),
            Producer::Float(x) => Value::Float(*x),
            Producer::Char(c) => Value::Char(*c),
            Producer::Str(s) => Value::Str(Rc::from(s.as_str())),
            Producer::Bool(b) => Value::Bool(*b),
            Producer::Unit => Value::Unit,
            Producer::Desc(r) => Value::Desc(r.clone()),
            Producer::Con(k, args) => match all(self, args)? {
                Ok(fields) => Value::Data(Rc::new(Data { ctor: k, fields })),
                Err(mu) => return Ok(Eval::Mu(mu)),
            },
            Producer::Tuple(args) => match all(self, args)? {
                Ok(vs) => Value::Tuple(Rc::new(vs)),
                Err(mu) => return Ok(Eval::Mu(mu)),
            },
            Producer::Array(args) => match all(self, args)? {
                Ok(vs) => Value::Array(Rc::new(vs)),
                Err(mu) => return Ok(Eval::Mu(mu)),
            },
            Producer::Record(fields) => {
                let mut out = Vec::new();
                for (l, p) in fields {
                    match self.eval(p, env, handlers, filled)? {
                        Eval::Value(v) => out.push((l.clone(), v)),
                        Eval::Mu(mu) => return Ok(Eval::Mu(mu)),
                    }
                }
                out.sort_by(|a, b| a.0.cmp(&b.0));
                Value::Record(Rc::new(out))
            }
            Producer::Cocase(methods) => Value::Obj(Rc::new(Obj {
                methods,
                env: env.clone(),
            })),
            Producer::Mu(..) => match filled.get(&(p as *const Producer as usize)) {
                Some(v) => v.clone(),
                None => return Ok(Eval::Mu(p)),
            },
        }))
    }

    // --- primitives ------------------------------------------------------------------------

    /// Give a primitive's answer to its continuations: to the one it takes,
    /// or, if it answers a bool, as a test does -- `unit` to the first of two
    /// if false and to the second if true.
    fn answer(&self, op: &str, v: Value<'p>, ks: Vec<Rc<Cont<'p>>>) -> R<State<'p>> {
        match ks.len() {
            1 => Ok(State::Give(v, ks.into_iter().next().expect("one"))),
            2 => match v {
                Value::Bool(b) => {
                    let k = ks.into_iter().nth(usize::from(b)).expect("two");
                    Ok(State::Give(Value::Unit, k))
                }
                other => err(format!(
                    "`{op}` answers {}, which two continuations cannot branch on",
                    other.kind()
                )),
            },
            n => err(format!(
                "`{op}` takes one continuation or two, and was given {n}"
            )),
        }
    }

    /// `prim op(args; ks)`. Three are Cut's own, and lowering makes AxCut's
    /// statements of them: `if`, `select` and `extend`. Every other is one of
    /// `cut_rt::Prim`, by the name lowering knows it by, and does what it does
    /// on every runtime.
    fn prim(&mut self, op: &'p str, args: Vec<Value<'p>>, ks: Vec<Rc<Cont<'p>>>) -> R<State<'p>> {
        let arity = |n: usize| -> R<()> {
            if args.len() == n {
                Ok(())
            } else {
                err(format!(
                    "`{op}` takes {n} arguments, and was given {}",
                    args.len()
                ))
            }
        };
        let label = |v: &Value| match v {
            Value::Str(s) => Ok(s.clone()),
            other => err(format!("`{op}` expects a label, got {}", other.kind())),
        };
        let v = match op {
            "if" => {
                arity(1)?;
                match &args[0] {
                    Value::Bool(b) => Value::Bool(*b),
                    other => return err(format!("`if` expects a bool, got {}", other.kind())),
                }
            }
            // A record's field, by its label -- a literal, a name and not a
            // value -- read, and set or added.
            "select" => {
                arity(2)?;
                let label = label(&args[1])?;
                match &args[0] {
                    Value::Record(fields) => match fields.iter().find(|(l, _)| **l == *label) {
                        Some((_, v)) => v.clone(),
                        None => return err(format!("the record has no field `{label}`")),
                    },
                    other => {
                        return err(format!("`select` expects a record, got {}", other.kind()));
                    }
                }
            }
            "extend" => {
                arity(3)?;
                let label = label(&args[1])?;
                match &args[0] {
                    Value::Record(fields) => {
                        let mut out: Vec<(String, Value<'p>)> = fields
                            .iter()
                            .filter(|(l, _)| **l != *label)
                            .cloned()
                            .collect();
                        out.push((label.to_string(), args[2].clone()));
                        out.sort_by(|a, b| a.0.cmp(&b.0));
                        Value::Record(Rc::new(out))
                    }
                    other => {
                        return err(format!("`extend` expects a record, got {}", other.kind()));
                    }
                }
            }
            _ => {
                let p = *self
                    .prims
                    .entry(op)
                    .or_insert_with(|| crate::lower::prim_named(op));
                let Some(p) = p else {
                    return err(format!("`{op}` is not a primitive of the runtimes"));
                };
                arity(p.arity())?;
                self.primitive(op, p, &args)?
            }
        };
        self.answer(op, v, ks)
    }

    /// What primitive `p`, called `op`, answers given `args`, of which there
    /// are as many as it takes. One arm for each, or for each family; the
    /// numbers are `cut_rt::num`'s and the text `cut_rt::text`'s, as they
    /// are every runtime's.
    fn primitive(&self, op: &str, p: Prim, args: &[Value<'p>]) -> R<Value<'p>> {
        use Prim::*;
        let number = |i: usize| match to_num(&args[i]) {
            Some(n) => Ok(n),
            None => err(format!("`{op}` expects a number, got {}", args[i].kind())),
        };
        let int = |i: usize| match &args[i] {
            Value::Int(n) => Ok(*n),
            other => err(format!("`{op}` expects an i64, got {}", other.kind())),
        };
        let array = |i: usize| match &args[i] {
            Value::Array(a) => Ok(a.clone()),
            other => err(format!("`{op}` expects an array, got {}", other.kind())),
        };
        let string = |i: usize| match &args[i] {
            Value::Str(s) => Ok(s.clone()),
            other => err(format!("`{op}` expects a str, got {}", other.kind())),
        };
        let cell = |i: usize| match &args[i] {
            Value::Ref(c) => Ok(c.clone()),
            other => err(format!("`{op}` expects a ref, got {}", other.kind())),
        };
        let cells = |i: usize| match &args[i] {
            Value::MutArray(c) => Ok(c.clone()),
            other => err(format!(
                "`{op}` expects a mutable array, got {}",
                other.kind()
            )),
        };
        let compacted = |i: usize| match &args[i] {
            Value::Compact(c) => Ok(c.clone()),
            other => err(format!(
                "`{op}` expects a compact value, got {}",
                other.kind()
            )),
        };
        let text = |s: &str| Value::Str(Rc::from(s));
        // A typed primitive is its untyped one: this interpreter has no use
        // for knowing the type.
        let p = p.untyped();
        Ok(match p {
            // --- numbers ------------------------------------------------------------
            Add | Sub | Mul | Div | Mod | Pow => {
                from_num(num::int_arith(arith(p), number(0)?, number(1)?)?)
            }
            Lt | Gt | Le | Ge => Value::Bool(num::int_cmp(cmp(p), number(0)?, number(1)?)?),
            Neg => from_num(num::int_neg(number(0)?)?),
            AddF | SubF | MulF | DivF => {
                from_num(num::float_arith(arith(p), number(0)?, number(1)?)?)
            }
            LtF | GtF | LeF | GeF => Value::Bool(num::float_cmp(cmp(p), number(0)?, number(1)?)?),
            ToFloat => Value::Float(num::to_float(number(0)?)?),
            ToFloat32 => Value::Float32(num::to_float32(number(0)?)?),
            Floor => Value::Int(num::floor(number(0)?)?),
            ToBig => from_num(num::to_int(IntTarget::Big, number(0)?)?),
            ToInt => from_num(num::to_int(IntTarget::Int, number(0)?)?),
            ToWord(w) => from_num(num::to_int(IntTarget::Word(w), number(0)?)?),
            BitWidth => Value::Int(num::bit_width(&number(0)?)?),
            Shl | Shr | Ushr | BitAnd | BitOr | BitXor => {
                from_num(num::int_bits(bits(p), number(0)?, number(1)?)?)
            }
            BitNot => from_num(num::int_not(number(0)?)?),
            PopCount => Value::Int(num::pop_count(number(0)?)?),

            // --- any value -------------------------------------------------------------
            Eq => Value::Bool(self.equal(&args[0], &args[1])),
            Ne => Value::Bool(!self.equal(&args[0], &args[1])),
            Hash => Value::Int(self.hash(&args[0])?),
            Show => text(&self.show(&args[0])),
            // A string as itself, and anything else as `show` renders it.
            Display => match &args[0] {
                Value::Str(s) => Value::Str(s.clone()),
                other => text(&self.show(other)),
            },

            // --- the builtin array ----------------------------------------------------
            ArrayLen => Value::Int(array(0)?.len() as i64),
            ArrayGet => {
                let a = array(0)?;
                let i = int(1)?;
                match usize::try_from(i).ok().and_then(|i| a.get(i)) {
                    Some(v) => v.clone(),
                    None => {
                        return err(format!(
                            "arrayGet: index {i} out of bounds (len {})",
                            a.len()
                        ));
                    }
                }
            }
            // The default, out of bounds.
            ArrayGetOr => {
                let a = array(1)?;
                let i = int(2)?;
                usize::try_from(i)
                    .ok()
                    .and_then(|i| a.get(i).cloned())
                    .unwrap_or_else(|| args[0].clone())
            }
            ArraySet => {
                let mut a = (*array(0)?).clone();
                let i = int(1)?;
                let n = a.len();
                let Some(slot) = usize::try_from(i).ok().and_then(|i| a.get_mut(i)) else {
                    return err(format!("arraySet: index {i} out of bounds (len {n})"));
                };
                *slot = args[2].clone();
                Value::Array(Rc::new(a))
            }
            ArrayPush => {
                let mut a = (*array(0)?).clone();
                a.push(args[1].clone());
                Value::Array(Rc::new(a))
            }
            ArrayPop => {
                let mut a = (*array(0)?).clone();
                if a.pop().is_none() {
                    return err("arrayPop: empty array");
                }
                Value::Array(Rc::new(a))
            }
            // Elements `from` up to `to`, both clamped to the array.
            ArraySlice => {
                let a = array(0)?;
                let n = a.len() as i64;
                let from = int(1)?.clamp(0, n) as usize;
                let to = int(2)?.clamp(from as i64, n) as usize;
                Value::Array(Rc::new(a[from..to].to_vec()))
            }
            ArrayConcat => {
                let mut a = (*array(0)?).clone();
                a.extend(array(1)?.iter().cloned());
                Value::Array(Rc::new(a))
            }

            // --- text ------------------------------------------------------------------
            ConcatStrings => {
                let mut out = String::new();
                for s in array(0)?.iter() {
                    match s {
                        Value::Str(s) => out.push_str(s),
                        other => {
                            return err(format!("`{op}` expects a str, got {}", other.kind()));
                        }
                    }
                }
                text(&out)
            }
            StringByteLength => Value::Int(string(0)?.len() as i64),
            // The byte at an index, as a `u8`.
            StringByteAt => {
                let s = string(0)?;
                let i = int(1)?;
                match usize::try_from(i).ok().and_then(|at| s.as_bytes().get(at)) {
                    Some(b) => Value::Word(Width::U8, u64::from(*b)),
                    None => {
                        return err(format!(
                            "stringByteAt: index {i} out of bounds (len {})",
                            s.len()
                        ));
                    }
                }
            }
            // Bytes `from` up to `to`, clamped; a character cut through
            // leaves U+FFFD.
            StringSlice => text(&cut_rt::text::slice(
                string(0)?.as_bytes(),
                int(1)?,
                int(2)?,
            )),
            StringIndexOf => Value::Int(cut_rt::text::index_of(
                string(0)?.as_bytes(),
                string(1)?.as_bytes(),
                int(2)?,
            )),
            StringCompare => Value::Int(cut_rt::text::compare(
                string(0)?.as_bytes(),
                string(1)?.as_bytes(),
            )),
            // Every piece of UTF-8 cut at UTF-8 is whole UTF-8.
            StringSplit => {
                let (s, sep) = (string(0)?, string(1)?);
                let pieces = cut_rt::text::split(s.as_bytes(), sep.as_bytes())
                    .into_iter()
                    .map(|piece| text(&String::from_utf8_lossy(piece)))
                    .collect();
                Value::Array(Rc::new(pieces))
            }
            CharCode => match &args[0] {
                Value::Char(c) => Value::Int(i64::from(u32::from(*c))),
                other => return err(format!("`{op}` expects a char, got {}", other.kind())),
            },
            CharFromCode => {
                let n = int(0)?;
                match u32::try_from(n).ok().and_then(char::from_u32) {
                    Some(c) => Value::Char(c),
                    None => {
                        return err(format!("charFromCode: {n} is not a Unicode scalar value"));
                    }
                }
            }
            StringToChars => Value::Array(Rc::new(string(0)?.chars().map(Value::Char).collect())),
            CharsToString => {
                let mut out = String::new();
                for c in array(0)?.iter() {
                    match c {
                        Value::Char(c) => out.push(*c),
                        other => {
                            return err(format!("`{op}` expects a char, got {}", other.kind()));
                        }
                    }
                }
                text(&out)
            }

            // --- bytes: an array of `u8`s ----------------------------------------------
            StringToBytes => Value::Array(Rc::new(
                string(0)?
                    .bytes()
                    .map(|b| Value::Word(Width::U8, u64::from(b)))
                    .collect(),
            )),
            // Invalid UTF-8 becomes U+FFFD.
            BytesToString => text(&String::from_utf8_lossy(&bytes_of(op, &args[0])?)),
            BytesToHex => {
                let mut out = String::new();
                for b in bytes_of(op, &args[0])? {
                    out.push(char::from_digit(u32::from(b >> 4), 16).expect("a nibble"));
                    out.push(char::from_digit(u32::from(b & 0xf), 16).expect("a nibble"));
                }
                text(&out)
            }
            // `none` for anything but pairs of hex digits.
            BytesFromHex => {
                let s = string(0)?;
                let digits: Option<Vec<u32>> = s.chars().map(|c| c.to_digit(16)).collect();
                match digits {
                    Some(ds) if ds.len() % 2 == 0 && ds.len() == s.len() => {
                        let bytes = ds
                            .chunks_exact(2)
                            .map(|hl| Value::Word(Width::U8, u64::from((hl[0] << 4) | hl[1])))
                            .collect();
                        self.role("some", vec![Value::Array(Rc::new(bytes))])?
                    }
                    _ => self.role("none", vec![])?,
                }
            }

            // The program stops here, with the message as its error.
            Abort => return err(string(0)?.to_string()),

            // --- mutable state ------------------------------------------------------
            NewRef => Value::Ref(Rc::new(RefCell::new(args[0].clone()))),
            GetRef => cell(0)?.borrow().clone(),
            SetRef => {
                *cell(0)?.borrow_mut() = args[1].clone();
                Value::Unit
            }
            StNewArray => match usize::try_from(int(0)?) {
                Ok(n) => Value::MutArray(Rc::new(RefCell::new(vec![args[1].clone(); n]))),
                Err(_) => {
                    return err(format!(
                        "stNewArray: expected a length of zero or more, got {}",
                        int(0)?
                    ));
                }
            },
            StGetArray => {
                let cells = cells(0)?;
                let cells = cells.borrow();
                let i = int(1)?;
                match usize::try_from(i).ok().and_then(|i| cells.get(i)) {
                    Some(v) => v.clone(),
                    None => {
                        return err(format!(
                            "stGetArray: index {i} out of bounds (len {})",
                            cells.len()
                        ));
                    }
                }
            }
            StSetArray => {
                let cells = cells(0)?;
                let mut cells = cells.borrow_mut();
                let i = int(1)?;
                let n = cells.len();
                let Some(slot) = usize::try_from(i).ok().and_then(|i| cells.get_mut(i)) else {
                    return err(format!("stSetArray: index {i} out of bounds (len {n})"));
                };
                *slot = args[2].clone();
                Value::Unit
            }
            StArrayLen => Value::Int(cells(0)?.borrow().len() as i64),
            // A copy each way.
            StFreeze => Value::Array(Rc::new(cells(0)?.borrow().clone())),
            StThaw => Value::MutArray(Rc::new(RefCell::new((*array(0)?).clone()))),
            RunSt => {
                return err(format!(
                    "`{op}` is not a primitive this interpreter runs: \
                     a front end applies its function, and it never reaches Cut"
                ));
            }

            // --- compact regions -----------------------------------------------------
            Compact => {
                let region = Rc::new(RefCell::new(Region::default()));
                compact_into(&region, &args[0])?;
                Value::Compact(Rc::new(Compacted {
                    value: args[0].clone(),
                    region,
                }))
            }
            GetCompact => compacted(0)?.value.clone(),
            CompactAdd => {
                let region = compacted(0)?.region.clone();
                compact_into(&region, &args[1])?;
                Value::Compact(Rc::new(Compacted {
                    value: args[1].clone(),
                    region,
                }))
            }
            // The bytes Glade's region would take: an estimate, counted as
            // its heap lays objects out (`cut_rt::compact`).
            CompactSize => Value::Int(
                (compacted(0)?.region.borrow().slots * cut_rt::compact::SLOT_BYTES) as i64,
            ),

            // --- what this interpreter does not run ------------------------------------
            ThreadSpawn | ThreadAwait | ThreadYield | ChannelNew | ChannelSend | ChannelReceive
            | ThreadCancel | ThreadCancelled | ThreadDefer | ThreadTake => {
                return err(format!(
                    "`{op}` is not a primitive this interpreter runs: \
                     green threads need a scheduler, and it runs one thread"
                ));
            }
            StmNew | StmRead | StmWrite | StmBegin | StmCommit | StmWait | StmNest | StmMerge
            | StmRollback => {
                return err(format!(
                    "`{op}` is not a primitive this interpreter runs: \
                     transactions need a scheduler, and it runs one thread"
                ));
            }
            GlobalReady | GlobalGet | GlobalSet | Once | TakeOnce | Enter | Detach | Reattach
            | SetField => {
                return err(format!(
                    "`{op}` is not a primitive this interpreter runs: \
                     it is the back end's own, which a front end never writes"
                ));
            }
            IntAdd | IntSub | IntMul | IntDiv | IntMod | IntEq | IntNe | IntLt | IntLe | IntGt
            | IntGe | FloatAdd | FloatSub | FloatMul | FloatDiv | FloatEq | FloatNe | FloatLt
            | FloatLe | FloatGt | FloatGe => unreachable!("made untyped above"),
        })
    }

    // --- what a value is, to the primitives that look at all of it ---------------------------

    /// Does constructor `k` play `role` in this program?
    fn plays(&self, k: &Symbol, role: Role) -> bool {
        self.roles.get(role.name()).is_some_and(|c| *c == k)
    }

    fn is_vector(&self, k: &Symbol) -> bool {
        self.plays(k, Role::VectorEmpty)
            || self.plays(k, Role::VectorSingle)
            || self.plays(k, Role::VectorFull)
    }

    /// A list's elements, if `v` is a whole one.
    fn list_items(&self, v: &Value<'p>) -> Option<Vec<Value<'p>>> {
        let mut out = Vec::new();
        let mut at = v.clone();
        loop {
            let Value::Data(d) = &at else {
                return None;
            };
            if self.plays(d.ctor, Role::Nil) && d.fields.is_empty() {
                return Some(out);
            }
            if !(self.plays(d.ctor, Role::Cons) && d.fields.len() == 2) {
                return None;
            }
            out.push(d.fields[0].clone());
            let next = d.fields[1].clone();
            at = next;
        }
    }

    /// The elements of a vector, which is a tree: see `Std.Collections.Vector`.
    fn vector_elems(&self, v: &Value<'p>) -> Option<Vec<Value<'p>>> {
        let Value::Data(d) = v else {
            return None;
        };
        let arrays = |out: &mut Vec<Value<'p>>, at: &[usize]| {
            for &i in at {
                match &d.fields[i] {
                    Value::Array(xs) => out.extend(xs.iter().cloned()),
                    _ => return None,
                }
            }
            Some(())
        };
        let mut out = Vec::new();
        match d.fields.len() {
            0 if self.plays(d.ctor, Role::VectorEmpty) => {}
            1 if self.plays(d.ctor, Role::VectorSingle) => arrays(&mut out, &[0])?,
            7 if self.plays(d.ctor, Role::VectorFull) => {
                arrays(&mut out, &[2, 3])?;
                self.vector_node_elems(&d.fields[4], &mut out)?;
                arrays(&mut out, &[5, 6])?;
            }
            _ => return None,
        }
        Some(out)
    }

    /// A vector tree's node: a leaf's elements, or each child's in turn.
    fn vector_node_elems(&self, n: &Value<'p>, out: &mut Vec<Value<'p>>) -> Option<()> {
        let Value::Data(d) = n else {
            return None;
        };
        match &d.fields[..] {
            [Value::Array(xs)] if self.plays(d.ctor, Role::VNodeLeaf) => {
                out.extend(xs.iter().cloned());
            }
            [_, Value::Array(kids)] if self.plays(d.ctor, Role::VNodeBranch) => {
                for k in kids.iter() {
                    self.vector_node_elems(k, out)?;
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// Structural equality, as `prim eq` sees it on every runtime: numbers
    /// by value (`cut_rt::num`), a vector as the sequence it holds, a `Ref`
    /// or a mutable array by identity, and anything else by its parts. A list
    /// is as deep as it is long, so this keeps its own list of what is left
    /// to compare.
    fn equal(&self, a: &Value<'p>, b: &Value<'p>) -> bool {
        let mut work = vec![(a.clone(), b.clone())];
        while let Some((a, b)) = work.pop() {
            if let (Some(x), Some(y)) = (to_num(&a), to_num(&b)) {
                if !num::num_eq(&x, &y) {
                    return false;
                }
                continue;
            }
            match (&a, &b) {
                (Value::Data(x), Value::Data(y))
                    if self.is_vector(x.ctor) && self.is_vector(y.ctor) =>
                {
                    match (self.vector_elems(&a), self.vector_elems(&b)) {
                        (Some(xs), Some(ys)) if xs.len() == ys.len() => {
                            work.extend(xs.into_iter().zip(ys));
                        }
                        _ => return false,
                    }
                }
                (Value::Bool(x), Value::Bool(y)) if x == y => {}
                (Value::Char(x), Value::Char(y)) if x == y => {}
                (Value::Unit, Value::Unit) => {}
                (Value::Str(x), Value::Str(y)) if x == y => {}
                (Value::Desc(x), Value::Desc(y)) if held_alike(x) == held_alike(y) => {}
                (Value::Data(x), Value::Data(y)) => {
                    if Rc::ptr_eq(x, y) {
                        continue;
                    }
                    if x.ctor != y.ctor || x.fields.len() != y.fields.len() {
                        return false;
                    }
                    work.extend(x.fields.iter().cloned().zip(y.fields.iter().cloned()));
                }
                (Value::Tuple(x), Value::Tuple(y)) | (Value::Array(x), Value::Array(y)) => {
                    if Rc::ptr_eq(x, y) {
                        continue;
                    }
                    if x.len() != y.len() {
                        return false;
                    }
                    work.extend(x.iter().cloned().zip(y.iter().cloned()));
                }
                // Both kept in label order.
                (Value::Record(x), Value::Record(y)) => {
                    if x.len() != y.len() || x.iter().zip(y.iter()).any(|(f, g)| f.0 != g.0) {
                        return false;
                    }
                    work.extend(
                        x.iter()
                            .map(|f| f.1.clone())
                            .zip(y.iter().map(|g| g.1.clone())),
                    );
                }
                // A place, not what is in it.
                (Value::Ref(x), Value::Ref(y)) if Rc::ptr_eq(x, y) => {}
                (Value::MutArray(x), Value::MutArray(y)) if Rc::ptr_eq(x, y) => {}
                // Immutable, so two are equal when what they hold is.
                (Value::Compact(x), Value::Compact(y)) => {
                    work.push((x.value.clone(), y.value.clone()));
                }
                _ => return false,
            }
        }
        true
    }

    /// `prim hash`: what the value is, fed to `cut_rt::hash::Hasher` in the
    /// order every runtime feeds it -- a value's head, then its parts left to
    /// right -- so that equal values hash alike, and alike everywhere.
    fn hash(&self, v: &Value<'p>) -> R<i64> {
        use cut_rt::hash::{Hasher, unhashable};
        enum Work<'p> {
            Value(Value<'p>),
            Label(String),
        }
        let mut h = Hasher::new();
        let mut work = vec![Work::Value(v.clone())];
        while let Some(w) = work.pop() {
            let v = match w {
                Work::Label(l) => {
                    h.str(&l);
                    continue;
                }
                Work::Value(v) => v,
            };
            if let Some(n) = to_num(&v) {
                num::hash_into(&mut h, &n);
                continue;
            }
            match &v {
                Value::Bool(b) => h.bool(*b),
                Value::Char(c) => h.char(*c),
                Value::Str(s) => h.str(s),
                Value::Unit => h.unit(),
                Value::Data(d) if self.is_vector(d.ctor) => {
                    let Some(xs) = self.vector_elems(&v) else {
                        return err(format!("hash: a malformed vector (`{}`)", d.ctor));
                    };
                    h.vector(xs.len());
                    work.extend(xs.into_iter().rev().map(Work::Value));
                }
                Value::Data(d) => {
                    h.data(&d.ctor.to_string(), d.fields.len());
                    work.extend(d.fields.iter().rev().cloned().map(Work::Value));
                }
                Value::Tuple(xs) => {
                    h.data(TUPLE, xs.len());
                    work.extend(xs.iter().rev().cloned().map(Work::Value));
                }
                Value::Array(xs) => {
                    h.array(xs.len());
                    work.extend(xs.iter().rev().cloned().map(Work::Value));
                }
                Value::Record(fields) => {
                    h.record(fields.len());
                    for (label, value) in fields.iter().rev() {
                        work.push(Work::Value(value.clone()));
                        work.push(Work::Label(label.clone()));
                    }
                }
                Value::Compact(c) => {
                    h.compact();
                    work.push(Work::Value(c.value.clone()));
                }
                Value::Ref(_) => return err(unhashable("a Ref")),
                Value::MutArray(_) => return err(unhashable("a mutable array")),
                Value::Obj(_) | Value::Cont(_) | Value::Resume(_) => {
                    return err(unhashable("a function"));
                }
                Value::Desc(_) => return err(unhashable("a descriptor")),
                Value::Int(_)
                | Value::Float(_)
                | Value::Word(..)
                | Value::Float32(_)
                | Value::BigInt(_) => unreachable!("a number is hashed above"),
            }
        }
        Ok(h.finish())
    }

    /// `prim show`: a value as text, the way every runtime renders it. A
    /// list prints as `[1; 2]` and a vector as `[1, 2]`, both as the sequence
    /// they are; a constructor without the type it is of, `Just(3)`.
    fn show(&self, v: &Value<'p>) -> String {
        let mut out = String::new();
        self.render(&mut out, v, 0);
        out
    }

    /// `v` written on the end of `out`, `depth` values down. Past a thousand
    /// it writes `…`, as Glade does, so that a value nested that deep is
    /// shown at all: lists and vectors are flattened, and do not count.
    fn render(&self, out: &mut String, v: &Value<'p>, depth: usize) {
        use std::fmt::Write;
        const MAX_DEPTH: usize = 1000;
        if depth > MAX_DEPTH {
            out.push('…');
            return;
        }
        let all = |out: &mut String, vs: &[Value<'p>], sep: &str| {
            for (i, v) in vs.iter().enumerate() {
                if i > 0 {
                    out.push_str(sep);
                }
                self.render(out, v, depth + 1);
            }
        };
        if let Some(n) = to_num(v) {
            out.push_str(&num::show(&n));
            return;
        }
        match v {
            Value::Bool(b) => out.push_str(if *b { "True" } else { "False" }),
            Value::Str(s) => {
                let _ = write!(out, "{:?}", &**s);
            }
            Value::Char(c) => {
                let _ = write!(out, "{c:?}");
            }
            Value::Unit => out.push_str("()"),
            Value::Desc(r) => {
                let _ = write!(out, "desc({r})");
            }
            Value::Tuple(xs) => {
                out.push('(');
                all(out, xs, ", ");
                out.push(')');
            }
            Value::Array(xs) => {
                out.push_str("#[");
                all(out, xs, ", ");
                out.push(']');
            }
            Value::MutArray(xs) => {
                out.push_str("mut #[");
                all(out, &xs.borrow(), ", ");
                out.push(']');
            }
            Value::Record(fields) => {
                out.push_str("{ ");
                for (i, (label, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{label} = ");
                    self.render(out, value, depth + 1);
                }
                out.push_str(" }");
            }
            Value::Data(d) => {
                let name = d.ctor.to_string();
                let bare = name.rsplit_once('.').map_or(name.as_str(), |(_, c)| c);
                let list = self.plays(d.ctor, Role::Nil) || self.plays(d.ctor, Role::Cons);
                if list || self.is_vector(d.ctor) {
                    let items = if list {
                        self.list_items(v)
                    } else {
                        self.vector_elems(v)
                    };
                    match items {
                        Some(xs) => {
                            out.push('[');
                            all(out, &xs, if list { "; " } else { ", " });
                            out.push(']');
                        }
                        None => {
                            let _ = write!(out, "{bare}(..)");
                        }
                    }
                } else if d.fields.is_empty() {
                    out.push_str(bare);
                } else {
                    let _ = write!(out, "{bare}(");
                    all(out, &d.fields, ", ");
                    out.push(')');
                }
            }
            // What is in it, which is what a person debugging one wants.
            Value::Ref(c) => {
                out.push_str("ref ");
                self.render(out, &c.borrow(), depth + 1);
            }
            Value::Compact(c) => {
                out.push_str("compact ");
                self.render(out, &c.value, depth + 1);
            }
            Value::Obj(_) => out.push_str("<closure>"),
            Value::Cont(_) | Value::Resume(_) => out.push_str("<continuation>"),
            Value::Int(_)
            | Value::Float(_)
            | Value::Word(..)
            | Value::Float32(_)
            | Value::BigInt(_) => unreachable!("a number is written above"),
        }
    }

    // --- the runtime's operations ------------------------------------------------------------

    /// The data playing `role`, with `fields`.
    fn role(&self, role: &str, fields: Vec<Value<'p>>) -> R<Value<'p>> {
        match self.roles.get(role) {
            Some(k) => Ok(Value::Data(Rc::new(Data { ctor: k, fields }))),
            None => err(format!(
                "the runtime would build a `{role}`, and the program declares no constructor for it"
            )),
        }
    }

    /// `Ok v`, as the program's `ok` role builds it.
    fn ok(&self, v: Value<'p>) -> R<Value<'p>> {
        self.role("ok", vec![v])
    }

    /// `Err why` for a failed operation on the world.
    fn io_error(&self, e: std::io::Error) -> R<Value<'p>> {
        self.role("err", vec![Value::Str(Rc::from(e.to_string()))])
    }

    fn io_unit(&self, r: std::io::Result<()>) -> R<Value<'p>> {
        match r {
            Ok(()) => self.ok(Value::Unit),
            Err(e) => self.io_error(e),
        }
    }

    /// The two values an operation takes: given as two, as a front end
    /// performs it, or as the tuple the runtime takes.
    fn pair(&self, native: &str, vals: &[Value<'p>]) -> R<[Value<'p>; 2]> {
        match vals {
            [a, b] => Ok([a.clone(), b.clone()]),
            [Value::Tuple(t)] if t.len() == 2 => Ok([t[0].clone(), t[1].clone()]),
            _ => err(format!(
                "`{native}` takes two values; it was given {}",
                vals.len()
            )),
        }
    }

    /// The next of a SplitMix64 sequence, seeded from the clock once.
    fn random(&mut self) -> u64 {
        if self.seed == 0 {
            self.seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64)
                | 1;
        }
        self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A sequence the runtime makes: a plain array, unless the program
    /// declares the vector roles, which this interpreter does not build yet.
    fn sequence(&self, items: Vec<Value<'p>>) -> R<Value<'p>> {
        if self.roles.contains_key("vector-empty") {
            return err("a vector the runtime builds is not in this interpreter yet");
        }
        Ok(Value::Array(Rc::new(items)))
    }

    fn native(
        &mut self,
        native: &'p str,
        op: &Symbol,
        vals: Vec<Value<'p>>,
        k: Rc<Cont<'p>>,
    ) -> R<State<'p>> {
        let text = |v: &Value| match v {
            Value::Str(s) => Ok(s.clone()),
            other => err(format!("`{native}` expects a str, got {}", other.kind())),
        };
        let one = |vals: &[Value<'p>]| match vals {
            [v] => Ok(v.clone()),
            _ => err(format!(
                "`{op}` is bound to `{native}`, which takes one value; it was given {}",
                vals.len()
            )),
        };
        let bytes = |b: Vec<u8>| {
            Value::Array(Rc::new(
                b.into_iter()
                    .map(|x| Value::Word(Width::U8, u64::from(x)))
                    .collect(),
            ))
        };
        let answer = match native {
            "Console.writeOutput" => {
                let s = text(&one(&vals)?)?;
                self.outcome.output.push_str(&s);
                Value::Unit
            }
            "Console.writeError" => {
                let s = text(&one(&vals)?)?;
                self.outcome.errors.push_str(&s);
                Value::Unit
            }
            "Console.readLine" => match self.input.pop_front() {
                Some(line) => self.role("some", vec![Value::Str(Rc::from(line))])?,
                None => self.role("none", vec![])?,
            },
            "Process.exit" => {
                match one(&vals)? {
                    Value::Int(n) => self.outcome.status = n,
                    other => {
                        return err(format!(
                            "`Process.exit` expects an i64, got {}",
                            other.kind()
                        ));
                    }
                }
                self.exited = true;
                return Ok(State::Done);
            }
            "Process.argv" => {
                let items = self
                    .opts
                    .argv
                    .iter()
                    .map(|a| Value::Str(Rc::from(a.as_str())))
                    .collect();
                self.sequence(items)?
            }
            "Fs.readToString" => {
                let path = text(&one(&vals)?)?;
                match std::fs::read_to_string(&*path) {
                    Ok(s) => self.ok(Value::Str(Rc::from(s)))?,
                    Err(e) => self.io_error(e)?,
                }
            }
            "Fs.readBytes" => {
                let path = text(&one(&vals)?)?;
                match std::fs::read(&*path) {
                    Ok(b) => self.ok(bytes(b))?,
                    Err(e) => self.io_error(e)?,
                }
            }
            "Fs.writeBytes" => {
                let [path, contents] = self.pair(native, &vals)?;
                let contents = bytes_of(native, &contents)?;
                let r = std::fs::write(&*text(&path)?, contents);
                self.io_unit(r)?
            }
            "Fs.writeString" | "Fs.appendString" => {
                let [path, contents] = self.pair(native, &vals)?;
                let (path, contents) = (text(&path)?, text(&contents)?);
                let r = if native == "Fs.writeString" {
                    std::fs::write(&*path, contents.as_bytes())
                } else {
                    use std::io::Write;
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&*path)
                        .and_then(|mut f| f.write_all(contents.as_bytes()))
                };
                self.io_unit(r)?
            }
            "Fs.removeFile" | "Fs.createDir" | "Fs.createDirAll" | "Fs.removeDir"
            | "Fs.removeDirAll" => {
                let path = text(&one(&vals)?)?;
                let r = match native {
                    "Fs.removeFile" => std::fs::remove_file(&*path),
                    "Fs.createDir" => std::fs::create_dir(&*path),
                    "Fs.createDirAll" => std::fs::create_dir_all(&*path),
                    "Fs.removeDir" => std::fs::remove_dir(&*path),
                    _ => std::fs::remove_dir_all(&*path),
                };
                self.io_unit(r)?
            }
            "Fs.rename" => {
                let [from, to] = self.pair(native, &vals)?;
                let r = std::fs::rename(&*text(&from)?, &*text(&to)?);
                self.io_unit(r)?
            }
            "Fs.copy" => {
                let [from, to] = self.pair(native, &vals)?;
                match std::fs::copy(&*text(&from)?, &*text(&to)?) {
                    Ok(n) => self.ok(Value::Int(n as i64))?,
                    Err(e) => self.io_error(e)?,
                }
            }
            "Fs.readDir" => {
                let path = text(&one(&vals)?)?;
                match std::fs::read_dir(&*path) {
                    Ok(entries) => {
                        let mut names = Vec::new();
                        let mut failed = None;
                        for e in entries {
                            match e {
                                Ok(e) => names.push(Value::Str(Rc::from(
                                    e.file_name().to_string_lossy().as_ref(),
                                ))),
                                Err(e) => {
                                    failed = Some(e);
                                    break;
                                }
                            }
                        }
                        match failed {
                            Some(e) => self.io_error(e)?,
                            None => {
                                let seq = self.sequence(names)?;
                                self.ok(seq)?
                            }
                        }
                    }
                    Err(e) => self.io_error(e)?,
                }
            }
            "Fs.exists" | "Fs.isFile" | "Fs.isDir" => {
                let path = text(&one(&vals)?)?;
                let p = std::path::Path::new(&*path);
                Value::Bool(match native {
                    "Fs.exists" => p.exists(),
                    "Fs.isFile" => p.is_file(),
                    _ => p.is_dir(),
                })
            }
            "Process.currentPid" => Value::Int(i64::from(std::process::id())),
            "Process.currentExe" => Value::Str(Rc::from(cut_rt::args::current_exe())),
            // How much of the program has been reached that had not been:
            // nothing, as this interpreter counts no coverage, so a fuzzer
            // steered by it runs as one that is not.
            "Process.covered" => Value::Int(0),
            "Process.currentDir" => Value::Str(Rc::from(cut_rt::args::current_dir())),
            "Process.getEnv" => {
                let name = text(&one(&vals)?)?;
                match std::env::var(&*name) {
                    Ok(v) => self.role("some", vec![Value::Str(Rc::from(v))])?,
                    Err(_) => self.role("none", vec![])?,
                }
            }
            "Process.setEnv" => {
                let [name, value] = self.pair(native, &vals)?;
                let (name, value) = (text(&name)?, text(&value)?);
                // Safety: the interpreter runs one program on one thread.
                unsafe { std::env::set_var(&*name, &*value) };
                Value::Unit
            }
            "Process.removeEnv" => {
                let name = text(&one(&vals)?)?;
                // Safety: as above.
                unsafe { std::env::remove_var(&*name) };
                Value::Unit
            }
            "Process.isTerminal" => {
                use std::io::IsTerminal;
                Value::Bool(match one(&vals)? {
                    Value::Int(0) => std::io::stdin().is_terminal(),
                    Value::Int(1) => std::io::stdout().is_terminal(),
                    Value::Int(2) => std::io::stderr().is_terminal(),
                    _ => false,
                })
            }
            "Random.nextInt" | "Random.nextSeed" => Value::Int(self.random() as i64),
            "Random.nextFloat" => Value::Float((self.random() >> 11) as f64 / (1u64 << 53) as f64),
            "Random.intBetween" => {
                let [lo, hi] = self.pair(native, &vals)?;
                match (lo, hi) {
                    (Value::Int(lo), Value::Int(hi)) if hi <= lo => Value::Int(lo),
                    (Value::Int(lo), Value::Int(hi)) => {
                        let span = hi.wrapping_sub(lo) as u64;
                        Value::Int(lo.wrapping_add((self.random() % span) as i64))
                    }
                    _ => return err("`Random.intBetween` expects two i64s"),
                }
            }
            // The operating system's secure generator, as every runtime
            // answers it: `cut_rt::entropy`. Nothing of `random`'s.
            "Entropy.secureBytes" => match one(&vals)? {
                Value::Int(n) => match cut_rt::entropy::bytes(n) {
                    Ok(b) => bytes(b),
                    Err(why) => return err(why),
                },
                other => {
                    return err(format!(
                        "`Entropy.secureBytes` expects an i64, got {}",
                        other.kind()
                    ));
                }
            },
            "Time.now" => Value::Int(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64),
            ),
            "Time.monotonic" => Value::Int(self.started.elapsed().as_nanos() as i64),
            "Time.sleep" => {
                match one(&vals)? {
                    Value::Int(ms) if ms > 0 => {
                        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
                    }
                    Value::Int(_) => {}
                    other => {
                        return err(format!("`Time.sleep` expects an i64, got {}", other.kind()));
                    }
                }
                Value::Unit
            }
            // `Std.Log`'s line, where no handler took it: on standard
            // error, with when and at what level, if `IDYLL_LOG` lets it
            // through -- `cut_rt::log`, as every runtime writes it.
            "Log.logAt" => {
                let [level, message] = self.pair(native, &vals)?;
                let Value::Int(level) = level else {
                    return err(format!(
                        "`Log.logAt` expects an i64 level, got {}",
                        level.kind()
                    ));
                };
                if level >= cut_rt::log::threshold() {
                    let line = cut_rt::log::format_line(
                        std::time::SystemTime::now(),
                        level,
                        &text(&message)?,
                    );
                    self.outcome.errors.push_str(&line);
                }
                Value::Unit
            }
            "Test.fail" => {
                let s = text(&one(&vals)?)?;
                return err(s.to_string());
            }
            other => {
                return err(format!(
                    "`{other}` is not a runtime operation this interpreter performs"
                ));
            }
        };
        Ok(State::Give(answer, k))
    }
}

/// A statement to run, with nothing of it known yet.
fn exec<'p>(at: Focused<'p>, env: Env<'p>, handlers: Handlers<'p>) -> State<'p> {
    State::Exec(Exec {
        at,
        env,
        handlers,
        filled: Rc::default(),
    })
}

// --- numbers and bytes, as the primitives take them ------------------------------------

/// A number as `cut_rt::num` takes one, if `v` is one.
fn to_num(v: &Value) -> Option<Num> {
    Some(match v {
        Value::Int(x) => Num::Int(*x),
        Value::Word(w, b) => Num::Word(*w, *b),
        Value::BigInt(x) => Num::Big((**x).clone()),
        Value::Float(x) => Num::Float(*x),
        Value::Float32(x) => Num::Float32(*x),
        _ => return None,
    })
}

fn from_num<'p>(n: Num) -> Value<'p> {
    match n {
        Num::Int(x) => Value::Int(x),
        Num::Word(w, b) => Value::Word(w, b),
        Num::Big(x) => Value::BigInt(Rc::new(x)),
        Num::Float(x) => Value::Float(x),
        Num::Float32(x) => Value::Float32(x),
    }
}

/// The operation an arithmetic primitive is.
fn arith(p: Prim) -> Arith {
    match p {
        Prim::Add | Prim::AddF => Arith::Add,
        Prim::Sub | Prim::SubF => Arith::Sub,
        Prim::Mul | Prim::MulF => Arith::Mul,
        Prim::Div | Prim::DivF => Arith::Div,
        Prim::Mod => Arith::Mod,
        _ => Arith::Pow,
    }
}

/// The comparison an ordering primitive is.
fn cmp(p: Prim) -> Cmp {
    match p {
        Prim::Lt | Prim::LtF => Cmp::Lt,
        Prim::Gt | Prim::GtF => Cmp::Gt,
        Prim::Le | Prim::LeF => Cmp::Le,
        _ => Cmp::Ge,
    }
}

/// The operation a bitwise primitive is.
fn bits(p: Prim) -> Bits {
    match p {
        Prim::Shl => Bits::Shl,
        Prim::Shr => Bits::Shr,
        Prim::Ushr => Bits::Ushr,
        Prim::BitAnd => Bits::And,
        Prim::BitOr => Bits::Or,
        _ => Bits::Xor,
    }
}

/// The bytes an array of `u8`s holds, for `what`. An `i64` from 0 to 255
/// is a byte too: a literal in code generic over its integer type, which
/// `cut_rt::num` lets take the type of what it meets.
fn bytes_of(what: &str, v: &Value) -> R<Vec<u8>> {
    let Value::Array(a) = v else {
        return err(format!("`{what}` expects an array, got {}", v.kind()));
    };
    let mut out = Vec::with_capacity(a.len());
    for x in a.iter() {
        match x {
            Value::Word(Width::U8, b) => out.push(*b as u8),
            Value::Int(n) if (0..=255).contains(n) => out.push(*n as u8),
            other => return err(format!("`{what}`: not a byte: {}", other.kind())),
        }
    }
    Ok(out)
}

/// Put `v` in `region`: check that it can go in, and count the slots
/// Glade's heap would give it -- each part once, and nothing the region
/// holds already, as Glade shares what is in a region rather than copying
/// it again. A refusal leaves the region as it was. See `cut_rt::compact`.
fn compact_into<'p>(region: &RefCell<Region<'p>>, v: &Value<'p>) -> R<()> {
    use cut_rt::compact::{object_slots, uncompactable};
    let mut r = region.borrow_mut();
    let mut new: HashSet<*const ()> = HashSet::new();
    let mut slots = 0;
    let mut work = vec![v.clone()];
    while let Some(v) = work.pop() {
        // A part is counted, and what it holds looked at, the first time only.
        let mut first = |p: *const ()| !r.seen.contains(&p) && new.insert(p);
        match &v {
            Value::Data(d) => {
                if first(Rc::as_ptr(d) as *const ()) {
                    slots += object_slots(false, d.fields.len());
                    work.extend(d.fields.iter().cloned());
                }
            }
            Value::Tuple(xs) => {
                if first(Rc::as_ptr(xs) as *const ()) {
                    slots += object_slots(false, xs.len());
                    work.extend(xs.iter().cloned());
                }
            }
            Value::Array(xs) => {
                if first(Rc::as_ptr(xs) as *const ()) {
                    slots += object_slots(true, xs.len());
                    work.extend(xs.iter().cloned());
                }
            }
            Value::Record(fields) => {
                if first(Rc::as_ptr(fields) as *const ()) {
                    slots += object_slots(false, 2 * fields.len());
                    work.extend(fields.iter().map(|(_, v)| v.clone()));
                }
            }
            Value::BigInt(b) => {
                if first(Rc::as_ptr(b) as *const ()) {
                    slots += object_slots(true, b.iter_u32_digits().count());
                }
            }
            Value::Compact(c) => {
                if first(Rc::as_ptr(c) as *const ()) {
                    slots += object_slots(false, 1);
                    work.push(c.value.clone());
                }
            }
            Value::Ref(_) => return err(uncompactable("a Ref")),
            Value::MutArray(_) => return err(uncompactable("a mutable array")),
            Value::Obj(_) | Value::Cont(_) | Value::Resume(_) => {
                return err(uncompactable("a function"));
            }
            Value::Int(_)
            | Value::Float(_)
            | Value::Word(..)
            | Value::Float32(_)
            | Value::Bool(_)
            | Value::Char(_)
            | Value::Unit
            | Value::Str(_)
            | Value::Desc(_) => {}
        }
    }
    r.seen.extend(new);
    r.slots += slots;
    r.roots.push(v.clone());
    Ok(())
}

/// What a descriptor says of a value: how it is held. A string is an object
/// on the heap, held as every other pointer is, and what is boxed as `any`
/// is too, so `desc(str)`, `desc(ptr)` and `desc(any)` are one descriptor at
/// run time (`cut_rt::desc::REF`), and equal here. A front end that tests a
/// descriptor against `desc(ptr)`, to know whether a value it holds as `any`
/// is boxed, relies on it.
fn held_alike(r: &Rep) -> &Rep {
    match r {
        Rep::Str | Rep::Any => &Rep::Ptr,
        r => r,
    }
}
