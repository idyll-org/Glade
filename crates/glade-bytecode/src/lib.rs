//! Glade's bytecode.
//!
//! This is the contract between the compiler and `glade`, and it is
//! deliberately dull: **straight-line instructions over a flat register file**.
//! Everything interesting — the sequent-calculus IR, the environment shapes, the
//! decision about which value lives in which register — happens in
//! `glade_codegen` and is gone by the time an image reaches the runtime. The VM
//! sees registers and jumps.
//!
//! # Fixed width, 8 bytes each
//!
//! ```text
//!   0        1        2        3        4                       7
//! ┌────────┬────────┬────────┬────────┬────────────────────────────┐
//! │ opcode │   a    │   b    │   c    │            imm             │
//! └────────┴────────┴────────┴────────┴────────────────────────────┘
//!    u8       u8       u8       u8                u32
//! ```
//!
//! Three register operands and a 32-bit immediate; `b` and `c` together also
//! read as one 16-bit field ([`Instr::bc`]) where an opcode needs a wide operand
//! *and* a jump target. Registers are `u8`, so a program has at most 256 of them
//! live at once and the compiler says so if it needs more.
//!
//! Fixed width buys two things. A program counter is an **index**, so a jump
//! target is an instruction number and a disassembler never has to decode from
//! the start to find boundaries. And stepping *backwards* is well defined, which
//! variable-width encodings make awkward — see `glade::journal`.
//!
//! # There is no `call`
//!
//! The strangest thing about this instruction set, and the one that comes
//! straight from the IR above it: there is no `call`, no `ret`, and no frame
//! pointer. A closure, a continuation and a handler are all the same kind of
//! object, and entering one ([`Op::Invoke`]) rebuilds the register file and
//! jumps. Returning from a function *is* invoking the continuation it was given.
//!
//! The continuation of a call that is not a tail call is made by [`Op::Frame`]:
//! laid out as a closure, but written to the thread's frame stack -- linked
//! chunks the heap owns -- and popped when the function returns through it.
//! So the machine's whole state is a program counter, one flat register file
//! and a heap, and recursion grows the frame stack rather than the machine's.

pub mod image;

use cut_intern::InternedString;
use cut_rt::Prim;
use std::fmt;

/// A register. There is one flat file, not a frame — see the module docs.
pub type Reg = u8;

/// An index into [`Program::code`]. Also what a jump target is.
pub type Pc = u32;

