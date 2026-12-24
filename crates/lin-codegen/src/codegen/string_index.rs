//! Indexing a string by code point, with the all-ASCII case emitted inline.
//!
//! When the cached hash word says the string is all ASCII (see `lin_common::hash`) and the index is
//! in range, the code point index is the byte index. Anything else (a negative or out-of-range index,
//! a non-ASCII string, a word not yet computed) goes to the runtime function. The word is a plain
//! load: the runtime only ever stores the same pure-function value with a relaxed atomic, so a racing
//! read sees either 0 (the runtime path) or the final word.

use inkwell::types::BasicType;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, IntValue};
use inkwell::{AddressSpace, IntPredicate};

use super::builder_ext::BuilderExt;
use super::Codegen;

/// What a read of one code point yields.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CharRead {
    /// Its value, `lin_string_char_code`.
    Code,
    /// The one-character string, `lin_string_char_at`.
    Char,
}

impl CharRead {
    pub(crate) fn of(symbol: &str) -> Option<Self> {
        match symbol {
            "lin_string_char_code" => Some(Self::Code),
            "lin_string_char_at" => Some(Self::Char),
            _ => None,
        }
    }

    /// The read a call that needs no test makes.
    pub(crate) fn unchecked(symbol: &str) -> Option<Self> {
        match symbol {
            "lin_string_ascii_code" => Some(Self::Code),
            "lin_string_ascii_char" => Some(Self::Char),
            _ => None,
        }
    }

    /// Whether the call has the string pointer and `Int32` index the inline path reads.
    pub(crate) fn accepts(args: &[BasicMetadataValueEnum<'_>]) -> bool {
        args.len() == 2
            && args[0].is_pointer_value()
            && args[1].is_int_value()
            && args[1].into_int_value().get_type().get_bit_width() == 32
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Code => "lin_string_char_code",
            Self::Char => "lin_string_char_at",
        }
    }
}

