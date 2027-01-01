//! Runtime values.
//!
//! What the machine stores is a [`Word`]: a register holds one, and so does
//! every field of every object. A `Value` is a word *with what it is* -- the
//! form the primitives, `show` and the natives work in -- made from a word and
//! a descriptor ([`Value::from_bits`]) and back ([`Value::bits`]) where the
//! compiler or an object header says what the word is.
//!
//! A `Value` is `Copy`, and copying one never touches the heap. Everything
//! with a payload is an [`Addr`], an index into [`crate::heap::Heap`], and the
//! collector is what decides when the thing at that address goes away.
//!
//! That is the whole difference from the reference interpreter (`cut::interp`), which reference-counts. Two
//! problems went away with the `Rc`s:
//!
//! * **Dropping is not recursive any more.** A `Cons` chain of a million
//!   elements used to unwind a million `Drop`s and overflow the stack, which is
//!   why the CEK's constructor payload has a hand-written iterative `Drop`.
//!   Nothing here has a destructor at all.
//! * **Cycles are collectable.** Reference counting cannot free a resumption
//!   that closes over a handler that holds the resumption; a copying collector
//!   never sees the question.
//!
//! What it costs is that a `Value` only means something *next to its heap*.

use cut_intern::InternedString;
use cut_rt::desc::Desc;
use cut_rt::num::Width;

/// One machine word: what a heap slot holds.
pub type Word = u64;

/// An index into the heap's slot array. Not a pointer: the collector moves
/// objects, and every live `Addr` is rewritten when it does.
pub type Addr = u32;

/// # Small `BigInt`s
///
/// A big integer -- a value of representation `ptr` that the numeric
/// primitives treat as unbounded -- whose value fits 63 bits is not an object:
/// its word is the value itself, biased by [`SMALL_BIAS`]. Every word that is
/// an address is below 2^32, so a word with its top bit set is never one, and
/// the value `v` of such a word is exactly the one with `v + SMALL_BIAS` as
/// its bits, for `v` in [`SMALL_MIN`]`..=`[`SMALL_MAX`]:
///
/// ```text
///   word  = v + 0xC000_0000_0000_0000 (wrapping)      v in -2^62 .. 2^62
///         in 0x8000_0000_0000_0000 ..= 0xFFFF_FFFF_FFFF_FFFF
/// ```
///
/// So a `BigInt` needs no allocation until it outgrows 63 bits, and every
/// number has exactly one representation: a value that fits is always held
/// small, and a `BigInt` object always holds one that does not. Equality of
/// two small ones is equality of their words, and order is the order of their
/// words -- unsigned, or signed, since they all have the top bit set -- which
/// is what lets native code compare them with one instruction.
///
/// The bias makes the arithmetic cheap too. `wa + wb - SMALL_BIAS` is the
/// word of `va + vb`, and it is a small `BigInt`'s word -- top bit set --
/// exactly when the sum fits: one that does not lands below 2^63. See
/// [`small_add`].
///
/// A small `BigInt` is still a `ptr` as far as descriptors go, so anything
/// that reads a word described as a reference and wants the address in it
/// asks [`ref_addr`] first: the collector, the compactor, the parcels threads
/// pass. As a [`Value`] it is [`Value::SmallBig`], never a [`Value::Obj`].
pub const SMALL_BIAS: Word = 0xC000_0000_0000_0000;
/// The smallest value a small `BigInt` holds: -2^62.
pub const SMALL_MIN: i64 = -(1 << 62);
/// The largest: 2^62 - 1.
pub const SMALL_MAX: i64 = (1 << 62) - 1;
/// The top bit, which every small `BigInt`'s word has and no address does.
pub const SMALL_TAG: Word = 1 << 63;

/// Is a word described as a reference a small `BigInt` rather than an address?
#[inline(always)]
pub const fn is_small(w: Word) -> bool {
    w >= SMALL_TAG
}

/// The address a word described as a reference holds, or `None` if it is a
/// small `BigInt`.
#[inline(always)]
pub const fn ref_addr(w: Word) -> Option<Addr> {
    if is_small(w) { None } else { Some(w as Addr) }
}

/// The word of the small `BigInt` `v`, if `v` is small enough to be one.
#[inline(always)]
pub const fn small_word(v: i64) -> Option<Word> {
    if v >= SMALL_MIN && v <= SMALL_MAX {
        Some((v as Word).wrapping_add(SMALL_BIAS))
    } else {
        None
    }
}

