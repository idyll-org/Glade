//! **What a fat instruction is made of**: the layer between the bytecode and an
//! architecture.
//!
//! The bytecode is an interpreter's instruction set. One `Op::Prim2` covers a
//! hundred primitives, and `Op::MakeData` builds an object, because a dispatch
//! costs more than the work when the work is small -- so the fewer and fatter
//! the instructions, the faster the interpreter.
//!
//! A compiler wants the opposite. It can only compile what it can see through,
//! and a fat instruction is opaque: [`crate::codegen`] either has a method that
//! emits the whole of one, hand-written per architecture, or it hands the
//! instruction back to the interpreter and native code stops being native.
//! That is why a matrix multiply used to spend 62% of its time outside the
//! machine code compiled for it, and now spends under 1%.
//!
//! The two wants are not reconcilable in one instruction set, so this is a
//! second, thinner one underneath. A fat instruction [`expand`]s into a run of
//! [`Step`]s -- loads, stores, arithmetic and guards over the heap and the
//! register file -- written **once**, for every architecture, and read by the
//! backends instead of the fat instruction.
//!
//! # What a step can say
//!
//! Less than you might expect, on purpose. There are no branches and no loops:
//! a run of steps is straight-line, and the only way out of it is a [`Guard`]
//! that does not hold, which abandons the whole run and hands the instruction
//! to the interpreter after all. So a run either does the instruction or does
//! nothing, and an architecture needs no control flow to emit one -- which is
//! what keeps the per-architecture code small enough to be worth having.
//!
//! [`Guard`]: Step::Guard
//!
//! # Why this is safe to add
//!
//! A run of steps is a second implementation of an instruction's meaning, and
//! two implementations disagree sooner or later. So [`Machine`] runs a run of
//! steps directly, on a real heap, and the tests compare it against what the
//! interpreter does with the same instruction and the same heap. The expansion
//! is checked against the thing it is an expansion of, without an assembler in
//! the way.

use crate::heap::{Heap, Kind};
use crate::value::{Addr, Word};
use glade_bytecode::{Cond, Instr, Program, Reg};

/// Slots of header an object with one descriptor for all its fields has. Such
/// an object -- an array, a mutable array -- is the only kind a step reads, so
/// the header size is a constant here rather than something to compute.
pub const UNIFORM_HEADER: u64 = 2;

/// Where in an object's first word each part lives. See [`crate::object`].
pub const KIND_BITS: u64 = 0xFF;
pub const UNIFORM_BIT: u32 = 12;
pub const LEN_SHIFT: u32 = 32;

/// What a step reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Src {
    /// A register of the bytecode machine -- which is to say a position in the
    /// AxCut environment, still in the order the IR put it in.
    Reg(Reg),
    /// A value made earlier in this run. Numbered from zero per run, and dead
    /// at the end of it, so an architecture can keep them wherever it likes.
    Tmp(u8),
    Imm(u64),
}

/// One thin instruction. Everything is words: a step has no idea what a value
/// means, only where its bits are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `t = src`
    Set(u8, Src),
    /// `t = a + b`, wrapping, on raw words.
    Add(u8, Src, Src),
    /// `t = a & mask`
    And(u8, Src, u64),
    /// `t = a >> n`, unsigned.
    Shr(u8, Src, u32),
    /// `t = a >> (b % 64)`, unsigned: a shift by an amount only known at run
    /// time, which picking a byte out of a word needs.
    ShrBy(u8, Src, Src),
    /// `t = a << (b % 64)`: a shift up by an amount only known at run time,
    /// which putting four bits where a field's descriptor goes needs.
    ShlBy(u8, Src, Src),
    /// `t = a ^ b`
    Xor(u8, Src, Src),
    /// The heap word at slot `at`. Slots, not bytes: an [`Addr`] indexes the
    /// heap as an array of words, which is what the machine holds it as.
    Load(u8, Src),
    /// `heap[at] = v`
    Store(Src, Src),
    /// `t = ` where slot `at` is in memory: a machine address, found through
    /// the block tables once, from which the rest of the object is an offset.
    /// That holds across every object: one in the nursery, which is one
    /// space; one in a block, which never crosses its end; and one bigger
    /// than a block, which is laid out in a run of blocks in one allocation
    /// (see `crate::old`'s `Mem`).
    Locate(u8, Src),
    /// `t = mem[base + off]`, `base` a machine address from [`Step::Locate`]
    /// and `off` in slots.
    LoadAt(u8, Src, Src),
    /// `mem[base + off] = v`, likewise.
    StoreAt(Src, Src, Src),
    /// Unless `a cond b` as **unsigned** words, abandon the run.
    ///
    /// Unsigned is not an accident. An index arrives as a signed `Int`, and a
    /// negative one read as unsigned is enormous, so a single `u < len` rejects
    /// both a negative index and one past the end.
    Guard(Cond, Src, Src),
    /// `r[dst] = src`: the instruction's answer, and the last step of a run.
    Put(Reg, Src),
}

/// The steps a fat instruction is made of, if this is one that has any.
///
/// `None` means the instruction has no expansion and the interpreter should be
/// asked for it, exactly as before. Every instruction starts that way and stops
/// being that way one at a time, each with a test.
pub fn expand(program: &Program, pc: usize, i: Instr) -> Option<Vec<Step>> {
    use cut_rt::Prim;
    match i.op {
        // One argument and a result: a length, or what a cell holds.
        glade_bytecode::Op::Prim1 => match program.prims.get(i.imm as usize)? {
            Prim::GetRef => Some(ref_get(i.a, i.b)),
            Prim::StArrayLen => Some(length(i.a, i.b, Kind::MutArray)),
            Prim::ArrayLen => Some(length(i.a, i.b, Kind::Array)),
            Prim::StringByteLength => Some(meta_of(i.a, i.b, Kind::Str)),
            // Only where the compiler says what the operand is: a program
            // lowered without representations leaves the check to the
            // interpreter.
            Prim::CharFromCode if operand_is(program, pc, cut_rt::desc::INT) => {
                Some(char_from_code(i.a, i.b))
            }
            // A character's word is its code, which is the `Int`.
            Prim::CharCode if operand_is(program, pc, cut_rt::desc::CHAR) => {
                Some(vec![Step::Put(i.a, Src::Reg(i.b))])
            }
            // A sized integer's word is its bits wrapped to its width, so an
            // unsigned one narrower than an `Int` already is the `Int`, and an
            // `Int` is itself. Anything else converts in the interpreter.
            Prim::ToInt => {
                use cut_rt::desc;
                use cut_rt::num::Width;
                let from = program.operands(pc).first().copied()?;
                if from >= glade_bytecode::DESC_REG {
                    return None;
                }
                let from = from as desc::Desc;
                if from == desc::REF {
                    return Some(small_to_int(i.a, i.b));
                }
                let unsigned = [Width::U8, Width::U16, Width::U32]
                    .iter()
                    .filter_map(|w| Width::ALL.iter().position(|x| x == w))
                    .any(|k| from == desc::WORD + k as desc::Desc);
                (from == desc::INT || unsigned).then(|| vec![Step::Put(i.a, Src::Reg(i.b))])
            }
            Prim::ToBig if operand_is(program, pc, cut_rt::desc::INT) => {
                Some(small_to_big(i.a, i.b))
            }
            _ => None,
        },
        // Reading an element of an array, mutable or not. Both are two
        // arguments and a result, so both are an `Op::Prim2`, and the kind
        // guard is what tells them apart at run time.
        glade_bytecode::Op::Prim2 => match program.prims.get(i.imm as usize)? {
            Prim::StGetArray => Some(element(i.a, i.b, i.c, Kind::MutArray)),
            Prim::ArrayGet => Some(element(i.a, i.b, i.c, Kind::Array)),
            // Writing a cell, where the compiler says what the value is.
            Prim::SetRef => {
                let d = program.operands(pc).get(1).copied()?;
                if d >= glade_bytecode::DESC_REG || d as cut_rt::desc::Desc == cut_rt::desc::ANY {
                    return None;
                }
                Some(ref_set(i.a, i.b, i.c, d as cut_rt::desc::Desc))
            }
            Prim::StringByteAt
                if program.operands(pc).get(1).copied()
                    == Some(cut_rt::desc::INT as glade_bytecode::DescSrc) =>
            {
                Some(string_byte(i.a, i.b, i.c))
            }
            // A small `BigInt`'s arithmetic and comparisons, where the
            // compiler says an operand is a `BigInt` and the other one too or
            // an `Int`.
            p => {
                let x = num(program, pc, 0, i.b)?;
                let y = num(program, pc, 1, i.c)?;
                small(i.a, p.untyped(), x, y)
            }
        },
        // The same with a literal on the right.
        glade_bytecode::Op::PrimK => {
            let p = program.prims.get(i.c as usize)?.untyped();
            let x = num(program, pc, 0, i.b)?;
            small(i.a, p, x, literal(program, i.imm)?)
        }
        // Writing one. Three arguments, so a windowed `Op::Prim` whose
        // registers are `b`, `b + 1`, `b + 2`. A value the compiler knows to
        // be a reference is stored only into a young array; anything else,
        // into an array of non-references.
        glade_bytecode::Op::Prim if i.c == 3 => match program.prims.get(i.imm as usize)? {
            // Filling in the field a constructor was built without (`trmc`),
            // where the compiler says the value is a reference: the rest of
            // a list, a subtree.
            Prim::SetField
                if program.operands(pc).get(2).copied()
                    == Some(cut_rt::desc::REF as glade_bytecode::DescSrc) =>
            {
                Some(field_set_young(
                    i.a,
                    i.b,
                    i.b + 1,
                    i.b + 2,
                    cut_rt::desc::REF,
                ))
            }
            Prim::StSetArray => {
                let value = program.operands(pc).get(2).copied();
                Some(
                    if value == Some(cut_rt::desc::REF as glade_bytecode::DescSrc) {
                        element_set_young(i.a, i.b, i.b + 1, i.b + 2)
                    } else {
                        element_set(i.a, i.b, i.b + 1, i.b + 2)
                    },
                )
            }
            _ => None,
        },
        _ => None,
    }
}