/// Which constructor of a data type, or which method of a heap object.
pub type Tag = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Op {
    /// Does nothing. Kept so a patched-out instruction need not move anything.
    Nop = 0,

    // --- moving values ---------------------------------------------------
    /// `r[a] = r[b]`
    Move,
    /// `r[a] = consts[imm]`
    Const,

    // --- control ---------------------------------------------------------
    /// `pc = imm`. `a` is how many registers are live at the target, which is
    /// what the collector uses as its root set — see [`Op::Invoke`].
    Jump,
    /// `if r[a] is false then pc = imm`
    JumpUnless,
    /// `if r[a] is not data whose tag is bc then pc = imm`
    ///
    /// The tag is 16 bits so that the jump target can keep the full immediate.
    JumpUnlessTag,
    /// Stop, with `r[a]` as the result.
    Halt,
    /// Fail with `messages[imm]`.
    Error,

    // --- data ------------------------------------------------------------
    /// `r[a] = data(tag = imm, fields = r[b .. b+c])`
    ///
    /// Or, where [`Program::sources_at`] lists them, from the `c` registers
    /// listed -- see [`Program::sources`]. The same for [`Op::Closure`] and
    /// [`Op::Frame`].
    MakeData,
    /// `r[a] = array(r[b .. b+c])`
    MakeArray,
    /// `r[a] = record(shapes[imm] zipped with r[b .. b+c])`
    MakeRecord,
    /// `r[a] = field imm of r[b]` — data, or an array element.
    Field,
    /// `r[a] = r[b].labels[imm]`
    Select,
    /// `r[a] = { r[b] with labels[imm] = r[c] }`
    Extend,

    // --- codata ----------------------------------------------------------
    /// `r[a] = closure(methods[imm], capturing r[b .. b+c])`
    ///
    /// One heap shape for closures, continuations and handlers, because the IR
    /// makes no distinction between them.
    Closure,
    /// Enter method `b` of the object in `r[a]`, with `imm` arguments starting
    /// at `r[c]`.
    ///
    /// The register file is rebuilt as the object's captures followed by those
    /// arguments, and the pc becomes the method's entry. That is the whole
    /// calling convention: no frame is pushed and nothing is saved, because the
    /// only way back is a continuation the caller already passed along.
    ///
    /// Invoking the machine's initial continuation halts it.
    Invoke,

    // --- primitives ------------------------------------------------------
    /// `r[a] = prims[imm](r[b .. b+c])` — for arity 3, where a window is
    /// cheaper than more operand fields.
    Prim,
    /// `r[a] = prims[imm](r[b])`
    Prim1,
    /// `r[a] = prims[imm](r[b], r[c])`
    ///
    /// Three-address, the way Lua spells `ADD A B C`. Without it every binary operation
    /// carried two `move`s to gather its arguments into a window — three
    /// instructions and two register writes to add two numbers.
    Prim2,
    /// `r[a] = prims[c](r[b], consts[imm])`
    ///
    /// A binary primitive whose right operand is a literal — `n - 1`. The
    /// constant is not loaded into a register first, so it costs no instruction,
    /// no register, and nothing at the next jump.
    ///
    /// `c` names the primitive here rather than `imm`, which the constant needs.
    /// Every opcode below follows that: `c` is the primitive.
    PrimK,
    /// `if not prims[c](r[a], r[b]) then pc = imm`
    ///
    /// A comparison and the branch that tests it, in one instruction. The
    /// boolean is never written anywhere the program can see.
    JumpUnlessPrim,
    /// `if not prims[c](r[a], consts[b]) then pc = imm`
    ///
    /// The same against a literal — `if n == 0`, and every `match` on a literal
    /// pattern. `b` is a constant index rather than a register, which caps it at
    /// 256: the compiler emits [`Op::PrimK`] and [`Op::JumpUnless`] instead when
    /// the constant it wants lives higher than that.
    JumpUnlessPrimK,

    // --- effects ---------------------------------------------------------
    /// `r[a] <- ops[imm](r[b])` -- an effect operation no handler in the
    /// program answers, which the runtime does: `Console`, `Fs`, `Test.fail`.
    ///
    /// The only effect instruction. Handlers are gone before code is
    /// generated -- the compiler passes them as evidence -- so everything else a
    /// `handle` or a `perform` does is ordinary objects and jumps.
    Native,

    // --- typed: words the compiler knows the representation of -----------
    //
    // A primitive whose operands the compiler knows are both `Int`, or both
    // `Float`, is one of these rather than a `prim`: the machine does the
    // arithmetic on the words, with nothing to look up and nothing to decode.
    // They are the instructions a native back end translates one for one.
    //
    // `Int` wraps; dividing it by zero fails, as `/` and `%` on two `Int`s do.
    // `Float` is IEEE.
    /// `r[a] = r[b] + r[c]`, as `Int`s.
    AddI,
    /// `r[a] = r[b] - r[c]`
    SubI,
    /// `r[a] = r[b] * r[c]`
    MulI,
    /// `r[a] = r[b] / r[c]`, failing on zero.
    DivI,
    /// `r[a] = r[b] % r[c]`, failing on zero.
    ModI,
    /// `r[a] = r[b] + imm`, `imm` a signed 32-bit `Int`.
    AddIK,
    /// `r[a] = r[b] - imm`
    SubIK,
    /// `r[a] = r[b] * imm`
    MulIK,
    /// `r[a] = r[b] + r[c]`, as `Float`s.
    AddF,
    /// `r[a] = r[b] - r[c]`
    SubF,
    /// `r[a] = r[b] * r[c]`
    MulF,
    /// `r[a] = r[b] / r[c]`
    DivF,
    /// `r[a] = cond[imm](r[b], r[c])`, a `Bool`. Equality compares the words,
    /// which is what it is for every immediate but a float; order compares
    /// them as `Int`s. See [`Cond`].
    CmpI,
    /// `r[a] = cond[c](r[b], imm)`, `imm` a signed 32-bit word.
    CmpIK,
    /// `r[a] = cond[imm](r[b], r[c])`, as `Float`s.
    CmpF,
    /// `if not cond[c](r[a], r[b]) then pc = imm` -- [`Op::CmpI`] and the
    /// branch on it, with no `Bool` anywhere.
    BrI,
    /// `if not cond[c](r[a], b) then pc = imm`, `b` a signed byte: `n == 0`.
    BrIK,
    /// `if not cond[c](r[a], r[b]) then pc = imm`, as `Float`s.
    BrF,
    // The bitwise three, on the same footing as the arithmetic above. They are
    // here because `core::simplify` turns a multiply or a divide by a power of
    // two into one -- which is only cheaper if the machine has the instruction,
    // and until it did, strength reduction made `matmul` 45% *slower* by
    // dropping its index arithmetic out of the native path and into the
    // interpreter.
    //
    // The shift count is taken modulo 64, which is what `i64::wrapping_shl`
    // does and what the hardware does, so all three engines agree.
    /// `r[a] = r[b] << r[c]`, as `Int`s.
    ShlI,
    /// `r[a] = r[b] >> r[c]`, arithmetic: the sign is carried in.
    ShrI,
    /// `r[a] = r[b] & r[c]`
    AndI,
    /// `r[a] = r[b] << imm`
    ShlIK,
    /// `r[a] = r[b] >> imm`, arithmetic.
    ShrIK,
    /// `r[a] = r[b] & imm`, `imm` a signed 32-bit word.
    AndIK,
    /// `r[a] = r[b] >>> r[c]`, logical: zeros come in. Count modulo 64.
    UshrI,
    /// `r[a] = r[b] >>> imm`
    UshrIK,
    /// `r[a] = ` the number of set bits in `r[b]`, as an `Int`.
    PopI,
    /// `r[a] = r[b]` as a `Float`: the `Int` converted, rounding to nearest.
    ItoF,
    /// `r[a] = ` a frame: the object [`Op::Closure`] would make from
    /// `r[b..b+c]` and method table `imm`, pushed on the thread's frame stack
    /// instead of allocated in the heap. Invoking it pops it and everything
    /// above it: it is a function's continuation, and a function returns once.
    Frame,
    /// `r[a] = data(tag = imm, fields = b * 256 + c of them, each ())`: a
    /// constructor too wide for [`Op::MakeData`], whose field count is a byte
    /// and whose fields would all have to be in registers at once. It is made
    /// with a placeholder in every field, and `setField` fills them a piece at
    /// a time -- see `glade_codegen`, "Spilling".
    Blank,
}