/// The value of a small `BigInt`'s word.
#[inline(always)]
pub const fn small_value(w: Word) -> i64 {
    debug_assert!(is_small(w));
    w.wrapping_sub(SMALL_BIAS) as i64
}

/// `a + b` for two small `BigInt`s' words, if the sum is small too.
#[inline(always)]
pub const fn small_add(a: Word, b: Word) -> Option<Word> {
    let w = a.wrapping_add(b).wrapping_sub(SMALL_BIAS);
    if is_small(w) { Some(w) } else { None }
}

/// `a - b` for two small `BigInt`s' words, if the difference is small too.
#[inline(always)]
pub const fn small_sub(a: Word, b: Word) -> Option<Word> {
    let w = a.wrapping_sub(b).wrapping_add(SMALL_BIAS);
    if is_small(w) { Some(w) } else { None }
}

/// # Layout
///
/// Fixed, for native code that is handed one: `repr(u8)` makes the variant's
/// number the first byte, and each variant's fields follow at their C offsets
/// -- see [`layout`]. 16 bytes whatever the variant. Registers and fields are
/// not `Value`s but [`Word`]s.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(u8)]
pub enum Value {
    Unit = layout::UNIT,
    Bool(bool) = layout::BOOL,
    Int(i64) = layout::INT,
    /// A sized integer -- its width and its bits, masked to it. Immediate like
    /// an `Int`, so it lives in a register or a field with no allocation.
    Word(cut_rt::num::Width, u64) = layout::WORD,
    Float(f64) = layout::FLOAT,
    Float32(f32) = layout::FLOAT32,
    Char(char) = layout::CHAR,
    /// An interned name: a record's label, or the key an effect operation is
    /// dispatched on. Not a `String`, which is an object on the heap -- see
    /// [`crate::heap::Kind::Str`]. There are only as many of these as the
    /// program's source names, so keeping them for the life of the process
    /// costs nothing that grows.
    Str(InternedString) = layout::STR,
    Obj(Addr) = layout::OBJ,
    /// A `BigInt` whose value fits 63 bits, held in its word rather than as an
    /// object -- see [`SMALL_BIAS`]. Its descriptor is a reference's, since
    /// that is its representation, but it is no address. The value is always
    /// in [`SMALL_MIN`]`..=`[`SMALL_MAX`]; one outside that range is a
    /// `BigInt` object.
    SmallBig(i64) = layout::SMALL_BIG,
}

/// Where a [`Value`]'s parts are, for code that reads them as bytes.
pub mod layout {
    /// The variant, as its first byte.
    pub const TAG: usize = 0;
    pub const UNIT: u8 = 0;
    pub const BOOL: u8 = 1;
    pub const INT: u8 = 2;
    pub const WORD: u8 = 3;
    pub const FLOAT: u8 = 4;
    pub const FLOAT32: u8 = 5;
    pub const CHAR: u8 = 6;
    pub const STR: u8 = 7;
    pub const OBJ: u8 = 8;
    pub const SMALL_BIG: u8 = 9;
    /// A `Bool`'s byte, and a `Word`'s width.
    pub const BYTE: usize = 1;
    /// A `Float32`, a `Char`, a `Str`'s key and an `Obj`'s address: 32 bits.
    pub const HALF: usize = 4;
    /// An `Int`, a `Float`, a `Word`'s bits and a small `BigInt`'s value: 64
    /// bits.
    pub const WIDE: usize = 8;
    pub const SIZE: usize = 16;
}

impl Value {
    pub fn addr(self) -> Option<Addr> {
        match self {
            Value::Obj(a) => Some(a),
            _ => None,
        }
    }

    /// The descriptor of this value's representation -- see
    /// [`cut_rt::desc`]. What a heap object records for each field, so
    /// that the field can be one word.
    pub fn desc(self) -> Desc {
        use cut_rt::desc;
        match self {
            Value::Unit => desc::UNIT,
            Value::Bool(_) => desc::BOOL,
            Value::Int(_) => desc::INT,
            Value::Word(w, _) => desc::word(w),
            Value::Float(_) => desc::FLOAT,
            Value::Float32(_) => desc::FLOAT32,
            Value::Char(_) => desc::CHAR,
            Value::Str(_) => desc::STR,
            Value::Obj(_) | Value::SmallBig(_) => desc::REF,
        }
    }