// --- small BigInts -----------------------------------------------------------------
//
// A `BigInt` that fits 63 bits is its word: `v + SMALL_BIAS`, top bit set,
// which no address has (`crate::value::SMALL_BIAS`). Three facts about that
// word make its arithmetic a few steps with no branch but the guards:
//
// * it is small exactly when it is at least 2^63, unsigned, so one guard
//   says so -- of an operand, and of an answer, since
// * `wa + wb - SMALL_BIAS` is the word of `va + vb`, and when the sum does
//   not fit it lands below 2^63 (too negative, or wrapped past 2^64 when too
//   positive); likewise `wa - wb + SMALL_BIAS`, and `wa + c` for an `Int` `c`
//   of at most 2^62 either way;
// * small words order as their values do, so `va < vb` is the borrow out of
//   `wa - wb`: its top bit, all the operands having theirs set.
//
// Anything else -- a `BigInt` object, an `Int` too big to stand beside one,
// an answer that outgrows 63 bits -- fails a guard, and the interpreter does
// the instruction, allocating as it must.

/// A numeric operand of a small `BigInt`'s expansion: a register the compiler
/// says holds a `BigInt` or an `Int`, or a literal `Int`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Num {
    Big(Reg),
    Int(Reg),
    Lit(i64),
}

/// Operand `k` of the instruction at `pc`, in register `r`, as a [`Num`] --
/// if the compiler says what it is, and it is one.
fn num(program: &Program, pc: usize, k: usize, r: Reg) -> Option<Num> {
    let d = *program.operands(pc).get(k)?;
    match d {
        _ if d == cut_rt::desc::REF as glade_bytecode::DescSrc => Some(Num::Big(r)),
        _ if d == cut_rt::desc::INT as glade_bytecode::DescSrc => Some(Num::Int(r)),
        _ => None,
    }
}

/// Constant `k`, if it is an `Int`, or a `BigInt` small enough to be a word.
fn literal(program: &Program, k: u32) -> Option<Num> {
    match program.consts.get(k as usize)? {
        glade_bytecode::Const::Int(n) => Some(Num::Lit(*n)),
        glade_bytecode::Const::BigInt(n) => {
            crate::value::small_word(*n).map(|w| Num::Lit(w.wrapping_sub(SMALL_BIAS) as i64))
        }
        _ => None,
    }
}

use crate::value::{SMALL_BIAS, SMALL_TAG};

/// 2^62: how far an `Int` may be from zero and still be added to a small
/// `BigInt` in a word; and `-SMALL_BIAS`, wrapping.
const QUARTER: u64 = 1 << 62;

/// The steps of `p` on `x` and `y` into `r[dst]`, for a `BigInt` operation
/// whose operands and answer are all small: `add` and `sub`, answering a
/// `BigInt`, and the comparisons, answering a `Bool`. `None` for any other
/// primitive, or operands of which neither is a `BigInt` -- two `Int`s are
/// the `Int` operation, which wraps.
pub fn small(dst: Reg, p: cut_rt::Prim, x: Num, y: Num) -> Option<Vec<Step>> {
    use cut_rt::Prim;
    if !matches!(x, Num::Big(_)) && !matches!(y, Num::Big(_)) {
        return None;
    }
    match p {
        Prim::Add | Prim::Sub => small_arith(dst, p == Prim::Sub, x, y),
        Prim::Lt => small_compare(dst, Cond::Lt, x, y),
        Prim::Le => small_compare(dst, Cond::Le, x, y),
        Prim::Gt => small_compare(dst, Cond::Gt, x, y),
        Prim::Ge => small_compare(dst, Cond::Ge, x, y),
        Prim::Eq => small_compare(dst, Cond::Eq, x, y),
        Prim::Ne => small_compare(dst, Cond::Ne, x, y),
        _ => None,
    }
}

/// Unless the `BigInt` in `r` is small, abandon the run.
pub fn guard_small(r: Reg) -> Step {
    Step::Guard(Cond::Ge, Src::Reg(r), Src::Imm(SMALL_TAG))
}

/// `r[dst] = x + y` or `x - y`, one or both `BigInt`s, the other an `Int`.
fn small_arith(dst: Reg, sub: bool, x: Num, y: Num) -> Option<Vec<Step>> {
    use Src::{Imm, Reg as R, Tmp};
    let mut run = Vec::new();
    // An `Int` at most 2^62 from zero, so that the sum cannot go round.
    let near = |run: &mut Vec<Step>, n: Num| -> Option<Src> {
        Some(match n {
            Num::Big(r) => {
                run.push(guard_small(r));
                R(r)
            }
            Num::Int(r) => {
                run.push(Step::Add(1, R(r), Imm(QUARTER)));
                run.push(Step::Guard(Cond::Le, Tmp(1), Imm(SMALL_TAG)));
                R(r)
            }
            Num::Lit(c) if c.unsigned_abs() <= QUARTER => Imm(c as u64),
            Num::Lit(_) => return None,
        })
    };
    let (a, b) = (near(&mut run, x)?, near(&mut run, y)?);
    let bigs = matches!(x, Num::Big(_)) as u64 + matches!(y, Num::Big(_)) as u64;
    if !sub {
        // Each `BigInt`'s word carries the bias once; the answer carries it
        // once.
        run.push(Step::Add(0, a, b));
        if bigs == 2 {
            run.push(Step::Add(0, Tmp(0), Imm(QUARTER)));
        }
    } else {
        // `a - b` is `a + !b + 1`; the bias comes in with a `BigInt` on the
        // left and goes out with one on the right.
        let bias = match (x, y) {
            (Num::Big(_), Num::Big(_)) => SMALL_BIAS,
            (Num::Big(_), _) => 0,
            // `c - (wb - bias) + bias`: twice the bias, which is 2^63.
            _ => SMALL_BIAS.wrapping_add(SMALL_BIAS),
        };
        match b {
            Imm(c) => run.push(Step::Add(0, a, Imm(c.wrapping_neg().wrapping_add(bias)))),
            b => {
                run.push(Step::Xor(0, b, Imm(!0)));
                run.push(Step::Add(0, Tmp(0), a));
                run.push(Step::Add(0, Tmp(0), Imm(bias.wrapping_add(1))));
            }
        }
    }
    run.push(Step::Guard(Cond::Ge, Tmp(0), Imm(SMALL_TAG)));
    run.push(Step::Put(dst, Tmp(0)));
    Some(run)
}

/// The guards that `n` can be a small `BigInt`'s word: a `BigInt` that is
/// small, an `Int` that fits one (checked in temporary `t`), a literal that
/// does -- which has no guard, and no expansion if it does not.
fn small_guards(run: &mut Vec<Step>, n: Num, t: u8) -> Option<()> {
    use Src::{Imm, Reg as R, Tmp};
    match n {
        Num::Big(r) => run.push(guard_small(r)),
        // `c + 2^62` below 2^63 is `c` in range.
        Num::Int(r) => {
            run.push(Step::Add(t, R(r), Imm(QUARTER)));
            run.push(Step::Guard(Cond::Lt, Tmp(t), Imm(SMALL_TAG)));
        }
        Num::Lit(c) => {
            crate::value::small_word(c)?;
        }
    }
    Some(())
}