/// The comparison a typed compare or branch makes, as its operand byte or
/// immediate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Cond {
    Eq = 0,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cond {
    pub const ALL: [Cond; 6] = [Cond::Eq, Cond::Ne, Cond::Lt, Cond::Le, Cond::Gt, Cond::Ge];

    pub fn from_byte(b: u32) -> Option<Cond> {
        Cond::ALL.get(b as usize).copied()
    }

    /// Does it hold of two words? Equal as words; ordered as `Int`s.
    #[inline(always)]
    pub fn words(self, x: u64, y: u64) -> bool {
        match self {
            Cond::Eq => x == y,
            Cond::Ne => x != y,
            Cond::Lt => (x as i64) < (y as i64),
            Cond::Le => (x as i64) <= (y as i64),
            Cond::Gt => (x as i64) > (y as i64),
            Cond::Ge => (x as i64) >= (y as i64),
        }
    }

    /// Does it hold of two `Float`s, IEEE's way?
    #[inline(always)]
    pub fn floats(self, x: f64, y: f64) -> bool {
        match self {
            Cond::Eq => x == y,
            Cond::Ne => x != y,
            Cond::Lt => x < y,
            Cond::Le => x <= y,
            Cond::Gt => x > y,
            Cond::Ge => x >= y,
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Cond::Eq => "==",
            Cond::Ne => "!=",
            Cond::Lt => "<",
            Cond::Le => "<=",
            Cond::Gt => ">",
            Cond::Ge => ">=",
        }
    }
}

impl Op {
    /// Every opcode, in numeric order — used to decode, and to check the table
    /// is dense.
    pub const ALL: &'static [Op] = &[
        Op::Nop,
        Op::Move,
        Op::Const,
        Op::Jump,
        Op::JumpUnless,
        Op::JumpUnlessTag,
        Op::Halt,
        Op::Error,
        Op::MakeData,
        Op::MakeArray,
        Op::MakeRecord,
        Op::Field,
        Op::Select,
        Op::Extend,
        Op::Closure,
        Op::Invoke,
        Op::Prim,
        Op::Prim1,
        Op::Prim2,
        Op::PrimK,
        Op::JumpUnlessPrim,
        Op::JumpUnlessPrimK,
        Op::Native,
        Op::AddI,
        Op::SubI,
        Op::MulI,
        Op::DivI,
        Op::ModI,
        Op::AddIK,
        Op::SubIK,
        Op::MulIK,
        Op::AddF,
        Op::SubF,
        Op::MulF,
        Op::DivF,
        Op::CmpI,
        Op::CmpIK,
        Op::CmpF,
        Op::BrI,
        Op::BrIK,
        Op::BrF,
        Op::ShlI,
        Op::ShrI,
        Op::AndI,
        Op::ShlIK,
        Op::ShrIK,
        Op::AndIK,
        Op::UshrI,
        Op::UshrIK,
        Op::PopI,
        Op::ItoF,
        Op::Frame,
        Op::Blank,
    ];

    pub fn from_byte(b: u8) -> Option<Op> {
        Op::ALL.get(b as usize).copied()
    }
}

/// One instruction, decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instr {
    pub op: Op,
    pub a: Reg,
    pub b: Reg,
    pub c: Reg,
    pub imm: u32,
}

impl Instr {
    pub fn new(op: Op, a: Reg, b: Reg, c: Reg, imm: u32) -> Instr {
        Instr { op, a, b, c, imm }
    }

    /// An instruction with only a destination register.
    pub fn a(op: Op, a: Reg) -> Instr {
        Instr::new(op, a, 0, 0, 0)
    }

    /// A destination and an immediate.
    pub fn ai(op: Op, a: Reg, imm: u32) -> Instr {
        Instr::new(op, a, 0, 0, imm)
    }

    /// Only an immediate — a jump.
    pub fn i(op: Op, imm: u32) -> Instr {
        Instr::new(op, 0, 0, 0, imm)
    }

