//! What an element of a typed container, or a field of a record, may be, for the stores made through
//! an `AnyVal` name (issue #1082). Codegen emits these as constants and `lin-runtime` reads them.

/// The kinds of value a [`Shape`] accepts.
pub const NULL: u32 = 1;
pub const BOOL: u32 = 2;
pub const INT: u32 = 4;
pub const FLOAT: u32 = 8;
pub const STRING: u32 = 16;
pub const LIST: u32 = 32;
pub const OBJECT: u32 = 64;
pub const FUNCTION: u32 = 128;
/// The type has parts a [`Shape`] cannot state, so it proves nothing about what a container holds.
/// Stores are not narrowed by it.
pub const UNDESCRIBED: u32 = 256;
/// With [`UNDESCRIBED`]: a tuple or recursive type, inside which a container that states no shape
/// may still have a typed owner. Without it, a choice between records, lists or maps, where one that
/// states no shape has none.
pub const OPAQUE: u32 = 512;
/// The shape is a tuple's own. Its storage may still be repacked as its members allow.
pub const TUPLE: u32 = 1024;
/// Only particular strings or numbers are accepted, which the other bits cannot state: a container
/// is within such a shape only where it was declared with that very type.
pub const LITERAL: u32 = 2048;
/// The type refers to itself here, so the shape does not state it: a value is checked whole against
/// [`Shape::schema`], and stored as it is.
pub const RECURSIVE: u32 = 4096;

/// A number of any kind: a whole decimal may go into an integer, and any integer into a decimal.
pub const NUMBER: u32 = INT | FLOAT;

/// A null `Shape` pointer accepts anything.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Shape {
    pub accepts: u32,
    /// The type tag of the one numeric type accepted, or 0 when there is none or several.
    pub number: u32,
    /// The element shape of an accepted list.
    pub list: *const Shape,
    /// The value shape of an accepted map.
    pub map: *const Shape,
    /// The named descriptor of an accepted record.
    pub record: *const u8,
    /// A hash of the type the shape is of, or 0: shapes with the same hash are of one type, also
    /// where the other fields cannot state it.
    pub id: u64,
    /// The declared slots of a tuple, or of a record held as a map, or null.
    pub slots: *const Slots,
    /// The `fromJson` descriptor of a union of records, which the other fields cannot state, or null.
    pub schema: *const u8,
    /// With [`RECURSIVE`]: the named descriptor of the one record the type accepts, or null. A record
    /// that carries it is of the type already.
    pub own: *const u8,
    /// The named descriptors, ended by a null, of those records of a union of several whose fields are all
    /// numbers, Booleans or strings, or null. A record that carries one is of the type already.
    pub members: *const *const u8,
}

#[repr(C)]
pub struct Slots {
    pub count: usize,
    pub slots: *const Slot,
}

/// One position of a tuple or field of a record.
#[repr(C)]
pub struct Slot {
    /// The field's name as a `LinString`, or null in a tuple.
    pub key: *const u8,
    pub shape: *const Shape,
}