/// `n`, which [`small_guards`] has let through, as a small `BigInt`'s word:
/// made in temporary `t` if it has to be.
fn small_word_of(run: &mut Vec<Step>, n: Num, t: u8) -> Src {
    use Src::{Imm, Reg as R, Tmp};
    match n {
        Num::Big(r) => R(r),
        Num::Int(r) => {
            run.push(Step::Add(t, R(r), Imm(SMALL_BIAS)));
            Tmp(t)
        }
        Num::Lit(c) => Imm(crate::value::small_word(c).expect("guarded")),
    }
}

/// The steps that leave `x cond y` in temporary 2, as a `Bool`'s word, for
/// two small `BigInt`s' words -- or an `Int`'s, or a literal's, that fits one.
fn small_test(run: &mut Vec<Step>, cond: Cond, x: Num, y: Num) {
    use Src::{Imm, Tmp};
    let a = small_word_of(run, x, 1);
    let b = small_word_of(run, y, 3);
    // `a < b` is the top bit of `a - b`: both have theirs set, so the
    // difference is between -2^63 and 2^63, and negative exactly when it is.
    let less = |run: &mut Vec<Step>, a: Src, b: Src| {
        run.push(Step::Xor(2, b, Imm(!0)));
        run.push(Step::Add(2, Tmp(2), a));
        run.push(Step::Add(2, Tmp(2), Imm(1)));
        run.push(Step::Shr(2, Tmp(2), 63));
    };
    let negate = match cond {
        Cond::Lt => {
            less(run, a, b);
            false
        }
        Cond::Gt => {
            less(run, b, a);
            false
        }
        Cond::Ge => {
            less(run, a, b);
            true
        }
        Cond::Le => {
            less(run, b, a);
            true
        }
        // Their difference has its top bit clear, both words having it set:
        // it is not zero exactly when adding 2^63 - 1 carries into it.
        Cond::Eq | Cond::Ne => {
            run.push(Step::Xor(2, a, b));
            run.push(Step::Add(2, Tmp(2), Imm(SMALL_TAG - 1)));
            run.push(Step::Shr(2, Tmp(2), 63));
            cond == Cond::Eq
        }
    };
    if negate {
        run.push(Step::Xor(2, Tmp(2), Imm(1)));
    }
}

/// `r[dst] = x cond y`, as a `Bool`.
fn small_compare(dst: Reg, cond: Cond, x: Num, y: Num) -> Option<Vec<Step>> {
    let mut run = Vec::new();
    small_guards(&mut run, x, 1)?;
    small_guards(&mut run, y, 3)?;
    small_test(&mut run, cond, x, y);
    run.push(Step::Put(dst, Src::Tmp(2)));
    Some(run)
}

/// `r[dst] = ` the `Int` in `r[src]` as a `BigInt`, where it is small.
pub fn small_to_big(dst: Reg, src: Reg) -> Vec<Step> {
    let mut run = Vec::new();
    small_guards(&mut run, Num::Int(src), 0).expect("a register can be guarded");
    let w = small_word_of(&mut run, Num::Int(src), 0);
    run.push(Step::Put(dst, w));
    run
}

/// `r[dst] = ` the small `BigInt` in `r[src]` as an `Int`: its value, which
/// is its word less the bias.
pub fn small_to_int(dst: Reg, src: Reg) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    vec![
        guard_small(src),
        Step::Add(0, R(src), Imm(QUARTER)),
        Step::Put(dst, Tmp(0)),
    ]
}

/// How a comparison of `x` and `y`, branched on, is made where they are small
/// `BigInt`s -- or one is, and the other an `Int` or a literal that fits one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmallBranch {
    /// After `guards`, the machine's own compare of two words and branch:
    /// small words order as their values do, signed as the machine compares
    /// words, and are equal when their values are. The second is a register
    /// or a word.
    Words {
        guards: Vec<Step>,
        a: Reg,
        b: Result<Reg, u64>,
    },
    /// After `guards`, a second run, `test`, whose last guard holds where the
    /// comparison does: the branch is where it goes when it does not.
    Test { guards: Vec<Step>, test: Vec<Step> },
}

/// What a comparison `cond` of `x` and `y` branched on needs, if one is a
/// `BigInt`: see [`SmallBranch`].
pub fn small_branch(cond: Cond, x: Num, y: Num) -> Option<SmallBranch> {
    if !matches!(x, Num::Big(_)) && !matches!(y, Num::Big(_)) {
        return None;
    }
    let mut guards = Vec::new();
    small_guards(&mut guards, x, 1)?;
    small_guards(&mut guards, y, 3)?;
    match (x, y) {
        (Num::Big(a), Num::Big(b)) => Some(SmallBranch::Words {
            guards,
            a,
            b: Ok(b),
        }),
        (Num::Big(a), Num::Lit(c)) => Some(SmallBranch::Words {
            guards,
            a,
            b: Err(crate::value::small_word(c)?),
        }),
        // The `Int` made a word, and the two compared as words -- unsigned,
        // as a guard compares, which orders small words as their values.
        _ => {
            let mut test = Vec::new();
            let a = small_word_of(&mut test, x, 1);
            let b = small_word_of(&mut test, y, 3);
            test.push(Step::Guard(cond, a, b));
            Some(SmallBranch::Test { guards, test })
        }
    }
}

/// The operands of the fused comparison at `pc` -- `r[i.a]` against `r[i.b]`,
/// or against constant `i.b` -- as [`Num`]s.
pub fn branch_operands(program: &Program, pc: usize, i: Instr) -> Option<(cut_rt::Prim, Num, Num)> {
    let p = program.prims.get(i.c as usize)?.untyped();
    let x = num(program, pc, 0, i.a)?;
    let y = match i.op {
        glade_bytecode::Op::JumpUnlessPrim => num(program, pc, 1, i.b)?,
        glade_bytecode::Op::JumpUnlessPrimK => literal(program, i.b as u32)?,
        _ => return None,
    };
    Some((p, x, y))
}

/// Does the compiler say the first operand of the instruction at `pc` is `d`?
fn operand_is(program: &Program, pc: usize, d: cut_rt::desc::Desc) -> bool {
    program.operands(pc).first().copied() == Some(d as glade_bytecode::DescSrc)
}

/// `r[dst] = ` what the cell in `r[obj]` holds. A cell has one field after a
/// two-word header.
pub fn ref_get(dst: Reg, obj: Reg) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::region::REGION_BASE as u64)),
        Step::Locate(1, Tmp(0)),
        Step::LoadAt(2, Tmp(1), Imm(0)),
        Step::And(2, Tmp(2), KIND_BITS),
        Step::Guard(Cond::Eq, Tmp(2), Imm(Kind::Ref as u64)),
        Step::LoadAt(2, Tmp(1), Imm(2)),
        Step::Put(dst, Tmp(2)),
    ]
}

/// The cell in `r[obj]` `= r[val]`, a value whose descriptor is `d`, and
/// `r[dst]` the unit the primitive answers with: what `setRef` does, where
/// the cell already holds a value of that descriptor.
///
/// A cell says what its one field holds in the four bits [`field_set_young`]
/// rewrites, and here they are only checked: a cell holds one type's values
/// for as long as it lives, so they are right already, and one whose are not
/// -- made with a placeholder, say -- is the interpreter's.
///
/// What is left is the store, and whether a bare store will do is
/// [`element_set`]'s question and [`element_set_young`]'s. A value that is
/// not a reference may be stored into any cell outside a compact region:
/// the marker follows no such field, the snapshot barrier records no such
/// value, and it is never a young address in an old slot. A reference may be
/// stored so only into a young cell.
///
/// A parser keeps where it is in cells -- its position, its fuel -- and
/// writes one for every token: `setRef` was the instruction native code
/// handed back most on a compiler's own work.
pub fn ref_set(dst: Reg, obj: Reg, val: Reg, d: cut_rt::desc::Desc) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    let within = if d == cut_rt::desc::REF {
        crate::old::OLD_BASE
    } else {
        crate::region::REGION_BASE
    };
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(within as u64)),
        Step::Locate(1, Tmp(0)),
        Step::LoadAt(2, Tmp(1), Imm(0)),
        Step::And(2, Tmp(2), KIND_BITS),
        Step::Guard(Cond::Eq, Tmp(2), Imm(Kind::Ref as u64)),
        Step::LoadAt(2, Tmp(1), Imm(1)),
        Step::Shr(2, Tmp(2), 32),
        Step::And(2, Tmp(2), DESC_BITS),
        Step::Guard(Cond::Eq, Tmp(2), Imm(d as u64 & DESC_BITS)),
        Step::StoreAt(Tmp(1), Imm(2), R(val)),
        // `setRef` answers unit, whose word is zero.
        Step::Put(dst, Imm(0)),
    ]
}

