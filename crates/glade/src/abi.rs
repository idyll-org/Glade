//! The boundary with native code: what code compiled from bytecode calls, and
//! how the machine runs it.
//!
//! # The model
//!
//! Native code replaces the interpreter a *block* at a time. A block is the
//! code starting at a pc that control enters from elsewhere -- a method's
//! entry, a definition, the target of a jump -- together with every instruction
//! reachable from there without leaving: falling through, and taking a
//! conditional branch. A block's native function runs from its pc until
//! control leaves -- an invoke, a jump, a halt, a failure, or a thread
//! operation the scheduler has to carry out -- sets the pc, and returns.
//! [`crate::Vm::advance`] then enters whatever is at the new pc: another native
//! block, or the interpreter, a single instruction at a time, where there is
//! none. So native and interpreted code mix freely, and every thread, the
//! collector and the scheduler go on working exactly as they do for bytecode.
//!
//! # What native code may do
//!
//! Everything the machine's state is, it reaches through the `*mut Vm` it is
//! handed: the registers, and the instructions it calls back to run. It holds
//! no [`crate::Value`] of its own across a call back into the machine, since a
//! call may collect and move what an address named; the registers are the
//! roots, as they are for the interpreter.
//!
//! A block function's status says why it returned:
//!
//! | status | meaning |
//! |---|---|
//! | [`JUMPED`] | control left the block; the pc says where |
//! | [`HALTED`] | the program finished; the value is in the machine |
//! | [`FAILED`] | it failed; the error is in the machine |
//! | [`REQUESTED`] | a thread operation is waiting for the scheduler |

use std::ffi::c_void;

use glade_bytecode::Pc;

use crate::value::Value;
use crate::vm::{Error, Vm};

/// A block's native code. Its argument is the machine, as `*mut Vm`.
///
/// On x86-64 the System V convention on every platform, Windows included: the
/// code generator has one encoding of a call and a return, and Rust calls a
/// `sysv64` function from Windows as readily as from Linux. Windows' own
/// convention would mean a second prologue, other argument registers, shadow
/// space and more saved registers, for no difference anyone could observe.
#[cfg(target_arch = "x86_64")]
pub type NativeFn = unsafe extern "sysv64" fn(vm: *mut c_void) -> u32;
#[cfg(not(target_arch = "x86_64"))]
pub type NativeFn = unsafe extern "C" fn(vm: *mut c_void) -> u32;

/// What native code calls to have the interpreter do an instruction: see
/// [`glade_exec`]. In the same convention as [`NativeFn`], for the same reason.
#[cfg(target_arch = "x86_64")]
pub type ExecFn = unsafe extern "sysv64" fn(vm: *mut c_void, pc: u32) -> u32;
#[cfg(not(target_arch = "x86_64"))]
pub type ExecFn = unsafe extern "C" fn(vm: *mut c_void, pc: u32) -> u32;

/// An instruction finished and control falls through to the next.
pub const CONTINUE: u32 = 0;
/// Control went elsewhere: a branch was taken, or a jump or an invoke set the pc.
pub const JUMPED: u32 = 1;
pub const HALTED: u32 = 2;
pub const FAILED: u32 = 3;
pub const REQUESTED: u32 = 4;

/// Run the instruction at `pc`, the way the interpreter would, and say what
/// became of control: [`CONTINUE`] if it falls through to `pc + 1`, or a status
/// native code returns with.
///
/// # Safety
///
/// `vm` must be the machine the calling native code was entered with.
#[cfg(target_arch = "x86_64")]
pub unsafe extern "sysv64" fn glade_exec(vm: *mut c_void, pc: u32) -> u32 {
    // Safety: passed on as it came.
    unsafe { exec(vm, pc) }
}

/// [`glade_exec`], in the platform's C convention where that is the one.
///
/// # Safety
///
/// As [`glade_exec`].
#[cfg(not(target_arch = "x86_64"))]
pub unsafe extern "C" fn glade_exec(vm: *mut c_void, pc: u32) -> u32 {
    // Safety: passed on as it came.
    unsafe { exec(vm, pc) }
}

