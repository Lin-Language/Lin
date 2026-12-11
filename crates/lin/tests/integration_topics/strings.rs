//! Strings, interpolation, and string intrinsics.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_interpolation_scalar_parts_match_to_string() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val i8: Int8 = -128
val i16: Int16 = 32767
val i32: Int32 = -2147483648
val i64min: Int64 = -9223372036854775808
val i64max: Int64 = 9223372036854775807
val u8: UInt8 = 255
val u32: UInt32 = 4294967295
val u64: UInt64 = 18446744073709551615
val z: Int32 = 0
val f1: Float64 = 2.0
val f2: Float64 = -0.5
val f3: Float64 = 0.0 * -1.0
val f4: Float64 = 1.0e15
val f5: Float64 = 123456789012345.0
val f6: Float64 = 5.0e-324
val f7: Float64 = 1.7976931348623157e308
val f8: Float64 = 0.1
val g: Float32 = 0.1
val g2: Float32 = 3.0
val t = true
val n = 5 > 9
val s = "str"
val line1 = "${i8}|${i16}|${i32}|${i64min}|${i64max}|${u8}|${u32}|${u64}|${z}"
val line2 = "${f1}|${f2}|${f3}|${f4}|${f5}|${f6}|${f7}|${f8}|${g}|${g2}"
val line3 = "${t} ${n} ${s} ${i16}${s}${f1}"
print(line1)
print(line2)
print(line3)
print(toString(line1 == "${toString(i8)}|${toString(i16)}|${toString(i32)}|${toString(i64min)}|${toString(i64max)}|${toString(u8)}|${toString(u32)}|${toString(u64)}|${toString(z)}"))
print(toString(line2 == "${toString(f1)}|${toString(f2)}|${toString(f3)}|${toString(f4)}|${toString(f5)}|${toString(f6)}|${toString(f7)}|${toString(f8)}|${toString(g)}|${toString(g2)}"))
print(toString(line3 == "${toString(t)} ${toString(n)} ${s} ${toString(i16)}${s}${toString(f1)}"))
"#);
    assert_eq!(output[0], "-128|32767|-2147483648|-9223372036854775808|9223372036854775807|255|4294967295|18446744073709551615|0");
    assert!(output[1].starts_with("2.0|-0.5|-0.0|1000000000000000|123456789012345.0|"), "{}", output[1]);
    assert!(output[1].ends_with("|0.1|0.1|3.0"), "{}", output[1]);
    assert_eq!(output[2], "true false str 32767str2.0");
    assert_eq!(&output[3..], ["true", "true", "true"]);
}

#[test]
fn test_interpolation_many_parts_and_long_floats() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val big: Float64 = 1.7976931348623157e308
val tiny: Float64 = 5.0e-324
val k: Int32 = 7
val s = "${k}${big}${k}${tiny}${big}${tiny}${k}${big}${k}${tiny}${k}${k}${k}${k}${k}${k}${k}${k}${k}${k}"
val t = "${toString(k)}${toString(big)}${toString(k)}${toString(tiny)}${toString(big)}${toString(tiny)}${toString(k)}${toString(big)}${toString(k)}${toString(tiny)}7777777777"
print(toString(s == t))
"#);
    assert_eq!(output, vec!["true"]);
}

#[test]
fn test_single_character_substrings_behave_as_ordinary_strings() {
    let out = run(r#"
import { print } from "std/io"
import { toString, substring, at } from "std/string"
val s = "12+345 é"
val a = s.substring(0, 1)
val b = s.substring(2, 3)
val c = s.substring(3, 6)
print(a)
print(b)
print(c)
print("${a}${b}${c}")
print(toString(a == s.at(0)))
print(toString(substring(s, 1, 2) == "2"))
print(toString(s.substring(3, 3) == ""))
print(substring(s, 7, 8))
"#);
    assert_eq!(out, vec!["1", "+", "345", "1+345", "true", "true", "true", "é"]);
}

#[test]
fn test_single_byte_substring_bytes_behave_as_ordinary_strings() {
    let out = run(r#"
import { print } from "std/io"
import { toString, substringBytes } from "std/string"
import { length } from "std/array"
val s = "2+3é"
val plus = s.substringBytes(1, 2)
val two = s.substringBytes(0, 1)
val empty = s.substringBytes(2, 2)
print(plus)
print("${two}${plus}${s.substringBytes(2, 3)}")
print(toString(plus == "+"))
print(toString(length(empty)))
print(toString(substringBytes(s, 3, 5) == "é"))
"#);
    assert_eq!(out, vec!["+", "2+3", "true", "0", "true"]);
}

#[test]
fn test_single_byte_substring_bytes_behave_as_ordinary_strings() {
    let out = run(r#"
import { print } from "std/io"
import { toString, substringBytes } from "std/string"
import { length } from "std/array"
val s = "2+3é"
val plus = s.substringBytes(1, 2)
val two = s.substringBytes(0, 1)
val empty = s.substringBytes(2, 2)
print(plus)
print("${two}${plus}${s.substringBytes(2, 3)}")
print(toString(plus == "+"))
print(toString(length(empty)))
print(toString(substringBytes(s, 3, 5) == "é"))
"#);
    assert_eq!(out, vec!["+", "2+3", "true", "0", "true"]);
}
