//! The register forms of a union result: what a `lin-runtime` function declared `Scalar | Null` or
//! `Scalar | Error` returns (`lin_ir::repr::has_pair_abi`), laid out as codegen's `{ i1, i64 }` and
//! `{ i8, i64 }`.

use crate::tagged::{TaggedVal, TAG_INT32, TAG_INT64, TAG_NULL};

/// `Scalar | Null`: `value` holds the scalar's bits (integers widened by their sign, floats as `f64`).
#[repr(C)]
pub struct Nullable {
    pub is_null: bool,
    pub value: u64,
}

impl Nullable {
    pub const NULL: Nullable = Nullable { is_null: true, value: 0 };

    #[inline(always)]
    pub fn some(value: u64) -> Nullable {
        Nullable { is_null: false, value }
    }

    /// The pair for an owned box holding an integer, or for a null pointer. Frees the box.
    ///
    /// # Safety
    /// `boxed` is null or a box this call owns.
    pub unsafe fn from_box(boxed: *mut u8) -> Nullable {
        if boxed.is_null() {
            return Nullable::NULL;
        }
        let t = &*(boxed as *const TaggedVal);
        let pair = Nullable { is_null: t.tag == TAG_NULL, value: t.payload };
        crate::tagged::lin_tagged_free_box(boxed);
        pair
    }
}

/// `Scalar | Object`: `tag` is the scalar's value tag or the object's box tag, and the pair owns the
/// object's reference.
#[repr(C)]
pub struct Tagged {
    pub tag: u8,
    pub payload: u64,
}

impl Tagged {
    /// The pair for an owned box, whose integer arm takes the tag `scalar`. Frees the box.
    ///
    /// # Safety
    /// `boxed` is a box this call owns.
    pub unsafe fn from_box(boxed: *mut u8, scalar: u8) -> Tagged {
        let t = &*(boxed as *const TaggedVal);
        let tag = if t.tag == TAG_INT32 || t.tag == TAG_INT64 { scalar } else { t.tag };
        let pair = Tagged { tag, payload: t.payload };
        crate::tagged::lin_tagged_free_box(boxed);
        pair
    }
}