impl<'ctx> Codegen<'ctx> {
    /// A read the caller has proved is of an all-ASCII string at an index in range.
    pub(crate) fn emit_ascii_read(&mut self, read: CharRead, args: &[BasicMetadataValueEnum<'ctx>]) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let string = args[0].into_pointer_value();
        let index = self.builder.int_z_extend_or_bit_cast(args[1].into_int_value(), i64_ty, "sca_i64");
        let data_p = unsafe { self.builder.gep(i8_ty, string, &[i64_ty.const_int(16, false)], "sca_data") };
        let byte_p = unsafe { self.builder.in_bounds_gep(i8_ty, data_p, &[index], "sca_byte_p") };
        let byte = self.builder.load(i8_ty, byte_p, "sca_byte").into_int_value();
        match read {
            CharRead::Code => self.builder.int_z_extend(byte, self.context.i32_type(), "sca_code").into(),
            CharRead::Char => {
                let wide = self.builder.int_z_extend(byte, i64_ty, "sca_zext");
                let table = self.ascii_char_table();
                let slot = unsafe { self.builder.in_bounds_gep(ptr_ty, table, &[wide], "sca_slot") };
                self.builder.load(ptr_ty, slot, "sca_char")
            }
        }
    }

    pub(crate) fn emit_char_read(&mut self, read: CharRead, args: &[BasicMetadataValueEnum<'ctx>]) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let string = args[0].into_pointer_value();
        let index: IntValue<'ctx> = args[1].into_int_value();

        let len_p = unsafe { self.builder.gep(i8_ty, string, &[i64_ty.const_int(4, false)], "scc_len_p") };
        let len = self.builder.load(i32_ty, len_p, "scc_len").into_int_value();
        let is_ascii = self.string_is_ascii(string);
        let in_range = self.builder.int_compare(IntPredicate::ULT, index, len, "scc_inrange");
        let fast = self.builder.and(is_ascii, in_range, "scc_fast");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let fast_b = self.context.append_basic_block(llvm_fn, "scc_fast");
        let slow_b = self.context.append_basic_block(llvm_fn, "scc_slow");
        let mrg = self.context.append_basic_block(llvm_fn, "scc_mrg");
        self.builder.conditional_branch(fast, fast_b, slow_b);

        self.builder.position_at_end(fast_b);
        let idx64 = self.builder.int_z_extend_or_bit_cast(index, i64_ty, "scc_i64");
        let data_p = unsafe { self.builder.gep(i8_ty, string, &[i64_ty.const_int(16, false)], "scc_data") };
        let byte_p = unsafe { self.builder.in_bounds_gep(i8_ty, data_p, &[idx64], "scc_byte_p") };
        let byte = self.builder.load(i8_ty, byte_p, "scc_byte").into_int_value();
        let wide = self.builder.int_z_extend(byte, i64_ty, "scc_zext");
        let (fast_v, ret_ty): (BasicValueEnum<'ctx>, _) = match read {
            CharRead::Code => {
                let code = self.builder.int_truncate(wide, i32_ty, "scc_code");
                (code.into(), i32_ty.as_basic_type_enum())
            }
            CharRead::Char => {
                // An all-ASCII string has no byte above 127.
                let table = self.ascii_char_table();
                let slot = unsafe { self.builder.in_bounds_gep(ptr_ty, table, &[wide], "scc_slot") };
                (self.builder.load(ptr_ty, slot, "scc_char"), ptr_ty.as_basic_type_enum())
            }
        };
        self.builder.unconditional_branch(mrg);

        self.builder.position_at_end(slow_b);
        let f = self.get_or_declare_fn(read.symbol(), ret_ty.fn_type(&[ptr_ty.into(), i32_ty.into()], false));
        let slow_v = self.builder.call(f, args, "scc_call").try_as_basic_value().unwrap_basic();
        let slow_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg);

        self.builder.position_at_end(mrg);
        let phi = self.builder.phi(ret_ty, "scc_phi");
        phi.add_incoming(&[(&fast_v, fast_b), (&slow_v, slow_exit)]);
        phi.as_basic_value()
    }

    /// Whether the hash word of the LinString `string` (at offset 8) says it is all ASCII. The state
    /// is the low bits of one byte of the word (little-endian), so only that byte is loaded and the
    /// test is on an 8-bit immediate, where the whole word needs two 64-bit constants.
    pub(crate) fn string_is_ascii(&mut self, string: inkwell::values::PointerValue<'ctx>) -> IntValue<'ctx> {
        const _: () = assert!(lin_common::hash::ASCII_STATE_SHIFT % 8 == 0);
        let i8_ty = self.context.i8_type();
        let at = self.context.i64_type().const_int(8 + u64::from(lin_common::hash::ASCII_STATE_SHIFT / 8), false);
        let byte_p = unsafe { self.builder.gep(i8_ty, string, &[at], "str_state_p") };
        let byte = self.builder.load(i8_ty, byte_p, "str_state_byte").into_int_value();
        let state = self.builder.and(byte, i8_ty.const_int(3, false), "str_state");
        let ascii = i8_ty.const_int(lin_common::hash::ASCII_STATE_ASCII, false);
        self.builder.int_compare(IntPredicate::EQ, state, ascii, "str_ascii")
    }

    /// The 128 one-character ASCII strings, as immortal literals, indexed by byte.
    fn ascii_char_table(&mut self) -> inkwell::values::PointerValue<'ctx> {
        const NAME: &str = "lin_ascii_chars";
        if let Some(table) = self.module.get_global(NAME) {
            return table.as_pointer_value();
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let chars: Vec<_> = (0u8..128)
            .map(|b| self.compile_string_lit(std::str::from_utf8(&[b]).expect("ASCII")).into_pointer_value())
            .collect();
        let table = self.module.add_global(ptr_ty.array_type(128), None, NAME);
        table.set_initializer(&ptr_ty.const_array(&chars));
        table.set_constant(true);
        table.set_linkage(inkwell::module::Linkage::Private);
        table.as_pointer_value()
    }
}