/// # Safety
///
/// As [`glade_exec`].
unsafe fn exec(vm: *mut c_void, pc: u32) -> u32 {
    // Safety: native code only ever passes back the machine it was entered
    // with, and holds no other reference to it.
    let vm = unsafe { &mut *(vm as *mut Vm<'static>) };
    let Some(&i) = vm.program.code.get(pc as usize) else {
        vm.failure = Some(Error {
            msg: format!("pc {pc} is outside the program"),
        });
        return FAILED;
    };
    let next = pc as usize + 1;
    vm.at = pc as usize;
    vm.pc = next;
    vm.steps += 1;
    traps::note(pc, i.op);
    let status = vm.exec(i);
    // Whatever the instruction did to the heap, native code reads it through
    // the block tables next: see `Heap::publish_tables`.
    vm.heap.publish_tables();
    match status {
        Err(e) => {
            vm.failure = Some(e);
            FAILED
        }
        Ok(Some(v)) => {
            vm.halted = Some(v);
            HALTED
        }
        Ok(None) if vm.request.is_some() => REQUESTED,
        Ok(None) if vm.pc != next => JUMPED,
        Ok(None) => CONTINUE,
    }
}

/// Enter the native block `f` at the machine's pc, and run it until it leaves.
pub(crate) fn enter(vm: &mut Vm, f: NativeFn) -> Result<Option<Value>, Error> {
    vm.heap.publish_tables();
    // Safety: `f` was compiled from this machine's program, and gets the
    // machine exclusively for the call.
    let status = unsafe { f(vm as *mut Vm as *mut c_void) };
    match status {
        HALTED => Ok(Some(vm.halted.take().unwrap_or(Value::Unit))),
        FAILED => Err(vm.failure.take().unwrap_or_else(|| Error {
            msg: "native code failed without saying why".into(),
        })),
        _ => Ok(None),
    }
}

/// The entry pcs a program's native code is compiled for: every block control
/// can enter from elsewhere.
pub fn block_entries(program: &glade_bytecode::Program) -> Vec<Pc> {
    use glade_bytecode::Op;
    let mut entries: Vec<Pc> = program.entries.clone();
    entries.extend(program.entry);
    for m in &program.methods {
        entries.extend(m.iter().copied());
    }
    for i in &program.code {
        // A jump's target, and a conditional branch's: native code that takes
        // a branch out of its own function returns, and the machine enters
        // whatever is there.
        if matches!(
            i.op,
            Op::Jump
                | Op::JumpUnless
                | Op::JumpUnlessTag
                | Op::JumpUnlessPrim
                | Op::JumpUnlessPrimK
                | Op::BrI
                | Op::BrIK
                | Op::BrF
        ) {
            entries.push(i.imm);
        }
    }
    entries.retain(|pc| (*pc as usize) < program.code.len());
    entries.sort_unstable();
    entries.dedup();
    entries
}

/// Which instructions native code hands to the interpreter, and how often:
/// what to compile next, measured rather than guessed. On with `IDYLL_TRAPS`
/// in the environment, and printed when an ahead-of-time program finishes.
pub mod traps {
    use glade_bytecode::{Op, Pc};
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    static ON: OnceLock<bool> = OnceLock::new();
    static COUNTS: Mutex<Option<HashMap<(Pc, u8), u64>>> = Mutex::new(None);

    pub fn on() -> bool {
        *ON.get_or_init(|| std::env::var_os("IDYLL_TRAPS").is_some())
    }

    #[inline]
    pub fn note(pc: u32, op: Op) {
        if !on() {
            return;
        }
        let mut g = COUNTS.lock().unwrap_or_else(|p| p.into_inner());
        *g.get_or_insert_with(HashMap::new)
            .entry((pc as Pc, op as u8))
            .or_insert(0) += 1;
    }

    /// The counts so far, largest first.
    pub fn report() -> Vec<((Pc, Option<Op>), u64)> {
        let g = COUNTS.lock().unwrap_or_else(|p| p.into_inner());
        let mut v: Vec<_> = g
            .as_ref()
            .map(|m| {
                m.iter()
                    .map(|((pc, op), c)| ((*pc, Op::from_byte(*op)), *c))
                    .collect()
            })
            .unwrap_or_default();
        v.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        v
    }
}