    /// `b` and `c` read as one 16-bit operand.
    pub fn bc(self) -> u16 {
        u16::from_le_bytes([self.b, self.c])
    }

    /// Build one whose `b`/`c` carry a 16-bit operand.
    pub fn wide(op: Op, a: Reg, bc: u16, imm: u32) -> Instr {
        let [b, c] = bc.to_le_bytes();
        Instr { op, a, b, c, imm }
    }

    pub fn encode(self) -> [u8; 8] {
        let [i0, i1, i2, i3] = self.imm.to_le_bytes();
        [self.op as u8, self.a, self.b, self.c, i0, i1, i2, i3]
    }

    /// `None` if the first byte is not a known opcode — which can only happen
    /// for bytes this crate did not write.
    pub fn decode(bytes: [u8; 8]) -> Option<Instr> {
        Some(Instr {
            op: Op::from_byte(bytes[0])?,
            a: bytes[1],
            b: bytes[2],
            c: bytes[3],
            imm: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        })
    }
}

/// A literal the program can load.
///
/// Not `core::Lit`: that is a compiler type and this is an image format, and the
/// difference will matter the first time one of them wants to change.
#[derive(Debug, Clone, PartialEq)]
pub enum Const {
    Unit,
    Bool(bool),
    Int(i64),
    /// An integer literal whose inferred type is `BigInt`, widened at load.
    BigInt(i64),
    Float(f64),
    /// A sized integer literal: its width and wrapped bits.
    Word(cut_rt::num::Width, u64),
    Float32(f32),
    /// An interned name, loaded as its key: an effect operation's -- see
    /// `cut_rt::Lit::Sym`.
    Str(InternedString),
    Char(char),
    /// A string literal, loaded as a string on the heap.
    Text(InternedString),
}

/// A loadable image: the code, and every table an instruction's immediate
/// indexes into.
#[derive(Debug, Clone, Default)]
pub struct Program {
    pub code: Vec<Instr>,
    pub consts: Vec<Const>,
    /// Method entry points, one list per [`Op::Closure`] shape.
    pub methods: Vec<Vec<Pc>>,
    /// Per method table, how many captures the objects made with it hold; and
    /// per method, how many registers its block takes, the captures included
    /// -- so a native method entry can load its captures and shift its
    /// arguments past them without being told at the call. A table is
    /// entered by [`Op::Closure`] and [`Op::Frame`] with the same count.
    pub method_captures: Vec<u8>,
    pub method_params: Vec<Vec<u8>>,
    /// Field names for [`Op::MakeRecord`], in argument order.
    pub shapes: Vec<Vec<InternedString>>,
    /// Field names for [`Op::Select`] and [`Op::Extend`].
    pub labels: Vec<InternedString>,
    /// Which primitive an [`Op::Prim`] runs.
    pub prims: Vec<Prim>,
    /// `(effect, operation)` for [`Op::Native`].
    pub ops: Vec<(InternedString, InternedString)>,
    /// Constructor name per tag. Only for printing and for the structural
    /// equality a `Vector` needs — the machine itself compares tags.
    pub ctors: Vec<InternedString>,
    /// The constructor playing each runtime role, in role order: what the
    /// runtime builds and recognizes by role rather than by a name one
    /// language uses (`cut_rt::roles`).
    pub roles: Vec<(cut_rt::roles::Role, InternedString)>,
    /// Named-field order per constructor name, for `.field` on a `record`
    /// value -- which is constructor data, not an anonymous record.
    pub ctor_fields: std::collections::HashMap<InternedString, Vec<InternedString>>,
    /// What an [`Op::Error`] says.
    pub messages: Vec<String>,
    /// Entry point per top-level definition, in the compiler's label order. A
    /// test runner uses these to start somewhere other than `main`.
    pub entries: Vec<Pc>,
    pub entry: Option<Pc>,
    /// The most registers any block needs. Checked against 256 when built.
    pub regs: u16,
    /// What a debugger needs to talk about this code in the program's own
    /// terms. Only built when asked for -- see [`DebugInfo`].
    pub debug: Option<Box<DebugInfo>>,
    /// The register maps a collection reads -- see [`GcMap`] -- each stored
    /// once.
    pub gc_maps: Vec<GcMap>,
    /// Per instruction: which of [`Program::gc_maps`] holds while it runs, or
    /// [`NO_MAP`] for an instruction that cannot collect.
    pub gc_at: Vec<u32>,
    /// Per instruction that reads values it has to know the representation of
    /// -- a primitive's operands, an object's fields -- where its operands'
    /// descriptors start in [`Program::operands`]; [`NO_OPERANDS`] for one
    /// that only moves words.
    pub operands_at: Vec<u32>,
    /// Operand descriptors, each where [`DescSrc`] says, in the order the
    /// instruction reads its operands.
    pub operands: Vec<DescSrc>,
    /// Per instruction that builds an object -- [`Op::MakeData`],
    /// [`Op::Closure`], [`Op::Frame`] -- from registers that are not one run:
    /// where its field registers start in [`Program::sources`].
    /// [`NO_SOURCES`] for every other instruction, and for one whose fields
    /// are the window `r[b .. b+c]`. Empty in a program with no lists.
    pub sources_at: Vec<u32>,
    /// Field registers, `c` of them from where [`Program::sources_at`] says,
    /// in field order.
    ///
    /// Without them the fields of an object had to sit in consecutive
    /// registers, and wherever reusing registers had left them out of order the
    /// compiler copied them into a window first: on closure-heavy code more than
    /// half of every instruction the machine retired was a `move`, most of
    /// them filling a window for a closure or a frame.
    pub sources: Vec<Reg>,
    /// The descriptor of what each of [`Program::entries`] answers, in the
    /// same order, and of what [`Program::entry`] does.
    pub results: Vec<cut_rt::desc::Desc>,
    pub entry_result: cut_rt::desc::Desc,
}