    /// The `BigInt` `v`, held small: `None` if it does not fit, and has to be
    /// an object.
    #[inline]
    pub fn small_big(v: i64) -> Option<Value> {
        small_word(v).map(|_| Value::SmallBig(v))
    }

    /// The value as one word, with what it is left to its descriptor.
    #[inline]
    pub fn bits(self) -> Word {
        match self {
            Value::Unit => 0,
            Value::Bool(b) => b as Word,
            Value::Int(n) => n as Word,
            Value::Word(_, bits) => bits,
            Value::Float(x) => x.to_bits(),
            Value::Float32(x) => x.to_bits() as Word,
            Value::Char(c) => c as Word,
            Value::Str(s) => s.to_raw() as Word,
            Value::Obj(a) => a as Word,
            Value::SmallBig(v) => {
                debug_assert!(
                    (SMALL_MIN..=SMALL_MAX).contains(&v),
                    "a small BigInt of {v}"
                );
                (v as Word).wrapping_add(SMALL_BIAS)
            }
        }
    }

    /// The value word `w` is, as descriptor `d` says. [`Value::bits`] undone.
    #[inline]
    pub fn from_bits(w: Word, d: Desc) -> Value {
        use cut_rt::desc;
        match d {
            desc::REF if is_small(w) => Value::SmallBig(small_value(w)),
            desc::REF => Value::Obj(w as Addr),
            desc::INT => Value::Int(w as i64),
            desc::FLOAT => Value::Float(f64::from_bits(w)),
            desc::STR => Value::Str(
                InternedString::from_raw(w as u32).expect("a string's word is an interned key"),
            ),
            desc::UNIT => Value::Unit,
            desc::BOOL => Value::Bool(w != 0),
            desc::CHAR => Value::Char(char::from_u32(w as u32).expect("a character's word")),
            desc::FLOAT32 => Value::Float32(f32::from_bits(w as u32)),
            d if (desc::WORD..desc::WORD + Width::ALL.len() as Desc).contains(&d) => {
                Value::Word(Width::ALL[(d - desc::WORD) as usize], w)
            }
            d => panic!("a word described as {}, which says nothing", desc::name(d)),
        }
    }

    /// A short tag for introspection — what a register dump shows per slot.
    pub fn kind(self) -> &'static str {
        match self {
            Value::Unit => "()",
            Value::Bool(_) => "Bool",
            Value::Int(_) => "Int",
            Value::Word(w, _) => w.name(),
            Value::Float(_) => "Float",
            Value::Float32(_) => "Float32",
            Value::Char(_) => "Char",
            Value::Str(_) => "String",
            Value::Obj(_) => "object",
            Value::SmallBig(_) => "BigInt",
        }
    }
}

#[cfg(test)]
mod words {
    use super::*;

    #[test]
    fn a_value_is_its_word_and_its_descriptor() {
        for v in [
            Value::Unit,
            Value::Bool(true),
            Value::Int(-5),
            Value::Word(Width::I8, 0xFF),
            Value::Float(-0.5),
            Value::Float32(3.25),
            Value::Char('λ'),
            Value::Str("hello".into()),
            Value::Obj(1234),
            Value::SmallBig(0),
            Value::SmallBig(-1),
            Value::SmallBig(SMALL_MIN),
            Value::SmallBig(SMALL_MAX),
        ] {
            assert_eq!(Value::from_bits(v.bits(), v.desc()), v);
        }
    }

    /// No address is ever taken for a small `BigInt`, and no small `BigInt`
    /// for an address: the highest address there is stays below the top bit.
    #[test]
    fn a_small_bigint_is_never_an_address() {
        assert_eq!(ref_addr(u32::MAX as Word), Some(u32::MAX));
        for v in [0, 1, -1, SMALL_MIN, SMALL_MAX, 12345, -(1 << 40)] {
            let w = small_word(v).unwrap();
            assert!(is_small(w));
            assert_eq!(ref_addr(w), None);
            assert_eq!(small_value(w), v);
            assert_eq!(Value::from_bits(w, cut_rt::desc::REF), Value::SmallBig(v));
            assert_eq!(Value::SmallBig(v).addr(), None);
        }
        assert_eq!(small_word(SMALL_MAX + 1), None);
        assert_eq!(small_word(SMALL_MIN - 1), None);
        assert_eq!(small_word(i64::MAX), None);
        assert_eq!(small_word(i64::MIN), None);
    }