/// `r[dst] = ` how many elements the `kind` in `r[obj]` has: its header's
/// length. Exact about the kind, as [`element`] is: an array of bytes is
/// packed and its header counts words.
pub fn length(dst: Reg, obj: Reg, kind: Kind) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::region::REGION_BASE as u64)),
        Step::Load(1, Tmp(0)),
        Step::And(2, Tmp(1), KIND_BITS),
        Step::Guard(Cond::Eq, Tmp(2), Imm(kind as u64)),
        Step::Shr(2, Tmp(1), LEN_SHIFT),
        Step::Put(dst, Tmp(2)),
    ]
}

/// `r[dst] = ` the `meta` of the `kind` in `r[obj]`: the low half of its
/// second header word, which for a string is its length in bytes.
pub fn meta_of(dst: Reg, obj: Reg, kind: Kind) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::region::REGION_BASE as u64)),
        Step::Load(1, Tmp(0)),
        Step::And(2, Tmp(1), KIND_BITS),
        Step::Guard(Cond::Eq, Tmp(2), Imm(kind as u64)),
        Step::Add(2, Tmp(0), Imm(1)),
        Step::Load(2, Tmp(2)),
        Step::And(2, Tmp(2), 0xFFFF_FFFF),
        Step::Put(dst, Tmp(2)),
    ]
}

/// `r[dst] = ` element `r[idx]` of the `kind` in `r[obj]`.
///
/// The guards, in the order they are cheapest to fail: the object is in the
/// heap rather than a compact region, it is the kind expected, it keeps one
/// descriptor for every element, and the index is inside it. A `Kind::Bytes` array keeps eight elements to a
/// word and is not this shape, which the uniform-descriptor guard does not
/// catch -- so the kind guard is exact rather than a range.
pub fn element(dst: Reg, obj: Reg, idx: Reg, kind: Kind) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    // A region is the one thing ruled out by address: its blocks are looked up
    // by a search rather than indexed, and it is immutable anyway. The
    // generations are both reached through the block table an architecture
    // reads a slot with, so neither needs a guard of its own -- which is what
    // made this worth turning on. See `crate::heap::Heap::tables`.
    //
    // Five temporaries, and they are reused: an architecture has only a handful
    // of scratch registers, and a run that wants more of them than there are
    // would have to spill -- which would cost more than the interpreter it is
    // here to avoid. 0 is the object, 1 its header, 3 the length, 4 the index,
    // and 2 is whatever is needed at the time.
    // 0 is the object, 1 where it is in memory, 3 the length, 4 the index,
    // and 2 is whatever is needed at the time.
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::region::REGION_BASE as u64)),
        Step::Locate(1, Tmp(0)),
        Step::LoadAt(2, Tmp(1), Imm(0)),
        Step::Shr(3, Tmp(2), LEN_SHIFT),
        Step::And(2, Tmp(2), KIND_BITS | 1 << UNIFORM_BIT),
        Step::Guard(Cond::Eq, Tmp(2), Imm(kind as u64 | 1 << UNIFORM_BIT)),
        Step::Set(4, R(idx)),
        Step::Guard(Cond::Lt, Tmp(4), Tmp(3)),
        Step::Add(4, Tmp(4), Imm(UNIFORM_HEADER)),
        Step::LoadAt(2, Tmp(1), Tmp(4)),
        Step::Put(dst, Tmp(2)),
    ]
}

/// `r[dst] = ` byte `r[idx]` of the string in `r[obj]`, as a `UInt8`.
///
/// A string keeps its bytes eight to a word, little-endian, after the header a
/// uniform object has, and its length in bytes in the low half of its second
/// header word. What a lexer does to every character it reads -- and on
/// parsing code it was a third of every instruction native code handed back.
pub fn string_byte(dst: Reg, obj: Reg, idx: Reg) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    // 0 the string, 1 where it is, 2 its header and then the word, 3 the
    // index and then the shift.
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::region::REGION_BASE as u64)),
        Step::Locate(1, Tmp(0)),
        Step::LoadAt(2, Tmp(1), Imm(0)),
        Step::And(2, Tmp(2), KIND_BITS | 1 << UNIFORM_BIT),
        Step::Guard(Cond::Eq, Tmp(2), Imm(Kind::Str as u64 | 1 << UNIFORM_BIT)),
        Step::LoadAt(2, Tmp(1), Imm(1)),
        Step::And(2, Tmp(2), 0xFFFF_FFFF),
        Step::Set(3, R(idx)),
        Step::Guard(Cond::Lt, Tmp(3), Tmp(2)),
        Step::Shr(2, Tmp(3), 3),
        Step::Add(2, Tmp(2), Imm(UNIFORM_HEADER)),
        Step::LoadAt(2, Tmp(1), Tmp(2)),
        // The byte's place in its word, in bits: (idx % 8) * 8.
        Step::And(3, Tmp(3), 7),
        Step::Add(3, Tmp(3), Tmp(3)),
        Step::Add(3, Tmp(3), Tmp(3)),
        Step::Add(3, Tmp(3), Tmp(3)),
        Step::ShrBy(2, Tmp(2), Tmp(3)),
        Step::And(2, Tmp(2), 0xFF),
        Step::Put(dst, Tmp(2)),
    ]
}

/// `r[dst] = ` the character whose code is the `Int` in `r[code]`, below the
/// surrogates: a character's word is its code. One unsigned guard rules out a
/// negative code too; the rest of Unicode goes to the interpreter, which
/// checks it.
pub fn char_from_code(dst: Reg, code: Reg) -> Vec<Step> {
    vec![
        Step::Guard(Cond::Lt, Src::Reg(code), Src::Imm(0xD800)),
        Step::Put(dst, Src::Reg(code)),
    ]
}

/// Where the element descriptor of a uniform object lives in its first header
/// word. See [`crate::object`].
pub const DESC_SHIFT: u32 = 8;
pub const DESC_BITS: u64 = 0xF;

/// Element `r[idx]` of the mutable array in `r[obj]` `= r[val]`, and `r[dst]`
/// the unit the primitive answers with.
///
/// One guard more than [`element`]: the elements must not be **references**.
/// That is what makes a bare store safe, and each of the three things it skips
/// needs it:
///
/// * the marker holds the heap's mutation lock while it reads a mutable
///   object's fields, because a mutable object's *descriptors* change as its
///   fields do -- but a uniform array has one descriptor for all of them and
///   [`Heap::set_field_of`] will not let it change, so there is nothing to
///   race over;
/// * the snapshot barrier records the old value of an overwritten reference,
///   and a non-reference is not one;
/// * the remembered set records an old slot that came to hold a young address,
///   and a non-reference is never an address.
///
/// So an array of numbers is written with a store, and an array of anything
/// else goes to the interpreter, which does all three.
pub fn element_set(dst: Reg, obj: Reg, idx: Reg, val: Reg) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::region::REGION_BASE as u64)),
        Step::Locate(1, Tmp(0)),
        Step::LoadAt(2, Tmp(1), Imm(0)),
        Step::Shr(3, Tmp(2), LEN_SHIFT),
        Step::And(0, Tmp(2), KIND_BITS | 1 << UNIFORM_BIT),
        Step::Guard(
            Cond::Eq,
            Tmp(0),
            Imm(Kind::MutArray as u64 | 1 << UNIFORM_BIT),
        ),
        Step::Shr(2, Tmp(2), DESC_SHIFT),
        Step::And(2, Tmp(2), DESC_BITS),
        Step::Guard(Cond::Ne, Tmp(2), Imm(cut_rt::desc::REF as u64)),
        Step::Set(4, R(idx)),
        Step::Guard(Cond::Lt, Tmp(4), Tmp(3)),
        Step::Add(4, Tmp(4), Imm(UNIFORM_HEADER)),
        Step::StoreAt(Tmp(1), Tmp(4), R(val)),
        // `stSetArray` answers unit, whose word is zero.
        Step::Put(dst, Imm(0)),
    ]
}