/// Where an object's fields come from: see [`Program::fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fields<'a> {
    /// `r[b .. b+c]`: the base and the count.
    Window(Reg, u8),
    /// These registers, in order.
    Listed(&'a [Reg]),
}

impl Fields<'_> {
    pub fn len(self) -> usize {
        match self {
            Fields::Window(_, n) => n as usize,
            Fields::Listed(rs) => rs.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// The register field `j` is read from.
    #[inline]
    pub fn reg(self, j: usize) -> Reg {
        match self {
            Fields::Window(base, _) => base.wrapping_add(j as Reg),
            Fields::Listed(rs) => rs[j],
        }
    }

    pub fn regs(self) -> Vec<Reg> {
        (0..self.len()).map(|j| self.reg(j)).collect()
    }
}

/// Where an operand's descriptor is: below [`DESC_REG`], the descriptor
/// itself; from it up, `DESC_REG + r` for the descriptor in register `r`.
pub type DescSrc = u16;

/// See [`DescSrc`].
pub const DESC_REG: DescSrc = 16;

/// An instruction with no operand descriptors.
pub const NO_OPERANDS: u32 = u32::MAX;

/// An instruction whose fields, if it has any, are a window: see
/// [`Program::sources_at`].
pub const NO_SOURCES: u32 = u32::MAX;

/// What a name's value is, for a debugger: its descriptor, or the name holding
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameDesc {
    Known(cut_rt::desc::Desc),
    /// Whatever the descriptor in this name says.
    Var(u32),
}

impl Program {
    /// The operand descriptors of the instruction at `pc`, from its first.
    #[inline]
    pub fn operands(&self, pc: usize) -> &[DescSrc] {
        match self.operands_at.get(pc) {
            Some(&at) if at != NO_OPERANDS => &self.operands[at as usize..],
            _ => &[],
        }
    }

    /// The registers the object-building instruction `i` at `pc` reads its
    /// fields from, in field order: the ones listed for it, or its window.
    #[inline]
    pub fn fields(&self, pc: usize, i: Instr) -> Fields<'_> {
        let n = i.c as usize;
        match self.sources_at.get(pc) {
            Some(&at) if at != NO_SOURCES => Fields::Listed(&self.sources[at as usize..][..n]),
            _ => Fields::Window(i.b, i.c),
        }
    }

    /// What the block starting at `pc` answers, if it is an entry point.
    pub fn result_at(&self, pc: Pc) -> cut_rt::desc::Desc {
        if self.entry == Some(pc) {
            return self.entry_result;
        }
        self.entries
            .iter()
            .position(|e| *e == pc)
            .and_then(|i| self.results.get(i).copied())
            .unwrap_or(cut_rt::desc::ANY)
    }
}

/// An instruction with no [`GcMap`]: it cannot allocate, so nothing collects
/// while it runs.
pub const NO_MAP: u32 = u32::MAX;

/// What a register holds, as far as a collector cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Held {
    /// A heap object's address.
    Ref,
    /// Anything else: a number, a character, a string, a boolean.
    Scalar,
    /// A value of a type variable's type: whatever the descriptor in register
    /// `r` says it is (`cut_rt::desc`).
    Var(Reg),
    /// Nothing says: the collector has to ask the value. Only a program
    /// lowered without representations has these, and only while values say
    /// what they are.
    Any,
}

/// The registers holding something at an instruction that may collect, and
/// what each holds. A register below the machine's high-water mark that is not
/// here holds nothing anyone will read again.
///
/// What makes values that do not say what they are possible: the collector
/// knows which registers hold addresses from here rather than from the
/// values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct GcMap {
    /// Sorted by register.
    pub regs: Vec<(Reg, Held)>,
}