    /// Order of small `BigInt`s is the order of their words, unsigned and
    /// signed alike.
    #[test]
    fn small_bigints_order_as_their_words() {
        let vs = [
            SMALL_MIN,
            SMALL_MIN + 1,
            -2,
            -1,
            0,
            1,
            2,
            SMALL_MAX - 1,
            SMALL_MAX,
        ];
        for &a in &vs {
            for &b in &vs {
                let (wa, wb) = (small_word(a).unwrap(), small_word(b).unwrap());
                assert_eq!(a.cmp(&b), wa.cmp(&wb), "{a} against {b}");
                assert_eq!(a.cmp(&b), (wa as i64).cmp(&(wb as i64)), "{a} against {b}");
            }
        }
    }

    /// The biased sum and difference are right wherever they fit, and say so
    /// exactly when they do not -- at either end, and far past it.
    #[test]
    fn small_arithmetic_is_checked_at_both_ends() {
        let vs = [
            SMALL_MIN,
            SMALL_MIN + 1,
            SMALL_MIN / 2,
            SMALL_MIN / 2 - 1,
            -3,
            -1,
            0,
            1,
            3,
            SMALL_MAX / 2,
            SMALL_MAX / 2 + 1,
            SMALL_MAX - 1,
            SMALL_MAX,
        ];
        for &a in &vs {
            for &b in &vs {
                let (wa, wb) = (small_word(a).unwrap(), small_word(b).unwrap());
                assert_eq!(small_add(wa, wb), small_word(a + b), "{a} + {b}");
                assert_eq!(small_sub(wa, wb), small_word(a - b), "{a} - {b}");
                if let Some(w) = small_add(wa, wb) {
                    assert_eq!(small_value(w), a + b);
                }
            }
        }
    }
}

#[cfg(test)]
mod size {
    /// Still two words with the sized numbers in it: everything the machine
    /// copies, it copies by value.
    #[test]
    fn a_value_is_sixteen_bytes() {
        assert_eq!(std::mem::size_of::<super::Value>(), super::layout::SIZE);
    }

    /// What native code assumes about where things are, checked against what
    /// the compiler actually did.
    #[test]
    fn the_layout_is_where_native_code_looks() {
        use super::{Value, layout::*};
        use cut_rt::num::Width;
        let bytes = |v: Value| -> [u8; 16] {
            // Safety: a `Value` is 16 bytes of plain data.
            unsafe { std::mem::transmute(v) }
        };
        let at8 = |b: [u8; 16]| u64::from_le_bytes(b[WIDE..WIDE + 8].try_into().unwrap());
        let at4 = |b: [u8; 16]| u32::from_le_bytes(b[HALF..HALF + 4].try_into().unwrap());
        assert_eq!(bytes(Value::Unit)[TAG], UNIT);
        let b = bytes(Value::Bool(true));
        assert_eq!((b[TAG], b[BYTE]), (BOOL, 1));
        let b = bytes(Value::Int(-2));
        assert_eq!((b[TAG], at8(b)), (INT, (-2i64) as u64));
        let b = bytes(Value::Word(Width::U16, 0xBEEF));
        assert_eq!((b[TAG], b[BYTE], at8(b)), (WORD, Width::U16 as u8, 0xBEEF));
        let b = bytes(Value::Float(1.5));
        assert_eq!((b[TAG], at8(b)), (FLOAT, 1.5f64.to_bits()));
        let b = bytes(Value::Float32(2.5));
        assert_eq!((b[TAG], at4(b)), (FLOAT32, 2.5f32.to_bits()));
        let b = bytes(Value::Char('λ'));
        assert_eq!((b[TAG], at4(b)), (CHAR, 'λ' as u32));
        let b = bytes(Value::Obj(77));
        assert_eq!((b[TAG], at4(b)), (OBJ, 77));
        assert_eq!(bytes(Value::Str("x".into()))[TAG], STR);
        let b = bytes(Value::SmallBig(-7));
        assert_eq!((b[TAG], at8(b)), (SMALL_BIG, (-7i64) as u64));
    }
}