/// [`element_set`] for a value that is a reference, which may be stored with
/// a bare store into a **young** array, and only there. What the three
/// things a store into an old array has to do are for -- the mutation lock,
/// the snapshot barrier and the remembered set -- is the marker reading old
/// objects while the program writes them, and old slots coming to hold young
/// addresses. A young array is read by no marker (the nursery is a root,
/// walked when a cycle starts and at every nursery collection, never
/// concurrently), and a young slot is not an old one. A uniform array's
/// descriptor does not change with a store either, so there is nothing else
/// to keep in step.
pub fn element_set_young(dst: Reg, obj: Reg, idx: Reg, val: Reg) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::old::OLD_BASE as u64)),
        Step::Locate(1, Tmp(0)),
        Step::LoadAt(2, Tmp(1), Imm(0)),
        Step::Shr(3, Tmp(2), LEN_SHIFT),
        Step::And(2, Tmp(2), KIND_BITS | 1 << UNIFORM_BIT),
        Step::Guard(
            Cond::Eq,
            Tmp(2),
            Imm(Kind::MutArray as u64 | 1 << UNIFORM_BIT),
        ),
        Step::Set(4, R(idx)),
        Step::Guard(Cond::Lt, Tmp(4), Tmp(3)),
        Step::Add(4, Tmp(4), Imm(UNIFORM_HEADER)),
        Step::StoreAt(Tmp(1), Tmp(4), R(val)),
        Step::Put(dst, Imm(0)),
    ]
}

/// Field `r[idx]` of the constructor in `r[obj]` `= r[val]`, a value whose
/// descriptor is `d`, and `r[dst]` the unit the primitive answers with: what
/// `setField` does, for a **young** constructor of at most
/// [`cut_rt::compact::INLINE_DESCS`] fields.
///
/// `setField` fills in a field a constructor was built with a placeholder
/// in -- tail recursion modulo cons builds `Node l k v _` and then the rest
/// of the tree, where a call would have built the rest first. The cell was
/// made a moment ago, so it is nearly always still in the nursery, and there
/// a store is all there is to do, for the reasons [`element_set_young`]
/// gives: no marker reads the nursery while the program runs, and a young
/// slot is not an old one. One that has been promoted goes to the
/// interpreter, which runs the barriers.
///
/// Unlike an array's, the field's **descriptor** changes -- the placeholder
/// was a unit and this is a reference -- so the four bits that say what the
/// field holds are rewritten too. They are in the second header word, from
/// bit 32, a field to four bits (`crate::object`); a constructor with more
/// fields than fit there keeps the rest elsewhere, and is the interpreter's.
///
/// On a functional red-black tree this was every instruction native code
/// handed back: 84 million of them.
pub fn field_set_young(dst: Reg, obj: Reg, idx: Reg, val: Reg, d: cut_rt::desc::Desc) -> Vec<Step> {
    use Src::{Imm, Reg as R, Tmp};
    let inline = cut_rt::compact::INLINE_DESCS as u64;
    // 1 is where the object is and 4 the index; 0, 2 and 3 are whatever is
    // needed at the time.
    vec![
        Step::Set(0, R(obj)),
        Step::Guard(Cond::Lt, Tmp(0), Imm(crate::old::OLD_BASE as u64)),
        Step::Locate(1, Tmp(0)),
        Step::LoadAt(2, Tmp(1), Imm(0)),
        Step::Shr(3, Tmp(2), LEN_SHIFT),
        Step::And(2, Tmp(2), KIND_BITS | 1 << UNIFORM_BIT),
        Step::Guard(Cond::Eq, Tmp(2), Imm(Kind::Data as u64)),
        Step::Guard(Cond::Lt, Tmp(3), Imm(inline + 1)),
        Step::Set(4, R(idx)),
        Step::Guard(Cond::Lt, Tmp(4), Tmp(3)),
        // Where the field's descriptor is in the second header word:
        // 32 + 4 * idx bits up.
        Step::Add(0, Tmp(4), Tmp(4)),
        Step::Add(0, Tmp(0), Tmp(0)),
        Step::Add(0, Tmp(0), Imm(32)),
        Step::LoadAt(2, Tmp(1), Imm(1)),
        // What it says now, exclusive-or what it is to say, is the bits that
        // differ: put back in place and exclusive-or'd in, they change it.
        Step::ShrBy(3, Tmp(2), Tmp(0)),
        Step::And(3, Tmp(3), DESC_BITS),
        Step::Xor(3, Tmp(3), Imm(d as u64 & DESC_BITS)),
        Step::ShlBy(3, Tmp(3), Tmp(0)),
        Step::Xor(2, Tmp(2), Tmp(3)),
        Step::StoreAt(Tmp(1), Imm(1), Tmp(2)),
        // And the field itself, after the two words of header.
        Step::Add(4, Tmp(4), Imm(2)),
        Step::StoreAt(Tmp(1), Tmp(4), R(val)),
        // `setField` answers unit, whose word is zero.
        Step::Put(dst, Imm(0)),
    ]
}

/// The most temporaries any expansion uses, which is how many scratch
/// registers an architecture has to keep for them.
pub const TEMPORARIES: usize = 5;

/// How many temporaries a run uses, which is what an architecture has to find
/// room for.
pub fn temporaries(steps: &[Step]) -> usize {
    let mut most = 0;
    for s in steps {
        if let Step::Set(t, _)
        | Step::Add(t, _, _)
        | Step::And(t, _, _)
        | Step::Shr(t, _, _)
        | Step::ShrBy(t, _, _)
        | Step::ShlBy(t, _, _)
        | Step::Xor(t, _, _)
        | Step::Load(t, _)
        | Step::Locate(t, _)
        | Step::LoadAt(t, _, _) = s
        {
            most = most.max(*t as usize + 1);
        }
    }
    most
}

/// A run of steps, carried out directly.
///
/// Not for running programs -- the interpreter and the compiled code do that.
/// This is what the tests compare an expansion against, so that a run of steps
/// is checked against the instruction it expands, with no assembler in the way.
pub struct Machine<'h> {
    pub heap: &'h mut Heap,
    pub regs: &'h mut [Word],
    tmps: [Word; 16],
}

impl<'h> Machine<'h> {
    pub fn new(heap: &'h mut Heap, regs: &'h mut [Word]) -> Self {
        Machine {
            heap,
            regs,
            tmps: [0; 16],
        }
    }

    fn read(&self, s: Src) -> Word {
        match s {
            Src::Reg(r) => self.regs[r as usize],
            Src::Tmp(t) => self.tmps[t as usize],
            Src::Imm(w) => w,
        }
    }