/// The source-level reading of an image: where each instruction came from, what
/// each register holds, and which block is which.
///
/// Everything here is indexed the way the machine already is -- by pc, by
/// register -- so a debugger stopped at an instruction answers "where am I" and
/// "what is `x`" with a lookup, not a search.
#[derive(Debug, Clone, Default)]
pub struct DebugInfo {
    /// Per instruction: the source position it was compiled from, if any.
    pub locs: Vec<Option<cut_rt::Loc>>,
    /// Per instruction: which of [`DebugInfo::envs`] holds while it runs.
    pub env_of: Vec<u32>,
    /// The environments the instructions run in, each stored once: which name
    /// (a `VarId`'s number) lives in which register.
    pub envs: Vec<Vec<(u32, Reg)>>,
    /// Every separately addressed block, in address order.
    pub regions: Vec<Region>,
    /// The names that are a function's return continuation -- see
    /// `axcut::Program::returns`.
    pub returns: std::collections::HashSet<u32>,
    /// The continuations a function makes for its own calls -- see
    /// `axcut::Program::continuations`.
    pub continuations: std::collections::HashSet<u32>,
    /// Names that are copies of a variable in the source, and which -- see
    /// `axcut::Program::origins`.
    pub origins: std::collections::HashMap<u32, u32>,
    /// What each name holds, as far as it can be said without a descriptor
    /// in hand -- a register is only a word.
    pub descs: std::collections::HashMap<u32, NameDesc>,
}

/// One separately addressed block: a definition, a function body, a
/// continuation, a handler clause.
#[derive(Debug, Clone)]
pub struct Region {
    pub entry: Pc,
    /// One past its last instruction.
    pub end: Pc,
    /// The top-level definition it was compiled from.
    pub name: InternedString,
    /// Its parameters, in register order: an object's captures and then its
    /// arguments, which is how [`Op::Invoke`] lays them out.
    pub params: Vec<u32>,
    /// The source position in effect where the code that creates this block
    /// was -- for a continuation, the call it is waiting on. `None` for a
    /// definition, which nothing creates.
    pub origin: Option<cut_rt::Loc>,
}

impl DebugInfo {
    /// Where the instruction at `pc` came from.
    pub fn loc(&self, pc: Pc) -> Option<cut_rt::Loc> {
        self.locs.get(pc as usize).copied().flatten()
    }

    /// Which name is in which register at `pc`.
    pub fn env(&self, pc: Pc) -> &[(u32, Reg)] {
        self.env_of
            .get(pc as usize)
            .and_then(|&i| self.envs.get(i as usize))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// The block `pc` is in.
    pub fn region(&self, pc: Pc) -> Option<&Region> {
        let i = self.regions.partition_point(|r| r.entry <= pc);
        self.regions.get(i.checked_sub(1)?).filter(|r| pc < r.end)
    }

    /// The block whose first instruction is `pc`.
    pub fn region_at(&self, pc: Pc) -> Option<&Region> {
        self.region(pc).filter(|r| r.entry == pc)
    }
}

impl Program {
    /// The constructor a tag names, for printing.
    pub fn ctor(&self, tag: Tag) -> Option<InternedString> {
        self.ctors.get(tag as usize).copied()
    }

    /// A disassembly, one instruction per line, addresses on the left.
    ///
    /// Fixed-width instructions are what make this a loop rather than a decoder:
    /// line `n` is instruction `n`, and a jump to `@n` points at the line that
    /// says `n`.
    pub fn disassemble(&self) -> String {
        use fmt::Write;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "; {} instructions, {} registers, entry @{}",
            self.code.len(),
            self.regs,
            match self.entry {
                Some(pc) => pc.to_string(),
                None => "-".into(),
            }
        );
        for (pc, instr) in self.code.iter().enumerate() {
            let _ = writeln!(out, "{pc:>6}  {}", self.show_at(pc, *instr));
        }
        out
    }

