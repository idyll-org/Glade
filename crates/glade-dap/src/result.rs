//! How the value a definition answers is represented, which Cut does not
//! say of a definition -- its continuation is a `ptr` -- but does say of
//! each call that takes the value: `f(x; μ̃ y: i64. ..)`. A debugger that
//! calls a function itself has to know, to show what it came to.

use cut::{Consumer, Producer, Program, Rep, Statement, Symbol};
use cut_rt::desc::{self, Desc};

/// The representation of what `f` answers, as the first call of it that
/// binds its value says.
pub fn of(program: &Program, f: &Symbol) -> Option<Rep> {
    let mut found = None;
    let mut look = |s: &Statement| statement(s, f, &mut found);
    for d in &program.defs {
        look(&d.body);
    }
    for v in &program.vals {
        look(&v.body);
    }
    found
}

/// What the representation is called where a launch names it: as Cut
/// writes it, `i64`, `str`, `ptr`.
pub fn named(rep: &str) -> Option<Rep> {
    Some(match rep.trim() {
        "i64" => Rep::I64,
        "f64" => Rep::F64,
        "f32" => Rep::F32,
        "i8" => Rep::I8,
        "i16" => Rep::I16,
        "i32" => Rep::I32,
        "u8" => Rep::U8,
        "u16" => Rep::U16,
        "u32" => Rep::U32,
        "u64" => Rep::U64,
        "bool" => Rep::Bool,
        "char" => Rep::Char,
        "unit" => Rep::Unit,
        "sym" => Rep::Sym,
        "str" => Rep::Str,
        "ptr" => Rep::Ptr,
        "desc" => Rep::Desc,
        _ => return None,
    })
}

/// The representation AxCut gives a value of `rep`, where it is one known
/// when compiled.
pub fn lowered(rep: &Rep) -> Option<axcut::Rep> {
    use cut_rt::num::Width;
    let bits = |d: Desc| axcut::Rep::Bits(d);
    Some(match rep {
        Rep::I64 | Rep::Desc => axcut::Rep::Int,
        Rep::F64 => axcut::Rep::Float,
        Rep::F32 => bits(desc::FLOAT32),
        Rep::I8 => bits(desc::word(Width::I8)),
        Rep::I16 => bits(desc::word(Width::I16)),
        Rep::I32 => bits(desc::word(Width::I32)),
        Rep::U8 => bits(desc::word(Width::U8)),
        Rep::U16 => bits(desc::word(Width::U16)),
        Rep::U32 => bits(desc::word(Width::U32)),
        Rep::U64 => bits(desc::word(Width::U64)),
        Rep::Bool => bits(desc::BOOL),
        Rep::Char => bits(desc::CHAR),
        Rep::Unit => bits(desc::UNIT),
        Rep::Str | Rep::Ptr => axcut::Rep::Ref,
        Rep::Sym => axcut::Rep::Str,
        Rep::Var(_) | Rep::Any => return None,
    })
}

fn statement(s: &Statement, f: &Symbol, found: &mut Option<Rep>) {
    if found.is_some() {
        return;
    }
    match s {
        Statement::Cut(p, c) => {
            producer(p, f, found);
            consumer(c, f, found);
        }
        Statement::Call(g, args, conts) => {
            if g == f
                && let Some(Consumer::MuTilde(b, _)) = conts.first()
                && lowered(&b.rep).is_some()
            {
                *found = Some(b.rep.clone());
                return;
            }
            args.iter().for_each(|p| producer(p, f, found));
            conts.iter().for_each(|c| consumer(c, f, found));
        }
        Statement::Prim(_, args, conts) => {
            args.iter().for_each(|p| producer(p, f, found));
            conts.iter().for_each(|c| consumer(c, f, found));
        }
        Statement::Let(_, p, rest) => {
            producer(p, f, found);
            statement(rest, f, found);
        }
        Statement::Handle(h) => {
            for c in &h.clauses {
                statement(&c.body, f, found);
            }
            statement(&h.ret.2, f, found);
            statement(&h.body, f, found);
            consumer(&h.cont, f, found);
        }
        Statement::Perform(_, args, c) => {
            args.iter().for_each(|p| producer(p, f, found));
            consumer(c, f, found);
        }
        Statement::Error(_) => {}
        Statement::At(_, inner) => statement(inner, f, found),
    }
}

fn producer(p: &Producer, f: &Symbol, found: &mut Option<Rep>) {
    match p {
        Producer::Con(_, xs) | Producer::Tuple(xs) | Producer::Array(xs) => {
            xs.iter().for_each(|x| producer(x, f, found))
        }
        Producer::Record(fields) => fields.iter().for_each(|(_, x)| producer(x, f, found)),
        Producer::Mu(_, s) => statement(s, f, found),
        Producer::Cocase(methods) => methods.iter().for_each(|m| statement(&m.body, f, found)),
        _ => {}
    }
}

fn consumer(c: &Consumer, f: &Symbol, found: &mut Option<Rep>) {
    match c {
        Consumer::MuTilde(_, s) => statement(s, f, found),
        Consumer::Case(arms) => arms.iter().for_each(|a| statement(&a.body, f, found)),
        Consumer::Method(_, args, conts) => {
            args.iter().for_each(|p| producer(p, f, found));
            conts.iter().for_each(|c| consumer(c, f, found));
        }
        Consumer::Var(_) | Consumer::Halt => {}
    }
}