    /// Run `steps`. `false` means a guard did not hold and nothing was written
    /// to a register -- the caller should ask the interpreter instead.
    pub fn run(&mut self, steps: &[Step]) -> bool {
        for s in steps {
            match *s {
                Step::Set(t, a) => self.tmps[t as usize] = self.read(a),
                Step::Add(t, a, b) => {
                    self.tmps[t as usize] = self.read(a).wrapping_add(self.read(b))
                }
                Step::And(t, a, m) => self.tmps[t as usize] = self.read(a) & m,
                Step::Shr(t, a, n) => self.tmps[t as usize] = self.read(a) >> n,
                Step::ShrBy(t, a, b) => self.tmps[t as usize] = self.read(a) >> (self.read(b) % 64),
                Step::ShlBy(t, a, b) => self.tmps[t as usize] = self.read(a) << (self.read(b) % 64),
                Step::Xor(t, a, b) => self.tmps[t as usize] = self.read(a) ^ self.read(b),
                Step::Load(t, at) => {
                    self.tmps[t as usize] = self.heap.word_at(self.read(at) as Addr)
                }
                Step::Store(at, v) => {
                    let (at, v) = (self.read(at) as Addr, self.read(v));
                    self.heap.put_word_at(at, v);
                }
                Step::Locate(t, at) => {
                    self.tmps[t as usize] = self.heap.machine_addr(self.read(at) as Addr) as u64
                }
                // Safety: a machine address `Locate` answered, and an offset
                // within the object there -- which is what the guards before
                // the step establish, and what the tests hand it.
                Step::LoadAt(t, base, off) => {
                    let p = (self.read(base) as *const Word).wrapping_add(self.read(off) as usize);
                    self.tmps[t as usize] = unsafe { *p };
                }
                Step::StoreAt(base, off, v) => {
                    let p = (self.read(base) as *mut Word).wrapping_add(self.read(off) as usize);
                    let v = self.read(v);
                    unsafe { *p = v };
                }
                Step::Guard(c, a, b) => {
                    let (x, y) = (self.read(a), self.read(b));
                    let holds = match c {
                        Cond::Eq => x == y,
                        Cond::Ne => x != y,
                        Cond::Lt => x < y,
                        Cond::Le => x <= y,
                        Cond::Gt => x > y,
                        Cond::Ge => x >= y,
                    };
                    if !holds {
                        return false;
                    }
                }
                Step::Put(r, a) => self.regs[r as usize] = self.read(a),
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    /// Run `steps` against a heap, answering the word they put in `r[dst]`, or
    /// `None` if a guard sent the run to the interpreter.
    fn run(heap: &mut Heap, regs: &mut [Word], steps: &[Step], dst: Reg) -> Option<Word> {
        let taken = Machine::new(heap, regs).run(steps);
        taken.then(|| regs[dst as usize])
    }

    // --- small BigInts ---

    use crate::value::{SMALL_MAX, SMALL_MIN, small_value, small_word};

    /// Values at and around every edge: of a small `BigInt`, of the `Int`s
    /// that may stand beside one, of an `Int`.
    const EDGES: [i64; 17] = [
        i64::MIN,
        SMALL_MIN - 1,
        SMALL_MIN,
        SMALL_MIN + 1,
        SMALL_MIN / 2,
        -3,
        -1,
        0,
        1,
        2,
        SMALL_MAX / 2,
        SMALL_MAX / 2 + 1,
        SMALL_MAX - 1,
        SMALL_MAX,
        SMALL_MAX + 1,
        SMALL_MAX + 2,
        i64::MAX,
    ];

    /// A `BigInt` register's word: small where the value fits, and otherwise
    /// an address, as a `BigInt` object's is.
    fn big_word(v: i64) -> Word {
        small_word(v).unwrap_or(1234)
    }

    /// Every pairing of a `BigInt` with a `BigInt`, an `Int` or a literal,
    /// either way round: operands as [`Num`]s over registers 1 and 2, their
    /// values, and the registers.
    fn pairings() -> Vec<(Num, Num, i64, i64, [Word; 3])> {
        let mut out = Vec::new();
        for &x in &EDGES {
            for &y in &EDGES {
                let bb = [0, big_word(x), big_word(y)];
                let bi = [0, big_word(x), y as Word];
                let ib = [0, x as Word, big_word(y)];
                out.push((Num::Big(1), Num::Big(2), x, y, bb));
                out.push((Num::Big(1), Num::Int(2), x, y, bi));
                out.push((Num::Int(1), Num::Big(2), x, y, ib));
                out.push((Num::Big(1), Num::Lit(y), x, y, bi));
                out.push((Num::Lit(x), Num::Big(2), x, y, ib));
            }
        }
        out
    }

    fn fits(v: i128) -> bool {
        (SMALL_MIN as i128..=SMALL_MAX as i128).contains(&v)
    }

    /// Whether the `BigInt` operands of a pairing are small: those the run
    /// may not abandon for.
    fn smalls(x: Num, y: Num, a: i64, b: i64) -> bool {
        let small = |n: Num, v: i64| !matches!(n, Num::Big(_)) || fits(v as i128);
        small(x, a) && small(y, b)
    }

    /// `add` and `sub` answer the word of the sum or difference when it is
    /// small, abandon the run when it is not -- and when an operand is not
    /// small, or an `Int` beside one is too far from zero to add in a word --
    /// and never answer a wrong word.
    #[test]
    fn small_arithmetic_is_the_bigint_arithmetic() {
        let mut heap = Heap::new();
        for (x, y, a, b, regs) in pairings() {
            for (p, sub) in [(cut_rt::Prim::Add, false), (cut_rt::Prim::Sub, true)] {
                let Some(steps) = small(0, p, x, y) else {
                    // Only a literal too far from zero has no expansion.
                    assert!(matches!((x, y), (Num::Lit(_), _) | (_, Num::Lit(_))));
                    continue;
                };
                let want = if sub {
                    a as i128 - b as i128
                } else {
                    a as i128 + b as i128
                };
                let mut regs = regs;
                let got = run(&mut heap, &mut regs, &steps, 0);
                let near =
                    |n: Num, v: i64| matches!(n, Num::Big(_)) || (v as i128).abs() <= 1i128 << 62;
                let eligible = smalls(x, y, a, b) && near(x, a) && near(y, b);
                match got {
                    Some(w) => {
                        assert!(eligible, "{x:?} {p:?} {y:?} of {a}, {b}");
                        assert!(crate::value::is_small(w), "{x:?} {p:?} {y:?}: {w:#x}");
                        assert_eq!(
                            small_value(w) as i128,
                            want,
                            "{x:?} {p:?} {y:?} of {a}, {b}"
                        );
                    }
                    None => assert!(
                        !eligible || !fits(want),
                        "{x:?} {p:?} {y:?} of {a}, {b} abandoned"
                    ),
                }
            }
        }
    }

    /// The comparisons answer a `Bool`'s word, as the interpreter would, for
    /// every pairing whose operands are all small; abandon the run for one
    /// that is not.
    #[test]
    fn small_comparisons_are_the_bigint_comparisons() {
        use cut_rt::Prim;
        let mut heap = Heap::new();
        for (x, y, a, b, regs) in pairings() {
            for p in [Prim::Lt, Prim::Le, Prim::Gt, Prim::Ge, Prim::Eq, Prim::Ne] {
                let want = match p {
                    Prim::Lt => a < b,
                    Prim::Le => a <= b,
                    Prim::Gt => a > b,
                    Prim::Ge => a >= b,
                    Prim::Eq => a == b,
                    _ => a != b,
                };
                let all_small = fits(a as i128) && fits(b as i128);
                let Some(steps) = small(0, p, x, y) else {
                    assert!(!all_small, "{x:?} {p:?} {y:?} has no expansion");
                    continue;
                };
                let mut regs = regs;
                match run(&mut heap, &mut regs, &steps, 0) {
                    Some(w) => {
                        assert!(all_small, "{x:?} {p:?} {y:?} of {a}, {b}");
                        assert_eq!(w, want as Word, "{x:?} {p:?} {y:?} of {a}, {b}");
                    }
                    None => assert!(!all_small, "{x:?} {p:?} {y:?} of {a}, {b} abandoned"),
                }
            }
        }
    }

    /// Two `Int`s are not `BigInt`s: their `add` wraps, and is none of this.
    #[test]
    fn two_ints_have_no_small_bigint_expansion() {
        for p in [cut_rt::Prim::Add, cut_rt::Prim::Sub, cut_rt::Prim::Lt] {
            assert_eq!(small(0, p, Num::Int(1), Num::Int(2)), None);
            assert_eq!(small(0, p, Num::Int(1), Num::Lit(2)), None);
        }
    }

    /// The conversions: `toBig` of an `Int` that fits, `toInt` of a small
    /// `BigInt`; anything else to the interpreter.
    #[test]
    fn small_conversions_are_exact() {
        let mut heap = Heap::new();
        for &v in &EDGES {
            let mut regs = [0, v as Word];
            let got = run(&mut heap, &mut regs, &small_to_big(0, 1), 0);
            assert_eq!(got, small_word(v), "toBig {v}");
            let mut regs = [0, big_word(v)];
            let got = run(&mut heap, &mut regs, &small_to_int(0, 1), 0);
            assert_eq!(got, fits(v as i128).then_some(v as Word), "toInt {v}");
        }
    }

    /// A fused comparison compares the words as the machine compares them --
    /// signed -- after guarding that they are small: the same answer as the
    /// values'.
    #[test]
    fn a_small_branch_compares_words_as_values() {
        for &a in &EDGES {
            for &b in &EDGES {
                let (Some(wa), Some(wb)) = (small_word(a), small_word(b)) else {
                    continue;
                };
                for c in Cond::ALL {
                    let want = match c {
                        Cond::Eq => a == b,
                        Cond::Ne => a != b,
                        Cond::Lt => a < b,
                        Cond::Le => a <= b,
                        Cond::Gt => a > b,
                        Cond::Ge => a >= b,
                    };
                    assert_eq!(c.words(wa, wb), want, "{a} {c:?} {b}");
                }
                let Some(SmallBranch::Words { b: lit, .. }) =
                    small_branch(Cond::Lt, Num::Big(0), Num::Lit(b))
                else {
                    panic!("a word to compare with");
                };
                assert_eq!(lit, Err(wb));
            }
        }
        assert_eq!(
            small_branch(Cond::Lt, Num::Big(0), Num::Lit(SMALL_MAX + 1)),
            None
        );
        assert_eq!(small_branch(Cond::Lt, Num::Int(0), Num::Int(1)), None);
    }

    /// A comparison of a `BigInt` with an `Int` in a register, branched on:
    /// the guards let through what fits, and the test's one guard holds
    /// exactly where the comparison does -- the branch taken where it fails.
    #[test]
    fn a_small_branch_beside_an_int_tests_the_values() {
        let mut heap = Heap::new();
        for (x, y, a, b, regs) in pairings() {
            if !matches!(
                (x, y),
                (Num::Big(_), Num::Int(_)) | (Num::Int(_), Num::Big(_))
            ) {
                continue;
            }
            for c in Cond::ALL {
                let want = match c {
                    Cond::Eq => a == b,
                    Cond::Ne => a != b,
                    Cond::Lt => a < b,
                    Cond::Le => a <= b,
                    Cond::Gt => a > b,
                    Cond::Ge => a >= b,
                };
                let Some(SmallBranch::Test { guards, test }) = small_branch(c, x, y) else {
                    panic!("{x:?} {c:?} {y:?}: no test");
                };
                let mut regs = regs;
                let through = Machine::new(&mut heap, &mut regs).run(&guards);
                assert_eq!(through, fits(a as i128) && fits(b as i128), "{a} {c:?} {b}");
                if through {
                    let held = Machine::new(&mut heap, &mut regs).run(&test);
                    assert_eq!(held, want, "{a} {c:?} {b}");
                }
            }
        }
    }

    /// A mutable array of `n` ints, `i` holding `i * 7`.
    fn ints(heap: &mut Heap, n: usize) -> Addr {
        let fields: Vec<Value> = (0..n).map(|i| Value::Int(i as i64 * 7)).collect();
        heap.reserve(Heap::size_of(Kind::MutArray, n));
        heap.alloc(Kind::MutArray, 0, &fields)
    }

    /// The expansion answers what `Heap::field` answers, for every element.
    ///
    /// This is the whole point of [`Machine`]: the steps are checked against
    /// the thing they are an expansion of, on a real heap, with no assembler
    /// in the way.
    #[test]
    fn an_element_is_what_the_heap_says_it_is() {
        let mut heap = Heap::new();
        let n = 40;
        let a = ints(&mut heap, n);
        let steps = element(2, 0, 1, Kind::MutArray);
        for i in 0..n {
            let mut regs = [a as Word, i as Word, 0];
            let got = run(&mut heap, &mut regs, &steps, 2).expect("inside the array");
            let want = heap.field(a, i).bits();
            assert_eq!(got, want, "element {i}");
        }
    }

    /// A heap whose nursery is too small for the arrays below, so that an
    /// array allocated in it goes straight to the old generation -- which is
    /// what happens to a real one of any size.
    fn old_heap() -> Heap {
        Heap::with_config(
            64,
            crate::heap::GcConfig {
                nursery: 64,
                ..crate::heap::GcConfig::from_env()
            },
        )
    }

    fn in_old(heap: &mut Heap, n: usize) -> Addr {
        let a = ints(heap, n);
        assert!(a >= crate::old::OLD_BASE, "not in the old generation");
        a
    }

    /// The case this was switched off for. An old object is not in the flat
    /// array the nursery is, so reading one used to be the one thing a run of
    /// steps could not do -- and the arrays a matrix multiply is made of are
    /// exactly the ones too big to stay young.
    #[test]
    fn an_element_of_a_promoted_array_is_what_the_heap_says_it_is() {
        let mut heap = old_heap();
        let a = in_old(&mut heap, 64);
        let steps = element(0, 1, 2, Kind::MutArray);
        for i in 0..64u64 {
            let mut regs = [0, a as Word, i];
            assert_eq!(
                run(&mut heap, &mut regs, &steps, 0),
                Some(heap.field(a, i as usize).bits()),
                "element {i}"
            );
        }
    }

    /// An array larger than a block takes several, and they are separate
    /// allocations with nothing contiguous about them -- so the block is
    /// looked up per slot rather than once per object, and an element in the
    /// third block of an array has to come out right.
    #[test]
    fn an_array_of_several_blocks_is_read_a_block_at_a_time() {
        let n = 3 * crate::old::BLOCK;
        let mut heap = old_heap();
        let a = in_old(&mut heap, n);
        let steps = element(0, 1, 2, Kind::MutArray);
        // The first element of each block, and the last of the array.
        for i in [0, crate::old::BLOCK, 2 * crate::old::BLOCK, n - 1] {
            let mut regs = [0, a as Word, i as Word];
            assert_eq!(
                run(&mut heap, &mut regs, &steps, 0),
                Some(heap.field(a, i).bits()),
                "element {i}"
            );
        }
    }

    /// Every byte of a string comes out as `Heap::packed_byte` says, in a
    /// string long enough to span several words and not a whole number of
    /// them; and an index outside it, or a negative one, goes to the
    /// interpreter.
    #[test]
    fn a_string_byte_is_what_the_heap_says_it_is() {
        for mut heap in [Heap::new(), old_heap()] {
            let text = "héllo, wörld -- a string of several words";
            heap.reserve(Heap::packed_slots(text.len()));
            let s = heap.alloc_str(text.as_bytes());
            let steps = string_byte(0, 1, 2);
            for i in 0..text.len() {
                let mut regs = [0, s as Word, i as Word];
                assert_eq!(
                    run(&mut heap, &mut regs, &steps, 0),
                    Some(heap.packed_byte(s, i) as Word),
                    "byte {i}"
                );
            }
            for i in [text.len() as Word, -1i64 as Word] {
                let mut regs = [0, s as Word, i];
                assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "index {i}");
            }
            // Not a string: an array of ints.
            let a = ints(&mut heap, 4);
            let mut regs = [0, a as Word, 0];
            assert_eq!(run(&mut heap, &mut regs, &steps, 0), None);
        }
    }

    /// A code below the surrogates is its character's word; a surrogate, a
    /// code past them and a negative one are the interpreter's to check.
    #[test]
    fn a_character_from_its_code() {
        let mut heap = Heap::new();
        let steps = char_from_code(0, 1);
        for c in ['\0', 'a', 'é', '\u{D7FF}'] {
            let mut regs = [0, c as Word];
            assert_eq!(
                run(&mut heap, &mut regs, &steps, 0),
                Some(Value::Char(c).bits())
            );
        }
        for code in [0xD800, 0x1F600, -1i64 as Word] {
            let mut regs = [0, code];
            assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "code {code}");
        }
    }

    /// A store writes what the heap would have written, and nothing else in
    /// the object moves.
    #[test]
    fn a_written_element_is_what_the_heap_would_have_written() {
        for mut heap in [Heap::new(), old_heap()] {
            let a = ints(&mut heap, 64);
            let steps = element_set(0, 1, 2, 3);
            for i in 0..64u64 {
                let mut regs = [9, a as Word, i, (i as Word) * 1000 + 1];
                assert_eq!(
                    run(&mut heap, &mut regs, &steps, 0),
                    Some(0),
                    "answers unit"
                );
            }
            for i in 0..64 {
                assert_eq!(heap.field(a, i), Value::Int(i as i64 * 1000 + 1));
            }
        }
    }

    /// A young constructor's field is filled in as the heap would have filled
    /// it in -- the value, and what the header says the field now holds --
    /// and nothing else in it moves; one that is old, or has more fields than
    /// the header's second word describes, or an index outside it, is left to
    /// the interpreter.
    #[test]
    fn a_filled_field_is_what_the_heap_would_have_filled() {
        use cut_rt::desc;
        let build = |heap: &mut Heap, n: usize| {
            let inner = ints(heap, 2);
            // An integer, then placeholders: what `trmc` builds.
            let mut fields = vec![Value::Unit; n];
            fields[0] = Value::Int(7);
            heap.reserve(Heap::size_of(Kind::Data, n));
            (heap.alloc(Kind::Data, 3, &fields), inner)
        };
        for n in [1, 3, 8] {
            for i in 0..n {
                let mut heap = Heap::new();
                let (a, inner) = build(&mut heap, n);
                let mut want = Heap::new();
                let (b, inner_b) = build(&mut want, n);
                assert_eq!((a, inner), (b, inner_b), "the two heaps are laid out alike");
                want.set_field(b, i, Value::Obj(inner_b));

                let steps = field_set_young(0, 1, 2, 3, desc::REF);
                let mut regs = [9, a as Word, i as Word, inner as Word];
                assert_eq!(
                    run(&mut heap, &mut regs, &steps, 0),
                    Some(0),
                    "answers unit"
                );
                for k in 0..Heap::size_of(Kind::Data, n) {
                    assert_eq!(
                        heap.word_at(a + k as Addr),
                        want.word_at(b + k as Addr),
                        "word {k} of a constructor of {n}, field {i}"
                    );
                }
                assert_eq!(heap.field(a, i), Value::Obj(inner));
            }
        }
        let steps = field_set_young(0, 1, 2, 3, desc::REF);
        // More fields than the second header word describes.
        let mut heap = Heap::new();
        let (a, inner) = build(&mut heap, 9);
        let mut regs = [9, a as Word, 1, inner as Word];
        assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "nine fields");
        // An index outside it, and a negative one.
        let (a, inner) = build(&mut heap, 3);
        for i in [3, -1i64 as Word] {
            let mut regs = [9, a as Word, i, inner as Word];
            assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "index {i}");
        }
        // Not a constructor: an array.
        let mut regs = [9, inner as Word, 0, inner as Word];
        assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "an array");
        // Old: the barriers are the interpreter's to run.
        let mut heap = old_heap();
        let (a, inner) = build(&mut heap, 3);
        if a >= crate::old::OLD_BASE {
            let mut regs = [9, a as Word, 1, inner as Word];
            assert_eq!(
                run(&mut heap, &mut regs, &steps, 0),
                None,
                "an old constructor"
            );
        }
    }

    /// A cell is written as the heap would have written it, young or old,
    /// where what it holds is not a reference; a reference goes into a young
    /// cell only; and a cell holding something else, or no cell at all, is
    /// the interpreter's.
    #[test]
    fn a_written_cell_is_what_the_heap_would_have_written() {
        use cut_rt::desc;
        for mut heap in [Heap::new(), old_heap()] {
            heap.reserve(Heap::size_of(Kind::Ref, 1));
            let cell = heap.alloc(Kind::Ref, 0, &[Value::Int(1)]);
            let steps = ref_set(0, 1, 2, desc::INT);
            let mut regs = [9, cell as Word, Value::Int(42).bits()];
            assert_eq!(
                run(&mut heap, &mut regs, &steps, 0),
                Some(0),
                "answers unit"
            );
            assert_eq!(heap.field(cell, 0), Value::Int(42));
            // The compiler says a reference, the cell holds an integer.
            let other = ints(&mut heap, 2);
            let steps = ref_set(0, 1, 2, desc::REF);
            let mut regs = [9, cell as Word, other as Word];
            assert_eq!(
                run(&mut heap, &mut regs, &steps, 0),
                None,
                "not what it holds"
            );
            assert_eq!(heap.field(cell, 0), Value::Int(42), "and it is left alone");
            // Not a cell.
            let steps = ref_set(0, 1, 2, desc::INT);
            let mut regs = [9, other as Word, 5];
            assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "an array");
        }
        // A reference: into a young cell, and not into an old one.
        let mut heap = Heap::new();
        let (a, b) = (ints(&mut heap, 2), ints(&mut heap, 3));
        heap.reserve(Heap::size_of(Kind::Ref, 1));
        let cell = heap.alloc(Kind::Ref, 0, &[Value::Obj(a)]);
        let steps = ref_set(0, 1, 2, desc::REF);
        let mut regs = [9, cell as Word, b as Word];
        assert_eq!(run(&mut heap, &mut regs, &steps, 0), Some(0));
        assert_eq!(heap.field(cell, 0), Value::Obj(b));
        let mut heap = old_heap();
        let a = ints(&mut heap, 2);
        heap.reserve(Heap::size_of(Kind::Ref, 1));
        let cell = heap.alloc(Kind::Ref, 0, &[Value::Obj(a)]);
        if cell >= crate::old::OLD_BASE {
            let mut regs = [9, cell as Word, a as Word];
            assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "an old cell");
        }
    }

    /// An array of references is the case a bare store may not take: the
    /// collector follows those fields, so overwriting one needs the barriers
    /// the interpreter runs and a step does not.
    #[test]
    fn an_array_of_references_is_left_to_the_interpreter() {
        let mut heap = Heap::new();
        let inner = ints(&mut heap, 2);
        let fields = vec![Value::Obj(inner); 4];
        heap.reserve(Heap::size_of(Kind::MutArray, 4));
        let a = heap.alloc(Kind::MutArray, 0, &fields);
        let steps = element_set(0, 1, 2, 3);
        let mut regs = [9, a as Word, 1, inner as Word];
        assert_eq!(run(&mut heap, &mut regs, &steps, 0), None, "gives up");
    }

    /// An index outside the array abandons the run rather than reading
    /// something else. A negative index is a very large unsigned one, which is
    /// why the guard is unsigned and why this covers both.
    #[test]
    fn an_index_outside_the_array_gives_up() {
        let mut heap = Heap::new();
        let n = 8;
        let a = ints(&mut heap, n);
        let steps = element(2, 0, 1, Kind::MutArray);
        for i in [n as i64, n as i64 + 1, 1_000_000, -1, -1000, i64::MIN] {
            let mut regs = [a as Word, i as Word, 0xDEAD];
            assert_eq!(run(&mut heap, &mut regs, &steps, 2), None, "index {i}");
            assert_eq!(regs[2], 0xDEAD, "nothing written for index {i}");
        }
    }

    /// The kind guard is exact. A `Kind::Array` is not a `Kind::MutArray`, and
    /// the run that expects one gives up rather than reading the other.
    #[test]
    fn another_kind_gives_up() {
        let mut heap = Heap::new();
        let n = 4;
        let mutable = ints(&mut heap, n);
        heap.reserve(Heap::size_of(Kind::Array, n));
        let frozen = heap.alloc(Kind::Array, 0, &[Value::Int(1); 4]);

        let want_mut = element(2, 0, 1, Kind::MutArray);
        let want_arr = element(2, 0, 1, Kind::Array);
        let mut regs = [frozen as Word, 0, 0];
        assert_eq!(run(&mut heap, &mut regs, &want_mut, 2), None);
        let mut regs = [mutable as Word, 0, 0];
        assert_eq!(run(&mut heap, &mut regs, &want_arr, 2), None);

        // And each reads its own.
        let mut regs = [frozen as Word, 0, 0];
        assert!(run(&mut heap, &mut regs, &want_arr, 2).is_some());
        let mut regs = [mutable as Word, 0, 0];
        assert!(run(&mut heap, &mut regs, &want_mut, 2).is_some());
    }

    /// A string keeps eight elements to a word, so it is not the shape a step
    /// reads however uniform its descriptor is. The kind guard catches it.
    #[test]
    fn a_packed_array_gives_up() {
        let mut heap = Heap::new();
        heap.reserve(64);
        let s = heap.alloc_bytes(b"abcdefghij");
        let steps = element(2, 0, 1, Kind::Array);
        let mut regs = [s as Word, 0, 0xDEAD];
        assert_eq!(run(&mut heap, &mut regs, &steps, 2), None);
        assert_eq!(regs[2], 0xDEAD);
    }

    /// Whatever the expansion is, an architecture has to know how many
    /// temporaries to find room for, and they are numbered from zero.
    #[test]
    fn a_run_says_how_many_temporaries_it_needs() {
        let steps = element(2, 0, 1, Kind::MutArray);
        let most = temporaries(&steps);
        assert!(most > 0 && most <= TEMPORARIES, "{most}");
        for s in &steps {
            if let Step::Set(t, _) | Step::Load(t, _) = s {
                assert!((*t as usize) < most);
            }
        }
    }

    /// Descriptors are the collector's business, not a step's: a step moves
    /// bits. This holds the expansion to that -- an array of addresses reads
    /// back the same bits as an array of integers does.
    #[test]
    fn a_step_moves_bits_and_does_not_read_them() {
        let mut heap = Heap::new();
        let inner = ints(&mut heap, 2);
        heap.reserve(Heap::size_of(Kind::MutArray, 3));
        let refs = heap.alloc(Kind::MutArray, 0, &[Value::Obj(inner); 3]);

        let steps = element(2, 0, 1, Kind::MutArray);
        let mut regs = [refs as Word, 1, 0];
        let got = run(&mut heap, &mut regs, &steps, 2).expect("inside");
        assert_eq!(got, inner as Word, "the address, as bits");
    }
}