    /// [`Program::show`], with the registers an object's fields are listed
    /// in, where they are listed rather than a window.
    pub fn show_at(&self, pc: usize, i: Instr) -> String {
        let shown = self.show(i);
        match (i.op, self.fields(pc, i)) {
            (Op::MakeData | Op::Closure | Op::Frame, Fields::Listed(rs)) => {
                let list = rs
                    .iter()
                    .map(|r| format!("r{r}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                shown.replace(&format!("r{}..+{}", i.b, i.c), &list)
            }
            _ => shown,
        }
    }

    fn prim_name(&self, id: u32) -> String {
        match self.prims.get(id as usize) {
            Some(p) => format!("{p:?}"),
            None => format!("p{id}"),
        }
    }

    fn const_name(&self, id: u32) -> String {
        match self.consts.get(id as usize) {
            Some(c) => format!("{c:?}"),
            None => format!("k{id}"),
        }
    }

    /// One instruction, with its immediate resolved against the tables — the
    /// difference between a readable dump and a column of integers.
    pub fn show(&self, i: Instr) -> String {
        let name = format!("{:?}", i.op).to_lowercase();
        let k = |v: &Vec<InternedString>| {
            v.iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        match i.op {
            Op::Nop => name,
            Op::Move => format!("{name:<14} r{} <- r{}", i.a, i.b),
            Op::Const => match self.consts.get(i.imm as usize) {
                Some(c) => format!("{name:<14} r{} <- {c:?}", i.a),
                None => format!("{name:<14} r{} <- k{}", i.a, i.imm),
            },
            Op::Jump => format!("{name:<14} @{} ({} live)", i.imm, i.a),
            Op::JumpUnless => format!("{name:<14} r{} @{}", i.a, i.imm),
            Op::JumpUnlessTag => {
                let ctor = self
                    .ctor(i.bc() as Tag)
                    .map(spelled)
                    .unwrap_or_else(|| format!("#{}", i.bc()));
                format!("{name:<14} r{} is {ctor} else @{}", i.a, i.imm)
            }
            Op::Halt => format!("{name:<14} r{}", i.a),
            Op::Error => match self.messages.get(i.imm as usize) {
                Some(m) => format!("{name:<14} {m:?}"),
                None => format!("{name:<14} m{}", i.imm),
            },
            Op::MakeData => {
                let ctor = self
                    .ctor(i.imm)
                    .map(spelled)
                    .unwrap_or_else(|| format!("#{}", i.imm));
                format!("{name:<14} r{} <- {ctor}(r{}..+{})", i.a, i.b, i.c)
            }
            Op::MakeArray => format!("{name:<14} r{} <- #[r{}..+{}]", i.a, i.b, i.c),
            Op::MakeRecord => match self.shapes.get(i.imm as usize) {
                Some(s) => format!("{name:<14} r{} <- {{{}}} r{}..+{}", i.a, k(s), i.b, i.c),
                None => format!("{name:<14} r{} <- s{} r{}..+{}", i.a, i.imm, i.b, i.c),
            },
            Op::Field => format!("{name:<14} r{} <- r{}.{}", i.a, i.b, i.imm),
            Op::Select => match self.labels.get(i.imm as usize) {
                Some(l) => format!("{name:<14} r{} <- r{}.{l}", i.a, i.b),
                None => format!("{name:<14} r{} <- r{}.l{}", i.a, i.b, i.imm),
            },
            Op::Extend => match self.labels.get(i.imm as usize) {
                Some(l) => format!("{name:<14} r{} <- {{ r{} | {l} = r{} }}", i.a, i.b, i.c),
                None => format!(
                    "{name:<14} r{} <- {{ r{} | l{} = r{} }}",
                    i.a, i.b, i.imm, i.c
                ),
            },
            Op::Closure | Op::Frame => {
                format!("{name:<14} r{} <- m{} [r{}..+{}]", i.a, i.imm, i.b, i.c)
            }
            Op::Blank => {
                let n = (usize::from(i.b) << 8) | usize::from(i.c);
                let ctor = self
                    .ctor(i.imm)
                    .map(spelled)
                    .unwrap_or_else(|| format!("#{}", i.imm));
                format!("{name:<14} r{} <- {ctor}(() x {n})", i.a)
            }
            Op::Invoke => format!("{name:<14} r{}#{} (r{}..+{})", i.a, i.b, i.c, i.imm),
            Op::Prim1 => match self.prims.get(i.imm as usize) {
                Some(p) => format!("{name:<14} r{} <- {p:?}(r{})", i.a, i.b),
                None => format!("{name:<14} r{} <- p{}(r{})", i.a, i.imm, i.b),
            },
            Op::Prim2 => match self.prims.get(i.imm as usize) {
                Some(p) => format!("{name:<14} r{} <- {p:?}(r{}, r{})", i.a, i.b, i.c),
                None => format!("{name:<14} r{} <- p{}(r{}, r{})", i.a, i.imm, i.b, i.c),
            },
            Op::Prim => match self.prims.get(i.imm as usize) {
                Some(p) => format!("{name:<14} r{} <- {p:?}(r{}..+{})", i.a, i.b, i.c),
                None => format!("{name:<14} r{} <- p{}(r{}..+{})", i.a, i.imm, i.b, i.c),
            },
            // The folded forms name their primitive in `c`, and their constant
            // where the fields allow: `imm` for a value, `b` for a branch.
            Op::PrimK => {
                let p = self.prim_name(i.c as u32);
                let c = self.const_name(i.imm);
                format!("{name:<14} r{} <- {p}(r{}, {c})", i.a, i.b)
            }
            Op::JumpUnlessPrim => {
                let p = self.prim_name(i.c as u32);
                format!("{name:<14} {p}(r{}, r{}) else @{}", i.a, i.b, i.imm)
            }
            Op::JumpUnlessPrimK => {
                let p = self.prim_name(i.c as u32);
                let c = self.const_name(i.b as u32);
                format!("{name:<14} {p}(r{}, {c}) else @{}", i.a, i.imm)
            }
            Op::Native => match self.ops.get(i.imm as usize) {
                Some((e, o)) => format!("{name:<14} r{} <- {e}.{o}(r{})", i.a, i.b),
                None => format!("{name:<14} r{} <- o{}(r{})", i.a, i.imm, i.b),
            },
            Op::AddI
            | Op::SubI
            | Op::MulI
            | Op::DivI
            | Op::ModI
            | Op::AddF
            | Op::SubF
            | Op::MulF
            | Op::DivF
            | Op::ShlI
            | Op::ShrI
            | Op::AndI
            | Op::UshrI => {
                let sym = match i.op {
                    Op::AddI | Op::AddF => "+",
                    Op::SubI | Op::SubF => "-",
                    Op::MulI | Op::MulF => "*",
                    Op::DivI | Op::DivF => "/",
                    Op::ShlI => "<<",
                    Op::ShrI => ">>",
                    Op::AndI => "&",
                    Op::UshrI => ">>>",
                    _ => "%",
                };
                format!("{name:<14} r{} <- r{} {sym} r{}", i.a, i.b, i.c)
            }
            Op::PopI | Op::ItoF => {
                let what = if i.op == Op::PopI {
                    "popCount"
                } else {
                    "toFloat"
                };
                format!("{name:<14} r{} <- {what}(r{})", i.a, i.b)
            }
            Op::AddIK | Op::SubIK | Op::MulIK | Op::ShlIK | Op::ShrIK | Op::AndIK | Op::UshrIK => {
                let sym = match i.op {
                    Op::AddIK => "+",
                    Op::SubIK => "-",
                    Op::ShlIK => "<<",
                    Op::ShrIK => ">>",
                    Op::AndIK => "&",
                    Op::UshrIK => ">>>",
                    _ => "*",
                };
                format!("{name:<14} r{} <- r{} {sym} {}", i.a, i.b, i.imm as i32)
            }
            Op::CmpI | Op::CmpF => {
                let c = Cond::from_byte(i.imm).map_or("?", Cond::symbol);
                format!("{name:<14} r{} <- r{} {c} r{}", i.a, i.b, i.c)
            }
            Op::CmpIK => {
                let c = Cond::from_byte(i.c as u32).map_or("?", Cond::symbol);
                format!("{name:<14} r{} <- r{} {c} {}", i.a, i.b, i.imm as i32)
            }
            Op::BrI | Op::BrF => {
                let c = Cond::from_byte(i.c as u32).map_or("?", Cond::symbol);
                format!("{name:<14} r{} {c} r{} else @{}", i.a, i.b, i.imm)
            }
            Op::BrIK => {
                let c = Cond::from_byte(i.c as u32).map_or("?", Cond::symbol);
                format!("{name:<14} r{} {c} {} else @{}", i.a, i.b as i8, i.imm)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_opcode_table_is_dense_and_in_order() {
        // `from_byte` indexes `ALL`, so a gap or a reordering would silently
        // decode to the wrong instruction.
        for (i, op) in Op::ALL.iter().enumerate() {
            assert_eq!(*op as usize, i, "{op:?} is out of place");
            assert_eq!(Op::from_byte(i as u8), Some(*op));
        }
        assert_eq!(Op::from_byte(Op::ALL.len() as u8), None);
    }

    #[test]
    fn every_instruction_round_trips() {
        for (i, op) in Op::ALL.iter().enumerate() {
            let instr = Instr::new(*op, 1, 2, 3, 0xDEAD_BEEF);
            let back = Instr::decode(instr.encode()).expect("decodes");
            assert_eq!(instr, back, "{op:?} (opcode {i}) did not round trip");
        }
    }

    #[test]
    fn an_instruction_is_exactly_eight_bytes() {
        // The whole design rests on this: a pc is an index, and stepping
        // backwards means subtracting one.
        assert_eq!(Instr::a(Op::Halt, 0).encode().len(), 8);
    }

    #[test]
    fn an_unknown_opcode_decodes_to_nothing_rather_than_something_wrong() {
        assert_eq!(Instr::decode([250, 0, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn the_wide_operand_uses_both_spare_bytes() {
        // A tag needs more than 8 bits and a jump target needs the immediate, so
        // `JumpUnlessTag` has to fit a 16-bit operand into `b` and `c`.
        for bc in [0u16, 1, 255, 256, u16::MAX] {
            let i = Instr::wide(Op::JumpUnlessTag, 3, bc, 99);
            let back = Instr::decode(i.encode()).unwrap();
            assert_eq!(back.bc(), bc);
            assert_eq!(back.imm, 99);
            assert_eq!(back.a, 3);
        }
    }

    #[test]
    fn the_immediate_survives_its_full_range() {
        for imm in [0, 1, u32::MAX, 0x8000_0000] {
            let i = Instr::i(Op::Jump, imm);
            assert_eq!(Instr::decode(i.encode()).unwrap().imm, imm);
        }
    }
}

/// A constructor's name as the source writes it. A type declared outside the
/// standard library is known past the resolver by its package as well, which
/// a disassembly has no reason to repeat.
fn spelled(name: InternedString) -> String {
    cut_rt::ctor_spelling(&name).to_string()
}
